//! A page's media through the C interface: what the page holds (one record a clip, dictionaries
//! only, nothing decoded), and the clip's bytes served where the player reads them.
//!
//! Listing is one coarse call per page (`reader_page_media`) giving an opaque `ReaderMediaList`
//! of fixed 72-byte records and one UTF-8 string buffer; `reader_page_media_flags` answers the
//! scroll path's only question (does this page have media?) without building a list. Bytes never
//! cross the interface as one array: `reader_media_stream_open` hands back a random-access stream
//! over the core's own backing (a window into the PDF for an unfiltered clip, a bounded decode in
//! RAM, or a private spill file when `/P /TF` allows), and `reader_media_stream_read_at` copies
//! just the bytes a player asks for. A caller-owned descriptor takes a whole clip only when it asks
//! for one (`reader_media_write_fd`, the save/share path).
//!
//! Records hold no pointers: strings are offsets into the list's bytes, so Swift reads them in
//! place and Kotlin reads the same bytes from a direct `ByteBuffer` (`jni.rs`). Every entry point
//! catches its panic; a bad argument is a status, never a crash.

use crate::*;
use reader_core::media::{self, MediaByteSource, MediaKind, MediaOrigin, MediaSource, PageMedia, TempFile};
use std::ffi::c_int;

/// The annotation the clip's bytes came from: `/Sound`.
pub const READER_MEDIA_SOUND: u32 = 1;
/// `/Movie`.
pub const READER_MEDIA_MOVIE: u32 = 2;
/// `/Screen` with a rendition.
pub const READER_MEDIA_SCREEN: u32 = 3;
/// `/RichMedia` (a PDF 2.0 media annotation, or a recovered legacy wrapper).
pub const READER_MEDIA_RICH: u32 = 4;
/// `/3D`: listed, never played (see `READER_MEDIA_PLAYABLE`).
pub const READER_MEDIA_3D: u32 = 5;

/// The bytes are in this file, so they can be streamed or written out.
pub const READER_MEDIA_EMBEDDED: u32 = 1;
/// The clip is a path or a URL the document names: reported, never opened, nothing to stream.
pub const READER_MEDIA_EXTERNAL: u32 = 2;
/// The annotation has a normal appearance (a poster the page renderer already draws).
pub const READER_MEDIA_HAS_POSTER: u32 = 4;
/// Hidden or NoView: it may still be an action's target, but takes no clicks.
pub const READER_MEDIA_HIDDEN: u32 = 8;
/// A video clip (its stream is a video container), not audio.
pub const READER_MEDIA_HAS_VIDEO: u32 = 16;
/// `reader_media_stream_open` will serve it: embedded bytes in a container that plays.
pub const READER_MEDIA_PLAYABLE: u32 = 32;
/// `/F` bit 4: its on-screen size doesn't scale with zoom.
pub const READER_MEDIA_NO_ZOOM: u32 = 64;
/// `/F` bit 5: it keeps its orientation on a rotated page.
pub const READER_MEDIA_NO_ROTATE: u32 = 128;

/// The stream's bytes are a window into the PDF's own buffer (no copy, no allocation): a player
/// that can map the file reads them with no copy at all.
pub const READER_MEDIA_STREAM_ZERO_COPY: u32 = 1;
/// The stream's bytes are in a private spill file (a compressed or encrypted clip larger than the
/// RAM cap, written only because `/P /TF` allowed it).
pub const READER_MEDIA_STREAM_SPILLED: u32 = 2;

