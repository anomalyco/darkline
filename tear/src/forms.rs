//! Form filling (reader-ops' forms through EditDoc): a text field with a widget on each of two
//! pages, a check box, a radio group across both pages, a combo box and a list box, filled and
//! cleared, mixed with undo and redo, page edits that move, duplicate and delete the pages the
//! widgets sit on, another copy of the form inserted (as the phones insert a file), saves
//! (incremental and rewrite) read back and reopened, and a crash recovered from the journal. After
//! every step the session's fields, the fields of what saving would write (read by the editor and
//! by the inspector), radio exclusivity and the widgets' appearances are checked against the model.

use crate::common;
use reader_core::{Bitmap, CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::form_author::{FieldKindSpec, FieldPatch, FieldSpec, LookPatch};
use reader_ops::edit::forms::{self, Kind, Value};
use reader_ops::edit::journal::{Fit, Journal};
use reader_ops::edit::{self, AssembleOptions, EditDoc, Op, Pick, SaveMode, SaveOptions};
use reader_ops::inspect::Inspector;
use reader_ops::pdf::{Obj, Ref};
use serde::{Deserialize, Serialize};
use serde_json::{Value as Json, json};
use std::collections::btree_map::Entry;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq, g};

/// Planted in this host, not in the core: choosing another radio button leaves the one that was
/// on showing on. Proves the exclusivity checks can fail.
const BUG: &str = "radio-left-on";
/// Planted via `--bug-name`: reproduces pre-fix `Inspector::form` where `c.get::<Dict>(b"Parent")`
/// hit `hayro-syntax`'s `parent_chain` guard and dropped inherited parent attributes across `/Kids`.
const BUG_PARENT_INHERIT: &str = "form-inspect-drops-parent-inheritance";
/// Planted via `--bug-name`: reproduces the pre-fix check box appearance that filled its box with
/// white instead of leaving the page's printed box and background showing through.
const BUG_CHECKBOX_PAINTS_WHITE: &str = "checkbox-paints-white";
/// Planted via `--bug-name`: reproduces the pre-fix check box appearance that omitted its turn
/// matrix, so a check mark on a rotated page is drawn turned with the page.
const BUG_ROTATED_TICK_UNTURNED: &str = "rotated-tick-unturned";
/// Planted via `--bug-name`: re-detection ignores the form's existing fields, so fields already
/// added (or skipped) keep being offered as blanks.
const BUG_DETECT_IGNORES_EXISTING: &str = "detect-ignores-existing";
const DETECT_TURNS: [i32; 3] = [90, 180, 270];
const INHERIT_TEXTS: [&str; 4] = ["Ada Lovelace", "Bo Li", "Order 42", "Parent Value"];
const INHERIT_CHOICES: [(&str, &str); 3] = [("e0", "Alpha"), ("e1", "Beta"), ("e2", "Gamma")];
const HOST: &str = "session";
/// The fixture's pages, told apart by their widths: the first two carry the widgets.
const WIDTHS: [u32; 3] = [300, 320, 340];
const MAX_PAGES: usize = 8;
/// The width of the page of a file without a form, inserted.
const PLAIN: u32 = 360;
const MAX_SOURCES: usize = 3;
const TEXTS: [&str; 5] = ["Ada", "Bo Li", "", "Zoë (née) €5", "Łódź 日本"];
const COLOURS: [(&str, &str); 3] = [("r", "Red"), ("g", "Green"), ("b", "Blue")];
const DAYS: [&str; 3] = ["Mon", "Tue", "Wed"];
/// The fixture's fields, in the order of its /Fields.
const FIELDS: [&str; 7] = ["name", "agree", "size", "colour", "days", "person.first", "person.last"];

/// A widget is named by its field and its left edge ("size@60"); a field renamed when two copies
/// of the form are merged ("size_2", "person_2.first") keeps its family, the names without the
/// suffixes.
fn field_of(key: &str) -> &str {
    key.split('@').next().unwrap_or(key)
}

fn family(name: &str) -> String {
    name.split('.').map(|p| p.split('_').next().unwrap_or(p)).collect::<Vec<_>>().join(".")
}

/// The top-level field a field is under (the one merging renames).
fn top(name: &str) -> &str {
    name.split('.').next().unwrap_or(name)
}

fn renamed(key: &str, name: &str) -> String {
    format!("{name}@{}", key.split('@').nth(1).unwrap_or(""))
}

/// The on-state an authored check box or radio button widget names. The third size button has
/// no /AP, so reader-ops gives it a unique state from its place in the group: Opt2 (see
/// values_for, which takes the states the editor reports once a save or assembly may have changed
/// them).
fn on_of(key: &str) -> Option<&'static str> {
    match renamed(key, &family(field_of(key))).as_str() {
        "agree@20" => Some("Yes"),
        "size@20" => Some("S"),
        "size@60" => Some("M"),
        "size@100" => Some("Opt2"),
        _ => None,
    }
}

fn fixture() -> Vec<u8> {
    let ap = |on: &str| format!("/AS /Off /AP << /N << /{on} 8 0 R /Off 9 0 R >> >>");
    let w = "/Type /Annot /Subtype /Widget";
    let (p1, p2) = ("/P 3 0 R", "/P 4 0 R");
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [10 0 R 13 0 R 14 0 R 18 0 R 19 0 R 20 0 R] /DA (/Helv 0 Tf 0 g) /DR << /Font << /Helv 7 0 R >> >> >> >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 6 0 R /Annots [11 0 R 13 0 R 15 0 R 19 0 R 21 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 320 400] /Contents 6 0 R /Annots [12 0 R 16 0 R 17 0 R 18 0 R 22 0 R] >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 340 400] /Contents 6 0 R >>".into(),
        "<< /Length 0 >>\nstream\n\nendstream".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /XObject /Subtype /Form /BBox [0 0 14 14] /Length 18 >>\nstream\n0 g 2 2 10 10 re f\nendstream".into(),
        "<< /Type /XObject /Subtype /Form /BBox [0 0 14 14] /Length 0 >>\nstream\n\nendstream".into(),
        "<< /FT /Tx /T (name) /Kids [11 0 R 12 0 R] >>".into(),
        format!("<< /Parent 10 0 R {w} {p1} /Rect [20 350 200 370] >>"),
        format!("<< /Parent 10 0 R {w} {p2} /Rect [40 350 220 370] >>"),
        format!("<< /FT /Btn /T (agree) /V /Off {w} {p1} /Rect [20 320 34 334] {} >>", ap("Yes")),
        "<< /FT /Btn /T (size) /Ff 49152 /V /Off /Kids [15 0 R 16 0 R 17 0 R] >>".into(),
        format!("<< /Parent 14 0 R {w} {p1} /Rect [20 290 34 304] {} >>", ap("S")),
        format!("<< /Parent 14 0 R {w} {p2} /Rect [60 290 74 304] {} >>", ap("M")),
        format!("<< /Parent 14 0 R {w} {p2} /Rect [100 290 114 304] /AS /Off >>"),
        format!("<< /FT /Ch /T (colour) /Ff 131072 /Opt [[(r) (Red)] [(g) (Green)] [(b) (Blue)]] {w} {p2} /Rect [20 250 200 270] >>"),
        format!("<< /FT /Ch /T (days) /Ff 2097152 /Opt [(Mon) (Tue) (Wed)] {w} {p1} /Rect [20 150 200 240] >>"),
        "<< /T (person) /FT /Tx /Kids [21 0 R 22 0 R] >>".into(),
        format!("<< /Parent 20 0 R /T (first) {w} /P 3 0 R /Rect [20 100 200 120] >>"),
        format!("<< /Parent 20 0 R /T (last) {w} /P 4 0 R /Rect [20 100 200 120] >>"),
    ])
}

/// A document of the session, as the model knows it: its widgets page by page, its form's fields
/// in order, and (for the inserted copies, which aren't filled) their values.
#[derive(Clone, Debug, Serialize)]
pub struct SrcM {
    pub widgets: Vec<Vec<String>>,
    pub fields: Vec<String>,
    pub values: BTreeMap<String, Value>,
}

