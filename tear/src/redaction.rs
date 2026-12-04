//! Redaction as a security property (reader-ops' Op::Redact, called as the agent tools call it):
//! words redacted by term or by area, between page edits, undo and redo, and saves read back. The
//! test keeps which words were redacted and checks, after every step, that the document shows
//! exactly the others; after a save, that the redacted words are nowhere in the file (page text,
//! decoded streams, raw bytes), outside an outline title or property kept on purpose.

use reader_core::Document;
use reader_ops::edit::{self, redact, EditDoc, Op, OpResult, Pick, SaveMode, SaveOptions};
use reader_ops::pdf::{Obj, Source};
use reader_ops::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tear_host::{expect_eq, Choice, Ctx, ErasedTest, Failure, Test, TestInfo};
use crate::common::{self, ok};

/// Planted in this host, not in the core: the areas cover only the left part of what was found.
const BUG: &str = "shrunk-area";
/// Each page's lines of two words, Helvetica 18 pt at x 40, baselines 250, 200 and 150.
const WORDS: [[[&str; 2]; 3]; 3] = [
    [["ALPHA", "BRAVO"], ["CHARLIE", "DELTA"], ["ECHO", "FOXTROT"]],
    [["GOLF", "HOTEL"], ["INDIA", "JULIET"], ["KILO", "LIMA"]],
    [["MIKE", "NOVEMBER"], ["OSCAR", "PAPA"], ["QUEBEC", "ROMEO"]],
];
/// Annotations: the page they're on, the word they sit over (none: away from the text), /NM.
const ANNOTS: [(usize, Option<&str>, &str); 3] = [(0, Some("BRAVO"), "a-bravo"), (1, None, "n-kilo"), (2, Some("PAPA"), "a-papa")];
/// Words held outside the pages too: HOTEL in an outline title, OSCAR in the Info /Title.
const HIDDEN: [&str; 2] = ["HOTEL", "OSCAR"];
/// The redactor's page rotation ignores a rotation kept in the page list (see `redact_words`).
pub const PICK_ROTATION_BUG: &str = "redact-ignores-page-list-rotation";
/// An area over several words passes them as one term; metadata holding one of them keeps it.
pub const PHRASE_BUG: &str = "area-terms-miss-single-words";
/// A note elsewhere on the page whose text holds the redacted word keeps it.
pub const NOTE_BUG: &str = "annotation-text-keeps-term";
// Built alone this host doesn't use every shared helper.

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Target {
    /// Every place a search finds the word (the agent's query).
    Word(String),
    /// One area over what's left of a line (page position, line).
    Line(usize, usize),
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Redact { target: Target, keep_hidden: bool },
    Rotate { page: usize },
    Delete { page: usize },
    Move { from: usize, to: usize },
    Undo,
    Redo,
    Save { incremental: bool, reopen: bool },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub enum Kind {
    Rotate,
    Pages,
    Redact,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct Model {
    /// The fixture page shown at each position.
    pub pages: Vec<usize>,
    pub gone: BTreeSet<String>,
    pub annots: BTreeSet<String>,
    /// Of HIDDEN, the words still in the outline or the properties.
    pub hidden: BTreeSet<String>,
    /// Hidden words redacted inside a multi-word area (PHRASE_BUG).
    pub phrase: BTreeSet<String>,
    /// Each page's text as the app showed it in this state: undo must bring it back exactly.
    pub texts: Vec<String>,
}

#[derive(Default, Serialize)]
pub struct State {
    pub now: Model,
    pub undo: Vec<(Model, Kind)>,
    pub redo: Vec<(Model, Kind)>,
}

impl Model {
    fn alive(&self, i: usize) -> Vec<&'static str> {
        WORDS[self.pages[i]].iter().flatten().copied().filter(|w| !self.gone.contains(*w)).collect()
    }
    fn annots_on(&self, i: usize) -> BTreeSet<String> {
        ANNOTS.iter().filter(|a| a.0 == self.pages[i] && self.annots.contains(a.2)).map(|a| a.2.to_string()).collect()
    }
}

pub struct Session {
    doc: EditDoc,
    base: Document,
    dir: PathBuf,
    bug: bool,
}

impl Session {
    /// The document as edited, as the app and the agent tools read it.
    fn view(&self) -> Result<Document, Failure> {
        if self.doc.history().is_empty() {
            return Ok(self.base.clone());
        }
        ok("overlay", self.doc.overlay().and_then(|o| self.base.with_overlay(o)))
    }
}

fn stream(dict: &str, data: &str) -> String {
    format!("<< {dict} /Length {} >>\nstream\n{data}\nendstream", data.len())
}

fn fixture() -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /Outlines 10 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_string(),
    ];
    for p in 0..3 {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents {} 0 R /Resources << /Font << /F1 9 0 R >> >> /Annots [{} 0 R] >>", p + 6, p + 13));
    }
    for lines in WORDS {
        let body: Vec<String> = lines.iter().map(|l| format!("({} {}) Tj", l[0], l[1])).collect();
        objs.push(stream("", &format!("BT /F1 18 Tf 40 250 Td {} ET", body.join(" 0 -50 Td "))));
    }
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
    objs.push("<< /Type /Outlines /First 11 0 R /Last 11 0 R /Count 1 >>".into());
    objs.push("<< /Title (Notes on HOTEL) /Parent 10 0 R /Dest [4 0 R /Fit] >>".into());
    objs.push("<< /Title (File of OSCAR) /Producer (tear) >>".into());
    // Over BRAVO and PAPA (glyph boxes worked out from Helvetica's widths), and a note far away.
    objs.push("<< /Type /Annot /Subtype /Square /Rect [120 252 150 262] /NM (a-bravo) /C [1 0 0] /P 3 0 R >>".into());
    objs.push("<< /Type /Annot /Subtype /Text /Rect [230 20 250 40] /NM (n-kilo) /Contents (see KILO) /P 4 0 R >>".into());
    objs.push("<< /Type /Annot /Subtype /Square /Rect [120 202 145 212] /NM (a-papa) /C [0 0 1] /P 5 0 R >>".into());
    let mut out = common::pdf(&objs);
    // The shared writer's trailer has no /Info; the xref offset stays right, as it comes before.
    let at = out.windows(9).rposition(|w| w == b"/Root 1 0").unwrap_or(0);
    out.splice(at..at, b"/Info 12 0 R ".iter().copied());
    out
}

