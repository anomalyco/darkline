//! Authoring a complete three-page document with the commands alone, every authoring capability
//! in one pass: pages, layers, artwork, text in an embedded face, links, annotations, forms,
//! attachments, destinations, page labels, an outline, the opening view, replace, and every piece
//! read back, rendered and searched as a reader sees it.

use crate::common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// The repository's handwriting font (SIL OFL), for an embedded face.
fn dancing_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../desktop/assets/DancingScript.ttf")
}

/// A rendered PNG's RGB pixels, alpha run over white.
fn pixels(path: &Path) -> (u32, u32, Vec<[u8; 3]>) {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = dec.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    let px: Vec<[u8; 3]> = match info.color_type {
        png::ColorType::Rgba => buf.as_chunks::<4>().0.iter().map(|p| {
            let a = p[3] as u32;
            [((p[0] as u32 * a + 255 * (255 - a)) / 255) as u8, ((p[1] as u32 * a + 255 * (255 - a)) / 255) as u8, ((p[2] as u32 * a + 255 * (255 - a)) / 255) as u8]
        }).collect(),
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().map(|p| [p[0], p[1], p[2]]).collect(),
        kind => panic!("render wrote {kind:?}"),
    };
    (info.width, info.height, px)
}

/// Non-white pixels of an image, and of its red and blue ones.
fn ink(path: &Path) -> (usize, usize, usize) {
    let (_, _, px) = pixels(path);
    let nonwhite = px.iter().filter(|p| **p != [255, 255, 255]).count();
    let red = px.iter().filter(|p| p[0] > 150 && p[1] < 130 && p[2] < 130).count();
    let blue = px.iter().filter(|p| p[2] > 130 && p[0] < 130).count();
    (nonwhite, red, blue)
}

/// An annotation by subtype (and contents, when given).
fn annot(list: &Value, subtype: &str, contents: Option<&str>) -> Value {
    list["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["subtype"] == subtype && contents.is_none_or(|c| a["contents"] == c))
        .unwrap_or_else(|| panic!("no {subtype} annotation in {list}"))
        .clone()
}

fn layer<'a>(list: &'a [Value], name: &str) -> &'a Value {
    list.iter().find(|l| l["name"] == name).unwrap_or_else(|| panic!("no layer {name}: {list:?}"))
}

fn field<'a>(forms: &'a Value, name: &str) -> &'a Value {
    forms["fields"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap_or_else(|| panic!("no field {name}: {forms}"))
}

