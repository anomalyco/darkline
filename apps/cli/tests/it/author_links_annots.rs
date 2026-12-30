//! Links and markup annotations end to end: adding, changing and deleting them through the CLI
//! and the MCP `annotations` tool, the JSON they write, the appearance they carry, the flags an
//! edit keeps, and the encryption a write keeps.

use crate::common::*;
use serde_json::Value;
use std::path::Path;

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn links(file: &Path) -> Value {
    json(&["links", s(file), "--no-text"])
}

fn ann(file: &Path) -> Value {
    json(&["annotations", s(file), "--no-raw"])
}

/// A link's id, found by its kind (and uri, when it has one).
fn link_id(v: &Value, kind: &str, uri: Option<&str>) -> String {
    v["links"]
        .as_array()
        .unwrap()
        .iter()
        .find(|l| l["kind"] == kind && uri.is_none_or(|u| l["uri"] == u))
        .and_then(|l| l["id"].as_str())
        .unwrap_or_else(|| panic!("no {kind} link in {v}"))
        .to_string()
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

#[test]
fn links_are_added_changed_and_deleted() {
    let d = tmp("author-links");
    let f0 = fixture(&d);
    let (mut at, mut n) = (f0, 0);
    let mut next = |name: &str| {
        n += 1;
        d.join(format!("{name}-{n}.pdf"))
    };
    for (args, out) in [
        (vec!["--uri", "https://example.com/a"], next("uri")),
        (vec!["--goto-page", "2", "--top", "50"], next("goto")),
        (vec!["--dest", "chapter-one"], next("named")),
        (vec!["--named", "NextPage"], next("action")),
    ] {
        let mut a = vec!["link", "add", s(&at), "-p", "1", "--box", "70,20,150,20", "-o", s(&out)];
        a.extend(args);
        let rep = json(&a);
        assert_eq!(rep["details"]["page"], 1, "{rep}");
        at = out;
    }
    let list = links(&at);
    assert_eq!(list["count"], 6, "{list}");
    let uri = link_id(&list, "uri", Some("https://example.com/a"));
    let next_page = link_id(&list, "named", None);
    // The named destination is written as /Dest (name): the annotation's raw dictionary says so.
    let raw = json(&["annotations", s(&at), "--type", "Link"]);
    assert!(raw["annotations"].as_array().unwrap().iter().any(|a| a["raw"]["Dest"] == "chapter-one"), "{raw}");
    // Change the URI link's area and URI.
    let edited = d.join("edited.pdf");
    ok(&["link", "edit", s(&at), "-p", "1", "--id", &uri, "--box", "80,25,100,20", "--uri", "https://example.com/b", "-o", s(&edited)]);
    let list = links(&edited);
    let l = list["links"].as_array().unwrap().iter().find(|l| l["id"] == uri.as_str()).unwrap();
    assert_eq!(l["rect"], serde_json::json!([80.0, 25.0, 180.0, 45.0]), "{l}");
    assert_eq!(l["uri"], "https://example.com/b", "{l}");
    // Delete the named action: one link fewer.
    let deleted = d.join("deleted.pdf");
    ok(&["link", "delete", s(&edited), "-p", "1", "--id", &next_page, "-o", s(&deleted)]);
    assert_eq!(links(&deleted)["count"], 5);
}

#[test]
fn annotations_of_every_kind_are_added_changed_and_removed() {
    let d = tmp("author-annots");
    let f0 = fixture(&d);
    let mut at = f0.clone();
    let adds: &[&[&str]] = &[
        &["--type", "note", "--at", "300,100", "--text", "A note", "--author", "Ada"],
        &["--type", "highlight", "--box", "72,700,150,14"],
        &["--type", "underline", "--box", "72,680,150,14"],
        &["--type", "strike", "--box", "72,660,150,14"],
        &["--type", "squiggly", "--box", "72,640,150,14"],
        &["--type", "freetext", "--box", "300,300,180,80", "--text", "Boxed text", "--size", "10", "--fill", "#ffffcc", "--border-color", "#cc0000", "--align", "center"],
        &["--type", "ink", "--points", "120,200;160,240;200,200"],
        &["--type", "square", "--box", "300,150,100,60", "--fill", "#ffee88", "--dash", "3,2"],
        &["--type", "circle", "--box", "100,300,100,60", "--fill", "blue"],
        &["--type", "line", "--from", "100,450", "--to", "250,480", "--end-end", "open_arrow", "--width", "3"],
        &["--type", "polygon", "--points", "100,520;180,560;130,600", "--fill", "green"],
        &["--type", "polyline", "--points", "300,520;350,560;400,530"],
        &["--type", "caret", "--box", "450,100,12,12"],
    ];
    for (i, args) in adds.iter().enumerate() {
        let out = d.join(format!("add-{i}.pdf"));
        let mut a = vec!["annotate", "add", s(&at), "-p", "1", "-o", s(&out)];
        a.extend(*args);
        let rep = json(&a);
        assert_eq!(rep["details"]["page"], 1, "{rep}");
        at = out;
    }
    // A reply, to the note added first.
    let list = ann(&at);
    let note = annot_id(&list, "Text", Some("A note"));
    let replied = d.join("reply.pdf");
    ok(&["annotate", "add", s(&at), "-p", "1", "--type", "note", "--at", "320,140", "--text", "A reply", "--reply-to", &note, "-o", s(&replied)]);
    let list = ann(&replied);
    let subtypes: Vec<&str> = list["annotations"].as_array().unwrap().iter().map(|a| a["subtype"].as_str().unwrap()).collect();
    for kind in ["Text", "Highlight", "Underline", "StrikeOut", "Squiggly", "FreeText", "Ink", "Square", "Circle", "Line", "Polygon", "PolyLine", "Caret"] {
        assert!(subtypes.contains(&kind), "no {kind} in {subtypes:?}");
    }
    let reply = list["annotations"].as_array().unwrap().iter().find(|a| a["contents"] == "A reply").unwrap();
    assert_eq!(reply["in_reply_to"], note.as_str(), "{reply}");
    // The colours, dash and frame they were made with are in the file.
    let full = json(&["annotations", s(&replied)]);
    let all = full["annotations"].as_array().unwrap();
    let boxed = all.iter().find(|a| a["subtype"] == "FreeText").unwrap();
    assert_eq!(boxed["raw"]["Q"], 1, "{boxed}");
    assert!(boxed["raw"]["ReaderBorderColor"].is_array(), "{boxed}");
    assert!(boxed["raw"]["C"].is_array(), "{boxed}");
    let square = all.iter().find(|a| a["subtype"] == "Square" && a["raw"]["IC"].is_array()).unwrap();
    assert_eq!(square["raw"]["BS"]["D"], serde_json::json!([3, 2]), "{square}");
    let line = all.iter().find(|a| a["subtype"] == "Line").unwrap();
    assert_eq!(line["raw"]["LE"], serde_json::json!(["/None", "/OpenArrow"]), "{line}");
    // Every annotation made here carries an appearance stream (the fixture's own mark has none).
    assert!(all.iter().filter(|a| a["nm"].as_str().is_some_and(|n| n.starts_with("reader-"))).all(|a| a["appearance"] == true), "{full}");
    // Change the note's text, colour and opacity; its print flag stays.
    let edited = d.join("edited.pdf");
    ok(&["annotate", "edit", s(&replied), "-p", "1", "--id", &note, "--text", "Changed", "--color", "blue", "--opacity", "0.7", "-o", s(&edited)]);
    let list = ann(&edited);
    let n = list["annotations"].as_array().unwrap().iter().find(|a| a["id"] == note.as_str()).unwrap();
    assert_eq!(n["contents"], "Changed", "{n}");
    assert_eq!(n["opacity"], 0.7, "{n}");
    assert_eq!(n["flags"], serde_json::json!(["print"]), "{n}");
    // The fixture's highlight has no /F: an edit must not add one.
    let plain = annot_id(&list, "Highlight", Some("check this"));
    let kept = d.join("kept.pdf");
    ok(&["annotate", "edit", s(&edited), "-p", "1", "--id", &plain, "--opacity", "0.5", "-o", s(&kept)]);
    let list = ann(&kept);
    let h = list["annotations"].as_array().unwrap().iter().find(|a| a["id"] == plain.as_str()).unwrap();
    assert!(h.get("flags").is_none(), "an edit added /F: {h}");
    // The page still renders.
    let png = d.join("page.png");
    ok(&["render", s(&kept), "-p", "1", "-o", s(&png), "--dpi", "36"]);
    assert!(std::fs::metadata(&png).unwrap().len() > 0);
    // Delete a circle: one fewer.
    let before = list["count"].as_u64().unwrap();
    let circle = annot_id(&list, "Circle", None);
    let deleted = d.join("deleted.pdf");
    ok(&["annotate", "delete", s(&kept), "-p", "1", "--id", &circle, "-o", s(&deleted)]);
    let after = ann(&deleted);
    assert_eq!(after["count"], before - 1, "{after}");
    assert!(after["annotations"].as_array().unwrap().iter().all(|a| a["subtype"] != "Circle"));
}

/// The permissions an encrypted file keeps, after a write.
fn allowed(file: &Path, pw: &str) -> Vec<String> {
    let info = json(&["info", s(file), "--password-file", pw]);
    let sec = &info["structure"]["security"];
    assert_eq!(sec["method"], "AES-256", "{}: {sec}", file.display());
    let mut v: Vec<String> = sec["permissions"].as_object().unwrap().iter().filter(|(_, v)| **v == Value::Bool(true)).map(|(k, _)| k.clone()).collect();
    v.sort();
    v
}

#[test]
fn editing_links_and_annotations_keeps_encryption() {
    let d = tmp("author-encryption");
    let enc = d.join("enc.pdf");
    let pw = password_file(&d, "pw");
    ok(&["encrypt", s(&fixture(&d)), "--user-password-file", &pw, "--owner-password-file", &password_file(&d, "own"), "--allow", "print", "-o", s(&enc)]);
    let link = d.join("link.pdf");
    ok(&["link", "add", s(&enc), "--password-file", &pw, "-p", "1", "--box", "70,20,150,20", "--uri", "https://example.com/", "-o", s(&link)]);
    let annot = d.join("annot.pdf");
    ok(&["annotate", "add", s(&enc), "--password-file", &pw, "-p", "1", "--type", "circle", "--box", "100,100,50,50", "-o", s(&annot)]);
    for f in [&link, &annot] {
        assert_eq!(allowed(f, &pw), ["print"], "{}", f.display());
    }
}

/// A link's layer is part of it: an edit that doesn't name another keeps it (the raw /OC entry,
/// which a resolved lookup turned into the group's own dictionary and lost).
#[test]
fn editing_a_link_keeps_its_layer() {
    let d = tmp("author-link-edit-layer");
    let f0 = fixture(&d);
    let layered = d.join("layered.pdf");
    ok(&["layer", "add", s(&f0), "--name", "Review", "-o", s(&layered)]);
    let link = d.join("link.pdf");
    ok(&["link", "add", s(&layered), "-p", "1", "--box", "70,20,150,20", "--uri", "https://example.com/layer", "--layer", "Review", "-o", s(&link)]);
    let id = link_id(&links(&link), "uri", Some("https://example.com/layer"));
    let edited = d.join("edited.pdf");
    ok(&["link", "edit", s(&link), "-p", "1", "--id", &id, "--uri", "https://example.com/layer/edited", "-o", s(&edited)]);
    let raw = json(&["annotations", s(&edited), "--type", "Link"]);
    let a = raw["annotations"].as_array().unwrap().iter().find(|a| a["id"] == id.as_str()).unwrap();
    assert_eq!(a["raw"]["A"]["URI"], "https://example.com/layer/edited", "{a}");
    assert!(a["raw"]["OC"].is_object(), "the edit dropped the link's layer: {a}");

    // The MCP edit takes the same path.
    let m = d.join("mcp.pdf");
    mcp_op(&d, "edit_link", serde_json::json!({"file": s(&link), "id": id, "rect": [80.0, 20.0, 230.0, 40.0], "output": s(&m)}));
    let raw = json(&["annotations", s(&m), "--type", "Link"]);
    let a = raw["annotations"].as_array().unwrap().iter().find(|a| a["id"] == id.as_str()).unwrap();
    assert!(a["raw"]["OC"].is_object(), "the MCP edit dropped the link's layer: {a}");
}

fn mcp_call(dir: &Path, call: Value) -> Value {
    let o = run_stdin(&["mcp", "--root", s(dir)], format!("{call}\n").as_bytes());
    let out = String::from_utf8(o.stdout).unwrap();
    let line = out.lines().find(|l| !l.trim().is_empty()).unwrap_or_else(|| panic!("no reply: {out}"));
    let v: Value = serde_json::from_str(line).unwrap();
    assert_eq!(v["result"]["isError"], false, "{v}");
    v["result"]["structuredContent"].clone()
}

fn mcp_op(dir: &Path, op: &str, args: Value) -> Value {
    let mut a = args;
    a["op"] = Value::String(op.into());
    mcp_call(dir, serde_json::json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "annotations", "arguments": a}}))
}

