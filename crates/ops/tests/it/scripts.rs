//! Authoring scripts end to end: named document scripts (through an existing multi-node name
//! tree), page open and close, field and button triggers, the calculation order; what the static
//! inventory reads back after a save; and removals, which force a rewrite.

use reader_ops::Bytes;
use reader_ops::action::inventory::script_inventory;
use reader_ops::edit::script_author::{FieldScriptEvent, PageScriptEvent};
use reader_ops::edit::{self, EditDoc, Op, SaveOptions};
use std::sync::Arc;

/// Two pages with fields a (text), b (text), go (push button) and calc (a text field with no
/// widget, on page 2). The catalog's /Names has /Dests beside a two-node /JavaScript tree holding
/// an existing entry, "old".
fn fixture() -> Vec<u8> {
    let objects = [
        // 1 catalog
        r#"<< /Type /Catalog /Pages 2 0 R /Names << /Dests << /Names [(d1) [3 0 R /Fit]] >> /JavaScript 12 0 R >> /AcroForm 10 0 R >>"#.to_string(),
        // 2 pages
        r#"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 300 400] >>"#.to_string(),
        // 3 page 1
        r#"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Annots [6 0 R 7 0 R 8 0 R] >>"#.to_string(),
        // 4 page 2
        r#"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Annots [9 0 R] >>"#.to_string(),
        // 5 contents
        "<< /Length 0 >>
stream

endstream".to_string(),
        // 6 a
        r#"<< /FT /Tx /T (a) /V () /Type /Annot /Subtype /Widget /Rect [20 350 280 370] /P 3 0 R /DA (/Helv 10 Tf 0 g) >>"#.to_string(),
        // 7 b
        r#"<< /FT /Tx /T (b) /V () /Type /Annot /Subtype /Widget /Rect [20 320 280 340] /P 3 0 R /DA (/Helv 10 Tf 0 g) >>"#.to_string(),
        // 8 go: a push button
        r#"<< /FT /Btn /T (go) /Ff 65536 /Type /Annot /Subtype /Widget /Rect [20 290 120 310] /P 3 0 R >>"#.to_string(),
        // 9 calc: a terminal field with no widget
        r#"<< /FT /Tx /T (calc) /V () >>"#.to_string(),
        // 10 AcroForm, indirect
        r#"<< /Fields [6 0 R 7 0 R 8 0 R 9 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 11 0 R >> >> >>"#.to_string(),
        // 11 Helvetica
        r#"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>"#.to_string(),
        // 12 JavaScript tree root with a kid
        r#"<< /Kids [14 0 R] >>"#.to_string(),
        // 13 the existing action
        r#"<< /Type /Action /S /JavaScript /JS (old code) >>"#.to_string(),
        // 14 the leaf
        r#"<< /Names [(old) 13 0 R] >>"#.to_string(),
    ];
    pdf(&objects)
}

