//! The content extras end to end: locked (non-pickable) images and their replacement in place,
//! SVG and PDF page artwork placed as vectors, invisible and spaced text, exact stamp positions,
//! layers that hide what's in them, page inserts, a run set in another font, and replace.

use crate::common::*;
use reader_ops::Bytes;
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// The repository's handwriting font (SIL OFL), for an embedded face.
fn dancing_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../desktop/assets/DancingScript.ttf")
}

/// A rendered PNG's pixels as RGB, its alpha run over white.
fn pixels(path: &Path) -> Vec<[u8; 3]> {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = dec.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    match info.color_type {
        png::ColorType::Rgba => buf.as_chunks::<4>().0.iter().map(|p| {
            let a = p[3] as u32;
            [((p[0] as u32 * a + 255 * (255 - a)) / 255) as u8, ((p[1] as u32 * a + 255 * (255 - a)) / 255) as u8, ((p[2] as u32 * a + 255 * (255 - a)) / 255) as u8]
        }).collect(),
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().map(|p| [p[0], p[1], p[2]]).collect(),
        kind => panic!("render wrote {kind:?}"),
    }
}

/// Pixels that aren't white, and ones that are red or blue.
fn ink(path: &Path) -> (usize, usize, usize) {
    let px = pixels(path);
    let nonwhite = px.iter().filter(|p| **p != [255, 255, 255]).count();
    let red = px.iter().filter(|p| p[0] > 150 && p[1] < 130 && p[2] < 130).count();
    let blue = px.iter().filter(|p| p[2] > 130 && p[0] < 130).count();
    (nonwhite, red, blue)
}

/// The document an edit would open, for what only the operations can say (a picture is a stamp
/// the editor placed, or plain content).
fn edit_open(path: &Path) -> reader_ops::edit::EditDoc {
    let bytes = Arc::new(Bytes::open(path).unwrap());
    reader_ops::edit::open(bytes, None, Some(path)).unwrap()
}

/// The images the editor placed on page `page` (0-based): a locked image is none.
fn placed(path: &Path, page: usize) -> Vec<reader_ops::edit::picture::Placed> {
    reader_ops::edit::picture::placed(&edit_open(path), page).unwrap()
}

/// One MCP call, in its own server, waiting for the reply (calls that depend on one another must
/// not run at once).
fn mcp_call(dir: &Path, name: &str, args: Value) -> Value {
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
    assert!(!r["result"]["isError"].as_bool().unwrap_or(false), "{name}: {r}");
    r["result"]["structuredContent"].clone()
}

/// A small SVG: a blue ground, a red circle and a green stroke.
fn svg(dir: &Path) -> PathBuf {
    let f = dir.join("art.svg");
    std::fs::write(
        &f,
        r##"<svg xmlns="http://www.w3.org/2000/svg" width="100" height="60" viewBox="0 0 100 60">
  <rect x="0" y="0" width="100" height="60" fill="#3366cc"/>
  <circle cx="50" cy="30" r="20" fill="#cc2222" fill-opacity="0.8"/>
  <path d="M 10 50 Q 30 10 60 45" fill="none" stroke="#22aa44" stroke-width="4"/>
</svg>"##,
    )
    .unwrap();
    f
}

