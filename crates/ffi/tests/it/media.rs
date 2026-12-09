//! A page's media through the C interface: the cheap per-page flag, the 72-byte records and their
//! strings, and the streaming path (a window into the PDF for an unfiltered movie, a WAV for a
//! legacy Sound) reading across offsets and into a caller's descriptor.

use super::{open, pdf};
use reader::*;
use std::os::fd::AsRawFd;
use std::ptr;

/// A stored (unfiltered) MP4: 24 bytes, so Tier 1 serves it as a window into the PDF's own bytes.
const MP4: &[u8] = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2";

/// One page with a legacy Sound (signed 8-bit PCM, "abcd") and an embedded Movie (`clip.mp4`).
fn page_with_media() -> Vec<u8> {
    let sound = "<< /Type /Sound /R 8000 /C 1 /B 8 /E /Signed /Length 4 >>\nstream\nabcd\nendstream";
    let movie = format!("<< /Type /EmbeddedFile /Subtype /video#2Fmp4 /Params << /Size {} >> /Length {} >>\nstream\n{}\nendstream", MP4.len(), MP4.len(), std::str::from_utf8(MP4).unwrap());
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Annots [4 0 R 5 0 R] >>".into(),
        "<< /Type /Annot /Subtype /Sound /Rect [10 10 40 40] /T (Beep) /Sound 6 0 R >>".into(),
        "<< /Type /Annot /Subtype /Movie /Rect [50 50 250 200] /T (Clip) /Movie 7 0 R >>".into(),
        sound.into(),
        // /Aspect present: a movie with a picture (absent would mean audio only).
        "<< /Type /Movie /F 8 0 R /Aspect [16 9] >>".into(),
        "<< /Type /Filespec /UF (clip.mp4) /EF << /F 9 0 R >> >>".into(),
        movie,
    ])
}

fn plain_page() -> Vec<u8> {
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] >>".into(),
    ])
}

unsafe fn string(bytes: *const u8, offset: u32, len: u32) -> String {
    if len == 0 {
        return String::new();
    }
    // SAFETY: the list's bytes, and the record's own offset and length.
    unsafe { String::from_utf8(std::slice::from_raw_parts(bytes.add(offset as usize), len as usize).to_vec()).unwrap() }
}

unsafe fn records(list: *const ReaderMediaList) -> (*const ReaderMedia, *const u8, usize) {
    let (mut n, mut len) = (0usize, 0usize);
    // SAFETY: a list from reader_page_media, not yet freed.
    let items = unsafe { reader_media_items(list, &mut n) };
    let strings = unsafe { reader_media_strings(list, &mut len) };
    (items, strings, n)
}

#[test]
fn the_abi_and_record_layout_are_what_the_apps_read() {
    assert_eq!(reader_abi_version(), 47);
    assert_eq!(reader_tab_audio_state(false, false), READER_TAB_AUDIO_NONE);
    assert_eq!(reader_tab_audio_state(true, false), READER_TAB_AUDIO_PLAYING);
    assert_eq!(reader_tab_audio_state(false, true), READER_TAB_AUDIO_MUTED);
    assert_eq!(reader_tab_audio_state(true, true), READER_TAB_AUDIO_MUTED);
    assert_eq!(reader_media_record_size(), 72);
    assert_eq!(std::mem::size_of::<ReaderMedia>(), 72);
    // The offsets Kotlin reads at (Native.kt, Document.kt) and Swift gets from the header.
    assert_eq!(std::mem::offset_of!(ReaderMedia, index), 0);
    assert_eq!(std::mem::offset_of!(ReaderMedia, kind), 4);
    assert_eq!(std::mem::offset_of!(ReaderMedia, flags), 8);
    assert_eq!(std::mem::offset_of!(ReaderMedia, temp_policy), 12);
    assert_eq!(std::mem::offset_of!(ReaderMedia, size), 16);
    assert_eq!(std::mem::offset_of!(ReaderMedia, rect), 24);
    assert_eq!(std::mem::offset_of!(ReaderMedia, title_offset), 40);
    assert_eq!(std::mem::offset_of!(ReaderMedia, ext_offset), 48);
    assert_eq!(std::mem::offset_of!(ReaderMedia, mime_offset), 56);
    assert_eq!(std::mem::offset_of!(ReaderMedia, uri_offset), 64);
    assert_eq!(std::mem::offset_of!(ReaderMedia, uri_len), 68);
}

#[test]
fn a_plain_page_answers_no_media_without_a_list() {
    let (s, d) = open(&plain_page());
    assert_eq!(s, ReaderStatus::Ok);
    unsafe {
        assert!(!reader_document_has_media(d));
        let mut flags = 7u32;
        assert_eq!(reader_page_media_flags(d, 0, &mut flags), ReaderStatus::Ok);
        assert_eq!(flags, 0);
        // A page past the end says so; the flag is untouched.
        assert_eq!(reader_page_media_flags(d, 5, &mut flags), ReaderStatus::PageOutOfRange);
        assert_eq!(reader_page_media_flags(d, 0, ptr::null_mut()), ReaderStatus::InvalidArgument);
        reader_close(d);
    }
}

