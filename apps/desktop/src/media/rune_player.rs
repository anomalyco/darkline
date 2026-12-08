//! macOS and Windows video, through Rune's own player: AVFoundation on an `IOSurface` into
//! Metal, Media Foundation with D3D11 NV12 into the window's layer, both drawn by
//! `El::video`/`El::native_surface`, which this module hands the surface to.
//!
//! Rune's `MediaSource` takes a path or a URL, not bytes, so a clip that lives inside a
//! document is written to a private 0600 file with its real extension first: AVFoundation and
//! Media Foundation both infer a local file's container from its extension, so a
//! `reader-media-<random>` with no suffix fails as "not playable" rather than playing. The file
//! exists for as long as the player does and is removed when the clip is dropped, and it is
//! never written when the document's `/P /TF` forbids it (`TEMPNEVER`) — that clip decodes in
//! memory through [`RuneAudioClip`](super::audio_clip), or is refused.
//!
//! Upstream Rune's PR #4359 adds `MediaSource::Stream`, a byte source a player reads itself
//! (an `AVAssetResourceLoaderDelegate` on macOS, an `IMFByteStream` on Windows). When it lands
//! and the pin bumps, the spill disappears and this becomes `Player::stream(stream)` — about
//! fifteen lines: `open` loses its file, `RuneClip` loses `Spill`. Audio already has no file at
//! all below the RAM cap, on every platform.

use super::backend::{ClipBackend, ClipSource, ClipState};
use rune::{Player, PlayerState};
use std::sync::{Arc, Mutex, PoisonError};

/// A clip Rune's platform player plays, shared by every clone of its handle.
#[derive(Clone)]
pub struct RuneClip {
    inner: Arc<Inner>,
}

struct Inner {
    /// Before `spill`: the player reads the path, and dropping the player closes it.
    player: Player,
    /// Held for its `Drop`, which removes the file once the player has let go of it.
    _spill: Spill,
    last: Mutex<ClipState>,
}

/// A private 0600 file holding the clip, removed when the last handle lets go.
struct Spill {
    path: std::path::PathBuf,
}

impl Drop for Spill {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

impl RuneClip {
    pub fn open(source: ClipSource) -> Result<Self, String> {
        if !source.allow_temp {
            return Err("this clip needs a temporary file, which the document forbids".into());
        }
        let ext = source.stream.meta().extension.clone();
        let dir = std::env::temp_dir();
        let (path, mut file) = reader_core::private::create_in(&dir, "reader-media-", &format!(".{ext}"))
            .map_err(|e| format!("no private temporary file for the clip: {e}"))?;
        let written = source.stream.write_to(&mut file);
        drop(file);
        if let Err(e) = written {
            let _ = std::fs::remove_file(&path);
            return Err(format!("writing the clip's temporary file: {e}"));
        }
        let spill = Spill { path: path.clone() };
        // A clip with audio-only sound keeps the audio element: no surface, no frames.
        let player = if source.kind == reader_core::media::MediaKind::Audio { Player::audio(path) } else { Player::file(path) };
        Ok(Self { inner: Arc::new(Inner { player, _spill: spill, last: Mutex::new(ClipState::Loading) }) })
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