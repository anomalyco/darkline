//! Redaction as a security property (reader-ops' Op::Redact, called as the agent tools call it):
//! words redacted by term or by area, between page edits, undo and redo, and saves read back. The
//! test keeps which words were redacted and checks, after every step, that the document shows
//! exactly the others; after a save, that the redacted words are nowhere in the file (page text,
//! decoded streams, raw bytes), outside an outline title, property or note's text kept on purpose.

use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::edit::{self, redact, EditDoc, Op, OpResult, Pick, SaveMode, SaveOptions};
use reader_ops::pdf::{Obj, Source};
use reader_ops::Bytes;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::collections::{BTreeMap, BTreeSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tear_host::{expect_eq, Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World};
use crate::common::{self, ok};

/// Planted in this host, not in the core: the areas cover only the left part of what was found.
const BUG: &str = "shrunk-area";
const HOST: &str = "session";
/// Each page's lines of two words, Helvetica 18 pt at x 40, baselines 250, 200 and 150.
const WORDS: [[[&str; 2]; 3]; 3] = [
    [["ALPHA", "BRAVO"], ["CHARLIE", "DELTA"], ["ECHO", "FOXTROT"]],
    [["GOLF", "HOTEL"], ["INDIA", "JULIET"], ["KILO", "LIMA"]],
    [["MIKE", "NOVEMBER"], ["OSCAR", "PAPA"], ["QUEBEC", "ROMEO"]],
];
/// Annotations: the page they're on, the word they sit over (none: away from the text), /NM.
const ANNOTS: [(usize, Option<&str>, &str); 3] = [(0, Some("BRAVO"), "a-bravo"), (1, None, "n-kilo"), (2, Some("PAPA"), "a-papa")];
/// Words held outside the pages too: HOTEL in an outline title, OSCAR in the Info /Title, KILO in
/// a note's text.
const HIDDEN: [&str; 3] = ["HOTEL", "OSCAR", "KILO"];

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
    /// Quarter-turns (0..4) applied to each page position.
    pub turns: Vec<u8>,
    pub gone: BTreeSet<String>,
    pub annots: BTreeSet<String>,
    /// Of HIDDEN, the words still in the outline, the properties or the note.
    pub hidden: BTreeSet<String>,
    /// Each page's text as the app showed it in this state: undo must bring it back exactly.
    pub texts: Vec<String>,
}

#[derive(Default, Serialize)]
pub struct State {
    pub now: Model,
    pub undo: Vec<(Model, Kind)>,
    pub redo: Vec<(Model, Kind)>,
    /// A save under way: whether it may append (every step since the last save turned pages only).
    pub pending: Option<bool>,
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
    /// Calls so far, naming the copies saved.
    calls: usize,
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

/// Shared `/Pages /Resources` across all 3 pages:
/// - `/Im#201` (escaped name, obj 16): a black 1x1 image drawn only on page 0 at `(140, 40)-(160, 60)`,
///   which must stay intact whenever other pages are redacted.
/// - `/Fm#202` (escaped name, obj 17): an inheriting Form XObject drawn only on page 2 holding
///   page 2's third line (`QUEBEC ROMEO`), which must retire cleanly when redacted despite a
///   `% /Fm#202 Do` comment decoy on page 1.
fn fixture() -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R /Outlines 10 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /Resources << /Font << /F1 9 0 R >> /XObject << /Im#201 16 0 R /Fm#202 17 0 R >> >> >>".to_string(),
    ];
    for p in 0..3 {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents {} 0 R /Annots [{} 0 R] >>", p + 6, p + 13));
    }
    for (p, lines) in WORDS.iter().enumerate() {
        let body: Vec<String> = match p {
            2 => lines[..2].iter().map(|l| format!("({} {}) Tj", l[0], l[1])).collect(),
            _ => lines.iter().map(|l| format!("({} {}) Tj", l[0], l[1])).collect(),
        };
        let mut s = format!("BT /F1 18 Tf 40 250 Td {} ET", body.join(" 0 -50 Td "));
        if p == 0 {
            s = format!("q 20 0 0 20 140 40 cm /Im#201 Do Q\n{s}");
        } else if p == 1 {
            s = format!("% /Fm#202 Do\n{s}");
        } else if p == 2 {
            s = format!("{s}\nq /Fm#202 Do Q");
        }
        objs.push(stream("", &s));
    }
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into());
    objs.push("<< /Type /Outlines /First 11 0 R /Last 11 0 R /Count 1 >>".into());
    objs.push("<< /Title (Notes on HOTEL) /Parent 10 0 R /Dest [4 0 R /Fit] >>".into());
    objs.push("<< /Title (File of OSCAR) /Producer (tear) >>".into());
    // Over BRAVO and PAPA (glyph boxes worked out from Helvetica's widths), and a note far away.
    objs.push("<< /Type /Annot /Subtype /Square /Rect [120 252 150 262] /NM (a-bravo) /C [1 0 0] /P 3 0 R >>".into());
    objs.push("<< /Type /Annot /Subtype /Text /Rect [230 20 250 40] /NM (n-kilo) /Contents (see KILO) /P 4 0 R >>".into());
    objs.push("<< /Type /Annot /Subtype /Square /Rect [120 202 145 212] /NM (a-papa) /C [0 0 1] /P 5 0 R >>".into());
    objs.push("<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x00\nendstream".into());
    objs.push(stream("/Type /XObject /Subtype /Form /BBox [0 0 300 300]", &format!("BT /F1 18 Tf 40 150 Td ({} {}) Tj ET", WORDS[2][2][0], WORDS[2][2][1])));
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
/// data), and whether it's an outline item, the properties or an annotation.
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
        let annot = matches!(&o, Obj::Dict(d) if d.name(b"Type") == Some(b"Annot"));
        out.push((num, hidden.contains(&num) || annot, s));
    }
    Ok(out)
}

