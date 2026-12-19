//! Form scripts through the CLI and MCP: static inventory never runs one, filling runs them by
//! default (calculation, validation, formatting) and `--no-scripts` doesn't, and stripping
//! removes every one as a rewrite.

use crate::common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn pdf(objects: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{object}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
    out
}

/// A JavaScript action for an `/AA` entry or a name tree.
fn action(code: &str) -> String {
    let mut escaped = String::new();
    for c in code.chars() {
        match c {
            '\\' => escaped.push_str("\\\\"),
            '(' => escaped.push_str("\\("),
            ')' => escaped.push_str("\\)"),
            _ => escaped.push(c),
        }
    }
    format!("<< /S /JavaScript /JS ({escaped}) >>")
}

fn write(dir: &Path, name: &str, bytes: &[u8]) -> PathBuf {
    let p = dir.join(name);
    std::fs::write(&p, bytes).unwrap();
    p
}

/// An invoice: `total` is `qty * price` in `/CO`, its `/F` formats dollars, and `qty`'s `/V`
/// accepts 0 to 100.
fn invoice(dir: &Path) -> PathBuf {
    let objects = vec![
        r#"<< /Type /Catalog /Pages 2 0 R /Names << /JavaScript 9 0 R >> /AcroForm << /Fields [5 0 R 6 0 R 7 0 R] /CO [7 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 8 0 R >> >> >> >>"#.to_string(),
        r#"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>"#.to_string(),
        r#"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [5 0 R 6 0 R 7 0 R] >>"#.to_string(),
        "<< /Length 0 >>\nstream\n\nendstream".to_string(),
        format!(
            "<< /FT /Tx /T (qty) /V (2) /Type /Annot /Subtype /Widget /F 4 /Rect [20 700 120 720] /P 3 0 R /DA (/Helv 10 Tf 0 g) /AA << /V {} /F {} >> >>",
            action("AFRange_Validate(true, 0, true, 100);"),
            action("AFNumber_Format(0, 0, 0, 0, \"\", false);")
        ),
        format!(
            "<< /FT /Tx /T (price) /V (12.5) /Type /Annot /Subtype /Widget /F 4 /Rect [20 670 120 690] /P 3 0 R /DA (/Helv 10 Tf 0 g) /AA << /F {} >> >>",
            action("AFNumber_Format(2, 0, 2, 0, \"$\", true);")
        ),
        format!(
            "<< /FT /Tx /T (total) /V (0) /Type /Annot /Subtype /Widget /F 4 /Rect [20 600 220 620] /P 3 0 R /DA (/Helv 10 Tf 0 g) /AA << /C {} /F {} >> >>",
            action("event.value = this.getField(\"qty\").value * this.getField(\"price\").value;"),
            action("AFNumber_Format(2, 0, 2, 0, \"$\", true);")
        ),
        r#"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"#.to_string(),
        r#"<< /Names [(init) 10 0 R] >>"#.to_string(),
        action("function helper() { return 1; }"),
    ];
    write(dir, "invoice.pdf", &pdf(&objects))
}

/// A document whose every kind of script would show if it ran: an open action, catalog and page
/// `/AA`, a name, and a field's `/K` and `/C`.
fn scripted(dir: &Path) -> PathBuf {
    let objects = vec![
        format!(
            "<< /Type /Catalog /Pages 2 0 R /OpenAction 10 0 R /Names << /JavaScript 9 0 R >> /AA << /WS {} >> /AcroForm << /Fields [5 0 R 6 0 R] /CO [6 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 7 0 R >> >> >> >>",
            action("app.console.println(\"will save\");")
        ),
        r#"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>"#.to_string(),
        format!(
            "<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [5 0 R 6 0 R] /AA << /O {} >> >>",
            action("this.getField(\"sentinel\").value = \"page-open\";")
        ),
        "<< /Length 0 >>\nstream\n\nendstream".to_string(),
        format!(
            "<< /FT /Tx /T (sentinel) /V (unchanged) /Type /Annot /Subtype /Widget /Rect [20 700 120 720] /P 3 0 R /DA (/Helv 10 Tf 0 g) /AA << /K {} >> >>",
            action("event.rc = true;")
        ),
        format!(
            "<< /FT /Tx /T (total) /V (0) /Type /Annot /Subtype /Widget /Rect [20 670 220 690] /P 3 0 R /DA (/Helv 10 Tf 0 g) /AA << /C {} >> >>",
            action("this.getField(\"sentinel\").value = \"calculated\"; event.value = 1;")
        ),
        r#"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"#.to_string(),
        action("function helper() { return 1; }"),
        r#"<< /Names [(init) 8 0 R] >>"#.to_string(),
        action("app.beep(); app.alert(\"opened\"); this.getField(\"sentinel\").value = \"opened\"; this.calculateNow();"),
    ];
    write(dir, "scripted.pdf", &pdf(&objects))
}

