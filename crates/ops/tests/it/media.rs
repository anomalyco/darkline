//! Media listing, extraction, redaction and compression through the ops API: what a page's
//! screens, movies and sounds are, their bytes, and that a redaction takes them (and their
//! clips' bytes) with it.

use reader_core::{CancelToken, Document};
use reader_ops::Bytes;
use reader_ops::edit::{self, EditDoc, Op, SaveOptions};
use reader_ops::inspect::Inspector;
use std::sync::Arc;

/// The exact bytes of the screen's clip, to look for in the saved file.
const MARKER: &[u8] = b"UNIQUE-CLIP-BYTES-1234";

fn mp4() -> Vec<u8> {
    let mut b = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2".to_vec();
    b.extend_from_slice(MARKER);
    b.extend((0..200u32).map(|i| (i * 7) as u8));
    b
}

fn mov() -> Vec<u8> {
    let mut b = b"\x00\x00\x00\x14ftypqt  \x00\x00\x00\x00qt  ".to_vec();
    b.extend((0..100u32).map(|i| (i * 3) as u8));
    b
}

fn sound() -> Vec<u8> {
    (0..800u32).map(|i| (128.0 + 100.0 * (i as f64 / 20.0).sin()) as u8).collect()
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut s = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    s.extend_from_slice(data);
    s.extend_from_slice(b"\nendstream");
    s
}

fn file(objs: Vec<Vec<u8>>) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

/// Two pages: a Screen playing an MP4, a Movie, a legacy Sound, a note with a popup and a reply;
/// the Screen is listed on both pages (a malformed file that must not save the video).
fn doc() -> Vec<u8> {
    file(vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 17 0 R] /Count 2 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Annots [4 0 R 9 0 R 12 0 R 14 0 R 15 0 R 16 0 R] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Screen /Rect [50 50 150 150] /T (Intro) /A << /S /Rendition /OP 0 /R 5 0 R >> >>".to_vec(),
        b"<< /S /MR /C 6 0 R >>".to_vec(),
        b"<< /S /MCD /N (intro.mp4) /CT (video/mp4) /D 7 0 R >>".to_vec(),
        b"<< /Type /Filespec /F (intro.mp4) /UF (intro.mp4) /EF << /F 8 0 R >> >>".to_vec(),
        stream("/Type /EmbeddedFile", &mp4()),
        b"<< /Type /Annot /Subtype /Movie /Rect [200 50 300 150] /Movie << /F 10 0 R /Aspect [320 240] /A << /Mode /Once /Volume 50 >> >> >>".to_vec(),
        b"<< /Type /Filespec /F (clip.mov) /UF (clip.mov) /EF << /F 11 0 R >> >>".to_vec(),
        stream("/Type /EmbeddedFile", &mov()),
        b"<< /Type /Annot /Subtype /Sound /Rect [50 200 100 250] /Sound 13 0 R /Name (beep) >>".to_vec(),
        stream("/R 8000 /C 1 /B 8", &sound()),
        b"<< /Type /Annot /Subtype /Text /Rect [300 300 400 350] /Contents (a note) /Popup 15 0 R >>".to_vec(),
        b"<< /Type /Annot /Subtype /Popup /Rect [300 300 400 350] /Parent 14 0 R /Open false >>".to_vec(),
        b"<< /Type /Annot /Subtype /Text /Rect [0 0 0 0] /IRT 14 0 R /Contents (reply) >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Annots [4 0 R] >>".to_vec(),
    ])
}

fn inspect(b: &[u8]) -> Inspector {
    Inspector::open(Arc::new(Bytes::Owned(b.to_vec())), None).unwrap()
}

fn open(b: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(b.to_vec())), None, None).unwrap()
}

/// A page's media rect in page space, as the area to redact.
fn rect_of(insp: &Inspector, kind: &str) -> [f64; 4] {
    let r = insp.media(&[]).unwrap().items.into_iter().find(|i| i.kind == kind).unwrap().rect;
    r.map(|v| v as f64)
}

