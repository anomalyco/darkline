//! `darkline media`: the listing, extraction, refusals, and the MCP document op.

use crate::common::{json, ok, run, run_stdin, tmp};
use lopdf::{Document, Object, Stream, dictionary};
use std::path::{Path, PathBuf};

fn mp4() -> Vec<u8> {
    let mut b = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso2".to_vec();
    b.extend_from_slice(b"UNIQUE-CLIP-BYTES-1234");
    b.extend((0..200u32).map(|i| (i * 7) as u8));
    b
}

fn sound() -> Vec<u8> {
    (0..800u32).map(|i| (128.0 + 100.0 * (i as f64 / 20.0).sin()) as u8).collect()
}

fn stream(dict: lopdf::Dictionary, data: Vec<u8>) -> Stream {
    Stream::new(dict, data)
}

/// A two-page PDF: a Screen playing an MP4 and a legacy Sound on page 1 (both extractable).
fn fixture(dir: &Path) -> PathBuf {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let (p1, p2) = (doc.new_object_id(), doc.new_object_id());
    let ef = doc.add_object(stream(dictionary! { "Type" => "EmbeddedFile" }, mp4()));
    let fs = doc.add_object(dictionary! { "Type" => "Filespec", "F" => Object::string_literal("intro.mp4"), "UF" => Object::string_literal("intro.mp4"), "EF" => dictionary! { "F" => ef } });
    let clip = doc.add_object(dictionary! { "S" => "MCD", "N" => Object::string_literal("intro.mp4"), "CT" => Object::string_literal("video/mp4"), "D" => fs });
    let rendition = doc.add_object(dictionary! { "S" => "MR", "C" => clip });
    let screen = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Screen", "Rect" => vec![50.into(), 50.into(), 150.into(), 150.into()],
        "T" => Object::string_literal("Intro"),
        "A" => dictionary! { "S" => "Rendition", "OP" => 0, "R" => rendition },
    });
    let snd = doc.add_object(stream(dictionary! { "R" => 8000, "C" => 1, "B" => 8 }, sound()));
    let sound = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Sound", "Rect" => vec![50.into(), 200.into(), 100.into(), 250.into()],
        "Sound" => snd, "Name" => Object::string_literal("beep"),
    });
    doc.objects.insert(p1, Object::Dictionary(dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()], "Annots" => vec![Object::Reference(screen), Object::Reference(sound)] }));
    doc.objects.insert(p2, Object::Dictionary(dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()] }));
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 2, "Kids" => vec![p1.into(), p2.into()] }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let path = dir.join("media.pdf");
    doc.save(&path).unwrap();
    path
}

/// A Screen playing Flash and one playing a URL: listed, never extracted.
fn unsafe_fixture(dir: &Path) -> PathBuf {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let page = doc.new_object_id();
    let ef = doc.add_object(stream(dictionary! { "Type" => "EmbeddedFile" }, b"FWS\x0a\x00\x00\x00evil flash".to_vec()));
    let fs = doc.add_object(dictionary! { "Type" => "Filespec", "F" => Object::string_literal("evil.swf"), "EF" => dictionary! { "F" => ef } });
    let clip = doc.add_object(dictionary! { "S" => "MCD", "N" => Object::string_literal("evil.swf"), "CT" => Object::string_literal("application/x-shockwave-flash"), "D" => fs });
    let rendition = doc.add_object(dictionary! { "S" => "MR", "C" => clip });
    let screen = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Screen", "Rect" => vec![10.into(), 10.into(), 100.into(), 100.into()], "A" => dictionary! { "S" => "Rendition", "OP" => 0, "R" => rendition } });
    let ext = doc.add_object(dictionary! { "Type" => "Filespec", "FS" => "URL", "F" => Object::string_literal("https://example.com/a.mp4"), "UF" => Object::string_literal("https://example.com/a.mp4") });
    let eclip = doc.add_object(dictionary! { "S" => "MCD", "N" => Object::string_literal("https://example.com/a.mp4"), "D" => ext });
    let erendition = doc.add_object(dictionary! { "S" => "MR", "C" => eclip });
    let screen2 = doc.add_object(dictionary! { "Type" => "Annot", "Subtype" => "Screen", "Rect" => vec![120.into(), 10.into(), 200.into(), 100.into()], "A" => dictionary! { "S" => "Rendition", "OP" => 0, "R" => erendition } });
    doc.objects.insert(page, Object::Dictionary(dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 300.into(), 400.into()], "Annots" => vec![Object::Reference(screen), Object::Reference(screen2)] }));
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", catalog);
    let path = dir.join("unsafe.pdf");
    doc.save(&path).unwrap();
    path
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