#[test]
fn a_locked_image_is_page_content_and_is_replaced_in_place() {
    let d = tmp("author-extras-locked");
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "1", "--size", "300x300"]);
    let art = d.join("art.pdf");
    ok(&["draw", s(&base), "-p", "1", "--rect", "10,10,120,120", "--fill", "#cc2222", "-o", s(&art)]);
    let red = d.join("red.png");
    json(&["render", s(&art), "-p", "1", "--dpi", "36", "-o", s(&red)]);
    let blue = d.join("blue.png");
    let blue_pdf = d.join("blue.pdf");
    ok(&["draw", s(&base), "-p", "1", "--rect", "10,10,120,120", "--fill", "#2244cc", "-o", s(&blue_pdf)]);
    json(&["render", s(&blue_pdf), "-p", "1", "--dpi", "36", "-o", s(&blue)]);

    // An image placed as usual is a stamp the editor can pick up.
    let normal = d.join("normal.pdf");
    json(&["add-image", s(&base), "-p", "1", "--image", s(&red), "--box", "20,20,150,150", "-o", s(&normal)]);
    assert_eq!(placed(&normal, 0).len(), 1);

    // Locked, it is plain page content: drawn and listed, but nothing the editor placed.
    let locked = d.join("locked.pdf");
    json(&["add-image", s(&base), "-p", "1", "--image", s(&red), "--box", "20,20,150,150", "--locked", "-o", s(&locked)]);
    assert_eq!(placed(&locked, 0).len(), 0);
    let images = json(&["images", s(&locked)]);
    assert_eq!(images["images"].as_array().unwrap().len(), 1);
    assert_eq!(images["placements"][0]["bbox"], serde_json::json!([20.0, 20.0, 170.0, 170.0]));
    let shot = d.join("locked.png");
    json(&["render", s(&locked), "-p", "1", "--dpi", "30", "-o", s(&shot)]);
    let (drawn, red_px, _) = ink(&shot);
    assert!(drawn > 500 && red_px > 300, "the locked image isn't drawn ({drawn} pixels, {red_px} red)");

    // New pixels in the same place, still not a stamp: the box, the clipping and the order stay.
    let replaced = d.join("replaced.pdf");
    let rep = json(&["edit-image", s(&locked), "-p", "1", "-i", "1", "--replace", s(&blue), "-o", s(&replaced)]);
    assert_eq!(rep["details"]["replaced"], true);
    assert_eq!(placed(&replaced, 0).len(), 0);
    let images = json(&["images", s(&replaced)]);
    assert_eq!(images["images"].as_array().unwrap().len(), 1);
    assert_eq!(images["placements"][0]["bbox"], serde_json::json!([20.0, 20.0, 170.0, 170.0]));
    let shot = d.join("replaced.png");
    json(&["render", s(&replaced), "-p", "1", "--dpi", "30", "-o", s(&shot)]);
    let (_, red_px, blue_px) = ink(&shot);
    assert!(blue_px > 300 && red_px < 50, "the new pixels aren't there ({blue_px} blue, {red_px} red)");
}

#[test]
fn svg_and_pdf_artwork_place_as_vectors() {
    let d = tmp("author-extras-artwork");
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "1", "--size", "400x400"]);
    let art = svg(&d);
    let out = d.join("svg.pdf");
    json(&["add-image", s(&base), "-p", "1", "--image", s(&art), "--box", "40,40,200,120", "-o", s(&out)]);
    // No raster image was made: the SVG is vectors and fills.
    assert_eq!(json(&["images", s(&out)])["count"], 0);
    let shot = d.join("svg.png");
    json(&["render", s(&out), "-p", "1", "--dpi", "50", "-o", s(&shot)]);
    let (_, red_px, blue_px) = ink(&shot);
    assert!(blue_px > 500 && red_px > 100, "the SVG's colours aren't drawn ({blue_px} blue, {red_px} red)");

    // A PDF page: its text stays text, and no image is made either.
    let src = d.join("src.pdf");
    ok(&["create", "-o", s(&src), "--pages", "1", "--size", "300x200"]);
    let words = d.join("words.pdf");
    ok(&["add-text", s(&src), "-p", "1", "--text", "Vector words", "--at", "20,40", "--size", "12", "-o", s(&words)]);
    let placed_pdf = d.join("placed.pdf");
    json(&["add-image", s(&base), "-p", "1", "--image", s(&words), "--box", "40,250,240,160", "-o", s(&placed_pdf)]);
    assert_eq!(json(&["images", s(&placed_pdf)])["count"], 0);
    let text = json_lines(&["text", s(&placed_pdf)])[0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("Vector words"), "{text}");

    // The same through the agent tools: SVG at a rect, and a PDF page's second page by src_page.
    let two = d.join("two.pdf");
    ok(&["create", "-o", s(&two), "--pages", "2", "--size", "300x200"]);
    let two_text = d.join("two-text.pdf");
    ok(&["add-text", s(&two), "-p", "2", "--text", "Second page words", "--at", "20,40", "--size", "12", "-o", s(&two_text)]);
    let mcp_svg = d.join("mcp-svg.pdf");
    mcp_call(&d, "content", serde_json::json!({"file": s(&base), "op": "add_image", "page": 1, "output": s(&mcp_svg), "path": s(&art), "rect": [40, 40, 200, 120]}));
    assert_eq!(json(&["images", s(&mcp_svg)])["count"], 0);
    let mcp_pdf = d.join("mcp-pdf.pdf");
    mcp_call(&d, "content", serde_json::json!({"file": s(&base), "op": "add_image", "page": 1, "output": s(&mcp_pdf), "path": s(&two_text), "src_page": 2, "at": [40, 250]}));
    assert_eq!(json(&["images", s(&mcp_pdf)])["count"], 0);
    let text = json_lines(&["text", s(&mcp_pdf)])[0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("Second page words"), "page 2's text isn't searchable there: {text}");
}

