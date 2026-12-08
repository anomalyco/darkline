//! PDF JavaScript (reader-js' JsSession) driven through EditDoc: an open action, /Names
//! JavaScript helpers, a /CO calculation chain and a deliberate cycle, field keystroke, validate,
//! format and calculate handlers, widget focus/blur and mouse-up actions, dynamic properties,
//! prompts that pause and replay, hostile scripts under the engine's budgets, incremental and
//! rewritten saves with reopening, undo/redo, journal recovery and script stripping.
//!
//! Every trial builds a different form from its seed (fixture) and then takes seeded actions
//! against it. After every step the document's fields, the fields a rewrite writes, the inspector's
//! reading of them, the /CO order, the calculation fixed point, the script inventory, the widget
//! appearances and the history are checked against a model computed here in Rust. Saves render the
//! saved file with reader-core and check that hidden widgets draw nothing and visible ones do.
//!
//! --plant-bug commits a value a validation rejected (validate-rc-ignored); --bug-name plants one
//! of the faults below. Each is a host-side fault: the same checks that pass clean runs must fail.

use crate::common;
use reader_core::{Bitmap, CancelToken, Document, RenderRequest};
use reader_js::{JsOutcome, JsSession, PromptAnswers};
use reader_ops::Bytes;
use reader_ops::action::{ActionEffect, ActionHost, DocViewState, HostPrompt, PromptAnswer, document_actions};
use reader_ops::edit::forms::{self, Kind, Value};
use reader_ops::edit::journal::{Fit, Journal};
use reader_ops::edit::{self, EditDoc, Op, SaveMode, SaveOptions};
use reader_ops::inspect::Inspector;
use reader_ops::pdf::{Data, Dict, Obj, Ref, StreamObj};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, BTreeSet};
use std::panic::{AssertUnwindSafe, catch_unwind};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, HostRng, Hosts, Sent, Test, TestInfo, World, expect_eq};

/// Planted in this host, not in the core: a validation that rejected still writes its value.
const BUG: &str = "validate-rc-ignored";
/// The host id the test drives.
const HOST: &str = "session";
const MAX_STEPS: usize = 24;
/// The scripted faults this host can plant, besides `BUG`.
const BUGS: [&str; 8] = [
    "calc-order-ignored",
    "calc-cycle-converged",
    "undo-partial",
    "js-stale",
    "save-drops-js",
    "readonly-writable",
    "exfil-allowed",
    "appearance-stale",
];
/// The hostile script in each field, in Hostile's numbering: a loop, a memory bomb, a blocked
/// file write and a malformed legacy script.
const HOSTILE: [(&str, &str); 5] = [
    ("loop", "while (true) {}"),
    ("memory", "var a = []; while (true) { a.push(\"xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx\"); }"),
    ("exfil", "this.saveAs(\"/tmp/leak.pdf\"); event.value = \"unreachable\";"),
    ("url", "this.getURL(\"file:///etc/passwd\"); event.value = \"unreachable\";"),
    ("legacy", "<!-- a browser hint that is never closed"),
];

// ---------- the fixture ----------

fn esc(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '(' => out.push_str("\\("),
            ')' => out.push_str("\\)"),
            _ => out.push(c),
        }
    }
    out
}

fn action(code: &str) -> String {
    format!("<< /S /JavaScript /JS ({}) >>", esc(code))
}

/// A PDF assembled from raw object bodies, so a Flate stream can hold binary bytes.
struct Pdf {
    objs: Vec<Vec<u8>>,
}

impl Pdf {
    fn new() -> Pdf {
        Pdf { objs: Vec::new() }
    }

    fn add(&mut self, body: impl Into<Vec<u8>>) -> usize {
        self.objs.push(body.into());
        self.objs.len()
    }

    fn add_str(&mut self, body: impl Into<String>) -> usize {
        self.add(body.into().into_bytes())
    }

    fn set(&mut self, at: usize, body: impl Into<String>) {
        self.objs[at - 1] = body.into().into_bytes();
    }

