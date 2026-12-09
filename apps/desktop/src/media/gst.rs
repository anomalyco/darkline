#![allow(unsafe_code)]
//! Linux video and long audio: GStreamer, loaded at run time, fed the document's bytes.
//!
//! Rune's `Player` has no Linux backend (its audio does; video doesn't), and GStreamer is on
//! every desktop but is not something this app may link: `scripts/release-linux.sh` keeps the
//! executable's `NEEDED` list to glibc and `libgcc_s`, and a distribution's GStreamer is the
//! user's to install, not ours to bundle. So the two libraries are `dlopen`ed once
//! (`RTLD_LAZY | RTLD_LOCAL`, never `dlclose`d), about thirty C functions are resolved, and
//! nothing is compiled against their headers: no build-time dependency, no `pkg-config`, no
//! `NEEDED` change, and a machine without them gets an inline "GStreamer isn't installed" card
//! instead of a broken launch.
//!
//! # Why the bytes go through `appsrc`
//!
//! The clip is bytes inside the document (ISO 32000-1 §13.2.4). Writing them to a temporary file
//! would put plaintext media on disk, which `/P /TF /TEMPNEVER` forbids and a password-protected
//! document regrets. Instead a `playbin` plays `appsrc://`: its `source-setup` hands us the
//! `appsrc`, which is told the stream's exact byte size and then pulls from
//! [`MediaStream::read_at`](reader_core::media::MediaByteSource::read_at) through `need-data`, and
//! repositions through `seek-data` (an MP4 reads its moov from the end before its media from the
//! start). A 512 KiB chunk is copied per push; nothing is ever written anywhere.
//!
//! `playbin` is the piece that starts the source before the sinks and owns the dynamic pads, the
//! clock and A/V sync. A hand-wired `appsrc ! decodebin` has to get that order right itself: a
//! bin reaches PAUSED only after its sinks have prerolled, and an `appsink` can only preroll from
//! data the source is still not allowed to push, which deadlocks one run in five. Every sink is
//! ours, so no display or GPU is ever opened: video goes `videoconvert ! video/x-raw,BGRA !
//! appsink` (frames are copied into a Rune surface), sound goes to GStreamer's own
//! PulseAudio/PipeWire/ALSA sink.
//!
//! # The CPU-only rule
//!
//! Linux playback must never touch the GPU. That is why the video sink is an `appsink` and not a
//! GL, EGL or Vulkan sink, and why after `gst_init_check` every hardware video decoder is ranked
//! `GST_RANK_NONE` before the first pipeline is built: VA-API, V4L2 stateless, NVCODEC and Media
//! SDK decoders each need a GPU driver and a display queue.
//!
//! # Avoiding C macros
//!
//! `gst_buffer_get_pts`, `gst_message_type`, `gst_element_link_many` and their like are macros,
//! not symbols: `dlsym` would find nothing. This module tells an error from an end-of-stream by
//! the library's own parse (`gst_message_get_structure`: an error carries one, an end does not),
//! unrefs through exported `gst_mini_object_unref`/`gst_sample_unref`, and positions the stream
//! through exported `gst_element_query_position`, `gst_element_query_duration` and
//! `gst_element_seek_simple`. Nothing reads a struct field of a message.
//!
//! Every `unsafe` call says why it is sound; the module is one `#![allow(unsafe_code)]` unit for
//! that reason, the same shape as Rune's own Linux audio backends.

use super::backend::{ClipBackend, ClipSource, ClipState};
use libc::{dlopen, dlsym};
use reader_core::media::{MediaByteSource, MediaStream};
use std::os::raw::{c_char, c_int, c_void};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{channel, Receiver, Sender, TryRecvError};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};

type Gboolean = c_int;
type GstFlowReturn = c_int;
type GstMapFlags = c_int;
type GstMessageType = c_int;
type GstRank = u32;
type GstSeekFlags = c_int;
type GstState = c_int;
type GstStateChangeReturn = c_int;
type GstFormat = c_int;
type GstClockTime = u64;

/// `GstState` (gstelement.h).
const GST_STATE_NULL: GstState = 1;
const GST_STATE_PAUSED: GstState = 3;
const GST_STATE_PLAYING: GstState = 4;
/// `GstStateChangeReturn`: only a committed change counts as open.
const GST_STATE_CHANGE_SUCCESS: GstStateChangeReturn = 1;
/// `GstFormat`: positions and durations are asked for in nanoseconds.
const GST_FORMAT_TIME: GstFormat = 3;
/// `GstSeekFlags`: a flushing seek drops what was queued, which is what a scrub wants.
const GST_SEEK_FLAG_FLUSH: GstSeekFlags = 1;
const GST_SEEK_FLAG_ACCURATE: GstSeekFlags = 2;
const GST_SEEK_FLAG_KEY_UNIT: GstSeekFlags = 4;
/// `GstMapFlags`.
const GST_MAP_READ: GstMapFlags = 1;
/// `GstRank`: never autoplug.
const GST_RANK_NONE: GstRank = 0;
/// `GstFlowReturn`: 0 is OK, anything negative is an error.
const GST_FLOW_OK: GstFlowReturn = 0;
/// `GstMessageType` bits asked for on the bus: an error ends a clip, and so does its end.
const GST_MESSAGE_ERROR: GstMessageType = 1 << 1;
const GST_MESSAGE_EOS: GstMessageType = 1 << 0;
/// `playbin` flags: sound, picture and its soft volume element; no subtitles, no native sinks.
const PLAY_FLAGS: c_int = 1 | 2 | 16;
/// `GstAppStreamType`: `appsrc` holds the clip's bytes and serves them at any byte offset, the way
/// a file does, through `need-data` and `seek-data`.
const GST_APP_STREAM_TYPE_RANDOM_ACCESS: c_int = 2;

/// `GstMapInfo` (gstbuffer.h). Its last words are reserved padding; the struct is made larger
/// than the library writes so a later field can't overrun ours.
#[repr(C)]
struct GstMapInfo {
    memory: *mut c_void,
    flags: GstMapFlags,
    data: *mut u8,
    size: usize,
    maxsize: usize,
    reserved: [*mut c_void; 8],
}

/// `GError` (glib).
#[repr(C)]
struct GError {
    domain: u32,
    code: c_int,
    message: *mut c_char,
}

/// The hardware (GPU) video decoders, ranked none before the first pipeline is built: each needs
/// a VA/V4L2/D3D driver and a display queue, and this app must never take that path on Linux.
const HARDWARE_DECODERS: [&std::ffi::CStr; 10] = [
    c"vah264dec",
    c"vah265dec",
    c"vavp9dec",
    c"vaav1dec",
    c"vaapidecodebin",
    c"v4l2h264dec",
    c"nvh264dec",
    c"nvh265dec",
    c"msdkh264dec",
    c"msdkh265dec",
];