/// One media annotation on a page: its place, what it is, and where its words are in the list's
/// string bytes. Fixed at 72 bytes on every shipped ABI (32-bit and 64-bit ARM and x86-64: a `u64`
/// is 8-byte aligned on each). `reader_media_record_size` is that size, for a runtime check.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderMedia {
    /// Its place in the page's `/Annots` (the index the editor and `reader_document_annots` use).
    pub index: u32,
    /// READER_MEDIA_SOUND, _MOVIE, _SCREEN, _RICH or _3D.
    pub kind: u32,
    /// READER_MEDIA_* flags.
    pub flags: u32,
    /// `/P /TF` (ISO 32000-1 Table 275): 0 Never, 1 Extract, 2 Access, 3 Always. A clip may be
    /// written to a private spill file only as far as this and the document's rights allow.
    pub temp_policy: u32,
    /// The clip's byte length when the file declares it (0: unknown; the stream says it exactly).
    pub size: u64,
    /// Page space, points from the displayed page's top-left (rotation and `/UserUnit` applied).
    pub rect: ReaderRect,
    /// The title (`/T`, else `/Contents`): UTF-8 into the list's strings.
    pub title_offset: u32,
    pub title_len: u32,
    /// The core-resolved extension (`"mp4"`, `"mov"`, `"wav"`, `"mp3"` ...; legacy `/Sound` is
    /// `"wav"`): empty when nothing was recognised. No dot.
    pub ext_offset: u32,
    pub ext_len: u32,
    /// The core-resolved MIME type (`"video/mp4"`, `"audio/wav"` ...): empty when unknown.
    pub mime_offset: u32,
    pub mime_len: u32,
    /// The URL an external clip names, for display only: empty for embedded clips.
    pub uri_offset: u32,
    pub uri_len: u32,
}

// The layout is part of the interface: Kotlin and Swift read these bytes at these offsets.
const _: () = assert!(std::mem::size_of::<ReaderMedia>() == 72);
const _: () = assert!(std::mem::align_of::<ReaderMedia>() == 8);

/// A page's media records and the strings they point into. Immutable once made; free it with
/// `reader_media_list_free`.
pub struct ReaderMediaList {
    items: Vec<ReaderMedia>,
    strings: Vec<u8>,
}

/// A clip's bytes as a random-access stream: the PDF's own window, a bounded decode, or a private
/// spill file. Free it with `reader_media_stream_free`.
pub struct ReaderMediaStream {
    stream: media::MediaStream,
}

fn kind_of(m: &PageMedia) -> u32 {
    // `/3D` annotations come through the RichMedia reader, marked ThreeD: they are their own kind.
    if m.kind == MediaKind::ThreeD {
        return READER_MEDIA_3D;
    }
    match m.origin {
        MediaOrigin::Sound => READER_MEDIA_SOUND,
        MediaOrigin::Movie => READER_MEDIA_MOVIE,
        MediaOrigin::Screen => READER_MEDIA_SCREEN,
        MediaOrigin::RichMedia => READER_MEDIA_RICH,
    }
}

fn temp_policy(temp: TempFile) -> u32 {
    match temp {
        TempFile::Never => 0,
        TempFile::Extract => 1,
        TempFile::Access => 2,
        TempFile::Always => 3,
    }
}

fn flags_of(m: &PageMedia) -> u32 {
    let mut flags = 0;
    match &m.source {
        MediaSource::Embedded { .. } | MediaSource::LegacySound { .. } => flags |= READER_MEDIA_EMBEDDED,
        MediaSource::ExternalUrl { .. } | MediaSource::ExternalFile { .. } => flags |= READER_MEDIA_EXTERNAL,
        MediaSource::Unsupported { .. } => {}
    }
    if m.poster {
        flags |= READER_MEDIA_HAS_POSTER;
    }
    if m.hidden {
        flags |= READER_MEDIA_HIDDEN;
    }
    if m.kind == MediaKind::Video {
        flags |= READER_MEDIA_HAS_VIDEO;
    }
    if m.playable() {
        flags |= READER_MEDIA_PLAYABLE;
    }
    if m.no_zoom {
        flags |= READER_MEDIA_NO_ZOOM;
    }
    if m.no_rotate {
        flags |= READER_MEDIA_NO_ROTATE;
    }
    flags
}

