//! The structure commands end to end: layers, attachments, named destinations, page labels, the
//! opening view, what page assembly keeps of them, and the same over MCP.

use crate::common::*;
use serde_json::{Value, json};
use std::path::Path;

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// Non-white pixels of a rendered page.
fn ink(path: &Path) -> usize {
    let file = std::fs::File::open(path).unwrap();
    let decoder = png::Decoder::new(std::io::BufReader::new(file));
    let mut reader = decoder.read_info().unwrap();
    let mut buf = vec![0u8; reader.output_buffer_size().expect("a frame buffer")];
    let info = reader.next_frame(&mut buf).unwrap();
    let bpp = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        png::ColorType::Grayscale => 1,
        png::ColorType::GrayscaleAlpha => 2,
        png::ColorType::Indexed => return 1,
    };
    (0..(info.width as usize * info.height as usize)).filter(|i| buf[i * bpp] < 200).count()
}

fn layers(file: &str) -> Vec<Value> {
    json(&["layers", file])["layers"].as_array().cloned().unwrap_or_default()
}

fn layer<'a>(list: &'a [Value], name: &str) -> &'a Value {
    list.iter().find(|l| l["name"] == name).unwrap_or_else(|| panic!("no layer {name}: {list:?}"))
}

/// A layer hides what a page draws in it, and showing it brings the content back.
#[test]
fn a_hidden_layer_hides_a_pages_content() {
    let d = tmp("author-layer");
    let f = fixture(&d);
    let (l1, l2, l3, l4) = (d.join("l1.pdf"), d.join("l2.pdf"), d.join("l3.pdf"), d.join("l4.pdf"));
    ok(&["layer", "add", s(&f), "--name", "Shown", "-o", s(&l1)]);
    let r = json(&["layer", "add", s(&l1), "--name", "Hidden", "--hidden", "--locked", "--print", "off", "-o", s(&l2)]);
    assert_eq!(r["details"]["visible"], false, "{r}");
    let list = layers(s(&l2));
    assert_eq!(list.len(), 2, "{list:?}");
    assert_eq!(layer(&list, "Shown")["visible"], true);
    let hidden = layer(&list, "Hidden");
    assert_eq!(hidden["visible"], false);
    assert_eq!(hidden["locked"], true);
    assert_eq!(hidden["usage"]["print"], "OFF");
    // Everything page 1 draws goes in the hidden layer: nothing of it is rendered.
    ok(&["layer", "assign", s(&l2), "-p", "1", "--layer", "Hidden", "-o", s(&l3)]);
    let hidden_png = d.join("hidden.png");
    let visible_png = d.join("visible.png");
    ok(&["render", s(&l3), "-p", "1", "--scale", "1", "-o", s(&hidden_png)]);
    assert_eq!(ink(&hidden_png), 0, "the hidden layer's content is drawn");
    ok(&["layer", "edit", s(&l3), "--layer", "Hidden", "--visible", "true", "-o", s(&l4)]);
    ok(&["render", s(&l4), "-p", "1", "--scale", "1", "-o", s(&visible_png)]);
    assert!(ink(&visible_png) > 0, "showing the layer drew nothing");
    // Removing it leaves the document without layers, its content shown.
    let gone = d.join("l5.pdf");
    ok(&["layer", "delete", s(&l4), "--layer", "Hidden", "-o", s(&gone)]);
    assert_eq!(layers(s(&gone)).len(), 1);
}

