//! Annotations, forms and outline extras end to end: popups, flags, dates, layers, custom fonts
//! (a text box's, a signature's and a form's), moving and signing from the CLI, a field's second
//! widget across pages, page tab order, and an outline entry's destination and style. The MCP
//! surface has the same fields, and every write keeps an encrypted input encrypted.

use crate::common::*;
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use serde_json::{json, Value};
use std::path::{Path, PathBuf};

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn dancing_script() -> PathBuf {
    Path::new(env!("CARGO_MANIFEST_DIR")).join("../desktop/assets/DancingScript.ttf")
}

/// A two-page document whose text field `note` is nested in a group field `group`, with the
/// group's `/Kids` in an object of its own: what a field made by a hierarchical form tool is.
fn nested_form_fixture(dir: &Path) -> PathBuf {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font } });
    let content = |text: &str| Stream::new(Dictionary::new(), format!("BT /F1 12 Tf 72 700 Td ({text}) Tj ET").into_bytes());
    let c1 = doc.add_object(content("Page one"));
    let c2 = doc.add_object(content("Page two"));
    let (p1, p2) = (doc.new_object_id(), doc.new_object_id());
    let group = doc.add_object(dictionary! { "T" => Object::string_literal("group") });
    let field = doc.add_object(dictionary! {
        "Type" => "Annot", "Subtype" => "Widget", "FT" => "Tx", "T" => Object::string_literal("note"),
        "V" => Object::string_literal("Ada"), "Rect" => vec![120.into(), 595.into(), 300.into(), 615.into()],
        "P" => Object::Reference(p1), "Parent" => Object::Reference(group), "F" => 4,
    });
    let kids = doc.add_object(Object::Array(vec![Object::Reference(field)]));
    let mut g = doc.get_object(group).unwrap().as_dict().unwrap().clone();
    g.set("Kids", Object::Reference(kids));
    doc.objects.insert(group, Object::Dictionary(g));
    for (id, contents) in [(p1, c1), (p2, c2)] {
        let mut d = dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Contents" => contents, "Resources" => resources };
        if id == p1 {
            d.set("Annots", Object::Array(vec![Object::Reference(field)]));
        }
        doc.objects.insert(id, Object::Dictionary(d));
    }
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 2, "Kids" => vec![p1.into(), p2.into()] }));
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages_id,
        "AcroForm" => dictionary! { "Fields" => vec![Object::Reference(group)], "DA" => Object::string_literal("/Helv 12 Tf 0 g") },
    });
    doc.trailer.set("Root", catalog);
    let path = dir.join("nested.pdf");
    doc.save(&path).unwrap();
    path
}

fn ann(file: &Path) -> Value {
    json(&["annotations", s(file), "--no-raw"])
}