#[test]
fn mcp_links_and_annotations_round_trip() {
    let d = tmp("author-links-mcp");
    let f0 = fixture(&d);
    let list = mcp_op(&d, "list_links", serde_json::json!({"file": s(&f0)}));
    assert_eq!(list["links"].as_array().unwrap().len(), 2, "{list}");
    // Add a link, change it, remove it: each call writes the next file.
    let m1 = d.join("m1.pdf");
    let added = mcp_op(&d, "add_link", serde_json::json!({"file": s(&f0), "page": 1, "rect": [70.0, 20.0, 220.0, 40.0], "uri": "https://example.com/mcp", "highlight": "invert", "output": s(&m1)}));
    assert_eq!(added["written"]["pages"], 3, "{added}");
    let list = mcp_op(&d, "list_links", serde_json::json!({"file": s(&m1)}));
    assert_eq!(list["links"].as_array().unwrap().len(), 3, "{list}");
    let id = list["links"].as_array().unwrap().iter().find(|l| l["uri"] == "https://example.com/mcp").unwrap()["id"].as_str().unwrap().to_string();
    let m2 = d.join("m2.pdf");
    mcp_op(&d, "edit_link", serde_json::json!({"file": s(&m1), "id": id, "rect": [70.0, 30.0, 220.0, 50.0], "goto_page": 3, "fit": "fit", "output": s(&m2)}));
    let list = mcp_op(&d, "list_links", serde_json::json!({"file": s(&m2)}));
    let l = list["links"].as_array().unwrap().iter().find(|l| l["id"] == id.as_str()).unwrap();
    assert_eq!(l["target_page"], 3, "{l}");
    let m3 = d.join("m3.pdf");
    mcp_op(&d, "delete_link", serde_json::json!({"file": s(&m2), "id": id, "output": s(&m3)}));
    assert_eq!(mcp_op(&d, "list_links", serde_json::json!({"file": s(&m3)}))["links"].as_array().unwrap().len(), 2);
    // Marks of the new kinds, then a restyle.
    let m4 = d.join("m4.pdf");
    mcp_op(&d, "add", serde_json::json!({"file": s(&f0), "marks": [
        {"kind": "circle", "page": 1, "rect": [100.0, 100.0, 200.0, 160.0], "color": "red", "fill_color": "blue"},
        {"kind": "line", "page": 1, "from": [100.0, 200.0], "to": [250.0, 230.0], "end_end": "closed_arrow"},
        {"kind": "squiggly", "page": 1, "rects": [[72.0, 300.0, 220.0, 314.0]]},
        {"kind": "text_box", "page": 1, "rect": [300.0, 300.0, 460.0, 360.0], "text": "MCP box", "fill_color": "#ffffcc", "border_color": "red", "align": "right", "dash": "2,2"},
    ], "output": s(&m4)}));
    let marks = json(&["annotations", s(&m4)]);
    let all = marks["annotations"].as_array().unwrap();
    for kind in ["Circle", "Line", "Squiggly", "FreeText"] {
        assert!(all.iter().any(|a| a["subtype"] == kind), "no {kind}: {marks}");
    }
    let boxed = all.iter().find(|a| a["subtype"] == "FreeText").unwrap();
    assert_eq!(boxed["raw"]["Q"], 2, "{boxed}");
    let m5 = d.join("m5.pdf");
    let circle = annot_id(&marks, "Circle", None);
    mcp_op(&d, "restyle", serde_json::json!({"file": s(&m4), "id": circle, "color": "green", "fill_color": "#ffeedd", "dash": [4.0, 1.0], "author": "MCP", "subject": "restyled", "output": s(&m5)}));
    let list = json(&["annotations", s(&m5)]);
    let c = list["annotations"].as_array().unwrap().iter().find(|a| a["subtype"] == "Circle").unwrap();
    assert_eq!(c["color"], serde_json::json!([0.2, 0.65, 0.3]), "{c}");
    assert_eq!(c["author"], "MCP", "{c}");
    assert_eq!(c["raw"]["IC"], serde_json::json!([1, 0.933, 0.867]), "{c}");
}
/// The steps a link's layer switch reports, without the groups' object ids.
fn ocg_steps(l: &Value) -> Vec<(String, Vec<String>)> {
    l["ocg_state"]
        .as_array()
        .unwrap()
        .iter()
        .map(|s| (s["op"].as_str().unwrap().to_string(), s["layers"].as_array().unwrap().iter().map(|n| n.as_str().unwrap().to_string()).collect()))
        .collect()
}