fn set_pages(doc: &mut EditDoc, picks: Vec<Pick>) -> Result<(), Failure> {
    ok("set-pages", doc.apply(Op::SetPages { picks, options: Default::default() })).map(|_| ())
}

/// What the app is asked: a redaction (one word wherever a search finds it, or, on a page, one
/// area over the words of a line), a page edit, undo or redo, a save (and reopening the copy).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Call {
    Redact { page: Option<usize>, words: Vec<String>, keep_hidden: bool },
    Rotate { page: usize },
    Delete { page: usize },
    Move { from: usize, to: usize },
    Undo,
    Redo,
    Save { incremental: bool, reopen: bool },
}

/// A page as a reader sees it: the fixture words a search finds, its letters sorted, the /NM of its
/// annotations, and the 4 rotated candidate pixels for page 0's `/Im#201` patch (at 0, 90, 180, 270
/// degrees clockwise).
type PageView = (Vec<String>, String, BTreeSet<String>, [[u8; 3]; 4]);

/// Where a fixture word is in a saved file: the first object holding it that isn't an outline item,
/// the properties or an annotation; the first that is; whether its bytes are in the file at all.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Held {
    pub plain: Option<(u32, String)>,
    pub hidden: Option<(u32, String)>,
    pub bytes: bool,
}

/// A saved copy read back: its pages, its text, where each fixture word is.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Saved {
    pub mode: String,
    pub pages: Vec<PageView>,
    pub texts: Vec<String>,
    pub held: BTreeMap<String, Held>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Done,
    /// The areas found, and what's left under them after (glyphs, a sample).
    Redacted { found: usize, left: (usize, String) },
    Saved(Saved),
    Refused(String),
}

/// The edited document as the app and the agent tools read it: its pages, their text, which of the
/// hidden words the outline, properties or notes still hold; undo and redo.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    pub pages: Vec<PageView>,
    pub texts: Vec<String>,
    pub hidden: BTreeSet<String>,
    pub can_undo: bool,
    pub can_redo: bool,
}

fn probe_pixels(view: &Document, i: usize) -> Result<[[u8; 3]; 4], Failure> {
    let b = ok("render", view.render(&RenderRequest { annotations: false, ..RenderRequest::page(i, 0.5) }, &CancelToken::new()))?;
    let at = |x: u32, y: u32| -> [u8; 3] {
        let idx = ((y.min(b.height.saturating_sub(1)) * b.width + x.min(b.width.saturating_sub(1))) * 4) as usize;
        [b.data[idx], b.data[idx + 1], b.data[idx + 2]]
    };
    // Center of `(140..160, 40..60)` in 300x300 PDF space at 0.5 scale: (75, 125) unrotated,
    // rotating clockwise by 90 deg each turn.
    Ok([at(75, 125), at(25, 75), at(75, 25), at(125, 75)])
}

fn pages_of(view: &Document, doc: &EditDoc) -> Result<Vec<PageView>, Failure> {
    (0..view.page_count())
        .map(|i| {
            let (words, letters) = shown(view, i)?;
            Ok((words, letters, annots_of(doc, i)?, probe_pixels(view, i)?))
        })
        .collect()
}

