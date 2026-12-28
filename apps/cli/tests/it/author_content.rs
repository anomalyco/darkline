//! Authoring a document from nothing: blank pages, shapes, placed text and images, in standard
//! fonts and embedded ones, ending as a PDF that reads, searches, renders and stays encrypted as
//! its input was. The MCP surface does the same round trip.

use crate::common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// The repository's handwriting font (SIL OFL), for an embedded face.
fn dancing_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../desktop/assets/DancingScript.ttf")
}

/// A rendered PNG's pixels as RGB, its alpha run over white.
fn pixels(path: &Path) -> (u32, u32, Vec<[u8; 3]>) {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = dec.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    let n = info.width as usize * info.height as usize;
    let px: Vec<[u8; 3]> = match info.color_type {
        png::ColorType::Rgba => buf.as_chunks::<4>().0.iter().map(|p| {
            let a = p[3] as u32;
            [((p[0] as u32 * a + 255 * (255 - a)) / 255) as u8, ((p[1] as u32 * a + 255 * (255 - a)) / 255) as u8, ((p[2] as u32 * a + 255 * (255 - a)) / 255) as u8]
        }).collect(),
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().map(|p| [p[0], p[1], p[2]]).collect(),
        kind => panic!("render wrote {kind:?}"),
    };
    assert_eq!(px.len(), n);
    (info.width, info.height, px)
}

/// Pixels that aren't white (text drawn), and ones that are red (a fill).
fn ink(path: &Path) -> (usize, usize) {
    let (_, _, px) = pixels(path);
    let nonwhite = px.iter().filter(|p| **p != [255, 255, 255]).count();
    let red = px.iter().filter(|p| p[0] > 200 && p[1] < 180 && p[2] < 180).count();
    (nonwhite, red)
}

#[test]
fn create_makes_pages_of_the_size_asked_for() {
    let d = tmp("author-create");
    let f = d.join("blank.pdf");
    let rep = json(&["create", "-o", s(&f), "--pages", "4", "--size", "300x400"]);
    assert_eq!(rep["outputs"][0]["pages"], 4);
    let info = json(&["info", s(&f)]);
    assert_eq!(info["page_count"], 4);
    for p in info["pages"].as_array().unwrap() {
        assert_eq!((p["width"].as_f64().unwrap(), p["height"].as_f64().unwrap()), (300.0, 400.0));
    }
    // Landscape swaps them; stdout is the PDF alone.
    let o = run(&["create", "-o", "-", "--pages", "2", "--size", "a5", "--landscape"]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    assert!(o.stdout.starts_with(b"%PDF-") && o.stdout.trim_ascii_end().ends_with(b"%%EOF"));
    let side = d.join("side.pdf");
    std::fs::write(&side, &o.stdout).unwrap();
    let info = json(&["info", s(&side)]);
    assert_eq!(info["page_count"], 2);
    assert_eq!((info["pages"][0]["width"].as_f64().unwrap(), info["pages"][0]["height"].as_f64().unwrap()), (595.28, 419.53));
    // Nothing is written with --dry-run.
    let dry = d.join("dry.pdf");
    let rep = json(&["create", "-o", s(&dry), "--pages", "1", "--dry-run"]);
    assert_eq!(rep["dry_run"], true);
    assert!(!dry.exists());
}

#[test]
fn embedded_text_reads_searches_and_renders_as_typed() {
    let d = tmp("author-text");
    let font = dancing_script();
    assert!(font.exists(), "{}", font.display());
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "1", "--size", "letter"]);
    let out = d.join("text.pdf");
    let text = "Café — naïve";
    let run = json(&["add-text", s(&base), "-p", "1", "--text", text, "--at", "40,60,360,200", "--font-file", s(&font), "--size", "20", "-o", s(&out)]);
    assert_eq!(run["outputs"][0]["pages"], 1);
    // The font is the embedded subset, a Type0 with its ToUnicode map.
    let fonts = json(&["fonts", s(&out)]);
    let embedded = fonts["fonts"].as_array().unwrap().iter().find(|f| f["type"] == "Type0").expect("no Type0 font");
    assert_eq!(embedded["embedded"], true);
    assert_eq!(embedded["subset"], true);
    assert_eq!(embedded["cid_type"], "CIDFontType2");
    assert_eq!(embedded["to_unicode"], true);
    let pages = json_lines(&["text", s(&out)]);
    assert!(pages[0]["text"].as_str().unwrap().contains(text), "{}", pages[0]);
    for q in ["naïve", "Café", "—"] {
        let hit = json(&["search", s(&out), q]);
        assert!(hit["hit_count"].as_u64().unwrap() >= 1, "{q} not found: {hit}");
    }
    let png = d.join("page.png");
    json(&["render", s(&out), "-p", "1", "--dpi", "60", "-o", s(&png)]);
    let (ink, _) = ink(&png);
    assert!(ink > 50, "the text drew nothing ({ink} pixels)");
}