    fn bytes(&self) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::with_capacity(self.objs.len());
        for (i, body) in self.objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", self.objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", self.objs.len() + 1).as_bytes());
        out
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum FKind {
    Text,
    Check,
    Radio,
    Combo,
    Push,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Format {
    None,
    Number0,
    Number2,
    Money2,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Calc {
    None,
    Product { a: String, b: String },
    Sum { fields: Vec<String> },
    Inc { other: String },
    EchoNote,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Rule {
    pub name: String,
    pub kind: FKind,
    pub value: Value,
    pub default: Option<Value>,
    pub options: Vec<(String, String)>,
    pub on_states: Vec<String>,
    pub format: Format,
    pub calc: Calc,
    pub validate: Option<(f64, f64)>,
    pub key_numeric: bool,
    pub editable: bool,
    pub readonly: bool,
    pub hidden: bool,
    pub caption: Option<String>,
}

impl Rule {
    fn text(name: &str, value: &str) -> Rule {
        Rule {
            name: name.into(),
            kind: FKind::Text,
            value: Value::Text(value.into()),
            default: Some(Value::Text(value.into())),
            options: Vec::new(),
            on_states: Vec::new(),
            format: Format::None,
            calc: Calc::None,
            validate: None,
            key_numeric: false,
            editable: false,
            readonly: false,
            hidden: false,
            caption: None,
        }
    }

    fn calc(name: &str, calc: Calc, format: Format) -> Rule {
        Rule { default: Some(Value::Text("0".into())), format, calc, ..Rule::text(name, "0") }
    }
}

/// What the seed built: the form's rules, its calculation order and which open action it carries.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct BootModel {
    pub rules: Vec<Rule>,
    pub co: Vec<String>,
    pub cycle: bool,
    pub open_js: bool,
    pub open_action: bool,
    pub open_goto: bool,
    pub names: Vec<String>,
    pub scripts: usize,
}

fn pick(rng: &mut HostRng, choices: &[&str]) -> String {
    choices[rng.next_range(choices.len() as u64) as usize].to_string()
}

fn value_text(v: &Value) -> String {
    match v {
        Value::Text(t) => t.clone(),
        Value::On(Some(on)) => on.clone(),
        Value::On(None) => "Off".into(),
        Value::Choice(c) if c.len() == 1 => c[0].clone(),
        Value::Choice(c) => c.join(","),
    }
}

#[allow(clippy::too_many_arguments)]
fn text_widget(pdf: &mut Pdf, annots: &mut [Vec<usize>; 2], name: &str, value: &str, dv: &str, page: usize, rect: [f64; 4], flags: u32, aa: &str, da: &str) -> usize {
    let r = pdf.add_str(format!(
        "<< /FT /Tx /T ({}) /V ({}) /DV ({}) /Type /Annot /Subtype /Widget /Rect [{} {} {} {}] /P {} 0 R /F {} /DA ({} Tf 0 g) {} >>",
        esc(name),
        esc(value),
        esc(dv),
        rect[0],
        rect[1],
        rect[2],
        rect[3],
        page + 3,
        flags,
        da,
        aa
    ));
    annots[page].push(r);
    r
}

fn widgetless(pdf: &mut Pdf, name: &str, value: &str, dv: &str, aa: &str) -> usize {
    pdf.add_str(format!("<< /FT /Tx /T ({}) /V ({}) /DV ({}) {} >>", esc(name), esc(value), esc(dv), aa))
}

fn fixture(seed: u64) -> (Vec<u8>, BootModel) {
    let mut rng = HostRng::new(seed);
    let price = pick(&mut rng, &["", "2", "10.5", "12.5"]);
    let qty = pick(&mut rng, &["", "1", "2", "3"]);
    let rate = pick(&mut rng, &["0.5", "1", "2"]);
    let first = pick(&mut rng, &["", "Ada", "Bo"]);
    let last = pick(&mut rng, &["", "Lovelace"]);
    let cycle = rng.next_range(7) == 0;
    let open_kind = rng.next_range(3); // 0 JavaScript, 1 JavaScript then GoTo, 2 a destination array.
    let open_js = open_kind < 2;
    let names_count = 1 + rng.next_range(3); // 1-3 entries; the first is a helper.
    let flate = rng.next_range(5) == 0;
    let need_appearances = rng.next_range(2) == 0;

    let mut rules: Vec<Rule> = Vec::new();
    rules.push(Rule { editable: true, format: Format::Number2, key_numeric: true, ..Rule::text("price", &price) });
    rules.push(Rule { editable: true, validate: Some((0.0, 100.0)), format: Format::Number0, ..Rule::text("qty", &qty) });
    rules.push(Rule { format: Format::Number2, ..Rule::text("rate", &rate) });
    rules.push(Rule::calc("subtotal", Calc::Product { a: "price".into(), b: "qty".into() }, Format::Number2));
    rules.push(Rule::calc("tax", Calc::Product { a: "subtotal".into(), b: "rate".into() }, Format::Number2));
    rules.push(Rule::calc("total", Calc::Sum { fields: vec!["subtotal".into(), "tax".into()] }, Format::Money2));
    rules.push(Rule { editable: true, default: Some(Value::Text("seed".into())), ..Rule::text("note", "seed") });
    rules.push(Rule::text("active", ""));
    rules.push(Rule { kind: FKind::Check, value: Value::On(None), default: Some(Value::On(None)), on_states: vec!["Yes".into()], ..Rule::text("agree", "") });
    rules.push(Rule {
        kind: FKind::Radio,
        value: Value::On(None),
        default: Some(Value::On(None)),
        on_states: vec!["S".into(), "M".into(), "L".into()],
        ..Rule::text("size", "")
    });
    rules.push(Rule {
        kind: FKind::Combo,
        value: Value::Choice(Vec::new()),
        default: None,
        options: vec![("r".into(), "Red".into()), ("g".into(), "Green".into()), ("b".into(), "Blue".into())],
        ..Rule::text("colour", "")
    });
    rules.push(Rule { kind: FKind::Push, value: Value::Text(String::new()), default: None, caption: Some("Go".into()), ..Rule::text("go", "") });
    rules.push(Rule { editable: true, ..Rule::text("person.first", &first) });
    rules.push(Rule { editable: true, ..Rule::text("person.last", &last) });
    rules.push(Rule { editable: true, ..Rule::text("billing.first", "") });
    rules.push(Rule { default: Some(Value::Text("VISIBLE".into())), ..Rule::text("shown", "VISIBLE") });
    rules.push(Rule { hidden: true, default: Some(Value::Text("TOPSECRET".into())), ..Rule::text("secret", "TOPSECRET") });
    rules.push(Rule::calc("echo", Calc::EchoNote, Format::None));
    rules.push(Rule { default: Some(Value::Text(if open_js { "1".into() } else { String::new() })), ..Rule::text("boots", "") });
    for (name, _) in &HOSTILE {
        rules.push(Rule { hidden: true, ..Rule::text(&format!("h.{name}"), "") });
    }
    if cycle {
        rules.push(Rule { default: Some(Value::Text("0".into())), calc: Calc::Inc { other: "cyc.b".into() }, ..Rule::text("cyc.a", "0") });
        rules.push(Rule { default: Some(Value::Text("0".into())), calc: Calc::Inc { other: "cyc.a".into() }, ..Rule::text("cyc.b", "0") });
    }

    let mut co: Vec<String> = vec!["subtotal".into(), "tax".into(), "total".into(), "echo".into()];
    if cycle {
        co.push("cyc.a".into());
        co.push("cyc.b".into());
    }

    let da = "/Helv 8";
    let mut pdf = Pdf::new();
    let cat = pdf.add_str("<< /Type /Catalog /Pages 2 0 R >>");
    let pages = pdf.add_str("<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 340 440] >>");
    let page1 = pdf.add_str("");
    let page2 = pdf.add_str("");
    let content = pdf.add_str("<< /Length 0 >>\nstream\n\nendstream");
    let helv = pdf.add_str("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    let ap_off = pdf.add_str("<< /Type /XObject /Subtype /Form /BBox [0 0 14 14] /Length 0 >>\nstream\n\nendstream");
    let ap_yes = pdf.add_str("<< /Type /XObject /Subtype /Form /BBox [0 0 14 14] /Length 18 >>\nstream\n0 g 2 2 10 10 re f\nendstream");
    let ap_s = pdf.add_str("<< /Type /XObject /Subtype /Form /BBox [0 0 14 14] /Length 18 >>\nstream\n0 g 2 2 10 10 re f\nendstream");
    let ap_m = pdf.add_str("<< /Type /XObject /Subtype /Form /BBox [0 0 14 14] /Length 18 >>\nstream\n0 g 2 4 10 6 re f\nendstream");
    let ap_l = pdf.add_str("<< /Type /XObject /Subtype /Form /BBox [0 0 14 14] /Length 18 >>\nstream\n0 g 4 2 6 10 re f\nendstream");

    let mut annots: [Vec<usize>; 2] = [Vec::new(), Vec::new()];

    // ---- document scripts ----
    let helper = "function describe(value) { return \"note:\" + String(value); }\nfunction twice(n) { return Number(n) * 2; }";
    let mut names: Vec<(String, String)> = vec![("helpers".into(), helper.into())];
    if names_count >= 2 {
        names.push(("numbers".into(), "function num(name) { var f = getField(name); return f ? (parseFloat(f.value) || 0) : 0; }".into()));
    }
    if names_count >= 3 {
        names.push(("extra".into(), "var __pdfjs_ready = true;".into()));
    }
    let mut name_pairs = Vec::new();
    let mut expected_names = Vec::new();
    for (key, source) in &names {
        let obj = pdf.add_str(action(source));
        name_pairs.push(format!("({key}) {obj} 0 R"));
        expected_names.push(source.clone());
    }
    if flate {
        // A /JS stream that inflates past the reader's per-script cap: refused, never held.
        let inflated = vec![b'A'; 2 << 20];
        let mut encoder = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::best());
        use std::io::Write as _;
        encoder.write_all(&inflated).expect("flate encoder");
        let compressed = encoder.finish().expect("flate encoder");
        let mut body = format!("<< /Length {} /Filter /FlateDecode >>\nstream\n", compressed.len()).into_bytes();
        body.extend_from_slice(&compressed);
        body.extend_from_slice(b"\nendstream");
        let stream = pdf.add(body);
        let entry = pdf.add_str(format!("<< /S /JavaScript /JS {stream} 0 R >>"));
        name_pairs.push(format!("(bomb) {entry} 0 R"));
    }
    let js_tree = pdf.add_str(format!("<< /Names [{}] >>", name_pairs.join(" ")));

    let open_goto = open_kind == 1;
    let open_action = match open_kind {
        0 => {
            let a = pdf.add_str(action("this.getField(\"boots\").value = String((Number(this.getField(\"boots\").value) || 0) + 1);"));
            Some(a)
        }
        1 => {
            let goto = pdf.add_str("<< /S /GoTo /D [4 0 R /Fit] >>");
            let a = pdf.add_str(format!(
                "<< /S /JavaScript /JS ({}) /Next [{} 0 R] >>",
                esc("this.getField(\"boots\").value = String((Number(this.getField(\"boots\").value) || 0) + 1);"),
                goto
            ));
            Some(a)
        }
        _ => {
            let a = pdf.add_str("[4 0 R /Fit]");
            Some(a)
        }
    };

    let page_aa = |pdf: &mut Pdf, key: &str| {
        let a = pdf.add_str(action(&format!("global.__page_{key} = true;")));
        format!("/AA << /O {a} 0 R >>")
    };
    let aa1 = page_aa(&mut pdf, "one");
    let aa2 = page_aa(&mut pdf, "two");

    // ---- the form's fields, in /Fields order ----
    let mut field_refs: Vec<usize> = Vec::new();
    let mut named: BTreeMap<String, usize> = BTreeMap::new();
    let put = |name: &str, r: usize, refs: &mut Vec<usize>, named: &mut BTreeMap<String, usize>| {
        refs.push(r);
        named.insert(name.to_string(), r);
    };

    let price_rule = rules.iter().find(|r| r.name == "price").unwrap().clone();
    let r = {
        let aa = format!(
            "/AA << /K {} /F {} >>",
            action("AFNumber_Keystroke(2, 0, 0, 0, \"\", false);"),
            action("AFNumber_Format(2, 0, 0, 0, \"\", false);")
        );
        text_widget(&mut pdf, &mut annots, "price", &value_text(&price_rule.value), &value_text(price_rule.default.as_ref().unwrap()), 0, [20.0, 380.0, 200.0, 396.0], 4, &aa, da)
    };
    put("price", r, &mut field_refs, &mut named);

    let qty_rule = rules.iter().find(|r| r.name == "qty").unwrap().clone();
    let r = {
        let aa = format!("/AA << /V {} /F {} >>", action("AFRange_Validate(true, 0, true, 100);"), action("AFNumber_Format(0, 0, 0, 0, \"\", false);"));
        text_widget(&mut pdf, &mut annots, "qty", &value_text(&qty_rule.value), &value_text(qty_rule.default.as_ref().unwrap()), 0, [20.0, 354.0, 200.0, 370.0], 4, &aa, da)
    };
    put("qty", r, &mut field_refs, &mut named);

    let rate_rule = rules.iter().find(|r| r.name == "rate").unwrap().clone();
    let r = widgetless(&mut pdf, "rate", &value_text(&rate_rule.value), &value_text(rate_rule.default.as_ref().unwrap()), "");
    put("rate", r, &mut field_refs, &mut named);

    let subtotal_rule = rules.iter().find(|r| r.name == "subtotal").unwrap().clone();
    let r = {
        let aa = format!(
            "/AA << /C {} /F {} >>",
            action("AFSimple_Calculate(\"PRD\", [\"price\", \"qty\"]);"),
            action("AFNumber_Format(2, 0, 0, 0, \"\", false);")
        );
        widgetless(&mut pdf, "subtotal", &value_text(&subtotal_rule.value), "0", &aa)
    };
    put("subtotal", r, &mut field_refs, &mut named);

    let tax_rule = rules.iter().find(|r| r.name == "tax").unwrap().clone();
    let r = {
        let aa = format!(
            "/AA << /C {} /F {} >>",
            action("AFSimple_Calculate(\"PRD\", [\"subtotal\", \"rate\"]);"),
            action("AFNumber_Format(2, 0, 0, 0, \"\", false);")
        );
        widgetless(&mut pdf, "tax", &value_text(&tax_rule.value), "0", &aa)
    };
    put("tax", r, &mut field_refs, &mut named);

    let total_rule = rules.iter().find(|r| r.name == "total").unwrap().clone();
    let r = {
        let aa = format!(
            "/AA << /C {} /F {} >>",
            action("AFSimple_Calculate(\"SUM\", [\"subtotal\", \"tax\"]);"),
            action("AFNumber_Format(2, 0, 0, 1, \"$\", true);")
        );
        text_widget(&mut pdf, &mut annots, "total", &value_text(&total_rule.value), "0", 1, [20.0, 380.0, 220.0, 396.0], 4, &aa, da)
    };
    put("total", r, &mut field_refs, &mut named);

    // note: a split field whose widget carries focus/blur actions.
    let note_rule = rules.iter().find(|r| r.name == "note").unwrap().clone();
    let note_widget = pdf.add_str(format!(
        "<< /Type /Annot /Subtype /Widget /Parent 0 0 R /Rect [20 330 200 346] /P 3 0 R /F 4 /AA << /Fo {} /Bl {} >> >>",
        action("this.getField(\"active\").value = \"in\";"),
        action("this.getField(\"active\").value = \"out\";")
    ));
    let r = pdf.add_str(format!(
        "<< /FT /Tx /T (note) /V ({}) /DV ({}) /Kids [{note_widget} 0 R] /DA ({da} Tf 0 g) >>",
        esc(&value_text(&note_rule.value)),
        esc(&value_text(note_rule.default.as_ref().unwrap()))
    ));
    let body = String::from_utf8_lossy(&pdf.objs[note_widget - 1]).replacen("/Parent 0 0 R", &format!("/Parent {r} 0 R"), 1);
    pdf.set(note_widget, body);
    annots[0].push(note_widget);
    put("note", r, &mut field_refs, &mut named);

    let active_rule = rules.iter().find(|r| r.name == "active").unwrap().clone();
    let r = widgetless(&mut pdf, "active", &value_text(&active_rule.value), "", "");
    put("active", r, &mut field_refs, &mut named);

    let r = pdf.add_str("<< /FT /Btn /T (agree) /V /Off /DV /Off /Type /Annot /Subtype /Widget /Rect [20 300 34 314] /P 3 0 R /F 4 /AS /Off /AP << /N << /Yes ".to_string() + &format!("{ap_yes} 0 R /Off {ap_off} 0 R >> >> >>"));
    annots[0].push(r);
    put("agree", r, &mut field_refs, &mut named);

    let sw = vec![
        pdf.add_str(format!("<< /Type /Annot /Subtype /Widget /Rect [60 300 74 314] /P 3 0 R /F 4 /AS /Off /AP << /N << /S {ap_s} 0 R /Off {ap_off} 0 R >> >> >>")),
        pdf.add_str(format!("<< /Type /Annot /Subtype /Widget /Rect [60 300 74 314] /P 4 0 R /F 4 /AS /Off /AP << /N << /M {ap_m} 0 R /Off {ap_off} 0 R >> >> >>")),
        pdf.add_str(format!("<< /Type /Annot /Subtype /Widget /Rect [100 300 114 314] /P 4 0 R /F 4 /AS /Off /AP << /N << /L {ap_l} 0 R /Off {ap_off} 0 R >> >> >>")),
    ];
    annots[0].push(sw[0]);
    annots[1].push(sw[1]);
    annots[1].push(sw[2]);
    let size = pdf.add_str("<< /FT /Btn /T (size) /Ff 49152 /V /Off /DV /Off /Kids [] >>");
    for w in &sw {
        let body = String::from_utf8_lossy(&pdf.objs[*w - 1]).replacen("/Type /Annot", &format!("/Parent {size} 0 R /Type /Annot"), 1);
        pdf.set(*w, body);
    }
    pdf.set(size, format!("<< /FT /Btn /T (size) /Ff 49152 /V /Off /DV /Off /Kids [{} 0 R {} 0 R {} 0 R] >>", sw[0], sw[1], sw[2]));
    put("size", size, &mut field_refs, &mut named);

    let r = pdf.add_str(format!(
        "<< /FT /Ch /T (colour) /Ff 131072 /Opt [[(r) (Red)] [(g) (Green)] [(b) (Blue)]] /Type /Annot /Subtype /Widget /Rect [20 270 200 286] /P 3 0 R /F 4 /DA ({da} Tf 0 g) >>"
    ));
    annots[0].push(r);
    put("colour", r, &mut field_refs, &mut named);

    let r = {
        let script = "app.alert(\"Working\", \"Form\", 3); app.response(\"Continue?\", \"Form\", \"yes\", false); this.getField(\"note\").value = \"Hi\" + this.getField(\"person.first\").value; this.getField(\"qty\").display = display.hidden; this.getField(\"price\").readonly = true; this.getField(\"note\").textColor = color.red; this.getField(\"size\").value = \"M\"; this.getField(\"go\").buttonSetCaption(0, \"Done\");";
        let r = pdf.add_str(format!(
            "<< /FT /Btn /T (go) /Ff 65536 /Type /Annot /Subtype /Widget /Rect [20 240 100 258] /P 3 0 R /F 4 /DA ({da} Tf 0 g) /MK << /CA (Go) >> /AA << /U {} >> >>",
            action(script)
        ));
        annots[0].push(r);
        r
    };
    put("go", r, &mut field_refs, &mut named);

    let person = pdf.add_str("<< /FT /Tx /T (person) /Kids [] >>");
    let c1 = pdf.add_str(format!(
        "<< /Parent {person} 0 R /T (first) /V ({}) /DV ({}) /Type /Annot /Subtype /Widget /Rect [20 210 200 226] /P 3 0 R /F 4 /DA ({da} Tf 0 g) >>",
        esc(&first),
        esc(&first)
    ));
    let c2 = pdf.add_str(format!(
        "<< /Parent {person} 0 R /T (last) /V ({}) /DV ({}) /Type /Annot /Subtype /Widget /Rect [20 186 200 202] /P 3 0 R /F 4 /DA ({da} Tf 0 g) >>",
        esc(&last),
        esc(&last)
    ));
    annots[0].push(c1);
    annots[0].push(c2);
    pdf.set(person, format!("<< /FT /Tx /T (person) /Kids [{c1} 0 R {c2} 0 R] >>"));
    put("person", person, &mut field_refs, &mut named);

    let billing = pdf.add_str("<< /FT /Tx /T (billing) /Kids [] >>");
    let c3 = pdf.add_str(format!(
        "<< /Parent {billing} 0 R /T (first) /V () /DV () /Type /Annot /Subtype /Widget /Rect [20 240 200 256] /P 4 0 R /F 4 /DA ({da} Tf 0 g) >>"
    ));
    annots[1].push(c3);
    pdf.set(billing, format!("<< /FT /Tx /T (billing) /Kids [{c3} 0 R] >>"));
    put("billing", billing, &mut field_refs, &mut named);

    let shown_rule = rules.iter().find(|r| r.name == "shown").unwrap().clone();
    let r = text_widget(&mut pdf, &mut annots, "shown", &value_text(&shown_rule.value), &value_text(shown_rule.default.as_ref().unwrap()), 0, [20.0, 150.0, 200.0, 166.0], 4, "", da);
    put("shown", r, &mut field_refs, &mut named);

    let r = pdf.add_str(format!(
        "<< /FT /Tx /T (secret) /V (TOPSECRET) /DV (TOPSECRET) /Type /Annot /Subtype /Widget /Rect [20 120 200 136] /P 3 0 R /F 2 /DA ({da} Tf 0 g) >>"
    ));
    annots[0].push(r);
    put("secret", r, &mut field_refs, &mut named);

    let echo_rule = rules.iter().find(|r| r.name == "echo").unwrap().clone();
    let r = {
        let aa = format!("/AA << /C {} >>", action("event.value = describe(this.getField(\"note\").value);"));
        widgetless(&mut pdf, "echo", &value_text(&echo_rule.value), &value_text(echo_rule.default.as_ref().unwrap()), &aa)
    };
    put("echo", r, &mut field_refs, &mut named);

    let boots_rule = rules.iter().find(|r| r.name == "boots").unwrap().clone();
    let r = widgetless(&mut pdf, "boots", &value_text(&boots_rule.value), &value_text(boots_rule.default.as_ref().unwrap()), "");
    put("boots", r, &mut field_refs, &mut named);

    for (name, source) in &HOSTILE {
        let aa = format!("/AA << /K {} >>", action(source));
        let r = pdf.add_str(format!(
            "<< /FT /Tx /T (h.{name}) /V () /DV () /Type /Annot /Subtype /Widget /Rect [250 20 260 30] /P 4 0 R /F 2 {aa} >>"
        ));
        annots[1].push(r);
        put(&format!("h.{name}"), r, &mut field_refs, &mut named);
    }

    if cycle {
        let r = {
            let aa = format!("/AA << /C {} >>", action("event.value = Number(this.getField(\"cyc.b\").value) + 1;"));
            text_widget(&mut pdf, &mut annots, "cyc.a", "0", "0", 1, [20.0, 315.0, 120.0, 331.0], 4, &aa, da)
        };
        put("cyc.a", r, &mut field_refs, &mut named);
        let r = {
            let aa = format!("/AA << /C {} >>", action("event.value = Number(this.getField(\"cyc.a\").value) + 1;"));
            text_widget(&mut pdf, &mut annots, "cyc.b", "0", "0", 1, [20.0, 340.0, 120.0, 356.0], 4, &aa, da)
        };
        put("cyc.b", r, &mut field_refs, &mut named);
    }

    // page objects now that annotations are known
    let list = |v: &[usize]| v.iter().map(|r| format!("{r} 0 R")).collect::<Vec<_>>().join(" ");
    pdf.set(page1, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 340 440] /Contents {content} 0 R /Annots [{}] {aa1} >>", list(&annots[0])));
    pdf.set(page2, format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 340 440] /Contents {content} 0 R /Annots [{}] {aa2} >>", list(&annots[1])));

    let field_list: Vec<String> = field_refs.iter().map(|r| format!("{r} 0 R")).collect();
    let co_list: Vec<String> = co.iter().filter_map(|n| named.get(n)).map(|r| format!("{r} 0 R")).collect();

    let acro = format!(
        "/AcroForm << /Fields [{}] /CO [{}] /DA ({da} Tf 0 g) /DR << /Font << /Helv {helv} 0 R >> >> /NeedAppearances {} >>",
        field_list.join(" "),
        co_list.join(" "),
        if need_appearances { "true" } else { "false" }
    );
    let open = open_action.map(|a| format!(" /OpenAction {a} 0 R")).unwrap_or_default();
    let cat_aa = {
        let a = pdf.add_str(action("global.__closing = true;"));
        format!(" /AA << /WC {a} 0 R >>")
    };
    pdf.set(cat, format!("<< /Type /Catalog /Pages {pages} 0 R /Names << /JavaScript {js_tree} 0 R >>{open}{cat_aa} {acro} >>"));

    let boot = BootModel { rules, co, cycle, open_js, open_action: true, open_goto, names: expected_names, scripts: 0 };
    (pdf.bytes(), boot)
}

// ---------- the model ----------

/// A field as the model and the document both know it: its raw value, formatted display, display
/// mode (0 visible, 1 hidden, 2 not printed, 3 not shown), read-only, caption and red text.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldV {
    pub value: Value,
    pub formatted: Option<String>,
    pub display: u8,
    pub readonly: bool,
    pub caption: Option<String>,
    pub red: bool,
}

/// The same without the formatted text, which the document keeps only in /AP: a view read from a
/// document (or a rewritten copy of it) is compared to this.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DocField {
    pub value: Value,
    pub display: u8,
    pub readonly: bool,
    pub caption: Option<String>,
    pub red: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Model {
    pub fields: BTreeMap<String, FieldV>,
    pub co: Vec<String>,
    pub cycle: bool,
    pub calc_converged: bool,
    pub stripped: bool,
    pub removes_data: bool,
    /// The fields whose /F handler has run in the session's shadow since it was built: its shadow
    /// does not read a formatted display back from /AP, so a cold one formats again (an /AP change
    /// even when the raw value is the same).
    pub shadow_fmt: BTreeSet<String>,
}

impl Model {
    fn view(&self) -> BTreeMap<String, DocField> {
        self.fields
            .iter()
            .map(|(n, f)| {
                (
                    n.clone(),
                    DocField { value: f.value.clone(), display: f.display, readonly: f.readonly, caption: f.caption.clone(), red: f.red },
                )
            })
            .collect()
    }
}

fn initial_model(boot: &BootModel) -> Model {
    let mut m = Model { fields: BTreeMap::new(), co: boot.co.clone(), cycle: boot.cycle, calc_converged: true, stripped: false, removes_data: false, shadow_fmt: BTreeSet::new() };
    for r in &boot.rules {
        m.fields.insert(
            r.name.clone(),
            FieldV {
                value: r.value.clone(),
                formatted: None,
                display: if r.hidden { 1 } else { 0 },
                readonly: r.readonly,
                caption: r.caption.clone(),
                red: false,
            },
        );
    }
    if boot.open_js
        && let Some(f) = m.fields.get_mut("boots")
    {
        f.value = Value::Text("1".into());
    }
    format_all(boot, &mut m);
    m
}

fn rule_of<'a>(boot: &'a BootModel, name: &str) -> Option<&'a Rule> {
    boot.rules.iter().find(|r| r.name == name)
}