#[test]
fn a_whole_three_page_document_is_authored_with_the_cli() {
    let d = tmp("author-showcase-pages");
    let font = dancing_script();
    assert!(font.exists(), "{}", font.display());
    let font = s(&font);

    // 1. A two-page Letter document, a third page inserted before page 3.
    let base = d.join("01-base.pdf");
    let rep = json(&["create", "-o", s(&base), "--pages", "2", "--size", "letter"]);
    assert_eq!(rep["outputs"][0]["pages"], 2, "{rep}");
    let mut at = d.join("02-three.pdf");
    let rep = json(&["pages", s(&base), "--insert-blank", "3", "-o", s(&at)]);
    assert_eq!(rep["outputs"][0]["pages"], 3, "{rep}");

    // 2. Two layers: one shown, one hidden.
    let out = d.join("03-layers.pdf");
    let rep = json(&["layer", "add", s(&at), "--name", "Artwork", "-o", s(&out)]);
    assert_eq!(rep["details"]["visible"], true, "{rep}");
    at = out;
    let out = d.join("04-layers2.pdf");
    let rep = json(&["layer", "add", s(&at), "--name", "Notes", "--hidden", "-o", s(&out)]);
    assert_eq!(rep["details"]["visible"], false, "{rep}");
    at = out;

    // 3. Vector artwork on page 1, in the shown layer.
    let out = d.join("05-card.pdf");
    json(&["draw", s(&at), "-p", "1", "--rect", "40,80,240,120", "--radius", "12", "--fill", "#ddeeff", "--stroke", "#3366cc", "--width", "1.5", "--opacity", "0.85", "--layer", "Artwork", "-o", s(&out)]);
    at = out;
    let out = d.join("06-dashed.pdf");
    json(&["draw", s(&at), "-p", "1", "--line", "60,240,300,240", "--stroke", "#cc2222", "--dash", "6,3", "--width", "2", "-o", s(&out)]);
    at = out;
    let out = d.join("07-ellipse.pdf");
    json(&["draw", s(&at), "-p", "1", "--ellipse", "340,80,180,90", "--fill", "#22aa44", "--stroke", "black", "-o", s(&out)]);
    at = out;
    let out = d.join("08-polygon.pdf");
    json(&["draw", s(&at), "-p", "1", "--polygon", "60,300;140,300;100,370", "--fill", "gray", "--stroke", "black", "-o", s(&out)]);
    at = out;
    let out = d.join("09-path.pdf");
    json(&["draw", s(&at), "-p", "1", "--path", "M 60 420 L 200 420 C 230 460 230 520 190 540 Z", "--fill", "#dddddd", "--stroke", "black", "-o", s(&out)]);
    at = out;

    // Text in an embedded face: Unicode, a wrapped centred paragraph, and an invisible phrase.
    let out = d.join("10-unicode.pdf");
    let unicode = "Café — naïve showcase";
    let rep = json(&["add-text", s(&at), "-p", "1", "--text", unicode, "--at", "40,600,360,40", "--font-file", font, "--size", "22", "-o", s(&out)]);
    assert_eq!(rep["details"]["font"], "DancingScript.ttf", "{rep}");
    at = out;
    let out = d.join("11-wrap.pdf");
    let paragraph = "A wrapped paragraph that flows across several lines inside this box for the showcase.";
    json(&["add-text", s(&at), "-p", "1", "--text", paragraph, "--at", "40,650,360,80", "--font-file", font, "--size", "12", "--line-height", "1.4", "--align", "center", "--letter-spacing", "1.5", "-o", s(&out)]);
    at = out;
    let out = d.join("12-invisible.pdf");
    let secret = "SECRET_INVISIBLE_INDEX";
    json(&["add-text", s(&at), "-p", "3", "--text", secret, "--at", "60,340", "--size", "3", "--invisible", "-o", s(&out)]);
    at = out;
    let out = d.join("13-stamp.pdf");
    let rep = json(&["stamp", s(&at), "--text", "Approved artwork", "--at", "60,720", "--font-file", font, "--layer", "Artwork", "-o", s(&out)]);
    assert_eq!(rep["details"]["stamps"].as_array().unwrap().len(), 3, "{rep}");
    at = out;

    // Artwork: a locked raster beneath page 1, an SVG drawn as vectors, a PDF page as a form.
    let art = d.join("red.pdf");
    json(&["draw", s(&base), "-p", "1", "--rect", "0,0,140,80", "--fill", "#cc2222", "-o", s(&art)]);
    let red = d.join("red.png");
    json(&["render", s(&art), "-p", "1", "--region", "0,0,140,80", "--scale", "1", "-o", s(&red)]);
    let blue_pdf = d.join("blue.pdf");
    json(&["draw", s(&base), "-p", "1", "--rect", "0,0,140,80", "--fill", "#2244cc", "-o", s(&blue_pdf)]);
    let blue = d.join("blue.png");
    json(&["render", s(&blue_pdf), "-p", "1", "--region", "0,0,140,80", "--scale", "1", "-o", s(&blue)]);
    let out = d.join("14-raster.pdf");
    let rep = json(&["add-image", s(&at), "-p", "1", "--image", s(&red), "--box", "420,500,140,80", "--locked", "--under", "-o", s(&out)]);
    assert_eq!(rep["details"]["kind"], "image", "{rep}");
    at = out;

    let svg = d.join("badge.svg");
    std::fs::write(&svg, r##"<svg xmlns="http://www.w3.org/2000/svg" width="120" height="60" viewBox="0 0 120 60">
  <rect x="0" y="0" width="120" height="60" fill="#3366cc"/>
  <circle cx="60" cy="30" r="22" fill="#cc2222" fill-opacity="0.8"/>
  <path d="M 10 50 Q 35 10 70 45" fill="none" stroke="#22aa44" stroke-width="4"/>
</svg>"##).unwrap();
    let out = d.join("15-svg.pdf");
    let rep = json(&["add-image", s(&at), "-p", "1", "--image", s(&svg), "--box", "420,620,120,60", "-o", s(&out)]);
    assert_eq!(rep["details"]["kind"], "svg", "{rep}");
    at = out;

    let placed_src = d.join("placed-src.pdf");
    json(&["create", "-o", s(&placed_src), "--pages", "1", "--size", "300x200"]);
    let placed_text = d.join("placed-text.pdf");
    json(&["add-text", s(&placed_src), "-p", "1", "--text", "Placed page words", "--at", "20,60", "--size", "14", "-o", s(&placed_text)]);
    let out = d.join("16-pdfpage.pdf");
    let rep = json(&["add-image", s(&at), "-p", "2", "--image", s(&placed_text), "--box", "340,80,240,160", "-o", s(&out)]);
    assert_eq!(rep["details"]["kind"], "pdf", "{rep}");
    at = out;

    // New pixels in the same box: still one raster image, no stamp.
    let out = d.join("17-replaced.pdf");
    let rep = json(&["edit-image", s(&at), "-p", "1", "-i", "1", "--replace", s(&blue), "-o", s(&out)]);
    assert_eq!(rep["details"]["replaced"], true, "{rep}");
    assert_eq!(rep["details"]["from"], json!([420.0, 500.0, 560.0, 580.0]), "{rep}");
    at = out;

    // 4. Links: URI, a page here, a named destination, a named action, one on the shown layer.
    let mut ids = Vec::new();
    for (i, extra) in [
        vec!["--uri", "https://example.org"],
        vec!["--goto-page", "2", "--fit", "fith", "--top", "50"],
        vec!["--dest", "chapter-two"],
        vec!["--named", "NextPage"],
    ]
    .into_iter()
    .enumerate()
    {
        let out = d.join(format!("18-link-{i}.pdf"));
        let mut args = vec!["link", "add", s(&at), "-p", "1", "--box", "40,40,160,18"];
        args.extend(extra);
        args.extend(["--layer", "Artwork", "-o", s(&out)]);
        let rep = json(&args);
        ids.push(rep["details"]["id"].as_str().unwrap().to_string());
        at = out;
    }
    assert_eq!(ids.len(), 4);
    // The command's own id is for the call's document before it is written; the saved file's
    // link listing has the id an edit takes.
    let listed = json(&["links", s(&at)]);
    let uri_id = listed["links"].as_array().unwrap().iter().find(|l| l["kind"] == "uri").unwrap()["id"].as_str().unwrap().to_string();
    let out = d.join("19-link-edited.pdf");
    let rep = json(&["link", "edit", s(&at), "-p", "1", "--id", &uri_id, "--box", "44,40,150,18", "--uri", "https://example.org/updated", "-o", s(&out)]);
    assert_eq!(rep["details"]["id"], uri_id, "{rep}");
    at = out;

    // 5. Annotations: a note with its metadata and a reply, then the other shapes, a move and a
    // typed signature.
    let out = d.join("20-note.pdf");
    json(&["annotate", "add", s(&at), "-p", "1", "--type", "note", "--at", "480,60", "--text", "Please review", "--author", "Ada", "--date", "2026-12-08T10:00:00Z", "--open", "--flags", "print", "-o", s(&out)]);
    at = out;
    let note = annot(&json(&["annotations", s(&at), "--no-raw"]), "Text", Some("Please review"))["id"].as_str().unwrap().to_string();
    let out = d.join("21-reply.pdf");
    json(&["annotate", "add", s(&at), "-p", "1", "--type", "note", "--at", "500,100", "--text", "Replied", "--reply-to", &note, "-o", s(&out)]);
    at = out;
    let out = d.join("22-squiggly.pdf");
    json(&["annotate", "add", s(&at), "-p", "1", "--type", "squiggly", "--box", "40,600,300,22", "--text", "Check this", "-o", s(&out)]);
    at = out;
    let out = d.join("23-circle.pdf");
    json(&["annotate", "add", s(&at), "-p", "1", "--type", "circle", "--box", "470,140,60,50", "--fill", "#ffee88", "-o", s(&out)]);
    at = out;
    let out = d.join("24-line.pdf");
    json(&["annotate", "add", s(&at), "-p", "1", "--type", "line", "--from", "470,220", "--to", "580,260", "--end-end", "closed_arrow", "--width", "3", "-o", s(&out)]);
    at = out;
    let out = d.join("25-freetext.pdf");
    json(&["annotate", "add", s(&at), "-p", "1", "--type", "freetext", "--box", "440,300,140,80", "--text", "Café note", "--size", "14", "--font-file", font, "-o", s(&out)]);
    at = out;
    let out = d.join("26-moved.pdf");
    let rep = json(&["annotate", "move", s(&at), "-p", "1", "--id", &note, "--by", "5,5", "-o", s(&out)]);
    assert_eq!(rep["details"]["rect"], json!([485.0, 65.0, 505.0, 85.0]), "{rep}");
    at = out;
    let out = d.join("27-signed.pdf");
    json(&["annotate", "sign", s(&at), "-p", "1", "--box", "440,420,140,50", "--typed", "Ada", "-o", s(&out)]);
    at = out;

    // 6. A form of every kind, a second widget on page 2, a tab order, and values filled in.
    let out = d.join("28-form-text.pdf");
    json(&["form", "add", s(&at), "--name", "fullname", "--type", "text", "-p", "1", "--box", "40,540,200,24", "--default", "Ada Lovelace", "--font-file", font, "-o", s(&out)]);
    at = out;
    for (i, args) in [
        vec!["--name", "agree", "--type", "checkbox", "-p", "2", "--box", "40,560,18,18"],
        vec!["--name", "colour", "--type", "radio", "--radio-option", "Red@2:40,600,18,18", "--radio-option", "Green@2:70,600,18,18", "--radio-option", "Blue@2:100,600,18,18", "--value", "Green"],
        vec!["--name", "size", "--type", "combo", "-p", "2", "--box", "40,640,150,24", "--options", "Small,Medium,Large", "--default", "Medium"],
        vec!["--name", "tags", "--type", "list", "-p", "2", "--box", "40,680,150,60", "--options", "One,Two,Three,Four", "--multi"],
        vec!["--name", "submit", "--type", "button", "-p", "2", "--box", "240,640,90,24", "--caption", "Send"],
        vec!["--name", "sign", "--type", "signature", "-p", "2", "--box", "240,680,200,40"],
    ]
    .into_iter()
    .enumerate()
    {
        let out = d.join(format!("29-form-{i}.pdf"));
        let mut a = vec!["form", "add", s(&at)];
        a.extend(args);
        a.extend(["-o", s(&out)]);
        json(&a);
        at = out;
    }
    let out = d.join("30-widget.pdf");
    let rep = json(&["form", "add-widget", s(&at), "--name", "fullname", "-p", "2", "--box", "240,560,200,24", "-o", s(&out)]);
    assert_eq!(rep["details"]["page"], 2, "{rep}");
    at = out;
    let out = d.join("31-tabs.pdf");
    let rep = json(&["form", "tab-order", s(&at), "--pages", "1-2", "--order", "row", "-o", s(&out)]);
    assert_eq!(rep["details"]["pages"], 2, "{rep}");
    at = out;
    let out = d.join("32-filled.pdf");
    let rep = json(&["form", "fill", s(&at), "--set", "fullname=Grace", "--set", "agree=true", "--set", "colour=Blue", "--set", "size=Large", "--set", "tags=Two", "-o", s(&out)]);
    assert_eq!(rep["details"]["filled"], 5, "{rep}");
    at = out;

    // 7. An embedded file, and the same file as a paperclip on page 3.
    let payload: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
    let payload_file = d.join("payload.bin");
    std::fs::write(&payload_file, &payload).unwrap();
    let out = d.join("33-attached.pdf");
    let rep = json(&["attach", "add", s(&at), "--file", s(&payload_file), "--name", "payload.bin", "--mime", "application/octet-stream", "--desc", "showcase payload", "--relationship", "Data", "-o", s(&out)]);
    assert_eq!(rep["details"]["name"], "payload.bin", "{rep}");
    at = out;
    let out = d.join("34-paperclip.pdf");
    let rep = json(&["attach", "add", s(&at), "--file", s(&payload_file), "--name", "paperclip.bin", "-p", "3", "--box", "500,60,20,20", "-o", s(&out)]);
    assert_eq!(rep["details"]["page"], 3, "{rep}");
    at = out;

    // 8. Structure: destinations, page labels, an outline with every target and style, the
    // opening view.
    let out = d.join("35-dest1.pdf");
    json(&["dest", "add", s(&at), "--name", "chapter-two", "-p", "2", "--fit", "fith", "--top", "60", "-o", s(&out)]);
    at = out;
    let out = d.join("36-dest2.pdf");
    json(&["dest", "add", s(&at), "--name", "appendix", "-p", "3", "--fit", "fit", "-o", s(&out)]);
    at = out;
    let out = d.join("37-labels.pdf");
    let rep = json(&["page-labels", "set", s(&at), "--range", "1:r::1", "--range", "2:D:Ch-:1", "-o", s(&out)]);
    assert_eq!(rep["details"]["ranges"], 2, "{rep}");
    at = out;
    let tree = d.join("outline.json");
    std::fs::write(&tree, r##"{"entries":[
      {"title":"Chapter Two","dest":"chapter-two","bold":true,"italic":true,"color":"#cc2222"},
      {"title":"Appendix","page":3},
      {"title":"Website","uri":"https://example.org"}
    ]}"##).unwrap();
    let out = d.join("38-outline.pdf");
    let rep = json(&["outline", "set", s(&at), "--from", s(&tree), "-o", s(&out)]);
    assert_eq!(rep["details"]["count"], 3, "{rep}");
    at = out;
    let out = d.join("39-viewer.pdf");
    let rep = json(&[
        "viewer", "set", s(&at), "--page-mode", "UseOutlines", "--page-layout", "OneColumn", "--direction", "l2r",
        "--open-page", "2", "--open-fit", "fith", "--open-top", "40", "--display-doc-title", "true", "-o", s(&out),
    ]);
    assert_eq!(rep["details"]["open_action"], true, "{rep}");
    at = out;

    // 9. A token in the page, replaced by the content engine.
    let out = d.join("40-token.pdf");
    json(&["add-text", s(&at), "-p", "3", "--text", "ReplaceMeToken", "--at", "60,300", "--size", "12", "-o", s(&out)]);
    at = out;
    let out = d.join("41-replaced.pdf");
    let rep = json(&["replace", s(&at), "--query", "ReplaceMeToken", "--with", "ReplacedCleanly", "-o", s(&out)]);
    assert_eq!(rep["details"]["replaced"], 1, "{rep}");
    assert_eq!(rep["details"]["left"], 0, "{rep}");
    at = out;

    // ---- Read-back: every piece, as the commands see the finished file. ----

    let info = json(&["info", s(&at)]);
    assert_eq!(info["page_count"], 3, "{info}");
    for page in info["pages"].as_array().unwrap() {
        assert_eq!((page["width"].as_f64().unwrap(), page["height"].as_f64().unwrap()), (612.0, 792.0), "{page}");
    }
    let st = &info["structure"];
    assert_eq!(st["layers"], 2, "{st}");
    assert_eq!(st["attachments"], 2, "{st}");
    assert_eq!(st["links"], 4, "{st}");
    assert_eq!(st["form_fields"], 7, "{st}");
    assert_eq!(st["page_labels"], true, "{st}");
    assert_eq!(st["page_mode"], "UseOutlines", "{st}");
    assert_eq!(st["page_layout"], "OneColumn", "{st}");
    assert_eq!(st["direction"], "L2R", "{st}");
    let open = &st["open_action"];
    assert_eq!(open["kind"], "goto", "{open}");
    assert_eq!(open["dest"]["page"], 2, "{open}");
    assert_eq!(open["dest"]["fit"], "FitH", "{open}");
    assert_eq!(open["dest"]["y"], 40.0, "{open}");
    // The one viewer preference info doesn't list.
    let saved = lopdf::Document::load(&at).unwrap();
    let prefs = saved.catalog().unwrap().get(b"ViewerPreferences").and_then(|o| o.as_dict()).unwrap();
    assert!(prefs.get(b"DisplayDocTitle").unwrap().as_bool().unwrap());

    // Fonts: the handwriting face is embedded and subset, with a ToUnicode map.
    let fonts = json(&["fonts", s(&at)]);
    assert!(
        fonts["fonts"].as_array().unwrap().iter().any(|f| f["type"] == "Type0" && f["embedded"] == true && f["subset"] == true && f["to_unicode"] == true),
        "{fonts}"
    );

    // Layers: the shown one holds the artwork; the hidden one stays hidden.
    let list = json(&["layers", s(&at)]);
    let all = list["layers"].as_array().unwrap();
    assert_eq!(all.len(), 2, "{list}");
    let artwork = layer(all, "Artwork");
    assert_eq!(artwork["visible"], true, "{artwork}");
    assert!(artwork["pages"].as_array().unwrap().iter().any(|p| p == 1), "{artwork}");
    let notes = layer(all, "Notes");
    assert_eq!(notes["visible"], false, "{notes}");
    assert!(notes["pages"].as_array().unwrap().is_empty(), "{notes}");

    // One raster image (the replaced PNG): the SVG and the PDF page are vectors.
    let images = json(&["images", s(&at)]);
    assert_eq!(images["count"], 1, "{images}");
    assert_eq!(images["placements"][0]["page"], 1, "{images}");
    assert_eq!(images["placements"][0]["bbox"], json!([420.0, 500.0, 560.0, 580.0]), "{images}");

    // Text: Unicode, the wrapped paragraph, both page-2 and page-3 content.
    let pages = json_lines(&["text", s(&at)]);
    let p1 = pages[0]["text"].as_str().unwrap();
    for needle in [unicode, "flows across several lines", "this box for the showcase", "Approved artwork"] {
        assert!(p1.contains(needle), "page 1 is missing {needle:?}: {p1}");
    }
    let p2 = pages[1]["text"].as_str().unwrap();
    assert!(p2.contains("Placed page words"), "{p2}");
    let p3 = pages[2]["text"].as_str().unwrap();
    assert!(p3.contains(secret), "{p3}");
    assert!(p3.contains("ReplacedCleanly") && !p3.contains("ReplaceMeToken"), "{p3}");
    // Every searchable phrase.
    for q in [unicode, "naïve", "flow", "Placed page words", secret, "ReplacedCleanly", "Approved artwork"] {
        let hit = json(&["search", s(&at), q]);
        assert!(hit["hit_count"].as_u64().unwrap() >= 1, "{q} not found: {hit}");
    }
    // The invisible phrase drew nothing: a render of its line has no ink where a 3 pt line sits.
    let hidden_shot = d.join("hidden.png");
    json(&["render", s(&at), "-p", "3", "--region", "55,335,320,12", "--scale", "2", "-o", s(&hidden_shot)]);
    assert_eq!(ink(&hidden_shot).0, 0, "the invisible text drew ink");

    // Links: the four kinds, the edit, the raw named destination and the layer.
    let links = json(&["links", s(&at)]);
    assert_eq!(links["count"], 4, "{links}");
    let items = links["links"].as_array().unwrap();
    let uri = items.iter().find(|l| l["kind"] == "uri").unwrap();
    assert_eq!(uri["uri"], "https://example.org/updated", "{uri}");
    assert_eq!(uri["rect"], json!([44.0, 40.0, 194.0, 58.0]), "{uri}");
    let goto = items.iter().find(|l| l["kind"] == "goto" && l["dest"]["page"] == 2).unwrap();
    assert_eq!(goto["dest"]["fit"], "FitH", "{goto}");
    assert_eq!(goto["dest"]["y"], 50.0, "{goto}");
    let named = items.iter().find(|l| l["kind"] == "named").unwrap();
    assert_eq!(named["name"], "NextPage", "{named}");
    let raw = json(&["annotations", s(&at), "--type", "Link"]);
    let raw_items = raw["annotations"].as_array().unwrap();
    assert_eq!(raw_items.len(), 4, "{raw}");
    assert!(raw_items.iter().any(|a| a["raw"]["Dest"] == "chapter-two"), "{raw}");
    assert!(raw_items.iter().all(|a| a["raw"]["OC"].is_object()), "{raw}");

    // Annotations: a note with its metadata and reply, the shapes, the move and the signature.
    let ann = json(&["annotations", s(&at), "--no-raw"]);
    let note = annot(&ann, "Text", Some("Please review"));
    assert_eq!(note["author"], "Ada", "{note}");
    assert_eq!(note["created"], "2026-12-08T10:00:00Z", "{note}");
    assert_eq!(note["open"], true, "{note}");
    assert_eq!(note["flags"], json!(["print"]), "{note}");
    assert_eq!(note["rect"], json!([485.0, 65.0, 505.0, 85.0]), "{note}");
    let reply = annot(&ann, "Text", Some("Replied"));
    assert_eq!(reply["in_reply_to"], note["id"], "{reply}");
    assert_eq!(annot(&ann, "Squiggly", Some("Check this"))["text"], unicode, "{ann}");
    let raw = json(&["annotations", s(&at), "--type", "Circle"]);
    assert!(raw["annotations"][0]["raw"]["IC"].is_array(), "{raw}");
    let raw = json(&["annotations", s(&at), "--type", "Line"]);
    assert_eq!(raw["annotations"][0]["raw"]["LE"], json!(["/None", "/ClosedArrow"]), "{raw}");
    let boxed = annot(&ann, "FreeText", Some("Café note"));
    assert_eq!(boxed["appearance"], true, "{boxed}");
    assert!(json(&["fonts", s(&at)])["fonts"].as_array().unwrap().iter().filter(|f| f["type"] == "Type0").count() >= 3, "{ann}");
    assert!(ann["annotations"].as_array().unwrap().iter().any(|a| a["subtype"] == "Stamp" && a["subject"] == "Signature" && a["contents"].is_null()), "{ann}");

    // Forms: every kind, the second widget, the tab order and the values.
    let forms = json(&["forms", s(&at)]);
    assert_eq!(forms["count"], 7, "{forms}");
    assert_eq!(field(&forms, "fullname")["type"], "text", "{forms}");
    assert_eq!(field(&forms, "fullname")["value"], "Grace", "{forms}");
    let widgets = field(&forms, "fullname")["widgets"].as_array().unwrap();
    assert_eq!(widgets.iter().map(|w| w["page"].as_u64().unwrap()).collect::<Vec<_>>(), vec![1, 2], "{forms}");
    assert_eq!(field(&forms, "agree")["checked"], true, "{forms}");
    assert_eq!(field(&forms, "colour")["value"], "Blue", "{forms}");
    assert_eq!(field(&forms, "size")["value"], "Large", "{forms}");
    assert_eq!(field(&forms, "tags")["value"], "Two", "{forms}");
    assert_eq!(field(&forms, "submit")["type"], "button", "{forms}");
    assert_eq!(field(&forms, "sign")["type"], "signature", "{forms}");
    assert_eq!(json(&["info", s(&at)])["pages"][0]["tabs"], "row");
    assert_eq!(json(&["info", s(&at)])["pages"][1]["tabs"], "row");

    // Attachments: both listed, the paperclip on page 3, and both extracted byte for byte.
    let atts = json(&["attachments", s(&at)]);
    assert_eq!(atts["count"], 2, "{atts}");
    let names: Vec<&str> = atts["attachments"].as_array().unwrap().iter().map(|a| a["filename"].as_str().unwrap()).collect();
    assert_eq!(names, ["payload.bin", "paperclip.bin"], "{atts}");
    assert_eq!(atts["attachments"][0]["relationship"], "Data", "{atts}");
    assert_eq!(atts["attachments"][1]["page"], 3, "{atts}");
    let extracted = d.join("extracted");
    let rep = json(&["attachments", s(&at), "--extract", s(&extracted)]);
    assert_eq!(rep["extracted"].as_array().unwrap().len(), 2, "{rep}");
    for e in rep["extracted"].as_array().unwrap() {
        assert_eq!(std::fs::read(e["path"].as_str().unwrap()).unwrap(), payload, "{} isn't the bytes attached", e["path"]);
    }

    // Destinations and labels.
    let dests = json(&["destinations", s(&at)]);
    assert_eq!(dests["destinations"].as_array().unwrap().len(), 2, "{dests}");
    assert_eq!(dests["destinations"][0]["name"], "appendix", "{dests}");
    assert_eq!(dests["destinations"][0]["page"], 3, "{dests}");
    assert_eq!(dests["destinations"][1]["name"], "chapter-two", "{dests}");
    assert_eq!(dests["destinations"][1]["page"], 2, "{dests}");
    assert_eq!(dests["destinations"][1]["fit"], "FitH", "{dests}");
    let labels = json(&["labels", s(&at)]);
    let labels: Vec<&str> = labels["pages"].as_array().unwrap().iter().map(|p| p["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["i", "Ch-1", "Ch-2"], "{labels:?}");

    // The outline's targets and styles.
    let outline = json(&["outline", "get", s(&at)]);
    let entries = outline["entries"].as_array().unwrap();
    assert_eq!(entries.len(), 3, "{outline}");
    assert_eq!(entries[0]["title"], "Chapter Two", "{outline}");
    assert_eq!(entries[0]["dest"], "chapter-two", "{outline}");
    assert_eq!(entries[0]["bold"], true, "{outline}");
    assert_eq!(entries[0]["italic"], true, "{outline}");
    // The colour is stored in two decimals (0.13), so #cc2222 reads back as #cc2121.
    assert_eq!(entries[0]["color"], "#cc2121", "{outline}");
    assert_eq!(entries[1]["page"], 3, "{outline}");
    assert_eq!(entries[2]["uri"], "https://example.org", "{outline}");

    // Render all three pages, and the replaced image's box only: real ink, blue rather than red.
    for page in 1..=3 {
        let png = d.join(format!("page-{page}.png"));
        let rep = json(&["render", s(&at), "-p", &page.to_string(), "--scale", "1", "-o", s(&png)]);
        assert_eq!(rep["outputs"][0]["page"], page, "{rep}");
        let (drawn, _, _) = ink(&png);
        assert!(drawn > 200, "page {page} rendered {drawn} inked pixels");
    }
    let shot = d.join("box.png");
    json(&["render", s(&at), "-p", "1", "--region", "420,500,140,80", "--scale", "1", "-o", s(&shot)]);
    let (_, red_px, blue_px) = ink(&shot);
    assert!(blue_px > 2000 && red_px < 100, "the replaced image isn't blue ({blue_px} blue, {red_px} red)");
}
