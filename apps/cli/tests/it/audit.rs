//! Regression tests for CLI & MCP audit findings (H06, H08, M10, M17, M18, M20).

use crate::common::{fixture, json, json_lines, ok, run_stdin, tmp};
use lopdf::{Dictionary, Document, Object, Stream, dictionary};
use serde_json::{Value, json};
use std::path::Path;

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn mcp_raw(dir: &Path, name: &str, args: Value) -> Value {
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": name, "arguments": args}});
    let o = run_stdin(&["mcp", "--root", s(dir)], format!("{call}\n").as_bytes());
    let out = String::from_utf8(o.stdout).unwrap();
    let line = out.lines().find(|l| !l.trim().is_empty()).unwrap_or_else(|| panic!("no reply: {out}"));
    serde_json::from_str(line).unwrap()
}

#[test]
fn h06_mcp_dry_run_writes_nothing() {
    let d = tmp("audit-h06");
    let f = fixture(&d);

    // File-mode MCP tools that write output files: convert and extract_attachment.
    let file_cases: [(&str, Value, std::path::PathBuf); 2] = [
        ("export", json!({"file": s(&f), "op": "convert", "format": "markdown", "to": s(&d.join("out.md")), "dry_run": true}), d.join("out.md")),
        ("document", json!({"file": s(&f), "op": "extract_attachment", "index": 1, "to": s(&d.join("hello.txt")), "dry_run": true}), d.join("hello.txt")),
    ];
    for (tool, args, target) in file_cases {
        let reply = mcp_raw(&d, tool, args);
        assert_eq!(reply["result"]["isError"], false, "{tool} dry_run failed: {reply}");
        let sc = &reply["result"]["structuredContent"];
        assert_eq!(sc["dry_run"], true, "{tool} dry_run should report dry_run=true: {sc}");
        assert!(!target.exists(), "{tool} dry_run must not create {}", target.display());
    }

    // Live-mode MCP ops (extract, compress, repair, encrypt) also honor dry_run and write nothing.
    struct TestHost;
    impl reader_mcp::pdf::Host for TestHost {
        fn path(&self, p: &str, _write: bool) -> Result<std::path::PathBuf, String> {
            Ok(std::path::PathBuf::from(p))
        }
    }
    let bytes = std::sync::Arc::new(reader_ops::Bytes::open(&f).unwrap());
    let mut doc = reader_ops::edit::open(bytes, None, Some(&f)).unwrap();
    let base = doc.engine_document(0).unwrap();
    let live_cases: [(&str, Value, std::path::PathBuf); 4] = [
        ("pages", json!({"op": "extract", "pages": "1", "to": s(&d.join("extracted.pdf")), "dry_run": true}), d.join("extracted.pdf")),
        ("export", json!({"op": "compress", "to": s(&d.join("compressed.pdf")), "dry_run": true}), d.join("compressed.pdf")),
        ("export", json!({"op": "repair", "to": s(&d.join("repaired.pdf")), "dry_run": true}), d.join("repaired.pdf")),
        ("export", json!({"op": "encrypt", "password": "secret", "to": s(&d.join("enc.pdf")), "dry_run": true}), d.join("enc.pdf")),
    ];
    for (tool, args, target) in live_cases {
        let map = args.as_object().unwrap();
        let done = reader_mcp::pdf::call(reader_mcp::pdf::Kind::Live, tool, map, &mut doc, &base, &TestHost).unwrap();
        assert_eq!(done.answer["dry_run"], true, "{tool} dry_run should report dry_run=true: {}", done.answer);
        assert!(!target.exists(), "{tool} dry_run must not create {}", target.display());
    }
}

#[test]
fn h08_search_max_hits_zero_is_truly_unlimited() {
    let d = tmp("audit-h08");
    let pdf_path = d.join("many.pdf");
    // Build a tiny 2-page PDF with 100,005 occurrences of "a" (past the old 100,000 cap).
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font } });
    let make_page_stream = |n: usize| -> Stream {
        let mut s = String::from("BT /F1 8 Tf 10 750 Td\n");
        let chunk = "a".repeat(500);
        let mut rem = n;
        while rem > 0 {
            let take = rem.min(chunk.len());
            s.push('(');
            s.push_str(&chunk[..take]);
            s.push_str(") Tj\n");
            rem -= take;
        }
        s.push_str("ET\n");
        let mut st = Stream::new(Dictionary::new(), s.into_bytes());
        st.compress().unwrap();
        st
    };
    let c1 = doc.add_object(make_page_stream(50_005));
    let c2 = doc.add_object(make_page_stream(50_000));
    let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Contents" => c1, "Resources" => resources });
    let p2 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Contents" => c2, "Resources" => resources });
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 2, "Kids" => vec![p1.into(), p2.into()] }));
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    doc.save(&pdf_path).unwrap();

    let unlimited = json(&["search", s(&pdf_path), "a", "--max-hits", "0"]);
    assert_eq!(unlimited["hit_count"], 100_005, "search --max-hits 0 must not stop at 100,000");

    let capped = json(&["search", s(&pdf_path), "a", "--max-hits", "3"]);
    assert_eq!(capped["hit_count"], 3);
}