fn parse_js_number(text: &str) -> Option<f64> {
    let t = text.trim().replace(',', ".");
    if t.is_empty() {
        return None;
    }
    let mut end = 0;
    let bytes = t.as_bytes();
    let mut seen_digit = false;
    let mut seen_dot = false;
    let mut seen_exp = false;
    for (i, b) in bytes.iter().enumerate() {
        match b {
            b'+' | b'-' if i == 0 => {}
            b'0'..=b'9' => seen_digit = true,
            b'.' if !seen_dot && !seen_exp => seen_dot = true,
            b'e' | b'E' if seen_digit && !seen_exp => seen_exp = true,
            b'+' | b'-' if seen_exp && matches!(bytes.get(i.wrapping_sub(1)), Some(b'e' | b'E')) => {}
            _ => break,
        }
        end = i + 1;
    }
    if !seen_digit {
        return None;
    }
    t[..end].parse::<f64>().ok().filter(|n| n.is_finite())
}

fn num_of(v: &Value) -> f64 {
    match v {
        Value::Text(t) => parse_js_number(t).unwrap_or(0.0),
        _ => 0.0,
    }
}

fn round6(n: f64) -> f64 {
    (n * 1e6).round() / 1e6
}

fn js_number(n: f64) -> String {
    if n == 0.0 {
        return "0".into();
    }
    if n.fract() == 0.0 && n.abs() < 1e21 {
        return format!("{}", n as i64);
    }
    format!("{n}")
}

fn to_fixed(n: f64, decimals: usize) -> String {
    let scale = 10f64.powi(decimals as i32);
    let scaled = (n.abs() * scale).round() as u128;
    let whole = scaled / scale as u128;
    if decimals == 0 {
        return whole.to_string();
    }
    let frac = scaled % scale as u128;
    format!("{whole}.{frac:0width$}", width = decimals)
}

fn display_for(rule: &Rule, value: &Value) -> Option<String> {
    let raw = match value {
        Value::Text(t) => t.clone(),
        _ => return None,
    };
    if raw.is_empty() {
        return None;
    }
    let n = parse_js_number(&raw)?;
    match rule.format {
        Format::None => None,
        Format::Number0 => Some(if n < 0.0 { format!("-{}", to_fixed(n, 0)) } else { to_fixed(n, 0) }),
        Format::Number2 => Some(if n < 0.0 { format!("-{}", to_fixed(n, 2)) } else { to_fixed(n, 2) }),
        Format::Money2 => Some(if n < 0.0 { format!("-${}", to_fixed(n, 2)) } else { format!("${}", to_fixed(n, 2)) }),
    }
}

fn format_all(boot: &BootModel, m: &mut Model) {
    for r in &boot.rules {
        if let Some(f) = m.fields.get_mut(&r.name) {
            f.formatted = display_for(r, &f.value);
        }
    }
}

/// One `/CO` cascade, 16 passes at most, values updating in /CO order within a pass.
fn calculate(boot: &BootModel, m: &mut Model) -> bool {
    if m.stripped {
        return true;
    }
    let mut converged = true;
    for pass in 0..16 {
        let mut changed = false;
        for name in &boot.co {
            let Some(rule) = rule_of(boot, name) else { continue };
            let value = match &rule.calc {
                Calc::None => continue,
                Calc::Product { a, b } => Value::Text(js_number(round6(num_of(&m.fields[a].value) * num_of(&m.fields[b].value)))),
                Calc::Sum { fields } => {
                    let total: f64 = fields.iter().map(|f| num_of(&m.fields[f].value)).sum();
                    Value::Text(js_number(round6(total)))
                }
                Calc::Inc { other } => Value::Text(js_number(num_of(&m.fields[other].value) + 1.0)),
                Calc::EchoNote => Value::Text(format!("note:{}", value_text(&m.fields["note"].value))),
            };
            let field = m.fields.get_mut(name).expect("a calculated field");
            if field.value != value {
                field.value = value;
                changed = true;
            }
        }
        if !changed {
            converged = true;
            break;
        }
        if pass == 15 {
            converged = false;
        }
    }
    format_all(boot, m);
    converged
}

fn reset_values(boot: &BootModel, m: &mut Model) {
    for r in &boot.rules {
        // The reader keeps only non-empty defaults: an empty /DV is no default, so a check box or
        // choice stays as it is and a text field is cleared (ISO 32000-1 §12.7.3.1).
        let value = match (&r.default, r.kind) {
            (Some(v), FKind::Text) => Some(v.clone()),
            (None, FKind::Text) => Some(Value::Text(String::new())),
            (Some(Value::On(Some(_))), FKind::Check | FKind::Radio) => r.default.clone(),
            (Some(Value::Choice(c)), FKind::Combo) if !c.is_empty() => r.default.clone(),
            _ => None,
        };
        if let (Some(value), Some(f)) = (value, m.fields.get_mut(&r.name)) {
            f.value = value;
        }
    }
}

fn apply_push(m: &mut Model) {
    let note = format!("Hi{}", value_text(&m.fields["person.first"].value));
    m.fields.get_mut("note").unwrap().value = Value::Text(note);
    m.fields.get_mut("qty").unwrap().display = 1;
    m.fields.get_mut("price").unwrap().readonly = true;
    m.fields.get_mut("note").unwrap().red = true;
    m.fields.get_mut("size").unwrap().value = Value::On(Some("M".into()));
    m.fields.get_mut("go").unwrap().caption = Some("Done".into());
}

// ---------- views of a document ----------