fn fixture_model() -> SrcM {
    let k = |s: &[&str]| s.iter().map(|x| x.to_string()).collect();
    let text = || Value::Text(String::new());
    let values = [("name", text()), ("agree", Value::On(None)), ("size", Value::On(None)), ("colour", Value::Choice(vec![])), ("days", Value::Choice(vec![])), ("person.first", text()), ("person.last", text())];
    SrcM {
        widgets: vec![k(&["name@20", "agree@20", "size@20", "days@20", "person.first@20"]), k(&["name@40", "size@60", "size@100", "colour@20", "person.last@20"]), vec![]],
        fields: FIELDS.iter().map(|f| f.to_string()).collect(),
        values: values.into_iter().map(|(n, v)| (n.to_string(), v)).collect(),
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct PageM {
    pub w: u32,
    /// Which document of the session, and which of its pages (a duplicate shares it).
    pub src: usize,
    pub page: usize,
}

/// What undo takes back.
#[derive(Clone, Debug, Serialize)]
pub struct Snap {
    /// The open file's field values.
    pub values: BTreeMap<String, Value>,
    pub pages: Vec<PageM>,
    /// The page list was changed: saving assembles the kept pages and can't append.
    pub edited: bool,
    /// The last page edit carries the form.
    pub forms: bool,
}

#[derive(Serialize, Default)]
pub struct State {
    pub cur: Snap,
    /// The open file, then the copies inserted (undo leaves those in the session).
    pub srcs: Vec<SrcM>,
    pub undo: Vec<Snap>,
    pub redo: Vec<Snap>,
}

impl Default for Snap {
    fn default() -> Self {
        Snap { values: BTreeMap::new(), pages: vec![], edited: false, forms: true }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    /// One step filling these fields.
    Fill { values: Vec<(String, Value)> },
    /// A step whose last value no field takes: refused, nothing of it applied.
    FillBad { values: Vec<(String, Value)> },
    Delete { page: usize, forms: bool },
    Move { from: usize, to: usize },
    Duplicate { page: usize },
    /// Another copy of the form file, every page, inserted before page `at` (or with `plain`, a
    /// page of a file without a form).
    Insert { at: usize, plain: bool },
    Undo,
    Redo,
    SaveCopy { incremental: bool },
    Reopen { incremental: bool },
    Crash,
    InspectParentInheritance { text_idx: usize, max_len: i32, align: i32, opt_idx: usize, depth: u8, clear_v: bool },
    /// Find the blanks of a flat-form PDF at one of three page rotations, add them, check the
    /// unchecked box keeps the printed background, a checked mark stays upright, and re-detection
    /// respects the form's existing fields (with one blank skipped by `skip`'s parity).
    DetectBlanks { turn: usize, skip: usize },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DetectObs {
    pub rotate: i32,
    pub found: usize,
    pub checkbox_specs: usize,
    pub text_specs: usize,
    pub unchecked_changed: usize,
    pub edited_changed: usize,
    pub unchecked_again_changed: usize,
    pub tick_ink: usize,
    pub ref_ink: usize,
    pub tick_upright_permille: u32,
    pub tick_other_permille: u32,
    pub recheck: usize,
    pub hidden_recheck: usize,
    pub skipped_recheck: usize,
    pub skipped_is_checkbox: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InheritFieldObs {
    pub value: Option<Json>,
    pub default: Option<Json>,
    pub label: Option<String>,
    pub align: Option<i32>,
    pub max_len: Option<i32>,
    pub default_appearance: Option<String>,
    pub actions: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct InheritChoiceObs {
    pub options: Vec<String>,
    pub selected: Vec<usize>,
    pub top_index: Option<i32>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ParentInheritanceObs {
    pub leaf: InheritFieldObs,
    pub cli_leaf: InheritFieldObs,
    pub edit_leaf_value: String,
    pub cleared_value: Option<Json>,
    pub cleared_default: Option<Json>,
    pub edit_cleared_value: String,
    pub choice: InheritChoiceObs,
    pub cli_choice: InheritChoiceObs,
    pub edit_choice_options: Vec<String>,
    pub edit_choice_selected: Vec<usize>,
    pub inline_kind: String,
    pub inline_value: Option<Json>,
    pub inline_annot_field: Option<String>,
}

/// A field as read: its value and where each of its widgets is (none: on no page).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct FieldV {
    pub value: Value,
    pub widgets: BTreeMap<String, Option<usize>>,
}

type View = BTreeMap<String, FieldV>;

impl State {
    /// Each widget's page now: the first copy of a page carries its widgets.
    fn carried(&self) -> BTreeMap<(usize, String), usize> {
        let mut out = BTreeMap::new();
        let mut seen = BTreeSet::new();
        for (i, p) in self.cur.pages.iter().enumerate() {
            if seen.insert((p.src, p.page)) {
                for w in &self.srcs[p.src].widgets[p.page] {
                    out.insert((p.src, w.clone()), i);
                }
            }
        }
        out
    }

    /// The session's form: the open file's fields, wherever their widgets are.
    fn live(&self) -> View {
        let at = self.carried();
        let s = &self.srcs[0];
        s.fields
            .iter()
            .map(|f| {
                let widgets = s.widgets.iter().flatten().filter(|w| field_of(w) == f).map(|w| (w.clone(), at.get(&(0, w.clone())).copied())).collect();
                (f.clone(), FieldV { value: self.cur.values[f].clone(), widgets })
            })
            .collect()
    }

    fn assembles(&self) -> bool {
        self.cur.edited || self.srcs.len() > 1
    }

    /// What a reader of the saved file sees, its fields in order. Assembled (the page list
    /// changed, or another file inserted): the fields with a widget on a kept page, those widgets
    /// only, each document's after the one before, a name already taken getting "_2", "_3".
    fn written(&self) -> Vec<(String, FieldV)> {
        if !self.assembles() {
            let live = self.live();
            return self.srcs[0].fields.iter().map(|f| (f.clone(), live[f].clone())).collect();
        }
        if !self.cur.forms {
            return vec![];
        }
        let at = self.carried();
        let mut names = BTreeSet::new();
        let mut out = Vec::new();
        for (si, s) in self.srcs.iter().enumerate() {
            let kept = |f: &String| -> Vec<(&String, usize)> { s.widgets.iter().flatten().filter(|w| field_of(w) == f).filter_map(|w| at.get(&(si, w.clone())).map(|p| (w, *p))).collect() };
            let mut tops: Vec<&str> = Vec::new();
            for f in &s.fields {
                if !tops.contains(&top(f)) {
                    tops.push(top(f));
                }
            }
            for t in tops {
                let under: Vec<&String> = s.fields.iter().filter(|f| top(f) == t).collect();
                if under.iter().all(|f| kept(f).is_empty()) {
                    continue;
                }
                let mut name = t.to_string();
                let mut n = 2;
                while !names.insert(name.clone()) {
                    name = format!("{t}_{n}");
                    n += 1;
                }
                for f in under {
                    let widgets: BTreeMap<String, Option<usize>> = kept(f).into_iter().map(|(w, p)| (renamed(w, &format!("{name}{}", &f[t.len()..])), Some(p))).collect();
                    if widgets.is_empty() {
                        continue;
                    }
                    let value = if si == 0 { self.cur.values[f].clone() } else { s.values[f].clone() };
                    out.push((format!("{name}{}", &f[t.len()..]), FieldV { value, widgets }));
                }
            }
        }
        out
    }

    fn snap(&mut self) {
        self.undo.push(self.cur.clone());
        self.redo.clear();
    }

    /// The model once the session goes on with the file just saved: one document, its pages as
    /// they were, its form what the save wrote; no history.
    fn reopened(&mut self) {
        if self.assembles() {
            let written = self.written();
            let mut widgets = vec![vec![]; self.cur.pages.len()];
            for (_, f) in &written {
                for (w, p) in &f.widgets {
                    widgets[p.unwrap_or(0)].push(w.clone());
                }
            }
            self.cur.values = written.iter().map(|(n, f)| (n.clone(), f.value.clone())).collect();
            self.srcs = vec![SrcM { widgets, fields: written.into_iter().map(|(n, _)| n).collect(), values: BTreeMap::new() }];
            self.cur.pages = self.cur.pages.iter().enumerate().map(|(page, p)| PageM { w: p.w, src: 0, page }).collect();
        }
        (self.cur.edited, self.cur.forms) = (false, true);
        self.undo.clear();
        self.redo.clear();
    }
}

pub struct Session {
    doc: EditDoc,
    dir: PathBuf,
    bug: bool,
    bug_name: Option<String>,
    /// Calls so far, naming the files saves write.
    calls: usize,
}

fn open_file(path: &Path) -> Result<EditDoc, Failure> {
    let bytes = common::ok("open", Bytes::open(path))?;
    common::ok("open", edit::open(Arc::new(bytes), None, Some(path)))
}

fn key(f: &forms::FormField, w: &forms::Widget) -> String {
    format!("{}@{}", f.name, w.rect[0].round() as i64)
}

fn view_of(doc: &EditDoc) -> View {
    forms::fields(doc).iter().map(|f| (f.name.clone(), FieldV { value: f.value.clone(), widgets: f.widgets.iter().map(|w| (key(f, w), w.page)).collect() })).collect()
}

fn normal_appearance(doc: &EditDoc, annot: Ref) -> Option<Vec<u8>> {
    let wd = doc.get_dict(annot)?;
    let ap = doc.dget(&wd, b"AP")?;
    match doc.dget(ap.as_dict()?, b"N")? {
        Obj::Stream(s) => doc.stream_decoded(&s),
        _ => None,
    }
}

fn shows(ap: &Option<Vec<u8>>, what: &str) -> bool {
    ap.as_ref().is_some_and(|b| b.windows(what.len()).any(|x| x == what.as_bytes()))
}

/// The widgets show their field's value: check boxes and radio buttons by /AS (one radio button
/// on at most, the chosen one), text and choices by their normal appearance.
fn looks(doc: &EditDoc, at: &str) -> Result<(), Failure> {
    for f in forms::fields(doc) {
        match (&f.kind, &f.value) {
            (Kind::Check | Kind::Radio, Value::On(v)) => {
                let states: Vec<String> = f.widgets.iter().map(|w| doc.get_dict(w.annot).and_then(|d| d.name(b"AS").map(|n| String::from_utf8_lossy(n).into_owned())).unwrap_or_else(|| "Off".into())).collect();
                let on = states.iter().filter(|s| *s != "Off").count();
                if on > 1 {
                    return Err(Failure::assert(format!("{at}-radio-exclusive"), format!("{}: {states:?}", f.name)));
                }
                let want: Vec<String> = f.widgets.iter().map(|w| if v.is_some() && w.on == *v { w.on.clone().unwrap_or_default() } else { "Off".into() }).collect();
                expect_eq!(&format!("{at}-appearance-state"), states, want);
                for (w, st) in f.widgets.iter().zip(&states) {
                    let n = doc.get_dict(w.annot).and_then(|d| doc.dget(&d, b"AP")).and_then(|ap| ap.as_dict().and_then(|a| doc.dget(a, b"N")));
                    if st != "Off" && !n.as_ref().and_then(|n| n.as_dict()).is_some_and(|n| n.has(st.as_bytes())) {
                        return Err(Failure::assert(format!("{at}-on-appearance"), format!("{} is {st} without an appearance for it", key(&f, w))));
                    }
                }
            }
            (Kind::Text { .. }, Value::Text(t)) if !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || c == ' ') => {
                for w in &f.widgets {
                    if !shows(&normal_appearance(doc, w.annot), &format!("({t})")) {
                        return Err(Failure::assert(format!("{at}-text-appearance"), format!("{} doesn't show {t:?}", key(&f, w))));
                    }
                }
            }
            (Kind::Combo { .. }, Value::Choice(c)) if c.len() == 1 => {
                let label = COLOURS.iter().find(|(e, _)| *e == c[0]).map_or(c[0].as_str(), |(_, l)| l);
                for w in &f.widgets {
                    if !shows(&normal_appearance(doc, w.annot), &format!("({label})")) {
                        return Err(Failure::assert(format!("{at}-combo-appearance"), format!("{} doesn't show {label:?}", key(&f, w))));
                    }
                }
            }
            (Kind::List { .. }, Value::Choice(c)) => {
                for w in &f.widgets {
                    let ap = normal_appearance(doc, w.annot);
                    let marked = ap.as_ref().map_or(0, |b| b.windows(17).filter(|x| *x == b"0.72 0.82 0.95 rg").count());
                    if ap.is_some() || !c.is_empty() {
                        expect_eq!(&format!("{at}-list-appearance"), marked, c.len());
                    }
                }
            }
            _ => {}
        }
    }
    Ok(())
}

/// Dark pixels in a page-space box of a bitmap rendered at scale 2.
fn ink(b: &reader_core::Bitmap, r: [f64; 4]) -> usize {
    let mut n = 0;
    for y in (r[1] * 2.0) as u32 + 1..((r[3] * 2.0) as u32).min(b.height) {
        for x in (r[0] * 2.0) as u32 + 1..((r[2] * 2.0) as u32).min(b.width) {
            let i = ((y * b.width + x) * 4) as usize;
            if b.data[i] < 128 && b.data[i + 1] < 128 {
                n += 1;
            }
        }
    }
    n
}

/// What a person sees of the saved file, rendered by reader-core: a check box or radio button
/// marked when it's on, a text or combo box with something in it when it has a value.
fn drawn(bytes: &[u8], at: &str) -> Result<(), Failure> {
    let ed = reopen_bytes(bytes.to_vec())?;
    let doc = common::ok("render-open", Document::from_bytes(bytes.to_vec(), None))?;
    let mut pages: BTreeMap<usize, reader_core::Bitmap> = BTreeMap::new();
    for f in forms::fields(&ed) {
        for w in &f.widgets {
            let Some(p) = w.page else { continue };
            let want = match (&f.kind, &f.value) {
                (Kind::Check | Kind::Radio, Value::On(v)) => v.is_some() && w.on == *v,
                (Kind::Text { .. }, Value::Text(t)) => !t.is_empty(),
                (Kind::Combo { .. }, Value::Choice(c)) => !c.is_empty(),
                _ => continue,
            };
            let page = match pages.entry(p) {
                Entry::Occupied(e) => e.into_mut(),
                Entry::Vacant(e) => e.insert(common::ok("render", doc.render(&RenderRequest::page(p, 2.0), &CancelToken::new()))?),
            };
            // A check box or radio button draws its own frame in both states, so that a field is
            // visible on its own; the mark in the middle of it is what says which state it is in.
            let r = if matches!(f.kind, Kind::Check | Kind::Radio) {
                let (dx, dy) = ((w.rect[2] - w.rect[0]) * 0.25, (w.rect[3] - w.rect[1]) * 0.25);
                [w.rect[0] + dx, w.rect[1] + dy, w.rect[2] - dx, w.rect[3] - dy]
            } else {
                w.rect
            };
            let n = ink(page, r);
            if (n > 0) != want {
                return Err(Failure::assert(format!("{at}-drawn"), format!("{} on page {p} with {:?} shows {n} dark pixels", key(&f, w), f.value)));
            }
        }
    }
    Ok(())
}

/// A value as the inspector (the CLI's forms) gives it.
fn inspected(v: &Value) -> (Option<Json>, Option<bool>) {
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

type Inspected = Vec<(String, Option<Json>, Option<bool>, Vec<usize>)>;

fn inspect(bytes: Vec<u8>) -> Result<Inspected, Failure> {
    let ins = common::ok("inspector-open", Inspector::open(Arc::new(Bytes::Owned(bytes)), None))?;
    Ok(ins
        .form()
        .fields
        .into_iter()
        .map(|f| {
            let mut pages: Vec<usize> = f.widgets.iter().filter_map(|w| w.page).collect();
            pages.sort();
            (f.name, f.value, f.checked, pages)
        })
        .collect())
}

fn expected_inspected(v: &[(String, FieldV)]) -> Inspected {
    v.iter()
        .map(|(n, f)| {
            let (value, checked) = inspected(&f.value);
            let mut pages: Vec<usize> = f.widgets.values().filter_map(|p| p.map(|p| p + 1)).collect();
            pages.sort();
            (n.clone(), value, checked, pages)
        })
        .collect()
}

fn reopen_bytes(bytes: Vec<u8>) -> Result<EditDoc, Failure> {
    common::ok("reopen-bytes", edit::open(Arc::new(Bytes::Owned(bytes)), None, None))
}

fn set_pages(doc: &mut EditDoc, picks: Vec<Pick>, forms: bool) -> Result<(), Failure> {
    common::ok("set-pages", doc.apply(Op::SetPages { picks, options: AssembleOptions { forms, ..Default::default() } })).map(|_| ())
}

/// What a person can put in a field of this family. `states` are the on-states the editor reports
/// for the field now; an AP-less radio's state is derived from its place in the group, so it can
/// change when assembly drops a widget, and only the editor knows which it is.
fn values_for(s: &State, name: &str, states: &BTreeMap<String, Vec<String>>) -> Vec<Value> {
    let some = |v: &[&str]| v.iter().map(|x| x.to_string()).collect::<Vec<_>>();
    match family(name).as_str() {
        "name" | "person.first" | "person.last" => TEXTS.iter().map(|t| Value::Text(t.to_string())).collect(),
        "agree" => vec![Value::On(Some("Yes".into())), Value::On(None)],
        "size" => {
            let live: Vec<String> = s.srcs[0].widgets.iter().flatten().filter(|w| field_of(w) == name).filter_map(|w| on_of(w)).map(str::to_string).collect();
            let states = states.get(name).filter(|v| !v.is_empty()).cloned().unwrap_or(live);
            std::iter::once(Value::On(None)).chain(states.into_iter().map(|st| Value::On(Some(st)))).collect()
        }
        "colour" => std::iter::once(Value::Choice(vec![])).chain(COLOURS.iter().map(|(e, _)| Value::Choice(vec![e.to_string()]))).collect(),
        "days" => vec![Value::Choice(vec![]), Value::Choice(some(&["Mon"])), Value::Choice(some(&["Tue", "Wed"])), Value::Choice(some(&DAYS))],
        _ => vec![],
    }
}

/// Whether a document's widgets show their fields' values (looks); otherwise the check that failed
/// and what it found.
type Look = Result<(), (String, String)>;

fn look(doc: &EditDoc, at: &str) -> Look {
    looks(doc, at).map_err(|f| (f.name.unwrap_or_default(), f.message))
}

fn shown<T>(r: Result<T, (String, String)>) -> Result<T, Failure> {
    r.map_err(|(name, message)| Failure::assert(name, message))
}

/// What the session answers: a fill of a field it hasn't, a bad fill taken or not, a copy inserted
/// (its document's index), a save and what reading it back found, or a refusal; a crash's replay.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Done,
    NoField(String),
    BadFill { taken: bool, history_kept: bool },
    Inserted { added: usize },
    Saved { fields: View, looks: Look, drawn: Look },
    Refused(String),
    Replayed(usize),
    ParentInheritance(Box<ParentInheritanceObs>),
    DetectBlanks(Box<DetectObs>),
}

fn build_inherited_form_pdf(val: &str, max_len: i32, align: i32, opt_idx: usize, depth: u8, clear_v: bool, drop_parent_attrs: bool) -> Vec<u8> {
    let parent_attrs = if drop_parent_attrs {
        String::new()
    } else {
        format!(" /V ({val}) /DV (Default Val) /TU (Group tooltip) /Q {align} /MaxLen {max_len} /DA (/Helv 11 Tf 0 g) /AA << /K << /S /JavaScript /JS (1) >> /F << /S /JavaScript /JS (2) >> >>")
    };
    let choice_attrs = if drop_parent_attrs {
        String::new()
    } else {
        format!(" /Opt [[(e0) (Alpha)] [(e1) (Beta)] [(e2) (Gamma)]] /I [{opt_idx}] /TI {opt_idx}")
    };
    let inline_parent = if drop_parent_attrs {
        "<< /FT /Tx /T (inline_parent) >>"
    } else {
        "<< /FT /Tx /T (inline_parent) /V (inline_val) >>"
    };
    let cleared_v = if clear_v { " /V null" } else { "" };
    if depth >= 3 {
        common::pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 8 0 R 10 0 R] >> >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 240 240] >>".into(),
            "<< /Type /Page /Parent 2 0 R /Annots [6 0 R 7 0 R 9 0 R 10 0 R] >>".into(),
            format!("<< /FT /Tx /T (gp){parent_attrs} /Kids [5 0 R] >>"),
            "<< /T (mid) /Parent 4 0 R /Kids [6 0 R 7 0 R] >>".into(),
            "<< /Type /Annot /Subtype /Widget /T (leaf) /Parent 5 0 R /Rect [10 10 110 30] >>".into(),
            format!("<< /Type /Annot /Subtype /Widget /T (cleared){cleared_v} /Parent 5 0 R /Rect [10 40 110 60] >>"),
            format!("<< /FT /Ch /T (choice){choice_attrs} /Kids [9 0 R] >>"),
            "<< /Type /Annot /Subtype /Widget /T (pick) /Parent 8 0 R /Rect [10 70 110 90] >>".into(),
            format!("<< /Type /Annot /Subtype /Widget /T (inline_leaf) /Parent {inline_parent} /Rect [10 100 110 120] >>"),
        ])
    } else {
        common::pdf(&[
            "<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [4 0 R 7 0 R 9 0 R] >> >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 240 240] >>".into(),
            "<< /Type /Page /Parent 2 0 R /Annots [5 0 R 6 0 R 8 0 R 9 0 R] >>".into(),
            format!("<< /FT /Tx /T (gp){parent_attrs} /Kids [5 0 R 6 0 R] >>"),
            "<< /Type /Annot /Subtype /Widget /T (leaf) /Parent 4 0 R /Rect [10 10 110 30] >>".into(),
            format!("<< /Type /Annot /Subtype /Widget /T (cleared){cleared_v} /Parent 4 0 R /Rect [10 40 110 60] >>"),
            format!("<< /FT /Ch /T (choice){choice_attrs} /Kids [8 0 R] >>"),
            "<< /Type /Annot /Subtype /Widget /T (pick) /Parent 7 0 R /Rect [10 70 110 90] >>".into(),
            format!("<< /Type /Annot /Subtype /Widget /T (inline_leaf) /Parent {inline_parent} /Rect [10 100 110 120] >>"),
        ])
    }
}

fn sorted_actions(mut actions: Vec<String>) -> Vec<String> {
    actions.sort();
    actions
}

fn run_parent_inheritance_probe(
    app: &Session,
    text_idx: usize,
    max_len: i32,
    align: i32,
    opt_idx: usize,
    depth: u8,
    clear_v: bool,
) -> Result<Reply, Failure> {
    let val = INHERIT_TEXTS[text_idx % INHERIT_TEXTS.len()];
    let leaf_name = if depth >= 3 { "gp.mid.leaf" } else { "gp.leaf" };
    let cleared_name = if depth >= 3 { "gp.mid.cleared" } else { "gp.cleared" };
    let full_bytes = build_inherited_form_pdf(val, max_len, align, opt_idx, depth, clear_v, false);
    let drop_bug = app.bug_name.as_deref() == Some(BUG_PARENT_INHERIT);
    let inspect_bytes = if drop_bug {
        build_inherited_form_pdf(val, max_len, align, opt_idx, depth, clear_v, true)
    } else {
        full_bytes.clone()
    };

    // EditDoc ground truth on the real hierarchical PDF.
    let ed = reopen_bytes(full_bytes)?;
    let ed_fields = forms::fields(&ed);
    let ed_text = |name: &str| -> Result<String, Failure> {
        let f = ed_fields.iter().find(|f| f.name == name).ok_or_else(|| Failure::assert("edit-field", format!("missing {name}")))?;
        match &f.value {
            Value::Text(t) => Ok(t.clone()),
            other => Err(Failure::assert("edit-field-text", format!("{name}: {other:?}"))),
        }
    };
    let edit_leaf_value = ed_text(leaf_name)?;
    let edit_cleared_value = ed_text(cleared_name)?;
    let ed_choice = ed_fields.iter().find(|f| f.name == "choice.pick").ok_or_else(|| Failure::assert("edit-choice", "missing choice.pick"))?;
    let edit_choice_options = ed_choice.options.iter().map(|(_, d)| d.clone()).collect();
    let edit_choice_selected = ed_choice.selected.clone();

    // Direct Inspector::form() + Inspector::annotations().
    let ins = common::ok("inherit-inspector-open", Inspector::open(Arc::new(Bytes::Owned(inspect_bytes.clone())), None))?;
    let form = ins.form();
    let find_f = |name: &str| -> Result<&reader_ops::inspect::Field, Failure> {
        form.fields.iter().find(|f| f.name == name).ok_or_else(|| Failure::assert("inspect-field", format!("missing {name}")))
    };
    let lf = find_f(leaf_name)?;
    let leaf = InheritFieldObs {
        value: lf.value.clone(),
        default: lf.default.clone(),
        label: lf.label.clone(),
        align: lf.align,
        max_len: lf.max_len,
        default_appearance: lf.default_appearance.clone(),
        actions: sorted_actions(lf.actions.clone()),
    };
    let cf = find_f(cleared_name)?;
    let ch = find_f("choice.pick")?;
    let choice = InheritChoiceObs {
        options: ch.options.clone(),
        selected: ch.selected.clone(),
        top_index: ch.top_index,
    };
    let inl = find_f("inline_parent.inline_leaf")?;
    let annots = common::ok("inherit-annots", ins.annotations(0))?;
    let inline_annot_field = annots.iter().filter_map(|a| a.field.as_ref()).find(|n| n.contains("inline_leaf")).cloned();

    // Black-box CLI `darkline forms --json` check on the same PDF.
    let probe_path = app.dir.join(format!("inherit-{}.pdf", app.calls));
    common::ok("inherit-write", std::fs::write(&probe_path, &inspect_bytes))?;
    let bin = crate::agent_tools::cli_binary()?;
    let out = common::ok("cli-forms", Command::new(&bin).args(["forms", "--json"]).arg(&probe_path).output())?;
    let _ = std::fs::remove_file(&probe_path);
    if !out.status.success() {
        return Err(Failure::assert("cli-forms-exit", format!("status {:?}: {}", out.status.code(), String::from_utf8_lossy(&out.stderr))));
    }
    let parsed: Json = common::ok("cli-forms-json", serde_json::from_slice(&out.stdout))?;
    let cli_fields = parsed["fields"].as_array().ok_or_else(|| Failure::assert("cli-forms-fields", parsed.to_string()))?;
    let find_cli = |name: &str| -> Result<&Json, Failure> {
        cli_fields.iter().find(|f| f["name"].as_str() == Some(name)).ok_or_else(|| Failure::assert("cli-field", format!("missing {name}")))
    };
    let clf = find_cli(leaf_name)?;
    let cli_leaf = InheritFieldObs {
        value: clf.get("value").cloned(),
        default: clf.get("default").cloned(),
        label: clf.get("label").and_then(Json::as_str).map(str::to_string),
        align: clf.get("align").and_then(Json::as_i64).map(|n| n as i32),
        max_len: clf.get("max_len").and_then(Json::as_i64).map(|n| n as i32),
        default_appearance: clf.get("default_appearance").and_then(Json::as_str).map(str::to_string),
        actions: sorted_actions(
            clf.get("actions")
                .and_then(Json::as_array)
                .map(|a| a.iter().filter_map(Json::as_str).map(str::to_string).collect())
                .unwrap_or_default(),
        ),
    };
    let cch = find_cli("choice.pick")?;
    let cli_choice = InheritChoiceObs {
        options: cch
            .get("options")
            .and_then(Json::as_array)
            .map(|a| a.iter().filter_map(Json::as_str).map(str::to_string).collect())
            .unwrap_or_default(),
        selected: cch
            .get("selected")
            .and_then(Json::as_array)
            .map(|a| a.iter().filter_map(Json::as_u64).map(|n| n as usize).collect())
            .unwrap_or_default(),
        top_index: cch.get("top_index").and_then(Json::as_i64).map(|n| n as i32),
    };

    Ok(Reply::ParentInheritance(Box::new(ParentInheritanceObs {
        leaf,
        cli_leaf,
        edit_leaf_value,
        cleared_value: cf.value.clone(),
        cleared_default: cf.default.clone(),
        edit_cleared_value,
        choice,
        cli_choice,
        edit_choice_options,
        edit_choice_selected,
        inline_kind: inl.kind.clone(),
        inline_value: inl.value.clone(),
        inline_annot_field,
    })))
}

/// A flat form with a printed check box on a coloured panel, its label, and a labelled empty
/// box, drawn upright on the page as displayed for each `/Rotate` by turning the content back
/// with `cm`.
fn flat_form_pdf(rotate: i32) -> Vec<u8> {
    const LW: f64 = 240.0;
    const LH: f64 = 160.0;
    let rot = rotate.rem_euclid(360) / 90 * 90;
    let (pw, ph) = if rot % 180 == 90 { (LH, LW) } else { (LW, LH) };
    let cm = match rot {
        90 => format!("0 1 -1 0 {LH} 0 cm"),
        180 => format!("-1 0 0 -1 {LW} {LH} cm"),
        270 => format!("0 -1 1 0 0 {LW} cm"),
        _ => "1 0 0 1 0 0 cm".to_string(),
    };
    let content = format!(
        "q {cm}\n0.55 0.75 0.95 rg 30 122 24 24 re f\n0.05 0.05 0.05 RG 1 w 36 128 12 12 re S\n0.05 0.05 0.05 RG 1 w 64 58 140 18 re S\n0 0 0 rg BT /F1 10 Tf 6 131 Td (Agree) Tj ET\nBT /F1 10 Tf 12 64 Td (Surname:) Tj ET\nQ\n"
    );
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {pw} {ph}] /Rotate {rot} /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>"),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
    ])
}