/// A real bug's guard: lines past the bottom of a box were left out of the PDF without a word.
#[test]
fn text_a_box_has_no_room_for_is_reported_and_carries_on_below() {
    let d = tmp("author-text-rest");
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "1", "--size", "letter"]);
    // Seven lines at this size: the first sentence wraps once.
    let text = "Alpha wraps onto a second line in a box this narrow.\nBravo\nCharlie\nDelta\nEcho\nFoxtrot ends it.";
    let (one, two) = (d.join("one.pdf"), d.join("two.pdf"));
    let rep = json(&["add-text", s(&base), "-p", "1", "--text", text, "--at", "40,60,200,50", "--size", "10", "-o", s(&one)]);
    assert_eq!(rep["warnings"][0], "3 of 7 lines didn't fit in the box and were left out", "{rep}");
    let set = &rep["details"];
    assert_eq!((set["lines"].as_u64(), set["rest"].as_str()), (Some(4), Some("Delta\nEcho\nFoxtrot ends it.")), "{rep}");
    assert_eq!(set["text_rect"][3], 108.0, "four lines of 12 points from 60: {rep}");
    // The rest goes on where the first text ended, and the page then reads as it was given.
    let rep = json(&["add-text", s(&one), "-p", "1", "--text", set["rest"].as_str().unwrap(), "--at", "40,108,200,50", "--size", "10", "-o", s(&two)]);
    assert!(rep.get("warnings").is_none() && rep["details"].get("rest").is_none(), "{rep}");
    let read = json_lines(&["text", s(&two)])[0]["text"].as_str().unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(read, text.split_whitespace().collect::<Vec<_>>().join(" "));

    let out = mcp_call(&d, "content", serde_json::json!({"file": s(&base), "op": "add_text", "page": 1, "output": s(&d.join("mcp.pdf")), "text": text, "rect": [40, 60, 240, 110], "font_size": 10}));
    assert_eq!((out["rest"].as_str(), out["warnings"].as_array().map(Vec::len)), (Some("Delta\nEcho\nFoxtrot ends it."), Some(1)), "{out}");
}