#[test]
fn media_lists_extracts_and_redacts_to_nothing() {
    let bytes = doc();
    let insp = inspect(&bytes);
    let report = insp.media(&[]).unwrap();
    assert_eq!(report.count, 4, "the screen is listed on both pages: {report:?}");
    assert_eq!(report.items[0].kind, "screen");
    assert_eq!(report.items[0].action.as_ref().unwrap().kind, "rendition");
    assert_eq!(report.items[0].clip.as_ref().unwrap().file.as_deref(), Some("intro.mp4"));
    assert_eq!(report.items[1].kind, "movie");
    assert_eq!(report.items[2].kind, "sound");
    assert_eq!(report.items[3].page, 2);

    // The screen's clip comes back byte for byte; the sound as a WAV of its samples.
    let (meta, got) = insp.media_bytes(1).unwrap();
    assert_eq!(meta.extension, "mp4");
    assert_eq!(got, mp4());
    let (meta, wav) = insp.media_bytes(3).unwrap();
    assert_eq!(meta.extension, "wav");
    assert_eq!(&wav[..4], b"RIFF");
    assert_eq!(&wav[8..12], b"WAVE");

    // Redact the screen and the note on page 1: the screen (both listings), its clip's bytes, the
    // note's popup and its reply all go; the movie and the sound stay.
    let screen = rect_of(&insp, "screen");
    let note = insp.annotations(0).unwrap().into_iter().find(|a| a.subtype == "Text" && a.contents.as_deref() == Some("a note")).unwrap().rect.map(|v| v as f64);
    let areas = vec![(0usize, vec![screen, note])];
    let mut d = open(&bytes);
    let images = edit::redact::images_under(&d, &areas).unwrap();
    let report = match d.apply(Op::Redact { areas: areas.clone(), images, fill: Some([0.0, 0.0, 0.0]), terms: vec![], remove_hidden: false }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        _ => panic!("not a redaction"),
    };
    assert_eq!(report.media_removed.len(), 1, "the screen is reported removed once: {report:?}");
    let mut out = Vec::new();
    d.save_to(&mut out, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();

    let after = inspect(&out);
    let left = after.media(&[]).unwrap();
    assert_eq!(left.count, 2, "only the movie and the sound are left: {left:?}");
    assert!(left.items.iter().all(|i| i.kind != "screen"));
    assert!(!out.windows(MARKER.len()).any(|w| w == MARKER), "the video's bytes survived the redaction");

    let notes: Vec<_> = (0..after.page_count()).flat_map(|p| after.annotations(p).unwrap()).filter(|a| matches!(a.subtype.as_str(), "Text" | "Popup")).collect();
    assert!(notes.is_empty(), "the note, its popup and its reply are gone: {notes:?}");

    // The redaction's proof agrees.
    let reopened = Document::from_bytes(out, None).unwrap();
    assert_eq!(edit::redact::leftover_media(&reopened, &areas).unwrap(), 0);
}

#[test]
fn compression_keeps_media() {
    let bytes = doc();
    let before = inspect(&bytes).media_digest();
    let d = open(&bytes);
    let (out, _) = edit::compress::reduce_to_bytes(&d, edit::compress::Level::Lossless, &CancelToken::new()).unwrap();
    let after = inspect(&out);
    assert_eq!(after.media_digest(), before, "the copy's media annotations differ");
    assert_eq!(after.media(&[]).unwrap().count, 4);
}

/// A Screen whose clip is Flash, and one whose clip is a URL: neither is ever written.
fn unsafe_doc() -> Vec<u8> {
    file(vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Annots [4 0 R 9 0 R] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Screen /Rect [10 10 100 100] /A << /S /Rendition /OP 0 /R 5 0 R >> >>".to_vec(),
        b"<< /S /MR /C 6 0 R >>".to_vec(),
        b"<< /S /MCD /N (evil.swf) /CT (application/x-shockwave-flash) /D 7 0 R >>".to_vec(),
        b"<< /Type /Filespec /F (evil.swf) /EF << /F 8 0 R >> >>".to_vec(),
        stream("/Type /EmbeddedFile", b"FWS\x0a\x00\x00\x00evil flash bytes"),
        b"<< /Type /Annot /Subtype /Screen /Rect [120 10 200 100] /A << /S /Rendition /OP 0 /R 10 0 R >> >>".to_vec(),
        b"<< /S /MR /C 11 0 R >>".to_vec(),
        b"<< /S /MCD /N (https://example.com/a.mp4) /D 12 0 R >>".to_vec(),
        b"<< /Type /Filespec /FS /URL /F (https://example.com/a.mp4) /UF (https://example.com/a.mp4) >>".to_vec(),
    ])
}