/// The MIME type and extension the core resolves from what the document declares, without decoding
/// anything: a legacy `/Sound` is always WAV. The stream's own answer (sniffed from its bytes) is
/// what `reader_media_stream_mime` and `_ext` give once it is open.
fn resolved(m: &PageMedia) -> (Option<String>, Option<String>) {
    let (declared, name) = match &m.source {
        MediaSource::Embedded { filename, mime, .. } => (mime.as_deref(), filename.as_deref()),
        MediaSource::ExternalUrl { uri, mime } => (mime.as_deref(), Some(uri.as_str())),
        MediaSource::ExternalFile { path } => (None, Some(path.as_str())),
        MediaSource::LegacySound { .. } => return (Some("audio/wav".to_string()), Some("wav".to_string())),
        MediaSource::Unsupported { .. } => return (None, None),
    };
    let declared = declared.filter(|m| !media::mime_is_denied(m));
    match declared.and_then(media::format_from_mime).or_else(|| name.and_then(media::format_from_extension)) {
        Some(f) => (Some(f.mime.to_string()), Some(f.extension.to_string())),
        None => (declared.map(str::to_string), None),
    }
}

/// Append `s` to the list's strings, giving its offset and length (0, 0 for none).
fn put(strings: &mut Vec<u8>, s: Option<&str>) -> (u32, u32) {
    let Some(s) = s.filter(|s| !s.is_empty()) else { return (strings.len() as u32, 0) };
    let offset = strings.len() as u32;
    strings.extend_from_slice(s.as_bytes());
    (offset, s.len() as u32)
}

fn record(m: &PageMedia, strings: &mut Vec<u8>) -> ReaderMedia {
    let (mime, ext) = resolved(m);
    let uri = match &m.source {
        MediaSource::ExternalUrl { uri, .. } => Some(uri.as_str()),
        _ => None,
    };
    let (title_offset, title_len) = put(strings, m.title.as_deref());
    let (ext_offset, ext_len) = put(strings, ext.as_deref());
    let (mime_offset, mime_len) = put(strings, mime.as_deref());
    let (uri_offset, uri_len) = put(strings, uri);
    let size = match &m.source {
        MediaSource::Embedded { size, .. } => size.unwrap_or(0),
        _ => 0,
    };
    ReaderMedia {
        index: m.index.min(u32::MAX as usize) as u32,
        kind: kind_of(m),
        flags: flags_of(m),
        temp_policy: temp_policy(m.temp_file),
        size,
        rect: ReaderRect { x0: m.rect[0], y0: m.rect[1], x1: m.rect[2], y1: m.rect[3] },
        title_offset,
        title_len,
        ext_offset,
        ext_len,
        mime_offset,
        mime_len,
        uri_offset,
        uri_len,
    }
}

/// The media's position in `d.media(page)`, from the record's `/Annots` place. Only a real place
/// matches: an invalid index is an argument error, never a silently different clip.
fn place_of(d: &Document, page: usize, index: u32) -> Result<usize, Fail> {
    let list = d.media(page);
    list.iter()
        .position(|m| m.index == index as usize)
        .ok_or_else(|| Fail(ReaderStatus::InvalidArgument, format!("page {page} has no media at place {index}")))
}

/// Per-tab audio indicator states matching `reader_core::media::TabAudio`.
pub const READER_TAB_AUDIO_NONE: u8 = 0;
pub const READER_TAB_AUDIO_PLAYING: u8 = 1;
pub const READER_TAB_AUDIO_MUTED: u8 = 2;

/// Compute the shared `READER_TAB_AUDIO_*` indicator state from a native player's playing and
/// muted flags (matching `reader_core::media::TabAudio::from_playback`).
#[unsafe(no_mangle)]
pub extern "C" fn reader_tab_audio_state(playing: bool, muted: bool) -> u8 {
    reader_core::media::TabAudio::from_playback(playing, muted) as u8
}

/// Whether the document contains any playable audio or video (Sound, Movie, Screen or RichMedia
/// annotations, or sound/rendition actions). Computed once at open; O(1).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_document_has_media(document: *const ReaderDocument) -> bool {
    get(false, || unsafe { doc(document) }.is_ok_and(|d| d.has_media()))
}