/// An embedded file is listed and extracts byte for byte; a page's paperclip too; removing one
/// takes it (and its icon) away.
#[test]
fn attachments_extract_byte_for_byte_and_remove() {
    let d = tmp("author-attach");
    let f = fixture(&d);
    let payload: Vec<u8> = (0..=255u8).cycle().take(4096).collect();
    let file = d.join("data.bin");
    std::fs::write(&file, &payload).unwrap();
    let (a1, a2) = (d.join("a1.pdf"), d.join("a2.pdf"));
    ok(&["attach", "add", s(&f), "--file", s(&file), "--name", "data.bin", "--mime", "application/octet-stream", "--desc", "the data", "--relationship", "Data", "-o", s(&a1)]);
    ok(&["attach", "add", s(&a1), "--file", s(&file), "--name", "icon.bin", "-p", "1", "--box", "20,20,18,18", "-o", s(&a2)]);
    let list = json(&["attachments", s(&a2)]);
    assert_eq!(list["count"], 3, "{list}");
    let names: Vec<&str> = list["attachments"].as_array().unwrap().iter().map(|a| a["filename"].as_str().unwrap()).collect();
    assert_eq!(names, ["data.bin", "hello.txt", "icon.bin"], "{list}");
    assert_eq!(list["attachments"][0]["relationship"], "Data");
    assert_eq!(list["attachments"][2]["page"], 1);
    let out = d.join("out");
    let r = json(&["attachments", s(&a2), "--extract", s(&out)]);
    assert_eq!(r["extracted"].as_array().unwrap().len(), 3, "{r}");
    let extracted: Vec<Vec<u8>> = r["extracted"].as_array().unwrap().iter().map(|e| std::fs::read(e["path"].as_str().unwrap()).unwrap()).collect();
    assert_eq!(extracted, [payload.clone(), b"hi\n".to_vec(), payload.clone()]);
    let (r1, r2) = (d.join("r1.pdf"), d.join("r2.pdf"));
    ok(&["attach", "remove", s(&a2), "--name", "data.bin", "-o", s(&r1)]);
    let left = json(&["attachments", s(&r1)]);
    assert_eq!(left["count"], 2, "{left}");
    let names: Vec<&str> = left["attachments"].as_array().unwrap().iter().map(|a| a["filename"].as_str().unwrap()).collect();
    assert_eq!(names, ["hello.txt", "icon.bin"], "{left}");
    ok(&["attach", "remove", s(&r1), "--name", "icon.bin", "-o", s(&r2)]);
    let rest = json(&["attachments", s(&r2)]);
    assert_eq!(rest["count"], 1, "{rest}");
    assert_eq!(rest["attachments"][0]["filename"], "hello.txt");
}

/// Destinations are written sorted by name however they were given, read back, and deleted.
#[test]
fn destinations_sort_read_and_delete() {
    let d = tmp("author-dest");
    let f = fixture(&d);
    let (d1, d2) = (d.join("d1.pdf"), d.join("d2.pdf"));
    ok(&["dest", "add", s(&f), "--name", "Zulu", "-p", "3", "--fit", "fit", "-o", s(&d1)]);
    ok(&["dest", "add", s(&d1), "--name", "Alpha", "-p", "1", "--fit", "fith", "--top", "100", "-o", s(&d2)]);
    let r = json(&["destinations", s(&d2)]);
    let names: Vec<&str> = r["destinations"].as_array().unwrap().iter().map(|x| x["name"].as_str().unwrap()).collect();
    assert_eq!(names, ["Alpha", "Zulu"], "not sorted: {r}");
    assert_eq!(r["destinations"][0]["page"], 1);
    assert_eq!(r["destinations"][0]["fit"], "FitH");
    assert_eq!(r["destinations"][0]["top"], 100.0);
    assert_eq!(r["destinations"][1]["page"], 3);
    let gone = d.join("d3.pdf");
    ok(&["dest", "delete", s(&d2), "--name", "Alpha", "-o", s(&gone)]);
    let left = json(&["destinations", s(&gone)]);
    assert_eq!(left["destinations"].as_array().unwrap().len(), 1, "{left}");
    assert_eq!(left["destinations"][0]["name"], "Zulu");
}