#[test]
fn extraction_refuses_active_content_and_external_files() {
    let bytes = unsafe_doc();
    let insp = inspect(&bytes);
    assert_eq!(insp.media(&[]).unwrap().count, 2);
    let mut out = Vec::new();
    let e = insp.write_media(1, &mut out).unwrap_err();
    assert!(e.message.contains("not media"), "{e}");
    assert!(out.is_empty());
    let e = insp.write_media(2, &mut out).unwrap_err();
    assert!(e.message.contains("external"), "{e}");
    assert!(out.is_empty());
}
/// The same clip is a Screen's and an attachment: reported, and with --remove-hidden taken out
/// of both channels (the attachment alone would leave the video one extraction away).
fn shared_doc() -> Vec<u8> {
    file(vec![
        b"<< /Type /Catalog /Pages 2 0 R /Names << /EmbeddedFiles << /Names [(intro.mp4) 7 0 R] >> >> >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Annots [4 0 R] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Screen /Rect [50 50 150 150] /A << /S /Rendition /OP 0 /R 5 0 R >> >>".to_vec(),
        b"<< /S /MR /C 6 0 R >>".to_vec(),
        b"<< /S /MCD /N (intro.mp4) /CT (video/mp4) /D 7 0 R >>".to_vec(),
        b"<< /Type /Filespec /F (intro.mp4) /UF (intro.mp4) /EF << /F 8 0 R >> >>".to_vec(),
        stream("/Type /EmbeddedFile", &mp4()),
    ])
}

#[test]
fn a_shared_clip_is_reported_and_remove_hidden_takes_both() {
    let bytes = shared_doc();
    let insp = inspect(&bytes);
    let report = insp.media(&[]).unwrap();
    assert_eq!(report.count, 1);
    assert!(report.items[0].clip.as_ref().unwrap().shared);
    let mut d = open(&bytes);
    let found = edit::redact::hidden(&d, &["intro".to_string()]);
    assert!(found.iter().any(|h| h.place == "media" && h.name.contains("also an attachment")), "{found:?}");
    let screen = rect_of(&insp, "screen");
    let areas = vec![(0usize, vec![screen])];
    let images = edit::redact::images_under(&d, &areas).unwrap();
    d.apply(Op::Redact { areas, images, fill: Some([0.0, 0.0, 0.0]), terms: vec!["intro".into()], remove_hidden: true }).unwrap();
    let mut out = Vec::new();
    d.save_to(&mut out, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();
    let after = inspect(&out);
    assert_eq!(after.media(&[]).unwrap().count, 0);
    assert!(after.attachments().is_empty(), "the attachment stayed: {:?}", after.attachments());
    assert!(!out.windows(MARKER.len()).any(|w| w == MARKER), "the shared clip's bytes survived");
}

#[test]
fn attachment_only_encryption_is_refused_on_rewrite() {
    // A normal AES-256 file, then its crypt filter made attachment-only: /AuthEvent /EFOpen has
    // the same length as /DocOpen, so the cross-reference stays valid.
    let plain = file(vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>".to_vec(),
    ]);
    let doc = open(&plain);
    let opts = edit::EncryptOptions {
        user_password: "u".into(), owner_password: "o".into(), print: true, print_high_quality: true, modify: true, copy: true,
        annotate: true, fill_forms: true, accessibility: true, assemble: true, encrypt_metadata: true,
    };
    let encrypted = doc.to_bytes(&SaveOptions { mode: edit::SaveMode::Rewrite, encrypt: Some(opts), ..Default::default() }).unwrap();
    assert!(encrypted.windows(b"DocOpen".len()).any(|w| w == b"DocOpen"));
    let patched: Vec<u8> = {
        let mut v = encrypted.clone();
        let mut at = 0;
        while let Some(i) = v[at..].windows(7).position(|w| w == b"DocOpen") {
            // /EFOpen plus the delimiter the name needs: the same 7 bytes, offsets untouched.
            v[at + i..at + i + 7].copy_from_slice(b"EFOpen ");
            at += i + 7;
        }
        v
    };
    let d = edit::open(Arc::new(Bytes::Owned(patched)), Some("u"), None).unwrap();
    let why = reader_ops::pdf::crypt::kept(d.source(0)).unwrap_err();
    assert!(why.message.contains("embedded files use their own encryption"), "{why}");
    // Compress keeps its encryption through `kept`, so it fails the same way, cleanly.
    let e = edit::compress::reduce_to_bytes(&d, edit::compress::Level::Lossless, &CancelToken::new()).unwrap_err();
    assert!(e.to_string().contains("embedded files use their own encryption"), "{e}");
}
/// A Rendition that carries /JS is JavaScript (presence only, never run), and a Screen's /T is
/// its title, not an author.
fn js_doc() -> Vec<u8> {
    file(vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Annots [4 0 R] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Screen /Rect [10 10 100 100] /T (Intro) /A << /S /Rendition /JS (this.print\\(\\)) /R 5 0 R >> >>".to_vec(),
        b"<< /S /MR /C 6 0 R >>".to_vec(),
        b"<< /S /MCD /N (a.mp4) /D 7 0 R >>".to_vec(),
        b"<< /Type /Filespec /F (a.mp4) /UF (a.mp4) /EF << /F 8 0 R >> >>".to_vec(),
        stream("/Type /EmbeddedFile", &mp4()),
    ])
}