/// The GStreamer functions this app calls, resolved once. Every field is a plain function
/// pointer, so the table is immutable and shared across the media threads.
struct Gst {
    gst_init_check: unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char, *mut *mut GError) -> Gboolean,
    gst_element_factory_make: unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_void,
    gst_parse_bin_from_description: unsafe extern "C" fn(*const c_char, Gboolean, *mut *mut GError) -> *mut c_void,
    gst_bin_get_by_name: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    gst_element_get_factory: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    gst_object_get_name: unsafe extern "C" fn(*mut c_void) -> *mut c_char,
    gst_element_set_state: unsafe extern "C" fn(*mut c_void, GstState) -> GstStateChangeReturn,
    gst_element_get_state: unsafe extern "C" fn(*mut c_void, *mut GstState, *mut GstState, GstClockTime) -> GstStateChangeReturn,
    gst_element_query_position: unsafe extern "C" fn(*mut c_void, GstFormat, *mut i64) -> Gboolean,
    gst_element_query_duration: unsafe extern "C" fn(*mut c_void, GstFormat, *mut i64) -> Gboolean,
    gst_element_seek_simple: unsafe extern "C" fn(*mut c_void, GstFormat, GstSeekFlags, i64) -> Gboolean,
    gst_element_get_bus: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    gst_bus_timed_pop_filtered: unsafe extern "C" fn(*mut c_void, GstClockTime, GstMessageType) -> *mut c_void,
    gst_bus_set_flushing: unsafe extern "C" fn(*mut c_void, Gboolean),
    gst_message_parse_error: unsafe extern "C" fn(*mut c_void, *mut *mut GError, *mut *mut c_char),
    gst_message_get_structure: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    gst_object_unref: unsafe extern "C" fn(*mut c_void),
    gst_mini_object_unref: unsafe extern "C" fn(*mut c_void),
    gst_sample_unref: unsafe extern "C" fn(*mut c_void),
    gst_sample_get_buffer: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    gst_sample_get_caps: unsafe extern "C" fn(*mut c_void) -> *mut c_void,
    gst_caps_get_structure: unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void,
    gst_structure_get_int: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_int) -> Gboolean,
    gst_buffer_map: unsafe extern "C" fn(*mut c_void, *mut GstMapInfo, GstMapFlags) -> Gboolean,
    gst_buffer_unmap: unsafe extern "C" fn(*mut c_void, *mut GstMapInfo),
    gst_buffer_new_wrapped_full: unsafe extern "C" fn(u32, *mut c_void, usize, usize, usize, *mut c_void, *mut c_void) -> *mut c_void,
    gst_registry_get: unsafe extern "C" fn() -> *mut c_void,
    gst_registry_lookup_feature: unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void,
    gst_plugin_feature_set_rank: unsafe extern "C" fn(*mut c_void, GstRank),
    gst_util_set_object_arg: unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char),
    g_object_set: unsafe extern "C" fn(*mut c_void, *const c_char, ...),
    g_signal_connect_data: unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void, *mut c_void, *mut c_void, c_int) -> u64,
    g_error_free: unsafe extern "C" fn(*mut GError),
    g_free: unsafe extern "C" fn(*mut c_void),
    // libgstapp
    gst_app_src_set_stream_type: unsafe extern "C" fn(*mut c_void, c_int),
    gst_app_src_set_size: unsafe extern "C" fn(*mut c_void, i64),
    gst_app_src_set_max_bytes: unsafe extern "C" fn(*mut c_void, u64),
    gst_app_src_push_buffer: unsafe extern "C" fn(*mut c_void, *mut c_void) -> GstFlowReturn,
    gst_app_src_end_of_stream: unsafe extern "C" fn(*mut c_void) -> GstFlowReturn,
    gst_app_sink_try_pull_sample: unsafe extern "C" fn(*mut c_void, GstClockTime) -> *mut c_void,
    gst_app_sink_try_pull_preroll: unsafe extern "C" fn(*mut c_void, GstClockTime) -> *mut c_void,
}

fn lib() -> Result<&'static Gst, String> {
    static LIB: OnceLock<Result<Gst, String>> = OnceLock::new();
    LIB.get_or_init(load).as_ref().map_err(Clone::clone)
}

/// Resolve one symbol, or name it in the error: a GStreamer too old for this build says so
/// instead of crashing.
macro_rules! sym {
    ($table:ident, $name:literal, $ty:ty) => {{
        // SAFETY: `$table` is a handle `dlopen` returned and kept for the process's life, so a
        // symbol pointer it gives stays valid; the soname pins the 1.x ABI the signature assumes.
        let p = unsafe { dlsym($table, concat!($name, "\0").as_ptr().cast()) };
        if p.is_null() {
            return Err(format!("GStreamer is missing {}", $name));
        }
        // SAFETY: `dlsym` returns a function's address for the signature `$ty` declares; a
        // function pointer and a data pointer are both pointer-sized.
        unsafe { std::mem::transmute::<*mut c_void, $ty>(p) }
    }};
}