#[test]
fn invisible_text_spacing_and_stamp_positions() {
    let d = tmp("author-extras-text");
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "1", "--size", "300x300"]);

    // Invisible: found and searchable, no ink at all.
    let hidden = d.join("hidden.pdf");
    ok(&["add-text", s(&base), "-p", "1", "--text", "Hidden words here", "--at", "100,300", "--size", "18", "--invisible", "-o", s(&hidden)]);
    let text = json_lines(&["text", s(&hidden)])[0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("Hidden words here"), "{text}");
    let shot = d.join("hidden.png");
    json(&["render", s(&hidden), "-p", "1", "--dpi", "40", "-o", s(&shot)]);
    assert_eq!(ink(&shot).0, 0, "invisible text drew ink");

    // Letter spacing widens the line by the points asked for: `Tc` is in unscaled text space, so
    // a size baked into `Tm` must not multiply it (5 characters, 4 gaps, 2 pt each: 8 pt here).
    let plain = d.join("plain.pdf");
    ok(&["add-text", s(&base), "-p", "1", "--text", "Words", "--at", "60,240", "--size", "20", "-o", s(&plain)]);
    let wide = d.join("wide.pdf");
    ok(&["add-text", s(&base), "-p", "1", "--text", "Words", "--at", "60,240", "--size", "20", "--letter-spacing", "2", "-o", s(&wide)]);
    let width = |f: &Path| {
        let runs = json(&["runs", s(f), "-p", "1"]);
        let r = &runs["pages"][0]["runs"][0]["rect"];
        r[2].as_f64().unwrap() - r[0].as_f64().unwrap()
    };
    let grown = width(&wide) - width(&plain);
    assert!((grown - 8.0).abs() < 1.0, "2 pt of spacing over 4 gaps should widen the line 8 pt, not {grown}");

    // --at is where the text's top-left lands.
    let stamped = d.join("stamped.pdf");
    ok(&["stamp", s(&base), "--text", "Corner", "--at", "100,120", "--size", "20", "--color", "black", "-o", s(&stamped)]);
    let runs = json(&["runs", s(&stamped), "-p", "1"]);
    let r = &runs["pages"][0]["runs"][0]["rect"];
    assert!((r[0].as_f64().unwrap() - 100.0).abs() < 1.0, "{r}");
    assert!((r[1].as_f64().unwrap() - 120.0).abs() < 2.0, "{r}");
}

#[test]
fn a_hidden_layer_hides_everything_put_in_it() {
    let d = tmp("author-extras-layers");
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "1", "--size", "300x300"]);
    let layered = d.join("layered.pdf");
    ok(&["layer", "add", "--name", "Hidden", "--hidden", s(&base), "-o", s(&layered)]);
    let image = d.join("thumb.png");
    json(&["render", s(&layered), "-p", "1", "--dpi", "20", "-o", s(&image)]);
    let drawn = d.join("drawn.pdf");
    ok(&["draw", s(&layered), "-p", "1", "--rect", "20,20,160,120", "--fill", "#cc2222", "--layer", "Hidden", "-o", s(&drawn)]);
    let text = d.join("text.pdf");
    ok(&["add-text", s(&drawn), "-p", "1", "--text", "Layer words", "--at", "30,200", "--layer", "Hidden", "-o", s(&text)]);
    let pic = d.join("pic.pdf");
    ok(&["add-image", s(&text), "-p", "1", "--image", s(&image), "--box", "30,250,100,60", "--layer", "Hidden", "-o", s(&pic)]);
    let stamped = d.join("stamped.pdf");
    ok(&["stamp", s(&pic), "--text", "Layer stamp", "--at", "30,40", "--layer", "Hidden", "-o", s(&stamped)]);
    let hidden = d.join("hidden.png");
    json(&["render", s(&stamped), "-p", "1", "--dpi", "30", "-o", s(&hidden)]);
    assert_eq!(ink(&hidden).0, 0, "content in a hidden layer drew ink");
    let shown_pdf = d.join("shown.pdf");
    ok(&["layer", "edit", "--layer", "Hidden", "--visible", "true", s(&stamped), "-o", s(&shown_pdf)]);
    let shown = d.join("shown.png");
    json(&["render", s(&shown_pdf), "-p", "1", "--dpi", "30", "-o", s(&shown)]);
    let (drawn, red, _) = ink(&shown);
    assert!(drawn > 300 && red > 100, "shown, the layer's content isn't drawn ({drawn} pixels, {red} red)");
}