#[test]
fn text_overflow_edges_dry_run_and_limits_are_reported() {
    let d = tmp("author-text-edges");
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "1", "--size", "letter"]);
    let font = dancing_script();
    assert!(font.exists(), "{}", font.display());

    // A trailing newline doesn't make a phantom line.
    let two = d.join("two.pdf");
    let rep = json(&["add-text", s(&base), "-p", "1", "--text", "Alpha\nBravo\n", "--at", "40,60,200,24", "--size", "10", "-o", s(&two)]);
    assert_eq!((rep["details"]["lines"].as_u64(), rep.get("warnings").is_some(), rep["details"].get("rest").is_some()), (Some(2), false, false), "{rep}");
    let mcp_two = d.join("mcp-two.pdf");
    let out = mcp_call(&d, "content", serde_json::json!({"file": s(&base), "op": "add_text", "page": 1, "output": s(&mcp_two), "text": "Alpha\nBravo\n", "rect": [40, 60, 240, 84], "font_size": 10}));
    assert_eq!((out["lines"].as_u64(), out.get("warnings").is_some(), out.get("rest").is_some()), (Some(2), false, false), "{out}");

    // "Alpha\n\n" in a one-line box leaves just the second newline; it sets cleanly on retry.
    let one = d.join("one.pdf");
    let rep = json(&["add-text", s(&base), "-p", "1", "--text", "Alpha\n\n", "--at", "40,60,200,12", "--size", "10", "-o", s(&one)]);
    assert_eq!(rep["details"]["rest"].as_str(), Some("\n"), "{rep}");
    let retry = d.join("mcp-retry.pdf");
    let out = mcp_call(&d, "content", serde_json::json!({"file": s(&base), "op": "add_text", "page": 1, "output": s(&retry), "text": "\n", "rect": [40, 60, 240, 72], "font_size": 10}));
    assert!(out.get("warnings").is_none() && out.get("rest").is_none(), "{out}");

    // Wrapping mid-paragraph cuts at a byte offset in multi-byte UTF-8; the rest carries on cleanly.
    let text = "Café naïve brûlée continues";
    let cut = d.join("cut.pdf");
    let rep = json(&["add-text", s(&base), "-p", "1", "--text", text, "--at", "40,60,25,21", "--font-file", s(&font), "--size", "18", "-o", s(&cut)]);
    let set = &rep["details"];
    assert_eq!(set["rest"].as_str(), Some("naïve brûlée continues"), "{rep}");
    let rest = set["rest"].as_str().unwrap();
    let bottom = set["text_rect"][3].as_f64().unwrap();
    let continued = d.join("continued.pdf");
    let at = format!("40,{bottom},25,0");
    let rep = json(&["add-text", s(&cut), "-p", "1", "--text", rest, "--at", &at, "--font-file", s(&font), "--size", "18", "-o", s(&continued)]);
    assert!(rep.get("warnings").is_none() && rep["details"].get("rest").is_none(), "{rep}");
    let read = json_lines(&["text", s(&continued)])[0]["text"].as_str().unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(read, text, "continuation lost text");

    // A cut on a blank line leaves the newline and the rest of the text.
    let blank = d.join("blank.pdf");
    let rep = json(&["add-text", s(&base), "-p", "1", "--text", "Alpha\n\nBravo\nCharlie", "--at", "40,60,200,15", "--size", "10", "-o", s(&blank)]);
    let set = &rep["details"];
    assert_eq!(set["rest"].as_str(), Some("\nBravo\nCharlie"), "{rep}");
    let bottom = set["text_rect"][3].as_f64().unwrap();
    let continued = d.join("blank-continued.pdf");
    let at = format!("40,{bottom},200,0");
    let rep = json(&["add-text", s(&blank), "-p", "1", "--text", set["rest"].as_str().unwrap(), "--at", &at, "--size", "10", "-o", s(&continued)]);
    assert!(rep.get("warnings").is_none() && rep["details"].get("rest").is_none(), "{rep}");
    let read = json_lines(&["text", s(&continued)])[0]["text"].as_str().unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(read, "Alpha Bravo Charlie");

    // Plain output warns on stderr; dry-run reports the cut without writing a file.
    let plain = d.join("plain.pdf");
    let o = run(&["add-text", s(&base), "-p", "1", "--text", "Alpha\nBravo", "--at", "40,60,200,12", "--size", "10", "-o", s(&plain)]);
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("warning: 1 of 2 lines didn't fit in the box and were left out"), "{err}");
    let dry = d.join("dry.pdf");
    let rep = json(&["add-text", s(&base), "-p", "1", "--text", "Alpha\nBravo", "--at", "40,60,200,12", "--size", "10", "-o", s(&dry), "--dry-run"]);
    assert_eq!(rep["dry_run"], true, "{rep}");
    assert_eq!(rep["warnings"].as_array().map(Vec::len), Some(1), "{rep}");
    assert_eq!((rep["details"]["lines"].as_u64(), rep["details"]["rest"].as_str(), rep["details"]["text_rect"].as_array().map(Vec::len)), (Some(1), Some("Bravo"), Some(4)), "{rep}");
    assert!(!dry.exists());
    let mcp_dry = d.join("mcp-dry.pdf");
    let out = mcp_call(&d, "content", serde_json::json!({"file": s(&base), "op": "add_text", "page": 1, "output": s(&mcp_dry), "text": "Alpha\nBravo", "rect": [40, 60, 240, 72], "font_size": 10, "dry_run": true}));
    assert_eq!(out["dry_run"], true, "{out}");
    assert_eq!(out["warnings"].as_array().map(Vec::len), Some(1), "{out}");
    assert_eq!((out["lines"].as_u64(), out["rest"].as_str(), out["text_rect"].as_array().map(Vec::len)), (Some(1), Some("Bravo"), Some(4)), "{out}");
    assert!(!mcp_dry.exists());

    // Too much text is refused, not silently cut; CRLF sets; negative spacing keeps a usable rect.
    let big = "a".repeat(200_001);
    let failed = mcp_result(&d, "content", serde_json::json!({"file": s(&base), "op": "add_text", "page": 1, "output": s(&d.join("big.pdf")), "text": big, "rect": [40, 60, 240, 200], "font_size": 10}));
    assert_eq!(failed["isError"], true, "{failed}");
    assert!(failed["content"].to_string().contains("at most 200000 characters"), "{failed}");

    let crlf = d.join("crlf.pdf");
    let rep = json(&["add-text", s(&base), "-p", "1", "--text", "Alpha\r\nBravo", "--at", "40,60", "--size", "10", "-o", s(&crlf)]);
    assert_eq!(rep["details"]["lines"].as_u64(), Some(2), "{rep}");
    assert!(rep.get("warnings").is_none(), "{rep}");
    let read = json_lines(&["text", s(&crlf)])[0]["text"].as_str().unwrap().split_whitespace().collect::<Vec<_>>().join(" ");
    assert_eq!(read, "Alpha Bravo");

    let tight = d.join("tight.pdf");
    let rep = json(&["add-text", s(&base), "-p", "1", "--text", "Hello", "--at", "40,60", "--size", "10", "--letter-spacing", "-20", "-o", s(&tight)]);
    let rect = rep["details"]["text_rect"].as_array().unwrap();
    assert!(rect[0].as_f64().unwrap() <= rect[2].as_f64().unwrap(), "{rep}");
}