fn flat_blanks(bytes: &[u8]) -> Result<Vec<reader_export::Blank>, Failure> {
    let doc = common::ok("detect-open", Document::from_bytes(bytes.to_vec(), None))?;
    let cancel = CancelToken::new();
    let mut out = Vec::new();
    for p in 0..doc.page_count() {
        out.extend(common::ok("detect-blanks", reader_export::blanks(&doc, p, &cancel))?);
    }
    Ok(out)
}

fn detect_rotations(doc: &EditDoc, blanks: &[reader_export::Blank]) -> std::collections::HashMap<usize, i32> {
    edit::page_rotations(doc, blanks.iter().map(|b| b.page))
}

fn save_bytes(doc: &EditDoc) -> Result<Vec<u8>, Failure> {
    common::ok("detect-save", doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, new_file: true, ..Default::default() }))
}

fn render_page(bytes: &[u8], scale: f64) -> Result<Bitmap, Failure> {
    let doc = common::ok("detect-render-open", Document::from_bytes(bytes.to_vec(), None))?;
    common::ok("detect-render", doc.render(&RenderRequest::page(0, scale as f32), &CancelToken::new()))
}

/// Pixels in `rect` (page space) that differ by more than `tol` in any channel.
fn changed_pixels(a: &Bitmap, b: &Bitmap, rect: [f64; 4], scale: f64, tol: u8) -> usize {
    if a.width != b.width || a.height != b.height {
        return usize::MAX / 2;
    }
    let x0 = (rect[0] * scale).floor().max(0.0) as u32;
    let y0 = (rect[1] * scale).floor().max(0.0) as u32;
    let x1 = ((rect[2] * scale).ceil().max(0.0) as u32).min(a.width);
    let y1 = ((rect[3] * scale).ceil().max(0.0) as u32).min(a.height);
    let mut n = 0;
    for y in y0..y1 {
        for x in x0..x1 {
            let i = ((y * a.width + x) * 4) as usize;
            if i + 4 <= a.data.len() && i + 4 <= b.data.len() && (0..4).any(|c| a.data[i + c].abs_diff(b.data[i + c]) > tol) {
                n += 1;
            }
        }
    }
    n
}