/// The model's pages against what a reader sees: words, letters, annotations, and page 0's shared
/// escaped-name image `/Im#201`.
fn check_pages(stage: &str, pages: &[PageView], m: &Model) -> Result<(), Failure> {
    expect_eq!(&format!("{stage}-page-count"), pages.len(), m.pages.len());
    for (i, (words, letters, annots, pixels)) in pages.iter().enumerate() {
        let (want_words, want_letters) = expected(m, i);
        expect_eq!(&format!("{stage}-page-words"), (i, words), (i, &want_words));
        expect_eq!(&format!("{stage}-page-letters"), (i, letters), (i, &want_letters));
        expect_eq!(&format!("{stage}-annotations"), (i, annots), (i, &m.annots_on(i)));
        if m.pages[i] == 0 {
            let px = pixels[(m.turns[i] % 4) as usize];
            expect_eq!(&format!("{stage}-shared-escaped-image"), (i, px), (i, [0, 0, 0]));
        }
    }
    Ok(())
}

fn redact_areas(app: &mut Session, page: Option<usize>, words: &[String], keep_hidden: bool) -> Result<Reply, Failure> {
    let view = app.view()?;
    let mut areas: Vec<(usize, Vec<[f64; 4]>)> = Vec::new();
    match page {
        None => {
            for i in 0..view.page_count() {
                let rs = page_rects(&view, i, &words[0])?;
                if !rs.is_empty() {
                    areas.push((i, rs));
                }
            }
        }
        Some(i) => {
            let mut rs = Vec::new();
            for w in words {
                rs.extend(page_rects(&view, i, w)?);
            }
            if !rs.is_empty() {
                areas.push((i, vec![union(&rs)]));
            }
        }
    }
    let found: usize = areas.iter().map(|a| a.1.len()).sum();
    if found == 0 {
        return Ok(Reply::Redacted { found, left: (0, String::new()) });
    }
    if app.bug {
        for r in areas.iter_mut().flat_map(|a| a.1.iter_mut()) {
            r[2] = r[0] + (r[2] - r[0]) * 0.4;
        }
    }
    let terms = ok("text-under", redact::text_under(&view, &areas))?;
    let images = ok("images-under", redact::images_under(&app.doc, &areas))?;
    let res = ok("redact", app.doc.apply(Op::Redact { areas: areas.clone(), images, fill: Some([0.0, 0.0, 0.0]), terms, remove_hidden: !keep_hidden }))?;
    let OpResult::Redacted(_) = res else { return Err(Failure::assert("redact-reports", "no report")) };
    let left = ok("leftover", redact::leftover(&app.view()?, &areas))?;
    Ok(Reply::Redacted { found, left })
}

/// Save a copy and read it back; with `reopen` the copy becomes the document.
fn save(app: &mut Session, incremental: bool, reopen: bool) -> Result<Reply, Failure> {
    let out = app.dir.join(format!("copy-{}.pdf", app.calls));
    let mode = if incremental { SaveMode::Incremental } else { SaveMode::Rewrite };
    let rep = match app.doc.save(&out, false, &SaveOptions { mode, ..Default::default() }) {
        Ok(rep) => rep,
        Err(e) => return Ok(Reply::Refused(e.to_string())),
    };
    let bytes = ok("read-saved", std::fs::read(&out))?;
    let (doc, base) = open_file(&out)?;
    let objs = scan(&bytes)?;
    let held = WORDS
        .iter()
        .flatten()
        .flatten()
        .map(|w| {
            let first = |hid: bool| objs.iter().find(|(_, h, t)| *h == hid && t.contains(w)).map(|(num, _, t)| (*num, t.chars().take(120).collect()));
            (w.to_string(), Held { plain: first(false), hidden: first(true), bytes: bytes.windows(w.len()).any(|b| b == w.as_bytes()) })
        })
        .collect();
    let saved = Saved { mode: rep.mode.clone(), pages: pages_of(&base, &doc)?, texts: texts(&base)?, held };
    if reopen {
        app.doc = doc;
        app.base = base;
    }
    Ok(Reply::Saved(saved))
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

pub struct SessionHost;

impl Host for SessionHost {
    type App = Session;
    type Action = Call;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "redaction")?;
        let file = dir.join("doc.pdf");
        ok("write-fixture", std::fs::write(&file, fixture()))?;
        let (doc, base) = open_file(&file)?;
        Ok(Session { doc, base, dir, bug: ctx.bug.as_deref() == Some(BUG), calls: 0 })
    }

    fn act(&self, app: &mut Session, call: Call, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.calls += 1;
        match call {
            Call::Redact { page, words, keep_hidden } => return redact_areas(app, page, &words, keep_hidden),
            Call::Rotate { page } => {
                ok("rotate", app.doc.apply(Op::Rotate { pages: vec![page], degrees: 90, absolute: false }))?;
            }
            Call::Delete { page } => {
                let picks = app.doc.picks().into_iter().enumerate().filter(|(i, _)| *i != page).map(|(_, p)| p).collect();
                set_pages(&mut app.doc, picks)?;
            }
            Call::Move { from, to } => {
                let mut picks = app.doc.picks();
                let p = picks.remove(from);
                picks.insert(to, p);
                set_pages(&mut app.doc, picks)?;
            }
            Call::Undo => ok("undo", app.doc.undo())?,
            Call::Redo => ok("redo", app.doc.redo())?,
            Call::Save { incremental, reopen } => return save(app, incremental, reopen),
        }
        Ok(Reply::Done)
    }

    fn observe(&self, app: &Session, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| {
            let view = app.view()?;
            let hidden = HIDDEN.iter().filter(|h| !redact::hidden(&app.doc, &[h.to_string()]).is_empty()).map(|h| h.to_string()).collect();
            Ok(Shown { pages: pages_of(&view, &app.doc)?, texts: texts(&view)?, hidden, can_undo: app.doc.can_undo(), can_redo: app.doc.can_redo() })
        })();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, app: Session, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