/// Page labels: a roman range then a decimal one with a prefix, read back page by page; clear
/// removes them.
#[test]
fn page_labels_render_and_clear() {
    let d = tmp("author-labels");
    let f = fixture(&d);
    let (l1, l2) = (d.join("l1.pdf"), d.join("l2.pdf"));
    ok(&["page-labels", "set", s(&f), "--range", "1:r::1", "--range", "3:D:Ch-:1", "-o", s(&l1)]);
    let r = json(&["labels", s(&l1)]);
    let labels: Vec<&str> = r["pages"].as_array().unwrap().iter().map(|p| p["label"].as_str().unwrap()).collect();
    assert_eq!(labels, ["i", "ii", "Ch-1"], "{r}");
    assert_eq!(r["ranges"].as_array().unwrap().len(), 2, "{r}");
    ok(&["page-labels", "clear", s(&l1), "-o", s(&l2)]);
    let cleared = json(&["labels", s(&l2)]);
    assert_eq!(cleared["ranges"].as_array().unwrap().len(), 0, "{cleared}");
    assert_eq!(cleared["pages"].as_array().unwrap().len(), 0, "{cleared}");
}

/// The open action and the viewer settings are read back by `info`.
#[test]
fn viewer_settings_read_back() {
    let d = tmp("author-viewer");
    let f = fixture(&d);
    let out = d.join("v.pdf");
    let r = json(&[
        "viewer", "set", s(&f), "--page-mode", "UseOutlines", "--page-layout", "TwoColumnLeft", "--direction", "r2l", "--open-page", "2", "--open-fit", "fith", "--open-top", "100", "--display-doc-title", "true",
        "-o", s(&out),
    ]);
    assert_eq!(r["details"]["open_action"], true, "{r}");
    let info = json(&["info", s(&out)]);
    let st = &info["structure"];
    assert_eq!(st["page_mode"], "UseOutlines", "{st}");
    assert_eq!(st["page_layout"], "TwoColumnLeft", "{st}");
    assert_eq!(st["direction"], "R2L", "{st}");
    let action = &st["open_action"];
    assert_eq!(action["kind"], "goto", "{action}");
    assert_eq!(action["dest"]["page"], 2, "{action}");
    assert_eq!(action["dest"]["fit"], "FitH", "{action}");
    assert_eq!(action["dest"]["y"], 100.0, "{action}");
}

/// Page assembly keeps the catalog's structure, with the pages it names remapped.
#[test]
fn page_assembly_keeps_layers_destinations_labels_and_open_action() {
    let d = tmp("author-assemble");
    let f = fixture(&d);
    let file = d.join("note.txt");
    std::fs::write(&file, b"kept").unwrap();
    let mut cur = f.clone();
    for (i, args) in [
        vec!["layer", "add"],
        vec!["attach", "add"],
        vec!["dest", "add"],
        vec!["page-labels", "set"],
        vec!["viewer", "set"],
    ]
    .iter()
    .enumerate()
    {
        let out = d.join(format!("s{i}.pdf"));
        let mut a = vec![args[0], args[1], s(&cur)];
        a.extend_from_slice(&args[2..]);
        let tail: Vec<String> = match args[0] {
            "layer" => vec!["--name".into(), "Hidden".into(), "--hidden".into(), "--locked".into(), "--print".into(), "off".into()],
            "attach" => vec!["--file".into(), file.display().to_string()],
            "dest" => vec!["--name".into(), "Zulu".into(), "-p".into(), "2".into(), "--fit".into(), "fit".into()],
            "page-labels" => vec!["--range".into(), "1:r::1".into()],
            _ => vec!["--page-mode".into(), "UseThumbs".into(), "--open-page".into(), "2".into()],
        };
        let tail: Vec<&str> = tail.iter().map(String::as_str).collect();
        a.extend(tail);
        a.extend(["-o", s(&out)]);
        ok(&a);
        cur = out;
    }
    let out = d.join("asm.pdf");
    ok(&["pages", s(&cur), "--reverse", "-o", s(&out)]);
    let list = layers(s(&out));
    assert_eq!(list.len(), 1, "{list:?}");
    assert_eq!(layer(&list, "Hidden")["visible"], false, "the layer's visibility went");
    assert_eq!(layer(&list, "Hidden")["locked"], true, "the layer's lock went");
    assert_eq!(layer(&list, "Hidden")["usage"]["print"], "OFF", "the layer's print state went");
    let dests = json(&["destinations", s(&out)]);
    assert_eq!(dests["destinations"][0]["name"], "Zulu", "{dests}");
    assert_eq!(dests["destinations"][0]["page"], 2, "the destination's page wasn't remapped: {dests}");
    let labels = json(&["labels", s(&out)]);
    let pages: Vec<&str> = labels["pages"].as_array().unwrap().iter().map(|p| p["label"].as_str().unwrap()).collect();
    assert_eq!(pages, ["iii", "ii", "i"], "labels weren't remapped: {labels}");
    let atts = json(&["attachments", s(&out)]);
    assert_eq!(atts["count"], 2, "the attachment went: {atts}");
    let info = json(&["info", s(&out)]);
    let action = &info["structure"]["open_action"];
    assert_eq!(action["dest"]["page"], 2, "the open action's page wasn't remapped: {action}");
}