struct InkMask {
    side: usize,
    bits: Vec<bool>,
}

/// Dark pixels inside `rect`, inset from its printed frame, on a square grid.
fn ink_mask(b: &Bitmap, rect: [f64; 4], scale: f64) -> InkMask {
    let inset = 1.5;
    let x0 = ((rect[0] + inset) * scale).ceil().max(0.0) as i64;
    let y0 = ((rect[1] + inset) * scale).ceil().max(0.0) as i64;
    let x1 = ((rect[2] - inset) * scale).floor().min(b.width as f64) as i64;
    let y1 = ((rect[3] - inset) * scale).floor().min(b.height as f64) as i64;
    let w = (x1 - x0).max(0) as usize;
    let h = (y1 - y0).max(0) as usize;
    let side = w.min(h);
    let ox = x0.max(0) as usize + (w.saturating_sub(side)) / 2;
    let oy = y0.max(0) as usize + (h.saturating_sub(side)) / 2;
    let mut bits = vec![false; side * side];
    for y in 0..side {
        for x in 0..side {
            let px = ox + x;
            let py = oy + y;
            let i = (py * b.width as usize + px) * 4;
            if i + 2 < b.data.len() {
                let (r, g, bl) = (b.data[i], b.data[i + 1], b.data[i + 2]);
                bits[y * side + x] = r < 110 && g < 110 && bl < 110;
            }
        }
    }
    InkMask { side, bits }
}