#[test]
fn page_inserts_a_new_face_replace_and_encryption() {
    let d = tmp("author-extras-parity");
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "2", "--size", "letter"]);
    let src = d.join("src.pdf");
    ok(&["create", "-o", s(&src), "--pages", "1", "--size", "300x400"]);
    let src_text = d.join("src-text.pdf");
    ok(&["add-text", s(&src), "-p", "1", "--text", "Inserted words", "--at", "20,40", "--size", "12", "-o", s(&src_text)]);
    let image = d.join("thumb.png");
    json(&["render", s(&base), "-p", "1", "--dpi", "20", "-o", s(&image)]);

    let blanks = d.join("blanks.pdf");
    let rep = json(&["pages", s(&base), "--insert-blank", "1", "--blank-count", "2", "-o", s(&blanks)]);
    assert_eq!(rep["outputs"][0]["pages"], 4);
    let with_file = d.join("with-file.pdf");
    let rep = json(&["pages", s(&blanks), "--insert-file", s(&src_text), "--src-pages", "1", "-o", s(&with_file)]);
    assert_eq!(rep["outputs"][0]["pages"], 5);
    let with_image = d.join("with-image.pdf");
    let rep = json(&["pages", s(&with_file), "--insert-images", s(&image), "--before", "1", "-o", s(&with_image)]);
    assert_eq!(rep["outputs"][0]["pages"], 6);
    let pages = json_lines(&["text", s(&with_image)]);
    assert!(pages.iter().any(|p| p["text"].as_str().unwrap_or("").contains("Inserted words")), "the inserted file's page doesn't read: {pages:?}");

    // A run set in another face: the handwriting font, then a standard one.
    let font = d.join("DancingScript.ttf");
    std::fs::copy(dancing_script(), &font).unwrap();
    let typed = d.join("typed.pdf");
    ok(&["add-text", s(&base), "-p", "1", "--text", "Cafe", "--at", "40,60", "--font-file", s(&font), "-o", s(&typed)]);
    let faced = d.join("faced.pdf");
    let rep = json(&["edit-text", s(&typed), "-p", "1", "-r", "1", "--text", "Thé", "--font-file", s(&font), "-o", s(&faced)]);
    assert_eq!(rep["details"]["to"], "Thé");
    let text = json_lines(&["text", s(&faced)])[0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("Thé"), "{text}");

    // Replace, as the agent tools do it.
    let words = d.join("words.pdf");
    ok(&["add-text", s(&src), "-p", "1", "--text", "Replace me now", "--at", "20,80", "--size", "12", "-o", s(&words)]);
    let changed = d.join("changed.pdf");
    let rep = json(&["replace", s(&words), "--query", "Replace", "--with", "Changed", "-o", s(&changed)]);
    assert_eq!(rep["details"]["replaced"], 1);
    let text = json_lines(&["text", s(&changed)])[0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("Changed me now"), "{text}");

    // Every one of them keeps an encrypted input's password and permissions.
    let pw = password_file(&d, "pw");
    let enc = d.join("enc.pdf");
    ok(&["encrypt", s(&words), "--user-password-file", &pw, "--owner-password-file", &pw, "--allow", "print", "-o", s(&enc)]);
    let enc_replaced = d.join("enc-replaced.pdf");
    ok(&["replace", s(&enc), "--password-file", &pw, "--query", "Replace", "--with", "Changed", "-o", s(&enc_replaced)]);
    let enc_pages = d.join("enc-pages.pdf");
    ok(&["pages", s(&enc_replaced), "--password-file", &pw, "--insert-blank", "1", "-o", s(&enc_pages)]);
    let enc_image = d.join("enc-image.pdf");
    ok(&["add-image", s(&enc_pages), "--password-file", &pw, "-p", "1", "--image", s(&image), "--box", "20,20,80,60", "--locked", "-o", s(&enc_image)]);
    assert_eq!(run(&["info", s(&enc_image)]).status.code(), Some(5));
    let info = json(&["info", s(&enc_image), "--password-file", &pw]);
    assert_eq!(info["encrypted"], true);
    assert_eq!(info["structure"]["security"]["permissions"]["copy"], false);
}