#[test]
fn rendition_javascript_is_seen_and_screen_t_is_a_title() {
    let bytes = js_doc();
    let insp = inspect(&bytes);
    assert!(insp.summary().javascript, "a rendition action's /JS is JavaScript");
    let a = &insp.annotations(0).unwrap()[0];
    assert_eq!(a.subtype, "Screen");
    assert_eq!(a.author, None, "a Screen's /T isn't an author");
    assert_eq!(a.title.as_deref(), Some("Intro"));
    let action = a.action.as_ref().expect("an action");
    assert_eq!(action.kind, "rendition");
    assert_eq!(action.javascript, Some(true));
}

/// A RichMedia annotation: its Assets name tree and configuration's instances.
fn richmedia_doc() -> Vec<u8> {
    file(vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Annots [4 0 R] >>".to_vec(),
        b"<< /Type /Annot /Subtype /RichMedia /Rect [10 10 200 200] /RichMediaContent 5 0 R >>".to_vec(),
        b"<< /Assets << /Names [(video1) 6 0 R] >> /Configurations [ << /Name (main) /Instances [ << /Subtype /Video /Asset 6 0 R >> ] >> ] >>".to_vec(),
        b"<< /Type /Filespec /F (intro.mp4) /UF (intro.mp4) /EF << /F 7 0 R >> >>".to_vec(),
        stream("/Type /EmbeddedFile", &mp4()),
    ])
}

#[test]
fn rich_media_lists_its_instances_and_extracts() {
    let bytes = richmedia_doc();
    let insp = inspect(&bytes);
    let report = insp.media(&[]).unwrap();
    assert_eq!(report.count, 1);
    let item = &report.items[0];
    assert_eq!(item.kind, "rich_media");
    assert_eq!(item.instances.len(), 1);
    assert_eq!(item.instances[0].subtype, "Video");
    assert_eq!(item.instances[0].config.as_deref(), Some("main"));
    assert_eq!(item.instances[0].clip.key.as_deref(), Some("video1"));
    assert_eq!(item.clip.as_ref().unwrap().file.as_deref(), Some("intro.mp4"));
    assert_eq!(insp.media_bytes(1).unwrap().1, mp4());
}