fn rotate_mask(m: &InkMask, turns: usize) -> InkMask {
    let s = m.side;
    let mut bits = vec![false; s * s];
    for y in 0..s {
        for x in 0..s {
            let (sx, sy) = match turns % 4 {
                1 => (y, s - 1 - x),
                2 => (s - 1 - x, s - 1 - y),
                3 => (s - 1 - y, x),
                _ => (x, y),
            };
            bits[y * s + x] = m.bits[sy * s + sx];
        }
    }
    InkMask { side: s, bits }
}

/// The smallest mismatch between `target` and `reference` over one-pixel shifts, as
/// (mismatched pixels, doubled ink) so a sub-point alignment difference doesn't hide the shape.
fn mask_diff(target: &InkMask, reference: &InkMask) -> (usize, usize) {
    let s = target.side.min(reference.side);
    if s == 0 {
        return (0, 0);
    }
    let mut best: Option<(usize, usize)> = None;
    for dy in -1isize..=1 {
        for dx in -1isize..=1 {
            let (mut diff, mut den) = (0usize, 0usize);
            for y in 0..s {
                for x in 0..s {
                    let a = target.bits[y * target.side + x];
                    let rx = x as isize - dx;
                    let ry = y as isize - dy;
                    let b = if rx >= 0 && rx < reference.side as isize && ry >= 0 && ry < reference.side as isize {
                        reference.bits[ry as usize * reference.side + rx as usize]
                    } else {
                        false
                    };
                    if a {
                        den += 1;
                    }
                    if b {
                        den += 1;
                    }
                    if a != b {
                        diff += 1;
                    }
                }
            }
            let take = match best {
                None => true,
                Some((bd, bn)) => diff * bn < bd * den.max(1),
            };
            if take {
                best = Some((diff, den));
            }
        }
    }
    best.unwrap_or((0, 0))
}

/// Remove the checked appearance's turn matrix, leaving the mark drawn unrotated in the page's
/// user space (the pre-fix bug on a rotated page).
fn drop_tick_matrix(doc: &mut EditDoc, name: &str) -> Result<(), Failure> {
    for f in forms::fields(doc) {
        if f.name != name {
            continue;
        }
        for w in &f.widgets {
            let Some(wd) = doc.get_dict(w.annot) else { continue };
            let Some(ap) = doc.dget(&wd, b"AP").and_then(|o| o.as_dict().cloned()) else { continue };
            let Some(n) = doc.dget(&ap, b"N").and_then(|o| o.as_dict().cloned()) else { continue };
            let Some(r) = n.get(b"Yes").and_then(|o| o.as_ref()) else { continue };
            if let Some(Obj::Stream(mut s)) = doc.get(r) {
                s.dict.remove(b"Matrix");
                doc.set(r, Obj::Stream(s));
                return Ok(());
            }
        }
    }
    Err(Failure::assert("detect-tick-form", format!("no /AP /N /Yes form for {name}")))
}