#[test]
fn two_embedded_text_boxes_on_one_page_both_read() {
    let d = tmp("author-text-twice");
    let font = dancing_script();
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "1", "--size", "letter"]);
    let one = d.join("one.pdf");
    let two = d.join("two.pdf");
    let first = "First Café";
    let second = "Second naïve — Ok";
    json(&["add-text", s(&base), "-p", "1", "--text", first, "--at", "40,60,360,160", "--font-file", s(&font), "--size", "18", "-o", s(&one)]);
    // A second box on the same page: its embedded subset takes a resource name the page already
    // has, so its operators are renamed (the cascade two renames in a row could corrupt).
    json(&["add-text", s(&one), "-p", "1", "--text", second, "--at", "40,240,360,340", "--font-file", s(&font), "--size", "18", "-o", s(&two)]);
    let text = json_lines(&["text", s(&two)])[0]["text"].as_str().unwrap().to_string();
    assert!(text.contains(first) && text.contains(second), "{text}");
    let fonts = json(&["fonts", s(&two)]);
    assert_eq!(fonts["fonts"].as_array().unwrap().iter().filter(|f| f["type"] == "Type0").count(), 2, "{fonts}");
    let png = d.join("page.png");
    json(&["render", s(&two), "-p", "1", "--dpi", "60", "-o", s(&png)]);
    assert!(ink(&png).0 > 100, "the two boxes drew nothing");
}