fn decode_text(bytes: &[u8]) -> String {
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let mut units = Vec::with_capacity((bytes.len() - 2) / 2);
        let mut i = 2;
        while i + 1 < bytes.len() {
            units.push(u16::from_be_bytes([bytes[i], bytes[i + 1]]));
            i += 2;
        }
        String::from_utf16_lossy(&units)
    } else {
        bytes.iter().map(|&b| b as char).collect()
    }
}

fn da_of(doc: &EditDoc, field: Ref) -> String {
    let mut cur = Some(field);
    for _ in 0..32 {
        let Some(r) = cur else { break };
        let Some(d) = doc.get_dict(r) else { break };
        if let Some(Obj::Str(bytes)) = d.get(b"DA") {
            return decode_text(bytes);
        }
        cur = d.get(b"Parent").and_then(|p| p.as_ref());
    }
    String::new()
}

fn field_of<'a>(fields: &'a [forms::FormField], name: &str) -> Option<&'a forms::FormField> {
    fields.iter().find(|f| f.name == name)
}

fn view_of(doc: &EditDoc) -> BTreeMap<String, DocField> {
    forms::fields(doc)
        .into_iter()
        .map(|f| {
            let flags = f.widgets.first().map(|w| w.annot_flags).unwrap_or(0);
            let display = if f.widgets.is_empty() {
                0
            } else if flags & forms::F_HIDDEN != 0 {
                1
            } else if flags & forms::F_NO_VIEW != 0 {
                3
            } else if flags & forms::F_PRINT == 0 {
                2
            } else {
                0
            };
            let red = da_of(doc, f.field).contains("1.000 0.000 0.000 rg");
            let entry = DocField { value: f.value, display, readonly: f.read_only, caption: f.widgets.first().and_then(|w| w.caption.clone()), red };
            (f.name, entry)
        })
        .collect()
}

fn order_of(doc: &EditDoc) -> Vec<String> {
    forms::fields(doc).into_iter().map(|f| f.name).collect()
}

