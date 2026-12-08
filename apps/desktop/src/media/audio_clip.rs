//! Native audio: a clip the document carries, decoded once into RAM and played gaplessly.
//!
//! Rune's [`AudioClipPlayer`] renders exact decoded PCM frames into the system's output:
//! PulseAudio or PipeWire, else ALSA on Linux; Core Audio on macOS; WASAPI on Windows. There is
//! no temporary file, no WAV round trip and no per-frame work in this app: a legacy `/Sound`
//! arrives as the 44-byte WAV header over the samples the core already decoded
//! ([`reader_core::sound`]), and an embedded MP3, AAC/M4A, FLAC, AIFF, Ogg or WebM clip is
//! decoded by symphonia into the same shape.
//!
//! The whole clip lives in memory, so only clips within the in-memory cap come here (the caller
//! routes anything larger to the platform's streaming player): 64 MiB of decoded samples is
//! about 11 minutes of 48 kHz stereo, and a shared PDF sound is seconds long.

use super::backend::{ClipBackend, ClipState};
use reader_core::media::{MediaByteSource, MediaStream};
use rune::{AudioClip, AudioClipPlayer, AudioOutputState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

/// One decoded clip, shared by every clone of its handle.
#[derive(Clone)]
pub struct RuneAudioClip {
    inner: Arc<Inner>,
}

struct Inner {
    player: AudioClipPlayer,
    /// Whether `play` was ever called: before it, the player's `Paused` is "loaded, not started".
    started: AtomicBool,
    /// The last state reported by [`ClipBackend::poll`], for the transition test.
    last: Mutex<ClipState>,
}

impl RuneAudioClip {
    /// Decode `stream` into memory and open the output. A clip too large to decode is refused
    /// here (the caller has already chosen the streaming player for it).
    pub fn decode(stream: &Arc<MediaStream>) -> Result<Self, String> {
        let meta = stream.meta();
        let bytes = match stream.as_slice() {
            Some(bytes) => bytes.to_vec(),
            // A Tier 3 stream (a filtered or encrypted clip over the RAM cap) is a private file
            // read back into RAM, never a second file: at most `IN_MEMORY_CAP` bytes.
            None => {
                let len = stream.len();
                if len > reader_core::media::IN_MEMORY_CAP as u64 {
                    return Err("the audio clip is too large to decode in memory".into());
                }
                let mut buf = vec![0u8; len as usize];
                let mut at = 0usize;
                while at < buf.len() {
                    let n = stream.read_at(at as u64, &mut buf[at..]);
                    if n == 0 {
                        return Err("the audio clip ended before its length".into());
                    }
                    at += n;
                }
                buf
            }
        };
        // A legacy `/Sound` is already a WAV the core laid out: parse its header, run no codec.
        let clip = if meta.extension == "wav" {
            AudioClip::from_wav_bytes(&bytes)
        } else {
            AudioClip::decode_with_hint(bytes, Some(meta.extension.as_str()), rune::AudioTrim::Auto)
        }
        .map_err(|e| format!("{e}"))?;
        // Headless runs (--script, --snap, tests) use Rune's silent clock-paced sink, so nothing
        // touches an audio device.
        let player = if rune::is_headless() { AudioClipPlayer::open_silent(clip) } else { AudioClipPlayer::open(clip) }.map_err(|e| format!("{e}"))?;
        Ok(Self { inner: Arc::new(Inner { player, started: AtomicBool::new(false), last: Mutex::new(ClipState::Loading) }) })
    }

    fn state_of(&self) -> ClipState {
        match self.inner.player.state() {
            AudioOutputState::Playing | AudioOutputState::Draining => ClipState::Playing,
            AudioOutputState::Ended => ClipState::Ended,
            AudioOutputState::DeviceLost(msg) => ClipState::Failed(msg),
            AudioOutputState::Paused => {
                if self.inner.started.load(Ordering::Relaxed) {
                    ClipState::Paused
                } else {
                    ClipState::Ready
                }
            }
            _ => ClipState::Loading,
        }
    }
}

impl ClipBackend for RuneAudioClip {
    fn play(&mut self) {
        self.inner.started.store(true, Ordering::Relaxed);
        self.inner.player.play();
    }

    fn pause(&mut self) {
        self.inner.player.pause();
    }

    fn seek(&mut self, seconds: f64, _exact: bool) {
        // Sample-accurate either way: a decoded clip has no keyframes to land on.
        if seconds.is_finite() && seconds >= 0.0 {
            self.inner.player.seek(Duration::from_secs_f64(seconds));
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
        let rate = self.inner.player.sample_rate();
        if rate == 0 {
            return 0.0;
        }
        self.inner.player.frame_position() as f64 / f64::from(rate)
    }

    fn duration(&self) -> Option<f64> {
        Some(self.inner.player.duration().as_secs_f64())
    }

    fn natural_size(&self) -> Option<(u32, u32)> {
        None
    }

    fn surface(&self) -> Option<rune::NativeSurface> {
        None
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
        // The last handle let go: stop now, discard what the device buffered, and let the output
        // close its stream. A clone still held by a view keeps playing until that one drops.
        self.player.stop();
    }
}
