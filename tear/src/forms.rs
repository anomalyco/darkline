//! Form filling (reader-ops' forms through EditDoc): a text field with a widget on each of two
//! pages, a check box, a radio group across both pages, a combo box and a list box, filled and
//! cleared, mixed with undo and redo, page edits that move, duplicate and delete the pages the
//! widgets sit on, another copy of the form inserted (as the phones insert a file), saves
//! (incremental and rewrite) read back and reopened, and a crash recovered from the journal. After
//! every step the session's fields, the fields of what saving would write (read by the editor and
//! by the inspector), radio exclusivity and the widgets' appearances are checked against the model.

use crate::common;
use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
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
use std::sync::Arc;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

/// Planted in this host, not in the core: choosing another radio button leaves the one that was
/// on showing on. Proves the exclusivity checks can fail.
const BUG: &str = "radio-left-on";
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
        Ok(Session { doc, dir, bug: ctx.bug.as_deref() == Some(BUG), calls: 0 })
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
            Action::FillBad { .. } | Action::SaveCopy { .. } | Action::Reopen { .. } => {}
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
