//! Text edited by content: `replace` says what it replaced and what it refused (it used to
//! write the file and say nothing when every match was refused), and `edit-text` names a run by
//! its text (`--match`, with `--occurrence` or `--all`), on the CLI and in MCP's content
//! `edit_text`.

use crate::common::*;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// A one-page PDF (Helvetica as F1) whose page draws `content`.
fn page_pdf(d: &Path, name: &str, content: &str) -> PathBuf {
    use lopdf::{Document, Object, Stream, dictionary};
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let contents = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => contents, "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
    });
    doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let f = d.join(name);
    doc.save(&f).unwrap();
    f
}

/// The page's text as `text` reads it.
fn page_text(f: &Path) -> String {
    json_lines(&["text", s(f)])[0]["text"].as_str().unwrap().to_string()
}

/// Three text objects, each saying `Foo`: three runs saying the same thing on the page.
const FOOS: &str = "BT /F1 12 Tf 72 700 Td (Foo) Tj ET\nBT /F1 12 Tf 72 660 Td (Foo) Tj ET\nBT /F1 12 Tf 72 620 Td (Foo) Tj ET\n";

/// Everything a command said to people: its output and its notes.
fn said(o: &std::process::Output) -> String {
    format!("{}{}", String::from_utf8_lossy(&o.stdout), String::from_utf8_lossy(&o.stderr))
}

#[test]
fn replace_says_what_it_refused_instead_of_writing_silently() {
    let d = tmp("replace-refused");
    // One text object, two show operations at different sizes: the query spans two runs, which the
    // editor refuses (same-size runs are one run since #380, and are replaced).
    let pdf = page_pdf(&d, "two-runs.pdf", "BT /F1 12 Tf 72 700 Td (foo ) Tj /F1 14 Tf (bar) Tj ET\n");
    let out = d.join("out.pdf");
    let o = run(&["replace", s(&pdf), "--query", "foo bar", "--with", "baz", "-o", s(&out)]);
    let said = said(&o);
    // Refusing every match is not a failure (as a search that finds nothing isn't): the file is
    // written and the exit status is 0, but the counts and the reason are always said.
    assert!(o.status.success(), "{said}");
    assert!(said.contains("0 replaced"), "{said}");
    assert!(said.contains("it runs over 2 text runs"), "{said}");
    assert_eq!(page_text(&out), "foo bar");

    let rep = json(&["replace", s(&pdf), "--query", "foo bar", "--with", "baz", "-o", s(&d.join("out2.pdf"))]);
    assert_eq!(rep["details"]["replaced"], 0, "{rep}");
    let refused = rep["details"]["refused"].as_array().unwrap();
    assert_eq!(refused.len(), 1, "{rep}");
    assert_eq!(refused[0]["kind"], "styles", "{rep}");
    assert_eq!(refused[0]["page"], 1, "{rep}");
}

#[test]
fn replace_reports_what_it_changed_and_a_query_that_finds_nothing() {
    let d = tmp("replace-count");
    let pdf = page_pdf(&d, "words.pdf", "BT /F1 12 Tf 72 700 Td (Replace me now) Tj ET\n");

    let changed = d.join("changed.pdf");
    let o = run(&["replace", s(&pdf), "--query", "Replace", "--with", "Changed", "-o", s(&changed)]);
    assert!(o.status.success(), "{}", said(&o));
    assert!(said(&o).contains("replaced 1"), "{}", said(&o));
    assert_eq!(page_text(&changed), "Changed me now");

    let none = d.join("none.pdf");
    let o = run(&["replace", s(&pdf), "--query", "Not there", "--with", "x", "-o", s(&none)]);
    let said = said(&o);
    assert!(o.status.success(), "{said}");
    assert!(said.contains("0 replaced") && said.contains("no match"), "{said}");
}

