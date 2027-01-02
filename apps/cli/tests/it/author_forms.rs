//! Authoring, filling, editing, deleting and flattening form fields end to end: what the commands
//! write, what `forms` reads back, what a render shows, and that an encrypted input stays
//! encrypted.

use crate::common::*;
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use std::path::{Path, PathBuf};

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// A two-page PDF with a line on each, and no form.
fn two_page(d: &Path) -> PathBuf {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font } });
    let c1 = doc.add_object(Stream::new(Dictionary::new(), b"BT /F1 14 Tf 72 720 Td (Authoring test) Tj ET".to_vec()));
    let c2 = doc.add_object(Stream::new(Dictionary::new(), b"BT /F1 14 Tf 72 720 Td (Second page) Tj ET".to_vec()));
    let (p1, p2) = (doc.new_object_id(), doc.new_object_id());
    doc.objects.insert(p1, Object::Dictionary(dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Contents" => c1, "Resources" => resources }));
    doc.objects.insert(p2, Object::Dictionary(dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Contents" => c2, "Resources" => resources }));
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 2, "Kids" => vec![p1.into(), p2.into()] }));
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let path = d.join("two.pdf");
    doc.save(&path).unwrap();
    path
}

/// Every kind of field on `f`: text, multiline, comb, an unchecked and a checked check box, a
/// three-button radio group (its last button on page 2), a combo, a multiple-choice list, a push
/// button and a signature field.
fn author_all(f: &Path) {
    let f = s(f);
    ok(&["form", "add", f, "--in-place", "-p", "1", "--name", "full", "--type", "text", "--box", "72,600,200,24", "--default", "Alice", "--label", "Full name", "--align", "center"]);
    ok(&["form", "add", f, "--in-place", "-p", "1", "--name", "bio", "--type", "multiline", "--box", "72,520,300,60", "--default", "A long line of text that should wrap inside the box neatly"]);
    ok(&["form", "add", f, "--in-place", "-p", "1", "--name", "code", "--type", "comb", "--box", "400,600,120,24", "--max-len", "6", "--default", "ABC123"]);
    ok(&["form", "add", f, "--in-place", "-p", "1", "--name", "agree", "--type", "checkbox", "--box", "72,480,18,18"]);
    ok(&["form", "add", f, "--in-place", "-p", "1", "--name", "done", "--type", "checkbox", "--box", "100,480,18,18", "--checked", "--check-style", "cross"]);
    ok(&[
        "form", "add", f, "--in-place", "--name", "colour", "--type", "radio",
        "--radio-option", "Red@1:72,440,18,18", "--radio-option", "Green@1:100,440,18,18", "--radio-option", "Blue@2:72,440,18,18",
        "--value", "Green",
    ]);
    ok(&["form", "add", f, "--in-place", "-p", "1", "--name", "size", "--type", "combo", "--box", "300,480,150,24", "--options", "Small,Medium,Large", "--default", "Medium"]);
    ok(&["form", "add", f, "--in-place", "-p", "1", "--name", "tags", "--type", "list", "--box", "300,380,150,60", "--options", "One,Two,Three,Four", "--multi"]);
    ok(&["form", "add", f, "--in-place", "-p", "1", "--name", "submit", "--type", "button", "--box", "472,560,80,24", "--caption", "Send"]);
    ok(&["form", "add", f, "--in-place", "-p", "1", "--name", "sign", "--type", "signature", "--box", "72,340,200,40"]);
}

fn field(j: &serde_json::Value, name: &str) -> serde_json::Value {
    j["fields"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap_or_else(|| panic!("no field {name}: {j}")).clone()
}

fn render(f: &Path, page: &str, out: &Path) {
    ok(&["render", s(f), "-p", page, "-o", s(out)]);
}

/// A document tool's call, its structured answer.
fn mcp_call(dir: &Path, tool: &str, args: serde_json::Value) -> serde_json::Value {
    let msg = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}});
    let o = run_stdin(&["mcp", "--root", s(dir)], format!("{msg}\n").as_bytes());
    let out = String::from_utf8(o.stdout).unwrap();
    let line = out.lines().find(|l| !l.trim().is_empty()).unwrap_or_else(|| panic!("no reply: {out}"));
    let v: serde_json::Value = serde_json::from_str(line).unwrap();
    assert_eq!(v["result"]["isError"], false, "{v}");
    v["result"]["structuredContent"].clone()
}

/// Every widget's own look, as the file holds it (its `/MK`, `/DA` and `/F`).
fn widget_looks(f: &Path) -> Vec<(u64, serde_json::Value)> {
    let j = json(&["annotations", s(f)]);
    let mut v: Vec<(u64, serde_json::Value)> = j["annotations"]
        .as_array()
        .unwrap()
        .iter()
        .filter(|a| a["subtype"] == "Widget")
        .map(|a| (a["page"].as_u64().unwrap(), a["raw"].clone()))
        .collect();
    v.sort_by_key(|(p, _)| *p);
    v
}