/// Every structure command keeps an encrypted input encrypted, with its password.
#[test]
fn structure_edits_keep_encryption() {
    let d = tmp("author-doc-encrypted");
    let f = fixture(&d);
    let pw = password_file(&d, "pw");
    let enc = d.join("enc.pdf");
    ok(&["encrypt", s(&f), "--user-password-file", &pw, "--owner-password-file", &pw, "-o", s(&enc)]);
    let file = d.join("note.txt");
    std::fs::write(&file, b"secret").unwrap();
    let note = file.display().to_string();
    let commands: [&[&str]; 5] = [
        &["layer", "add", "--name", "L"],
        &["attach", "add", "--file", &note],
        &["dest", "add", "--name", "D", "-p", "1"],
        &["page-labels", "set", "--range", "1:D::1"],
        &["viewer", "set", "--page-mode", "UseNone"],
    ];
    for (i, args) in commands.iter().enumerate() {
        let out = d.join(format!("e{i}.pdf"));
        let out_s = out.display().to_string();
        let mut a: Vec<&str> = vec![];
        a.extend(*args);
        a.extend([s(&enc), "--password-file", &pw, "-o", &out_s]);
        ok(&a);
        assert_eq!(run(&["info", s(&out)]).status.code(), Some(5), "{args:?}: the copy opens without the password");
        let info = json(&["info", s(&out), "--password-file", &pw]);
        assert_eq!(info["page_count"], 3, "{args:?}");
        assert_eq!(info["structure"]["security"]["method"], "AES-256", "{args:?}");
    }
}

/// The MCP document tool changes and reads the same structure back.
#[test]
fn mcp_document_structure_round_trip() {
    let d = tmp("author-doc-mcp");
    let f = fixture(&d);
    let note = d.join("note.txt");
    std::fs::write(&note, b"mcp attachment").unwrap();
    let file = s(&f);
    let calls = [
        json!({"file": file, "op": "add_layer", "name": "L", "hidden": true, "in_place": true}),
        json!({"file": file, "op": "layers"}),
        json!({"file": file, "op": "add_attachment", "path": s(&note), "in_place": true}),
        json!({"file": file, "op": "add_attachment", "path": s(&note), "name": "icon.txt", "page": 1, "rect": [20, 20, 38, 38], "in_place": true}),
        json!({"file": file, "op": "remove_attachment", "name": "note.txt", "in_place": true}),
        json!({"file": file, "op": "set_destinations", "dests": [{"name": "Zulu", "page": 3, "fit": "fit"}, {"name": "Alpha", "page": 1, "fit": "fith", "top": 90}], "in_place": true}),
        json!({"file": file, "op": "destinations"}),
        json!({"file": file, "op": "set_page_labels", "labels": [{"page": 1, "style": "r", "first": 1}], "in_place": true}),
        json!({"file": file, "op": "page_labels"}),
        json!({"file": file, "op": "set_viewer", "page_mode": "UseThumbs", "open_page": 2, "open_fit": "fit", "in_place": true}),
    ];
    let done: Vec<Value> = calls.iter().map(|arguments| mcp(&d, arguments.clone())).collect();
    assert_eq!(done[0]["visible"], false, "{}", done[0]);
    assert_eq!(done[1]["layers"][0]["name"], "L", "{}", done[1]);
    assert_eq!(done[2]["name"], "note.txt", "{}", done[2]);
    assert_eq!(done[3]["page"], 1, "{}", done[3]);
    assert_eq!(done[4]["removed"][0], "note.txt", "{}", done[4]);
    assert_eq!(done[5]["destinations"], 2, "{}", done[5]);
    assert_eq!(done[6]["destinations"][0]["name"], "Alpha", "{}", done[6]);
    assert_eq!(done[7]["ranges"], 1, "{}", done[7]);
    assert_eq!(done[8]["pages"][0]["label"], "i", "{}", done[8]);
    assert_eq!(done[9]["viewer"], true, "{}", done[9]);
    let info = json(&["info", file]);
    assert_eq!(info["structure"]["page_mode"], "UseThumbs", "{}", info["structure"]);
    assert_eq!(info["structure"]["open_action"]["dest"]["page"], 2, "{}", info["structure"]);
    let atts = json(&["attachments", file]);
    let names: Vec<&str> = atts["attachments"].as_array().unwrap().iter().map(|a| a["filename"].as_str().unwrap()).collect();
    assert_eq!(names, ["hello.txt", "icon.txt"], "{atts}");
}