#[test]
fn edit_text_names_a_run_by_its_text() {
    let d = tmp("edit-text-match");
    let pdf = page_pdf(&d, "three.pdf", FOOS);

    // One run says it: --match alone picks it, no --occurrence needed.
    let solo = page_pdf(&d, "solo.pdf", "BT /F1 12 Tf 72 700 Td (Solo) Tj ET\n");
    let alone = d.join("alone.pdf");
    let rep = json(&["edit-text", s(&solo), "-p", "1", "--match", "Solo", "--text", "Alone", "-o", s(&alone)]);
    assert_eq!(rep["details"]["run"], 1, "{rep}");
    assert_eq!(page_text(&alone), "Alone");

    // Three runs say it: which one must be named, with their numbers as `runs` gives them.
    let o = run(&["edit-text", s(&pdf), "-p", "1", "--match", "Foo", "--text", "Bar", "-o", s(&d.join("x.pdf"))]);
    assert_eq!(o.status.code(), Some(2), "{}", said(&o));
    let why = said(&o);
    assert!(why.contains("3 runs matching \"Foo\" (runs 1, 2, 3)") && why.contains("--occurrence") && why.contains("--all"), "{why}");

    // 0: no such text.
    let o = run(&["edit-text", s(&pdf), "-p", "1", "--match", "Nope", "--text", "Bar", "-o", s(&d.join("x.pdf"))]);
    assert_eq!(o.status.code(), Some(2), "{}", said(&o));
    assert!(said(&o).contains("no text run on page 1 matches"), "{}", said(&o));

    // Empty: a mistake said clearly, not a run that happens to say nothing.
    let o = run(&["edit-text", s(&pdf), "-p", "1", "--match", "", "--text", "Bar", "-o", s(&d.join("x.pdf"))]);
    assert_eq!(o.status.code(), Some(2), "{}", said(&o));
    assert!(said(&o).contains("--match can't be empty"), "{}", said(&o));

    // --occurrence 2 (1-based) changes the second run only.
    let second = d.join("second.pdf");
    let rep = json(&["edit-text", s(&pdf), "-p", "1", "--match", "Foo", "--occurrence", "2", "--text", "Bar", "-o", s(&second)]);
    assert_eq!(rep["details"]["run"], 2, "{rep}");
    assert_eq!(page_text(&second), "Foo\nBar\nFoo");

    // --all changes every one: from the page's foot up, since an edit adds runs after its own.
    let all = d.join("all.pdf");
    let rep = json(&["edit-text", s(&pdf), "-p", "1", "--match", "Foo", "--all", "--text", "Baz", "-o", s(&all)]);
    assert_eq!(rep["details"]["edited"], 3, "{rep}");
    assert_eq!(rep["details"]["runs"], json!([1, 2, 3]), "{rep}");
    assert_eq!(page_text(&all), "Baz\nBaz\nBaz");

    // A face as well as the text, as -r takes it.
    let faced = d.join("faced.pdf");
    let rep = json(&["edit-text", s(&pdf), "-p", "1", "--match", "Foo", "--occurrence", "1", "--text", "Hi", "--font", "Helvetica", "-o", s(&faced)]);
    assert_eq!(rep["details"]["run"], 1, "{rep}");
    assert!(page_text(&faced).contains("Hi"), "{rep}");

    // -r keeps working as it did.
    let first = d.join("first.pdf");
    let rep = json(&["edit-text", s(&pdf), "-p", "1", "-r", "1", "--text", "Qux", "-o", s(&first)]);
    assert_eq!(rep["details"]["run"], 1, "{rep}");
    assert_eq!(page_text(&first), "Qux\nFoo\nFoo");

    // --size and --color round-trip; transparent, non-ASCII hex and tiny sizes fail cleanly (no panic).
    let styled = d.join("styled.pdf");
    ok(&["edit-text", s(&solo), "-p", "1", "-r", "1", "--text", "Solo", "--size", "18", "--color", "#1a33b3", "-o", s(&styled)]);
    let runs = json(&["runs", s(&styled), "--pages", "1"]);
    assert_eq!(runs["pages"][0]["runs"][0]["size"], 18.0, "{runs}");
    for bad in [&["--color", "transparent"][..], &["--color", "#é1"][..], &["--size", "0.00001"][..]] {
        let out = d.join("bad.pdf");
        let mut args = vec!["edit-text", s(&solo), "-p", "1", "-r", "1", "--text", "Solo", "-o", s(&out)];
        args.extend_from_slice(bad);
        let o = run(&args);
        assert!(!o.status.success() && o.status.code() != Some(101), "{bad:?}: {:?}", o.status);
    }
}

/// One MCP call, its reply.
fn mcp_call(dir: &Path, call: Value) -> Value {
    let o = run_stdin(&["mcp", "--root", s(dir)], format!("{call}\n").as_bytes());
    let out = String::from_utf8(o.stdout).unwrap();
    let line = out.lines().find(|l| !l.trim().is_empty()).unwrap_or_else(|| panic!("no reply: {out}"));
    serde_json::from_str(line).unwrap()
}