#[test]
fn fields_of_every_kind_are_listed_and_drawn() {
    let d = tmp("author-forms-all");
    let f = two_page(&d);
    let before = d.join("before.png");
    render(&f, "1", &before);
    author_all(&f);
    let j = json(&["forms", s(&f)]);
    assert_eq!(j["schema"], "reader.forms/1");
    assert_eq!(j["count"], 10);
    assert_eq!(j["need_appearances"], false, "{j}");
    assert_eq!(field(&j, "full")["type"], "text");
    assert_eq!(field(&j, "full")["value"], "Alice");
    assert_eq!(field(&j, "full")["label"], "Full name");
    assert_eq!(field(&j, "full")["align"], 1);
    assert_eq!(field(&j, "full")["widgets"][0]["rect"], serde_json::json!([72.0, 600.0, 272.0, 624.0]));
    assert_eq!(field(&j, "bio")["multiline"], true);
    assert_eq!(field(&j, "code")["comb"], true);
    assert_eq!(field(&j, "code")["max_len"], 6);
    assert_eq!(field(&j, "agree")["type"], "checkbox");
    assert_eq!(field(&j, "agree")["checked"], false);
    assert_eq!(field(&j, "done")["checked"], true);
    assert_eq!(field(&j, "colour")["type"], "radio");
    assert_eq!(field(&j, "colour")["options"], serde_json::json!(["Red", "Green", "Blue"]));
    assert_eq!(field(&j, "colour")["widgets"].as_array().unwrap().len(), 3);
    assert_eq!(field(&j, "colour")["widgets"][2]["page"], 2);
    assert_eq!(field(&j, "size")["type"], "combo");
    assert_eq!(field(&j, "size")["choices"][1], serde_json::json!({"export": "Medium", "display": "Medium"}));
    assert_eq!(field(&j, "tags")["type"], "list");
    assert_eq!(field(&j, "tags")["options"], serde_json::json!(["One", "Two", "Three", "Four"]));
    assert_eq!(field(&j, "submit")["type"], "button");
    assert_eq!(field(&j, "sign")["type"], "signature");
    // The field boxes and values are drawn, not left for a viewer to regenerate.
    let after = d.join("after.png");
    render(&f, "1", &after);
    assert_ne!(std::fs::read(&before).unwrap(), std::fs::read(&after).unwrap(), "the fields aren't drawn");
    let second = d.join("second.png");
    render(&f, "2", &second);
    assert!(std::fs::metadata(&second).unwrap().len() > 1000);
}

#[test]
fn filling_writes_values_and_appearances_read_back() {
    let d = tmp("author-forms-fill");
    let f = two_page(&d);
    author_all(&f);
    let before = d.join("before.png");
    render(&f, "1", &before);
    ok(&["form", "fill", s(&f), "--in-place", "--set", "full=Bob", "--set", "agree=true", "--set", "colour=Blue", "--set", "size=Large", "--set", "tags=Two"]);
    let j = json(&["forms", s(&f)]);
    assert_eq!(field(&j, "full")["value"], "Bob");
    assert_eq!(field(&j, "agree")["value"], "Yes");
    assert_eq!(field(&j, "done")["value"], "Yes");
    assert_eq!(field(&j, "colour")["value"], "Blue");
    assert_eq!(field(&j, "size")["value"], "Large");
    assert_eq!(field(&j, "tags")["value"], "Two");
    let after = d.join("after.png");
    render(&f, "1", &after);
    assert_ne!(std::fs::read(&before).unwrap(), std::fs::read(&after).unwrap(), "the filled values aren't drawn");
    // What printing draws is real text in the page, not only a form value.
    let printed = d.join("printed.pdf");
    ok(&["print", s(&f), "-o", s(&printed)]);
    let text = ok(&["text", s(&printed)]);
    assert!(text.contains("Bob") && text.contains("Large") && text.contains("Two"), "{text}");
}

#[test]
fn editing_renames_resizes_and_replaces_choices() {
    let d = tmp("author-forms-edit");
    let f = two_page(&d);
    author_all(&f);
    ok(&[
        "form", "edit", s(&f), "--in-place", "--name", "full", "--rename", "patient", "--label", "Patient", "--box", "100,610,180,20",
        "--bg", "#eeeeee", "--border", "none",
    ]);
    ok(&["form", "edit", s(&f), "--in-place", "--name", "size", "--options", "S,M,L"]);
    let j = json(&["forms", s(&f)]);
    assert!(j["fields"].as_array().unwrap().iter().all(|f| f["name"] != "full"), "{j}");
    let p = field(&j, "patient");
    assert_eq!(p["label"], "Patient");
    assert_eq!(p["widgets"][0]["rect"], serde_json::json!([100.0, 610.0, 280.0, 630.0]));
    assert_eq!(field(&j, "size")["options"], serde_json::json!(["S", "M", "L"]));
    assert_eq!(field(&j, "size")["choices"][0]["export"], "S");
}

#[test]
fn flatten_bakes_the_values_into_the_page() {
    let d = tmp("author-forms-flatten");
    let f = two_page(&d);
    let blank = d.join("blank.png");
    render(&f, "1", &blank);
    author_all(&f);
    ok(&["form", "fill", s(&f), "--in-place", "--set", "full=Bob", "--set", "colour=Blue"]);
    // The same fields with `agree` checked, to compare the flattened marks: an unchecked box must
    // bake its Off appearance, not its Yes one.
    let checked = d.join("checked.pdf");
    std::fs::copy(&f, &checked).unwrap();
    let rep = json(&["form", "flatten", s(&f), "--in-place"]);
    assert_eq!(rep["details"]["flattened"], 12);
    let j = json(&["forms", s(&f)]);
    assert_eq!(j["count"], 0, "{j}");
    assert!(j["fields"].as_array().unwrap().is_empty());
    let after = d.join("after.png");
    render(&f, "1", &after);
    assert!(std::fs::read(&blank).unwrap() != std::fs::read(&after).unwrap(), "the baked fields aren't drawn");
    let text = ok(&["text", s(&f)]);
    assert!(text.contains("Bob") && text.contains("Send"), "{text}");
    // Every page's widgets went, and the page that held the group's third button too.
    let anns = json(&["annotations", s(&f)]);
    assert!(anns["annotations"].as_array().unwrap().iter().all(|a| a["subtype"] != "Widget"), "{anns}");
    // Flattened unchecked vs checked: a check mark would make the two copies identical.
    ok(&["form", "fill", s(&checked), "--in-place", "--set", "agree=true"]);
    ok(&["form", "flatten", s(&checked), "--in-place"]);
    assert_eq!(run(&["diff", s(&f), s(&checked)]).status.code(), Some(1), "the unchecked box flattened as checked");
}

#[test]
fn deleting_fields_removes_them_and_their_widgets() {
    let d = tmp("author-forms-delete");
    let f = two_page(&d);
    author_all(&f);
    ok(&["form", "delete", s(&f), "--in-place", "--name", "bio", "--name", "submit", "--name", "colour"]);
    let j = json(&["forms", s(&f)]);
    assert_eq!(j["count"], 7, "{j}");
    for gone in ["bio", "submit", "colour"] {
        assert!(j["fields"].as_array().unwrap().iter().all(|f| f["name"] != gone), "{gone} is still there: {j}");
    }
    let anns = json(&["annotations", s(&f)]);
    assert!(anns["annotations"].as_array().unwrap().iter().all(|a| a["subtype"] != "Widget" || a["page"] != 2 || a["rect"][1] != 440.0), "{anns}");
}