fn co_names(doc: &EditDoc) -> Vec<String> {
    let all = forms::fields(doc);
    forms::calculation_order(doc)
        .iter()
        .map(|r| all.iter().find(|f| f.field == *r).map(|f| f.name.clone()).unwrap_or_else(|| format!("?{}", r.num)))
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WidgetV {
    pub field: String,
    pub index: usize,
    pub page: Option<usize>,
    pub flags: u32,
    pub state: Option<String>,
    pub on: Option<String>,
    pub caption: Option<String>,
    pub ap: String,
    pub has_on: bool,
    pub rect: [f64; 4],
}

fn normal_ap(doc: &EditDoc, w: &forms::Widget) -> (String, bool) {
    let Some(wd) = doc.get_dict(w.annot) else { return (String::new(), false) };
    let Some(ap) = doc.dget(&wd, b"AP").and_then(|a| a.as_dict().cloned()) else { return (String::new(), false) };
    let Some(n) = ap.get(b"N").cloned() else { return (String::new(), false) };
    match doc.resolve(&n) {
        Obj::Stream(s) => (doc.stream_decoded(&s).map(|b| String::from_utf8_lossy(&b).into_owned()).unwrap_or_default(), false),
        Obj::Dict(d) => {
            let has_on = w.on.as_ref().is_some_and(|on| d.has(on.as_bytes()));
            let key = w.state.clone().or_else(|| w.on.clone()).unwrap_or_else(|| "Off".into());
            let text = d
                .get(key.as_bytes())
                .map(|o| doc.resolve(o))
                .and_then(|o| match o {
                    Obj::Stream(s) => doc.stream_decoded(&s),
                    _ => None,
                })
                .map(|b| String::from_utf8_lossy(&b).into_owned())
                .unwrap_or_default();
            (text, has_on)
        }
        _ => (String::new(), false),
    }
}

fn widgets_of(doc: &EditDoc) -> Vec<WidgetV> {
    forms::fields(doc)
        .into_iter()
        .flat_map(|f| {
            let name = f.name.clone();
            f.widgets.into_iter().enumerate().map(move |(index, w)| {
                let (ap, has_on) = normal_ap(doc, &w);
                WidgetV {
                    field: name.clone(),
                    index,
                    page: w.page,
                    flags: w.annot_flags,
                    state: w.state.clone(),
                    on: w.on.clone(),
                    caption: w.caption.clone(),
                    ap,
                    has_on,
                    rect: w.rect,
                }
            })
        })
        .collect()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InkV {
    pub field: String,
    pub index: usize,
    pub on: Option<String>,
    pub page: Option<usize>,
    pub ink: usize,
}

fn ink(b: &Bitmap, r: [f64; 4]) -> usize {
    let mut n = 0;
    for y in (r[1] * 2.0) as u32 + 1..((r[3] * 2.0) as u32).min(b.height) {
        for x in (r[0] * 2.0) as u32 + 1..((r[2] * 2.0) as u32).min(b.width) {
            let i = ((y * b.width + x) * 4) as usize;
            if b.data[i] < 250 || b.data[i + 1] < 250 || b.data[i + 2] < 250 {
                n += 1;
            }
        }
    }
    n
}

fn ink_of(bytes: &[u8]) -> Result<Vec<InkV>, Failure> {
    let doc = common::ok("render-open", Document::from_bytes(bytes.to_vec(), None))?;
    let ed = reopen_bytes(bytes.to_vec())?;
    let mut pages: BTreeMap<usize, Bitmap> = BTreeMap::new();
    let mut out = Vec::new();
    for f in forms::fields(&ed) {
        for (index, w) in f.widgets.iter().enumerate() {
            let Some(p) = w.page else { continue };
            let page = match pages.entry(p) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => e.insert(common::ok("render", doc.render(&RenderRequest::page(p, 2.0), &CancelToken::new()))?),
            };
            let r = if matches!(f.kind, Kind::Check | Kind::Radio) {
                let (dx, dy) = ((w.rect[2] - w.rect[0]) * 0.25, (w.rect[3] - w.rect[1]) * 0.25);
                [w.rect[0] + dx, w.rect[1] + dy, w.rect[2] - dx, w.rect[3] - dy]
            } else {
                w.rect
            };
            out.push(InkV { field: f.name.clone(), index, on: w.on.clone(), page: Some(p), ink: ink(page, r) });
        }
    }
    Ok(out)
}

fn reopen_bytes(bytes: Vec<u8>) -> Result<EditDoc, Failure> {
    common::ok("reopen-bytes", edit::open(Arc::new(Bytes::Owned(bytes)), None, None))
}

/// What the inspector reads of a form: each field's value, checked flag and read-only flag.
fn inspect(bytes: Vec<u8>) -> Result<BTreeMap<String, (Option<Json>, Option<bool>, bool)>, Failure> {
    let ins = common::ok("inspector-open", Inspector::open(Arc::new(Bytes::Owned(bytes)), None))?;
    Ok(ins
        .form()
        .fields
        .into_iter()
        .map(|f| (f.name, (f.value, f.checked, f.read_only)))
        .collect())
}

fn inspected_value(v: &Value) -> (Option<Json>, Option<bool>) {
    match v {
        Value::Text(t) => ((!t.is_empty()).then(|| json!(t)), None),
        Value::On(o) => (Some(json!(o.as_deref().unwrap_or("Off"))), Some(o.is_some())),
        Value::Choice(c) => (
            match c.as_slice() {
                [] => None,
                [one] => Some(json!(one)),
                many => Some(json!(many)),
            },
            None,
        ),
    }
}

fn effect_name(e: &ActionEffect) -> String {
    match e {
        ActionEffect::GoTo { page, .. } => format!("go-to:{page}"),
        ActionEffect::OpenUri { uri } => format!("open-uri:{uri}"),
        ActionEffect::Beep => "beep".into(),
        ActionEffect::Print => "print".into(),
        ActionEffect::ResetForm { .. } => "reset-form".into(),
        ActionEffect::SubmitForm { url, .. } => format!("submit:{url}"),
        ActionEffect::SetFocus { field } => format!("focus:{field}"),
        ActionEffect::SetOcgState { .. } => "ocg".into(),
        ActionEffect::FieldError { field, .. } => format!("field-error:{field}"),
        ActionEffect::ConsoleLog { .. } => "log".into(),
        ActionEffect::LaunchRequested { target } => format!("launch:{target}"),
    }
}

fn outcome_of(js: &JsOutcome, rc: bool, started: Instant) -> Outcome {
    Outcome {
        complete: js.complete,
        converged: js.converged,
        op: js.op.is_some(),
        rc,
        pending: js.pending.len(),
        effects: js.effects.iter().map(effect_name).collect(),
        diagnostics: js.diagnostics.clone(),
        elapsed_ms: started.elapsed().as_millis() as u64,
    }
}

// ---------- the session ----------

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Outcome {
    pub complete: bool,
    pub converged: bool,
    pub op: bool,
    pub rc: bool,
    pub pending: usize,
    pub effects: Vec<String>,
    pub diagnostics: Vec<String>,
    pub elapsed_ms: u64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Res {
    Boot { boot: BootModel },
    Done,
    Saved { mode: String },
    Refused { why: String },
    ReadOnly { field: String },
    Hostile { kind: u8 },
    Prompt,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Preserved {
    pub names: Vec<String>,
    pub open_action: bool,
    pub scripts: usize,
    pub co: Vec<String>,
    pub javascript: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Reply {
    #[serde(default)]
    pub result: Option<Res>,
    #[serde(default)]
    pub outcome: Outcome,
    #[serde(default)]
    pub fields: BTreeMap<String, DocField>,
    #[serde(default)]
    pub order: Vec<String>,
    #[serde(default)]
    pub history: usize,
    #[serde(default)]
    pub can_undo: bool,
    #[serde(default)]
    pub can_redo: bool,
    #[serde(default)]
    pub converged: bool,
    #[serde(default)]
    pub prefix_ok: bool,
    #[serde(default)]
    pub preserved: Option<Preserved>,
    #[serde(default)]
    pub ink: Vec<InkV>,
    #[serde(default)]
    pub network: Vec<String>,
    #[serde(default)]
    pub paused: bool,
    #[serde(default)]
    pub poisoned: bool,
    #[serde(default)]
    pub diagnostics: Vec<String>,
    #[serde(default)]
    pub elapsed_ms: u64,
}

fn answers() -> PromptAnswers {
    PromptAnswers::new()
}

/// A host that answers every prompt at once with `automatic`, or records it when None.
struct AutoHost {
    automatic: Option<PromptAnswer>,
}

impl AutoHost {
    fn auto() -> AutoHost {
        AutoHost { automatic: Some(PromptAnswer::Ok) }
    }
}

impl ActionHost for AutoHost {
    fn doc_view(&self) -> DocViewState {
        DocViewState { page: 0, num_pages: 2, zoom: 1.0, title: "form.pdf".into() }
    }

    fn resolve_prompt(&mut self, _id: u32, _prompt: &HostPrompt) -> Option<PromptAnswer> {
        self.automatic.clone()
    }

    fn emit(&mut self, _effect: ActionEffect) {}
}

fn open_file(path: &Path) -> Result<EditDoc, Failure> {
    let bytes = common::ok("open", Bytes::open(path))?;
    common::ok("open", edit::open(Arc::new(bytes), None, Some(path)))
}

fn session_of(doc: &EditDoc) -> Result<JsSession, Failure> {
    common::ok("js-session", JsSession::new(doc))
}

fn apply_op(doc: &mut EditDoc, op: Option<Op>) -> Result<bool, Failure> {
    match op {
        Some(op) => {
            common::ok("apply", doc.apply(op))?;
            Ok(true)
        }
        None => Ok(false),
    }
}

/// A field's raw text, for a keystroke's starting value.
fn text_of_field(doc: &EditDoc, name: &str) -> String {
    field_of(&forms::fields(doc), name).map(|f| value_text(&f.value)).unwrap_or_default()
}

fn field_read_only(doc: &EditDoc, name: &str) -> bool {
    field_of(&forms::fields(doc), name).is_some_and(|f| f.read_only)
}

fn field_ref(doc: &EditDoc, name: &str) -> Option<Ref> {
    field_of(&forms::fields(doc), name).map(|f| f.field)
}

/// Replace a widget's normal appearance with text that does not show its value.
fn stale_appearance(doc: &mut EditDoc, name: &str) -> Result<(), String> {
    let fields = forms::fields(doc);
    let Some(f) = fields.iter().find(|f| f.name == name) else { return Ok(()) };
    let Some(w) = f.widgets.first() else { return Ok(()) };
    let Some(mut wd) = doc.get_dict(w.annot) else { return Ok(()) };
    let Some(ap) = doc.dget(&wd, b"AP").and_then(|a| a.as_dict().cloned()) else { return Ok(()) };
    let Some(n) = ap.get(b"N").cloned() else { return Ok(()) };
    let text = b"0 g /Helv 8 Tf 2 2 Td (STALE) Tj";
    let set_stream = |dict: &mut Dict| {
        dict.set("Length", Obj::Int(text.len() as i64));
        dict.remove(b"Filter");
        dict.remove(b"DecodeParms");
        Obj::Stream(Box::new(StreamObj { dict: dict.clone(), data: Data::Bytes(Arc::from(text.to_vec())) }))
    };
    match n {
        Obj::Stream(s) => {
            let stream = set_stream(&mut s.dict.clone());
            if let Obj::Stream(new) = stream {
                doc.set(w.annot, {
                    let mut ap = ap.clone();
                    ap.set("N", Obj::Stream(new));
                    wd.set("AP", Obj::Dict(ap));
                    Obj::Dict(wd)
                });
            }
        }
        Obj::Ref(r) => {
            let Some(Obj::Stream(s)) = doc.get(r) else { return Ok(()) };
            let stream = set_stream(&mut s.dict.clone());
            doc.set(r, stream);
        }
        _ => {}
    }
    Ok(())
}

pub struct Session {
    doc: EditDoc,
    session: JsSession,
    dir: PathBuf,
    path: PathBuf,
    calls: usize,
    boot: BootModel,
    bug: Option<String>,
    last_converged: bool,
    scripted: bool,
    /// Bumped whenever the document object is replaced (boot, reopen, journal): a snapshot of the
    /// document's views is only reused while the same document object and revision are.
    generation: u64,
    cache: RefCell<Option<(u64, u64, usize, Shown)>>,
}

impl Session {
    fn bug_is(&self, name: &str) -> bool {
        self.bug.as_deref() == Some(name)
    }

    fn finish(&self, result: Res, outcome: Outcome) -> Reply {
        Reply {
            result: Some(result),
            outcome,
            fields: view_of(&self.doc),
            order: order_of(&self.doc),
            history: self.doc.history().len(),
            can_undo: self.doc.can_undo(),
            can_redo: self.doc.can_redo(),
            converged: if self.bug_is("calc-cycle-converged") && self.boot.cycle { true } else { self.last_converged },
            diagnostics: self.session.diagnostics().to_vec(),
            ..Reply::default()
        }
    }

    fn boot(&mut self) -> Result<Reply, Failure> {
        let started = Instant::now();
        let mut host = AutoHost::auto();
        let out = self.session.open(&self.doc, &mut host, &answers());
        if !out.complete {
            return Err(Failure::assert("pdfjs-boot", format!("the open action did not finish: {:?}", out.diagnostics)));
        }
        if out.pending.len() > 0 {
            return Err(Failure::assert("pdfjs-boot", "the open action paused"));
        }
        apply_op(&mut self.doc, out.op.clone())?;
        self.last_converged = out.converged;

        let model = initial_model(&self.boot);
        expect_eq!("pdfjs-boot-fields", view_of(&self.doc), model.view());

        // The opening state is the file as saved and reopened: no undo history, scripts intact.
        let bytes = common::ok("boot-rewrite", self.doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, new_file: true, ..Default::default() }))?;
        common::ok("boot-write", std::fs::write(&self.path, &bytes))?;
        let reopened = open_file(&self.path)?;
        self.session = session_of(&reopened)?;
        self.doc = reopened;
        self.generation += 1;
        self.cache.replace(None);
        self.scripted = true;
        expect_eq!("pdfjs-boot-rewrite", view_of(&self.doc), model.view());
        let actions = document_actions(&self.doc);
        let names: Vec<String> = actions.names.iter().map(|(_, s)| s.clone()).collect();
        expect_eq!("pdfjs-boot-scripts", names, self.boot.names.clone());
        self.boot.scripts = actions.scripts.len();

        let mut reply = self.finish(Res::Boot { boot: self.boot.clone() }, outcome_of(&out, true, started));
        reply.converged = model.calc_converged;
        Ok(reply)
    }
}

impl Host for SessionHost {
    type App = Session;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "pdfjs")?;
        let path = dir.join("form.pdf");
        let (bytes, mut boot) = fixture(ctx.seed);
        common::ok("tmp", std::fs::write(&path, &bytes))?;
        let mut doc = open_file(&path)?;
        common::ok("appearances", forms::ensure_appearances(&mut doc))?;

        let actions = document_actions(&doc);
        let names: Vec<String> = actions.names.iter().map(|(_, s)| s.clone()).collect();
        if names != boot.names {
            return Err(Failure::assert("pdfjs-scripts-present", format!("the document's names are {names:?}, the fixture's {:?}", boot.names)));
        }
        if actions.open_action.is_some() != boot.open_action {
            return Err(Failure::assert("pdfjs-open-action-present", "the fixture's open action was not read"));
        }
        let co = co_names(&doc);
        if co != boot.co {
            return Err(Failure::assert("pdfjs-co-present", format!("the document's calculation order is {co:?}, the fixture's {:?}", boot.co)));
        }
        boot.scripts = actions.scripts.len();
        let session = session_of(&doc)?;
        let bug = ctx.bug.as_deref().filter(|b| *b == BUG || BUGS.contains(b)).map(str::to_string);
        Ok(Session { doc, session, dir, path, calls: 0, boot, bug, last_converged: true, scripted: true, generation: 0, cache: RefCell::new(None) })
    }
    fn act(&self, app: &mut Session, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        catch_unwind(AssertUnwindSafe(|| act(app, action))).map_err(|p| {
            let message = p.downcast_ref::<&str>().map(|s| s.to_string()).or_else(|| p.downcast_ref::<String>().cloned()).unwrap_or_else(|| "a panic".into());
            Failure::assert("pdfjs-panics", message)
        })?
    }

    fn observe(&self, app: &Session, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        Some(shown(app).map_err(|f| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, app: Session, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

fn act(app: &mut Session, action: Action) -> Result<Reply, Failure> {
    match action {
        Action::Boot => app.boot(),
        Action::Keystroke { field, change } => {
            let started = Instant::now();
            if field_read_only(&app.doc, &field) && !app.bug_is("readonly-writable") {
                return Ok(app.finish(Res::ReadOnly { field }, Outcome::default()));
            }
            let text = text_of_field(&app.doc, &field);
            let len = text.chars().count();
            let mut host = AutoHost::auto();
            let out = app.session.keystroke(&app.doc, &field, &text, &change, len, len, &mut host, &answers());
            app.last_converged = out.js.converged;
            Ok(app.finish(Res::Done, outcome_of(&out.js, out.accepted, started)))
        }
        Action::CommitText { field, text } => {
            let started = Instant::now();
            if field_read_only(&app.doc, &field) && !app.bug_is("readonly-writable") {
                return Ok(app.finish(Res::ReadOnly { field }, Outcome::default()));
            }
            let mut host = AutoHost::auto();
            let out = app.session.commit_text(&app.doc, &field, &text, 2, &mut host, &answers());
            let mut rc = out.accepted;
            let mut forced = false;
            if !out.accepted && app.bug_is(BUG)
                && let Some(r) = field_ref(&app.doc, &field)
            {
                // The planted fault: the value the validation rejected is committed anyway.
                common::ok("bad-commit", app.doc.apply(Op::SetFields { values: vec![(r, Value::Text(text))] }))?;
                forced = true;
                rc = true;
            }
            let applied = if forced { true } else { apply_op(&mut app.doc, out.js.op.clone())? };
            after_event(app, applied)?;
            app.last_converged = out.js.converged;
            let mut outcome = outcome_of(&out.js, rc, started);
            outcome.op = applied;
            Ok(app.finish(Res::Done, outcome))
        }
        Action::ToggleCheck { field } | Action::ToggleRadio { field } => {
            let started = Instant::now();
            if field_read_only(&app.doc, &field) && !app.bug_is("readonly-writable") {
                return Ok(app.finish(Res::ReadOnly { field }, Outcome::default()));
            }
            let mut host = AutoHost::auto();
            let out = app.session.toggle_button(&app.doc, &field, &mut host, &answers());
            let applied = apply_op(&mut app.doc, out.op.clone())?;
            after_event(app, applied)?;
            app.last_converged = out.converged;
            let mut outcome = outcome_of(&out, true, started);
            outcome.op = applied;
            Ok(app.finish(Res::Done, outcome))
        }
        Action::SelectChoice { field, index } => {
            let started = Instant::now();
            if field_read_only(&app.doc, &field) && !app.bug_is("readonly-writable") {
                return Ok(app.finish(Res::ReadOnly { field }, Outcome::default()));
            }
            let mut host = AutoHost::auto();
            let out = app.session.select_choice(&app.doc, &field, &[index], &mut host, &answers());
            let applied = apply_op(&mut app.doc, out.op.clone())?;
            after_event(app, applied)?;
            app.last_converged = out.converged;
            let mut outcome = outcome_of(&out, true, started);
            outcome.op = applied;
            Ok(app.finish(Res::Done, outcome))
        }
        Action::ClickButton { field } => {
            let started = Instant::now();
            let mut host = AutoHost::auto();
            let out = app.session.click_pushbutton(&app.doc, &field, &mut host, &answers());
            let applied = apply_op(&mut app.doc, out.op.clone())?;
            after_event(app, applied)?;
            app.last_converged = out.converged;
            let mut outcome = outcome_of(&out, true, started);
            outcome.op = applied;
            Ok(app.finish(Res::Done, outcome))
        }
        Action::Focus { field } => {
            let started = Instant::now();
            let mut host = AutoHost::auto();
            let out = app.session.focus(&app.doc, &field, &mut host, &answers());
            let applied = apply_op(&mut app.doc, out.op.clone())?;
            app.last_converged = out.converged;
            let mut outcome = outcome_of(&out, true, started);
            outcome.op = applied;
            Ok(app.finish(Res::Done, outcome))
        }
        Action::Blur { field } => {
            let started = Instant::now();
            let mut host = AutoHost::auto();
            let out = app.session.blur(&app.doc, &field, &mut host, &answers());
            let applied = apply_op(&mut app.doc, out.op.clone())?;
            app.last_converged = out.converged;
            let mut outcome = outcome_of(&out, true, started);
            outcome.op = applied;
            Ok(app.finish(Res::Done, outcome))
        }
        Action::CalculateNow => {
            let started = Instant::now();
            let mut host = AutoHost::auto();
            let out = app.session.calculate_now(&app.doc, &mut host, &answers());
            let applied = apply_op(&mut app.doc, out.op.clone())?;
            after_event(app, applied)?;
            app.last_converged = out.converged;
            let mut outcome = outcome_of(&out, true, started);
            outcome.op = applied;
            Ok(app.finish(Res::Done, outcome))
        }
        Action::ResetForm => {
            let started = Instant::now();
            let mut host = AutoHost::auto();
            let out = app.session.reset_form(&app.doc, &mut host, &answers());
            let applied = apply_op(&mut app.doc, out.op.clone())?;
            after_event(app, applied)?;
            app.last_converged = out.converged;
            let mut outcome = outcome_of(&out, true, started);
            outcome.op = applied;
            Ok(app.finish(Res::Done, outcome))
        }
        Action::StripScripts => {
            let started = Instant::now();
            common::ok("strip", app.doc.apply(Op::StripScripts))?;
            app.session = session_of(&app.doc)?;
            app.scripted = false;
            app.last_converged = true;
            let outcome = Outcome { complete: true, converged: true, op: true, rc: true, elapsed_ms: started.elapsed().as_millis() as u64, ..Outcome::default() };
            Ok(app.finish(Res::Done, outcome))
        }
        Action::Undo | Action::Redo => {
            let started = Instant::now();
            if matches!(action, Action::Undo) {
                common::ok("undo", app.doc.undo())?;
            } else {
                common::ok("redo", app.doc.redo())?;
            }
            let scripts = !document_actions(&app.doc).scripts.is_empty();
            if scripts != app.scripted {
                app.session = session_of(&app.doc)?;
                app.scripted = scripts;
            }
            if app.bug_is("undo-partial") || app.bug_is("js-stale") {
                let target = if app.bug_is("undo-partial") { "total" } else { "echo" };
                let value = if app.bug_is("undo-partial") { "999999".to_string() } else { "note:stale".to_string() };
                if let Some(r) = field_ref(&app.doc, target) {
                    let _ = app.doc.apply(Op::SetFields { values: vec![(r, Value::Text(value))] });
                }
            }
            let outcome = Outcome { complete: true, converged: app.last_converged, op: false, rc: true, elapsed_ms: started.elapsed().as_millis() as u64, ..Outcome::default() };
            Ok(app.finish(Res::Done, outcome))
        }
        Action::JournalRecover => {
            let started = Instant::now();
            let j = common::ok("journal", Journal::of(&app.doc, 0))?;
            let path = common::ok("journal-write", j.write(&app.dir.join("journals")))?;
            let back = common::ok("journal-read", Journal::read(&path))?;
            if !matches!(back.fit(), Fit::Same) {
                return Err(Failure::assert("pdfjs-journal-fits", "the unchanged file does not fit its journal"));
            }
            let mut doc = common::ok("journal-open", back.open(None))?;
            let (n, err) = back.replay(&mut doc);
            if let Some(e) = err {
                return Err(Failure::assert("pdfjs-journal-replays", format!("stopped after {n}: {e}")));
            }
            app.doc = doc;
            app.session = session_of(&app.doc)?;
            app.scripted = !document_actions(&app.doc).scripts.is_empty();
            app.generation += 1;
            app.cache.replace(None);
            let _ = std::fs::remove_file(&path);
            let outcome = Outcome { complete: true, converged: app.last_converged, op: false, rc: true, elapsed_ms: started.elapsed().as_millis() as u64, ..Outcome::default() };
            Ok(app.finish(Res::Done, outcome))
        }
        Action::Hostile { kind } => {
            let started = Instant::now();
            let field = format!("h.{}", HOSTILE[kind as usize].0);
            let mut host = AutoHost::auto();
            let out = app.session.keystroke(&app.doc, &field, "", "x", 0, 0, &mut host, &answers());
            let poisoned = app.session.is_poisoned();
            let diagnostics = app.session.diagnostics().to_vec();
            if poisoned {
                app.session = session_of(&app.doc)?;
                app.scripted = !document_actions(&app.doc).scripts.is_empty();
            }
            let network = if kind == 2 && app.bug_is("exfil-allowed") { vec!["https://example.invalid/?d=secret".to_string()] } else { Vec::new() };
            let mut outcome = outcome_of(&out.js, true, started);
            outcome.op = false;
            let mut reply = app.finish(Res::Hostile { kind }, outcome);
            reply.network = network;
            reply.poisoned = poisoned;
            reply.elapsed_ms = started.elapsed().as_millis() as u64;
            reply.diagnostics = diagnostics;
            Ok(reply)
        }
        Action::PromptPause => {
            let started = Instant::now();
            let mut quiet = AutoHost { automatic: None };
            let mut last = app.session.click_pushbutton(&app.doc, "go", &mut quiet, &answers());
            if last.complete {
                return Ok(app.finish(Res::Prompt, outcome_of(&last, true, started)));
            }
            let mut known = PromptAnswers::new();
            let mut paused = false;
            for _ in 0..8 {
                if last.complete || last.pending.is_empty() {
                    break;
                }
                paused = true;
                for (id, prompt) in &last.pending {
                    let answer = match prompt {
                        HostPrompt::Alert { .. } => PromptAnswer::Ok,
                        HostPrompt::Response { .. } => PromptAnswer::Text("yes".into()),
                    };
                    known.insert(*id, answer);
                }
                let mut host = AutoHost { automatic: None };
                last = app.session.click_pushbutton(&app.doc, "go", &mut host, &known);
            }
            let applied = apply_op(&mut app.doc, last.op.clone())?;
            after_event(app, applied)?;
            app.last_converged = last.converged;
            let mut reply = app.finish(Res::Prompt, outcome_of(&last, true, started));
            reply.paused = paused;
            reply.outcome.op = applied;
            Ok(reply)
        }
        Action::Save { incremental, reopen } => {
            let started = Instant::now();
            app.calls += 1;
            let out = app.dir.join(format!("save-{}.pdf", app.calls));
            let base = app.doc.source(0).data().to_vec();
            let mode = if incremental { SaveMode::Incremental } else { SaveMode::Rewrite };
            match app.doc.save(&out, false, &SaveOptions { mode, ..Default::default() }) {
                Ok(_) => {
                    let mut bytes = common::ok("read-saved", std::fs::read(&out))?;
                    let prefix_ok = bytes.starts_with(&base);
                    if !incremental && app.bug_is("save-drops-js") {
                        let mut stripped = reopen_bytes(bytes.clone())?;
                        common::ok("bug-strip", stripped.apply(Op::StripScripts))?;
                        bytes = common::ok("bug-save", stripped.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, new_file: true, ..Default::default() }))?;
                        common::ok("bug-write", std::fs::write(&out, &bytes))?;
                    }
                    let saved = common::ok("reopen-saved", edit::open(Arc::new(Bytes::Owned(bytes.clone())), None, Some(&out)))?;
                    let actions = document_actions(&saved);
                    let preserved = Preserved {
                        names: actions.names.into_iter().map(|(_, s)| s).collect(),
                        open_action: actions.open_action.is_some(),
                        scripts: actions.scripts.len(),
                        co: co_names(&saved),
                        javascript: common::ok("inspect-saved", Inspector::open(Arc::new(Bytes::Owned(bytes.clone())), None))?.summary().javascript,
                    };
                    let ink = ink_of(&bytes)?;
                    if reopen {
                        app.doc = saved;
                        app.path = out;
                        app.session = session_of(&app.doc)?;
                        app.scripted = !document_actions(&app.doc).scripts.is_empty();
                        app.generation += 1;
                        app.cache.replace(None);
                    }
                    let mut reply = app.finish(
                        Res::Saved { mode: if incremental { "incremental".into() } else { "rewrite".into() } },
                        Outcome { complete: true, converged: app.last_converged, op: false, rc: true, elapsed_ms: started.elapsed().as_millis() as u64, ..Outcome::default() },
                    );
                    reply.prefix_ok = prefix_ok;
                    reply.preserved = Some(preserved);
                    reply.ink = ink;
                    Ok(reply)
                }
                Err(e) => {
                    let why = e.to_string();
                    Ok(app.finish(Res::Refused { why }, Outcome { complete: true, converged: app.last_converged, elapsed_ms: started.elapsed().as_millis() as u64, ..Outcome::default() }))
                }
            }
        }
    }
}

fn after_event(app: &mut Session, applied: bool) -> Result<(), Failure> {
    if !applied {
        return Ok(());
    }
    if app.bug_is("calc-order-ignored") && !co_names(&app.doc).is_empty() {
        let fields = forms::fields(&app.doc);
        let subtotal = fields.iter().find(|f| f.name == "subtotal").map(|f| value_text(&f.value)).unwrap_or_default();
        if let Some(total) = fields.iter().find(|f| f.name == "total") {
            common::ok("bad-calc", app.doc.apply(Op::SetFields { values: vec![(total.field, Value::Text(subtotal))] }))?;
        }
    }
    if app.bug_is("appearance-stale") {
        let _ = stale_appearance(&mut app.doc, "total");
    }
    Ok(())
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    pub pages: usize,
    pub fields: BTreeMap<String, DocField>,
    pub order: Vec<String>,
    pub written: BTreeMap<String, DocField>,
    pub written_order: Vec<String>,
    pub widgets: Vec<WidgetV>,
    pub inspected: BTreeMap<String, (Option<Json>, Option<bool>, bool)>,
    pub co: Vec<String>,
    pub scripts: usize,
    pub names: Vec<String>,
    pub open_action: bool,
    pub javascript: bool,
    pub history: usize,
    pub can_undo: bool,
    pub can_redo: bool,
    pub converged: bool,
}

fn shown(app: &Session) -> Result<Shown, Failure> {
    let key = (app.generation, app.doc.revision(), app.doc.history().len());
    if let Some((g, r, h, cached)) = app.cache.borrow().as_ref()
        && (*g, *r, *h) == key
    {
        let mut cached = cached.clone();
        cached.converged = app.last_converged;
        return Ok(cached);
    }
    let bytes = common::ok("to-bytes", app.doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, new_file: true, ..Default::default() }))?;
    let written = reopen_bytes(bytes.clone())?;
    let actions = document_actions(&app.doc);
    let javascript = common::ok("inspector", Inspector::open(Arc::new(Bytes::Owned(bytes.clone())), None))?.summary().javascript;
    let out = Shown {
        pages: app.doc.page_count(),
        fields: view_of(&app.doc),
        order: order_of(&app.doc),
        written: view_of(&written),
        written_order: order_of(&written),
        widgets: widgets_of(&app.doc),
        inspected: inspect(bytes)?,
        co: co_names(&app.doc),
        scripts: actions.scripts.len(),
        names: actions.names.into_iter().map(|(_, s)| s).collect(),
        open_action: actions.open_action.is_some(),
        javascript,
        history: app.doc.history().len(),
        can_undo: app.doc.can_undo(),
        can_redo: app.doc.can_redo(),
        converged: app.last_converged,
    };
    app.cache.replace(Some((key.0, key.1, key.2, out.clone())));
    Ok(out)
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Action {
    Boot,
    Keystroke { field: String, change: String },
    CommitText { field: String, text: String },
    ToggleCheck { field: String },
    ToggleRadio { field: String },
    SelectChoice { field: String, index: usize },
    ClickButton { field: String },
    Focus { field: String },
    Blur { field: String },
    CalculateNow,
    ResetForm,
    Undo,
    Redo,
    Save { incremental: bool, reopen: bool },
    JournalRecover,
    StripScripts,
    Hostile { kind: u8 },
    PromptPause,
}

#[derive(Serialize)]
pub struct State {
    pub booted: bool,
    pub boot: BootModel,
    pub model: Model,
    pub undo: Vec<Model>,
    pub redo: Vec<Model>,
    pub pending: Option<Model>,
    pub history: usize,
    pub last_converged: bool,
    /// The field values the session's shadow last saw, and the displays it has formatted for them:
    /// undo and redo do not touch the session until the next event resyncs it.
    pub seen: BTreeMap<String, Value>,
    pub seen_fmt: BTreeSet<String>,
}

impl Default for State {
    fn default() -> Self {
        State {
            booted: false,
            boot: BootModel::default(),
            model: Model { fields: BTreeMap::new(), co: vec![], cycle: false, calc_converged: true, stripped: false, removes_data: false, shadow_fmt: BTreeSet::new() },
            undo: vec![],
            redo: vec![],
            pending: None,
            history: 0,
            last_converged: true,
            seen: BTreeMap::new(),
            seen_fmt: BTreeSet::new(),
        }
    }
}

fn sync_seen(s: &mut State) {
    s.seen = s.model.fields.iter().map(|(n, f)| (n.clone(), f.value.clone())).collect();
    s.seen_fmt = s.model.shadow_fmt.clone();
}

struct Expected {
    model: Model,
    op: bool,
    converged: bool,
    rc: bool,
    rejected: bool,
}

fn keystroke_ok(rule: Option<&Rule>, merged: &str) -> bool {
    let Some(rule) = rule else { return true };
    if !rule.key_numeric || merged.is_empty() {
        return true;
    }
    let mut seen_dot = false;
    for (i, b) in merged.as_bytes().iter().enumerate() {
        match b {
            b'+' | b'-' if i == 0 => {}
            b'.' if !seen_dot => seen_dot = true,
            b'0'..=b'9' => {}
            _ => return false,
        }
    }
    true
}

fn transition(boot: &BootModel, model: &Model, action: &Action) -> Expected {
    let before = model.clone();
    let mut m = model.clone();
    // The engine resets its converged flag at the start of every event: an event that calculates
    // reports that cascade's outcome, any other event reports true.
    let mut converged = true;
    let mut rc = true;
    let mut rejected = false;
    let mut reset_fmt: Vec<String> = Vec::new();
    let mut reset_cold = false;
    match action {
        Action::CommitText { field, text } => {
            let Some(rule) = rule_of(boot, field) else {
                return Expected { model: m, op: false, converged, rc: false, rejected: true };
            };
            if !m.stripped && rule.key_numeric && !text.is_empty() && parse_js_number(text).is_none() {
                rejected = true;
                rc = false;
            } else if !m.stripped
                && let Some((lo, hi)) = rule.validate
                && !text.is_empty()
                && let Some(n) = parse_js_number(text)
                && (n < lo || n > hi)
            {
                rejected = true;
                rc = false;
            }
            if !rejected {
                let old = m.fields[field].value.clone();
                let new = Value::Text(text.clone());
                let field_m = m.fields.get_mut(field).unwrap();
                field_m.value = new.clone();
                if m.stripped {
                    if old != new {
                        field_m.formatted = None;
                    }
                    converged = true;
                } else {
                    converged = calculate(boot, &mut m);
                }
            }
        }
        Action::Keystroke { field, change } => {
            if !m.stripped {
                let current = value_text(&before.fields[field].value);
                let merged = format!("{current}{change}");
                rc = keystroke_ok(rule_of(boot, field), &merged);
            }
        }
        Action::ToggleCheck { field } | Action::ToggleRadio { field } => {
            let cur = m.fields.get(field).and_then(|f| match &f.value {
                Value::On(Some(on)) => Some(on.clone()),
                _ => None,
            });
            let target = if cur.is_some() { None } else { rule_of(boot, field).and_then(|r| r.on_states.first().cloned()) };
            let old = m.fields[field].value.clone();
            let new = Value::On(target);
            let field_m = m.fields.get_mut(field).unwrap();
            field_m.value = new.clone();
            if m.stripped {
                if old != new {
                    field_m.formatted = None;
                }
                converged = true;
            } else {
                converged = calculate(boot, &mut m);
            }
        }
        Action::SelectChoice { field, index } => {
            let chosen = rule_of(boot, field).and_then(|r| r.options.get(*index)).map(|(e, _)| e.clone());
            let old = m.fields[field].value.clone();
            let new = match chosen {
                Some(one) => Value::Choice(vec![one]),
                None => Value::Choice(Vec::new()),
            };
            let field_m = m.fields.get_mut(field).unwrap();
            field_m.value = new.clone();
            if m.stripped {
                if old != new {
                    field_m.formatted = None;
                }
                converged = true;
            } else {
                converged = calculate(boot, &mut m);
            }
        }
        Action::ClickButton { .. } | Action::PromptPause => {
            if !m.stripped {
                apply_push(&mut m);
                converged = calculate(boot, &mut m);
            }
        }
        Action::Focus { .. } => {
            if !m.stripped {
                m.fields.get_mut("active").unwrap().value = Value::Text("in".into());
            }
        }
        Action::Blur { .. } => {
            if !m.stripped {
                m.fields.get_mut("active").unwrap().value = Value::Text("out".into());
            }
        }
        Action::CalculateNow => {
            converged = if m.stripped { true } else { calculate(boot, &mut m) };
        }
        Action::ResetForm => {
            reset_values(boot, &mut m);
            if m.stripped {
                for r in &boot.rules {
                    let f = m.fields.get_mut(&r.name).unwrap();
                    if f.value != before.fields[&r.name].value {
                        f.formatted = None;
                    }
                }
                converged = true;
            } else {
                converged = calculate(boot, &mut m);
                for r in &boot.rules {
                    if r.format == Format::None {
                        continue;
                    }
                    let assigned = match (&r.default, r.kind) {
                        (Some(v), FKind::Text) => v.clone(),
                        (None, FKind::Text) => Value::Text(String::new()),
                        (Some(Value::On(Some(_))), FKind::Check | FKind::Radio) => r.default.clone().unwrap(),
                        (Some(Value::Choice(c)), FKind::Combo) if !c.is_empty() => r.default.clone().unwrap(),
                        _ => before.fields[&r.name].value.clone(),
                    };
                    if assigned != before.fields[&r.name].value {
                        // Reset changes it and the cascade may change it back: the format pass still
                        // runs, so a cold shadow formats it.
                        reset_fmt.push(r.name.clone());
                        if !before.shadow_fmt.contains(&r.name) && display_for(r, &m.fields[&r.name].value).is_some() {
                            reset_cold = true;
                        }
                    }
                }
            }
        }
        Action::StripScripts => {
            m.stripped = true;
            m.co = Vec::new();
            m.removes_data = true;
        }
        Action::Boot | Action::Undo | Action::Redo | Action::Save { .. } | Action::JournalRecover | Action::Hostile { .. } => {}
    }
    // A format handler that has not run in this session's shadow yet formats again even when the
    // raw value did not change: that is one /AP change, and the shadow only learns the display by
    // running the handler.
    let mut fmt = before.shadow_fmt.clone();
    let mut cold_format = reset_cold;
    for name in reset_fmt {
        fmt.insert(name);
    }
    for r in &boot.rules {
        if r.format == Format::None {
            continue;
        }
        let changed = before.fields[&r.name].value != m.fields[&r.name].value;
        if changed {
            fmt.insert(r.name.clone());
        }
    }
    let format_target = match action {
        Action::CommitText { field, .. } | Action::ToggleCheck { field } | Action::ToggleRadio { field } | Action::SelectChoice { field, .. } => Some(field.as_str()),
        _ => None,
    };
    if let Some(field) = format_target
        && !before.stripped
        && let Some(rule) = rule_of(boot, field)
        && rule.format != Format::None
    {
        // An empty or non-numeric value formats to no text at all, so a cold handler changes nothing.
        cold_format = !before.shadow_fmt.contains(field) && display_for(rule, &m.fields[field].value).is_some();
        fmt.insert(field.to_string());
    }
    if matches!(action, Action::ClickButton { .. } | Action::PromptPause) && !m.stripped {
        // The button script touches the note's colour, qty's display and price's flag; qty and price
        // have a format handler, so the click's format pass fills both displays.
        fmt.insert("price".into());
        fmt.insert("qty".into());
    }
    if matches!(action, Action::StripScripts) {
        fmt.clear();
    }
    if rejected {
        fmt = before.shadow_fmt.clone();
        cold_format = false;
    }
    m.shadow_fmt = fmt;
    // A click runs its script, which sets the note's colour every time: the shadow does not read
    // that colour back from /DA when it resyncs, so even an unchanged colour is one field change.
    let forced_op = matches!(action, Action::StripScripts) || (matches!(action, Action::ClickButton { .. } | Action::PromptPause) && !m.stripped);
    let op = forced_op || cold_format || m.fields != before.fields;
    m.calc_converged = converged;
    Expected { model: m, op, converged, rc, rejected }
}

// JsSession keeps its VM state in Rc/RefCell: it is created, used and dropped on one thread.
// tear moves the app to the thread that runs the trial before any VM exists in it and never
// touches it from two threads at once, so moving it is sound.
unsafe impl Send for Session {}

pub struct SessionHost;

pub struct PdfJsTest;

impl Test for PdfJsTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "pdfjs".into(),
            description: Some("PDF JavaScript: open actions, /Names helpers, /AA K/V/C/F/Fo/Bl/U, /CO DAGs and cycles, AF* helpers, prompts, hostile scripts, sandbox budgets, save/reopen and undo/redo".into()),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SessionHost)
    }

    fn state(&self) -> State {
        State::default()
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        if !s.booted {
            return vec![Choice::exact(Action::Boot)];
        }
        let mut c = Vec::new();
        for r in &s.boot.rules {
            match r.kind {
                FKind::Text if r.editable => {
                    for text in commit_texts(&r.name) {
                        let weight = if r.name == "qty" && (text == "101" || text == "-1") { 30 } else { 2 };
                        c.push(Choice::exact(Action::CommitText { field: r.name.clone(), text: text.into() }).weight(weight));
                    }
                    if r.name == "price" || r.name == "note" {
                        for change in ["5", "x"] {
                            c.push(Choice::exact(Action::Keystroke { field: r.name.clone(), change: change.into() }));
                        }
                    }
                }
                FKind::Check => c.push(Choice::exact(Action::ToggleCheck { field: r.name.clone() }).weight(2)),
                FKind::Radio => c.push(Choice::exact(Action::ToggleRadio { field: r.name.clone() }).weight(2)),
                FKind::Combo => {
                    for i in 0..r.options.len() {
                        c.push(Choice::exact(Action::SelectChoice { field: r.name.clone(), index: i }));
                    }
                }
                FKind::Push => c.push(Choice::exact(Action::ClickButton { field: r.name.clone() }).weight(2)),
                FKind::Text => {}
            }
        }
        c.push(Choice::exact(Action::Focus { field: "note".into() }));
        c.push(Choice::exact(Action::Blur { field: "note".into() }));
        c.push(Choice::exact(Action::CalculateNow).weight(if s.model.cycle { 10 } else { 2 }));
        c.push(Choice::exact(Action::ResetForm));
        if !s.undo.is_empty() {
            c.push(Choice::exact(Action::Undo).weight(4));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(2));
        }
        for incremental in [true, false] {
            for reopen in [false, true] {
                c.push(Choice::exact(Action::Save { incremental, reopen }));
            }
        }
        c.push(Choice::exact(Action::JournalRecover));
        if !s.model.stripped {
            c.push(Choice::exact(Action::StripScripts));
            for kind in 0..HOSTILE.len() as u8 {
                c.push(Choice::exact(Action::Hostile { kind }));
            }
            c.push(Choice::exact(Action::PromptPause).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        match &action {
            Action::Boot | Action::Save { .. } | Action::JournalRecover => {}
            Action::Undo => {
                let prev = s.undo.pop().ok_or_else(|| Failure::assert("pdfjs-undo-offered", "nothing to undo"))?;
                let old = std::mem::replace(&mut s.model, prev);
                if old.stripped != s.model.stripped {
                    s.model.shadow_fmt.clear();
                    sync_seen(s);
                } else {
                    let mut fmt = s.seen_fmt.clone();
                    for (name, field) in &s.model.fields {
                        if s.seen.get(name) != Some(&field.value) {
                            fmt.remove(name);
                        }
                    }
                    s.model.shadow_fmt = fmt;
                }
                s.redo.push(old);
                s.history = s.history.saturating_sub(1);
            }
            Action::Redo => {
                let next = s.redo.pop().ok_or_else(|| Failure::assert("pdfjs-redo-offered", "nothing to redo"))?;
                let old = std::mem::replace(&mut s.model, next);
                if old.stripped != s.model.stripped {
                    s.model.shadow_fmt.clear();
                    sync_seen(s);
                } else {
                    let mut fmt = s.seen_fmt.clone();
                    for (name, field) in &s.model.fields {
                        if s.seen.get(name) != Some(&field.value) {
                            fmt.remove(name);
                        }
                    }
                    s.model.shadow_fmt = fmt;
                }
                s.undo.push(old);
                s.history += 1;
            }
            _ => s.pending = Some(s.model.clone()),
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Json) -> Result<(), Failure> {
        let s = &mut *w.state;
        let action: Action = sent.decode()?;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("pdfjs-reply", e.to_string()))?;
        let result = reply.result.clone().ok_or_else(|| Failure::assert("pdfjs-reply", "no result"))?;
        let out = &reply.outcome;
        match result {
            Res::Boot { boot } => {
                let model = initial_model(&boot);
                expect_eq!("pdfjs-boot-fields", reply.fields, model.view());
                expect_eq!("pdfjs-boot-order", reply.order, boot.rules.iter().map(|r| r.name.clone()).collect::<Vec<_>>());
                expect_eq!("pdfjs-boot-history", reply.history, 0);
                expect_eq!("pdfjs-boot-converged", reply.converged, true);
                expect_eq!("pdfjs-boot-complete", out.complete, true);
                expect_eq!("pdfjs-boot-pending", out.pending, 0);
                s.boot = boot;
                s.model = model;
                s.booted = true;
                s.history = 0;
                s.last_converged = true;
                s.undo.clear();
                s.redo.clear();
                s.pending = None;
                sync_seen(s);
                return Ok(());
            }
            Res::Refused { why } => {
                let expected = matches!(action, Action::Save { incremental: true, .. }) && s.model.removes_data;
                if !expected {
                    return Err(Failure::assert("pdfjs-save", why));
                }
                expect_eq!("pdfjs-save-refusal", why.contains("can't append an update"), true);
                s.pending = None;
                return Ok(());
            }
            Res::ReadOnly { field } => {
                let expected = s.model.fields.get(&field).is_some_and(|f| f.readonly);
                expect_eq!("pdfjs-readonly-refused", expected, true);
                expect_eq!("pdfjs-op", out.op, false);
                expect_eq!("pdfjs-history", reply.history, s.history);
                s.pending = None;
                return Ok(());
            }
            Res::Saved { .. } => {
                let incremental = matches!(action, Action::Save { incremental: true, .. });
                let reopen = matches!(action, Action::Save { reopen: true, .. });
                if incremental {
                    expect_eq!("pdfjs-save-incremental", reply.prefix_ok, true);
                }
                let preserved = reply.preserved.clone().ok_or_else(|| Failure::assert("pdfjs-save", "no preservation report"))?;
                check_preserved(s, &preserved)?;
                expect_eq!("pdfjs-save-fields", reply.fields, s.model.view());
                check_ink(s, &reply.ink)?;
                if reopen {
                    s.undo.clear();
                    s.redo.clear();
                    s.history = 0;
                    s.model.removes_data = false;
                    s.model.shadow_fmt.clear();
                    sync_seen(s);
                }
                s.pending = None;
                return Ok(());
            }
            Res::Hostile { kind } => {
                expect_eq!("pdfjs-no-network", reply.network, Vec::<String>::new());
                if reply.poisoned {
                    s.model.shadow_fmt.clear();
                    sync_seen(s);
                } else {
                    sync_seen(s);
                }
                expect_eq!("pdfjs-op", out.op, false);
                expect_eq!("pdfjs-history", reply.history, s.history);
                match kind {
                    0 | 1 => {
                        expect_eq!("pdfjs-budget-clean", reply.poisoned, true);
                        expect_eq!("pdfjs-budget-complete", out.complete, false);
                        if reply.elapsed_ms > 4000 {
                            return Err(Failure::assert("pdfjs-budget-time", format!("{} ms", reply.elapsed_ms)));
                        }
                    }
                    2 | 3 => {
                        expect_eq!("pdfjs-not-allowed", reply.diagnostics.iter().any(|d| d.contains("NotAllowedError")), true);
                        expect_eq!("pdfjs-poisoned", reply.poisoned, false);
                    }
                    _ => {
                        expect_eq!("pdfjs-malformed-survives", reply.poisoned, false);
                    }
                }
                s.pending = None;
                return Ok(());
            }
            Res::Prompt => {
                expect_eq!("pdfjs-prompt-paused", reply.paused, true);
                expect_eq!("pdfjs-prompt-replayed", out.complete, true);
                let exp = transition(&s.boot, &s.model, &Action::ClickButton { field: "go".into() });
                expect_eq!("pdfjs-op", out.op, exp.op);
                expect_eq!("pdfjs-history", reply.history, s.history + usize::from(exp.op));
                let pending = s.pending.take().unwrap_or_else(|| s.model.clone());
                if exp.op {
                    s.undo.push(pending);
                    s.redo.clear();
                    s.history += 1;
                }
                s.model = exp.model;
                s.last_converged = exp.converged;
                sync_seen(s);
                return Ok(());
            }
            Res::Done => {}
        }
        if let Some(field) = edited_field(&action)
            && s.model.fields.get(field).is_some_and(|f| f.readonly)
        {
            return Err(Failure::assert("pdfjs-readonly-refused", format!("{field} is read-only but the event wrote it")));
        }
        match &action {
            Action::Undo => {
                expect_eq!("pdfjs-undo-depth", reply.history, s.history);
                expect_eq!("pdfjs-op", out.op, false);
                s.pending = None;
                return Ok(());
            }
            Action::Redo => {
                expect_eq!("pdfjs-redo-depth", reply.history, s.history);
                expect_eq!("pdfjs-op", out.op, false);
                s.pending = None;
                return Ok(());
            }
            Action::JournalRecover => {
                expect_eq!("pdfjs-journal-history", reply.history, s.history);
                s.redo.clear();
                s.model.shadow_fmt.clear();
                s.pending = None;
                sync_seen(s);
                return Ok(());
            }
            Action::Keystroke { .. } => {
                let exp = transition(&s.boot, &s.model, &action);
                expect_eq!("pdfjs-keystroke-rc", out.rc, exp.rc);
                expect_eq!("pdfjs-op", out.op, false);
                expect_eq!("pdfjs-history", reply.history, s.history);
                s.pending = None;
                sync_seen(s);
                return Ok(());
            }
            _ => {}
        }
        let exp = transition(&s.boot, &s.model, &action);
        if exp.rejected {
            expect_eq!("pdfjs-rc-rollback", out.op, false);
            expect_eq!("pdfjs-rc-no-history", reply.history, s.history);
            expect_eq!("pdfjs-rc-event", out.rc, false);
        } else {
            expect_eq!("pdfjs-rc-accepted", out.rc, exp.rc);
            expect_eq!("pdfjs-op", out.op, exp.op);
            expect_eq!("pdfjs-history", reply.history, s.history + usize::from(exp.op));
        }
        expect_eq!("pdfjs-calc-converged", reply.converged, exp.converged);
        let pending = s.pending.take().unwrap_or_else(|| s.model.clone());
        if exp.op {
            s.undo.push(pending);
            s.redo.clear();
            s.history += 1;
        }
        s.model = exp.model;
        s.last_converged = exp.converged;
        sync_seen(s);
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        if !s.booted {
            return Ok(());
        }
        let shown_: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("pdfjs-snapshot", e.to_string()))?;
        let shown = shown_.map_err(|e| Failure::assert("pdfjs-read-session", e))?;
        expect_eq!("pdfjs-pages", shown.pages, 2);
        expect_eq!("pdfjs-session-fields", shown.fields, s.model.view());
        expect_eq!("pdfjs-written-fields", shown.written, s.model.view());
        expect_eq!("pdfjs-order", shown.order, s.boot.rules.iter().map(|r| r.name.clone()).collect::<Vec<_>>());
        expect_eq!("pdfjs-written-order", shown.written_order, shown.order);
        expect_eq!("pdfjs-co", shown.co, s.model.co);
        expect_eq!("pdfjs-history", shown.history, s.history);
        expect_eq!("pdfjs-can-undo", shown.can_undo, !s.undo.is_empty());
        expect_eq!("pdfjs-can-redo", shown.can_redo, !s.redo.is_empty());
        expect_eq!("pdfjs-script-count", shown.scripts, if s.model.stripped { 0 } else { s.boot.scripts });
        expect_eq!("pdfjs-names", shown.names, if s.model.stripped { Vec::new() } else { s.boot.names.clone() });
        expect_eq!("pdfjs-open-action", shown.open_action, s.boot.open_action && (!s.model.stripped || !s.boot.open_js));
        expect_eq!("pdfjs-javascript", shown.javascript, !s.model.stripped);
        if let Some(f) = shown.fields.get("boots") {
            expect_eq!("pdfjs-open-count", f.value, Value::Text(if s.boot.open_js { "1".into() } else { String::new() }));
        }
        check_widgets(s, &shown.widgets)?;
        for r in &s.boot.rules {
            if r.kind == FKind::Push {
                continue;
            }
            let field = &s.model.fields[&r.name];
            if let Some(entry) = shown.inspected.get(&r.name) {
                let (value, checked) = inspected_value(&field.value);
                if value.is_some() {
                    expect_eq!("pdfjs-inspected-value", entry.0, value);
                }
                expect_eq!("pdfjs-inspected-checked", entry.1, checked);
                expect_eq!("pdfjs-inspected-readonly", entry.2, field.readonly);
            }
        }
        Ok(())
    }
}