fn field<'a>(doc: &'a Value, name: &str) -> &'a Value {
    doc["fields"].as_array().unwrap().iter().find(|f| f["name"] == name).unwrap_or_else(|| panic!("no field {name} in {doc}"))
}

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

#[test]
fn scripts_reports_every_kind_without_running_one() {
    let d = tmp("js-scripts");
    let f = scripted(&d);
    let report = json(&["scripts", s(&f)]);
    assert_eq!(report["schema"], "reader.scripts/1");
    assert_eq!(report["has_scripts"], true, "{report}");
    assert_eq!(report["names"][0]["name"], "init");
    assert!(report["names"][0]["script"]["bytes"].as_u64().unwrap() > 0);
    assert_eq!(report["open_action"]["javascript"], true);
    assert_eq!(report["document_aa"][0]["trigger"], "WS");
    assert_eq!((report["page_aa"][0]["page"].clone(), report["page_aa"][0]["trigger"].clone()), (json!(1), json!("O")));
    assert_eq!(report["field_actions"]["calculation_order"], json!(["total"]));
    let fields = report["field_actions"]["fields"].as_array().unwrap();
    let sentinel = fields.iter().find(|f| f["name"] == "sentinel").expect("the sentinel's actions");
    assert!(sentinel["triggers"].as_array().unwrap().iter().any(|t| t["trigger"] == "K"));
    let total = fields.iter().find(|f| f["name"] == "total").expect("the total's actions");
    assert_eq!(total["calculate_index"], 0);
    assert!(total["triggers"].as_array().unwrap().iter().any(|t| t["trigger"] == "C"));
    // Nothing ran: not the open action, not the page's, not a field's.
    let forms = json(&["forms", s(&f)]);
    assert_eq!(field(&forms, "sentinel")["value"], "unchanged");
    assert_eq!(field(&forms, "total")["value"], "0");
    // The source is there only when asked for.
    let source = json(&["scripts", s(&f), "--source"]);
    assert!(source["names"][0]["script"]["source"].as_str().unwrap().contains("function helper"));
    assert!(source["open_action"]["script"]["source"].as_str().unwrap().contains("opened"));
}

#[test]
fn a_headless_fill_answers_prompts_and_records_effects_without_carrying_them_out() {
    let d = tmp("js-effects");
    let f = scripted(&d);
    let out = d.join("filled.pdf");
    let details = json(&["form", "fill", s(&f), "-o", s(&out), "--set", "sentinel=typed"]);
    let scripts = &details["details"]["scripts"];
    // The open action's alert was answered, not waited on, and its beep kept as data.
    assert!(scripts["prompts"].as_array().unwrap().iter().any(|p| p["type"] == "alert" && p["message"] == "opened"), "{scripts}");
    assert!(scripts["effects"].as_array().unwrap().iter().any(|e| e["type"] == "beep"), "{scripts}");
    assert_eq!(scripts["complete"], true, "{scripts}");
    // The value typed was committed, then the /CO calculation wrote the field it depends on.
    assert_eq!(field(&json(&["forms", s(&out)]), "sentinel")["value"], "calculated");
}

