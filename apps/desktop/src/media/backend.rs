//! What every platform's player looks like to the rest of the app, and the one shape it reports.
//!
//! A platform player is one of:
//!
//! * [`audio_clip`](super::audio_clip): Rune's decoded-clip player, native (macOS, Windows,
//!   Linux), for a clip whose decoded samples fit in memory: zero temporary files, gapless.
//! * [`gst`](super::gst): Linux video and long audio, GStreamer loaded at run time, fed the
//!   document's bytes through `appsrc`, frames pushed into a [`rune::NativeSurface`].
//! * [`rune_player`](super::rune_player): macOS and Windows video (and audio too large to decode
//!   in RAM), Rune's `Player`.
//! * [`web_source`](super::web_source): the browser, a hidden media element playing one Blob.
//!
//! [`ActiveClip`] is a cheap handle to one of them, cloned into a host's own map and into the
//! pure playback machine, so the machine can hold "what plays where" without the app losing the
//! way to call pause on it. Every platform type behind it shares its state, so a clone acts on
//! the same decoder and stream.

use reader_core::media::{IN_MEMORY_CAP, MediaByteSource, MediaKind, MediaStream};
use std::sync::Arc;

/// What a clip is doing. `Ready` is loaded and paused, before the person (or a rendition) asked
/// for it to play; `Ended` is the end of the last repetition, where the player is parked.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ClipState {
    Loading,
    Ready,
    Playing,
    /// Paused after playing. Rune's `Player` (macOS, Windows, the browser) reports that as
    /// `Ready`; GStreamer and the in-memory clip say it, so the browser build never makes one.
    #[cfg_attr(target_arch = "wasm32", allow(dead_code))]
    Paused,
    Ended,
    Failed(String),
}

/// One decoder, as the playback machine and the window drive it.
///
/// Everything is `&mut self` although each platform type is a shared handle: the machine hands
/// out [`Effect`](reader_core::media::machine::Effect)s one at a time, and a signature that says
/// so makes "two calls at once" impossible to write by accident. `state`, `time`, `duration`,
/// `natural_size` and `surface` are queries (`&self`), so a view can read them while an effect
/// is being executed.
pub trait ClipBackend: Send {
    fn play(&mut self);
    fn pause(&mut self);
    /// `exact` is a landed frame (release of a scrub), not a fast keyframe seek (while dragging).
    fn seek(&mut self, seconds: f64, exact: bool);
    fn set_volume(&mut self, volume: f32);
    fn set_muted(&mut self, muted: bool);
    fn set_looping(&mut self, looping: bool);
    fn state(&self) -> ClipState;
    /// Position in seconds: the picture on screen for video, the frame heard for audio.
    fn time(&self) -> f64;
    fn duration(&self) -> Option<f64>;
    /// Display size in pixels once known (rotation applied), for the element's aspect ratio.
    fn natural_size(&self) -> Option<(u32, u32)>;
    /// The frames this clip draws, when it has any. A clone, not a borrow: the handle is shared
    /// (the machine holds one, the host another) and `NativeSurface` is an `Arc` clone.
    fn surface(&self) -> Option<rune::NativeSurface>;
    /// Called on every state change (loaded, ended, failed, looped), never per frame.
    fn set_waker(&self, waker: rune::Waker);
    /// Whether the state changed since the last call. The host turns `Ready` into
    /// `Event::Opened`, `Ended` into `Event::Ended` and `Failed` into `Event::BackendError`.
    fn poll(&mut self) -> bool;
    /// Whether the platform's autoplay gate rejected the last unmuted `play()` attempt (consumed
    /// once per rejection).
    fn take_autoplay_blocked(&mut self) -> bool {
        false
    }
}

/// `/F` of media play parameters (ISO 32000-2 Table 291) as the element draws it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum MediaFit {
    /// 0: the whole clip, letterboxed (contain).
    Meet,
    /// 1: the clip covering the box, cropped (cover).
    Slice,
    /// 2: the clip stretched to the box, both sides scaled unequally.
    Fill,
    /// 3: larger than the box, scrolled.
    Scroll,
    /// 4: no screen of its own.
    Hidden,
    /// 5, or absent: the player's own default, which this app draws as `Meet`.
    #[default]
    PlayerDefault,
}