#[test]
fn form_commands_keep_an_encrypted_input_encrypted() {
    let d = tmp("author-forms-encrypted");
    let f = two_page(&d);
    let (pw, own) = (password_file(&d, "pw"), password_file(&d, "own"));
    let enc = d.join("enc.pdf");
    ok(&["encrypt", s(&f), "--user-password-file", &pw, "--owner-password-file", &own, "--allow", "print", "-o", s(&enc)]);
    let allowed = |file: &Path| -> serde_json::Value {
        let info = json(&["info", s(file), "--password-file", &pw]);
        let sec = info["structure"]["security"].clone();
        assert_eq!(sec["method"], "AES-256", "{file:?}: {sec}");
        sec
    };
    allowed(&enc);
    ok(&["form", "add", s(&enc), "--in-place", "--password-file", &pw, "-p", "1", "--name", "t", "--type", "text", "--box", "72,600,200,24"]);
    let sec = allowed(&enc);
    assert_eq!(sec["permissions"]["print"], true);
    assert_eq!(sec["permissions"]["modify"], false, "{sec}");
    ok(&["form", "fill", s(&enc), "--in-place", "--password-file", &pw, "--set", "t=Bob"]);
    allowed(&enc);
    ok(&["form", "flatten", s(&enc), "--in-place", "--password-file", &pw]);
    let sec = allowed(&enc);
    assert_eq!(sec["permissions"]["print"], true);
    assert_eq!(sec["permissions"]["modify"], false, "{sec}");
    assert_eq!(json(&["forms", s(&enc), "--password-file", &pw])["count"], 0);
}

#[test]
fn mcp_forms_round_trip() {
    let d = tmp("author-forms-mcp");
    let f = two_page(&d);
    let at = |name: &str| d.join(name).to_str().unwrap().to_string();
    // One call a run: calls in one run land at once, and each here reads what the last wrote.
    let call = |args: serde_json::Value| -> serde_json::Value {
        let msg = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "forms", "arguments": args}});
        let o = run_stdin(&["mcp", "--root", s(&d)], format!("{msg}\n").as_bytes());
        let reply: serde_json::Value = serde_json::from_str(String::from_utf8(o.stdout).unwrap().lines().next().unwrap()).unwrap();
        assert_eq!(reply["result"]["isError"], false, "{reply}");
        reply["result"]["structuredContent"].clone()
    };
    let added = call(serde_json::json!({"op": "add", "file": s(&f), "output": at("a.pdf"), "field": {"name": "m1", "page": 1, "rect": [72, 600, 250, 624], "kind": "text", "value": "MC", "label": "M"}}));
    assert_eq!(added["added"], 1, "{added}");
    let listed = call(serde_json::json!({"op": "list", "file": at("a.pdf")}));
    assert_eq!(listed["fields"][0]["name"], "m1", "{listed}");
    let filled = call(serde_json::json!({"op": "fill", "file": at("a.pdf"), "output": at("b.pdf"), "values": {"m1": "Hi"}}));
    assert_eq!(filled["filled"], 1, "{filled}");
    assert_eq!(json(&["forms", &at("b.pdf")])["fields"][0]["value"], "Hi");
    call(serde_json::json!({"op": "edit", "file": at("b.pdf"), "output": at("c.pdf"), "name": "m1", "rename": "m2", "rect": [72, 580, 250, 604]}));
    assert_eq!(json(&["forms", &at("c.pdf")])["fields"][0]["name"], "m2");
    let flat = call(serde_json::json!({"op": "flatten", "file": at("c.pdf"), "output": at("d.pdf"), "pages": "1-2"}));
    assert_eq!(flat["flattened"], 1, "{flat}");
    assert_eq!(json(&["forms", &at("d.pdf")])["count"], 0);
    let deleted = call(serde_json::json!({"op": "delete", "file": at("a.pdf"), "output": at("e.pdf"), "names": ["m1"]}));
    assert_eq!(deleted["deleted"], 1, "{deleted}");
    assert_eq!(json(&["forms", &at("e.pdf")])["count"], 0);
    // A radio group needs no top-level page or rect: its buttons carry their own.
    let radio = call(serde_json::json!({"op": "add", "file": at("e.pdf"), "output": at("g.pdf"), "field": {
        "name": "r", "kind": "radio", "value": "B",
        "radio_options": [{"value": "A", "page": 1, "rect": [72, 400, 90, 418]}, {"value": "B", "page": 2, "rect": [72, 400, 90, 418]}]
    }}));
    assert_eq!(radio["added"], 1, "{radio}");
    let r = json(&["forms", &at("g.pdf")]);
    assert_eq!(r["fields"][0]["type"], "radio", "{r}");
    assert_eq!(r["fields"][0]["value"], "B", "{r}");
    assert_eq!(r["fields"][0]["widgets"].as_array().unwrap().len(), 2, "{r}");
}

/// A font-size edit changes the text size on every widget, including one `form add-widget` made,
/// and leaves the frame (`--bg`, `--border none`) each widget already had. Each appearance is
/// redrawn too: flattened, the text reads at the new size on both pages.
#[test]
fn font_size_edit_keeps_the_frame_on_every_widget() {
    let d = tmp("author-forms-font-size-edit");
    let f = two_page(&d);
    ok(&["form", "add", s(&f), "--in-place", "-p", "1", "--name", "f", "--type", "text", "--box", "72,600,200,24", "--bg", "0.9,0.9,0.9", "--border", "none", "--font-size", "8", "--default", "Hello"]);
    let widget = json(&["form", "add-widget", s(&f), "--in-place", "--name", "f", "-p", "2", "--box", "72,300,200,24"]);
    let added = widget["details"]["widget"].as_str().unwrap().to_string();
    // The id it answered is the object the saved file has.
    assert!(json(&["annotations", s(&f)])["annotations"].as_array().unwrap().iter().any(|a| a["id"] == added.as_str()), "{widget}");
    ok(&["form", "edit", s(&f), "--in-place", "--name", "f", "--font-size", "20"]);
    let looks = widget_looks(&f);
    assert_eq!(looks.len(), 2, "{looks:?}");
    for (page, raw) in &looks {
        assert_eq!(raw["MK"]["BG"], serde_json::json!([0.9, 0.9, 0.9]), "page {page}: {raw}");
        assert_eq!(raw["MK"]["BC"], serde_json::json!([]), "page {page} gained a border: {raw}");
        assert!(raw["DA"].as_str().unwrap().contains("20.00 Tf"), "page {page}: {raw}");
    }
    // The appearances were redrawn at 20 pt, on both pages.
    ok(&["form", "flatten", s(&f), "--in-place"]);
    for page in ["1", "2"] {
        let chars = json(&["chars", s(&f), "-p", page]);
        let sizes: Vec<f64> = chars["chars"].as_array().unwrap().iter().filter_map(|c| c["size"].as_f64()).collect();
        assert!(sizes.iter().filter(|s| (**s - 20.0).abs() < 0.01).count() >= 5, "page {page} isn't at 20 pt: {chars}");
        assert!(!sizes.iter().any(|s| (*s - 8.0).abs() < 0.01), "page {page} still has 8 pt text: {chars}");
    }
}