fn pdf(objects: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7
".to_vec();
    let mut offsets = Vec::new();
    for (i, object) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj
{object}
endobj
", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref
0 {}
0000000000 65535 f
", objects.len() + 1).as_bytes());
    for offset in offsets {
        out.extend_from_slice(format!("{offset:010} 00000 n
").as_bytes());
    }
    out.extend_from_slice(format!("trailer
<< /Size {} /Root 1 0 R >>
startxref
{xref}
%%EOF
", objects.len() + 1).as_bytes());
    out
}

fn open(bytes: Vec<u8>) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(bytes)), None, None).unwrap()
}

fn save(doc: &EditDoc) -> Vec<u8> {
    doc.to_bytes(&SaveOptions { mode: reader_ops::edit::SaveMode::Rewrite, ..Default::default() }).unwrap()
}

fn author(doc: &mut EditDoc) {
    doc.apply(Op::SetDocScript { name: "init".into(), code: Some("function twice(n) { return n * 2; }".into()) }).unwrap();
    doc.apply(Op::SetDocScript { name: "u".into(), code: Some("var greeting = \"héllo Áfrican ☃\";".into()) }).unwrap();
    doc.apply(Op::SetPageScript { page: 0, event: PageScriptEvent::Open, code: Some("this.getField(\"a\").value = \"open\";".into()) }).unwrap();
    doc.apply(Op::SetPageScript { page: 0, event: PageScriptEvent::Close, code: Some("this.getField(\"b\").value = \"close\";".into()) }).unwrap();
    for event in [FieldScriptEvent::Keystroke, FieldScriptEvent::Format, FieldScriptEvent::Validate] {
        doc.apply(Op::SetFieldScript { field: "a".into(), event, code: Some(format!("/* {} */", event.as_str())) }).unwrap();
    }
    doc.apply(Op::SetFieldScript { field: "b".into(), event: FieldScriptEvent::Calculate, code: Some("event.value = 7;".into()) }).unwrap();
    for event in [FieldScriptEvent::MouseUp, FieldScriptEvent::MouseDown, FieldScriptEvent::Enter, FieldScriptEvent::Exit] {
        doc.apply(Op::SetFieldScript { field: "go".into(), event, code: Some(format!("/* {} */", event.as_str())) }).unwrap();
    }
    doc.apply(Op::SetFieldScript { field: "go".into(), event: FieldScriptEvent::Action, code: Some("app.alert(\"clicked\");".into()) }).unwrap();
    doc.apply(Op::SetCalculationOrder { fields: vec!["b".into(), "a".into()] }).unwrap();
}

#[test]
fn authored_scripts_round_trip_through_a_save() {
    let mut doc = open(fixture());
    author(&mut doc);
    let saved = save(&doc);
    let doc = open(saved);

    let report = script_inventory(&doc, true);
    assert!(report.has_scripts, "{report:?}");
    let names: Vec<(&str, &str)> = report.names.iter().map(|n| (n.name.as_str(), n.script.source.as_deref().unwrap_or(""))).collect();
    assert_eq!(names.len(), 3, "{names:?}");
    // The existing entry was met through the multi-node tree and kept; the new keys are sorted.
    assert_eq!(names[0].0, "init");
    assert_eq!(names[1], ("old", "old code"));
    assert_eq!(names[2].0, "u");
    assert_eq!(names[2].1, "var greeting = \"héllo Áfrican ☃\";");

    let mut page: Vec<(usize, &str)> = report.page_aa.iter().map(|p| (p.page, p.trigger.as_str())).collect();
    page.sort();
    assert_eq!(page, vec![(1, "C"), (1, "O")], "{page:?}");
    assert_eq!(report.field_actions.calculation_order, vec![Some("b".into()), Some("a".into())]);

    let a = report.field_actions.fields.iter().find(|f| f.name == "a").expect("a's actions");
    let mut a_triggers: Vec<&str> = a.triggers.iter().map(|t| t.trigger.as_str()).collect();
    a_triggers.sort();
    assert_eq!(a_triggers, vec!["F", "K", "V"], "{a_triggers:?}");
    assert_eq!(a.calculate_index, Some(1));
    let b = report.field_actions.fields.iter().find(|f| f.name == "b").expect("b's actions");
    assert_eq!(b.triggers.iter().map(|t| t.trigger.as_str()).collect::<Vec<_>>(), vec!["C"]);
    assert_eq!(b.calculate_index, Some(0));
    let go = report.field_actions.fields.iter().find(|f| f.name == "go").expect("go's actions");
    let mut go_triggers: Vec<&str> = go.triggers.iter().map(|t| t.trigger.as_str()).collect();
    go_triggers.sort();
    assert_eq!(go_triggers, vec!["A", "D", "E", "U", "X"], "{go_triggers:?}");

    // The name tree is one sorted leaf and the catalog's other /Names child survived.
    let cat = doc.catalog().unwrap();
    let names_dict = doc.dget(&cat, b"Names").and_then(|o| o.as_dict().cloned()).expect("the names dictionary");
    assert!(names_dict.get(b"Dests").is_some(), "the /Dests child went");
    let tree = names_dict.get(b"JavaScript").unwrap();
    let entries = reader_ops::pdf::names::walk_edit(&doc, tree);
    let keys: Vec<&[u8]> = entries.iter().map(|(k, _)| k.as_slice()).collect();
    assert_eq!(keys, vec![b"init".as_slice(), b"old".as_slice(), b"u".as_slice()], "{keys:?}");
    let leaf = doc.resolve(tree).as_dict().cloned().expect("one leaf");
    assert!(leaf.has(b"Names") && !leaf.has(b"Kids"), "the tree is written as one leaf");
}

#[test]
fn removing_scripts_and_clearing_the_order_forces_a_rewrite() {
    let mut doc = open(fixture());
    author(&mut doc);
    // The form itself stays indirect, and /CO is written in it.
    let cat = doc.catalog().unwrap();
    let acro = cat.get(b"AcroForm").unwrap();
    assert!(matches!(acro, reader_ops::pdf::Obj::Ref(_)), "the fixture's AcroForm is indirect");

    doc.apply(Op::SetDocScript { name: "old".into(), code: None }).unwrap();
    doc.apply(Op::SetPageScript { page: 0, event: PageScriptEvent::Open, code: None }).unwrap();
    doc.apply(Op::SetFieldScript { field: "a".into(), event: FieldScriptEvent::Keystroke, code: None }).unwrap();
    doc.apply(Op::SetCalculationOrder { fields: Vec::new() }).unwrap();

    let mut sink = Vec::new();
    // The default (auto) policy still rewrites, because the operations removed data.
    let report = doc.save_to(&mut sink, &SaveOptions::default()).unwrap();
    assert_eq!(report.mode, "rewrite", "{}", report.reason);
    let doc = open(sink);
    let report = script_inventory(&doc, false);
    let names: Vec<&str> = report.names.iter().map(|n| n.name.as_str()).collect();
    assert_eq!(names, vec!["init", "u"]);
    assert_eq!(report.page_aa.iter().map(|p| p.trigger.as_str()).collect::<Vec<_>>(), vec!["C"]);
    let a = report.field_actions.fields.iter().find(|f| f.name == "a").expect("a's script");
    let mut a_triggers: Vec<&str> = a.triggers.iter().map(|t| t.trigger.as_str()).collect();
    a_triggers.sort();
    assert_eq!(a_triggers, vec!["F", "V"]);
    // /CO is gone; the fallback is the fields that calculate, in field order.
    assert_eq!(report.field_actions.calculation_order, vec![Some("b".into())]);
    let cat = doc.catalog().unwrap();
    let acro = doc.dget(&cat, b"AcroForm").and_then(|o| o.as_dict().cloned()).unwrap();
    assert!(!acro.has(b"CO"));
}

#[test]
fn an_unknown_script_or_field_is_refused() {
    let mut doc = open(fixture());
    assert!(doc.apply(Op::SetDocScript { name: String::new(), code: Some("1;".into()) }).is_err());
    assert!(doc.apply(Op::SetDocScript { name: "x".into(), code: Some(String::new()) }).is_err());
    assert!(doc.apply(Op::SetDocScript { name: "gone".into(), code: None }).is_err());
    assert!(doc.apply(Op::SetFieldScript { field: "nope".into(), event: FieldScriptEvent::Validate, code: Some("1;".into()) }).is_err());
    assert!(doc.apply(Op::SetPageScript { page: 9, event: PageScriptEvent::Open, code: Some("1;".into()) }).is_err());
    assert!(doc.apply(Op::SetCalculationOrder { fields: vec!["nope".into()] }).is_err());
    // A widget-only trigger on a field with no widget is refused, not silently dropped.
    assert!(doc.apply(Op::SetFieldScript { field: "calc".into(), event: FieldScriptEvent::MouseUp, code: Some("1;".into()) }).is_err());

    assert_eq!(Op::SetDocScript { name: "x".into(), code: None }.removes_data(), Some("removing a document script"));
    assert_eq!(Op::SetPageScript { page: 0, event: PageScriptEvent::Open, code: None }.removes_data(), Some("removing a page script"));
    assert_eq!(Op::SetFieldScript { field: "a".into(), event: FieldScriptEvent::Validate, code: None }.removes_data(), Some("removing a field script"));
    assert_eq!(Op::SetCalculationOrder { fields: Vec::new() }.removes_data(), Some("removing the calculation order"));
    assert!(Op::SetDocScript { name: "x".into(), code: Some("1;".into()) }.removes_data().is_none());
}

#[test]
fn event_names_parse_their_friendly_and_pdf_spellings() {
    for s in ["open", "OPEN", "o"] {
        assert_eq!(s.parse::<PageScriptEvent>().unwrap(), PageScriptEvent::Open);
    }
    for s in ["close", "C"] {
        assert_eq!(s.parse::<PageScriptEvent>().unwrap(), PageScriptEvent::Close);
    }
    let cases = [
        ("keystroke", FieldScriptEvent::Keystroke), ("K", FieldScriptEvent::Keystroke),
        ("format", FieldScriptEvent::Format), ("f", FieldScriptEvent::Format),
        ("validate", FieldScriptEvent::Validate), ("V", FieldScriptEvent::Validate),
        ("calculate", FieldScriptEvent::Calculate), ("C", FieldScriptEvent::Calculate),
        ("mouse-up", FieldScriptEvent::MouseUp), ("mouse_up", FieldScriptEvent::MouseUp), ("U", FieldScriptEvent::MouseUp),
        ("mouse-down", FieldScriptEvent::MouseDown), ("mouse_down", FieldScriptEvent::MouseDown), ("D", FieldScriptEvent::MouseDown),
        ("enter", FieldScriptEvent::Enter), ("E", FieldScriptEvent::Enter),
        ("exit", FieldScriptEvent::Exit), ("X", FieldScriptEvent::Exit),
        ("focus", FieldScriptEvent::Focus), ("Fo", FieldScriptEvent::Focus),
        ("blur", FieldScriptEvent::Blur), ("Bl", FieldScriptEvent::Blur),
        ("action", FieldScriptEvent::Action), ("A", FieldScriptEvent::Action),
    ];
    for (s, event) in cases {
        assert_eq!(s.parse::<FieldScriptEvent>().unwrap(), event, "{s}");
    }
    assert!("nope".parse::<FieldScriptEvent>().is_err());
}