#[test]
fn a_scripted_invoice_calculates_validates_and_formats_by_default() {
    let d = tmp("js-fill");
    let f = invoice(&d);
    let out = d.join("filled.pdf");
    let details = json(&["form", "fill", s(&f), "-o", s(&out), "--set", "qty=3", "--set", "price=12.5", "--script-date", "2024-05-01T12:00:00Z", "--script-seed", "7"]);
    assert_eq!(details["details"]["filled"], 2, "{details}");
    assert_eq!(field(&json(&["forms", s(&out)]), "total")["value"], "37.5");
    assert_eq!(field(&json(&["forms", s(&out)]), "qty")["value"], "3");
    // The formatted appearance is drawn: printing it puts "$37.50" in the page's text.
    let printed = d.join("printed.pdf");
    ok(&["print", s(&out), "-o", s(&printed)]);
    let text = ok(&["text", s(&printed)]);
    assert!(text.contains("$37.50"), "{text}");

    // --no-scripts sets the values and leaves the calculation alone.
    let raw = d.join("raw.pdf");
    ok(&["form", "fill", s(&f), "-o", s(&raw), "--set", "qty=4", "--set", "price=10", "--no-scripts"]);
    let forms = json(&["forms", s(&raw)]);
    assert_eq!(field(&forms, "qty")["value"], "4");
    assert_eq!(field(&forms, "total")["value"], "0");

    // A rejected validation writes nothing and exits 1.
    let bad = d.join("bad.pdf");
    let o = run(&["form", "fill", s(&f), "-o", s(&bad), "--set", "qty=500", "--json"]);
    assert_eq!(o.status.code(), Some(1), "{}", String::from_utf8_lossy(&o.stderr));
    let err: Value = serde_json::from_str(String::from_utf8(o.stderr).unwrap().trim()).unwrap();
    assert_eq!(err["error"]["code"], "validation_failed", "{err}");
    assert!(!bad.exists(), "a rejected fill wrote {}", bad.display());
}