fn run_detect_blanks_probe(app: &Session, turn: usize, skip: usize) -> Result<Reply, Failure> {
    let rotate = DETECT_TURNS[turn % DETECT_TURNS.len()];
    let bug = app.bug_name.as_deref();
    let bytes = flat_form_pdf(rotate);
    let mut ed = reopen_bytes(bytes.clone())?;
    let blanks = flat_blanks(&bytes)?;
    let mut specs = reader_export::blank_fields(&blanks, &forms::fields(&ed), &detect_rotations(&ed, &blanks));
    let found = specs.len();
    let checkbox_specs = specs.iter().filter(|s| matches!(&s.kind, FieldKindSpec::Check { .. })).count();
    let text_specs = specs.iter().filter(|s| matches!(&s.kind, FieldKindSpec::Text { .. })).count();
    let check_spec = specs.iter().find(|s| matches!(&s.kind, FieldKindSpec::Check { .. })).ok_or_else(|| Failure::assert("detect-find-check", "no check box blank found"))?;
    let check_name = check_spec.name.clone();
    let check_rect = check_spec.rect;
    if bug == Some(BUG_CHECKBOX_PAINTS_WHITE) {
        for s in &mut specs {
            if matches!(&s.kind, FieldKindSpec::Check { .. }) {
                s.look.background = Some([1.0, 1.0, 1.0]);
                s.look.border_color = Some([0.4, 0.4, 0.4]);
                s.look.border_width = 1.0;
            }
        }
    }
    common::ok("detect-add", ed.apply(Op::AddFields { specs }))?;
    let bg_rect = [check_rect[0] - 1.0, check_rect[1] - 1.0, check_rect[2] + 1.0, check_rect[3] + 1.0];
    let flat_bmp = render_page(&bytes, 1.0)?;
    let unchecked_bmp = render_page(&save_bytes(&ed)?, 1.0)?;
    let unchecked_changed = changed_pixels(&flat_bmp, &unchecked_bmp, bg_rect, 1.0, 12);
    let patch = FieldPatch {
        look: Some(LookPatch { background: Some(None), border_color: Some(None), border_width: Some(0.0), ..Default::default() }),
        ..Default::default()
    };
    common::ok("detect-edit-look", ed.apply(Op::EditField { name: check_name.clone(), patch }))?;
    let edited_bmp = render_page(&save_bytes(&ed)?, 1.0)?;
    let edited_changed = changed_pixels(&flat_bmp, &edited_bmp, bg_rect, 1.0, 12);
    let field = forms::fields(&ed).into_iter().find(|f| f.name == check_name).ok_or_else(|| Failure::assert("detect-check-field", "check box vanished"))?;
    common::ok("detect-check-set", ed.apply(Op::SetFields { values: vec![(field.field, Value::On(Some("Yes".into())))] }))?;
    if bug == Some(BUG_ROTATED_TICK_UNTURNED) {
        drop_tick_matrix(&mut ed, &check_name)?;
    }
    let tick_bmp = render_page(&save_bytes(&ed)?, 3.0)?;
    // The upright check mark on the same flat form, with no page rotation.
    let ref_bytes = flat_form_pdf(0);
    let mut ref_ed = reopen_bytes(ref_bytes.clone())?;
    let ref_blanks = flat_blanks(&ref_bytes)?;
    let ref_specs = reader_export::blank_fields(&ref_blanks, &forms::fields(&ref_ed), &detect_rotations(&ref_ed, &ref_blanks));
    common::ok("detect-ref-add", ref_ed.apply(Op::AddFields { specs: ref_specs }))?;
    let ref_field = forms::fields(&ref_ed).into_iter().find(|f| matches!(&f.kind, Kind::Check)).ok_or_else(|| Failure::assert("detect-ref-field", "reference check box missing"))?;
    common::ok("detect-ref-set", ref_ed.apply(Op::SetFields { values: vec![(ref_field.field, Value::On(Some("Yes".into())))] }))?;
    let ref_bmp = render_page(&save_bytes(&ref_ed)?, 3.0)?;
    let target_mask = ink_mask(&tick_bmp, check_rect, 3.0);
    let ref_mask = ink_mask(&ref_bmp, check_rect, 3.0);
    let tick_ink = target_mask.bits.iter().filter(|b| **b).count();
    let ref_ink = ref_mask.bits.iter().filter(|b| **b).count();
    let (u_diff, u_den) = mask_diff(&target_mask, &ref_mask);
    let tick_upright_permille = if u_den > 0 { (u_diff * 1000 / u_den) as u32 } else { 1000 };
    let mut tick_other_permille = 1000u32;
    for turns in 1..4 {
        let rotated = rotate_mask(&ref_mask, turns);
        let (d, n) = mask_diff(&target_mask, &rotated);
        let pm = if n > 0 { (d * 1000 / n) as u32 } else { 1000 };
        tick_other_permille = tick_other_permille.min(pm);
    }
    let field = forms::fields(&ed).into_iter().find(|f| f.name == check_name).ok_or_else(|| Failure::assert("detect-uncheck-field", "check box vanished"))?;
    common::ok("detect-uncheck", ed.apply(Op::SetFields { values: vec![(field.field, Value::On(None))] }))?;
    let unchecked_again_bmp = render_page(&save_bytes(&ed)?, 1.0)?;
    let unchecked_again_changed = changed_pixels(&flat_bmp, &unchecked_again_bmp, bg_rect, 1.0, 12);
    let existing = if bug == Some(BUG_DETECT_IGNORES_EXISTING) { Vec::new() } else { forms::fields(&ed) };
    let recheck = reader_export::blank_fields(&blanks, &existing, &detect_rotations(&ed, &blanks)).len();
    // A hidden widget over a blank must not suppress it.
    let mut hidden_ed = reopen_bytes(bytes.clone())?;
    let hidden_specs = reader_export::blank_fields(&blanks, &forms::fields(&hidden_ed), &detect_rotations(&hidden_ed, &blanks));
    let mut hidden_check = hidden_specs.into_iter().find(|s| matches!(&s.kind, FieldKindSpec::Check { .. })).ok_or_else(|| Failure::assert("detect-hidden-spec", "no check box blank for hidden widget"))?;
    hidden_check.name = "Hidden Existing".into();
    hidden_check.hidden = true;
    common::ok("detect-add-hidden", hidden_ed.apply(Op::AddFields { specs: vec![hidden_check] }))?;
    let hidden_existing = if bug == Some(BUG_DETECT_IGNORES_EXISTING) { Vec::new() } else { forms::fields(&hidden_ed) };
    let hidden_recheck = reader_export::blank_fields(&blanks, &hidden_existing, &detect_rotations(&hidden_ed, &blanks)).len();
    // One blank left out when adding comes back alone on re-detection.
    let skip_checkbox = skip % 2 == 0;
    let mut skip_ed = reopen_bytes(bytes.clone())?;
    let skip_specs = reader_export::blank_fields(&blanks, &forms::fields(&skip_ed), &detect_rotations(&skip_ed, &blanks));
    let keep: Vec<FieldSpec> = skip_specs.into_iter().filter(|s| matches!(&s.kind, FieldKindSpec::Check { .. }) == !skip_checkbox).collect();
    if keep.is_empty() {
        return Err(Failure::assert("detect-skip-keep", "no field kept to add"));
    }
    common::ok("detect-add-skip", skip_ed.apply(Op::AddFields { specs: keep }))?;
    let skip_existing = if bug == Some(BUG_DETECT_IGNORES_EXISTING) { Vec::new() } else { forms::fields(&skip_ed) };
    let skip_again = reader_export::blank_fields(&blanks, &skip_existing, &detect_rotations(&skip_ed, &blanks));
    let skipped_recheck = skip_again.len();
    let skipped_is_checkbox = skip_again.len() == 1 && matches!(&skip_again[0].kind, FieldKindSpec::Check { .. });
    Ok(Reply::DetectBlanks(Box::new(DetectObs {
        rotate,
        found,
        checkbox_specs,
        text_specs,
        unchecked_changed,
        edited_changed,
        unchecked_again_changed,
        tick_ink,
        ref_ink,
        tick_upright_permille,
        tick_other_permille,
        recheck,
        hidden_recheck,
        skipped_recheck,
        skipped_is_checkbox,
    })))
}

fn check_detect_obs(turn: usize, skip: usize, obs: &DetectObs) -> Result<(), Failure> {
    expect_eq!("detect-rotate", obs.rotate, DETECT_TURNS[turn % DETECT_TURNS.len()]);
    expect_eq!("detect-found", obs.found, 2);
    expect_eq!("detect-checkbox-specs", obs.checkbox_specs, 1);
    expect_eq!("detect-text-specs", obs.text_specs, 1);
    if obs.unchecked_changed > 4 {
        return Err(Failure::assert("checkbox-paints-white", format!("an unchecked check box changed {} pixels of its printed background", obs.unchecked_changed)));
    }
    if obs.edited_changed > 4 {
        return Err(Failure::assert("checkbox-paints-white-after-edit", format!("removing its background/border changed {} pixels of the printed box", obs.edited_changed)));
    }
    if obs.unchecked_again_changed > 4 {
        return Err(Failure::assert("checkbox-paints-white-after-uncheck", format!("unchecking it changed {} pixels of its printed background", obs.unchecked_again_changed)));
    }
    if obs.ref_ink < 20 || obs.tick_ink < 20 {
        return Err(Failure::assert("detect-tick-drawn", format!("the check mark has {} ink pixels (upright reference {})", obs.tick_ink, obs.ref_ink)));
    }
    if obs.tick_upright_permille > 150 {
        return Err(Failure::assert("rotated-tick-unturned", format!("the check mark on a rotated page differs from the upright one by {}‰ (other turns {}‰)", obs.tick_upright_permille, obs.tick_other_permille)));
    }
    if obs.tick_upright_permille + 50 > obs.tick_other_permille {
        return Err(Failure::assert("rotated-tick-orientation", format!("the upright turn {}‰ is not clearly better than the other turns (best {}‰)", obs.tick_upright_permille, obs.tick_other_permille)));
    }
    expect_eq!("detect-recheck-existing", obs.recheck, 0);
    expect_eq!("detect-hidden-recheck", obs.hidden_recheck, 2);
    expect_eq!("detect-skipped-recheck", obs.skipped_recheck, 1);
    expect_eq!("detect-skipped-kind", obs.skipped_is_checkbox, skip % 2 == 0);
    Ok(())
}

