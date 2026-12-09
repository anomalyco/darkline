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
// ---- Adding media: /Sound and /Screen annotations, through the CLI, the ops API and MCP ----

fn pcm16(frames: &[i16]) -> Vec<u8> {
    frames.iter().flat_map(|s| s.to_le_bytes()).collect()
}

/// A RIFF/WAVE file with `fmt ` and `data` (a `LIST` chunk in between when `extra`).
fn wav_file(tag: u16, bits: u16, rate: u32, channels: u16, samples: &[u8], extra: bool) -> Vec<u8> {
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
        body.extend_from_slice(b"LIST");
        body.extend_from_slice(&3u32.to_le_bytes());
        body.extend_from_slice(b"INF\0");
    }
    body.extend_from_slice(b"data");
    body.extend_from_slice(&(samples.len() as u32).to_le_bytes());
    body.extend_from_slice(samples);
    let mut out = b"RIFF".to_vec();
    out.extend_from_slice(&(body.len() as u32).to_le_bytes());
    out.extend_from_slice(&body);
    out
}

fn mp3() -> Vec<u8> {
    let mut b = b"ID3\x04\x00\x00\x00\x00\x00\x00".to_vec();
    b.extend_from_slice(b"\xFF\xFB\x90\x00");
    b.extend((0..300u32).map(|i| (i * 11) as u8));
    b
}

fn blank(d: &Path, name: &str) -> PathBuf {
    let p = d.join(name);
    std::fs::write(&p, reader_ops::edit::blank_pdf(300.0, 400.0)).unwrap();
    p
}

fn tiny_png() -> Vec<u8> {
    let mut out = Vec::new();
    {
        let mut e = png::Encoder::new(&mut out, 2, 2);
        e.set_color(png::ColorType::Rgb);
        e.set_depth(png::BitDepth::Eight);
        let mut w = e.write_header().unwrap();
        w.write_image_data(&[255, 0, 0, 0, 255, 0, 0, 0, 255, 255, 255, 0]).unwrap();
    }
    out
}

fn core_media_bytes(path: &Path, index: usize) -> Vec<u8> {
    let doc = reader_core::Document::from_bytes(std::fs::read(path).unwrap(), None).unwrap();
    let mut out = Vec::new();
    doc.open_page_media(0, index, doc.rights()).unwrap().write_to(&mut out).unwrap();
    out
}