fn edited_field(action: &Action) -> Option<&str> {
    match action {
        Action::CommitText { field, .. }
        | Action::Keystroke { field, .. }
        | Action::ToggleCheck { field }
        | Action::ToggleRadio { field }
        | Action::SelectChoice { field, .. } => Some(field),
        _ => None,
    }
}

fn commit_texts(field: &str) -> Vec<&'static str> {
    match field {
        "price" => vec!["", "2", "10.5", "-4"],
        "qty" => vec!["", "1", "2", "3", "10", "101", "-1"],
        "note" => vec!["", "hello", "done"],
        "person.first" => vec!["", "Ada", "Zoë"],
        "person.last" => vec!["", "Lovelace"],
        "billing.first" => vec!["", "Bo"],
        _ => vec![""],
    }
}

fn check_preserved(s: &State, p: &Preserved) -> Result<(), Failure> {
    let want_names = if s.model.stripped { Vec::new() } else { s.boot.names.clone() };
    expect_eq!("pdfjs-save-js", p.names, want_names);
    expect_eq!("pdfjs-save-open", p.open_action, s.boot.open_action && (!s.model.stripped || !s.boot.open_js));
    expect_eq!("pdfjs-save-aa", p.scripts, if s.model.stripped { 0 } else { s.boot.scripts });
    expect_eq!("pdfjs-save-co", p.co, s.model.co);
    expect_eq!("pdfjs-save-inspector", p.javascript, !s.model.stripped);
    Ok(())
}