/// The session as a reader sees it: its fields and their widgets' looks; what saving would write
/// (rewritten), read by the editor and by the inspector; what appending would write; undo and redo.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    pub pages: usize,
    pub session: View,
    pub session_looks: Look,
    pub written: View,
    pub written_looks: Look,
    pub inspected: Inspected,
    pub appended: Result<(View, Look), String>,
    /// Each check box and radio field's widget states, as the editor reads them.
    pub states: BTreeMap<String, Vec<String>>,
    pub can_undo: bool,
    pub can_redo: bool,
}

pub struct SessionHost;

impl Host for SessionHost {
    type App = Session;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "forms")?;
        let file = dir.join("form.pdf");
        common::ok("tmp", std::fs::write(&file, fixture()))?;
        let doc = open_file(&file)?;
        Ok(Session { doc, dir, bug: ctx.bug.as_deref() == Some(BUG), bug_name: ctx.bug.clone(), calls: 0 })
    }

    fn act(&self, app: &mut Session, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.calls += 1;
        match action {
            Action::Fill { values } => {
                let all = forms::fields(&app.doc);
                let mut refs = Vec::new();
                for (n, v) in &values {
                    let Some(f) = all.iter().find(|f| f.name == *n) else { return Ok(Reply::NoField(n.clone())) };
                    refs.push((f.field, v.clone()));
                }
                common::ok("set-fields", app.doc.apply(Op::SetFields { values: refs }))?;
                for (n, v) in values {
                    let before = all.iter().find(|f| f.name == n).map(|f| f.value.clone());
                    if app.bug
                        && family(&n) == "size"
                        && let Some(Value::On(Some(was))) = &before
                        && before.as_ref() != Some(&v)
                    {
                        // The planted bug: the button that was on keeps showing on.
                        let f = forms::fields(&app.doc).into_iter().find(|f| f.name == n);
                        if let Some(w) = f.and_then(|f| f.widgets.into_iter().find(|w| w.on.as_ref() == Some(was)))
                            && let Some(mut wd) = app.doc.get_dict(w.annot)
                        {
                            wd.set("AS", Obj::name(was.as_bytes()));
                            app.doc.set(w.annot, Obj::Dict(wd));
                        }
                    }
                }
            }
            Action::FillBad { values } => {
                let all = forms::fields(&app.doc);
                let refs = values.iter().filter_map(|(n, v)| all.iter().find(|f| f.name == *n).map(|f| (f.field, v.clone()))).collect();
                let history = app.doc.history().len();
                let taken = app.doc.apply(Op::SetFields { values: refs }).is_ok();
                return Ok(Reply::BadFill { taken, history_kept: app.doc.history().len() == history });
            }
            Action::Delete { page, forms } => {
                let picks = app.doc.picks().into_iter().enumerate().filter(|(i, _)| *i != page).map(|(_, p)| p).collect();
                set_pages(&mut app.doc, picks, forms)?;
            }
            Action::Move { from, to } => {
                let mut picks = app.doc.picks();
                let p = picks.remove(from);
                picks.insert(to, p);
                set_pages(&mut app.doc, picks, true)?;
            }
            Action::Duplicate { page } => {
                let mut picks = app.doc.picks();
                picks.insert(page + 1, picks[page]);
                set_pages(&mut app.doc, picks, true)?;
            }
            Action::Insert { at, plain } => {
                // As the phones insert a file: its bytes, a document of the session's own.
                let (bytes, pages) = if plain { (common::pages_by_width(&[PLAIN]), 1) } else { (fixture(), WIDTHS.len()) };
                let index = app.doc.source_count();
                let src = common::ok("insert-source", edit::source(Arc::new(Bytes::Owned(bytes)), None, None, index as u16))?;
                let added = app.doc.add_source(Arc::new(src));
                let mut picks = app.doc.picks();
                picks.splice(at..at, (0..pages).map(|page| Pick { source: added, page, rotate: 0 }));
                set_pages(&mut app.doc, picks, true)?;
                return Ok(Reply::Inserted { added });
            }
            Action::Undo => common::ok("undo", app.doc.undo())?,
            Action::Redo => common::ok("redo", app.doc.redo())?,
            Action::SaveCopy { incremental } | Action::Reopen { incremental } => {
                let out = app.dir.join(format!("save-{}.pdf", app.calls));
                let mode = if incremental { SaveMode::Incremental } else { SaveMode::Rewrite };
                return match app.doc.save(&out, false, &SaveOptions { mode, ..Default::default() }) {
                    Ok(_) => {
                        let saved = open_file(&out)?;
                        let reply = Reply::Saved { fields: view_of(&saved), looks: look(&saved, "saved"), drawn: drawn(&common::ok("read-saved", std::fs::read(&out))?, "saved").map_err(|f| (f.name.unwrap_or_default(), f.message)) };
                        if matches!(action, Action::Reopen { .. }) {
                            app.doc = saved;
                        }
                        Ok(reply)
                    }
                    Err(e) => Ok(Reply::Refused(e.message)),
                };
            }
            Action::Crash => {
                let j = common::ok("journal", Journal::of(&app.doc, 0))?;
                let path = common::ok("journal-write", j.write(&app.dir.join("journals")))?;
                let back = common::ok("journal-read", Journal::read(&path))?;
                if !matches!(back.fit(), Fit::Same) {
                    return Err(Failure::assert("journal-fits", "the unchanged file doesn't fit its journal"));
                }
                let mut doc = common::ok("journal-open", back.open(None))?;
                let (n, err) = back.replay(&mut doc);
                if let Some(e) = err {
                    return Err(Failure::assert("journal-replays", format!("stopped after {n}: {e}")));
                }
                app.doc = doc;
                let _ = std::fs::remove_file(&path);
                return Ok(Reply::Replayed(n));
            }
            Action::InspectParentInheritance { text_idx, max_len, align, opt_idx, depth, clear_v } => {
                return run_parent_inheritance_probe(app, text_idx, max_len, align, opt_idx, depth, clear_v);
            }
            Action::DetectBlanks { turn, skip } => {
                return run_detect_blanks_probe(app, turn, skip);
            }
        }
        Ok(Reply::Done)
    }

    fn observe(&self, app: &Session, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| {
            let bytes = common::ok("to-bytes", app.doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, new_file: true, ..Default::default() }))?;
            let again = reopen_bytes(bytes.clone())?;
            let appended = app.doc.to_bytes(&SaveOptions { mode: SaveMode::Incremental, ..Default::default() }).map_err(|e| e.to_string()).and_then(|b| reopen_bytes(b).map_err(|f| f.message)).map(|d| (view_of(&d), look(&d, "appended")));
            let states = forms::fields(&app.doc)
                .into_iter()
                .filter(|f| matches!(f.kind, Kind::Check | Kind::Radio))
                .map(|f| (f.name, f.widgets.iter().filter_map(|w| w.on.clone()).collect()))
                .collect();
            Ok(Shown {
                pages: app.doc.page_count(),
                session: view_of(&app.doc),
                session_looks: look(&app.doc, "session"),
                written: view_of(&again),
                written_looks: look(&again, "written"),
                inspected: inspect(bytes)?,
                appended,
                states,
                can_undo: app.doc.can_undo(),
                can_redo: app.doc.can_redo(),
            })
        })();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, app: Session, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub struct FormsTest;