#[test]
fn shapes_draw_with_their_paint() {
    let d = tmp("author-draw");
    let f = d.join("shapes.pdf");
    ok(&["create", "-o", s(&f), "--pages", "2", "--size", "a5"]);
    let out = d.join("drawn.pdf");
    json(&["draw", s(&f), "-p", "1", "--rect", "20,20,140,80", "--radius", "10", "--fill", "#cc2222", "--stroke", "black", "--width", "2", "--opacity", "0.6", "--rotate", "8", "-o", s(&out)]);
    let next = d.join("drawn2.pdf");
    json(&["draw", s(&out), "-p", "2", "--line", "20,20,200,180", "--stroke", "blue", "--dash", "6,3", "--width", "3", "-o", s(&next)]);
    let next2 = d.join("drawn3.pdf");
    json(&["draw", s(&next), "-p", "2", "--ellipse", "30,260,150,80", "--fill", "#22aa44", "-o", s(&next2)]);
    let next3 = d.join("drawn4.pdf");
    json(&["draw", s(&next2), "-p", "2", "--polygon", "220,20;320,20;270,110", "--fill", "gray", "--stroke", "black", "-o", s(&next3)]);
    let next4 = d.join("drawn5.pdf");
    json(&["draw", s(&next3), "-p", "1", "--path", "M 30 300 L 160 300 C 190 340 190 400 150 420 Z", "--stroke", "black", "--fill", "#dddddd", "-o", s(&next4)]);
    let p1 = d.join("p1.png");
    let p2 = d.join("p2.png");
    json(&["render", s(&next4), "-p", "1", "--dpi", "70", "-o", s(&p1)]);
    json(&["render", s(&next4), "-p", "2", "--dpi", "70", "-o", s(&p2)]);
    let (_, red) = ink(&p1);
    assert!(red > 200, "the red rectangle is missing ({red} pixels)");
    let (w, h, px) = pixels(&p2);
    assert!(w > 0 && h > 0);
    // The green ellipse and the blue dashed line.
    let green = px.iter().filter(|p| p[1] > 130 && p[0] < 120 && p[2] < 140).count();
    let blue = px.iter().filter(|p| p[2] > 150 && p[0] < 120).count();
    assert!(green > 200, "the ellipse is missing ({green} pixels)");
    assert!(blue > 50, "the dashed line is missing ({blue} pixels)");
}

#[test]
fn placed_images_turn_fade_and_go_under() {
    let d = tmp("author-image");
    let f = d.join("page.pdf");
    ok(&["create", "-o", s(&f), "--pages", "1", "--size", "a5"]);
    // Something to place: a page with a red block on it, rendered small.
    let art = d.join("art.pdf");
    ok(&["draw", s(&f), "-p", "1", "--rect", "20,20,180,120", "--fill", "#cc2222", "-o", s(&art)]);
    let src = d.join("src.png");
    json(&["render", s(&art), "-p", "1", "--dpi", "36", "-o", s(&src)]);
    let out = d.join("image.pdf");
    json(&["add-image", s(&f), "-p", "1", "--image", s(&src), "--box", "60,100,200,150", "--rotate", "15", "--opacity", "0.5", "--under", "-o", s(&out)]);
    let images = json(&["images", s(&out)]);
    assert_eq!(images["images"].as_array().unwrap().len(), 1);
    let place = &images["placements"][0];
    let quad = place["quad"].as_array().unwrap();
    assert_eq!(quad.len(), 4);
    // Turned: its corners aren't an axis-aligned box.
    let xs: Vec<f64> = quad.iter().map(|p| p[0].as_f64().unwrap()).collect();
    let ys: Vec<f64> = quad.iter().map(|p| p[1].as_f64().unwrap()).collect();
    assert!(xs.iter().any(|x| (*x - xs[0]).abs() > 1.0) && ys.iter().any(|y| (*y - ys[0]).abs() > 1.0));
    let png = d.join("out.png");
    json(&["render", s(&out), "-p", "1", "--dpi", "60", "-o", s(&png)]);
    let (ink, _) = ink(&png);
    assert!(ink > 100, "the image isn't visible ({ink} pixels)");
}

#[test]
fn authoring_keeps_an_inputs_encryption() {
    let d = tmp("author-encrypted");
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "2", "--size", "a5"]);
    let enc = d.join("enc.pdf");
    let pw = password_file(&d, "pw");
    ok(&["encrypt", s(&base), "--user-password-file", &pw, "--owner-password-file", &pw, "--allow", "print", "-o", s(&enc)]);
    let font = d.join("DancingScript.ttf");
    std::fs::copy(dancing_script(), &font).unwrap();
    let draw = d.join("draw.pdf");
    ok(&["draw", s(&enc), "--password-file", &pw, "-p", "1", "--rect", "20,20,120,60", "--fill", "red", "-o", s(&draw)]);
    let text = d.join("text.pdf");
    ok(&["add-text", s(&draw), "--password-file", &pw, "-p", "1", "--text", "Café", "--at", "20,120", "--font-file", s(&font), "-o", s(&text)]);
    let image = d.join("image.pdf");
    let src = d.join("src.png");
    json(&["render", s(&base), "-p", "1", "--dpi", "30", "-o", s(&src)]);
    ok(&["add-image", s(&text), "--password-file", &pw, "-p", "2", "--image", s(&src), "--box", "20,20,100,60", "-o", s(&image)]);
    // Still the same password, and only what the input allowed.
    assert_eq!(run(&["info", s(&image)]).status.code(), Some(5));
    let info = json(&["info", s(&image), "--password-file", &pw]);
    assert_eq!(info["encrypted"], true);
    let sec = &info["structure"]["security"];
    assert_eq!(sec["method"], "AES-256");
    assert_eq!(sec["permissions"]["print"], true);
    assert_eq!(sec["permissions"]["copy"], false);
}

