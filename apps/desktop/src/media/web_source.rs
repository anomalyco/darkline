//! The browser: the document's bytes as one Blob, played by a hidden media element whose frames
//! Rune composites into the page's own GPU pass.
//!
//! Nothing is decoded in the module: `<video>`/`<audio>` decode, `copyExternalImageToTexture`
//! hands each frame to the page's texture, and the element's pipeline plays the sound. That is
//! why `audio-decode` and `ogg-audio` stay off the wasm build: they would add about a megabyte of
//! decoder the browser already has.
//!
//! # Object URLs
//!
//! An object URL owns the Blob's bytes for as long as it exists, so every clip has exactly one
//! and revokes it exactly once. Revoking while the tree still draws the element (or while a load
//! is in flight) turns a mounted clip into `MEDIA_ERR_SRC_NOT_SUPPORTED`, so a dropped clip hands
//! its URL to [`retired`], which the window drains at the start of its next frame, after the tree
//! that drew the clip has been rebuilt without it. No URL is revoked on `pagehide` (a bfcached
//! page comes back with its URLs), and no seek or play ever makes a second one: a fresh URL per
//! seek would both leak and throw away the element's buffered ranges.

use super::backend::{ClipBackend, ClipState};
use reader_core::media::{MediaByteSource, MediaKind, MediaStream};
use rune::{MediaSource, Player, PlayerState};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

/// The URLs of clips the last frame unmounted, waiting for the next frame to revoke them.
fn retired() -> &'static Mutex<Vec<String>> {
    static RETIRED: OnceLock<Mutex<Vec<String>>> = OnceLock::new();
    RETIRED.get_or_init(|| Mutex::new(Vec::new()))
}

/// Revoke what the tree unmounted last frame: call once at the start of every frame, before it
/// is built. Returns how many URLs were released (a trace number, not something to act on).
pub fn drain_retired() -> usize {
    let urls: Vec<String> = {
        let mut slot = retired().lock().unwrap_or_else(PoisonError::into_inner);
        std::mem::take(&mut *slot)
    };
    for url in &urls {
        let _ = web_sys::Url::revoke_object_url(url);
    }
    urls.len()
}

/// Arms a one-shot `requestVideoFrameCallback` on the hidden `<video>` element so `WebClip::surface`
/// waits until the browser has actually decoded and presented a frame. In Chromium WebGPU, a
/// detached `<video>` can report `HAVE_ENOUGH_DATA` on `loadedmetadata`/`loadeddata` before its
/// backing video frame resource exists, causing `copyExternalImageToTexture` to throw an
/// `OperationError`. Returns `true` when `requestVideoFrameCallback` was registered; if the
/// browser lacks it, `surface()` falls back to `player.time() > 0.0`.
fn arm_first_frame(player: &Player, frame_ready: &Arc<AtomicBool>, waker: &Arc<Mutex<Option<rune::Waker>>>) -> bool {
    let Some(el) = player.js_element() else { return false };
    let Ok(rvfc) = js_sys::Reflect::get(&el, &JsValue::from_str("requestVideoFrameCallback")) else {
        return false;
    };
    let Ok(func) = rvfc.dyn_into::<js_sys::Function>() else { return false };
    let ready = Arc::clone(frame_ready);
    let wake = Arc::clone(waker);
    let cb = Closure::once_into_js(move || {
        ready.store(true, Ordering::Release);
        if let Some(w) = wake.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            w();
        }
    });
    func.call1(&el, &cb).is_ok()
}

/// One clip in the browser, shared by every clone of its handle.
#[derive(Clone)]
pub struct WebClip {
    inner: Arc<Inner>,
}

struct Inner {
    player: Player,
    /// The one object URL this clip owns; revoked when the last handle drops.
    url: String,
    last: Mutex<ClipState>,
    /// True once `<video>` has presented at least one decoded frame (backing resource exists).
    frame_ready: Arc<AtomicBool>,
    /// Whether `requestVideoFrameCallback` was armed; otherwise fall back to `time() > 0`.
    rvfc_armed: bool,
    waker: Arc<Mutex<Option<rune::Waker>>>,
    /// True while playback was asked for and not paused by us; if Rune reverts `PlayerState` to
    /// `Ready` (its `NotAllowedError` handler), the browser's autoplay gate blocked playback.
    play_requested: AtomicBool,
    autoplay_blocked: AtomicBool,
}