#[test]
fn a_page_lists_its_sound_and_movie() {
    let (s, d) = open(&page_with_media());
    assert_eq!(s, ReaderStatus::Ok);
    unsafe {
        assert!(reader_document_has_media(d));
        let mut flags = 0u32;
        assert_eq!(reader_page_media_flags(d, 0, &mut flags), ReaderStatus::Ok);
        assert_eq!(flags, (1 << READER_MEDIA_SOUND) | (1 << READER_MEDIA_MOVIE));

        let mut list = ptr::null_mut();
        assert_eq!(reader_page_media(d, 0, &mut list), ReaderStatus::Ok);
        let (items, strings, n) = records(list);
        assert_eq!(n, 2);
        let items = std::slice::from_raw_parts(items, n);

        // The Sound: first in /Annots, a WAV the core resolves, its title from /T.
        let sound = items[0];
        assert_eq!((sound.index, sound.kind, sound.temp_policy), (0, READER_MEDIA_SOUND, 0));
        assert_eq!(sound.flags & READER_MEDIA_EMBEDDED, READER_MEDIA_EMBEDDED);
        assert_eq!(sound.flags & READER_MEDIA_PLAYABLE, READER_MEDIA_PLAYABLE);
        assert_eq!(sound.flags & READER_MEDIA_EXTERNAL, 0);
        assert_eq!(string(strings, sound.title_offset, sound.title_len), "Beep");
        assert_eq!(string(strings, sound.ext_offset, sound.ext_len), "wav");
        assert_eq!(string(strings, sound.mime_offset, sound.mime_len), "audio/wav");
        assert_eq!(string(strings, sound.uri_offset, sound.uri_len), "");
        // Page space, from the displayed page's top-left: /Rect [10 10 40 40] on a 300-point page.
        assert_eq!([sound.rect.x0, sound.rect.y0, sound.rect.x1, sound.rect.y1], [10.0, 260.0, 40.0, 290.0]);

        // The Movie: its Filespec, declared size and MP4 extension.
        let movie = items[1];
        assert_eq!((movie.index, movie.kind), (1, READER_MEDIA_MOVIE));
        assert_eq!(movie.flags & READER_MEDIA_EMBEDDED, READER_MEDIA_EMBEDDED);
        assert_eq!(movie.flags & READER_MEDIA_PLAYABLE, READER_MEDIA_PLAYABLE);
        assert_eq!(movie.flags & READER_MEDIA_HAS_VIDEO, READER_MEDIA_HAS_VIDEO);
        assert_eq!(string(strings, movie.title_offset, movie.title_len), "Clip");
        assert_eq!(string(strings, movie.ext_offset, movie.ext_len), "mp4");
        assert_eq!(string(strings, movie.mime_offset, movie.mime_len), "video/mp4");
        assert_eq!(movie.size, MP4.len() as u64);
        assert_eq!([movie.rect.x0, movie.rect.y0, movie.rect.x1, movie.rect.y1], [50.0, 100.0, 250.0, 250.0]);

        reader_media_list_free(list);
        // A freed list is gone; an empty one is a status, not a panic.
        let mut empty = ptr::null_mut();
        assert_eq!(reader_page_media(d, 0, ptr::null_mut()), ReaderStatus::InvalidArgument);
        assert_eq!(reader_page_media(d, 9, &mut empty), ReaderStatus::PageOutOfRange);
        assert!(empty.is_null());
        reader_close(d);
    }
}

#[test]
fn a_movie_streams_zero_copy_across_offsets() {
    let (s, d) = open(&page_with_media());
    assert_eq!(s, ReaderStatus::Ok);
    unsafe {
        let mut stream = ptr::null_mut();
        let (mut len, mut flags) = (0u64, 0u32);
        assert_eq!(reader_media_stream_open(d, 0, 1, ptr::null(), &mut stream, &mut len, &mut flags), ReaderStatus::Ok);
        assert!(!stream.is_null());
        assert_eq!(len, MP4.len() as u64);
        assert_eq!(flags & READER_MEDIA_STREAM_ZERO_COPY, READER_MEDIA_STREAM_ZERO_COPY);
        assert_eq!(flags & READER_MEDIA_STREAM_SPILLED, 0);

        // The openness of the stream's own answer, not the declared one: sniffed MP4.
        let (mut ml, mut el) = (0usize, 0usize);
        let mime = reader_media_stream_mime(stream, &mut ml);
        let ext = reader_media_stream_ext(stream, &mut el);
        assert_eq!(string(mime, 0, ml as u32), "video/mp4");
        assert_eq!(string(ext, 0, el as u32), "mp4");

        let mut buf = [0u8; 100];
        let mut read = 0usize;
        // The first bytes: "ftyp" at 4, with the whole 24 read from a buffer that has room for 100.
        assert_eq!(reader_media_stream_read_at(stream, 0, buf.as_mut_ptr(), buf.len(), &mut read), ReaderStatus::Ok);
        assert_eq!(read, MP4.len());
        assert_eq!(&buf[..read], MP4);
        // An offset inside the box, then an offset at the end (0 bytes), then past it.
        assert_eq!(reader_media_stream_read_at(stream, 4, buf.as_mut_ptr(), 8, &mut read), ReaderStatus::Ok);
        assert_eq!(&buf[..read], b"ftypisom");
        assert_eq!(reader_media_stream_read_at(stream, 20, buf.as_mut_ptr(), 4, &mut read), ReaderStatus::Ok);
        assert_eq!(&buf[..read], b"iso2");
        assert_eq!(reader_media_stream_read_at(stream, 24, buf.as_mut_ptr(), 4, &mut read), ReaderStatus::Ok);
        assert_eq!(read, 0);
        assert_eq!(reader_media_stream_read_at(stream, u64::MAX, buf.as_mut_ptr(), 4, &mut read), ReaderStatus::Ok);
        assert_eq!(read, 0);
        // A bad destination is a status.
        assert_eq!(reader_media_stream_read_at(stream, 0, ptr::null_mut(), 4, &mut read), ReaderStatus::InvalidArgument);
        reader_media_stream_free(stream);
        // No such media: a status with nothing opened.
        assert_eq!(reader_media_stream_open(d, 0, 9, ptr::null(), &mut stream, &mut len, &mut flags), ReaderStatus::InvalidArgument);
        assert!(stream.is_null());
        reader_close(d);
    }
}