fn load() -> Result<Gst, String> {
    // SAFETY: `dlopen` of a system library by soname. The handles live in this table for the
    // process's life and are never `dlclose`d, so every resolved pointer stays valid.
    let gst = unsafe { dlopen(c"libgstreamer-1.0.so.0".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if gst.is_null() {
        return Err("GStreamer isn't installed (libgstreamer-1.0.so.0)".into());
    }
    // libgstapp links libgstreamer and GObject, so `g_object_set` and `g_signal_connect_data`
    // resolve from either handle without opening a third library.
    // SAFETY: as above.
    let app = unsafe { dlopen(c"libgstapp-1.0.so.0".as_ptr(), libc::RTLD_LAZY | libc::RTLD_LOCAL) };
    if app.is_null() {
        return Err("GStreamer's application library isn't installed (libgstapp-1.0.so.0)".into());
    }
    Ok(Gst {
        gst_init_check: sym!(gst, "gst_init_check", unsafe extern "C" fn(*mut c_int, *mut *mut *mut c_char, *mut *mut GError) -> Gboolean),
        gst_element_factory_make: sym!(gst, "gst_element_factory_make", unsafe extern "C" fn(*const c_char, *const c_char) -> *mut c_void),
        gst_parse_bin_from_description: sym!(gst, "gst_parse_bin_from_description", unsafe extern "C" fn(*const c_char, Gboolean, *mut *mut GError) -> *mut c_void),
        gst_bin_get_by_name: sym!(gst, "gst_bin_get_by_name", unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void),
        gst_element_get_factory: sym!(gst, "gst_element_get_factory", unsafe extern "C" fn(*mut c_void) -> *mut c_void),
        gst_object_get_name: sym!(gst, "gst_object_get_name", unsafe extern "C" fn(*mut c_void) -> *mut c_char),
        gst_element_set_state: sym!(gst, "gst_element_set_state", unsafe extern "C" fn(*mut c_void, GstState) -> GstStateChangeReturn),
        gst_element_get_state: sym!(gst, "gst_element_get_state", unsafe extern "C" fn(*mut c_void, *mut GstState, *mut GstState, GstClockTime) -> GstStateChangeReturn),
        gst_element_query_position: sym!(gst, "gst_element_query_position", unsafe extern "C" fn(*mut c_void, GstFormat, *mut i64) -> Gboolean),
        gst_element_query_duration: sym!(gst, "gst_element_query_duration", unsafe extern "C" fn(*mut c_void, GstFormat, *mut i64) -> Gboolean),
        gst_element_seek_simple: sym!(gst, "gst_element_seek_simple", unsafe extern "C" fn(*mut c_void, GstFormat, GstSeekFlags, i64) -> Gboolean),
        gst_element_get_bus: sym!(gst, "gst_element_get_bus", unsafe extern "C" fn(*mut c_void) -> *mut c_void),
        gst_bus_timed_pop_filtered: sym!(gst, "gst_bus_timed_pop_filtered", unsafe extern "C" fn(*mut c_void, GstClockTime, GstMessageType) -> *mut c_void),
        gst_bus_set_flushing: sym!(gst, "gst_bus_set_flushing", unsafe extern "C" fn(*mut c_void, Gboolean)),
        gst_message_parse_error: sym!(gst, "gst_message_parse_error", unsafe extern "C" fn(*mut c_void, *mut *mut GError, *mut *mut c_char)),
        gst_message_get_structure: sym!(gst, "gst_message_get_structure", unsafe extern "C" fn(*mut c_void) -> *mut c_void),
        gst_object_unref: sym!(gst, "gst_object_unref", unsafe extern "C" fn(*mut c_void)),
        gst_mini_object_unref: sym!(gst, "gst_mini_object_unref", unsafe extern "C" fn(*mut c_void)),
        gst_sample_unref: sym!(app, "gst_sample_unref", unsafe extern "C" fn(*mut c_void)),
        gst_sample_get_buffer: sym!(gst, "gst_sample_get_buffer", unsafe extern "C" fn(*mut c_void) -> *mut c_void),
        gst_sample_get_caps: sym!(gst, "gst_sample_get_caps", unsafe extern "C" fn(*mut c_void) -> *mut c_void),
        gst_caps_get_structure: sym!(gst, "gst_caps_get_structure", unsafe extern "C" fn(*mut c_void, u32) -> *mut c_void),
        gst_structure_get_int: sym!(gst, "gst_structure_get_int", unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_int) -> Gboolean),
        gst_buffer_map: sym!(gst, "gst_buffer_map", unsafe extern "C" fn(*mut c_void, *mut GstMapInfo, GstMapFlags) -> Gboolean),
        gst_buffer_unmap: sym!(gst, "gst_buffer_unmap", unsafe extern "C" fn(*mut c_void, *mut GstMapInfo)),
        gst_buffer_new_wrapped_full: sym!(gst, "gst_buffer_new_wrapped_full", unsafe extern "C" fn(u32, *mut c_void, usize, usize, usize, *mut c_void, *mut c_void) -> *mut c_void),
        gst_registry_get: sym!(gst, "gst_registry_get", unsafe extern "C" fn() -> *mut c_void),
        gst_registry_lookup_feature: sym!(gst, "gst_registry_lookup_feature", unsafe extern "C" fn(*mut c_void, *const c_char) -> *mut c_void),
        gst_plugin_feature_set_rank: sym!(gst, "gst_plugin_feature_set_rank", unsafe extern "C" fn(*mut c_void, GstRank)),
        gst_util_set_object_arg: sym!(gst, "gst_util_set_object_arg", unsafe extern "C" fn(*mut c_void, *const c_char, *const c_char)),
        g_object_set: sym!(gst, "g_object_set", unsafe extern "C" fn(*mut c_void, *const c_char, ...)),
        g_signal_connect_data: sym!(gst, "g_signal_connect_data", unsafe extern "C" fn(*mut c_void, *const c_char, *mut c_void, *mut c_void, *mut c_void, c_int) -> u64),
        g_error_free: sym!(gst, "g_error_free", unsafe extern "C" fn(*mut GError)),
        g_free: sym!(gst, "g_free", unsafe extern "C" fn(*mut c_void)),
        gst_app_src_set_stream_type: sym!(app, "gst_app_src_set_stream_type", unsafe extern "C" fn(*mut c_void, c_int)),
        gst_app_src_set_size: sym!(app, "gst_app_src_set_size", unsafe extern "C" fn(*mut c_void, i64)),
        gst_app_src_set_max_bytes: sym!(app, "gst_app_src_set_max_bytes", unsafe extern "C" fn(*mut c_void, u64)),
        gst_app_src_push_buffer: sym!(app, "gst_app_src_push_buffer", unsafe extern "C" fn(*mut c_void, *mut c_void) -> GstFlowReturn),
        gst_app_src_end_of_stream: sym!(app, "gst_app_src_end_of_stream", unsafe extern "C" fn(*mut c_void) -> GstFlowReturn),
        gst_app_sink_try_pull_sample: sym!(app, "gst_app_sink_try_pull_sample", unsafe extern "C" fn(*mut c_void, GstClockTime) -> *mut c_void),
        gst_app_sink_try_pull_preroll: sym!(app, "gst_app_sink_try_pull_preroll", unsafe extern "C" fn(*mut c_void, GstClockTime) -> *mut c_void),
    })
}

/// `gst_init_check` once per process, then the CPU-only ranking. The first playback pays the
/// plugin registry scan (tens to a few hundred milliseconds on a cold cache), which is why it
/// happens on the media thread and never in a frame.
fn init(gst: &'static Gst) -> Result<(), String> {
    static INIT: OnceLock<Result<(), String>> = OnceLock::new();
    match INIT.get_or_init(|| {
        let mut err: *mut GError = std::ptr::null_mut();
        // SAFETY: `gst_init_check` accepts a null `argc`/`argv`; `err` is written only on
        // failure and freed here.
        let ok = unsafe { (gst.gst_init_check)(std::ptr::null_mut(), std::ptr::null_mut(), &mut err) };
        if ok == 0 {
            let message = if err.is_null() {
                "GStreamer couldn't start".to_string()
            } else {
                // SAFETY: on failure `err` is a GError the library allocated, with a
                // NUL-terminated message; the words are copied before it is freed.
                let text = unsafe { std::ffi::CStr::from_ptr((*err).message) }.to_string_lossy().into_owned();
                // SAFETY: `err` came from `gst_init_check` and is owned here.
                unsafe { (gst.g_error_free)(err) };
                format!("GStreamer couldn't start: {text}")
            };
            return Err(message);
        }
        // SAFETY: the registry is a process singleton owned by GStreamer; every feature looked up
        // is borrowed from it (and referenced while used), and a rank is a plain integer.
        unsafe {
            let registry = (gst.gst_registry_get)();
            if !registry.is_null() {
                for name in HARDWARE_DECODERS {
                    let feature = (gst.gst_registry_lookup_feature)(registry, name.as_ptr());
                    if !feature.is_null() {
                        (gst.gst_plugin_feature_set_rank)(feature, GST_RANK_NONE);
                        (gst.gst_object_unref)(feature);
                    }
                }
            }
        }
        Ok(())
    }) {
        Ok(()) => Ok(()),
        Err(message) => Err(message.clone()),
    }
}

/// What the window asks the pipeline's thread to do.
enum Cmd {
    Play,
    Pause,
    Seek { seconds: f64, exact: bool },
    Volume(f32),
    Mute(bool),
}

/// One clip's shared state: what the window reads, and what the media thread writes.
struct Inner {
    surface: rune::NativeSurface,
    state: Mutex<ClipState>,
    /// The state the last [`ClipBackend::poll`] reported, for the transition test.
    last: Mutex<ClipState>,
    waker: Mutex<Option<rune::Waker>>,
    duration: Mutex<Option<f64>>,
    natural: Mutex<Option<(u32, u32)>>,
    time: Mutex<f64>,
    looping: AtomicBool,
    /// The volume and mute last asked for, applied when the pipeline opens.
    volume: AtomicU64,
    muted: AtomicBool,
    /// The next frame's id (a repeat of the same id is not a new picture).
    frame: AtomicU64,
    cmds: Mutex<Option<Sender<Cmd>>>,
    stop: AtomicBool,
}

impl Inner {
    fn new() -> Self {
        Self {
            surface: rune::NativeSurface::new(),
            state: Mutex::new(ClipState::Loading),
            last: Mutex::new(ClipState::Loading),
            waker: Mutex::new(None),
            duration: Mutex::new(None),
            natural: Mutex::new(None),
            time: Mutex::new(0.0),
            looping: AtomicBool::new(false),
            volume: AtomicU64::new(1.0f32.to_bits() as u64),
            muted: AtomicBool::new(false),
            frame: AtomicU64::new(1),
            cmds: Mutex::new(None),
            stop: AtomicBool::new(false),
        }
    }

    fn wake(&self) {
        if let Some(waker) = self.waker.lock().unwrap_or_else(PoisonError::into_inner).clone() {
            waker();
        }
    }

    fn set_state(&self, state: ClipState) {
        let mut held = self.state.lock().unwrap_or_else(PoisonError::into_inner);
        if *held == state {
            return;
        }
        *held = state;
        drop(held);
        self.wake();
    }

    fn fail(&self, message: impl Into<String>) {
        self.set_state(ClipState::Failed(message.into()));
    }

    fn command(&self, cmd: Cmd) {
        if let Some(tx) = self.cmds.lock().unwrap_or_else(PoisonError::into_inner).as_ref() {
            let _ = tx.send(cmd);
        }
    }

    /// Stop the media thread and wait for it: called when the last handle is let go.
    fn shutdown(&self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(tx) = self.cmds.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = tx.send(Cmd::Pause);
        }
    }
}