/// A one-page 200x200 document with two layers: `Red` (off by default) and `Blue` (on), in one
/// radio-button group together, and an order tree that puts a heading before `Blue`.
fn layered_fixture(dir: &Path) -> std::path::PathBuf {
    use lopdf::{Dictionary, Object, Stream, dictionary};
    let mut doc = lopdf::Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let red = doc.add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("Red") });
    let blue = doc.add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("Blue") });
    let content = doc.add_object(Stream::new(
        Dictionary::new(),
        b"/OC /MC0 BDC 1 0 0 rg 20 20 60 60 re f EMC\n/OC /MC1 BDC 0 0 1 rg 120 20 60 60 re f EMC\n".to_vec(),
    ));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 200.into()],
        "Contents" => content,
        "Resources" => dictionary! { "Properties" => dictionary! { "MC0" => Object::Reference(red), "MC1" => Object::Reference(blue) } },
    });
    let heading = Object::string_literal("Colours");
    let ocp = dictionary! {
        "OCGs" => vec![Object::Reference(red), Object::Reference(blue)],
        "D" => dictionary! {
            "OFF" => vec![Object::Reference(red)],
            "RBGroups" => vec![Object::Array(vec![Object::Reference(red), Object::Reference(blue)])],
            "Order" => vec![Object::Reference(red), heading, Object::Array(vec![Object::Reference(blue)])],
        },
    };
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id, "OCProperties" => ocp });
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }));
    doc.trailer.set("Root", catalog);
    let path = dir.join("layered.pdf");
    doc.save(&path).unwrap();
    path
}

/// Red and blue pixels of a rendered PNG, its alpha run over white.
fn colour_ink(path: &Path) -> (usize, usize) {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = dec.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    buf.truncate(info.buffer_size());
    let px: Vec<[u8; 3]> = match info.color_type {
        png::ColorType::Rgba => buf
            .as_chunks::<4>()
            .0
            .iter()
            .map(|p| {
                let a = p[3] as u32;
                [
                    ((p[0] as u32 * a + 255 * (255 - a)) / 255) as u8,
                    ((p[1] as u32 * a + 255 * (255 - a)) / 255) as u8,
                    ((p[2] as u32 * a + 255 * (255 - a)) / 255) as u8,
                ]
            })
            .collect(),
        png::ColorType::Rgb => buf.as_chunks::<3>().0.iter().map(|p| [p[0], p[1], p[2]]).collect(),
        kind => panic!("render wrote {kind:?}"),
    };
    let red = px.iter().filter(|p| p[0] > 150 && p[1] < 130 && p[2] < 130).count();
    let blue = px.iter().filter(|p| p[2] > 130 && p[0] < 130).count();
    (red, blue)
}