fn open_file(path: &Path) -> Result<(EditDoc, Document), Failure> {
    let bytes = ok("open", Bytes::open(path))?;
    let doc = ok("open", edit::open(Arc::new(bytes), None, Some(path)))?;
    let base = ok("open-view", Document::from_bytes(ok("read", std::fs::read(path))?, None))?;
    Ok((doc, base))
}

fn texts(view: &Document) -> Result<Vec<String>, Failure> {
    (0..view.page_count()).map(|i| ok("text-page", view.text_page(i)).map(|t| t.text())).collect()
}

/// Of every fixture word, those a search finds on page `i`; and the page's letters, sorted.
fn shown(view: &Document, i: usize) -> Result<(Vec<String>, String), Failure> {
    let tp = ok("text-page", view.text_page(i))?;
    let words = WORDS.iter().flatten().flatten().filter(|w| !tp.find(w, Default::default()).is_empty()).map(|w| w.to_string()).collect();
    let mut letters: Vec<char> = tp.text().chars().filter(|c| !c.is_whitespace()).collect();
    letters.sort_unstable();
    Ok((words, letters.into_iter().collect()))
}

fn expected(m: &Model, i: usize) -> (Vec<String>, String) {
    let alive = m.alive(i);
    let words = WORDS.iter().flatten().flatten().filter(|w| alive.contains(w)).map(|w| w.to_string()).collect();
    let mut letters: Vec<char> = alive.concat().chars().collect();
    letters.sort_unstable();
    (words, letters.into_iter().collect())
}

/// The /NM of each annotation on page `i`.
fn annots_of(doc: &EditDoc, i: usize) -> Result<BTreeSet<String>, Failure> {
    let list = ok("list-annots", edit::annots::list(doc, i))?;
    Ok(list
        .iter()
        .filter_map(|a| doc.get_dict(a.annot))
        .filter_map(|d| match d.get(b"NM").map(|o| doc.resolve(o)) {
            Some(Obj::Str(s)) => Some(String::from_utf8_lossy(&s).into_owned()),
            _ => None,
        })
        .collect())
}