/// A Linux clip: GStreamer on its own thread, frames into a `NativeSurface`.
#[derive(Clone)]
pub struct GstClip {
    handle: Arc<Handle>,
}

/// The handle whose last drop shuts the thread down. The thread itself holds an `Arc<Inner>`, so
/// `Inner` can't be what notices the last handle go: that would deadlock waiting on itself.
struct Handle {
    inner: Arc<Inner>,
    thread: Mutex<Option<std::thread::JoinHandle<()>>>,
}

impl Drop for Handle {
    fn drop(&mut self) {
        self.inner.shutdown();
        if let Some(thread) = self.thread.lock().unwrap_or_else(PoisonError::into_inner).take() {
            let _ = thread.join();
        }
    }
}

impl GstClip {
    pub fn open(source: ClipSource) -> Result<Self, String> {
        let inner = Arc::new(Inner::new());
        let (tx, rx) = channel();
        *inner.cmds.lock().unwrap_or_else(PoisonError::into_inner) = Some(tx);
        let thread_inner = inner.clone();
        // A media thread of its own: `gst_init`'s registry scan, the pipeline's bus and the
        // decoder never touch the window's thread.
        let thread = std::thread::Builder::new()
            .name("media".into())
            .spawn(move || run(thread_inner, source, rx))
            .map_err(|e| format!("no thread for the media player: {e}"))?;
        Ok(Self { handle: Arc::new(Handle { inner, thread: Mutex::new(Some(thread)) }) })
    }

    fn inner(&self) -> &Inner {
        &self.handle.inner
    }
}

impl ClipBackend for GstClip {
    fn play(&mut self) {
        self.inner().command(Cmd::Play);
    }

    fn pause(&mut self) {
        self.inner().command(Cmd::Pause);
    }

    fn seek(&mut self, seconds: f64, exact: bool) {
        if seconds.is_finite() && seconds >= 0.0 {
            self.inner().command(Cmd::Seek { seconds, exact });
        }
    }

    fn set_volume(&mut self, volume: f32) {
        let volume = volume.clamp(0.0, 1.0);
        self.inner().volume.store(volume.to_bits() as u64, Ordering::Relaxed);
        self.inner().command(Cmd::Volume(volume));
    }

    fn set_muted(&mut self, muted: bool) {
        self.inner().muted.store(muted, Ordering::Relaxed);
        self.inner().command(Cmd::Mute(muted));
    }

    fn set_looping(&mut self, looping: bool) {
        self.inner().looping.store(looping, Ordering::Relaxed);
    }

    fn state(&self) -> ClipState {
        self.inner().state.lock().unwrap_or_else(PoisonError::into_inner).clone()
    }