/// `--layer-on` / `--layer-off` pick what a render draws from the default state, `--preserve-rb`
/// keeps a radio-button group exclusive, an unknown layer is refused by name, and `layers`
/// reports the configuration's radio groups and order tree.
#[test]
fn render_picks_layers_and_layers_reports_the_configuration() {
    let d = tmp("author-layer-render");
    let f = layered_fixture(&d);
    let shot = |name: &str, extra: &[&str]| -> (usize, usize) {
        let png = d.join(format!("{name}.png"));
        let mut args = vec!["render", s(&f), "-p", "1", "--scale", "1", "-o", s(&png)];
        args.extend(extra);
        ok(&args);
        colour_ink(&png)
    };
    // Default: Red is off, Blue on.
    let (red, blue) = shot("default", &[]);
    assert!(blue > 100 && red < 10, "the default state is wrong ({red} red, {blue} blue)");
    // Off: the page draws nothing.
    let (red, blue) = shot("off", &["--layer-off", "Blue"]);
    assert_eq!((red, blue), (0, 0), "--layer-off Blue left ink");
    // On: both are drawn.
    let (red, blue) = shot("on", &["--layer-on", "Red"]);
    assert!(red > 100 && blue > 100, "--layer-on Red didn't show it ({red} red, {blue} blue)");
    // One of a radio-button group is on: turning Red on turns Blue off.
    let (red, blue) = shot("preserve", &["--layer-on", "Red", "--preserve-rb"]);
    assert!(red > 100 && blue < 10, "--preserve-rb didn't turn Blue off ({red} red, {blue} blue)");
    // An unknown layer is a usage error, named.
    let e = run(&["render", s(&f), "-p", "1", "--layer-on", "Nope", "-o", s(&d.join("x.png"))]);
    assert_eq!(e.status.code(), Some(2), "{e:?}");
    assert!(String::from_utf8_lossy(&e.stderr).contains("Nope"), "{}", String::from_utf8_lossy(&e.stderr));
    // The report: the layer's radio group, and the document's configuration and order tree.
    let list = json(&["layers", s(&f)]);
    assert_eq!(list["schema"], "reader.layers/1");
    assert_eq!(list["base_state"], "on", "{list}");
    let all = list["layers"].as_array().unwrap();
    assert_eq!(layer(all, "Red")["rb_groups"], json!([0]), "{list}");
    assert_eq!(list["rb_groups"].as_array().unwrap().len(), 1, "{list}");
    let tree = &list["order_tree"];
    assert_eq!(tree[0]["kind"], "group", "{tree}");
    assert_eq!(tree[1]["kind"], "label", "{tree}");
    assert_eq!(tree[1]["title"], "Colours", "{tree}");
    assert_eq!(tree[1]["children"][0]["kind"], "group", "{tree}");
    assert_eq!(tree[1]["children"][0]["id"], layer(all, "Blue")["id"], "{tree}");
}

/// One MCP document call, in its own server (a batch's calls may run in any order), answered.
fn mcp(dir: &Path, arguments: Value) -> Value {
    let line = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "document", "arguments": arguments}}).to_string() + "\n";
    let out = run_stdin(&["mcp", "--root", s(dir)], line.as_bytes());
    assert!(out.status.success(), "{}", String::from_utf8_lossy(&out.stderr));
    let reply: Value = out
        .stdout
        .split(|&b| b == b'\n')
        .filter(|l| !l.is_empty())
        .map(|l| serde_json::from_slice(l).unwrap_or_else(|e| panic!("not JSON ({e}): {}", String::from_utf8_lossy(l))))
        .find(|v: &Value| v["id"] == 1)
        .unwrap_or_else(|| panic!("no reply: {}", String::from_utf8_lossy(&out.stdout)));
    assert_eq!(reply["result"]["isError"], false, "{reply}");
    reply["result"]["structuredContent"].clone()
}