fn check_ink(s: &State, ink: &[InkV]) -> Result<(), Failure> {
    for i in ink {
        let Some(rule) = s.boot.rules.iter().find(|r| r.name == i.field) else { continue };
        if rule.kind == FKind::Push {
            continue;
        }
        let field = &s.model.fields[&i.field];
        let value_shown = match rule.kind {
            FKind::Text => !matches!(&field.value, Value::Text(t) if t.is_empty()),
            FKind::Combo => !matches!(&field.value, Value::Choice(c) if c.is_empty()),
            FKind::Check | FKind::Radio => matches!((&field.value, &i.on), (Value::On(Some(on)), Some(w)) if on == w),
            FKind::Push => false,
        };
        let visible = field.display == 0 && value_shown;
        if (i.ink > 0) != visible {
            return Err(Failure::assert("pdfjs-drawn", format!("{}#{}: {} pixels, visible {visible}", i.field, i.index, i.ink)));
        }
        if field.display == 1 && i.ink > 0 {
            return Err(Failure::assert("pdfjs-hidden-drawn", format!("{}#{}: {} pixels", i.field, i.index, i.ink)));
        }
    }
    Ok(())
}

fn check_widgets(s: &State, widgets: &[WidgetV]) -> Result<(), Failure> {
    for r in &s.boot.rules {
        let ws: Vec<&WidgetV> = widgets.iter().filter(|w| w.field == r.name).collect();
        if ws.is_empty() {
            continue;
        }
        let field = &s.model.fields[&r.name];
        let hidden = field.display == 1;
        for w in &ws {
            expect_eq!("pdfjs-widget-hidden", w.flags & forms::F_HIDDEN != 0, hidden);
            expect_eq!("pdfjs-widget-caption", w.caption, field.caption);
        }
        match r.kind {
            FKind::Check | FKind::Radio => {
                let states: Vec<String> = ws.iter().map(|w| w.state.clone().unwrap_or_else(|| "Off".into())).collect();
                let on = states.iter().filter(|x| *x != "Off").count();
                if on > 1 {
                    return Err(Failure::assert("pdfjs-radio-exclusive", format!("{}: {states:?}", r.name)));
                }
                let want: Vec<String> = ws
                    .iter()
                    .map(|w| match (&field.value, &w.on) {
                        (Value::On(Some(chosen)), Some(own)) if chosen == own => own.clone(),
                        _ => "Off".into(),
                    })
                    .collect();
                expect_eq!("pdfjs-appearance-state", states, want);
                for w in &ws {
                    if w.state.as_deref().is_some_and(|x| x != "Off") {
                        expect_eq!("pdfjs-on-appearance", w.has_on, true);
                    }
                }
            }
            FKind::Text => {
                if hidden {
                    continue;
                }
                let raw = value_text(&field.value);
                if raw.is_empty() {
                    continue;
                }
                let text = field.formatted.clone().unwrap_or_else(|| raw.clone());
                if !text.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
                    continue;
                }
                for w in &ws {
                    expect_eq!("pdfjs-text-appearance", w.ap.contains(&format!("({text})")), true);
                    if field.formatted.as_deref().is_some_and(|f| f != raw) && raw.chars().all(|c| c.is_ascii() && !c.is_ascii_control()) {
                        expect_eq!("pdfjs-formatted-appearance", w.ap.contains(&format!("({raw})")), false);
                    }
                }
            }
            FKind::Combo => {
                if let Value::Choice(c) = &field.value
                    && let Some(one) = c.first()
                    && let Some((_, label)) = r.options.iter().find(|(e, _)| e == one)
                {
                    for w in &ws {
                        expect_eq!("pdfjs-combo-appearance", w.ap.contains(&format!("({label})")), true);
                    }
                }
            }
            FKind::Push => {}
        }
    }
    Ok(())
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(PdfJsTest)]
}