#[test]
fn a_legacy_sound_streams_synthesised_wav() {
    let (s, d) = open(&page_with_media());
    assert_eq!(s, ReaderStatus::Ok);
    unsafe {
        let mut stream = ptr::null_mut();
        let (mut len, mut flags) = (0u64, 0u32);
        assert_eq!(reader_media_stream_open(d, 0, 0, ptr::null(), &mut stream, &mut len, &mut flags), ReaderStatus::Ok);
        // 44 bytes of RIFF/WAVE and 2 bytes a sample: "abcd" is 4 signed 8-bit samples.
        assert_eq!(len, 44 + 8);
        assert_eq!(flags, 0);
        let (mut ml, mut el) = (0usize, 0usize);
        assert_eq!(string(reader_media_stream_mime(stream, &mut ml), 0, ml as u32), "audio/wav");
        assert_eq!(string(reader_media_stream_ext(stream, &mut el), 0, el as u32), "wav");

        let mut header = [0u8; 44];
        let mut read = 0usize;
        assert_eq!(reader_media_stream_read_at(stream, 0, header.as_mut_ptr(), header.len(), &mut read), ReaderStatus::Ok);
        assert_eq!(read, 44);
        assert_eq!(&header[0..4], b"RIFF");
        assert_eq!(&header[8..12], b"WAVE");
        assert_eq!(&header[36..40], b"data");
        assert_eq!(header[40..44], 8u32.to_le_bytes());
        // Signed 8-bit "abcd" widened to little-endian 16-bit: 'a' (0x61) is 0x6100.
        let mut pcm = [0u8; 8];
        assert_eq!(reader_media_stream_read_at(stream, 44, pcm.as_mut_ptr(), pcm.len(), &mut read), ReaderStatus::Ok);
        assert_eq!(read, 8);
        assert_eq!(pcm, [0x00, 0x61, 0x00, 0x62, 0x00, 0x63, 0x00, 0x64]);

        reader_media_stream_free(stream);
        reader_close(d);
    }
}

#[test]
fn media_writes_into_a_caller_owned_descriptor() {
    let (s, d) = open(&page_with_media());
    assert_eq!(s, ReaderStatus::Ok);
    let path = std::env::temp_dir().join(format!("reader-media-fd-{}-{}.mp4", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_nanos()));
    let file = std::fs::File::create(&path).unwrap();
    unsafe {
        let mut written = 0u64;
        assert_eq!(reader_media_write_fd(d, 0, 1, file.as_raw_fd(), ptr::null(), &mut written), ReaderStatus::Ok);
        assert_eq!(written, MP4.len() as u64);
        // A legacy Sound comes out as the WAV the stream serves.
        let sound_path = path.with_extension("wav");
        let sound_file = std::fs::File::create(&sound_path).unwrap();
        let mut sound_written = 0u64;
        assert_eq!(reader_media_write_fd(d, 0, 0, sound_file.as_raw_fd(), ptr::null(), &mut sound_written), ReaderStatus::Ok);
        assert_eq!(sound_written, 52);
        drop(sound_file);
        assert_eq!(std::fs::read(&sound_path).unwrap().len(), 52);
        let _ = std::fs::remove_file(&sound_path);
        // No such media writes nothing.
        let mut none = 9u64;
        assert_eq!(reader_media_write_fd(d, 0, 9, file.as_raw_fd(), ptr::null(), &mut none), ReaderStatus::InvalidArgument);
        assert_eq!(none, 0);
        // A missing descriptor is a status, not a panic.
        assert_eq!(reader_media_write_fd(d, 0, 1, -1, ptr::null(), &mut written), ReaderStatus::InvalidArgument);
        reader_close(d);
    }
    drop(file);
    assert_eq!(std::fs::read(&path).unwrap(), MP4);
    let _ = std::fs::remove_file(&path);
}