/// The content tool's `edit_text`, its arguments.
fn edit_text(dir: &Path, mut args: Value) -> Value {
    args["op"] = Value::String("edit_text".into());
    mcp_call(dir, json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call", "params": {"name": "content", "arguments": args}}))
}

#[test]
fn mcp_edit_text_names_a_run_by_its_text() {
    let d = tmp("mcp-edit-text-match");
    let pdf = page_pdf(&d, "three.pdf", FOOS);

    // One run says it: match alone picks it.
    let solo = page_pdf(&d, "solo.pdf", "BT /F1 12 Tf 72 700 Td (Solo) Tj ET\n");
    let alone = d.join("alone.pdf");
    let rep = edit_text(&d, json!({"file": s(&solo), "page": 1, "match": "Solo", "text": "Alone", "output": s(&alone)}));
    assert_eq!(rep["result"]["isError"], false, "{rep}");
    assert_eq!(rep["result"]["structuredContent"]["index"], 0, "{rep}");
    assert_eq!(page_text(&alone), "Alone");

    // index (0-based) keeps working as it did.
    let at = d.join("index.pdf");
    let rep = edit_text(&d, json!({"file": s(&pdf), "page": 1, "index": 0, "text": "Qux", "output": s(&at)}));
    assert_eq!(rep["result"]["isError"], false, "{rep}");
    assert_eq!(rep["result"]["structuredContent"]["index"], 0, "{rep}");
    assert_eq!(page_text(&at), "Qux\nFoo\nFoo");

    // Three match: the call names the 0-based indexes and how to pick one.
    let rep = edit_text(&d, json!({"file": s(&pdf), "page": 1, "match": "Foo", "text": "Bar", "output": s(&d.join("x.pdf"))}));
    assert_eq!(rep["result"]["isError"], true, "{rep}");
    let why = rep["result"]["content"][0]["text"].as_str().unwrap().to_string();
    assert!(why.contains("3 runs matching") && why.contains("indexes 0, 1, 2") && why.contains("all: true"), "{why}");

    // 0 match.
    let rep = edit_text(&d, json!({"file": s(&pdf), "page": 1, "match": "Nope", "text": "Bar", "output": s(&d.join("x.pdf"))}));
    assert_eq!(rep["result"]["isError"], true, "{rep}");
    assert!(rep["result"]["content"][0]["text"].as_str().unwrap().contains("no text run on page 1 matches"), "{rep}");

    // An empty match is refused, not read as absent: it still conflicts with index, and alone it
    // says it's empty. A match that isn't a string is refused too.
    let why = |rep: &Value| rep["result"]["content"][0]["text"].as_str().unwrap().to_string();
    let rep = edit_text(&d, json!({"file": s(&pdf), "page": 1, "match": "", "text": "Bar", "output": s(&d.join("x.pdf"))}));
    assert_eq!(rep["result"]["isError"], true, "{rep}");
    assert!(why(&rep).contains("match can't be empty"), "{rep}");
    let rep = edit_text(&d, json!({"file": s(&pdf), "page": 1, "index": 0, "match": "", "text": "Bar", "output": s(&d.join("x.pdf"))}));
    assert_eq!(rep["result"]["isError"], true, "{rep}");
    assert!(why(&rep).contains("not both"), "{rep}");
    let rep = edit_text(&d, json!({"file": s(&pdf), "page": 1, "match": 3, "text": "Bar", "output": s(&d.join("x.pdf"))}));
    assert_eq!(rep["result"]["isError"], true, "{rep}");
    assert!(why(&rep).contains("match is a run's exact text"), "{rep}");

    // occurrence 2 (1-based) edits the second run only.
    let second = d.join("second.pdf");
    let rep = edit_text(&d, json!({"file": s(&pdf), "page": 1, "match": "Foo", "occurrence": 2, "text": "Bar", "output": s(&second)}));
    assert_eq!(rep["result"]["isError"], false, "{rep}");
    assert_eq!(rep["result"]["structuredContent"]["index"], 1, "{rep}");
    assert_eq!(page_text(&second), "Foo\nBar\nFoo");

    // all: true edits every matching run, from the page's foot up.
    let all = d.join("all.pdf");
    let rep = edit_text(&d, json!({"file": s(&pdf), "page": 1, "match": "Foo", "all": true, "text": "Baz", "output": s(&all)}));
    assert_eq!(rep["result"]["isError"], false, "{rep}");
    assert_eq!(rep["result"]["structuredContent"]["edited"], 3, "{rep}");
    assert_eq!(rep["result"]["structuredContent"]["indices"], json!([0, 1, 2]), "{rep}");
    assert_eq!(page_text(&all), "Baz\nBaz\nBaz");

    // Null font_size falls through to the size alias instead of dropping it.
    let sized = d.join("sized.pdf");
    let rep = edit_text(&d, json!({"file": s(&solo), "page": 1, "index": 0, "text": "Solo", "font_size": null, "size": 16, "color": "#1a33b3", "output": s(&sized)}));
    assert_eq!(rep["result"]["isError"], false, "{rep}");
    let runs = json(&["runs", s(&sized), "--pages", "1"]);
    assert_eq!(runs["pages"][0]["runs"][0]["size"], 16.0, "{runs}");
}