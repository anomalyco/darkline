//! Authoring scripts through the CLI and MCP: named document scripts, page open and close, field
//! and button triggers, the calculation order, and what `scripts --json` reads back. Removals
//! rewrite the file, so the removed source isn't left in it.

use crate::common::*;
use serde_json::{Value, json};
use std::path::Path;

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn field<'a>(doc: &'a Value, name: &str) -> &'a Value {
    doc["field_actions"]["fields"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap_or_else(|| panic!("no field {name} in {doc}"))
}

fn triggers(doc: &Value, name: &str) -> Vec<String> {
    let mut t: Vec<String> = field(doc, name)["triggers"].as_array().unwrap().iter().map(|t| t["trigger"].as_str().unwrap().to_string()).collect();
    t.sort();
    t
}

#[test]
fn the_cli_authors_and_reads_back_every_kind_of_script() {
    let d = tmp("author-scripts-cli");
    let f = fixture(&d);
    let file = s(&f);
    ok(&["script", "add", file, "--in-place", "--name", "init", "--code", "function helper() { return 1; }"]);
    ok(&["script", "add", file, "--in-place", "--name", "uni", "--code", "var greeting = \"héllo ☃\";"]);
    let code = d.join("close.js");
    std::fs::write(&code, "this.getField(\"name\").value = \"bye\";").unwrap();
    ok(&["script", "page", file, "--in-place", "-p", "1", "--event", "open", "--code", "this.getField(\"name\").value = \"opened\";"]);
    ok(&["script", "page", file, "--in-place", "-p", "3", "--event", "close", "--code-file", s(&code)]);

    let report = json(&["scripts", file, "--source"]);
    let names: Vec<&str> = report["names"].as_array().unwrap().iter().map(|n| n["name"].as_str().unwrap()).collect();
    assert_eq!(names, vec!["init", "uni"], "{report}");
    assert_eq!(report["names"][1]["script"]["source"], "var greeting = \"héllo ☃\";");
    let pages: Vec<(u64, &str)> = report["page_aa"].as_array().unwrap().iter().map(|p| (p["page"].as_u64().unwrap(), p["trigger"].as_str().unwrap())).collect();
    assert_eq!(pages, vec![(1, "O"), (3, "C")], "{report}");
    // The document's other /Names child and its attachment survive.
    let attachments = json(&["attachments", file]);
    assert_eq!(attachments["attachments"][0]["filename"], "hello.txt", "{attachments}");

    // The Unicode source and the name tree round-trip through another save.
    let copy = d.join("copy.pdf");
    ok(&["script", "add", file, "-o", s(&copy), "--name", "extra", "--code", "1;"]);
    assert_eq!(json(&["scripts", s(&copy)])["names"].as_array().unwrap().len(), 3);

    // Removing a document script leaves none of its source in the rewritten file.
    ok(&["script", "add", file, "--in-place", "--name", "sentinel", "--code", "SENTINEL_OLD_CODE"]);
    assert!(std::fs::read(&f).unwrap().windows(17).any(|w| w == b"SENTINEL_OLD_CODE"));
    ok(&["script", "remove", file, "--in-place", "--name", "sentinel"]);
    assert!(!std::fs::read(&f).unwrap().windows(17).any(|w| w == b"SENTINEL_OLD_CODE"), "a removed script is gone from a rewrite");
    let err = run(&["script", "remove", file, "--in-place", "--name", "sentinel", "--json"]);
    assert_eq!(err.status.code(), Some(2), "{}", String::from_utf8_lossy(&err.stderr));
    let e: Value = serde_json::from_str(String::from_utf8(err.stderr).unwrap().trim()).unwrap();
    assert_eq!(e["error"]["code"], "invalid_argument", "{e}");

    // Page 1's open script goes, page 3's close stays.
    ok(&["script", "page", file, "--in-place", "-p", "1", "--event", "o", "--remove"]);
    let report = json(&["scripts", file]);
    assert_eq!(report["page_aa"].as_array().unwrap().len(), 1, "{report}");
    assert_eq!(report["page_aa"][0]["trigger"], "C");

    // The script command's own field and calculation-order subcommands.
    ok(&["script", "field", file, "--in-place", "--name", "name", "--event", "E", "--code", "this.getField(\"name\").value = \"enter\";"]);
    assert!(triggers(&json(&["scripts", file]), "name").contains(&"E".to_string()));
    ok(&["script", "calc-order", file, "--in-place", "--fields", "name"]);
    assert_eq!(json(&["scripts", file])["field_actions"]["calculation_order"], json!(["name"]));
    ok(&["script", "calc-order", file, "--in-place", "--clear"]);
    assert_eq!(json(&["scripts", file])["field_actions"]["calculation_order"], json!([]));
}

