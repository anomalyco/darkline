//! macOS and Windows video, through Rune's own player: AVFoundation on an `IOSurface` into
//! Metal, Media Foundation with D3D11 NV12 into the window's layer, both drawn by
//! `El::video`/`El::native_surface`, which this module hands the surface to.
//!
//! The clip's bytes stay where they are. Rune's `Player::stream`/`Player::audio_stream` read
//! them through a `ByteStream` (an `AVAssetResourceLoaderDelegate` on macOS, an
//! `IMFByteStream` on Windows): the container's extension and MIME type come from the stream's
//! own metadata, so a clip inside a document never needs a temporary file with a matching
//! suffix — on any platform, whether or not the document's `/P /TF` allows one.

use super::backend::{ClipBackend, ClipSource, ClipState};
use reader_core::media::{MediaByteSource, MediaStream};
use rune::{ByteStream, Player, PlayerState};
use std::sync::{Arc, Mutex, PoisonError};

/// A clip Rune's platform player plays, shared by every clone of its handle.
#[derive(Clone)]
pub struct RuneClip {
    inner: Arc<Inner>,
}

struct Inner {
    /// The player holds the byte stream and reads the clip's bytes in place.
    player: Player,
    last: Mutex<ClipState>,
}

/// The document's media stream as Rune's `ByteStream`: Rune asks for the ranges it needs and
/// they are served from the stream's own buffer or spill file.
struct ClipStream(Arc<MediaStream>);

impl ByteStream for ClipStream {
    fn len(&self) -> u64 {
        self.0.len()
    }

    fn mime(&self) -> &str {
        &self.0.meta().mime
    }

    fn ext(&self) -> &str {
        &self.0.meta().extension
    }

    fn read_at(&self, offset: u64, dst: &mut [u8]) -> std::io::Result<usize> {
        // 0 at or past the end is the trait's own end-of-stream answer.
        Ok(self.0.read_at(offset, dst))
    }
}

impl RuneClip {
    pub fn open(source: ClipSource) -> Result<Self, String> {
        let stream = rune::MediaStream::new(Arc::new(ClipStream(source.stream)));
        // A clip with audio-only sound keeps the audio element: no surface, no frames.
        let player = if source.kind == reader_core::media::MediaKind::Audio {
            Player::audio_stream(stream)
        } else {
            Player::stream(stream)
        };
        Ok(Self { inner: Arc::new(Inner { player, last: Mutex::new(ClipState::Loading) }) })
    }

    fn state_of(&self) -> ClipState {
        match self.inner.player.state() {
            PlayerState::Loading => ClipState::Loading,
            PlayerState::Ready => ClipState::Ready,
            PlayerState::Playing => ClipState::Playing,
            PlayerState::Ended => ClipState::Ended,
            PlayerState::Failed(message) => ClipState::Failed(message),
            _ => ClipState::Loading,
        }
    }
}

impl ClipBackend for RuneClip {
    fn play(&mut self) {
        self.inner.player.play();
    }

    fn pause(&mut self) {
        self.inner.player.pause();
    }

    fn seek(&mut self, seconds: f64, exact: bool) {
        if !seconds.is_finite() || seconds < 0.0 {
            return;
        }
        if exact {
            self.inner.player.seek(seconds);
        } else {
            // Scrub while dragging: the nearest keyframe, so a 4K clip keeps up with the pointer.
            self.inner.player.seek_fast(seconds);
        }
    }

    fn set_volume(&mut self, volume: f32) {
        self.inner.player.set_volume(volume);
    }

    fn set_muted(&mut self, muted: bool) {
        self.inner.player.set_muted(muted);
    }

    fn set_looping(&mut self, looping: bool) {
        self.inner.player.set_looping(looping);
    }

    fn state(&self) -> ClipState {
        self.state_of()
    }

    fn time(&self) -> f64 {
        self.inner.player.time()
    }

    fn duration(&self) -> Option<f64> {
        self.inner.player.duration()
    }

    fn natural_size(&self) -> Option<(u32, u32)> {
        self.inner.player.natural_size()
    }

    fn surface(&self) -> Option<rune::NativeSurface> {
        (!self.inner.player.is_audio()).then(|| self.inner.player.surface().clone())
    }

    fn set_waker(&self, waker: rune::Waker) {
        self.inner.player.set_waker(waker);
    }

    fn poll(&mut self) -> bool {
        let now = self.state_of();
        let mut last = self.inner.last.lock().unwrap_or_else(PoisonError::into_inner);
        if *last == now {
            return false;
        }
        *last = now;
        true
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        // A surface the last frame drew may still hold the decoder; pause it so letting go of the
        // clip stops the sound now, not when the tree next rebuilds.
        self.player.pause();
    }
}
