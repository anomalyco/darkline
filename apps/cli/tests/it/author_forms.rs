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
