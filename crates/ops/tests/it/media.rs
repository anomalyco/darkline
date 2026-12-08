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