#[test]
fn m10_m17_m18_m20_cli_and_mcp_fixes() {
    let d = tmp("audit-m");
    let f = fixture(&d);

    // M10: grep -m, -c, -l
    let lines = json_lines(&["grep", "-m", "1", "page", s(&f)]);
    assert_eq!(lines.len(), 1);
    let counts = json_lines(&["grep", "-c", "page", s(&f)]);
    assert_eq!(counts.len(), 1);
    assert!(counts[0]["count"].as_u64().unwrap() >= 2);
    let listed = ok(&["grep", "-l", "page", s(&f)]);
    assert_eq!(listed.trim(), s(&f));

    // M17: wrong-type `pages` arg is rejected instead of silently expanding to all pages.
    let bad_pages = mcp_raw(&d, "find", json!({"file": s(&f), "query": "Hello", "pages": [1]}));
    assert_eq!(bad_pages["result"]["isError"], true, "wrong-type pages array must be rejected: {bad_pages}");

    // M18: insert_file rejects invalid from_pages cleanly.
    let bad_insert = mcp_raw(&d, "pages", json!({"file": s(&f), "op": "insert_file", "path": s(&f), "from_pages": [1], "dry_run": true}));
    assert_eq!(bad_insert["result"]["isError"], true, "wrong-type from_pages must be rejected: {bad_insert}");

    // M20: `commands --json` and `schema --all` advertise `reader.diff/2` for `diff`.
    let cmds = json(&["commands"]);
    let diff_cmd = cmds["commands"].as_array().unwrap().iter().find(|c| c["name"] == "diff").expect("diff command");
    assert_eq!(diff_cmd["outputs"], json!(["reader.diff/2"]));
    let all_schemas = json(&["schema", "--all"]);
    assert!(all_schemas.get("reader.diff/2").is_some(), "schema --all must key diff under reader.diff/2");
}

#[test]
fn t11_001_mcp_document_tool_enforces_result_size_cap() {
    let d = tmp("audit-t11-001");
    let pdf_path = d.join("huge-run.pdf");
    // Build a tiny Flate-compressed 1-page PDF whose single text run holds 3M '"' characters.
    // Each '"' expands to '\"' in structuredContent (2B) and '\\\"' in content[1].text (4B)
    // (~18 MiB serialized > 16 MiB MAX_RESULT), while keeping PDF text extraction fast.
    let mut doc = Document::with_version("1.7");
    let pages_id = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let resources = doc.add_object(dictionary! { "Font" => dictionary! { "F1" => font } });
    let mut content = String::from("BT /F1 8 Tf 10 750 Td\n");
    let chunk = "\"".repeat(50_000);
    for _ in 0..60 {
        content.push('(');
        content.push_str(&chunk);
        content.push_str(") Tj\n");
    }
    content.push_str("ET\n");
    let mut st = Stream::new(Dictionary::new(), content.into_bytes());
    st.compress().unwrap();
    let c1 = doc.add_object(st);
    let p1 = doc.add_object(dictionary! { "Type" => "Page", "Parent" => pages_id, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()], "Contents" => c1, "Resources" => resources });
    doc.objects.insert(pages_id, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![p1.into()] }));
    let cat = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages_id });
    doc.trailer.set("Root", cat);
    doc.save(&pdf_path).unwrap();

    let reply = mcp_raw(&d, "content", json!({"file": s(&pdf_path), "op": "text_runs", "page": 1}));
    assert_eq!(reply["result"]["isError"], true, "oversized document-tool reply must be refused by the 16 MiB cap");
    let text = reply["result"]["content"].as_array().unwrap().iter().filter_map(|c| c["text"].as_str()).collect::<Vec<_>>().join("\n");
    assert!(text.contains("too_large"), "expected too_large failure, got: {text}");
}