/// `--hidden` sets the widget's /F hidden bit and `--no-export` the field's /Ff no-export bit;
/// an edit clears both, and `form add-widget --hidden` hides only the widget it adds.
#[test]
fn hidden_and_no_export_flags_round_trip() {
    let d = tmp("author-forms-hidden-no-export");
    let f = two_page(&d);
    ok(&["form", "add", s(&f), "--in-place", "-p", "1", "--name", "f", "--type", "text", "--box", "72,600,200,24", "--hidden", "--no-export"]);
    let j = json(&["forms", s(&f)]);
    assert_eq!(field(&j, "f")["no_export"], true, "{j}");
    let w = json(&["annotations", s(&f)]);
    let first = w["annotations"].as_array().unwrap().iter().find(|a| a["subtype"] == "Widget").unwrap();
    assert_eq!(first["flags"], serde_json::json!(["hidden"]), "{first}");
    // An edit clears them cleanly.
    ok(&["form", "edit", s(&f), "--in-place", "--name", "f", "--hidden", "false", "--no-export", "false"]);
    let j = json(&["forms", s(&f)]);
    assert!(field(&j, "f")["no_export"].is_null(), "{j}");
    let w = json(&["annotations", s(&f)]);
    let first = w["annotations"].as_array().unwrap().iter().find(|a| a["subtype"] == "Widget").unwrap();
    assert_eq!(first["flags"], serde_json::json!(["print"]), "{first}");
    // One added widget hides alone.
    let widget = json(&["form", "add-widget", s(&f), "--in-place", "--name", "f", "-p", "2", "--box", "72,300,200,24", "--hidden"]);
    let added = widget["details"]["widget"].as_str().unwrap().to_string();
    let w = json(&["annotations", s(&f)]);
    let widgets: Vec<&serde_json::Value> = w["annotations"].as_array().unwrap().iter().filter(|a| a["subtype"] == "Widget").collect();
    assert_eq!(widgets.len(), 2, "{w}");
    let hidden = widgets.iter().find(|a| a["id"] == added.as_str()).unwrap();
    let shown = widgets.iter().find(|a| a["id"] != added.as_str()).unwrap();
    assert_eq!(hidden["flags"], serde_json::json!(["hidden"]), "{hidden}");
    assert_eq!(shown["flags"], serde_json::json!(["print"]), "{shown}");
}

/// The MCP `forms` tool: a `look` with only `font_size` keeps every widget's `/MK`, sets the size
/// on all of them, and `hidden`/`no_export` read back as the CLI's.
#[test]
fn mcp_forms_edit_keeps_the_frame_and_sets_flags() {
    let d = tmp("author-forms-mcp-look");
    let f = two_page(&d);
    let at = |name: &str| d.join(name).to_str().unwrap().to_string();
    let added = mcp_call(&d, "forms", serde_json::json!({
        "op": "add", "file": s(&f), "output": at("a.pdf"),
        "field": {"name": "f", "page": 1, "rect": [72, 600, 272, 624], "kind": "text", "value": "Hello",
                  "look": {"background": [0.9, 0.9, 0.9], "border_color": null, "font_size": 8}}
    }));
    assert_eq!(added["added"], 1, "{added}");
    let widget = mcp_call(&d, "forms", serde_json::json!({"op": "add_widget", "file": at("a.pdf"), "output": at("b.pdf"), "name": "f", "page": 2, "rect": [72, 300, 272, 324]}));
    assert!(widget["widget"].as_str().is_some(), "{widget}");
    let edited = mcp_call(&d, "forms", serde_json::json!({"op": "edit", "file": at("b.pdf"), "output": at("c.pdf"), "name": "f", "look": {"font_size": 20}}));
    assert_eq!(edited["edited"], 1, "{edited}");
    let looks = widget_looks(&d.join("c.pdf"));
    assert_eq!(looks.len(), 2, "{looks:?}");
    for (page, raw) in &looks {
        assert_eq!(raw["MK"]["BG"], serde_json::json!([0.9, 0.9, 0.9]), "page {page}: {raw}");
        assert_eq!(raw["MK"]["BC"], serde_json::json!([]), "page {page}: {raw}");
        assert!(raw["DA"].as_str().unwrap().contains("20.00 Tf"), "page {page}: {raw}");
    }
    // hidden and no_export through the tool, and an edit that clears them.
    let hidden = mcp_call(&d, "forms", serde_json::json!({"op": "add", "file": at("c.pdf"), "output": at("d.pdf"),
        "field": {"name": "h", "page": 1, "rect": [72, 500, 272, 524], "kind": "text", "hidden": true, "no_export": true}}));
    assert_eq!(hidden["field"]["no_export"], true, "{hidden}");
    assert_eq!(hidden["field"]["widgets"][0]["hidden"], true, "{hidden}");
    let cleared = mcp_call(&d, "forms", serde_json::json!({"op": "edit", "file": at("d.pdf"), "output": at("e.pdf"), "name": "h", "hidden": false, "no_export": false}));
    assert!(cleared["field"]["no_export"].is_null(), "{cleared}");
    assert!(cleared["field"]["widgets"][0].get("hidden").is_none(), "{cleared}");
    let w = json(&["annotations", &at("e.pdf")]);
    let h = w["annotations"].as_array().unwrap().iter().find(|a| a["subtype"] == "Widget" && a["field"] == "h").unwrap();
    assert_eq!(h["flags"], serde_json::json!(["print"]), "{h}");
}