/// One MCP call's result, whether it failed or not.
fn mcp_result(dir: &Path, name: &str, args: Value) -> Value {
    let msgs = format!(
        "{}\n{}\n{}\n",
        r#"{"jsonrpc":"2.0","id":1,"method":"initialize","params":{"protocolVersion":"2025-06-18","capabilities":{},"clientInfo":{"name":"t","version":"1"}}}"#,
        r#"{"jsonrpc":"2.0","method":"notifications/initialized"}"#,
        serde_json::json!({"jsonrpc":"2.0","id":3,"method":"tools/call","params":{"name":name,"arguments":args}})
    );
    let o = run_stdin(&["mcp", "--root", s(dir)], msgs.as_bytes());
    assert!(o.status.success(), "{}", String::from_utf8_lossy(&o.stderr));
    let replies: Vec<Value> = String::from_utf8(o.stdout).unwrap().lines().map(|l| serde_json::from_str(l).unwrap()).collect();
    let r = replies.iter().find(|r| r["id"] == 3).unwrap_or_else(|| panic!("no reply: {}", String::from_utf8_lossy(&o.stderr)));
    r["result"].clone()
}

/// One MCP call, in its own server, waiting for the reply (calls that depend on one another must
/// not run at once).
fn mcp_call(dir: &Path, name: &str, args: Value) -> Value {
    let r = mcp_result(dir, name, args);
    assert!(!r["isError"].as_bool().unwrap_or(false), "{name}: {r}");
    r["structuredContent"].clone()
}

#[test]
fn mcp_creates_and_fills_a_document() {
    let d = tmp("author-mcp");
    let font = d.join("DancingScript.ttf");
    std::fs::copy(dancing_script(), &font).unwrap();
    let p0 = d.join("m0.pdf");
    let created = mcp_call(&d, "create", serde_json::json!({"output": s(&p0), "pages": 2, "size": "a5"}));
    assert_eq!(created["outputs"][0]["pages"], 2);
    let p1 = d.join("m1.pdf");
    let drawn = mcp_call(&d, "content", serde_json::json!({"file": s(&p0), "op": "draw", "page": 1, "output": s(&p1), "shapes": [{"kind": "rect", "rect": [20, 20, 120, 90], "radius": 8, "fill": "#ff0000", "stroke": "black"}]}));
    assert_eq!(drawn["drawn"], 1);
    let p2 = d.join("m2.pdf");
    let text = mcp_call(&d, "content", serde_json::json!({"file": s(&p1), "op": "add_text", "page": 2, "output": s(&p2), "text": "Café naïve", "rect": [20, 40, 240, 140], "font_file": s(&font), "font_size": 18}));
    assert_eq!(text["page"], 2);
    let src = d.join("thumb.png");
    json(&["render", s(&p1), "-p", "1", "--dpi", "30", "-o", s(&src)]);
    let p3 = d.join("m3.pdf");
    mcp_call(&d, "content", serde_json::json!({"file": s(&p2), "op": "add_image", "page": 1, "output": s(&p3), "path": s(&src), "rect": [40, 150, 160, 260], "rotate": 20, "opacity": 0.6, "under": true}));
    let pages = json_lines(&["text", s(&p3)]);
    assert!(pages[1]["text"].as_str().unwrap().contains("Café naïve"), "{}", pages[1]);
    let images = json(&["images", s(&p3)]);
    assert_eq!(images["images"].as_array().unwrap().len(), 1);
}