/// A link that switches layers: `--layer-toggle/--layer-on --preserve-rb --layer` on `link add`,
/// read back by `links` and applied by the reader; `link edit` keeps the switch when only the
/// box changes, changes the layers, and updates `/PreserveRB` alone. The MCP tool does the same.
#[test]
fn links_switch_layers_through_the_cli_and_the_reader() {
    let d = tmp("author-link-ocg");
    let f0 = fixture(&d);
    let sea = d.join("sea.pdf");
    ok(&["layer", "add", s(&f0), "--name", "Sea", "-o", s(&sea)]);
    let fog = d.join("fog.pdf");
    ok(&["layer", "add", s(&sea), "--name", "Fog", "--hidden", "-o", s(&fog)]);
    let link = d.join("link.pdf");
    let rep = json(&["link", "add", s(&fog), "-p", "1", "--box", "70,20,150,20", "--layer-toggle", "Sea", "--layer-on", "Fog", "--preserve-rb", "false", "--layer", "Sea", "-o", s(&link)]);
    assert_eq!(rep["details"]["page"], 1, "{rep}");
    let list = links(&link);
    let l = list["links"].as_array().unwrap().iter().find(|l| l["kind"] == "set_ocg_state").unwrap_or_else(|| panic!("no layer switch in {list}"));
    assert_eq!(ocg_steps(l), vec![("on".into(), vec!["Fog".into()]), ("toggle".into(), vec!["Sea".into()])], "{l}");
    assert_eq!(l["preserve_rb"], false, "{l}");
    let id = l["id"].as_str().unwrap().to_string();

    // The reader sees the same switch, applies it, and hides the link with the layer it's in.
    let doc = reader_core::Document::from_bytes(std::fs::read(&link).unwrap(), None).unwrap();
    let snap = doc.layer_snapshot().expect("layers");
    let sea_id = snap.catalog.resolve_name_or_id("Sea").unwrap();
    let fog_id = snap.catalog.resolve_name_or_id("Fog").unwrap();
    assert!(snap.is_visible(sea_id) && !snap.is_visible(fog_id), "Sea starts shown and Fog hidden");
    let action = doc
        .links(0)
        .into_iter()
        .find_map(|l| match l.target {
            reader_core::outline::LinkTarget::SetOcgState(a) => Some(a),
            _ => None,
        })
        .expect("a layer switch");
    assert!(!action.preserve_rb);
    assert!(doc.apply_set_ocg_state(&action));
    let snap = doc.layer_snapshot().unwrap();
    assert!(!snap.is_visible(sea_id) && snap.is_visible(fog_id), "toggle Sea hides it and on Fog shows it");
    assert!(doc.links(0).iter().all(|l| !matches!(l.target, reader_core::outline::LinkTarget::SetOcgState(_))), "the link in the layer that turned off is hidden");

    // A box edit keeps the switch.
    let boxed = d.join("boxed.pdf");
    ok(&["link", "edit", s(&link), "-p", "1", "--id", &id, "--box", "80,30,200,60", "-o", s(&boxed)]);
    let list = links(&boxed);
    let l = list["links"].as_array().unwrap().iter().find(|l| l["id"] == id.as_str()).unwrap();
    assert_eq!(l["kind"], "set_ocg_state", "{l}");
    assert_eq!(ocg_steps(l), vec![("on".into(), vec!["Fog".into()]), ("toggle".into(), vec!["Sea".into()])], "{l}");
    assert_eq!(l["preserve_rb"], false, "{l}");
    assert_eq!(l["rect"], serde_json::json!([80.0, 30.0, 280.0, 90.0]), "{l}");

    // New layer targets keep the switch's `/PreserveRB`; one flag alone updates it.
    let switched = d.join("switched.pdf");
    ok(&["link", "edit", s(&boxed), "-p", "1", "--id", &id, "--layer-on", "Sea", "--layer-off", "Fog", "-o", s(&switched)]);
    let list = links(&switched);
    let l = list["links"].as_array().unwrap().iter().find(|l| l["id"] == id.as_str()).unwrap();
    assert_eq!(ocg_steps(l), vec![("on".into(), vec!["Sea".into()]), ("off".into(), vec!["Fog".into()])], "{l}");
    assert_eq!(l["preserve_rb"], false, "the switch keeps its /PreserveRB: {l}");
    let kept = d.join("kept.pdf");
    ok(&["link", "edit", s(&switched), "-p", "1", "--id", &id, "--preserve-rb", "true", "-o", s(&kept)]);
    let list = links(&kept);
    let l = list["links"].as_array().unwrap().iter().find(|l| l["id"] == id.as_str()).unwrap();
    assert_eq!(l["preserve_rb"], true, "{l}");

    // `--preserve-rb` on a link that doesn't switch layers is refused, as is mixing a switch
    // with a navigation target.
    let uri = d.join("uri.pdf");
    ok(&["link", "add", s(&fog), "-p", "1", "--box", "70,20,150,20", "--uri", "https://example.com/x", "-o", s(&uri)]);
    let uri_id = link_id(&links(&uri), "uri", Some("https://example.com/x"));
    let bad = run(&["link", "edit", s(&uri), "-p", "1", "--id", &uri_id, "--preserve-rb", "false", "-o", s(&d.join("bad.pdf"))]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("preserve-rb"), "{}", String::from_utf8_lossy(&bad.stderr));
    let bad = run(&["link", "add", s(&fog), "-p", "1", "--box", "70,20,150,20", "--layer-on", "Sea", "--uri", "https://example.com/x", "-o", s(&d.join("bad2.pdf"))]);
    assert!(!bad.status.success());
    assert!(String::from_utf8_lossy(&bad.stderr).contains("can't be mixed"), "{}", String::from_utf8_lossy(&bad.stderr));

    // The MCP `annotations` tool adds, lists and edits one too.
    let m1 = d.join("m1.pdf");
    mcp_op(&d, "add_link", serde_json::json!({"file": s(&fog), "page": 1, "rect": [70.0, 20.0, 220.0, 40.0], "layer_toggle": ["Sea"], "layer_on": ["Fog"], "preserve_rb": false, "layer": "Sea", "output": s(&m1)}));
    let list = mcp_op(&d, "list_links", serde_json::json!({"file": s(&m1)}));
    let l = list["links"].as_array().unwrap().iter().find(|l| l["kind"] == "set_ocg_state").unwrap_or_else(|| panic!("no layer switch in {list}"));
    let m_id = l["id"].as_str().unwrap().to_string();
    assert_eq!(l["kind"], "set_ocg_state", "{l}");
    assert_eq!(ocg_steps(l), vec![("on".into(), vec!["Fog".into()]), ("toggle".into(), vec!["Sea".into()])], "{l}");
    assert_eq!(l["preserve_rb"], false, "{l}");
    let m2 = d.join("m2.pdf");
    mcp_op(&d, "edit_link", serde_json::json!({"file": s(&m1), "id": m_id, "rect": [80.0, 30.0, 230.0, 50.0], "output": s(&m2)}));
    let list = mcp_op(&d, "list_links", serde_json::json!({"file": s(&m2)}));
    let l = list["links"].as_array().unwrap().iter().find(|l| l["id"] == m_id.as_str()).unwrap();
    assert_eq!(l["kind"], "set_ocg_state", "a box edit keeps the switch: {l}");
    assert_eq!(l["rect"], serde_json::json!([80.0, 30.0, 230.0, 50.0]), "{l}");
    let m3 = d.join("m3.pdf");
    mcp_op(&d, "edit_link", serde_json::json!({"file": s(&m2), "id": m_id, "layer_on": ["Sea"], "layer_off": ["Fog"], "preserve_rb": true, "output": s(&m3)}));
    let list = mcp_op(&d, "list_links", serde_json::json!({"file": s(&m3)}));
    let l = list["links"].as_array().unwrap().iter().find(|l| l["id"] == m_id.as_str()).unwrap();
    assert_eq!(ocg_steps(l), vec![("on".into(), vec!["Sea".into()]), ("off".into(), vec!["Fog".into()])], "{l}");
    assert_eq!(l["preserve_rb"], true, "{l}");
}