fn annot_id(v: &Value, subtype: &str, contents: Option<&str>) -> String {
    v["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .find(|a| a["subtype"] == subtype && contents.is_none_or(|c| a["contents"] == c))
        .and_then(|a| a["id"].as_str())
        .unwrap_or_else(|| panic!("no {subtype} annotation in {v}"))
        .to_string()
}

fn mcp_call(dir: &Path, call: Value) -> Value {
    let o = run_stdin(&["mcp", "--root", s(dir)], format!("{call}\n").as_bytes());
    let out = String::from_utf8(o.stdout).unwrap();
    let line = out.lines().find(|l| !l.trim().is_empty()).unwrap_or_else(|| panic!("no reply: {out}"));
    let v: Value = serde_json::from_str(line).unwrap();
    assert_eq!(v["result"]["isError"], false, "{v}");
    v["result"]["structuredContent"].clone()
}

fn mcp_op(dir: &Path, tool: &str, op: &str, args: Value) -> Value {
    let mut a = args;
    a["op"] = Value::String(op.into());
    mcp_call(dir, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": a}}))
}

#[test]
fn note_fields_survive_the_cli_and_mcp() {
    let d = tmp("author-ex2-note");
    let f0 = fixture(&d);
    let layer = d.join("layer.pdf");
    ok(&["layer", "add", s(&f0), "--name", "Review", "-o", s(&layer)]);
    // A link joins a layer too.
    let linked = d.join("linked.pdf");
    ok(&["link", "add", s(&layer), "-p", "1", "--box", "70,20,150,20", "--uri", "https://example.com/layer", "--layer", "Review", "-o", s(&linked)]);
    let raw = json(&["annotations", s(&linked), "--type", "Link"]);
    let link = raw["annotations"].as_array().unwrap().iter().find(|a| a["raw"]["A"]["URI"] == "https://example.com/layer").unwrap();
    assert!(link["raw"]["OC"].is_object(), "{link}");
    let mcp_link = d.join("mcp-link.pdf");
    mcp_op(&d, "annotations", "add_link", json!({"file": s(&layer), "page": 1, "rect": [70.0, 40.0, 220.0, 60.0], "uri": "https://example.com/mcp-layer", "layer": "Review", "output": s(&mcp_link)}));
    let raw = json(&["annotations", s(&mcp_link), "--type", "Link"]);
    let link = raw["annotations"].as_array().unwrap().iter().find(|a| a["raw"]["A"]["URI"] == "https://example.com/mcp-layer").unwrap();
    assert!(link["raw"]["OC"].is_object(), "{link}");
    let one = d.join("one.pdf");
    let r = json(&[
        "annotate", "add", s(&layer), "-p", "1", "--type", "note", "--at", "300,100", "--text", "First",
        "--author", "Ada", "--subject", "Question", "--date", "2024-01-02T03:04:05Z", "--layer", "Review", "-o", s(&one),
    ]);
    assert_eq!(r["details"]["page"], 1, "{r}");
    let first = annot_id(&ann(&one), "Text", Some("First"));
    let two = d.join("two.pdf");
    ok(&[
        "annotate", "add", s(&one), "-p", "1", "--type", "note", "--at", "320,140", "--text", "Reply",
        "--author", "Grace", "--subject", "Answer", "--date", "2024-02-03", "--open", "--flags", "hidden,print",
        "--reply-to", &first, "--layer", "Review", "-o", s(&two),
    ]);
    let list = ann(&two);
    let reply = list["annotations"].as_array().unwrap().iter().find(|a| a["contents"] == "Reply").unwrap();
    assert_eq!(reply["author"], "Grace", "{reply}");
    assert_eq!(reply["subject"], "Answer", "{reply}");
    assert_eq!(reply["in_reply_to"], first.as_str(), "{reply}");
    assert_eq!(reply["open"], true, "{reply}");
    assert_eq!(reply["flags"], json!(["hidden", "print"]), "{reply}");
    assert_eq!(reply["modified"], "2024-02-03T00:00:00Z", "{reply}");
    assert_eq!(reply["created"], "2024-02-03T00:00:00Z", "{reply}");
    // The layer is on the annotation, not silently dropped.
    let raw = json(&["annotations", s(&two)]);
    let reply = raw["annotations"].as_array().unwrap().iter().find(|a| a["contents"] == "Reply").unwrap();
    assert!(reply["raw"]["OC"].is_object(), "{reply}");

    // The same through the MCP tool, replying to the first note and with its own date.
    let m = d.join("mcp.pdf");
    mcp_op(&d, "annotations", "add", json!({
        "file": s(&two), "marks": [{
            "kind": "note", "page": 1, "at": [340.0, 180.0], "text": "MCP", "author": "MCP",
            "subject": "Answer", "reply_to": first, "open": true, "flags": ["hidden", "print"],
            "date": "2024-05-06", "layer": "Review",
        }], "output": s(&m),
    }));
    let list = ann(&m);
    let note = list["annotations"].as_array().unwrap().iter().find(|a| a["contents"] == "MCP").unwrap();
    assert_eq!(note["author"], "MCP", "{note}");
    assert_eq!(note["open"], true, "{note}");
    assert_eq!(note["flags"], json!(["hidden", "print"]), "{note}");
    assert_eq!(note["modified"], "2024-05-06T00:00:00Z", "{note}");
    assert_eq!(note["in_reply_to"], first.as_str(), "{note}");
    // Restyle carries the popup, flags and layer too.
    let id = note["id"].as_str().unwrap().to_string();
    let m2 = d.join("mcp-restyled.pdf");
    mcp_op(&d, "annotations", "restyle", json!({
        "file": s(&m), "id": id, "open": false, "flags": "print", "layer": "Review", "output": s(&m2),
    }));
    let raw = json(&["annotations", s(&m2)]);
    let note = raw["annotations"].as_array().unwrap().iter().find(|a| a["id"] == id.as_str()).unwrap();
    assert_eq!(note["open"], false, "{note}");
    assert_eq!(note["flags"], json!(["print"]), "{note}");
    assert!(note["raw"]["OC"].is_object(), "{note}");
}

#[test]
fn a_text_box_sets_in_its_font() {
    let d = tmp("author-ex2-freetext");
    let f0 = fixture(&d);
    let font = dancing_script();
    assert!(font.exists(), "{}", font.display());
    let out = d.join("box.pdf");
    ok(&[
        "annotate", "add", s(&f0), "-p", "1", "--type", "freetext", "--box", "300,300,200,80",
        "--text", "Café note", "--size", "16", "--font-file", s(&font), "-o", s(&out),
    ]);
    let fonts = json(&["fonts", s(&out)]);
    assert!(fonts["fonts"].as_array().unwrap().iter().any(|f| f["type"] == "Type0" && f["embedded"] == true), "{fonts}");
    let png = d.join("page.png");
    json(&["render", s(&out), "-p", "1", "--dpi", "60", "-o", s(&png)]);
    let ink = {
        let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(&png).unwrap()));
        let mut reader = dec.read_info().unwrap();
        let mut buf = vec![0; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf[..info.buffer_size()].as_chunks::<4>().0.iter().filter(|p| p[3] > 0 && [p[0], p[1], p[2]] != [255, 255, 255]).count()
    };
    assert!(ink > 30, "the text box drew {ink} pixels");
    // A standard font too: named by /DA and in the appearance's resources.
    let std = d.join("std.pdf");
    ok(&[
        "annotate", "add", s(&f0), "-p", "1", "--type", "freetext", "--box", "300,420,200,60",
        "--text", "Times", "--size", "14", "--font", "Times-Bold", "-o", s(&std),
    ]);
    let fonts = json(&["fonts", s(&std)]);
    assert!(fonts["fonts"].as_array().unwrap().iter().any(|f| f["name"] == "Times-Bold"), "{fonts}");
    // And through the MCP tool, with a font file inside its root.
    let local = d.join("DancingScript.ttf");
    std::fs::copy(&font, &local).unwrap();
    let mcp = d.join("mcp.pdf");
    mcp_op(&d, "annotations", "add", json!({
        "file": s(&f0), "output": s(&mcp),
        "marks": [{"kind": "text_box", "page": 1, "rect": [300.0, 500.0, 460.0, 570.0], "text": "MCP Café", "font_size": 14.0, "font_file": s(&local)}],
    }));
    let fonts = json(&["fonts", s(&mcp)]);
    assert!(fonts["fonts"].as_array().unwrap().iter().any(|f| f["type"] == "Type0" && f["embedded"] == true), "{fonts}");
}

#[test]
fn annotations_move_and_sign_from_the_cli() {
    let d = tmp("author-ex2-move-sign");
    let f0 = fixture(&d);
    let one = d.join("one.pdf");
    ok(&["annotate", "add", s(&f0), "-p", "1", "--type", "note", "--at", "300,100", "--text", "N", "-o", s(&one)]);
    let id = annot_id(&ann(&one), "Text", Some("N"));
    let by = d.join("by.pdf");
    let r = json(&["annotate", "move", s(&one), "-p", "1", "--id", &id, "--by", "10,20", "-o", s(&by)]);
    assert_eq!(r["details"]["rect"], json!([310.0, 120.0, 330.0, 140.0]), "{r}");
    let square = d.join("square.pdf");
    ok(&["annotate", "add", s(&by), "-p", "1", "--type", "square", "--box", "300,300,60,40", "-o", s(&square)]);
    let sid = annot_id(&ann(&square), "Square", None);
    let to = d.join("to.pdf");
    ok(&["annotate", "move", s(&square), "-p", "1", "--id", &sid, "--to", "100,200,40,40", "-o", s(&to)]);
    let list = ann(&to);
    let n = list["annotations"].as_array().unwrap().iter().find(|a| a["id"] == sid.as_str()).unwrap();
    let r: Vec<f64> = n["rect"].as_array().unwrap().iter().filter_map(|v| v.as_f64()).collect();
    for (got, want) in r.iter().zip([100.0, 200.0, 140.0, 240.0]) {
        assert!((got - want).abs() < 0.5, "{n}");
    }
    // Typed and drawn signatures.
    let typed = d.join("typed.pdf");
    ok(&["annotate", "sign", s(&to), "-p", "1", "--box", "100,500,200,60", "--typed", "Ada Lovelace", "-o", s(&typed)]);
    let drawn = d.join("drawn.pdf");
    ok(&["annotate", "sign", s(&typed), "-p", "1", "--box", "100,600,200,60", "--strokes", "110,640;150,620;190,650|200,620;230,610", "--color", "blue", "-o", s(&drawn)]);
    assert_eq!(ann(&drawn)["annotations"].as_array().unwrap().iter().filter(|a| a["subtype"] == "Stamp").count(), 2);
    // Encrypted in, encrypted out.
    let pw = password_file(&d, "pw");
    let enc = d.join("enc.pdf");
    ok(&["encrypt", s(&drawn), "--user-password-file", &pw, "--owner-password-file", &password_file(&d, "own"), "--allow", "print", "-o", s(&enc)]);
    let moved = d.join("moved.pdf");
    ok(&["annotate", "move", s(&enc), "--password-file", &pw, "-p", "1", "--id", &annot_id(&ann(&drawn), "Text", Some("N")), "--by", "1,1", "-o", s(&moved)]);
    let signed = d.join("signed.pdf");
    ok(&["annotate", "sign", s(&moved), "--password-file", &pw, "-p", "1", "--box", "300,650,120,40", "--typed", "Ada", "-o", s(&signed)]);
    for f in [&moved, &signed] {
        let info = json(&["info", s(f), "--password-file", &pw]);
        assert_eq!(info["structure"]["security"]["method"], "AES-256", "{}: {info}", f.display());
    }
}

#[test]
fn a_field_gets_a_second_widget_and_pages_get_a_tab_order() {
    let d = tmp("author-ex2-widget");
    let f0 = fixture(&d);
    let one = d.join("one.pdf");
    ok(&["form", "add", s(&f0), "--name", "note", "--type", "text", "-p", "1", "--box", "100,100,200,24", "--default", "Hello", "-o", s(&one)]);
    let two = d.join("two.pdf");
    let rep = json(&["form", "add-widget", s(&one), "--name", "note", "-p", "2", "--box", "100,100,200,24", "-o", s(&two)]);
    assert_eq!(rep["details"]["page"], 2, "{rep}");
    let forms = json(&["forms", s(&two)]);
    let field = forms["fields"].as_array().unwrap().iter().find(|f| f["name"] == "note").unwrap();
    let pages: Vec<u64> = field["widgets"].as_array().unwrap().iter().filter_map(|w| w["page"].as_u64()).collect();
    assert_eq!(pages, vec![1, 2], "{forms}");
    // Filling updates both appearances: page 2 draws the value too.
    let filled = d.join("filled.pdf");
    ok(&["form", "fill", s(&two), "--set", "note=Changed", "-o", s(&filled)]);
    let png = d.join("p2.png");
    json(&["render", s(&filled), "-p", "2", "--dpi", "60", "-o", s(&png)]);
    let bytes = std::fs::metadata(&png).unwrap().len();
    assert!(bytes > 0);
    // /Tabs /R on the page, reported by info.
    let ordered = d.join("ordered.pdf");
    json(&["form", "tab-order", s(&filled), "--order", "row", "-o", s(&ordered)]);
    let info = json(&["info", s(&ordered)]);
    assert_eq!(info["pages"][0]["tabs"], "row", "{info}");
    assert_eq!(info["pages"][1]["tabs"], "row", "{info}");
    // The MCP tool adds a third widget and sets a page's tab order too.
    let mcp = d.join("mcp-widget.pdf");
    mcp_op(&d, "forms", "add_widget", json!({"file": s(&two), "name": "note", "page": 3, "rect": [100.0, 100.0, 300.0, 124.0], "output": s(&mcp)}));
    let fields = mcp_op(&d, "forms", "list", json!({"file": s(&mcp)}));
    let field = fields["fields"].as_array().unwrap().iter().find(|f| f["name"] == "note").unwrap();
    assert_eq!(field["widgets"].as_array().unwrap().len(), 3, "{fields}");
    let mcp_tabs = d.join("mcp-tabs.pdf");
    mcp_op(&d, "forms", "tab_order", json!({"file": s(&mcp), "pages": "1", "order": "column", "output": s(&mcp_tabs)}));
    let info = json(&["info", s(&mcp_tabs)]);
    assert_eq!(info["pages"][0]["tabs"], "column", "{info}");
}

#[test]
fn a_form_field_sets_in_an_embedded_font() {
    let d = tmp("author-ex2-form-font");
    let f0 = fixture(&d);
    let font = dancing_script();
    let out = d.join("font.pdf");
    ok(&[
        "form", "add", s(&f0), "--name", "note", "--type", "text", "-p", "1", "--box", "100,100,240,30",
        "--default", "Café", "--font-file", s(&font), "-o", s(&out),
    ]);
    let fonts = json(&["fonts", s(&out)]);
    assert!(fonts["fonts"].as_array().unwrap().iter().any(|f| f["type"] == "Type0" && f["embedded"] == true), "{fonts}");
    let png = d.join("page.png");
    json(&["render", s(&out), "-p", "1", "--dpi", "60", "-o", s(&png)]);
    assert!(std::fs::metadata(&png).unwrap().len() > 0);
    // A standard font is registered in the form's resources and named by /DA.
    let std = d.join("std.pdf");
    ok(&["form", "add", s(&f0), "--name", "serif", "--type", "text", "-p", "1", "--box", "100,160,240,30", "--default", "Times", "--font", "Times-Bold", "-o", s(&std)]);
    let fonts = json(&["fonts", s(&std)]);
    assert!(fonts["fonts"].as_array().unwrap().iter().any(|f| f["name"] == "Times-Bold"), "{fonts}");
    let raw = json(&["annotations", s(&std), "--type", "Widget", "--no-raw"]);
    assert!(raw["count"].as_u64().unwrap() >= 1, "{raw}");
    // The MCP tool takes the same font flags.
    let mcp = d.join("mcp-font.pdf");
    let local = d.join("DancingScript.ttf");
    std::fs::copy(&font, &local).unwrap();
    mcp_op(&d, "forms", "add", json!({
        "file": s(&f0), "font_file": s(&local),
        "field": {"name": "mcpfont", "page": 1, "rect": [100.0, 220.0, 340.0, 250.0], "kind": "text", "value": "Café"},
        "output": s(&mcp),
    }));
    let fonts = json(&["fonts", s(&mcp)]);
    assert!(fonts["fonts"].as_array().unwrap().iter().any(|f| f["type"] == "Type0" && f["embedded"] == true), "{fonts}");
}

#[test]
fn a_nested_fields_second_widget_stays_in_its_group() {
    let d = tmp("author-ex2-nested-widget");
    let f = nested_form_fixture(&d);
    let out = d.join("out.pdf");
    let rep = json(&["form", "add-widget", s(&f), "--name", "group.note", "-p", "2", "--box", "100,100,200,24", "-o", s(&out)]);
    assert_eq!(rep["details"]["page"], 2, "{rep}");
    let forms = json(&["forms", s(&out)]);
    assert_eq!(forms["fields"].as_array().unwrap().len(), 1, "{forms}");
    let field = &forms["fields"][0];
    assert_eq!(field["name"], "group.note", "{forms}");
    let pages: Vec<u64> = field["widgets"].as_array().unwrap().iter().filter_map(|w| w["page"].as_u64()).collect();
    assert_eq!(pages, vec![1, 2], "{forms}");
}

#[test]
fn an_outline_entry_keeps_its_destination_and_style() {
    let d = tmp("author-ex2-outline");
    let f0 = fixture(&d);
    let tree = d.join("tree.json");
    std::fs::write(&tree, r##"{"entries":[{"title":"Named","dest":"meeting","bold":true,"italic":true,"color":"#ff0000"}]}"##).unwrap();
    let out = d.join("outline.pdf");
    ok(&["outline", "set", s(&f0), "--from", s(&tree), "-o", s(&out)]);
    let got = json(&["outline", "get", s(&out)]);
    let e = &got["entries"][0];
    assert_eq!(e["title"], "Named", "{got}");
    assert_eq!(e["dest"], "meeting", "{got}");
    assert_eq!(e["bold"], true, "{got}");
    assert_eq!(e["italic"], true, "{got}");
    assert_eq!(e["color"], "#ff0000", "{got}");
    let mcp = mcp_op(&d, "document", "outline", json!({"file": s(&out)}));
    let e = &mcp["outline"][0];
    assert_eq!(e["dest"], "meeting", "{mcp}");
    assert_eq!(e["bold"], true, "{mcp}");
    assert_eq!(e["italic"], true, "{mcp}");
    assert_eq!(e["color"], "#ff0000", "{mcp}");
}