/// Whether `page` has media, as a bitmask (bit 1 `READER_MEDIA_SOUND`, ... bit 5 `_3D`; 0: none),
/// in `out_flags`. The scroll path's question: it reuses the page's media list, read once and kept
/// (a page without media included, as nothing), and allocates no records or strings.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_page_media_flags(document: *const ReaderDocument, page: u32, out_flags: *mut u32) -> ReaderStatus {
    call(|| {
        let d = unsafe { doc(document) }?;
        let p = page_of(d, page)?;
        let flags = d.media(p).iter().fold(0u32, |f, m| f | (1 << kind_of(m)));
        unsafe { out(out_flags, flags) }
    })
}

/// Page `page`'s media (Sound, Movie, Screen, RichMedia and 3D annotations), in `/Annots` order, as
/// a list handle for `reader_media_items`, `reader_media_strings` and `reader_media_list_free`.
/// Reads dictionaries only: no clip is decoded. A page with none is `READER_STATUS_OK` with an
/// empty list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_page_media(document: *const ReaderDocument, page: u32, out_list: *mut *mut ReaderMediaList) -> ReaderStatus {
    call(|| {
        let d = unsafe { doc(document) }?;
        let p = page_of(d, page)?;
        let list = d.media(p);
        let mut strings = Vec::new();
        let items = list.iter().map(|m| record(m, &mut strings)).collect();
        unsafe { out(out_list, Box::into_raw(Box::new(ReaderMediaList { items, strings }))) }
    })
}

/// The list's `ReaderMedia` records (72 bytes each), valid until the list is freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_media_items(list: *const ReaderMediaList, count: *mut usize) -> *const ReaderMedia {
    get(std::ptr::null(), || unsafe { list.as_ref() }.map_or(std::ptr::null(), |l| unsafe { slice_out(&l.items, count) }))
}

/// The UTF-8 bytes the records' offsets are into, valid until the list is freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_media_strings(list: *const ReaderMediaList, len: *mut usize) -> *const u8 {
    get(std::ptr::null(), || unsafe { list.as_ref() }.map_or(std::ptr::null(), |l| unsafe { slice_out(&l.strings, len) }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_media_list_free(list: *mut ReaderMediaList) {
    if !list.is_null() {
        // SAFETY: from reader_page_media, freed once.
        drop(unsafe { Box::from_raw(list) });
    }
}

/// Open the media at `index` (the record's `/Annots` place, or its position in the page's media)
/// of page `page` as a random-access stream: a window into the PDF for an unfiltered clip, a
/// bounded in-RAM decode, or a private spill file when `/P /TF` and the document's rights allow it.
/// Gives the stream, its exact length and its READER_MEDIA_STREAM_* flags. Off the main thread;
/// `cancel` may be null (checked before and after the decode).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_media_stream_open(
    document: *const ReaderDocument,
    page: u32,
    index: u32,
    cancel: *const ReaderCancel,
    out_stream: *mut *mut ReaderMediaStream,
    out_byte_len: *mut u64,
    out_flags: *mut u32,
) -> ReaderStatus {
    call(|| {
        let d = unsafe { doc(document) }?;
        let p = page_of(d, page)?;
        let (stream_out, len_out, flags_out) = unsafe {
            (
                out_stream.as_mut().ok_or_else(|| bad("no stream out pointer"))?,
                out_byte_len.as_mut().ok_or_else(|| bad("no length out pointer"))?,
                out_flags.as_mut().ok_or_else(|| bad("no flags out pointer"))?,
            )
        };
        (*stream_out, *len_out, *flags_out) = (std::ptr::null_mut(), 0, 0);
        let cancel = token(cancel);
        if cancel.is_cancelled() {
            return Err(Fail::from(reader_core::Error::cancelled()));
        }
        let place = place_of(d, p, index)?;
        let stream = d.open_page_media(p, place, d.rights())?;
        // A decode of a big compressed clip is the long part: stop before handing it back.
        if cancel.is_cancelled() {
            return Err(Fail::from(reader_core::Error::cancelled()));
        }
        let mut flags = 0;
        if stream.zero_copy() {
            flags |= READER_MEDIA_STREAM_ZERO_COPY;
        }
        if stream.spilled() {
            flags |= READER_MEDIA_STREAM_SPILLED;
        }
        *len_out = stream.len();
        *flags_out = flags;
        *stream_out = Box::into_raw(Box::new(ReaderMediaStream { stream }));
        Ok(())
    })
}

/// The stream's MIME type, as sniffed from its bytes (`"video/mp4"`, `"audio/wav"` ...), UTF-8,
/// valid until the stream is freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_media_stream_mime(stream: *const ReaderMediaStream, out_len: *mut usize) -> *const u8 {
    get(std::ptr::null(), || unsafe { stream.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(s.stream.meta().mime.as_bytes(), out_len) }))
}