/// The id a write reports for an object it made is the number the saved file holds, in rewrite
/// and incremental saves alike, so it works at once as `--reply-to` and matches what
/// `annotations` and `links` list. The MCP document tool's file mode answers the same.
#[test]
fn made_object_ids_are_the_saved_ones() {
    let d = tmp("author-ids");
    let f = fixture(&d);

    // Rewrite (-o a new file): the id is the new object's, and a reply to it finds it.
    let rw = d.join("rw.pdf");
    let rep = json(&["annotate", "add", s(&f), "-p", "1", "--type", "note", "--at", "300,100", "--text", "Note", "-o", s(&rw)]);
    let id = rep["details"]["id"].as_str().unwrap().to_string();
    let list = ann(&rw);
    assert!(list["annotations"].as_array().unwrap().iter().any(|a| a["id"] == id.as_str()), "{list}");
    let replied = d.join("rw-reply.pdf");
    ok(&["annotate", "add", s(&rw), "-p", "1", "--type", "note", "--at", "320,120", "--text", "Reply", "--reply-to", &id, "-o", s(&replied)]);
    let reply = ann(&replied)["annotations"].as_array().unwrap().iter().find(|a| a["contents"] == "Reply").unwrap().clone();
    assert_eq!(reply["in_reply_to"], id.as_str(), "{reply}");

    // An incremental save in place: the new object's number is past the source's, not its
    // made-up reference, and a reply uses it too.
    let inc = d.join("inc.pdf");
    std::fs::copy(&f, &inc).unwrap();
    let rep = json(&["annotate", "add", s(&inc), "--in-place", "-p", "1", "--type", "note", "--at", "300,100", "--text", "Incremental"]);
    let id = rep["details"]["id"].as_str().unwrap().to_string();
    assert!(ann(&inc)["annotations"].as_array().unwrap().iter().any(|a| a["id"] == id.as_str()), "{id}: {rep}");
    ok(&["annotate", "add", s(&inc), "--in-place", "-p", "1", "--type", "note", "--at", "320,120", "--text", "Incremental reply", "--reply-to", &id]);
    let reply = ann(&inc)["annotations"].as_array().unwrap().iter().find(|a| a["contents"] == "Incremental reply").unwrap().clone();
    assert_eq!(reply["in_reply_to"], id.as_str(), "{reply}");

    // A link's id is the saved link's; a widget's is the saved widget's.
    let lw = d.join("link.pdf");
    let rep = json(&["link", "add", s(&f), "-p", "1", "--box", "70,20,150,20", "--uri", "https://example.com/id", "-o", s(&lw)]);
    let lid = rep["details"]["id"].as_str().unwrap().to_string();
    assert!(links(&lw)["links"].as_array().unwrap().iter().any(|l| l["id"] == lid.as_str()), "{rep}");
    ok(&["form", "add", s(&f), "--in-place", "-p", "1", "--name", "w", "--type", "text", "--box", "72,400,200,24"]);
    let rep = json(&["form", "add-widget", s(&f), "--in-place", "--name", "w", "-p", "2", "--box", "72,400,200,24"]);
    let wid = rep["details"]["widget"].as_str().unwrap().to_string();
    assert!(json(&["annotations", s(&f)])["annotations"].as_array().unwrap().iter().any(|a| a["id"] == wid.as_str()), "{rep}");

    // The MCP annotations tool in file mode: the id it answers is usable as reply_to next call.
    let m1 = d.join("mcp-a.pdf");
    let added = mcp_op(&d, "add", serde_json::json!({"file": s(&f), "output": s(&m1),
        "marks": [{"kind": "note", "page": 1, "at": [100.0, 100.0], "text": "MCP note"}]}));
    let mid = added["added"][0]["id"].as_str().unwrap().to_string();
    assert!(ann(&m1)["annotations"].as_array().unwrap().iter().any(|a| a["id"] == mid.as_str()), "{added}");
    let m2 = d.join("mcp-b.pdf");
    let re = mcp_op(&d, "add", serde_json::json!({"file": s(&m1), "output": s(&m2),
        "marks": [{"kind": "note", "page": 1, "at": [120.0, 120.0], "text": "MCP reply", "reply_to": mid}]}));
    assert!(re["added"][0]["id"].as_str().is_some(), "{re}");
    let reply = ann(&m2)["annotations"].as_array().unwrap().iter().find(|a| a["contents"] == "MCP reply").unwrap().clone();
    assert_eq!(reply["in_reply_to"], mid.as_str(), "{reply}");
}
#[test]
fn mcp_lists_direct_dict_links_and_annotations() {
    let d = tmp("mcp-direct-annots");
    let objs: &[&[u8]] = &[
        b"<< /Type /Catalog /Pages 2 0 R >>",
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        concat!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 848.88 601.59] /Annots [",
            " null ",
            "<</Type /Annot /Subtype /Link /Rect [324.72 460.80 336.96 445.68] /Border [0 0 0] ",
            "/A << /Type /Action /S /JavaScript /JS < FEFF0061006c006500720074002800310029 > >> >> ",
            "4 0 R",
            " ] >>"
        ).as_bytes(),
        b"<< /Type /Annot /Subtype /Link /Rect [20 500 120 520] /A << /S /URI /URI (https://example.org/ind) >> >>",
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offs = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    let file = d.join("direct.pdf");
    std::fs::write(&file, &out).unwrap();

    let links_resp = mcp_op(&d, "list_links", serde_json::json!({"file": s(&file)}));
    let links_arr = links_resp["links"].as_array().unwrap();
    assert_eq!(links_arr.len(), 2, "{links_resp}");
    assert_eq!(links_arr[0]["kind"], "javascript");
    assert!(links_arr[0].get("id").is_none(), "direct link has no indirect object id: {}", links_arr[0]);
    let r0 = links_arr[0]["rect"].as_array().unwrap();
    assert!(r0[0].as_f64().unwrap() < r0[2].as_f64().unwrap() && r0[1].as_f64().unwrap() < r0[3].as_f64().unwrap());
    assert_eq!(links_arr[1]["kind"], "uri");
    assert!(links_arr[1]["id"].as_str().is_some(), "indirect link keeps its id: {}", links_arr[1]);

    let annots_resp = mcp_op(&d, "list", serde_json::json!({"file": s(&file)}));
    let annots_arr = annots_resp["annotations"].as_array().unwrap();
    assert_eq!(annots_arr.len(), 2, "{annots_resp}");
    assert_eq!(annots_arr[0]["kind"], "Link");
    assert_eq!(annots_arr[0]["editable"], false);
    assert!(annots_arr[0].get("id").is_none());
    assert_eq!(annots_arr[1]["kind"], "Link");
    assert!(annots_arr[1]["id"].as_str().is_some());
}