/// `forms -p/--pages/--page` keeps the fields with a widget on the chosen pages, and only those
/// pages' widgets, in plain and JSON output.
#[test]
fn forms_page_filter() {
    let d = tmp("author-forms-pages");
    let f = two_page(&d);
    ok(&["form", "add", s(&f), "--in-place", "-p", "1", "--name", "one", "--type", "text", "--box", "72,600,200,24"]);
    ok(&["form", "add", s(&f), "--in-place", "-p", "2", "--name", "two", "--type", "text", "--box", "72,600,200,24"]);
    for args in [vec!["forms", "-p", "2", s(&f)], vec!["forms", "--page", "2", s(&f)], vec!["forms", "--pages", "2", s(&f)]] {
        let j = json(&args);
        assert_eq!(j["count"], 1, "{args:?}: {j}");
        assert_eq!(j["fields"][0]["name"], "two", "{args:?}: {j}");
        assert_eq!(j["fields"][0]["widgets"][0]["page"], 2, "{args:?}: {j}");
    }
    let plain = ok(&["forms", "-p", "1", s(&f)]);
    assert!(plain.contains("one") && !plain.contains("two ("), "{plain}");
    assert_eq!(json(&["forms", "--pages", "1-2", s(&f)])["count"], 2);
}

// ---- Pictures on push buttons (G34) ----

/// Write a solid 4 × 4 PNG.
fn solid_png(path: &Path, r: u8, g: u8, b: u8) {
    let mut out = std::fs::File::create(path).unwrap();
    let mut enc = png::Encoder::new(&mut out, 4, 4);
    enc.set_color(png::ColorType::Rgb);
    enc.set_depth(png::BitDepth::Eight);
    let mut w = enc.write_header().unwrap();
    w.write_image_data(&[r, g, b].repeat(16)).unwrap();
}

/// Pixels inside a page-pixel box of a rendered PNG that aren't white.
fn non_white(path: &Path, r: [u32; 4]) -> usize {
    let dec = png::Decoder::new(std::io::BufReader::new(std::fs::File::open(path).unwrap()));
    let mut reader = dec.read_info().unwrap();
    let mut buf = vec![0; reader.output_buffer_size().unwrap()];
    let info = reader.next_frame(&mut buf).unwrap();
    let channels = match info.color_type {
        png::ColorType::Rgb => 3,
        png::ColorType::Rgba => 4,
        _ => 1,
    };
    let width = info.width as usize;
    let mut n = 0;
    for y in r[1]..r[3] {
        for x in r[0]..r[2] {
            let i = (y as usize * width + x as usize) * channels;
            if (channels >= 3 && (buf[i] < 240 || buf[i + 1] < 240 || buf[i + 2] < 240)) || (channels == 1 && buf[i] < 240) {
                n += 1;
            }
        }
    }
    n
}

/// `pic`'s widget carries `/MK /I` (an indirect reference), `/TP 1` and an `/AP /N`.
fn check_picture(path: &Path) {
    let bytes = std::fs::read(path).unwrap();
    let doc = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(bytes)), None, None).unwrap();
    let field = reader_ops::edit::forms::fields(&doc).into_iter().find(|f| f.name == "pic").expect("no field pic");
    let wd = doc.get_dict(field.widgets[0].annot).expect("widget");
    let mk = doc.dget(&wd, b"MK").and_then(|m| m.as_dict().cloned()).expect("no /MK");
    assert!(matches!(mk.get(b"I"), Some(reader_ops::pdf::Obj::Ref(_))), "/MK /I isn't an indirect reference");
    assert_eq!(doc.resolve(mk.get(b"TP").expect("no /MK /TP")).as_f64(), Some(1.0), "/MK /TP isn't 1");
    assert!(doc.dget(&wd, b"AP").and_then(|a| a.as_dict().and_then(|ad| doc.dget(ad, b"N"))).is_some(), "no /AP /N");
}


/// `form add --image` starts a picture button hidden, `form edit --image` replaces its picture and
/// shows it, and both keep its icon and appearance.
#[test]
fn a_picture_button_takes_artwork_edits_and_shows() {
    let d = tmp("author-forms-picture");
    let f = two_page(&d);
    let icon = d.join("icon.png");
    solid_png(&icon, 255, 0, 0);
    ok(&["form", "add", s(&f), "--in-place", "-p", "1", "--name", "pic", "--type", "button", "--box", "72,600,80,40", "--image", s(&icon), "--hidden"]);
    let hidden = d.join("hidden.png");
    render(&f, "1", &hidden);
    assert_eq!(non_white(&hidden, [144, 1200, 304, 1280]), 0, "a hidden picture button is drawn");
    check_picture(&f);

    let art = d.join("art.svg");
    std::fs::write(&art, br##"<svg xmlns="http://www.w3.org/2000/svg" width="8" height="8"><rect width="8" height="8" fill="#00ff00"/></svg>"##).unwrap();
    ok(&["form", "edit", s(&f), "--in-place", "--name", "pic", "--image", s(&art), "--hidden", "false"]);
    let shown = d.join("shown.png");
    render(&f, "1", &shown);
    assert!(non_white(&shown, [144, 1200, 304, 1280]) > 100, "the picture isn't drawn");
    check_picture(&f);

    // Clearing the picture leaves the button without one.
    ok(&["form", "edit", s(&f), "--in-place", "--name", "pic", "--clear-image"]);
    let bytes = std::fs::read(&f).unwrap();
    let doc = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(bytes)), None, None).unwrap();
    let field = reader_ops::edit::forms::fields(&doc).into_iter().find(|x| x.name == "pic").unwrap();
    let wd = doc.get_dict(field.widgets[0].annot).unwrap();
    let mk = doc.dget(&wd, b"MK").and_then(|m| m.as_dict().cloned()).unwrap_or_default();
    assert!(mk.get(b"I").is_none(), "a cleared button still has /MK /I");
}