impl WebClip {
    /// `pdf_file` is the browser `File` the document was opened from, when the app kept one:
    /// `raw_pdf_span` then names the clip inside that file and the Blob is a slice of it, with
    /// none of the clip's bytes read into the module. Without it (the browser build reads a
    /// document's bytes into memory once), the clip's own bytes make the Blob.
    pub fn open(stream: Arc<MediaStream>, pdf_file: Option<wasm_bindgen::JsValue>) -> Result<Self, String> {
        let meta = stream.meta();
        let mime = meta.mime.as_str();
        let blob = match (pdf_file, stream.raw_pdf_span()) {
            (Some(file), Some((offset, len))) => {
                // The `File` the document came from is itself a Blob: a slice is a view of the
                // file on disk, streamed by the browser with byte ranges, copied nowhere.
                let file: web_sys::Blob = file.dyn_into().map_err(|_| "no browser file".to_string())?;
                file.slice_with_f64_and_f64_and_content_type(offset as f64, (offset + len) as f64, mime).map_err(|e| format!("{e:?}"))?
            }
            _ => {
                let bytes = stream.as_slice().ok_or("the clip's bytes aren't in memory")?;
                // A view of the module's memory, not a copy; the Blob constructor copies what it
                // is given on the spot, so no JavaScript object is left pointing into the heap.
                #[allow(unsafe_code)]
                // SAFETY: `view` aliases `bytes` from wasm memory; `Blob::new` copies it
                // synchronously before this function returns, and nothing else touches it while
                // the view exists.
                let array = unsafe { js_sys::Uint8Array::view(bytes) };
                let bag = web_sys::BlobPropertyBag::new();
                // Safari is strict about a Blob's type; it is the sniffed container's, not `/CT`.
                bag.set_type(mime);
                // A bare `Uint8Array` is not a BlobPart sequence: the constructor takes an array
                // of parts, and a single typed array would be read as bytes of the first element.
                let parts = js_sys::Array::of1(&array);
                web_sys::Blob::new_with_u8_array_sequence_and_options(&parts, &bag).map_err(|e| format!("{e:?}"))?
            }
        };
        let url = web_sys::Url::create_object_url_with_blob(&blob).map_err(|e| format!("{e:?}"))?;
        // `blob:` URLs from an opaque origin look like `blob:null/<uuid>` and contain no `://`,
        // so the source is named as a URL explicitly, never passed as a string that
        // `MediaSource::from` would read as a file path. The URL keeps the Blob alive: the
        // `Blob` handle itself can go.
        drop(blob);
        let source = MediaSource::Url(url.clone());
        let frame_ready = Arc::new(AtomicBool::new(false));
        let waker = Arc::new(Mutex::new(None));
        let (player, rvfc_armed) = if meta.kind == MediaKind::Audio {
            (Player::audio(source), false)
        } else {
            let player = Player::new(source);
            // Rune creates the hidden `<audio>` element on construction, but defers creating
            // `<video>` until `preload()`, `play()`, or a mounted surface pull. The media
            // machine stays in `Preparing` (no surface mounted, no `Play` issued) until
            // `Opened`, so preloading here creates the element and drives metadata loading.
            player.preload();
            let armed = arm_first_frame(&player, &frame_ready, &waker);
            (player, armed)
        };
        Ok(Self {
            inner: Arc::new(Inner {
                player,
                url,
                last: Mutex::new(ClipState::Loading),
                frame_ready,
                rvfc_armed,
                waker,
                play_requested: AtomicBool::new(false),
                autoplay_blocked: AtomicBool::new(false),
            }),
        })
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

    fn has_video_frame(&self) -> bool {
        if self.inner.frame_ready.load(Ordering::Acquire) {
            return true;
        }
        !self.inner.rvfc_armed && self.inner.player.time() > 0.0
    }
}

impl ClipBackend for WebClip {
    fn play(&mut self) {
        self.inner.autoplay_blocked.store(false, Ordering::Release);
        self.inner.play_requested.store(true, Ordering::Release);
        self.inner.player.play();
    }

    fn pause(&mut self) {
        self.inner.play_requested.store(false, Ordering::Release);
        self.inner.autoplay_blocked.store(false, Ordering::Release);
        self.inner.player.pause();
    }

    fn seek(&mut self, seconds: f64, exact: bool) {
        if !seconds.is_finite() || seconds < 0.0 {
            return;
        }
        if exact {
            self.inner.player.seek(seconds);
        } else {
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
        (!self.inner.player.is_audio() && self.has_video_frame()).then(|| self.inner.player.surface().clone())
    }

    fn set_waker(&self, waker: rune::Waker) {
        *self.inner.waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(waker.clone());
        self.inner.player.set_waker(waker);
    }

    fn take_autoplay_blocked(&mut self) -> bool {
        self.inner.autoplay_blocked.swap(false, Ordering::AcqRel)
    }

    fn poll(&mut self) -> bool {
        let now = self.state_of();
        let mut last = self.inner.last.lock().unwrap_or_else(PoisonError::into_inner);
        let blocked = if self.inner.play_requested.load(Ordering::Acquire) && now == ClipState::Ready {
            self.inner.play_requested.store(false, Ordering::Release);
            self.inner.autoplay_blocked.store(true, Ordering::Release);
            true
        } else {
            if matches!(now, ClipState::Ended | ClipState::Failed(_)) {
                self.inner.play_requested.store(false, Ordering::Release);
            }
            false
        };
        if *last == now && !blocked {
            return false;
        }
        *last = now;
        true
    }
}

impl Drop for Inner {
    fn drop(&mut self) {
        self.player.pause();
        // One frame more: the element the last tree drew still has this URL as its `src` until
        // the next frame rebuilds without it.
        retired().lock().unwrap_or_else(PoisonError::into_inner).push(std::mem::take(&mut self.url));
    }
}