fn shown_of(w: &World<'_, State>) -> Result<Shown, Failure> {
    let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
    shown.map_err(|e| Failure::assert("read-document", e))
}

pub struct RedactionTest;

impl Test for RedactionTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "redaction".into(),
            description: Some("Redaction by term and by area, with page edits, undo/redo and saves: the words go from everywhere, the rest stays".into()),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SessionHost)
    }

    fn state(&self) -> State {
        // The fixture's text, as a fresh copy of it reads.
        let texts = Document::from_bytes(fixture(), None).ok().and_then(|d| texts(&d).ok()).unwrap_or_default();
        let now = Model {
            pages: vec![0, 1, 2],
            turns: vec![0, 0, 0],
            gone: BTreeSet::new(),
            annots: ANNOTS.iter().map(|a| a.2.to_string()).collect(),
            hidden: HIDDEN.iter().map(|h| h.to_string()).collect(),
            texts,
        };
        State { now, undo: vec![], redo: vec![], pending: None }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let n = s.now.pages.len();
        // The same list in every state, so a shrunk run's steps keep their meaning (choices are
        // taken by position); what doesn't apply now is a rare no-op.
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
        all.into_iter()
            .map(|(a, w)| {
                let w = if applies(&a, s) { w } else { 1 };
                Choice::exact(a).weight(w)
            })
            .collect()
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let st = &mut *w.state;
        if !applies(&action, st) {
            return Ok(());
        }
        let before = st.now.clone();
        let m = &mut st.now;
        let (call, kind) = match action {
            Action::Redact { target, keep_hidden } => {
                // The words it takes at each page position.
                let (page, words): (Option<usize>, Vec<(usize, Vec<&'static str>)>) = match &target {
                    Target::Word(w) => {
                        let word = WORDS.iter().flatten().flatten().copied().find(|x| x == w).unwrap_or_default();
                        (None, (0..m.pages.len()).filter(|i| m.alive(*i).contains(&word)).map(|i| (i, vec![word])).collect())
                    }
                    Target::Line(i, l) => (Some(*i), vec![(*i, WORDS[m.pages[*i]][*l].iter().copied().filter(|w| !m.gone.contains(*w)).collect())]),
                };
                // An area over several words redacts them as one phrase: bookmarks, properties and
                // notes lose only what holds the whole phrase, not a word of it alone.
                let phrase = page.is_some() && words.first().is_some_and(|(_, ws)| ws.len() > 1);
                let sent: Vec<String> = match &target {
                    Target::Word(w) => vec![w.clone()],
                    Target::Line(..) => words[0].1.iter().map(|w| w.to_string()).collect(),
                };
                for (i, ws) in &words {
                    m.gone.extend(ws.iter().map(|w| w.to_string()));
                    let shown = m.pages[*i];
                    m.annots.retain(|nm| !ANNOTS.iter().any(|a| a.2 == nm && a.0 == shown && a.1.is_some_and(|w| ws.contains(&w))));
                    if !keep_hidden && !phrase {
                        m.hidden.retain(|h| !ws.contains(&h.as_str()));
                    }
                }
                (Call::Redact { page, words: sent, keep_hidden }, Kind::Redact)
            }
            Action::Rotate { page } => {
                m.turns[page] = (m.turns[page] + 1) % 4;
                (Call::Rotate { page }, Kind::Rotate)
            }
            Action::Delete { page } => {
                m.pages.remove(page);
                m.turns.remove(page);
                (Call::Delete { page }, Kind::Pages)
            }
            Action::Move { from, to } => {
                let p = m.pages.remove(from);
                m.pages.insert(to, p);
                let t = m.turns.remove(from);
                m.turns.insert(to, t);
                (Call::Move { from, to }, Kind::Pages)
            }
            Action::Undo => {
                let (prev, k) = st.undo.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                st.redo.push((std::mem::replace(&mut st.now, prev), k));
                w.send(HOST, Call::Undo);
                return Ok(());
            }
            Action::Redo => {
                let (next, k) = st.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                st.undo.push((std::mem::replace(&mut st.now, next), k));
                w.send(HOST, Call::Redo);
                return Ok(());
            }
            Action::Save { incremental, reopen } => {
                // Anything but turning pages removes data or changes the page list: only a
                // rewrite may save it.
                st.pending = Some(st.undo.iter().all(|u| u.1 == Kind::Rotate));
                w.send(HOST, Call::Save { incremental, reopen });
                return Ok(());
            }
        };
        st.undo.push((before, kind));
        st.redo.clear();
        w.send(HOST, call);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let call: Call = sent.decode()?;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let shown = shown_of(w)?;
        let st = &mut *w.state;
        match (call, reply) {
            (Call::Redact { .. }, Reply::Redacted { found, left }) => {
                expect_eq!("search-finds-the-words", found > 0, true);
                expect_eq!("nothing-left-under-areas", left, (0, String::new()));
            }
            (Call::Save { incremental, .. }, reply) if incremental && st.pending == Some(false) => match reply {
                Reply::Refused(why) if why.contains("can't append an update") => {}
                Reply::Refused(why) => return Err(Failure::assert("save", why)),
                _ => return Err(Failure::assert("incremental-refused-after-removal", "an update was appended over removed data")),
            },
            (Call::Save { .. }, Reply::Refused(why)) => return Err(Failure::assert("save", why)),
            (Call::Save { incremental, reopen }, Reply::Saved(saved)) => {
                let m = &mut st.now;
                expect_eq!("save-mode", saved.mode.as_str(), if incremental { "incremental" } else { "rewrite" });
                check_pages("saved", &saved.pages, m)?;
                for w in &m.gone {
                    let kept = m.hidden.contains(w);
                    let held = saved.held.get(w).cloned().unwrap_or_default();
                    if let Some((num, text)) = held.plain.or(if kept { None } else { held.hidden.clone() }) {
                        return Err(Failure::assert("saved-file-holds-redacted-word", format!("{w} in object {num}: {text}")));
                    }
                    if !kept && held.bytes {
                        return Err(Failure::assert("saved-bytes-hold-redacted-word", w.clone()));
                    }
                }
                // A written outline keeps only entries pointing at kept pages: HOTEL's points at its
                // page. KILO's note is on the same page and goes with it.
                let mut hidden = m.hidden.clone();
                if !m.pages.contains(&1) {
                    hidden.remove("HOTEL");
                    hidden.remove("KILO");
                }
                for h in HIDDEN {
                    let held = saved.held.get(h).is_some_and(|x| x.hidden.is_some());
                    expect_eq!("saved-hidden-text", (h, held), (h, hidden.contains(h)));
                }
                if reopen {
                    m.hidden = hidden;
                    m.texts = saved.texts;
                    st.undo.clear();
                    st.redo.clear();
                }
                st.pending = None;
                return Ok(());
            }
            _ => {}
        }
        // Each page's text as the app shows it now: undo must bring it back exactly.
        if !matches!(sent.decode::<Call>()?, Call::Undo | Call::Redo | Call::Save { .. }) {
            st.now.texts = shown.texts;
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let m = &s.now;
        let shown = shown_of(w)?;
        check_pages("live", &shown.pages, m)?;
        expect_eq!("text-as-it-was", shown.texts, m.texts);
        for h in HIDDEN {
            let held = shown.hidden.contains(h);
            // The note is looked for on the pages there are: gone with its page.
            let want = m.hidden.contains(h) && (h != "KILO" || m.pages.contains(&1));
            expect_eq!("hidden-text", (h, held), (h, want));
        }
        expect_eq!("can-undo", shown.can_undo, !s.undo.is_empty());
        expect_eq!("can-redo", shown.can_redo, !s.redo.is_empty());
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(RedactionTest)]
}