fn page_rects(view: &Document, i: usize, word: &str) -> Result<Vec<[f64; 4]>, Failure> {
    let tp = ok("text-page", view.text_page(i))?;
    // A little larger, as the app and the agent tools mark a hit.
    Ok(tp.find(word, Default::default()).iter().flat_map(|h| h.rects.clone()).map(|r| [r.x0 as f64 - 0.5, r.y0 as f64 - 0.5, r.x1 as f64 + 0.5, r.y1 as f64 + 0.5]).collect())
}

fn union(rs: &[[f64; 4]]) -> [f64; 4] {
    rs.iter().fold([f64::MAX, f64::MAX, f64::MIN, f64::MIN], |a, r| [a[0].min(r[0]), a[1].min(r[1]), a[2].max(r[2]), a[3].max(r[3])])
}

/// Text of a PDF string (UTF-16 with its mark, else bytes).
fn text_of(s: &[u8]) -> String {
    match s.strip_prefix(&[0xfe, 0xff]) {
        Some(u) => String::from_utf16_lossy(&u.chunks(2).map(|c| u16::from_be_bytes([c[0], *c.get(1).unwrap_or(&0)])).collect::<Vec<_>>()),
        None => String::from_utf8_lossy(s).into_owned(),
    }
}

/// Every object of a saved file as what can be read out of it (strings, names, decoded stream
/// data), and whether it's an outline item or the properties.
fn scan(bytes: &[u8]) -> Result<Vec<(u32, bool, String)>, Failure> {
    fn walk(o: &Obj, out: &mut String) {
        match o {
            Obj::Str(s) | Obj::Name(s) => {
                out.push_str(&text_of(s));
                out.push('\n');
            }
            Obj::Array(a) => a.iter().for_each(|x| walk(x, out)),
            Obj::Dict(d) => d.iter().for_each(|(_, v)| walk(v, out)),
            Obj::Stream(s) => s.dict.iter().for_each(|(_, v)| walk(v, out)),
            _ => {}
        }
    }
    let src = ok("scan-open", Source::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, 0))?;
    let mut hidden: BTreeSet<u32> = src.trailer.info.iter().map(|r| r.num).collect();
    let root = src.root();
    let first = src
        .get_dict(root.num, root.gn)
        .and_then(|c| c.get(b"Outlines").and_then(|o| o.as_ref()))
        .and_then(|o| src.get_dict(o.num, o.gn))
        .and_then(|o| o.get(b"First").and_then(|f| f.as_ref()));
    let mut stack: Vec<_> = first.into_iter().collect();
    while let Some(r) = stack.pop() {
        if !hidden.insert(r.num) || hidden.len() > 1000 {
            continue;
        }
        let Some(d) = src.get_dict(r.num, r.gn) else { continue };
        stack.extend(d.get(b"Next").and_then(|n| n.as_ref()));
        stack.extend(d.get(b"First").and_then(|n| n.as_ref()));
    }
    let mut out = Vec::new();
    for num in 1..src.trailer.size.max(1) {
        let Some(o) = src.get(num, 0) else { continue };
        let mut s = String::new();
        walk(&o, &mut s);
        if matches!(o, Obj::Stream(_)) {
            s.push_str(&String::from_utf8_lossy(&src.decoded(num, 0).unwrap_or_default()));
        }
        out.push((num, hidden.contains(&num), s));
    }
    Ok(out)
}

/// The model's pages against a document: words, letters, annotations.
fn check_pages(stage: &str, view: &Document, doc: &EditDoc, m: &Model) -> Result<(), Failure> {
    expect_eq!(&format!("{stage}-page-count"), view.page_count(), m.pages.len());
    for i in 0..m.pages.len() {
        let (words, letters) = shown(view, i)?;
        let (want_words, want_letters) = expected(m, i);
        expect_eq!(&format!("{stage}-page-words"), (i, words), (i, want_words));
        expect_eq!(&format!("{stage}-page-letters"), (i, letters), (i, want_letters));
        expect_eq!(&format!("{stage}-annotations"), (i, annots_of(doc, i)?), (i, m.annots_on(i)));
    }
    Ok(())
}

fn set_pages(doc: &mut EditDoc, picks: Vec<Pick>) -> Result<(), Failure> {
    ok("set-pages", doc.apply(Op::SetPages { picks, options: Default::default() })).map(|_| ())
}