/// `hidden` lists the text a page holds and doesn't show, each line with its reason: outside a
/// clip, off the page, under a fill, in a layer that is off or that a membership rule leaves out,
/// drawn invisibly. Shown text isn't listed, nor hidden text that is also shown at the same
/// place; `text` still leaves clipped and switched-off text out.
#[test]
fn hidden_lists_what_a_page_holds_and_does_not_show() {
    use lopdf::{Dictionary, Object, Stream, dictionary};
    let d = tmp("hidden-text");
    let mut doc = lopdf::Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica" });
    let off = doc.add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("Off") });
    let on = doc.add_object(dictionary! { "Type" => "OCG", "Name" => Object::string_literal("On") });
    // Shown only while `On` is off: hidden, though every layer it names is on.
    let rule = doc.add_object(dictionary! { "Type" => "OCMD", "OCGs" => vec![Object::Reference(on)], "P" => "AllOff" });
    let content = b"BT /F1 12 Tf 20 270 Td (shown) Tj ET
q 0 0 5 5 re W n BT /F1 12 Tf 20 240 Td (outside the clip) Tj ET Q
BT /F1 12 Tf 20 400 Td (off the page) Tj ET
BT /F1 12 Tf 20 210 Td (under a box) Tj ET 0 g 15 205 100 20 re f
/OC /Off BDC BT /F1 12 Tf 20 180 Td (in a layer) Tj ET EMC
/OC /Rule BDC BT /F1 12 Tf 20 150 Td (by a rule) Tj ET EMC
/OC /On BDC BT /F1 12 Tf 20 120 Td (in a shown layer) Tj ET EMC
BT /F1 12 Tf 3 Tr 20 90 Td (invisible) Tj ET
BT /F1 12 Tf 0 Tr 20 60 Td (drawn again) Tj ET 1 g 15 55 100 20 re f 0 g BT /F1 12 Tf 20 60 Td (drawn again) Tj ET
q BT /F1 36 Tf 7 Tr 20 15 Td (Ag) Tj ET 1 0 0 rg 0 0 200 50 re f Q
";
    let content = doc.add_object(Stream::new(Dictionary::new(), content.to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages_id,
        "MediaBox" => vec![0.into(), 0.into(), 200.into(), 300.into()],
        "Contents" => content,
        "Resources" => dictionary! {
            "Font" => dictionary! { "F1" => font },
            "Properties" => dictionary! { "Off" => Object::Reference(off), "On" => Object::Reference(on), "Rule" => Object::Reference(rule) },
        },
    });
    let catalog = doc.add_object(dictionary! {
        "Type" => "Catalog", "Pages" => pages_id,
        "OCProperties" => dictionary! {
            "OCGs" => vec![Object::Reference(off), Object::Reference(on)],
            "D" => dictionary! { "OFF" => vec![Object::Reference(off)] },
        },
    });
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }));
    doc.trailer.set("Root", catalog);
    let f = d.join("hidden.pdf");
    doc.save(&f).unwrap();

    let found = json(&["hidden", s(&f)]);
    assert_eq!(found["schema"], "reader.hidden/1");
    let mut lines: Vec<(&str, &str)> = found["lines"].as_array().unwrap().iter().map(|l| (l["text"].as_str().unwrap(), l["reason"].as_str().unwrap())).collect();
    lines.sort_unstable();
    assert_eq!(
        lines,
        [
            ("by a rule", "layer_off"),
            ("in a layer", "layer_off"),
            ("invisible", "invisible"),
            ("off the page", "clipped"),
            ("outside the clip", "clipped"),
            ("under a box", "painted_over"),
        ],
        "{found}"
    );
    let text = json(&["text", s(&f)])["text"].as_str().unwrap().to_owned();
    assert!(["outside the clip", "in a layer", "by a rule"].iter().all(|t| !text.contains(t)), "{text}");

    // A membership rule still hides text when the catalog omits /OCProperties.
    doc.get_object_mut(catalog).unwrap().as_dict_mut().unwrap().remove(b"OCProperties");
    let no_oc = d.join("hidden-no-ocprops.pdf");
    doc.save(&no_oc).unwrap();
    let found_no_oc = json(&["hidden", s(&no_oc)]);
    let has_rule = found_no_oc["lines"].as_array().unwrap().iter().any(|l| l["text"] == "by a rule" && l["reason"] == "layer_off");
    assert!(has_rule, "{found_no_oc}");
}