/// MCP `forms` add puts a hidden picture on a button and edit shows it; `image: null` clears it.
#[test]
fn mcp_pictures_a_push_button() {
    let d = tmp("author-forms-picture-mcp");
    let f = two_page(&d);
    let icon = d.join("icon.png");
    solid_png(&icon, 255, 0, 0);
    let added = d.join("added.pdf");
    mcp_call(
        &d,
        "forms",
        serde_json::json!({"file": s(&f), "output": s(&added), "op": "add", "field": {"name": "pic", "page": 1, "rect": [72, 600, 152, 640], "kind": "button", "image": s(&icon), "hidden": true}}),
    );
    let hidden = d.join("mcp-hidden.png");
    render(&added, "1", &hidden);
    assert_eq!(non_white(&hidden, [144, 1200, 304, 1280]), 0, "a hidden picture button is drawn");
    check_picture(&added);

    let shown = d.join("shown.pdf");
    mcp_call(&d, "forms", serde_json::json!({"file": s(&added), "output": s(&shown), "op": "edit", "name": "pic", "hidden": false}));
    let drawn = d.join("mcp-shown.png");
    render(&shown, "1", &drawn);
    assert!(non_white(&drawn, [144, 1200, 304, 1280]) > 100, "the picture isn't drawn");
    check_picture(&shown);

    let cleared = d.join("cleared.pdf");
    mcp_call(&d, "forms", serde_json::json!({"file": s(&shown), "output": s(&cleared), "op": "edit", "name": "pic", "image": null}));
    let bytes = std::fs::read(&cleared).unwrap();
    let doc = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(bytes)), None, None).unwrap();
    let field = reader_ops::edit::forms::fields(&doc).into_iter().find(|x| x.name == "pic").unwrap();
    let wd = doc.get_dict(field.widgets[0].annot).unwrap();
    let mk = doc.dget(&wd, b"MK").and_then(|m| m.as_dict().cloned()).unwrap_or_default();
    assert!(mk.get(b"I").is_none(), "image: null left /MK /I");
}

/// A form drawn with no fields: `form detect` lists its blanks by their labels, makes them fields
/// that fill, keeps the printed box around a tick, and finds nothing more once they're there. A box
/// is named by the word before it where its row's words come first, a table's by the cell before, a line
/// by the words under it when none are over it.
#[test]
fn a_flat_forms_blanks_become_fields() {
    let d = tmp("author-forms-detect");
    let flat = two_page(&d);
    let mut doc = Document::load(&flat).unwrap();
    let page = doc.get_pages()[&1];
    let drawn = b"BT /F1 11 Tf 72 700 Td (Surname:) Tj 0 -40 Td (Phone: ______________) Tj ET \
        130 694 200 18 re S 72 620 10 10 re S BT /F1 11 Tf 88 621 Td (I agree) Tj ET 72 560 m 540 560 l S \
        BT /F1 11 Tf 72 521 Td (Yes) Tj 44 0 Td (No) Tj ET 96 520 10 10 re S 134 520 10 10 re S \
        72 470 128 20 re 200 470 200 20 re 72 450 128 20 re 200 450 200 20 re S BT /F1 11 Tf 76 476 Td (Mobile) Tj 0 -20 Td (Email) Tj ET \
        72 400 m 250 400 l S BT /F1 11 Tf 72 388 Td (Signature) Tj ET".to_vec();
    doc.change_page_content(page, drawn).unwrap();
    doc.save(&flat).unwrap();

    let found = json(&["form", "detect", s(&flat)]);
    let names: Vec<(&str, &str)> = found["blanks"].as_array().unwrap().iter().map(|b| (b["kind"].as_str().unwrap(), b["name"].as_str().unwrap())).collect();
    assert_eq!(names, [("text", "Surname"), ("text", "Phone"), ("checkbox", "I agree"), ("checkbox", "Yes"), ("checkbox", "No"), ("text", "Mobile"), ("text", "Email"), ("text", "Signature")], "{found}");

    let (form, filled) = (d.join("form.pdf"), d.join("filled.pdf"));
    ok(&["form", "detect", s(&flat), "--skip", "2", "-o", s(&form)]);
    assert_eq!(json(&["form", "detect", s(&form)])["count"], 1, "only the one left out");
    ok(&["form", "fill", s(&form), "--set", "Surname=Okafor", "--set", "I agree=true", "-o", s(&filled)]);
    let fields = json(&["forms", s(&filled)]);
    assert_eq!(fields["fields"][0]["value"], "Okafor");
    assert_eq!(fields["fields"][1]["checked"], true);
    // The form as printed: a field paints nothing of its own until it's filled.
    let same = json(&["diff", s(&flat), s(&form), "--schema", "1"]);
    assert_eq!(same["identical"], true, "{same}");

    // On a page stored sideways, what's typed reads as the page does.
    let page = doc.get_pages()[&1];
    doc.get_object_mut(page).unwrap().as_dict_mut().unwrap().set("Rotate", 90);
    doc.change_page_content(page, b"0 1 -1 0 612 0 cm BT /F1 11 Tf 72 500 Td (Surname:) Tj ET 130 494 200 18 re S".to_vec()).unwrap();
    let (turned, form, filled) = (d.join("turned.pdf"), d.join("turned-form.pdf"), d.join("turned-filled.pdf"));
    doc.save(&turned).unwrap();
    ok(&["form", "detect", s(&turned), "-o", s(&form)]);
    ok(&["form", "fill", s(&form), "--set", "Surname=Okafor", "-o", s(&filled)]);
    let wd = Document::load(&filled).unwrap();
    let mk = wd.objects.values().filter_map(|o| o.as_dict().ok()).find_map(|o| o.get(b"MK").ok()).unwrap().as_dict().unwrap();
    assert_eq!(mk.get(b"R").unwrap().as_i64().unwrap(), 90);
}