#[test]
fn form_add_and_form_script_write_field_triggers() {
    let d = tmp("author-scripts-form");
    let f = fixture(&d);
    let file = s(&f);
    ok(&[
        "form", "add", file, "--in-place", "-p", "1", "--name", "total", "--type", "text", "--box", "72,600,150,24",
        "--keystroke-script", "event.rc = /^[0-9]*$/.test(event.change);",
        "--validate-script", "AFRange_Validate(true, 0, true, 100);",
        "--calculate-script", "event.value = 1;",
        "--format-script", "AFNumber_Format(2, 0, 0, 0, \"\", false);",
        "--action-script", "this.getField(\"total\").value = 9;",
    ]);
    let report = json(&["scripts", file, "--source"]);
    assert_eq!(triggers(&report, "total"), vec!["A", "C", "F", "K", "V"], "{report}");
    let calc = field(&report, "total")["triggers"].as_array().unwrap().iter().find(|t| t["trigger"] == "C").unwrap();
    assert_eq!(calc["script"]["source"], "event.value = 1;");
    assert_eq!(report["field_actions"]["calculation_order"], json!(["total"]));

    ok(&["form", "script", file, "--in-place", "--name", "total", "--event", "mouse-up", "--code", "this.getField(\"total\").value = 2;"]);
    assert_eq!(triggers(&json(&["scripts", file]), "total"), vec!["A", "C", "F", "K", "U", "V"]);
    ok(&["form", "script", file, "--in-place", "--name", "total", "--event", "U", "--remove"]);
    assert_eq!(triggers(&json(&["scripts", file]), "total"), vec!["A", "C", "F", "K", "V"]);

    // Editing the calculation order and clearing it.
    ok(&["form", "add", file, "--in-place", "-p", "2", "--name", "second", "--type", "text", "--box", "72,600,150,24"]);
    ok(&["form", "calc-order", file, "--in-place", "--fields", "second,total"]);
    assert_eq!(json(&["scripts", file])["field_actions"]["calculation_order"], json!(["second", "total"]));
    ok(&["form", "calc-order", file, "--in-place", "--clear"]);
    // Only the field that calculates is left as the fallback.
    assert_eq!(json(&["scripts", file])["field_actions"]["calculation_order"], json!(["total"]));

    // Editing a field's scripts in the same step as another change.
    ok(&["form", "edit", file, "--in-place", "--name", "second", "--label", "Second", "--validate-script", "event.rc = true;"]);
    assert_eq!(triggers(&json(&["scripts", file]), "second"), vec!["V"]);
}

/// One MCP call in its own server run, as an agent makes them.
fn mcp(dir: &Path, name: &str, arguments: Value) -> Value {
    let msg = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": arguments}});
    let o = run_stdin(&["mcp", "--root", s(dir)], format!("{msg}\n").as_bytes());
    String::from_utf8(o.stdout)
        .unwrap()
        .lines()
        .next()
        .and_then(|l| serde_json::from_str::<Value>(l).ok())
        .unwrap_or_else(|| panic!("no reply to {name}"))["result"]
        .clone()
}

#[test]
fn mcp_authors_document_page_and_field_scripts() {
    let d = tmp("author-scripts-mcp");
    let f = fixture(&d);
    let file = s(&f);

    let r = mcp(&d, "document", json!({"op": "set_script", "file": file, "in_place": true, "name": "init", "code": "this.getField(\"name\").value = \"S\";"}));
    assert_eq!(r["isError"], false, "{r}");
    let r = mcp(&d, "document", json!({"op": "set_page_script", "file": file, "in_place": true, "page": 1, "event": "open", "code": "this.getField(\"name\").value = \"open\";"}));
    assert_eq!(r["isError"], false, "{r}");
    let r = mcp(&d, "forms", json!({"op": "set_script", "file": file, "in_place": true, "name": "name", "event": "validate", "code": "event.rc = true;"}));
    assert_eq!(r["isError"], false, "{r}");
    let r = mcp(&d, "forms", json!({"op": "set_calculation_order", "file": file, "in_place": true, "fields": ["name"]}));
    assert_eq!(r["isError"], false, "{r}");

    let report = json(&["scripts", file, "--source"]);
    assert_eq!(report["names"][0]["name"], "init");
    assert_eq!(report["names"][0]["script"]["source"], "this.getField(\"name\").value = \"S\";");
    assert_eq!(report["page_aa"][0]["trigger"], "O");
    assert_eq!(triggers(&report, "name"), vec!["V"]);
    assert_eq!(report["field_actions"]["calculation_order"], json!(["name"]));

    // A scripts object on forms add, and code_file on a field script.
    let r = mcp(&d, "forms", json!({"op": "add", "file": file, "in_place": true, "field": {"name": "extra", "page": 2, "rect": [72, 500, 200, 524], "kind": "text", "scripts": {"keystroke": "event.rc = true;", "calculate": "event.value = 3;"}}}));
    assert_eq!(r["isError"], false, "{r}");
    let js = d.join("field.js");
    std::fs::write(&js, "event.rc = true;").unwrap();
    let r = mcp(&d, "forms", json!({"op": "set_script", "file": file, "in_place": true, "name": "extra", "event": "F", "code_file": s(&js)}));
    assert_eq!(r["isError"], false, "{r}");
    let report = json(&["scripts", file]);
    assert_eq!(triggers(&report, "extra"), vec!["C", "F", "K"], "{report}");

    // Removal through MCP rewrites: the page script and the document script are gone.
    let r = mcp(&d, "document", json!({"op": "set_page_script", "file": file, "in_place": true, "page": 1, "event": "open", "remove": true}));
    assert_eq!(r["structuredContent"]["removed"], true, "{r}");
    let r = mcp(&d, "document", json!({"op": "remove_script", "file": file, "in_place": true, "name": "init"}));
    assert_eq!(r["isError"], false, "{r}");
    // The call's auto save rewrote the file, so the source is gone, not appended after.
    let code = b"this.getField(\"name\").value = \"S\";";
    assert!(!std::fs::read(&f).unwrap().windows(code.len()).any(|w| w == code), "a removed script is gone");
    let report = json(&["scripts", file]);
    assert!(report["names"].as_array().unwrap().is_empty(), "{report}");
    assert!(report["page_aa"].as_array().unwrap().is_empty(), "{report}");
    let r = mcp(&d, "forms", json!({"op": "set_script", "file": file, "in_place": true, "name": "name", "event": "validate", "remove": true}));
    assert_eq!(r["structuredContent"]["removed"], true, "{r}");
    let after = json(&["scripts", file]);
    assert!(!after["field_actions"]["fields"].as_array().unwrap().iter().any(|f| f["name"] == "name"), "{after}");
}