#[test]
fn duplicating_pages_keeps_media_and_remaps_replies() {
    let bytes = doc();
    let mut d = open(&bytes);
    let picks = vec![
        edit::Pick { source: 0, page: 0, rotate: 0 },
        edit::Pick { source: 0, page: 0, rotate: 0 },
        edit::Pick { source: 0, page: 1, rotate: 0 },
    ];
    d.apply(Op::SetPages { picks, options: Default::default() }).unwrap();
    let mut out = Vec::new();
    d.save_to(&mut out, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();
    let insp = inspect(&out);
    let report = insp.media(&[]).unwrap();
    assert!(report.count >= 7, "the screen, movie and sound twice and the screen again: {report:?}");
    let first = report.items.iter().find(|i| i.kind == "screen").unwrap();
    assert_eq!(insp.media_bytes(first.index).unwrap().1, mp4(), "the duplicated annotation's clip graph");
    let all: Vec<_> = (0..insp.page_count()).flat_map(|p| insp.annotations(p).unwrap()).collect();
    let ids: std::collections::HashSet<String> = all.iter().filter_map(|a| a.id.clone()).collect();
    for a in all.iter().filter(|a| a.subtype == "Popup") {
        let parent = a.raw.get("Parent").and_then(|v| v.get("ref")).and_then(|v| v.as_str());
        assert!(parent.is_some_and(|p| ids.contains(p)), "a popup without its parent: {a:?}");
    }
    for a in all.iter().filter(|a| a.subtype == "Text") {
        if let Some(irt) = a.raw.get("IRT").and_then(|v| v.get("ref")).and_then(|v| v.as_str()) {
            assert!(ids.contains(irt), "a reply's /IRT points at nothing: {irt}");
        }
    }
}
/// A link whose rendition action names a Screen: when the Screen is redacted, the action goes
/// (the link itself, elsewhere on the page, stays without one).
#[test]
fn actions_naming_a_removed_media_annotation_go() {
    let bytes = file(vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Annots [4 0 R 9 0 R] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Screen /Rect [50 50 150 150] /A << /S /Rendition /OP 0 /R 5 0 R >> >>".to_vec(),
        b"<< /S /MR /C 6 0 R >>".to_vec(),
        b"<< /S /MCD /N (a.mp4) /D 7 0 R >>".to_vec(),
        b"<< /Type /Filespec /F (a.mp4) /UF (a.mp4) /EF << /F 8 0 R >> >>".to_vec(),
        stream("/Type /EmbeddedFile", &mp4()),
        b"<< /Type /Annot /Subtype /Link /Rect [200 300 260 320] /A << /S /Rendition /AN 4 0 R /OP 0 /R 5 0 R >> >>".to_vec(),
    ]);
    let insp = inspect(&bytes);
    let screen = rect_of(&insp, "screen");
    let areas = vec![(0usize, vec![screen])];
    let mut d = open(&bytes);
    let images = edit::redact::images_under(&d, &areas).unwrap();
    let report = match d.apply(Op::Redact { areas, images, fill: Some([0.0, 0.0, 0.0]), terms: vec![], remove_hidden: false }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        _ => panic!("not a redaction"),
    };
    assert_eq!(report.actions_removed, 1, "{report:?}");
    let mut out = Vec::new();
    d.save_to(&mut out, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();
    let after = inspect(&out);
    assert_eq!(after.media(&[]).unwrap().count, 0);
    let link = after.annotations(0).unwrap().into_iter().find(|a| a.subtype == "Link").expect("the link stays");
    assert!(link.action.is_none(), "the link still plays the removed screen: {link:?}");
    assert!(link.raw.get("A").is_none());
}
// ---- Authoring: sound and screen media through reader-ops ----

use reader_ops::edit::links::{self, LinkSpec, LinkTarget};
use reader_ops::edit::OpResult;
use reader_ops::edit::media_author::{ScreenMediaSpec, SoundAnnotSpec};
use reader_core::media::{MediaAction, MediaOrigin, MediaRepeat, MediaSource};
use reader_core::outline::LinkTarget as CoreLinkTarget;

/// A RIFF/WAVE file: `fmt ` and `data`, with `extra` chunks before `data` to walk past.
fn wav(tag: u16, bits: u16, rate: u32, channels: u16, samples: &[u8], extra: bool) -> Vec<u8> {
    let mut out = b"RIFF".to_vec();
    let mut body = b"WAVE".to_vec();
    body.extend_from_slice(b"fmt ");
    body.extend_from_slice(&16u32.to_le_bytes());
    body.extend_from_slice(&tag.to_le_bytes());
    body.extend_from_slice(&channels.to_le_bytes());
    body.extend_from_slice(&rate.to_le_bytes());
    let block = channels as u32 * u32::from(bits / 8);
    body.extend_from_slice(&(rate * block).to_le_bytes());
    body.extend_from_slice(&(block as u16).to_le_bytes());
    body.extend_from_slice(&bits.to_le_bytes());
    if extra {
        // A LIST chunk with an odd length, padded: the reader must skip the pad byte.
        body.extend_from_slice(b"LIST");
        body.extend_from_slice(&5u32.to_le_bytes());
        body.extend_from_slice(b"INFOx\0");
    }
    body.extend_from_slice(b"data");
    body.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    body.extend_from_slice(samples);
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn pcm16(frames: &[i16]) -> Vec<u8> {
    frames.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// A minimal MPEG audio file: an ID3v2 header and a frame header, which is what sniffing reads.
fn mp3() -> Vec<u8> {
    let mut b = b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec();
    b.extend_from_slice(b"\xFF\xFB\x90\x00");
    b.extend((0..300u32).map(|i| (i * 11) as u8));
    b
}

#[test]
fn authored_sound_and_screen_annotations_round_trip() {
    let base = edit::blank_pdf(300.0, 400.0);
    let mut d = open(&base);
    let frames: Vec<i16> = (0..64).map(|i| ((i as f64 * 0.4).sin() * 9000.0) as i16).collect();
    let wav16 = wav(1, 16, 22050, 2, &pcm16(&frames), true);
    let OpResult::Annot(_) = d
        .apply(Op::AddSound {
            spec: SoundAnnotSpec { page: 0, rect: [20.0, 20.0, 60.0, 60.0], bytes: Arc::new(wav16.clone()), title: Some("Tone".into()), icon: None, hidden: false, color: None, ocg: None, poster: None },
        })
        .unwrap()
    else {
        panic!("not an annotation");
    };
    let clip = mp3();
    let OpResult::Annot(_screen) = d
        .apply(Op::AddScreenMedia {
            spec: ScreenMediaSpec {
                page: 0,
                rect: [100.0, 100.0, 200.0, 160.0],
                file_name: "tone.mp3".into(),
                bytes: Arc::new(clip.clone()),
                title: Some("Tone".into()),
                hidden: true,
                show_controls: true,
                volume: Some(0.5),
                repeat: true,
                auto_play: true,
                ocg: None,
                poster: None,
            },
        })
        .unwrap()
    else {
        panic!("not an annotation");
    };
    let mut out = Vec::new();
    d.save_to(&mut out, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();

    // The listing says what each is, and a hidden screen says so in its flags.
    let insp = inspect(&out);
    let report = insp.media(&[]).unwrap();
    assert_eq!(report.count, 2, "{report:?}");
    let sound = report.items.iter().find(|i| i.kind == "sound").unwrap();
    let snd = sound.action.as_ref().unwrap().sound.as_ref().unwrap();
    assert_eq!((snd.rate, snd.channels, snd.bits), (Some(22050), Some(2), Some(16)));
    assert_eq!(snd.encoding.as_deref(), Some("Signed"));
    let screen_item = report.items.iter().find(|i| i.kind == "screen").unwrap();
    assert!(screen_item.flags.iter().any(|f| f == "hidden"), "{screen_item:?}");
    assert_eq!(screen_item.clip.as_ref().and_then(|c| c.mime.as_deref()), Some("audio/mpeg"));

    // A legacy sound comes out of extraction as a WAV of the same samples.
    let (meta, extracted) = insp.media_bytes(sound.index).unwrap();
    assert_eq!(meta.extension, "wav");
    assert_eq!(&extracted[..4], b"RIFF");
    let got: Vec<i16> = extracted[44..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    assert_eq!(got, frames);

    // reader-core plays both: the sound decodes to those samples, the screen reads the file.
    let doc = Document::from_bytes(out, None).unwrap();
    let media = doc.media(0);
    let sound_at = media.iter().position(|m| m.origin == MediaOrigin::Sound).unwrap();
    let MediaSource::LegacySound { params, .. } = &media[sound_at].source else { panic!("not a legacy sound") };
    assert_eq!((params.rate, params.channels, params.bits), (22050, 2, 16));
    let mut bytes = Vec::new();
    doc.open_page_media(0, sound_at, doc.rights()).unwrap().write_to(&mut bytes).unwrap();
    let played: Vec<i16> = bytes[44..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    assert_eq!(played, frames);

    let screen_at = media.iter().position(|m| m.origin == MediaOrigin::Screen).unwrap();
    let screen_entry = &media[screen_at];
    assert!(screen_entry.hidden);
    if screen_entry.activate.is_none() {
        panic!("no activation: {screen_entry:?}");
    }
    let MediaAction::Rendition { op, rendition, .. } = screen_entry.activate.as_deref().unwrap() else { panic!("not a rendition") };
    assert_eq!(*op, Some(reader_core::media::RenditionOp::Play));
    let r = rendition.as_ref().unwrap();
    assert_eq!((r.play.volume, r.play.repeat), (0.5, MediaRepeat::Forever));
    assert!(r.play.show_controls && r.play.auto_play);
    let mut bytes = Vec::new();
    doc.open_page_media(0, screen_at, doc.rights()).unwrap().write_to(&mut bytes).unwrap();
    assert_eq!(bytes, clip);
}

#[test]
fn eight_bit_pcm_is_raw_and_round_trips() {
    let samples: Vec<u8> = (0..40u32).map(|i| (i * 5) as u8).collect();
    let wav8 = wav(1, 8, 8000, 1, &samples, false);
    let (params, raw) = reader_ops::edit::media_author::parse_wav(&wav8).unwrap();
    assert_eq!((params.rate, params.channels, params.bits), (8000, 1, 8));
    assert_eq!(params.encoding, reader_core::sound::SoundEncoding::Raw);
    assert_eq!(raw, samples, "8-bit PCM stays as it came");

    let base = edit::blank_pdf(200.0, 200.0);
    let mut d = open(&base);
    d.apply(Op::AddSound { spec: SoundAnnotSpec { page: 0, rect: [10.0, 10.0, 30.0, 30.0], bytes: Arc::new(wav8), title: None, icon: None, hidden: false, color: None, ocg: None, poster: None } }).unwrap();
    let mut out = Vec::new();
    d.save_to(&mut out, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();
    let doc = Document::from_bytes(out, None).unwrap();
    let mut bytes = Vec::new();
    doc.open_page_media(0, 0, doc.rights()).unwrap().write_to(&mut bytes).unwrap();
    let played: Vec<i16> = bytes[44..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    let expected: Vec<i16> = samples.iter().map(|&b| ((b as i16) - 128) << 8).collect();
    assert_eq!(played, expected);
}

#[test]
fn authored_media_links_report_and_edit() {
    let base = edit::blank_pdf(300.0, 400.0);
    let mut d = open(&base);
    // A hidden screen a link can point at.
    let clip = mp3();
    let OpResult::Annot(screen) = d
        .apply(Op::AddScreenMedia {
            spec: ScreenMediaSpec {
                page: 0,
                rect: [2.0, 2.0, 3.0, 3.0],
                file_name: "bed.mp3".into(),
                bytes: Arc::new(clip.clone()),
                title: Some("Bed".into()),
                hidden: true,
                show_controls: false,
                volume: None,
                repeat: false,
                auto_play: false,
                ocg: None,
                poster: None,
            },
        })
        .unwrap()
    else {
        panic!("not a screen");
    };
    let frames: Vec<i16> = (0..32).map(|i| (i as i16 - 16) * 500).collect();
    let wav8 = wav(1, 16, 16000, 1, &pcm16(&frames), false);
    let _sound_link = d
        .apply(Op::AddLink {
            page: 0,
            spec: LinkSpec::new([10.0, 300.0, 80.0, 320.0], LinkTarget::Sound { bytes: Arc::new(wav8.clone()), volume: Some(0.4), synchronous: true, repeat: true, mix: true }),
        })
        .unwrap();
    d.apply(Op::AddLink { page: 0, spec: LinkSpec::new([90.0, 300.0, 160.0, 320.0], LinkTarget::Rendition { screen, op: 0 }) }).unwrap();
    d.apply(Op::AddLink {
        page: 0,
        spec: LinkSpec::new([170.0, 300.0, 240.0, 320.0], LinkTarget::RenditionAudio { file_name: "one.mp3".into(), bytes: Arc::new(mp3()), title: Some("One".into()), op: 0, show_controls: false, volume: Some(0.8), repeat: false }),
    })
    .unwrap();
    let mut out = Vec::new();
    d.save_to(&mut out, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();

    // reader-core decodes each action and opens its clip.
    let doc = Document::from_bytes(out.clone(), None).unwrap();
    let links = doc.links(0);
    let media_links: Vec<&CoreLinkTarget> = links.iter().map(|l| &l.target).filter(|t| matches!(t, CoreLinkTarget::Media(_))).collect();
    assert_eq!(media_links.len(), 3, "{links:?}");
    let mut saw_sound = false;
    let mut saw_rendition = false;
    for t in media_links {
        let CoreLinkTarget::Media(action) = t else { continue };
        match action.as_ref() {
            MediaAction::Sound { sound, params, volume, repeat, mix } => {
                saw_sound = true;
                assert_eq!((params.rate, params.channels, params.bits), (16000, 1, 16));
                assert_eq!(*volume, 0.4);
                assert!(*repeat && *mix);
                let source = MediaSource::LegacySound { obj: *sound, params: *params };
                let mut bytes = Vec::new();
                doc.open_media_stream(&source, doc.rights(), reader_core::media::TempFile::Never).unwrap().write_to(&mut bytes).unwrap();
                let played: Vec<i16> = bytes[44..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
                assert_eq!(played, frames);
            }
            MediaAction::Rendition { op, rendition, .. } => {
                saw_rendition = true;
                assert!(op.is_some());
                let r = rendition.as_ref().expect("a viable rendition the reader can play");
                let mut bytes = Vec::new();
                doc.open_media_stream(&r.source, doc.rights(), r.temp_file).unwrap().write_to(&mut bytes).unwrap();
                assert_eq!(&bytes[..3], b"ID3", "the rendition's clip opens as the MP3 it embedded");
            }
            other => panic!("unexpected action {other:?}"),
        }
    }
    assert!(saw_sound && saw_rendition);

    // links::list reports the kinds; editing the area and border keeps the action.
    let mut d = open(&out);
    let listed = links::list(&d, 0).unwrap();
    assert!(listed.iter().any(|l| l.kind == "sound"), "{listed:?}");
    assert!(listed.iter().any(|l| l.kind == "rendition"), "{listed:?}");
    let sound_view = listed.iter().find(|l| l.kind == "sound").unwrap();
    let sound_ref = sound_view.annot.unwrap();
    let mut spec = links::spec_of(&d, 0, sound_ref).unwrap();
    assert!(matches!(spec.target, LinkTarget::SoundRef { .. }), "{spec:?}");
    spec.rect = [12.0, 302.0, 82.0, 322.0];
    spec.border_width = 2.0;
    links::edit(&mut d, 0, sound_ref, &spec).unwrap();
    let rend_view = listed.iter().find(|l| l.kind == "rendition").unwrap();
    let rend_ref = rend_view.annot.unwrap();
    let mut rspec = links::spec_of(&d, 0, rend_ref).unwrap();
    rspec.border_width = 1.5;
    links::edit(&mut d, 0, rend_ref, &rspec).unwrap();
    let mut out2 = Vec::new();
    d.save_to(&mut out2, &SaveOptions { mode: edit::SaveMode::Rewrite, ..Default::default() }).unwrap();

    let doc = Document::from_bytes(out2, None).unwrap();
    let still: Vec<_> = doc.links(0).into_iter().filter(|l| matches!(l.target, CoreLinkTarget::Media(_))).collect();
    assert_eq!(still.len(), 3, "an edit dropped a media action: {still:?}");
    let link = doc.links(0).into_iter().find(|l| (l.rect[1] - 302.0).abs() < 1.0 && matches!(l.target, CoreLinkTarget::Media(_))).expect("the moved sound link");
    let CoreLinkTarget::Media(action) = &link.target else { unreachable!() };
    assert!(matches!(action.as_ref(), MediaAction::Sound { .. }));
}