/// A one-page flat PDF of `content` with an optional `/CropBox`, written by the test.
fn flat_pdf(d: &Path, name: &str, content: &[u8], crop: Option<[i64; 4]>) -> PathBuf {
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font } });
    let c = doc.add_object(Stream::new(Dictionary::new(), content.to_vec()));
    let p = doc.new_object_id();
    let mut page = dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Contents" => c, "Resources" => resources };
    if let Some([x0, y0, x1, y1]) = crop {
        page.set("CropBox", Object::Array(vec![x0.into(), y0.into(), x1.into(), y1.into()]));
    }
    doc.objects.insert(p, Object::Dictionary(page));
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![p.into()] }));
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    let path = d.join(name);
    doc.save(&path).unwrap();
    path
}

fn mcp_result(dir: &Path, tool: &str, args: serde_json::Value) -> serde_json::Value {
    let msg = serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": tool, "arguments": args}});
    let o = run_stdin(&["mcp", "--root", s(dir)], format!("{msg}\n").as_bytes());
    let out = String::from_utf8(o.stdout).unwrap();
    let line = out.lines().find(|l| !l.trim().is_empty()).unwrap_or_else(|| panic!("no reply: {out}"));
    serde_json::from_str(line).unwrap()
}

/// A flat form on a page with a `/CropBox` is detected and filled in the displayed page's
/// coordinates, not shifted by the crop box origin.
#[test]
fn form_detect_handles_crop_box_origin() {
    let d = tmp("author-forms-detect-crop");
    let flat = flat_pdf(&d, "cropped.pdf", b"BT /F1 11 Tf 72 690 Td (Surname:) Tj ET 130 684 200 18 re S", Some([50, 60, 550, 750]));
    let found = json(&["form", "detect", s(&flat)]);
    assert_eq!(found["count"], 1, "{found}");
    let blank = &found["blanks"][0];
    assert_eq!(blank["name"], "Surname", "{found}");
    assert_eq!(blank["kind"], "text", "{found}");
    let rect: Vec<f64> = blank["rect"].as_array().unwrap().iter().map(|v| v.as_f64().unwrap()).collect();
    let want = [81.0, 49.0, 279.0, 65.0];
    for (i, (got, expected)) in rect.iter().zip(want).enumerate() {
        assert!((*got - expected).abs() <= 2.0, "rect[{i}] = {got}, expected ~{expected}: {found}");
    }
    let (form, filled) = (d.join("form.pdf"), d.join("filled.pdf"));
    ok(&["form", "detect", s(&flat), "-o", s(&form)]);
    let same = json(&["diff", s(&flat), s(&form), "--schema", "1"]);
    assert_eq!(same["identical"], true, "{same}");
    ok(&["form", "fill", s(&form), "--set", "Surname=Okafor", "-o", s(&filled)]);
    let (before, after) = (d.join("before.png"), d.join("after.png"));
    render(&flat, "1", &before);
    render(&filled, "1", &after);
    let inside = [170, 104, 550, 124];
    let (was, now) = (non_white(&before, inside), non_white(&after, inside));
    assert!(now > was + 20, "the filled text isn't drawn inside the box: before {was}, after {now}");
    let shifted = [260, 216, 660, 252];
    assert_eq!(non_white(&after, shifted), non_white(&before, shifted), "the field was shifted by the crop origin");
}

/// `form add --bg none --border none` and `form edit --bg none --border none` write explicit
/// transparent `/MK /BG []` and `/MK /BC []`, keep an unchecked box invisible, and let the printed
/// background show through when filled.
#[test]
fn transparent_check_boxes_keep_the_printed_background() {
    let d = tmp("author-forms-transparent");
    let flat = flat_pdf(&d, "blue.pdf", b"0 0 1 rg 60 110 100 50 re f", None);
    let added = d.join("added.pdf");
    ok(&["form", "add", s(&flat), "-o", s(&added), "-p", "1", "--name", "cb", "--type", "checkbox", "--box", "72,640,30,30", "--bg", "none", "--border", "none"]);
    let looks = widget_looks(&added);
    assert_eq!(looks.len(), 1, "{looks:?}");
    assert_eq!(looks[0].1["MK"]["BG"], serde_json::json!([]), "{:?}", looks[0]);
    assert_eq!(looks[0].1["MK"]["BC"], serde_json::json!([]), "{:?}", looks[0]);
    let same = json(&["diff", s(&flat), s(&added), "--schema", "1"]);
    assert_eq!(same["identical"], true, "an unchecked transparent box paints something: {same}");
    let interior = [152, 1288, 196, 1332];
    let total = ((interior[2] - interior[0]) * (interior[3] - interior[1])) as usize;
    let unchecked = d.join("unchecked.png");
    render(&added, "1", &unchecked);
    let ink = non_white(&unchecked, interior);
    assert!(ink > total * 8 / 10, "the unchecked box painted over the blue background: {ink}/{total}");
    let checked = d.join("checked.pdf");
    ok(&["form", "fill", s(&added), "--set", "cb=true", "-o", s(&checked)]);
    let checked_png = d.join("checked.png");
    render(&checked, "1", &checked_png);
    let ink = non_white(&checked_png, interior);
    assert!(ink > total / 2, "the checked box painted a white background: {ink}/{total}");

    // Editing a styled check box to no background and no border clears its frame too.
    let styled = d.join("styled.pdf");
    ok(&["form", "add", s(&flat), "-o", s(&styled), "-p", "1", "--name", "cb", "--type", "checkbox", "--box", "72,640,30,30"]);
    let edited = d.join("edited.pdf");
    ok(&["form", "edit", s(&styled), "-o", s(&edited), "--name", "cb", "--bg", "none", "--border", "none", "--border-width", "0"]);
    let looks = widget_looks(&edited);
    assert_eq!(looks.len(), 1, "{looks:?}");
    assert_eq!(looks[0].1["MK"]["BG"], serde_json::json!([]), "{:?}", looks[0]);
    assert_eq!(looks[0].1["MK"]["BC"], serde_json::json!([]), "{:?}", looks[0]);
    assert_eq!(looks[0].1["BS"]["W"].as_f64(), Some(0.0), "{:?}", looks[0]);
    let same = json(&["diff", s(&flat), s(&edited), "--schema", "1"]);
    assert_eq!(same["identical"], true, "an edited transparent box paints something: {same}");
    let edited_png = d.join("edited.png");
    render(&edited, "1", &edited_png);
    let ink = non_white(&edited_png, interior);
    assert!(ink > total * 8 / 10, "the edited box painted over the blue background: {ink}/{total}");
}