#[test]
fn media_add_sound_and_screen_round_trip() {
    let d = tmp("media-add");
    let base = blank(&d, "base.pdf");
    let frames: Vec<i16> = (0..48).map(|i| ((i as f64 * 0.5).sin() * 8000.0) as i16).collect();
    let wav = d.join("tone.wav");
    std::fs::write(&wav, wav_file(1, 16, 22050, 2, &pcm16(&frames), true)).unwrap();

    // A /Sound annotation from a WAV: listed with its exact rate, channels, bits and encoding.
    let sound_pdf = d.join("sound.pdf");
    let v = json(&["media", "add", &s(&base), "-p", "1", "--file", &s(&wav), "--kind", "sound", "--box", "20,20,40,20", "--title", "Tone", "-o", &s(&sound_pdf)]);
    assert_eq!(v["details"]["kind"], "sound", "{v}");
    let list = json(&["media", &s(&sound_pdf)]);
    assert_eq!(list["count"], 1, "{list}");
    let item = &list["items"][0];
    assert_eq!(item["kind"], "sound");
    assert_eq!(item["title"], "Tone");
    let snd = &item["action"]["sound"];
    assert_eq!((snd["rate"].as_u64(), snd["channels"].as_u64(), snd["bits"].as_u64()), (Some(22050), Some(2), Some(16)), "{snd}");
    assert_eq!(snd["encoding"], "Signed");

    // --extract writes a WAV of the same samples.
    let dir = d.join("extracted-sound");
    ok(&["media", &s(&sound_pdf), "--extract", "-o", &s(&dir)]);
    let extracted = std::fs::read(dir.join("sound-media1.wav")).unwrap();
    assert_eq!(&extracted[..4], b"RIFF");
    let got: Vec<i16> = extracted[44..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes([c[0], c[1]])).collect();
    assert_eq!(got, frames);
    let bytes = core_media_bytes(&sound_pdf, 0);
    assert_eq!(bytes[44..].as_chunks::<2>().0.iter().map(|c| i16::from_le_bytes([c[0], c[1]])).collect::<Vec<_>>(), frames);

    // A hidden /Screen playing an MP3, with a poster; then one playing a WAV.
    let clip = mp3();
    let mp3_path = d.join("tone.mp3");
    std::fs::write(&mp3_path, &clip).unwrap();
    let poster = d.join("poster.png");
    std::fs::write(&poster, tiny_png()).unwrap();
    let screen_pdf = d.join("screen.pdf");
    let v = json(&["media", "add", &s(&base), "-p", "1", "--file", &s(&mp3_path), "--kind", "screen", "--hidden", "--poster", &s(&poster), "--volume", "0.5", "--repeat", "-o", &s(&screen_pdf)]);
    assert_eq!(v["details"]["kind"], "screen", "{v}");
    let list = json(&["media", &s(&screen_pdf)]);
    assert_eq!(list["items"][0]["kind"], "screen");
    assert_eq!(list["items"][0]["clip"]["mime"], "audio/mpeg");
    assert!(list["items"][0]["flags"].as_array().unwrap().iter().any(|f| f == "hidden"), "{list}");
    assert_eq!(list["items"][0]["poster"], true, "{list}");
    let dir = d.join("extracted-screen");
    ok(&["media", &s(&screen_pdf), "--extract", "-o", &s(&dir)]);
    assert_eq!(std::fs::read(dir.join("screen-media1.mp3")).unwrap(), clip);
    assert_eq!(core_media_bytes(&screen_pdf, 0), clip);
    let doc = reader_core::Document::from_bytes(std::fs::read(&screen_pdf).unwrap(), None).unwrap();
    assert!(doc.media(0)[0].hidden);

    let wav_screen = d.join("wav-screen.pdf");
    json(&["media", "add", &s(&base), "-p", "1", "--file", &s(&wav), "--kind", "screen", "--box", "10,10,50,30", "-o", &s(&wav_screen)]);
    let wav_bytes = std::fs::read(&wav).unwrap();
    let list = json(&["media", &s(&wav_screen)]);
    assert_eq!(list["items"][0]["clip"]["mime"], "audio/wav", "{list}");
    assert_eq!(core_media_bytes(&wav_screen, 0), wav_bytes, "a WAV screen reads back as the file it embedded");

    // Active content is refused, whatever the extension says.
    let evil = d.join("evil.mp3");
    std::fs::write(&evil, b"FWS\x0a\x00\x00\x00not audio").unwrap();
    let o = run(&["media", "add", &s(&base), "-p", "1", "--file", &s(&evil), "--kind", "screen", "--box", "10,10,10,10", "-o", &s(&d.join("evil.pdf"))]);
    assert!(!o.status.success());
    assert!(String::from_utf8_lossy(&o.stderr).contains("not audio"), "{}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn media_links_report_and_edit() {
    let d = tmp("media-links");
    let base = blank(&d, "base.pdf");
    let frames: Vec<i16> = (0..32).map(|i| (i as i16 - 16) * 400).collect();
    let wav = d.join("tone.wav");
    std::fs::write(&wav, wav_file(1, 16, 16000, 1, &pcm16(&frames), false)).unwrap();
    let clip = mp3();
    let mp3_path = d.join("bed.mp3");
    std::fs::write(&mp3_path, &clip).unwrap();

    // A hidden screen, so a link can name it.
    let with_screen = d.join("with-screen.pdf");
    let v = json(&["media", "add", &s(&base), "-p", "1", "--file", &s(&mp3_path), "--kind", "screen", "--hidden", "-o", &s(&with_screen)]);
    assert_eq!(v["details"]["kind"], "screen");
    // The id to name in a link is the one the saved file lists (a new object is renumbered on save).
    let screen_id = json(&["media", &s(&with_screen)])["items"][0]["id"].as_str().unwrap().to_string();

    // Three links: a /Sound action, a rendition on that screen, and a one-step rendition file.
    let one = d.join("one.pdf");
    let v = json(&["link", "add", &s(&with_screen), "-p", "1", "--box", "10,300,80,20", "--sound", &s(&wav), "--volume", "0.4", "--synchronous", "--repeat", "--mix", "-o", &s(&one)]);
    assert!(v["details"]["id"].as_str().is_some(), "{v}");
    let two = d.join("two.pdf");
    json(&["link", "add", &s(&one), "-p", "1", "--box", "90,300,80,20", "--rendition", &screen_id, "--rendition-op", "play", "-o", &s(&two)]);
    let three = d.join("three.pdf");
    json(&["link", "add", &s(&two), "-p", "1", "--box", "170,300,80,20", "--rendition-file", &s(&mp3_path), "--title", "One", "--rendition-op", "play-or-resume", "--volume", "0.8", "-o", &s(&three)]);

    // links reports both kinds, and reader-core decodes each into an action with a playable clip.
    let listed = json(&["links", &s(&three), "--no-text"]);
    let kinds: Vec<&str> = listed["links"].as_array().unwrap().iter().filter_map(|l| l["kind"].as_str()).collect();
    assert_eq!(kinds.iter().filter(|k| **k == "sound").count(), 1, "{listed}");
    assert_eq!(kinds.iter().filter(|k| **k == "rendition").count(), 2, "{listed}");

    let doc = reader_core::Document::from_bytes(std::fs::read(&three).unwrap(), None).unwrap();
    let page_links = doc.links(0);
    let actions: Vec<&reader_core::media::MediaAction> = page_links
        .iter()
        .filter_map(|l| match &l.target {
            reader_core::outline::LinkTarget::Media(a) => Some(a.as_ref()),
            _ => None,
        })
        .collect();
    assert_eq!(actions.len(), 3, "{actions:?}");
    let sound = actions.iter().find(|a| matches!(a, reader_core::media::MediaAction::Sound { .. })).unwrap();
    let reader_core::media::MediaAction::Sound { params, volume, repeat, mix, .. } = sound else { unreachable!() };
    assert_eq!((params.rate, params.channels, params.bits), (16000, 1, 16));
    assert_eq!(*volume, 0.4);
    assert!(*repeat && *mix);
    let rendition = actions.iter().find(|a| matches!(a, reader_core::media::MediaAction::Rendition { .. })).unwrap();
    let reader_core::media::MediaAction::Rendition { op, rendition, .. } = rendition else { unreachable!() };
    assert_eq!(*op, Some(reader_core::media::RenditionOp::Play));
    assert!(rendition.as_ref().unwrap().source.is_playable());

    // Editing a sound link's area keeps its action.
    let sound_id = listed["links"].as_array().unwrap().iter().find(|l| l["kind"] == "sound").unwrap()["id"].as_str().unwrap().to_string();
    let four = d.join("four.pdf");
    let v = json(&["link", "edit", &s(&three), "-p", "1", "--id", &sound_id, "--box", "12,302,82,20", "-o", &s(&four)]);
    assert_eq!(v["details"]["rect"][0], 12.0, "{v}");
    let listed = json(&["links", &s(&four), "--no-text"]);
    assert!(listed["links"].as_array().unwrap().iter().any(|l| l["kind"] == "sound"), "{listed}");
    let doc = reader_core::Document::from_bytes(std::fs::read(&four).unwrap(), None).unwrap();
    assert_eq!(doc.links(0).iter().filter(|l| matches!(l.target, reader_core::outline::LinkTarget::Media(_))).count(), 3, "an edit dropped a media action");
}

fn mcp_call(dir: &Path, name: &str, args: serde_json::Value) -> serde_json::Value {
    let call = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
    let o = run_stdin(&["mcp", "--root", &s(dir)], format!("{call}\n").as_bytes());
    let out = String::from_utf8(o.stdout).unwrap();
    let line = out.lines().find(|l| !l.trim().is_empty()).unwrap_or_else(|| panic!("no reply: {out}"));
    let v: serde_json::Value = serde_json::from_str(line).unwrap();
    assert_eq!(v["result"]["isError"], false, "{v}");
    v["result"]["structuredContent"].clone()
}

#[test]
fn mcp_adds_sound_and_screen_media() {
    let d = tmp("media-add-mcp");
    let base = blank(&d, "base.pdf");
    let frames: Vec<i16> = (0..24).map(|i| (i as i16 - 12) * 700).collect();
    let wav = d.join("tone.wav");
    std::fs::write(&wav, wav_file(1, 16, 11025, 1, &pcm16(&frames), false)).unwrap();
    let clip = mp3();
    let mp3_path = d.join("bed.mp3");
    std::fs::write(&mp3_path, &clip).unwrap();

    let sound_pdf = d.join("mcp-sound.pdf");
    let v = mcp_call(&d, "document", serde_json::json!({"file": s(&base), "op": "add_media", "page": 1, "path": s(&wav), "kind": "sound", "rect": [10.0, 10.0, 40.0, 30.0], "title": "Tone", "output": s(&sound_pdf)}));
    assert_eq!(v["kind"], "sound", "{v}");
    let list = mcp_call(&d, "document", serde_json::json!({"file": s(&sound_pdf), "op": "media"}));
    assert_eq!(list["count"], 1);
    assert_eq!(list["items"][0]["action"]["sound"]["rate"], 11025);

    let screen_pdf = d.join("mcp-screen.pdf");
    let v = mcp_call(&d, "document", serde_json::json!({"file": s(&base), "op": "add_media", "page": 1, "path": s(&mp3_path), "kind": "screen", "hidden": true, "volume": 0.3, "repeat": true, "output": s(&screen_pdf)}));
    assert_eq!(v["kind"], "screen", "{v}");
    let list = mcp_call(&d, "document", serde_json::json!({"file": s(&screen_pdf), "op": "media"}));
    assert_eq!(list["items"][0]["clip"]["mime"], "audio/mpeg");
    assert!(list["items"][0]["flags"].as_array().unwrap().iter().any(|f| f == "hidden"), "{list}");
    assert_eq!(core_media_bytes(&screen_pdf, 0), clip);

    // Annotations' add_link takes a sound path and a rendition target.
    let screen_id = mcp_call(&d, "annotations", serde_json::json!({"file": s(&screen_pdf), "op": "list_links"}));
    assert!(screen_id["links"].as_array().unwrap().is_empty(), "{screen_id}");
    let link_pdf = d.join("mcp-link.pdf");
    let v = mcp_call(&d, "annotations", serde_json::json!({"file": s(&screen_pdf), "op": "add_link", "page": 1, "rect": [10.0, 100.0, 80.0, 120.0], "sound": s(&wav), "volume": 0.6, "repeat": true, "mix": true, "output": s(&link_pdf)}));
    assert_eq!(v["page"], 1, "{v}");
    let listed = mcp_call(&d, "annotations", serde_json::json!({"file": s(&link_pdf), "op": "list_links"}));
    assert!(listed["links"].as_array().unwrap().iter().any(|l| l["kind"] == "sound"), "{listed}");
    let doc = reader_core::Document::from_bytes(std::fs::read(&link_pdf).unwrap(), None).unwrap();
    assert!(doc.links(0).iter().any(|l| matches!(&l.target, reader_core::outline::LinkTarget::Media(a) if matches!(a.as_ref(), reader_core::media::MediaAction::Sound { .. }))));
}