#[test]
fn mcp_replaces_an_image_and_sets_invisible_text_in_a_layer() {
    let d = tmp("author-extras-mcp");
    let base = d.join("base.pdf");
    ok(&["create", "-o", s(&base), "--pages", "1", "--size", "300x300"]);
    let red = d.join("red.pdf");
    ok(&["draw", s(&base), "-p", "1", "--rect", "10,10,120,120", "--fill", "#cc2222", "-o", s(&red)]);
    let red_png = d.join("red.png");
    let blue_png = d.join("blue.png");
    json(&["render", s(&red), "-p", "1", "--dpi", "36", "-o", s(&red_png)]);
    let blue = d.join("blue.pdf");
    ok(&["draw", s(&base), "-p", "1", "--rect", "10,10,120,120", "--fill", "#2244cc", "-o", s(&blue)]);
    json(&["render", s(&blue), "-p", "1", "--dpi", "36", "-o", s(&blue_png)]);
    let locked = d.join("m1.pdf");
    mcp_call(&d, "content", serde_json::json!({"file": s(&base), "op": "add_image", "page": 1, "output": s(&locked), "path": s(&red_png), "rect": [150, 150, 250, 250], "locked": true}));
    assert_eq!(json(&["images", s(&locked)])["images"].as_array().unwrap().len(), 1);
    let replaced = d.join("m2.pdf");
    mcp_call(&d, "content", serde_json::json!({"file": s(&locked), "op": "replace_image", "page": 1, "index": 0, "output": s(&replaced), "path": s(&blue_png)}));
    let images = json(&["images", s(&replaced)]);
    assert_eq!(images["images"].as_array().unwrap().len(), 1);
    assert_eq!(images["placements"][0]["bbox"], serde_json::json!([150.0, 150.0, 250.0, 250.0]));
    let shot = d.join("m2.png");
    json(&["render", s(&replaced), "-p", "1", "--dpi", "30", "-o", s(&shot)]);
    let (_, red_px, blue_px) = ink(&shot);
    assert!(blue_px > 200 && red_px < 50, "MCP's replacement isn't there ({blue_px} blue, {red_px} red)");

    // Invisible text in a named layer: found, but no ink, and hidden or shown with the layer.
    let layered = d.join("m3.pdf");
    ok(&["layer", "add", "--name", "Notes", "--hidden", s(&replaced), "-o", s(&layered)]);
    let notes = d.join("m4.pdf");
    mcp_call(&d, "content", serde_json::json!({"file": s(&layered), "op": "add_text", "page": 1, "output": s(&notes), "text": "Layer notes", "at": [20, 280], "invisible": true, "layer": "Notes"}));
    let after = d.join("m4.png");
    json(&["render", s(&notes), "-p", "1", "--dpi", "30", "-o", s(&after)]);
    // Invisible and hidden: the page's ink is exactly what it was before the text went on.
    assert_eq!(ink(&after).0, ink(&shot).0, "the hidden layer's invisible text drew ink");
    // Shown, the layer's text reads (and still draws nothing).
    let shown = d.join("m5.pdf");
    ok(&["layer", "edit", "--layer", "Notes", "--visible", "true", s(&notes), "-o", s(&shown)]);
    let text = json_lines(&["text", s(&shown)])[0]["text"].as_str().unwrap().to_string();
    assert!(text.contains("Layer notes"), "{text}");
}