/// CLI `form detect` refuses `--skip` across several files, lists file headers for several files,
/// and refuses `--skip` or `--dry-run` without a destination to write.
#[test]
fn form_detect_cli_edge_cases() {
    let d = tmp("author-forms-detect-edges");
    let one = flat_pdf(&d, "one.pdf", b"BT /F1 11 Tf 72 700 Td (Alpha:) Tj ET 130 694 200 18 re S", None);
    let two = flat_pdf(&d, "two.pdf", b"BT /F1 11 Tf 72 700 Td (Bravo:) Tj ET 130 694 200 18 re S", None);
    let plain = ok(&["form", "detect", s(&one), s(&two)]);
    assert!(plain.contains(s(&one)) && plain.contains(s(&two)), "missing filename headers: {plain}");
    assert!(plain.contains("Alpha") && plain.contains("Bravo"), "missing blanks: {plain}");
    assert!(plain.find(s(&one)).unwrap() < plain.find("Alpha").unwrap() && plain.find(s(&two)).unwrap() < plain.find("Bravo").unwrap(), "headers don't precede their blanks: {plain}");

    let failed = run(&["form", "detect", s(&one), s(&two), "--skip", "1", "--in-place"]);
    assert!(!failed.status.success(), "skip across files was accepted");
    assert!(String::from_utf8_lossy(&failed.stderr).to_lowercase().contains("skip"), "{}", String::from_utf8_lossy(&failed.stderr));
    assert_eq!(json(&["forms", s(&one)])["count"], 0, "a file was modified");
    assert_eq!(json(&["forms", s(&two)])["count"], 0, "a file was modified");
    for args in [vec!["form", "detect", s(&one), "--skip", "1"], vec!["form", "detect", s(&one), "--dry-run"]] {
        let f = run(&args);
        assert!(!f.status.success(), "{args:?} was accepted");
        assert!(!String::from_utf8_lossy(&f.stderr).trim().is_empty(), "{args:?}: no error message");
    }
}

/// MCP `forms` `detect` lists blanks without changing the file, rejects `skip` without `apply`,
/// and applies all but the skipped blanks.
#[test]
fn mcp_forms_detect_lists_applies_and_skips() {
    let d = tmp("author-forms-mcp-detect");
    let flat = flat_pdf(&d, "flat.pdf", b"BT /F1 11 Tf 72 700 Td (Alpha:) Tj ET 130 694 200 18 re S BT /F1 11 Tf 72 640 Td (Bravo:) Tj ET 130 634 200 18 re S", None);
    let listed = mcp_call(&d, "forms", serde_json::json!({"file": s(&flat), "op": "detect"}));
    assert_eq!(listed["count"], 2, "{listed}");
    let blanks = listed["blanks"].as_array().unwrap();
    assert_eq!(blanks.len(), 2, "{listed}");
    assert_eq!(blanks[0]["index"], 1);
    assert_eq!(blanks[0]["page"], 1);
    assert_eq!(blanks[0]["kind"], "text");
    assert_eq!(blanks[0]["name"], "Alpha");
    assert_eq!(blanks[0]["label"], "Alpha");
    assert_eq!(blanks[0]["rect"].as_array().unwrap().len(), 4);
    assert_eq!(blanks[1]["index"], 2);
    assert_eq!(blanks[1]["name"], "Bravo");
    assert_eq!(json(&["forms", s(&flat)])["count"], 0, "detect added fields without apply");

    let reply = mcp_result(&d, "forms", serde_json::json!({"file": s(&flat), "op": "detect", "skip": [1]}));
    assert_eq!(reply["result"]["isError"], true, "{reply}");
    assert!(reply["result"]["content"][0]["text"].as_str().is_some_and(|t| t.to_lowercase().contains("skip")), "{reply}");

    let out = d.join("applied.pdf");
    let applied = mcp_call(&d, "forms", serde_json::json!({"file": s(&flat), "output": s(&out), "op": "detect", "apply": true, "skip": [2]}));
    assert_eq!(applied["added"], 1, "{applied}");
    assert_eq!(applied["names"], serde_json::json!(["Alpha"]), "{applied}");
    let left = mcp_call(&d, "forms", serde_json::json!({"file": s(&out), "op": "detect"}));
    assert_eq!(left["count"], 1, "{left}");
    assert_eq!(left["blanks"][0]["name"], "Bravo", "{left}");
}

/// Existing widgets only suppress a blank when they are visible, comparable in size and
/// overlapping it: hidden, 1 pt and full-page background widgets leave the blank detectable.
#[test]
fn blanks_ignore_hidden_tiny_and_background_widgets() {
    let d = tmp("author-forms-overlap-guard");
    let base = flat_pdf(&d, "base.pdf", b"BT /F1 11 Tf 72 700 Td (Surname:) Tj ET 130 684 200 18 re S", None);
    for (name, args) in [
        ("hidden", vec!["--name", "hidden", "--type", "text", "--box", "130,90,200,18", "--hidden"]),
        ("tiny", vec!["--name", "tiny", "--type", "text", "--box", "200,95,1,1"]),
        ("background", vec!["--name", "background", "--type", "text", "--box", "0,0,612,792"]),
    ] {
        let variant = d.join(format!("{name}.pdf"));
        std::fs::copy(&base, &variant).unwrap();
        let mut command = vec!["form", "add", s(&variant), "--in-place", "-p", "1"];
        command.extend(args);
        ok(&command);
        let found = json(&["form", "detect", s(&variant)]);
        assert_eq!(found["count"], 1, "{name} widget suppressed the blank: {found}");
        assert_eq!(found["blanks"][0]["name"], "Surname", "{name}: {found}");
    }

    let matching = d.join("matching.pdf");
    std::fs::copy(&base, &matching).unwrap();
    ok(&["form", "add", s(&matching), "--in-place", "-p", "1", "--name", "real", "--type", "text", "--box", "130,90,200,18"]);
    let after = json(&["form", "detect", s(&matching)]);
    assert_eq!(after["count"], 0, "a matching visible widget must suppress the blank: {after}");
}