    fn time(&self) -> f64 {
        *self.inner().time.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn duration(&self) -> Option<f64> {
        *self.inner().duration.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn natural_size(&self) -> Option<(u32, u32)> {
        *self.inner().natural.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn surface(&self) -> Option<rune::NativeSurface> {
        Some(self.inner().surface.clone())
    }

    fn set_waker(&self, waker: rune::Waker) {
        // The surface's own waker wakes the window when a frame lands; the clip's when the state
        // changes (loaded, ended, failed).
        self.inner().surface.set_waker(waker.clone());
        *self.inner().waker.lock().unwrap_or_else(PoisonError::into_inner) = Some(waker);
    }

    fn poll(&mut self) -> bool {
        let now = self.state();
        let mut last = self.inner().last.lock().unwrap_or_else(PoisonError::into_inner);
        if *last == now {
            return false;
        }
        *last = now;
        true
    }
}

/// One pipeline's shared context: what its callbacks need.
struct StreamCtx {
    gst: &'static Gst,
    inner: Arc<Inner>,
    stream: Arc<MediaStream>,
    /// The `appsrc` playbin made for `appsrc://`, once `source-setup` has handed it over.
    src: AtomicU64,
    /// The video branch's `appsink`, from the sink bin built in [`build`].
    video: AtomicU64,
    /// The byte the demuxer next needs, and the lock that keeps a `need-data` push and a
    /// concurrent `seek-data` from interleaving: two streaming threads can call them, and a lost
    /// seek would serve bytes at the wrong offset.
    offset: Mutex<u64>,
}

/// A running pipeline; dropped at the end of a run (state NULL, then every reference released).
struct Pipeline {
    gst: &'static Gst,
    play: *mut c_void,
    bus: *mut c_void,
    /// The appsink reference this thread holds (playbin owns the bin that contains it).
    video: *mut c_void,
    ctx: Arc<StreamCtx>,
}

impl Drop for Pipeline {
    fn drop(&mut self) {
        // SAFETY: every pointer is one this run created and still owns; setting NULL first stops
        // the streaming threads, and playbin owns its children, so unref'ing it releases them
        // (and runs the callbacks' destroy notifies, dropping their `Arc<StreamCtx>`s).
        unsafe {
            (self.gst.gst_bus_set_flushing)(self.bus, 1);
            (self.gst.gst_element_set_state)(self.play, GST_STATE_NULL);
            (self.gst.gst_object_unref)(self.bus);
            (self.gst.gst_object_unref)(self.play);
            if !self.video.is_null() {
                (self.gst.gst_object_unref)(self.video);
            }
        }
    }
}

/// What the media thread does next after one run of a pipeline.
enum Next {
    Finished,
    Restart { seconds: f64, play: bool },
}

/// The media thread: one pipeline at a time, rebuilt only when a clip must start over after its
/// end (a replay the window asked for, or a seek a finished pipeline wouldn't take).
fn run(inner: Arc<Inner>, source: ClipSource, rx: Receiver<Cmd>) {
    let gst = match lib() {
        Ok(gst) => gst,
        Err(e) => return inner.fail(e),
    };
    if let Err(e) = init(gst) {
        return inner.fail(e);
    }
    let mut at = 0.0;
    let mut play = false;
    loop {
        if inner.stop.load(Ordering::Relaxed) {
            return;
        }
        let mut pipeline = match build(gst, &inner, &source) {
            Ok(pipeline) => pipeline,
            Err(e) => return inner.fail(e),
        };
        match drive(gst, &inner, &mut pipeline, &rx, at, play) {
            Ok(Next::Finished) => return,
            Ok(Next::Restart { seconds, play: again }) => {
                at = seconds;
                play = again;
            }
            Err(e) => return inner.fail(e),
        }
    }
}
/// Build one `playbin` around the clip's bytes: our frames-only video sink, its own audio sink,
/// and an `appsrc` it starts before the sinks (the ordering a hand-wired bin gets wrong).
fn build(gst: &'static Gst, inner: &Arc<Inner>, source: &ClipSource) -> Result<Pipeline, String> {
    let ctx = Arc::new(StreamCtx {
        gst,
        inner: inner.clone(),
        stream: source.stream.clone(),
        src: AtomicU64::new(0),
        video: AtomicU64::new(0),
        offset: Mutex::new(0),
    });
    // SAFETY: every call allocates and hands back a new reference; each is null-checked, and what
    // is created is owned by playbin (our sinks included, once set on it) or by `Pipeline`.
    unsafe {
        let play = (gst.gst_element_factory_make)(c"playbin".as_ptr(), c"play".as_ptr());
        if play.is_null() {
            return Err("GStreamer is missing playbin".into());
        }
        // The video sink is ours: BGRA frames into an `appsink`, `sync` so the picture follows the
        // pipeline's clock, two buffers that drop rather than grow so a slow frame never lags the
        // sound. Nothing here opens a display or a GPU.
        let mut err: *mut GError = std::ptr::null_mut();
        let sink = (gst.gst_parse_bin_from_description)(c"videoconvert ! video/x-raw,format=BGRA ! appsink name=vsink sync=true max-buffers=2 drop=true".as_ptr(), 1, &mut err);
        if sink.is_null() {
            (gst.gst_object_unref)(play);
            let text = take_error(gst, err);
            return Err(if text.is_empty() { "GStreamer couldn't make the video sink".to_string() } else { text });
        }
        // Our reference to the appsink inside it, for pulling frames.
        let video = (gst.gst_bin_get_by_name)(sink, c"vsink".as_ptr());
        // playbin takes the sink bin (and its floating reference) with the property.
        (gst.g_object_set)(play, c"video-sink".as_ptr(), sink, std::ptr::null::<c_char>());
        (gst.g_object_set)(play, c"uri".as_ptr(), c"appsrc://".as_ptr(), std::ptr::null::<c_char>());
        (gst.g_object_set)(play, c"flags".as_ptr(), PLAY_FLAGS, std::ptr::null::<c_char>());
        let ctx_ptr = Arc::into_raw(ctx.clone()) as *mut c_void;
        // SAFETY: the handler's C signature is playbin's `source-setup` signal (`(GstElement*,
        // GstElement*, gpointer)`), and `ctx_ptr` is a strong reference handed to the destroy
        // notify.
        (gst.g_signal_connect_data)(play, c"source-setup".as_ptr(), on_source_setup as *mut c_void, ctx_ptr, drop_ctx as *mut c_void, 0);

        let bus = (gst.gst_element_get_bus)(play);
        if bus.is_null() {
            (gst.gst_object_unref)(play);
            return Err("GStreamer couldn't get the pipeline's bus".into());
        }
        ctx.video.store(video as u64, Ordering::Relaxed);
        let pipeline = Pipeline { gst, play, bus, video, ctx: ctx.clone() };
        // Prepare, not play: the sinks preroll from the bytes `need-data` serves, and the clip is
        // silent and still until the machine plays it.
        (gst.gst_element_set_state)(play, GST_STATE_PAUSED);
        Ok(pipeline)
    }
}

/// playbin's `source-setup`: the `appsrc` behind `appsrc://`, given the stream's exact size and
/// the callbacks that serve it.
unsafe extern "C" fn on_source_setup(_play: *mut c_void, source: *mut c_void, data: *mut c_void) {
    if source.is_null() || data.is_null() {
        return;
    }
    // SAFETY: as in `on_source_setup`'s caller: `data` is the `Arc<StreamCtx>` passed with the
    // signal and outlives this call.
    let ctx = unsafe { &*(data as *const StreamCtx) };
    let gst = ctx.gst;
    // SAFETY: `source` is the element playbin made for `appsrc://`; its factory is a registry
    // feature whose name is the factory's ("appsrc"), a `g_strdup`'d string owned here.
    let is_appsrc = unsafe {
        let factory = (gst.gst_element_get_factory)(source);
        if factory.is_null() {
            false
        } else {
            let name = (gst.gst_object_get_name)(factory);
            let matches = !name.is_null() && std::ffi::CStr::from_ptr(name).to_bytes() == b"appsrc";
            (gst.g_free)(name as *mut c_void);
            matches
        }
    };
    if !is_appsrc {
        return;
    }
    // SAFETY: `source` is an appsrc; the properties are a stream type, a byte size, a byte
    // format, an unlimited queue and a non-blocking push, all terminated by a null name.
    unsafe {
        (gst.gst_app_src_set_stream_type)(source, GST_APP_STREAM_TYPE_RANDOM_ACCESS);
        (gst.gst_app_src_set_size)(source, ctx.stream.len() as i64);
        (gst.gst_app_src_set_max_bytes)(source, 0);
        (gst.gst_util_set_object_arg)(source, c"format".as_ptr(), c"bytes".as_ptr());
        (gst.g_object_set)(source, c"block".as_ptr(), 0 as c_int, std::ptr::null::<c_char>());
    }
    ctx.src.store(source as u64, Ordering::Relaxed);
    // Two more strong references, one per connection, released by each destroy notify.
    for (signal, handler) in [(c"need-data", on_need_data as *mut c_void), (c"seek-data", on_seek_data as *mut c_void)] {
        // SAFETY: `data` is the live `Arc<StreamCtx>` this connection was made from, so its
        // count can be raised before a second owner (this connection) takes it; the destroy
        // notify drops exactly that reference.
        unsafe { Arc::increment_strong_count(data as *const StreamCtx) };
        // SAFETY: the handlers' C signatures are GstAppSrc's `need-data` (`(GstAppSrc*, guint,
        // gpointer)`) and `seek-data` (`(GstAppSrc*, guint64, gpointer) -> gboolean`), and `data`
        // is a strong reference handed to the destroy notify.
        unsafe { (gst.g_signal_connect_data)(source, signal.as_ptr(), handler, data, drop_ctx as *mut c_void, 0) };
    }
}

fn drive(gst: &'static Gst, inner: &Arc<Inner>, pipeline: &mut Pipeline, rx: &Receiver<Cmd>, at: f64, autoplay: bool) -> Result<Next, String> {
    let play = pipeline.play;
    let mut playing = false;
    let mut ended = false;
    let mut ready = false;
    if autoplay {
        // SAFETY: `play` is a live pipeline owned by this thread.
        unsafe { (gst.gst_element_set_state)(play, GST_STATE_PLAYING) };
        playing = true;
    }
    // A bus wait is the only clock this thread has: 10 ms while it must answer a scrub quickly,
    // 20 ms while paused (still responsive, and an idle clip doesn't wake a core 50 times a
    // second).
    let mut waiting: GstClockTime = 10 * 1_000_000;
    let started = std::time::Instant::now();
    loop {
        if inner.stop.load(Ordering::Relaxed) {
            return Ok(Next::Finished);
        }
        loop {
            match rx.try_recv() {
                Ok(Cmd::Play) => {
                    if ended {
                        // A finished pipeline keeps its end flag inside appsrc; start the clip over
                        // rather than depend on a seek clearing it.
                        return Ok(Next::Restart { seconds: 0.0, play: true });
                    }
                    // SAFETY: `play` is a live pipeline owned by this thread.
                    unsafe { (gst.gst_element_set_state)(play, GST_STATE_PLAYING) };
                    playing = true;
                    waiting = 10 * 1_000_000;
                    if ready {
                        inner.set_state(ClipState::Playing);
                    }
                }
                Ok(Cmd::Pause) => {
                    // SAFETY: as above.
                    unsafe { (gst.gst_element_set_state)(play, GST_STATE_PAUSED) };
                    playing = false;
                    waiting = 20 * 1_000_000;
                    if ready && !ended {
                        inner.set_state(ClipState::Paused);
                    }
                }
                Ok(Cmd::Seek { seconds, exact }) => {
                    // A flushing seek drops what was queued and repositions the demuxer; a scrub
                    // asks for the nearest keyframe rather than a decode.
                    let flags = GST_SEEK_FLAG_FLUSH | if exact { GST_SEEK_FLAG_ACCURATE } else { GST_SEEK_FLAG_KEY_UNIT };
                    // SAFETY: the pipeline is live and owned by this thread.
                    let ok = unsafe { (gst.gst_element_seek_simple)(play, GST_FORMAT_TIME, flags, seconds_to_ns(seconds)) };
                    if ok == 0 {
                        // Nothing to seek in yet (or a finished pipeline): start over there.
                        return Ok(Next::Restart { seconds, play: playing });
                    }
                    *inner.time.lock().unwrap_or_else(PoisonError::into_inner) = seconds;
                    if ended {
                        ended = false;
                        if playing {
                            // SAFETY: as above; the flush handed the pipeline new data to play.
                            unsafe { (gst.gst_element_set_state)(play, GST_STATE_PLAYING) };
                        }
                    }
                }
                Ok(Cmd::Volume(v)) => {
                    // SAFETY: "volume" is playbin's own 0..10 double property (its soft volume
                    // element), with the argument list terminated by a null name.
                    unsafe { (gst.g_object_set)(play, c"volume".as_ptr(), v as f64, std::ptr::null::<c_char>()) };
                }
                Ok(Cmd::Mute(muted)) => {
                    // SAFETY: as above; "mute" is a gboolean property.
                    unsafe { (gst.g_object_set)(play, c"mute".as_ptr(), c_int::from(muted), std::ptr::null::<c_char>()) };
                }
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return Ok(Next::Finished),
            }
        }

        // SAFETY: the bus belongs to this thread's pipeline; the message is a new reference,
        // released below on every path.
        //
        // Only errors and end-of-stream are asked for, and they are told apart by the library,
        // not by reading a struct: an error carries a `GstStructure` (`GstMessageError`), an
        // end-of-stream message has none. `GstMessage`'s own `type` field sits after the private
        // `GstMiniObject` head, whose size is not part of the public ABI, so nothing here reads
        // it. Readiness comes from the element state below, not from `async-done`.
        let msg = unsafe { (gst.gst_bus_timed_pop_filtered)(pipeline.bus, waiting, GST_MESSAGE_ERROR | GST_MESSAGE_EOS) };
        if !msg.is_null() {
            // SAFETY: `msg` is a GstMessage this call owns; `get_structure` borrows from it.
            let structure = unsafe { (gst.gst_message_get_structure)(msg) };
            let mut next = None;
            if !structure.is_null() {
                let text = error_text(gst, msg);
                // SAFETY: the message is owned here.
                unsafe { (gst.gst_mini_object_unref)(msg) };
                return Err(text);
            } else if inner.looping.load(Ordering::Relaxed) {
                // The window asked for a loop: flush back to the start and keep going. A
                // subsection loop is the playback machine's call (it seeks), so this only ever
                // wraps the whole clip.
                // SAFETY: the pipeline is live and owned by this thread.
                let ok = unsafe { (gst.gst_element_seek_simple)(play, GST_FORMAT_TIME, GST_SEEK_FLAG_FLUSH, 0) };
                if ok == 0 {
                    next = Some(Next::Restart { seconds: 0.0, play: true });
                } else {
                    *inner.time.lock().unwrap_or_else(PoisonError::into_inner) = 0.0;
                }
            } else {
                ended = true;
                playing = false;
                inner.set_state(ClipState::Ended);
            }
            // SAFETY: the message is owned here and released exactly once.
            unsafe { (gst.gst_mini_object_unref)(msg) };
            if let Some(next) = next {
                return Ok(next);
            }
        }

        drain_samples(gst, &pipeline.ctx);

        if !ready {
            // Open when there is something to show or to time: a picture in the sink, or a
            // prerolled pipeline that knows its duration. The state alone is not enough: a
            // machine with no audio device leaves playbin's audio sink waiting forever (no error,
            // no preroll), while the video already flows — the clip must still open and play its
            // picture.
            let mut state: GstState = 0;
            // SAFETY: `play` is live; a zero timeout makes this a non-blocking query.
            let prerolled = unsafe { (gst.gst_element_get_state)(play, &mut state, std::ptr::null_mut(), 0) } == GST_STATE_CHANGE_SUCCESS && state >= GST_STATE_PAUSED;
            let shown = inner.natural.lock().unwrap_or_else(PoisonError::into_inner).is_some();
            let timed = inner.duration.lock().unwrap_or_else(PoisonError::into_inner).is_some();
            let late = started.elapsed() > std::time::Duration::from_secs(2);
            if (prerolled && timed) || shown || late {
                if !shown && !timed {
                    // Two seconds and neither a picture nor a length: nothing here can play.
                    return Err("the clip didn't open".into());
                }
                ready = true;
                if at > 0.0 {
                    // A replay (or a seek that landed before the pipeline could take it) starts
                    // where it was asked to, now that there is something to seek in.
                    // SAFETY: the pipeline is prerolled and owned by this thread.
                    unsafe { (gst.gst_element_seek_simple)(play, GST_FORMAT_TIME, GST_SEEK_FLAG_FLUSH | GST_SEEK_FLAG_ACCURATE, seconds_to_ns(at)) };
                    *inner.time.lock().unwrap_or_else(PoisonError::into_inner) = at;
                }
                inner.set_state(if playing { ClipState::Playing } else { ClipState::Ready });
            }
        }

        // The duration is asked for until it is known: a demuxer may not have it at preroll, and
        // the transport needs it before the clip is reported open.
        let mut duration: i64 = 0;
        // SAFETY: the pipeline is live; the query reads a clock time.
        if unsafe { (gst.gst_element_query_duration)(play, GST_FORMAT_TIME, &mut duration) } != 0 && duration > 0 {
            *inner.duration.lock().unwrap_or_else(PoisonError::into_inner) = Some(duration as f64 / 1e9);
        }

        let mut position: i64 = 0;
        // SAFETY: the pipeline is live; the query reads a clock time.
        if unsafe { (gst.gst_element_query_position)(play, GST_FORMAT_TIME, &mut position) } != 0 && position >= 0 {
            *inner.time.lock().unwrap_or_else(PoisonError::into_inner) = position as f64 / 1e9;
        }
    }
}

fn seconds_to_ns(seconds: f64) -> i64 {
    (seconds.max(0.0) * 1e9).min(i64::MAX as f64) as i64
}

/// Read a `GError` the library allocated, free it, and return its words.
fn take_error(gst: &'static Gst, err: *mut GError) -> String {
    if err.is_null() {
        return String::new();
    }
    // SAFETY: `err` is a GError the library allocated, with a NUL-terminated message; it is freed
    // once its words are copied.
    unsafe {
        let text = if (*err).message.is_null() { String::new() } else { std::ffi::CStr::from_ptr((*err).message).to_string_lossy().into_owned() };
        (gst.g_error_free)(err);
        text
    }
}

fn error_text(gst: &'static Gst, msg: *mut c_void) -> String {
    let mut err: *mut GError = std::ptr::null_mut();
    let mut debug: *mut c_char = std::ptr::null_mut();
    // SAFETY: `msg` is an ERROR message; both out-pointers are written by the parse.
    unsafe { (gst.gst_message_parse_error)(msg, &mut err, &mut debug) };
    let mut text = take_error(gst, err);
    if !debug.is_null() {
        // SAFETY: the debug string is a `g_strdup`'d C string owned here.
        unsafe {
            let detail = std::ffi::CStr::from_ptr(debug).to_string_lossy();
            if !detail.is_empty() {
                if !text.is_empty() {
                    text.push_str(" (");
                    text.push_str(&detail);
                    text.push(')');
                } else {
                    text.push_str(&detail);
                }
            }
            (gst.g_free)(debug as *mut c_void);
        }
    }
    if text.is_empty() {
        text = "the clip couldn't be decoded".into();
    }
    text
}

extern "C" fn drop_ctx(data: *mut c_void, _closure: *mut c_void) {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` came from `Arc::into_raw` of this exact `Arc<StreamCtx>`; the destroy notify
    // runs once per connection, when its element is destroyed.
    unsafe { drop(Arc::from_raw(data as *const StreamCtx)) };
}

/// `appsrc`'s `need-data`: push the next bytes from the document's stream, or its end.
unsafe extern "C" fn on_need_data(src: *mut c_void, length: u32, data: *mut c_void) {
    if data.is_null() {
        return;
    }
    // SAFETY: `data` is the `Arc<StreamCtx>` passed to `g_signal_connect_data`; it outlives the
    // element, hence this call.
    let ctx = unsafe { &*(data as *const StreamCtx) };
    let total = ctx.stream.len();
    // Held across the push so a seek that lands meanwhile is applied after these bytes, never
    // overwritten by them.
    let mut offset = ctx.offset.lock().unwrap_or_else(PoisonError::into_inner);
    if *offset >= total {
        // SAFETY: `src` is the appsrc this callback belongs to.
        unsafe { (ctx.gst.gst_app_src_end_of_stream)(src) };
        return;
    }
    let want = if length == 0 { 512 << 10 } else { (length as usize).min(512 << 10) };
    let want = want.min((total - *offset) as usize).max(1);
    let mut bytes = vec![0u8; want];
    let read = ctx.stream.read_at(*offset, &mut bytes);
    if read == 0 {
        // SAFETY: as above.
        unsafe { (ctx.gst.gst_app_src_end_of_stream)(src) };
        return;
    }
    let owner = Box::into_raw(Box::new(bytes));
    // SAFETY: the `Vec` is heap-allocated and never touched again, so its elements stay where they
    // are; `gst_buffer_new_wrapped_full` wraps `read` of them, and `drop_vec` frees the `Vec`.
    let buffer = unsafe { (ctx.gst.gst_buffer_new_wrapped_full)(0, (*owner).as_mut_ptr() as *mut c_void, read, 0, read, owner as *mut c_void, drop_vec as *mut c_void) };
    if buffer.is_null() {
        // SAFETY: the buffer wasn't made, so the chunk is ours to free.
        unsafe { drop(Box::from_raw(owner)) };
        return;
    }
    // SAFETY: `src` is this pipeline's appsrc; ownership of `buffer` passes to it.
    unsafe {
        if (ctx.gst.gst_app_src_push_buffer)(src, buffer) < GST_FLOW_OK {
            // The pipeline stopped taking data (a flush while it seeks): `seek-data` has moved
            // the offset, and the next need-data asks from there.
            return;
        }
    }
    *offset += read as u64;
}

/// `appsrc`'s `seek-data`: the demuxer wants another part of the stream (an MP4 reads its moov
/// from the end before its media from the start).
unsafe extern "C" fn on_seek_data(_src: *mut c_void, offset: u64, data: *mut c_void) -> Gboolean {
    if data.is_null() {
        return 0;
    }
    // SAFETY: as in `on_need_data`.
    let ctx = unsafe { &*(data as *const StreamCtx) };
    *ctx.offset.lock().unwrap_or_else(PoisonError::into_inner) = offset;
    1
}

/// `GDestroyNotify` for a buffer that wraps a chunk copied out of a spill file.
extern "C" fn drop_vec(data: *mut c_void) {
    if !data.is_null() {
        // SAFETY: `data` came from `Box::into_raw` of the `Box<Vec<u8>>` made for that chunk.
        unsafe { drop(Box::from_raw(data as *mut Vec<u8>)) };
    }
}

/// Pull the pictures the sink holds, into the clip's surface.
fn drain_samples(gst: &'static Gst, ctx: &StreamCtx) {
    let sink = ctx.video.load(Ordering::Relaxed) as *mut c_void;
    if sink.is_null() {
        return;
    }
    // While the pipeline is paused, the first picture waits as the sink's *preroll* sample, which
    // `pull_sample` never returns: take it so an opened clip shows its first frame before it
    // plays, and so a settled preroll can never hold the frame for good.
    loop {
        // SAFETY: `sink` is this pipeline's appsink; the sample is a new reference, consumed below.
        let sample = unsafe { (gst.gst_app_sink_try_pull_preroll)(sink, 0) };
        if sample.is_null() {
            break;
        }
        // SAFETY: as above.
        unsafe { push_sample(gst, ctx, sample) };
    }
    // Up to four a pass: a 60 Hz clip at a 10 ms bus wait never falls behind, and a queue of two
    // that drops keeps only what can be shown.
    for _ in 0..4 {
        // SAFETY: `sink` is this pipeline's appsink, alive while the pipeline is; the sample is a
        // new reference consumed by `push_sample`.
        let sample = unsafe { (gst.gst_app_sink_try_pull_sample)(sink, 0) };
        if sample.is_null() {
            return;
        }
        // SAFETY: `sample` is a new reference owned here.
        unsafe { push_sample(gst, ctx, sample) };
    }
}

/// A decoded frame is copied into RAM at 4 bytes a pixel; the budget keeps 8K and refuses a
/// container's declared 16K square, which would otherwise allocate 1 GiB per frame.
const MAX_FRAME_PIXELS: usize = 8192 * 8192;

fn frame_fits(width: usize, height: usize) -> bool {
    width > 0 && height > 0 && width <= 16384 && height <= 16384 && width.checked_mul(height).is_some_and(|px| px <= MAX_FRAME_PIXELS)
}

/// One decoded picture from the pipeline, copied as BGRA into the clip's surface.
///
/// SAFETY: `sample` must be a new reference straight from the sink, consumed here.
unsafe fn push_sample(gst: &'static Gst, ctx: &StreamCtx, sample: *mut c_void) {
    // SAFETY: `sample` is a live reference; the buffer and caps are borrowed from it for the
    // length of this call, and it is released before returning.
    unsafe {
        let caps = (gst.gst_sample_get_caps)(sample);
        let buffer = (gst.gst_sample_get_buffer)(sample);
        if !caps.is_null() && !buffer.is_null() {
            let structure = (gst.gst_caps_get_structure)(caps, 0);
            if !structure.is_null() {
                let (mut width, mut height): (c_int, c_int) = (0, 0);
                (gst.gst_structure_get_int)(structure, c"width".as_ptr(), &mut width);
                (gst.gst_structure_get_int)(structure, c"height".as_ptr(), &mut height);
                if width > 0 && height > 0 && frame_fits(width as usize, height as usize) {
                    let mut info: GstMapInfo = std::mem::zeroed();
                    if (gst.gst_buffer_map)(buffer, &mut info, GST_MAP_READ) != 0 {
                        let (w, h) = (width as usize, height as usize);
                        let row = w * 4;
                        // A buffer may pad its rows (`GstVideoMeta`); the mapped size then
                        // divides evenly by the height, so each row is copied at its own pitch.
                        let stride = if info.size.is_multiple_of(h) { info.size / h } else { row };
                        if !info.data.is_null() && stride >= row && info.size >= row * h {
                            let mut planes = vec![0u8; row * h];
                            for y in 0..h {
                                std::ptr::copy_nonoverlapping(info.data.add(y * stride), planes.as_mut_ptr().add(y * row), row);
                            }
                            let frame = rune::native_surface::ByteFrame {
                                width: width as u32,
                                height: height as u32,
                                format: rune::native_surface::Format::Bgra,
                                color: rune::native_surface::ColorInfo::default(),
                                planes: [planes, Vec::new()],
                            };
                            let id = ctx.inner.frame.fetch_add(1, Ordering::Relaxed);
                            if ctx.inner.surface.push_bytes(frame, id).is_ok() {
                                *ctx.inner.natural.lock().unwrap_or_else(PoisonError::into_inner) = Some((width as u32, height as u32));
                            }
                        }
                        (gst.gst_buffer_unmap)(buffer, &mut info);
                    }
                }
            }
        }
        (gst.gst_sample_unref)(sample);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// T03-F02: a container's declared size can't make the copy allocate a gigabyte a frame.
    /// 8K and 8192 square fit the budget; a 16K square does not.
    #[test]
    fn a_declared_frame_cannot_exceed_the_pixel_budget() {
        assert!(frame_fits(7680, 4320));
        assert!(frame_fits(8192, 8192));
        assert!(!frame_fits(16384, 16384));
        assert!(!frame_fits(0, 100));
    }

    /// Opt-in (`READER_GST_TEST=1`), because it needs the host's GStreamer, an encoder to make a
    /// three-frame clip and a moment of real time. It proves what a screenshot can't: the library
    /// loads, the registry is ranked CPU-only, a synthetic stream decodes into BGRA frames, and a
    /// finished clip starts again.
    #[test]
    fn gst_decodes_a_synthetic_stream() {
        if std::env::var_os("READER_GST_TEST").is_none() {
            return;
        }
        let path = std::env::temp_dir().join(format!("reader-gst-test-{}.mp4", std::process::id()));
        let made = std::process::Command::new("gst-launch-1.0")
            .args([
                "-q",
                "videotestsrc",
                "num-buffers=3",
                "pattern=smpte",
                "!",
                "video/x-raw,format=I420,width=64,height=48,framerate=10/1",
                "!",
                "x264enc",
                "!",
                "mp4mux",
                "!",
                "filesink",
            ])
            .arg(format!("location={}", path.display()))
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !made {
            eprintln!("skipping: no gst-launch-1.0 or x264enc to make a test clip");
            return;
        }
        let bytes = std::fs::read(&path).expect("the test clip");
        let _ = std::fs::remove_file(&path);
        let meta = reader_core::media::MediaMeta { mime: "video/mp4".into(), extension: "mp4".into(), kind: reader_core::media::MediaKind::Video, size: bytes.len() as u64 };
        let stream = Arc::new(MediaStream::from_vec(bytes, meta));
        let mut clip = GstClip::open(ClipSource::new(reader_core::media::MediaKind::Video, stream)).expect("a clip");
        clip.set_waker(Arc::new(|| {}));
        let started = std::time::Instant::now();
        clip.play();
        let mut got_frame = false;
        for _ in 0..400 {
            clip.poll();
            if clip.natural_size().is_some() && clip.duration().is_some() {
                got_frame = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(got_frame, "no first frame and duration; state {:?}", clip.state());
        eprintln!("gst: first frame and duration in {} ms", started.elapsed().as_millis());
        assert_eq!(clip.natural_size(), Some((64, 48)));
        assert!(clip.duration().is_some_and(|d| d > 0.0), "no duration; state {:?}", clip.state());
        // Play out, end, then start again: a replay must seek and play, not sit finished.
        let mut ended = false;
        for _ in 0..500 {
            clip.poll();
            if clip.state() == ClipState::Ended {
                ended = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(ended, "the clip never ended; state {:?}", clip.state());
        eprintln!("gst: end of stream in {} ms", started.elapsed().as_millis());
        clip.seek(0.0, true);
        clip.play();
        let mut again = false;
        for _ in 0..500 {
            clip.poll();
            if matches!(clip.state(), ClipState::Playing | ClipState::Ready) && clip.time() < 0.1 {
                again = true;
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(10));
        }
        assert!(again, "the clip didn't start again; state {:?}", clip.state());
        assert!(!matches!(clip.state(), ClipState::Failed(_)), "failed: {:?}", clip.state());
    }
}