impl MediaFit {
    pub fn from_core(fit: reader_core::media::MediaFit) -> Self {
        match fit {
            reader_core::media::MediaFit::Meet => Self::Meet,
            reader_core::media::MediaFit::Slice => Self::Slice,
            reader_core::media::MediaFit::Fill => Self::Fill,
            reader_core::media::MediaFit::Scroll => Self::Scroll,
            reader_core::media::MediaFit::Hidden => Self::Hidden,
            reader_core::media::MediaFit::PlayerDefault => Self::PlayerDefault,
        }
    }

    /// Rune's placement for this one. `/F 2` (stretch) has no Rune equivalent until upstream
    /// Rune's `SurfaceFit::Stretch` lands (its PR #4359), so it draws as cover for now: a
    /// distorted picture is worse than a cropped one, and the swap is one line here.
    pub fn surface_fit(self) -> rune::SurfaceFit {
        match self {
            Self::Slice | Self::Fill => rune::SurfaceFit::Fill,
            Self::Meet | Self::Scroll | Self::Hidden | Self::PlayerDefault => rune::SurfaceFit::Fit,
        }
    }
}

/// A clip's source bytes, and whether the document lets them be written to a private file.
#[derive(Clone)]
pub struct ClipSource {
    pub kind: MediaKind,
    pub stream: Arc<MediaStream>,
    /// [`TempFile::allows_temp_file`](reader_core::media::TempFile::allows_temp_file) for this
    /// clip (`/P /TF`, ISO 32000-2 Table 275): `false` means the bytes are decoded in memory or
    /// the clip isn't played, never written to disk. Only Rune's player spills (macOS and
    /// Windows): GStreamer and the browser read the stream as it is.
    #[cfg_attr(not(any(target_os = "macos", target_os = "windows")), allow(dead_code))]
    pub allow_temp: bool,
}

impl ClipSource {
    pub fn new(kind: MediaKind, stream: Arc<MediaStream>, allow_temp: bool) -> Self {
        Self { kind, stream, allow_temp }
    }

    /// Whether the clip's bytes fit the in-memory cap (64 MiB native, 32 MiB on the web): audio
    /// under it is tried in RAM first, and nothing is written anywhere. A clip whose *decoded*
    /// samples don't fit is streamed instead, so this is a first attempt, not a promise.
    pub fn fits_memory(&self) -> bool {
        self.stream.len() <= IN_MEMORY_CAP as u64
    }
}

/// One playing clip on whichever platform this build is for.
#[derive(Clone)]
pub enum ActiveClip {
    #[cfg(not(target_arch = "wasm32"))]
    Audio(super::audio_clip::RuneAudioClip),
    #[cfg(target_os = "linux")]
    Gst(super::gst::GstClip),
    #[cfg(any(target_os = "macos", target_os = "windows"))]
    Player(super::rune_player::RuneClip),
    #[cfg(target_arch = "wasm32")]
    Web(super::web_source::WebClip),
}