fn redact_words(app: &mut Session, s: &mut Model, target: &Target, keep_hidden: bool) -> Result<Value, Failure> {
    let view = app.view()?;
    // The areas, and the words they take at each page position.
    let mut areas: Vec<(usize, Vec<[f64; 4]>)> = Vec::new();
    let mut words: Vec<(usize, Vec<&'static str>)> = Vec::new();
    match target {
        Target::Word(w) => {
            for i in 0..s.pages.len() {
                let rs = page_rects(&view, i, w)?;
                if !rs.is_empty() {
                    areas.push((i, rs));
                }
            }
            let word = WORDS.iter().flatten().flatten().copied().find(|x| x == w).unwrap_or_default();
            words.extend((0..s.pages.len()).filter(|i| s.alive(*i).contains(&word)).map(|i| (i, vec![word])));
        }
        Target::Line(i, l) => {
            let alive: Vec<&'static str> = WORDS[s.pages[*i]][*l].iter().copied().filter(|w| !s.gone.contains(*w)).collect();
            let mut rs = Vec::new();
            for w in &alive {
                rs.extend(page_rects(&view, *i, w)?);
            }
            if !rs.is_empty() {
                areas.push((*i, vec![union(&rs)]));
            }
            if alive.len() > 1 && !keep_hidden {
                s.phrase.extend(alive.iter().filter(|w| HIDDEN.contains(*w)).map(|w| w.to_string()));
            }
            words.push((*i, alive));
        }
    }
    let found: usize = areas.iter().map(|a| a.1.len()).sum();
    expect_eq!("search-finds-the-words", found > 0, true);
    if app.bug {
        for r in areas.iter_mut().flat_map(|a| a.1.iter_mut()) {
            r[2] = r[0] + (r[2] - r[0]) * 0.4;
        }
    }
    let terms = ok("text-under", redact::text_under(&view, &areas))?;
    let images = ok("images-under", redact::images_under(&app.doc, &areas))?;
    let res = ok("redact", app.doc.apply(Op::Redact { areas: areas.clone(), images, fill: Some([0.0, 0.0, 0.0]), terms: terms.clone(), remove_hidden: !keep_hidden }))?;
    let OpResult::Redacted(report) = res else { return Err(Failure::assert("redact-reports", "no report")) };
    for (i, ws) in &words {
        s.gone.extend(ws.iter().map(|w| w.to_string()));
        s.annots.retain(|nm| !ANNOTS.iter().any(|a| a.2 == nm && a.0 == s.pages[*i] && a.1.is_some_and(|w| ws.contains(&w))));
        if !keep_hidden {
            s.hidden.retain(|h| !ws.contains(&h.as_str()));
        }
    }
    // Known: the redactor maps areas through the page's own /Rotate (PageGeom::of), not the
    // rotation the page list keeps once pages were reordered or deleted, so on such a page the
    // areas land elsewhere. Masked so runs explore past it.
    let after = app.view()?;
    let picks = app.doc.picks();
    let turned = areas.iter().any(|(p, _)| picks.get(*p).is_some_and(|k| k.rotate.rem_euclid(360) != 0));
    let (left, sample) = ok("leftover", redact::leftover(&after, &areas))?;
    if turned {
        let mut wrong = left > 0;
        for (p, _) in &areas {
            wrong |= shown(&after, *p)? != expected(s, *p);
        }
        if wrong {
            return Err(Failure::known_bug(PICK_ROTATION_BUG));
        }
    }
    expect_eq!("nothing-left-under-areas", (left, sample), (0, String::new()));
    Ok(json!({ "terms": terms, "glyphs": report.glyphs_removed, "annots": report.annotations_removed, "hidden": report.hidden.len() }))
}

/// Save a copy and read it back; with `reopen` the copy becomes the document. Returns the
/// reply and whether it was reopened.
fn save(app: &mut Session, s: &mut Model, kinds: &[Kind], incremental: bool, reopen: bool, step: usize) -> Result<(Value, bool), Failure> {
    let out = app.dir.join(format!("copy-{step}.pdf"));
    let mode = if incremental { SaveMode::Incremental } else { SaveMode::Rewrite };
    // Anything but turning pages removes data or changes the page list: only a rewrite may save it.
    let may_append = kinds.iter().all(|k| *k == Kind::Rotate);
    let r = app.doc.save(&out, false, &SaveOptions { mode, ..Default::default() });
    if incremental && !may_append {
        return match r {
            Err(e) if e.message.contains("can't append an update") => Ok((json!({ "refused": true }), false)),
            Err(e) => Err(Failure::assert("save", e.to_string())),
            Ok(_) => Err(Failure::assert("incremental-refused-after-removal", "an update was appended over removed data")),
        };
    }
    let rep = ok("save", r)?;
    expect_eq!("save-mode", rep.mode.as_str(), if incremental { "incremental" } else { "rewrite" });
    let bytes = ok("read-saved", std::fs::read(&out))?;
    let (doc, base) = open_file(&out)?;
    check_pages("saved", &base, &doc, s)?;
    let objs = scan(&bytes)?;
    for w in &s.gone {
        let kept = s.hidden.contains(w);
        if let Some((num, _, text)) = objs.iter().find(|(_, hid, t)| t.contains(w.as_str()) && !(kept && *hid)) {
            // Known: a note elsewhere on the page keeps the redacted word in its text.
            if text.contains(&format!("see {w}")) {
                return Err(Failure::known_bug(NOTE_BUG));
            }
            return Err(Failure::assert("saved-file-holds-redacted-word", format!("{w} in object {num}: {}", text.chars().take(120).collect::<String>())));
        }
        if !kept && bytes.windows(w.len()).any(|b| b == w.as_bytes()) {
            return Err(Failure::assert("saved-bytes-hold-redacted-word", w.clone()));
        }
    }
    // A written outline keeps only entries pointing at kept pages: HOTEL's points at its page.
    let mut hidden = s.hidden.clone();
    if !s.pages.contains(&1) {
        hidden.remove("HOTEL");
    }
    for h in HIDDEN {
        let held = objs.iter().any(|(_, hid, t)| *hid && t.contains(h));
        if held != hidden.contains(h) && s.phrase.contains(h) {
            return Err(Failure::known_bug(PHRASE_BUG));
        }
        expect_eq!("saved-hidden-text", (h, held), (h, hidden.contains(h)));
    }
    if reopen {
        s.hidden = hidden;
        app.doc = doc;
        app.base = base;
        s.texts = texts(&app.base)?;
    }
    Ok((json!({ "saved": rep.mode, "reopened": reopen }), reopen))
}

/// Whether an action means something in this state.
fn applies(a: &Action, s: &State) -> bool {
    let m = &s.now;
    let n = m.pages.len();
    match a {
        Action::Redact { target: Target::Word(w), .. } => (0..n).any(|i| m.alive(i).contains(&w.as_str())),
        Action::Redact { target: Target::Line(i, l), .. } => *i < n && WORDS[m.pages[*i]][*l].iter().any(|w| !m.gone.contains(*w)),
        Action::Rotate { page } => *page < n,
        Action::Delete { page } | Action::Move { from: page, .. } => *page < n && n > 1,
        Action::Undo => !s.undo.is_empty(),
        Action::Redo => !s.redo.is_empty(),
        Action::Save { .. } => true,
    }
}

pub struct RedactionTest;

impl Test for RedactionTest {
    type App = Session;
    type Action = Action;
    type Reply = Value;
    type State = State;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "redaction".into(),
            description: Some("Redaction by term and by area, with page edits, undo/redo and saves: the words go from everywhere, the rest stays".into()),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            services: None,
            rounds: None,
        }
    }

    fn open(&self, ctx: &mut Ctx<State>) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "redaction")?;
        let file = dir.join("doc.pdf");
        ok("write-fixture", std::fs::write(&file, fixture()))?;
        let (doc, base) = open_file(&file)?;
        let texts = texts(&base)?;
        let now = Model {
            pages: vec![0, 1, 2],
            gone: BTreeSet::new(),
            annots: ANNOTS.iter().map(|a| a.2.to_string()).collect(),
            hidden: HIDDEN.iter().map(|h| h.to_string()).collect(),
            phrase: BTreeSet::new(),
            texts,
        };
        ctx.state = State { now, undo: vec![], redo: vec![] };
        Ok(Session { doc, base, dir, bug: ctx.bug.as_deref() == Some(BUG) })
    }

    fn choices(&self, _app: &Session, ctx: &Ctx<State>) -> Vec<Choice<Action>> {
        let s = &ctx.state;
        let n = s.now.pages.len();
        // The same list in every state, so a shrunk run's steps keep their meaning; what doesn't
        // apply now is a rare no-op.
        let mut all = Vec::new();
        for w in WORDS.iter().flatten().flatten() {
            all.push((Action::Redact { target: Target::Word(w.to_string()), keep_hidden: false }, 3));
        }
        for h in HIDDEN {
            all.push((Action::Redact { target: Target::Word(h.into()), keep_hidden: true }, 2));
        }
        for i in 0..3 {
            for l in 0..3 {
                all.push((Action::Redact { target: Target::Line(i, l), keep_hidden: false }, 2));
            }
        }
        for i in 0..3 {
            all.push((Action::Rotate { page: i }, 3));
            all.push((Action::Delete { page: i }, 1));
            all.push((Action::Move { from: i, to: (i + 1) % n.max(1) }, 2));
        }
        all.push((Action::Undo, 12));
        all.push((Action::Redo, 8));
        for incremental in [true, false] {
            for reopen in [true, false] {
                all.push((Action::Save { incremental, reopen }, 4));
            }
        }
        all.into_iter().map(|(a, w)| {
            let w = if applies(&a, s) { w } else { 1 };
            Choice::exact(a).weight(w)
        }).collect()
    }

    fn act(&self, app: &mut Session, action: Action, ctx: &mut Ctx<State>) -> Result<Value, Failure> {
        let step = ctx.step;
        if !applies(&action, &ctx.state) {
            return Ok(json!("skipped"));
        }
        let st = &mut ctx.state;
        let before = st.now.clone();
        let kind;
        let reply = match action {
            Action::Redact { target, keep_hidden } => {
                kind = Kind::Redact;
                redact_words(app, &mut st.now, &target, keep_hidden)?
            }
            Action::Rotate { page } => {
                kind = Kind::Rotate;
                ok("rotate", app.doc.apply(Op::Rotate { pages: vec![page], degrees: 90, absolute: false }))?;
                json!("ok")
            }
            Action::Delete { page } => {
                kind = Kind::Pages;
                let picks = app.doc.picks().into_iter().enumerate().filter(|(i, _)| *i != page).map(|(_, p)| p).collect();
                set_pages(&mut app.doc, picks)?;
                st.now.pages.remove(page);
                json!("ok")
            }
            Action::Move { from, to } => {
                kind = Kind::Pages;
                let mut picks = app.doc.picks();
                let p = picks.remove(from);
                picks.insert(to, p);
                set_pages(&mut app.doc, picks)?;
                let m = st.now.pages.remove(from);
                st.now.pages.insert(to, m);
                json!("ok")
            }
            Action::Undo => {
                ok("undo", app.doc.undo())?;
                let (prev, k) = st.undo.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                st.redo.push((std::mem::replace(&mut st.now, prev), k));
                return Ok(json!("ok"));
            }
            Action::Redo => {
                ok("redo", app.doc.redo())?;
                let (next, k) = st.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                st.undo.push((std::mem::replace(&mut st.now, next), k));
                return Ok(json!("ok"));
            }
            Action::Save { incremental, reopen } => {
                let kinds: Vec<Kind> = st.undo.iter().map(|u| u.1).collect();
                let (reply, reopened) = save(app, &mut st.now, &kinds, incremental, reopen, step)?;
                if reopened {
                    st.undo.clear();
                    st.redo.clear();
                }
                return Ok(reply);
            }
        };
        st.now.texts = texts(&app.view()?)?;
        st.undo.push((before, kind));
        st.redo.clear();
        Ok(reply)
    }

    fn check(&self, app: &Session, ctx: &Ctx<State>) -> Result<(), Failure> {
        let s = &ctx.state;
        let m = &s.now;
        let view = app.view()?;
        check_pages("live", &view, &app.doc, m)?;
        expect_eq!("text-as-it-was", texts(&view)?, m.texts);
        for h in HIDDEN {
            let held = !redact::hidden(&app.doc, &[h.to_string()]).is_empty();
            if held != m.hidden.contains(h) && m.phrase.contains(h) {
                return Err(Failure::known_bug(PHRASE_BUG));
            }
            expect_eq!("hidden-text", (h, held), (h, m.hidden.contains(h)));
        }
        expect_eq!("can-undo", app.doc.can_undo(), !s.undo.is_empty());
        expect_eq!("can-redo", app.doc.can_redo(), !s.redo.is_empty());
        Ok(())
    }

    fn observe(&self, app: &Session) -> Value {
        let texts = app.view().ok().and_then(|v| texts(&v).ok());
        json!({ "texts": texts, "history": app.doc.history().len(), "can_undo": app.doc.can_undo(), "can_redo": app.doc.can_redo() })
    }

    fn close(&self, app: Session) {
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(RedactionTest)]
}