#[test]
fn stripping_scripts_leaves_none_and_forces_a_rewrite() {
    let d = tmp("js-strip");
    let f = scripted(&d);
    let out = d.join("stripped.pdf");
    let report = json(&["form", "strip-scripts", s(&f), "-o", s(&out)]);
    assert!(report["details"]["scripts_removed"].as_u64().unwrap() >= 4, "{report}");
    let scripts = json(&["scripts", s(&out)]);
    assert_eq!(scripts["has_scripts"], false, "{scripts}");
    assert!(scripts["names"].as_array().unwrap().is_empty());
    let raw = std::fs::read(&out).unwrap();
    for needle in [b"/JavaScript".as_slice(), b"/AA".as_slice(), b"AFRange_Validate"] {
        assert!(!raw.windows(needle.len()).any(|w| w == needle), "the stripped file still holds {}", String::from_utf8_lossy(needle));
    }
    // Filling it now has no scripts to run: the total takes the value set.
    let filled = d.join("unnamed.pdf");
    ok(&["form", "fill", s(&out), "-o", s(&filled), "--set", "total=99"]);
    assert_eq!(field(&json(&["forms", s(&filled)]), "total")["value"], "99");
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
fn mcp_lists_scripts_statically_and_fills_through_them_by_default() {
    let d = tmp("js-mcp");
    let f = invoice(&d);
    let scripts = mcp(&d, "document", json!({"op": "scripts", "file": s(&f)}));
    assert_eq!(scripts["isError"], false, "{scripts}");
    assert_eq!(scripts["structuredContent"]["has_scripts"], true);
    assert_eq!(scripts["_meta"]["untrustedContent"], true, "document data is framed as untrusted: {scripts}");

    let default = d.join("mcp-default.pdf");
    let filled = mcp(&d, "forms", json!({"op": "fill", "file": s(&f), "output": s(&default), "values": {"qty": "3", "price": "12.5"}}));
    assert_eq!(filled["isError"], false, "{filled}");
    assert_eq!(field(&json(&["forms", s(&default)]), "total")["value"], "37.5");

    let raw = d.join("mcp-raw.pdf");
    let filled = mcp(&d, "forms", json!({"op": "fill", "file": s(&f), "output": s(&raw), "no_scripts": true, "values": {"qty": "4", "price": "10"}}));
    assert_eq!(filled["isError"], false, "{filled}");
    assert_eq!(field(&json(&["forms", s(&raw)]), "total")["value"], "0");
}

/// Issue 441, through the commands a person runs: a document script that throws still fills (its
/// error reported alongside), the IRS forms' opening script runs clean, and a value the scripts
/// never commit fails the fill instead of being reported filled.
#[test]
fn a_document_script_that_throws_still_fills_and_says_so() {
    let d = tmp("js-441");
    let syn = d.join("syn.pdf");
    ok(&["create", "-o", s(&syn)]);
    ok(&["form", "add", s(&syn), "--name", "name", "--type", "text", "-p", "1", "--box", "72,72,200,20", "--in-place"]);
    let irs = r#"if (typeof(this.ADBE) == "undefined") this.ADBE = new Object(); ADBE.LANGUAGE = "ENU";"#;
    for (label, code, errors) in [("boom", "undefinedThing.x = 1;", 1), ("adbe", irs, 0)] {
        let with = d.join(format!("{label}.pdf"));
        ok(&["script", "add", s(&syn), "--name", label, "--code", code, "-o", s(&with)]);
        let out = d.join(format!("{label}-out.pdf"));
        let report = json(&["form", "fill", s(&with), "--set", "name=Robin", "-o", s(&out)]);
        let details = &report["details"];
        assert_eq!((details["filled"].clone(), details["values"][0]["to"].clone()), (json!(1), json!("Robin")), "{report}");
        assert_eq!(details["scripts"]["diagnostics"].as_array().unwrap().len(), errors, "{report}");
        assert_eq!(field(&json(&["forms", s(&out)]), "name")["value"], "Robin");
    }
    let mcp_out = d.join("boom-mcp.pdf");
    let filled = mcp(&d, "forms", json!({"op": "fill", "file": s(&d.join("boom.pdf")), "output": s(&mcp_out), "values": {"name": "Robin"}}));
    assert_eq!((filled["isError"].clone(), filled["structuredContent"]["filled"].clone()), (json!(false), json!(1)), "{filled}");
    assert_eq!(field(&json(&["forms", s(&mcp_out)]), "name")["value"], "Robin");

    // A field read-only in the file and unlocked by the document's opening script fills, from the
    // CLI and MCP alike.
    let locked = d.join("locked.pdf");
    ok(&["form", "edit", s(&syn), "--name", "name", "--read-only", "true", "-o", s(&locked)]);
    ok(&["script", "add", s(&locked), "--name", "unlock", "--code", r#"this.getField("name").readonly = false;"#, "--in-place"]);
    let out = d.join("unlocked.pdf");
    ok(&["form", "fill", s(&locked), "--set", "name=Robin", "-o", s(&out)]);
    assert_eq!(field(&json(&["forms", s(&out)]), "name")["value"], "Robin");
    let out = d.join("unlocked-mcp.pdf");
    let filled = mcp(&d, "forms", json!({"op": "fill", "file": s(&locked), "output": s(&out), "values": {"name": "Robin"}}));
    assert_eq!(filled["isError"], false, "{filled}");

    // A check that never finishes commits nothing: the fill fails, exits non-zero and writes nothing.
    let stuck = d.join("stuck.pdf");
    ok(&["script", "field", s(&syn), "--name", "name", "--event", "validate", "--code", "while (true) {}", "-o", s(&stuck)]);
    let out = d.join("stuck-out.pdf");
    let o = run(&["form", "fill", s(&stuck), "--set", "name=Robin", "-o", s(&out), "--json"]);
    assert_eq!(o.status.code(), Some(6), "{}", String::from_utf8_lossy(&o.stderr));
    let err: Value = serde_json::from_str(String::from_utf8(o.stderr).unwrap().trim()).unwrap();
    assert_eq!(err["error"]["code"], "script_error", "{err}");
    assert!(!out.exists(), "a failed fill wrote {}", out.display());
}