/// The stream's extension, as sniffed from its bytes (`"mp4"`, `"wav"` ...; no dot), UTF-8, valid
/// until the stream is freed.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_media_stream_ext(stream: *const ReaderMediaStream, out_len: *mut usize) -> *const u8 {
    get(std::ptr::null(), || unsafe { stream.as_ref() }.map_or(std::ptr::null(), |s| unsafe { slice_out(s.stream.meta().extension.as_bytes(), out_len) }))
}

/// Copy at most `len` bytes from `offset` of the stream into `dst`, giving how many were read (0 at
/// or past the end). Reads the stream's own backing: no buffer of the whole clip is made.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_media_stream_read_at(
    stream: *const ReaderMediaStream,
    offset: u64,
    dst: *mut u8,
    len: usize,
    out_read: *mut usize,
) -> ReaderStatus {
    call(|| {
        let s = unsafe { stream.as_ref() }.ok_or_else(|| bad("no stream"))?;
        let read = unsafe { out_read.as_mut() }.ok_or_else(|| bad("no out pointer"))?;
        *read = 0;
        if len == 0 {
            return Ok(());
        }
        if dst.is_null() {
            return Err(bad("no destination"));
        }
        // SAFETY: the caller's buffer, `len` bytes, for this call only.
        let buf = unsafe { std::slice::from_raw_parts_mut(dst, len) };
        *read = s.stream.read_at(offset, buf);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_media_stream_free(stream: *mut ReaderMediaStream) {
    if !stream.is_null() {
        // SAFETY: from reader_media_stream_open, freed once, no read still running.
        drop(unsafe { Box::from_raw(stream) });
    }
}

/// Write the whole clip at `index` of page `page` into `fd`, a descriptor open for writing (one
/// to share, which the caller closes: the descriptor is duplicated here, as `reader_export`
/// does), giving the bytes written. The core decodes once and streams to the file: a 100 MB movie
/// never enters the app's heap. Off the main thread; `cancel` may be null.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_media_write_fd(
    document: *const ReaderDocument,
    page: u32,
    index: u32,
    fd: c_int,
    cancel: *const ReaderCancel,
    out_written: *mut u64,
) -> ReaderStatus {
    call(|| {
        let d = unsafe { doc(document) }?;
        let p = page_of(d, page)?;
        let written = unsafe { out_written.as_mut() }.ok_or_else(|| bad("no out pointer"))?;
        *written = 0;
        let cancel = token(cancel);
        if cancel.is_cancelled() {
            return Err(Fail::from(reader_core::Error::cancelled()));
        }
        let place = place_of(d, p, index)?;
        let mut file = edit::dup(fd)?;
        let n = d.write_page_media(p, place, &mut file, d.rights())?;
        if cancel.is_cancelled() {
            return Err(Fail::from(reader_core::Error::cancelled()));
        }
        *written = n;
        Ok(())
    })
}

/// `sizeof(ReaderMedia)` in bytes (72): the app checks it once, so a record's offsets can't drift
/// silently between the core, Kotlin and Swift.
#[unsafe(no_mangle)]
pub extern "C" fn reader_media_record_size() -> u32 {
    std::mem::size_of::<ReaderMedia>() as u32
}