impl ActiveClip {
    /// Open `source` with this platform's best player:
    ///
    /// * audio, bytes within [`ClipSource::fits_memory`] worth of samples: decoded in memory and
    ///   played by Rune's clip player, on macOS, Windows and Linux alike (no temporary file);
    /// * video, and audio too large to decode in RAM: GStreamer on Linux (its `appsrc` reads the
    ///   stream, nothing is written), Rune's `Player` on macOS and Windows (a private 0600 file
    ///   with the clip's real extension until upstream's `MediaSource::Stream` lands), the
    ///   browser's own element on the web (one Blob).
    ///
    /// Fails with a sentence fit for the inline card: never panics, and never writes a file the
    /// document's `/P /TF` forbids.
    pub fn open(source: ClipSource) -> Result<Self, String> {
        let audio_in_memory = source.kind == MediaKind::Audio && source.fits_memory();

        #[cfg(target_arch = "wasm32")]
        {
            let _ = audio_in_memory;
            Ok(Self::Web(super::web_source::WebClip::open(source.stream, None)?))
        }

        #[cfg(target_os = "linux")]
        {
            if audio_in_memory
                && let Ok(clip) = super::audio_clip::RuneAudioClip::decode(&source.stream)
            {
                // A short clip decodes in RAM and needs no pipeline at all.
                return Ok(Self::Audio(clip));
            }
            // Anything the in-memory player won't take (a small file that decodes to more samples
            // than RAM holds, a codec it lacks) still plays through the pipeline, which writes
            // nothing.
            Ok(Self::Gst(super::gst::GstClip::open(source)?))
        }

        #[cfg(any(target_os = "macos", target_os = "windows"))]
        {
            if audio_in_memory {
                match super::audio_clip::RuneAudioClip::decode(&source.stream) {
                    Ok(clip) => return Ok(Self::Audio(clip)),
                    // Without `/P /TF`'s leave there is no file to stream from either, so the
                    // decode's own words are the ones to show.
                    Err(message) if !source.allow_temp => return Err(message),
                    Err(_) => {}
                }
            }
            Ok(Self::Player(super::rune_player::RuneClip::open(source)?))
        }

        #[cfg(not(any(target_os = "linux", target_os = "macos", target_os = "windows", target_arch = "wasm32")))]
        {
            let _ = audio_in_memory;
            Err("playing media isn't supported on this platform yet".into())
        }
    }
}

impl ClipBackend for ActiveClip {
    fn play(&mut self) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.play(),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.play(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.play(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.play(),
        }
    }

    fn pause(&mut self) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.pause(),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.pause(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.pause(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.pause(),
        }
    }

    fn seek(&mut self, seconds: f64, exact: bool) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.seek(seconds, exact),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.seek(seconds, exact),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.seek(seconds, exact),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.seek(seconds, exact),
        }
    }

    fn set_volume(&mut self, volume: f32) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.set_volume(volume),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.set_volume(volume),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.set_volume(volume),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.set_volume(volume),
        }
    }

    fn set_muted(&mut self, muted: bool) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.set_muted(muted),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.set_muted(muted),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.set_muted(muted),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.set_muted(muted),
        }
    }

    fn set_looping(&mut self, looping: bool) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.set_looping(looping),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.set_looping(looping),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.set_looping(looping),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.set_looping(looping),
        }
    }

    fn state(&self) -> ClipState {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.state(),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.state(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.state(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.state(),
        }
    }

    fn time(&self) -> f64 {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.time(),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.time(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.time(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.time(),
        }
    }

    fn duration(&self) -> Option<f64> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.duration(),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.duration(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.duration(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.duration(),
        }
    }

    fn natural_size(&self) -> Option<(u32, u32)> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.natural_size(),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.natural_size(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.natural_size(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.natural_size(),
        }
    }

    fn surface(&self) -> Option<rune::NativeSurface> {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.surface(),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.surface(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.surface(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.surface(),
        }
    }

    fn set_waker(&self, waker: rune::Waker) {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.set_waker(waker),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.set_waker(waker),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.set_waker(waker),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.set_waker(waker),
        }
    }

    fn take_autoplay_blocked(&mut self) -> bool {
        match self {
            #[cfg(target_arch = "wasm32")]
            Self::Web(c) => c.take_autoplay_blocked(),
            #[cfg(not(target_arch = "wasm32"))]
            _ => false,
        }
    }

    fn poll(&mut self) -> bool {
        match self {
            #[cfg(not(target_arch = "wasm32"))]
            Self::Audio(clip) => clip.poll(),
            #[cfg(target_os = "linux")]
            Self::Gst(clip) => clip.poll(),
            #[cfg(any(target_os = "macos", target_os = "windows"))]
            Self::Player(clip) => clip.poll(),
            #[cfg(target_arch = "wasm32")]
            Self::Web(clip) => clip.poll(),
        }
    }
}