#[test]
fn media_json_lists_and_extracts() {
    let d = tmp("media-cli");
    let f = fixture(&d);
    let v = json(&["media", &s(&f)]);
    assert_eq!(v["schema"], "reader.media/1");
    assert_eq!(v["count"], 2);
    assert_eq!(v["truncated"], false);
    assert_eq!(v["items"][0]["kind"], "screen");
    assert_eq!(v["items"][0]["action"]["kind"], "rendition");
    assert_eq!(v["items"][0]["clip"]["file"], "intro.mp4");
    assert_eq!(v["items"][1]["kind"], "sound");

    // A bare --extract takes them all: the video as stored, the sound as WAV.
    let out = d.join("out");
    ok(&["media", &s(&f), "--extract", "-o", &s(&out)]);
    let video = out.join("media-media1.mp4");
    let wav = out.join("media-media2.wav");
    assert_eq!(std::fs::read(&video).unwrap(), mp4());
    let w = std::fs::read(&wav).unwrap();
    assert_eq!(&w[..4], b"RIFF");
    assert_eq!(&w[8..12], b"WAVE");
    // 44-byte header and 16-bit samples of the 8-bit ones encoded.
    assert_eq!(w.len(), 44 + 800 * 2);

    // JSON too, with the extracted list.
    let v = json(&["media", &s(&f), "--extract", "2", "-o", &s(&d.join("one"))]);
    assert_eq!(v["extracted"][0]["index"], 2);
    assert_eq!(v["extracted"][0]["mime"], "audio/wav");
}

#[test]
fn media_refuses_active_content_and_external_files() {
    let d = tmp("media-unsafe");
    let f = unsafe_fixture(&d);
    let v = json(&["media", &s(&f)]);
    assert_eq!(v["count"], 2);
    for (index, why) in [("1", "not media"), ("2", "external")] {
        let out = d.join(format!("out{index}"));
        let o = run(&["media", &s(&f), "--extract", index, "-o", &s(&out)]);
        assert!(!o.status.success(), "extracted {index}");
        assert_eq!(o.status.code(), Some(6));
        let err = String::from_utf8_lossy(&o.stderr);
        assert!(err.contains(why), "{index}: {err}");
        assert!(std::fs::read_dir(&out).map(|mut i| i.next().is_none()).unwrap_or(true), "{index} wrote a file");
    }
    let o = run(&["media", &s(&f), "--extract", "9", "-o", &s(&d.join("bad"))]);
    assert_eq!(o.status.code(), Some(2));
}

#[test]
fn mcp_document_media_is_structured_and_untrusted() {
    let d = tmp("media-mcp");
    let f = fixture(&d);
    // The media op is one of document's: read-only, and clips are never pulled through it.
    let msgs = format!(
        "{}\n{}\n{}\n",
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        serde_json::json!({"jsonrpc":"2.0","id":2,"method":"tools/call","params":{"name":"document","arguments":{"file":s(&f),"op":"media"}}}),
    );
    let o = run_stdin(&["mcp", "--root", &s(&d)], msgs.as_bytes());
    let replies: Vec<serde_json::Value> = String::from_utf8(o.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let r = replies.iter().find(|r| r["id"] == 2).expect("a reply");
    assert_eq!(r["result"]["isError"], false, "{r}");
    assert_eq!(r["result"]["_meta"]["untrustedContent"], true, "{r}");
    let v = &r["result"]["structuredContent"];
    assert_eq!(v["count"], 2);
    assert_eq!(v["items"][0]["kind"], "screen");
    let _ = s(&d);
}