impl Test for FormsTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "forms".into(),
            description: Some("Form filling: values, radio exclusivity and appearances through undo/redo, page edits, an inserted copy, saves, reopening and journal recovery".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SessionHost)
    }

    fn state(&self) -> State {
        let first = fixture_model();
        State {
            cur: Snap { values: first.values.clone(), pages: WIDTHS.iter().enumerate().map(|(page, &w)| PageM { w, src: 0, page }).collect(), edited: false, forms: true },
            srcs: vec![first],
            undo: vec![],
            redo: vec![],
        }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let states = w
            .snapshot(HOST)
            .and_then(|v| serde_json::from_value::<Result<Shown, String>>(v.clone()).ok())
            .and_then(Result::ok)
            .map(|s| s.states)
            .unwrap_or_default();
        let mut c = Vec::new();
        for f in &s.srcs[0].fields {
            let weight = if family(f) == "size" { 2 } else { 1 };
            for v in values_for(s, f, &states) {
                c.push(Choice::exact(Action::Fill { values: vec![(f.clone(), v)] }).weight(weight));
            }
        }
        let has = |f: &str| s.srcs[0].fields.iter().any(|x| x == f);
        if has("name") && has("agree") && has("colour") {
            let values = vec![("name".into(), Value::Text("Cy".into())), ("agree".into(), Value::On(Some("Yes".into()))), ("colour".into(), Value::Choice(vec!["b".into()]))];
            c.push(Choice::exact(Action::Fill { values }));
        }
        if has("name") && has("size") {
            let values = vec![("name".into(), Value::Text("Zed".into())), ("size".into(), Value::On(Some("Q".into())))];
            c.push(Choice::exact(Action::FillBad { values }));
        }
        let n = s.cur.pages.len();
        for i in 0..n {
            if n > 1 {
                c.push(Choice::exact(Action::Delete { page: i, forms: true }));
                c.push(Choice::exact(Action::Move { from: i, to: (i + 1) % n }));
            }
            if n < MAX_PAGES {
                c.push(Choice::exact(Action::Duplicate { page: i }));
            }
        }
        if n > 1 {
            c.push(Choice::exact(Action::Delete { page: n - 1, forms: false }));
        }
        if n + WIDTHS.len() <= MAX_PAGES && s.srcs.len() < MAX_SOURCES {
            c.push(Choice::exact(Action::Insert { at: 0, plain: false }));
            c.push(Choice::exact(Action::Insert { at: n, plain: false }));
            c.push(Choice::exact(Action::Insert { at: n / 2, plain: true }));
        }
        if !s.undo.is_empty() {
            c.push(Choice::exact(Action::Undo).weight(4));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(3));
        }
        for incremental in [true, false] {
            c.push(Choice::exact(Action::SaveCopy { incremental }));
            c.push(Choice::exact(Action::Reopen { incremental }).weight(2));
        }
        c.push(Choice::exact(Action::Crash));
        c.push(
            Choice::generated(
                "inspect-parent-inheritance",
                g::object([(
                    "InspectParentInheritance",
                    g::object([
                        ("text_idx", g::int(0, INHERIT_TEXTS.len() as i64 - 1)),
                        ("max_len", g::int(16, 64)),
                        ("align", g::int(0, 2)),
                        ("opt_idx", g::int(0, INHERIT_CHOICES.len() as i64 - 1)),
                        ("depth", g::int(2, 3)),
                        ("clear_v", g::boolean()),
                    ]),
                )]),
            )
            .weight(12),
        );
        c.push(
            Choice::generated(
                "detect-blanks",
                g::object([(
                    "DetectBlanks",
                    g::object([
                        ("turn", g::int(0, DETECT_TURNS.len() as i64 - 1)),
                        ("skip", g::int(0, 1)),
                    ]),
                )]),
            )
            .weight(14),
        );
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        match &action {
            Action::Fill { values } => {
                s.snap();
                for (n, v) in values {
                    s.cur.values.insert(n.clone(), v.clone());
                }
            }
            Action::Delete { page, forms } => {
                s.snap();
                s.cur.pages.remove(*page);
                (s.cur.edited, s.cur.forms) = (true, *forms);
            }
            Action::Move { from, to } => {
                s.snap();
                let m = s.cur.pages.remove(*from);
                s.cur.pages.insert(*to, m);
                (s.cur.edited, s.cur.forms) = (true, true);
            }
            Action::Duplicate { page } => {
                s.snap();
                let m = s.cur.pages[*page].clone();
                s.cur.pages.insert(page + 1, m);
                (s.cur.edited, s.cur.forms) = (true, true);
            }
            // The rest when the copy's index comes back.
            Action::Insert { .. } => s.snap(),
            Action::Undo => {
                let prev = s.undo.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                s.redo.push(std::mem::replace(&mut s.cur, prev));
            }
            Action::Redo => {
                let next = s.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                s.undo.push(std::mem::replace(&mut s.cur, next));
            }
            // The journal keeps what undo can replay; redo doesn't survive a crash.
            Action::Crash => s.redo.clear(),
            Action::FillBad { .. } | Action::SaveCopy { .. } | Action::Reopen { .. } | Action::InspectParentInheritance { .. } | Action::DetectBlanks { .. } => {}
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Json) -> Result<(), Failure> {
        let s = &mut *w.state;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let action: Action = sent.decode()?;
        match (&action, reply) {
            (_, Reply::NoField(n)) => return Err(Failure::assert("field-found", format!("no field {n}"))),
            (_, Reply::BadFill { taken, history_kept }) => {
                if taken {
                    return Err(Failure::assert("bad-fill-refused", "a radio state no button has was taken"));
                }
                expect_eq!("bad-fill-not-in-history", history_kept, true);
            }
            (Action::Insert { at, plain }, Reply::Inserted { added }) => {
                let (model, widths) = if *plain { (SrcM { widgets: vec![vec![]], fields: vec![], values: BTreeMap::new() }, vec![PLAIN]) } else { (fixture_model(), WIDTHS.to_vec()) };
                expect_eq!("insert-index", added, s.srcs.len());
                s.srcs.push(model);
                let new = widths.iter().enumerate().map(|(page, &w)| PageM { w, src: added, page });
                s.cur.pages.splice(*at..*at, new);
                (s.cur.edited, s.cur.forms) = (true, true);
            }
            (Action::SaveCopy { incremental } | Action::Reopen { incremental }, Reply::Saved { fields, looks, drawn }) => {
                expect_eq!("append-refused-iff-assembled", false, *incremental && s.assembles());
                expect_eq!("saved-fields", fields, s.written().into_iter().collect::<View>());
                shown(looks)?;
                shown(drawn)?;
                if matches!(action, Action::Reopen { .. }) {
                    s.reopened();
                }
            }
            (Action::SaveCopy { incremental: true } | Action::Reopen { incremental: true }, Reply::Refused(why)) if why.contains("can't append an update") => {
                expect_eq!("append-refused-iff-assembled", true, s.assembles());
            }
            (_, Reply::Refused(why)) => return Err(Failure::assert("save", why)),
            (Action::Crash, Reply::Replayed(n)) => expect_eq!("journal-replay-count", n, s.undo.len()),
            (Action::DetectBlanks { turn, skip }, Reply::DetectBlanks(obs)) => check_detect_obs(*turn, *skip, &obs)?,
            (Action::InspectParentInheritance { text_idx, max_len, align, opt_idx, clear_v, .. }, Reply::ParentInheritance(obs)) => {
                let want_val = INHERIT_TEXTS[*text_idx % INHERIT_TEXTS.len()];
                let want_leaf = InheritFieldObs {
                    value: Some(json!(want_val)),
                    default: Some(json!("Default Val")),
                    label: Some("Group tooltip".into()),
                    align: Some(*align),
                    max_len: Some(*max_len),
                    default_appearance: Some("/Helv 11 Tf 0 g".into()),
                    actions: vec!["F".into(), "K".into()],
                };
                expect_eq!("inherit-inspect-leaf", obs.leaf, want_leaf);
                expect_eq!("inherit-cli-leaf", obs.cli_leaf, want_leaf);
                expect_eq!("inherit-edit-leaf-parity", obs.edit_leaf_value, want_val);
                if *clear_v {
                    expect_eq!("inherit-cleared-v-null", obs.cleared_value, None::<Json>);
                    expect_eq!("inherit-edit-cleared-v-null", obs.edit_cleared_value, "");
                } else {
                    expect_eq!("inherit-cleared-v-inherited", obs.cleared_value, Some(json!(want_val)));
                    expect_eq!("inherit-edit-cleared-v-inherited", obs.edit_cleared_value, want_val);
                }
                expect_eq!("inherit-cleared-dv", obs.cleared_default, Some(json!("Default Val")));
                let want_choice = InheritChoiceObs {
                    options: INHERIT_CHOICES.iter().map(|(_, d)| (*d).to_string()).collect(),
                    selected: vec![*opt_idx],
                    top_index: Some(*opt_idx as i32),
                };
                expect_eq!("inherit-inspect-choice", obs.choice, want_choice);
                expect_eq!("inherit-cli-choice", obs.cli_choice, want_choice);
                expect_eq!("inherit-edit-choice-options", obs.edit_choice_options, want_choice.options);
                expect_eq!("inherit-edit-choice-selected", obs.edit_choice_selected, want_choice.selected);
                expect_eq!("inherit-inline-kind", obs.inline_kind, "text");
                expect_eq!("inherit-inline-value", obs.inline_value, Some(json!("inline_val")));
                expect_eq!("inherit-inline-annot-field", obs.inline_annot_field.as_deref(), Some("inline_parent.inline_leaf"));
            }
            _ => {}
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let shown_: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let app = shown_.map_err(|e| Failure::assert("read-session", e))?;
        expect_eq!("page-count", app.pages, s.cur.pages.len());
        expect_eq!("session-fields", app.session, s.live());
        shown(app.session_looks)?;
        let want = s.written();
        expect_eq!("written-fields", app.written, want.iter().cloned().collect::<View>());
        shown(app.written_looks)?;
        expect_eq!("inspected-fields", app.inspected, expected_inspected(&want));
        if !s.assembles() {
            let (fields, looks) = app.appended.map_err(|e| Failure::assert("to-bytes-appended", e))?;
            expect_eq!("appended-fields", fields, want.into_iter().collect::<View>());
            shown(looks)?;
        }
        expect_eq!("can-undo", app.can_undo, !s.undo.is_empty());
        expect_eq!("can-redo", app.can_redo, !s.redo.is_empty());
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(FormsTest)]
}
