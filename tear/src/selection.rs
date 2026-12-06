//! Text selection as the phones drive it, through the C interface (reader_selection_*): a long press
//! selects a word or a line and a drag after it extends it, a pointer's press puts a caret and its
//! drag extends that, a handle (either end) is dragged anywhere, past the other end and onto other
//! lines and pages, the way the apps call reader_selection_move (they swap the end they move when
//! the ends cross), select all, clear. On a Hebrew page and a two-column page written here, then
//! real pages (corpus/, scripts/fetch-corpus.sh: Arabic prose, an Arabic article with numbered
//! paragraphs, an English paper), put in one document. After every step, against the core's own text pages: the selection runs forward
//! and covers every character between its ends and nothing else, page by page (contiguous in
//! reading order); its text is those characters; a handle's drag keeps the other end where it was
//! and puts the dragged one at the finger, swapping when they cross rather than collapsing; each
//! end says which way its line reads; a long press holds the character under it; select all runs
//! from the first character to the last; a cleared selection selects nothing.

use crate::common;
use reader::*;
use reader_core::{Document, Point, TextPage};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::{CStr, CString};
use std::path::PathBuf;
use std::ptr;
use std::sync::{Arc, OnceLock};
use tear_host::{Choice, ErasedTest, Failure, GenDesc, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq, g};

/// Planted in this host, not in the core: a handle's drag keeps moving the end it began on after
/// the ends cross, as the iPhone app did (#60), so every move re-anchors at the finger's last point.
const BUG: &str = "drag-moves-first-end";
const HOST: &str = "phone";

/// The corpus pages (0-based) after the two written here: Arabic prose with a Latin word in it, an
/// Arabic article with numbered paragraphs, an English paper's first. Files on the fetch script's
/// first list, so every checkout's corpus has them (the M4's shared one included).
const CORPUS: [(&str, &[usize]); 2] = [("udhr_ar.pdf", &[1, 33]), ("attention.pdf", &[0])];

/// Where on a word a finger goes: across it (before, at its left, middle, right edge, after), in
/// the gap above its line, or out at the page's left or right edge level with it.
const SPOTS: i64 = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Caret {
    pub page: usize,
    pub index: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    /// A long press on a word: its word (or its line, `line`).
    Press { page: usize, word: usize, spot: usize, line: bool },
    /// A pointer's press: an empty caret there.
    Point { page: usize, word: usize, spot: usize },
    /// The finger or pointer still down after a press, moved.
    Extend { page: usize, word: usize, spot: usize },
    /// A handle taken: 0 the start's, 1 the end's.
    Grab { end: usize },
    /// The handle held, moved.
    Drag { page: usize, word: usize, spot: usize },
    /// The handle let go.
    Release,
    All,
    Clear,
}

/// A handle's drag as the apps keep it: the end that stays, and the end the finger holds now.
struct Held {
    fixed: Caret,
    moving: u32,
}

pub struct Session {
    doc: *mut ReaderDocument,
    sel: *mut ReaderSelection,
    held: Option<Held>,
    bug: bool,
    _dir: PathBuf,
}

// SAFETY: this trial's handles alone, used from one thread at a time.
unsafe impl Send for Session {}

impl Drop for Session {
    fn drop(&mut self) {
        // SAFETY: from reader_selection_new and reader_open_path, freed once.
        unsafe {
            reader_selection_free(self.sel);
            reader_close(self.doc);
        }
    }
}

fn last_error() -> String {
    // SAFETY: the interface's thread-local message, or null.
    unsafe {
        let p = reader_last_error();
        if p.is_null() { String::new() } else { CStr::from_ptr(p).to_string_lossy().into_owned() }
    }
}

fn status(name: &str, s: ReaderStatus) -> Result<(), Failure> {
    if s == ReaderStatus::Ok { Ok(()) } else { Err(Failure::assert(name, format!("{s:?}: {}", last_error()))) }
}

/// A Hebrew page: Helvetica's codes a to z read back as the Hebrew letters (its ToUnicode map), in
/// three lines of words of every length, and an English line under them.
fn hebrew_page() -> Vec<u8> {
    let he = ["abc defgh ij klmnop qr", "stuv wx yzab cdefghij", "klm no pqrstu vwx yz abcd"];
    let mut s = String::new();
    for (k, l) in he.iter().enumerate() {
        s.push_str(&format!("BT /F1 18 Tf 72 {} Td ({l}) Tj ET\n", 700 - 30 * k));
    }
    s.push_str("BT /F2 18 Tf 72 600 Td (An English line below them) Tj ET\n");
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /Hebrew def /CMapType 2 def \
        1 begincodespacerange <00> <FF> endcodespacerange 2 beginbfrange <20> <20> <0020> <61> <7A> <05D0> endbfrange \
        endcmap CMapName currentdict /CMap defineresource pop end end";
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 7 0 R >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
    ])
}

/// Two columns of 24 lines, drawn a column at a time as a paper is (so the core reads the left one
/// to its foot before the right), under a heading across both.
fn two_columns() -> Vec<u8> {
    let words: Vec<&str> = "selection follows the reading order of a page set in two columns so a drag from one column to the other takes the rest of the first and the start of the second as a reader would read them down one and up to the next".split(' ').collect();
    let mut s = String::from("BT /F1 16 Tf 72 740 Td (A page in two columns) Tj ET\n");
    for (x, mut k) in [(72, 0), (320, 7)] {
        for row in 0..24 {
            let mut line = String::new();
            while line.len() < 40 {
                line.push_str(words[k % words.len()]);
                line.push(' ');
                k += 3;
            }
            s.push_str(&format!("BT /F1 10 Tf {x} {} Td ({}) Tj ET\n", 700 - 14 * row, line.trim_end()));
        }
    }
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ])
}

/// The test's document, made once: the Hebrew page, the two-column page, then the corpus pages.
fn fixture() -> Result<&'static [u8], Failure> {
    static DOC: OnceLock<Result<Vec<u8>, String>> = OnceLock::new();
    let made = DOC.get_or_init(|| {
        use reader_ops::edit::{AssembleOptions, EditDoc, Op, OutlineMode, Pick, SaveOptions, source};
        let corpus = std::env::var_os("READER_CORPUS").map(PathBuf::from).unwrap_or_else(|| PathBuf::from(concat!(env!("CARGO_MANIFEST_DIR"), "/../corpus")));
        let he = source(Arc::new(reader_ops::Bytes::Owned(hebrew_page())), None, None, 0).map_err(|e| e.to_string())?;
        let mut doc = EditDoc::open(Arc::new(he));
        let cols = doc.add_source(Arc::new(source(Arc::new(reader_ops::Bytes::Owned(two_columns())), None, None, 1).map_err(|e| e.to_string())?));
        let mut picks = vec![Pick { source: 0, page: 0, rotate: 0 }, Pick { source: cols, page: 0, rotate: 0 }];
        for (k, (file, pages)) in CORPUS.iter().enumerate() {
            let path = corpus.join(file);
            let bytes = reader_ops::Bytes::open(&path).map_err(|e| format!("{e}: the corpus (scripts/fetch-corpus.sh, or READER_CORPUS)"))?;
            let s = doc.add_source(Arc::new(source(Arc::new(bytes), None, Some(&path), k as u16 + 2).map_err(|e| e.to_string())?));
            picks.extend(pages.iter().map(|&page| Pick { source: s, page, rotate: 0 }));
        }
        let options = AssembleOptions { outline: OutlineMode::None, forms: false, attachments: false, metadata_from: 0 };
        doc.apply(Op::SetPages { picks, options }).map_err(|e| e.to_string())?;
        doc.to_bytes(&SaveOptions::default()).map_err(|e| e.to_string())
    });
    made.as_deref().map_err(|e| Failure::assert("fixture", e.clone()))
}

/// Where a finger at `spot` of word `word` (counted round) of `page` is, page space.
fn spot_point(tp: &TextPage, word: usize, spot: usize) -> Point {
    if tp.words.is_empty() {
        return Point::new(tp.size.w / 2.0, tp.size.h / 2.0);
    }
    let b = tp.words[word % tp.words.len()].bbox;
    let (h, my) = (b.y1 - b.y0, (b.y0 + b.y1) / 2.0);
    match spot {
        0 => Point::new(b.x0 - h, my),
        1 => Point::new(b.x0 + 0.5, my),
        2 => Point::new((b.x0 + b.x1) / 2.0, my),
        3 => Point::new(b.x1 - 0.5, my),
        4 => Point::new(b.x1 + h, my),
        5 => Point::new((b.x0 + b.x1) / 2.0, b.y0 - 0.25 * h),
        6 => Point::new(1.0, my),
        _ => Point::new(tp.size.w - 1.0, my),
    }
}

fn is_rtl(c: char) -> bool {
    matches!(c as u32, 0x0590..=0x08FF | 0xFB1D..=0xFDFF | 0xFE70..=0xFEFF)
}

/// Which way the line holding character `i` reads, by its letters alone: right to left when all
/// are Hebrew or Arabic, left to right when none is; None for a line of both (the core weighs those).
fn reads_rtl(tp: &TextPage, i: usize) -> Option<bool> {
    let line = &tp.lines[tp.line_of(i)?];
    let letters: Vec<char> = tp.chars[line.chars.clone()].iter().map(|c| c.c).filter(|c| c.is_alphabetic()).collect();
    let rtl = letters.iter().filter(|c| is_rtl(**c)).count();
    if rtl == 0 {
        Some(false)
    } else if rtl == letters.len() {
        Some(true)
    } else {
        None
    }
}

/// Text as compared: no spaces, line breaks or hyphens (copying joins a word split at a line's end).
fn norm(s: &str) -> String {
    s.chars().filter(|c| !c.is_whitespace() && *c != '-' && *c != '\u{AD}').collect()
}

/// The core's own text pages of the test's document, read once: the oracle.
fn oracle() -> Result<&'static [Arc<TextPage>], Failure> {
    static PAGES: OnceLock<Result<Vec<Arc<TextPage>>, String>> = OnceLock::new();
    let read = PAGES.get_or_init(|| {
        let bytes = fixture().map_err(|f| f.message)?.to_vec();
        let core = Document::from_bytes(bytes, None).map_err(|e| e.to_string())?;
        (0..core.page_count()).map(|p| core.text_page(p).map_err(|e| e.to_string())).collect()
    });
    read.as_deref().map_err(|e| Failure::assert("oracle", e.clone()))
}

/// Where a finger at `spot` of word `word` of `page` (counted round) is, page space.
fn point(pages: &[Arc<TextPage>], page: usize, word: usize, spot: usize) -> (usize, Point) {
    let page = page % pages.len();
    (page, spot_point(&pages[page], word, spot))
}

/// What the app is told: a press (word, line or a pointer's caret) or the finger moved after it, a
/// handle taken and moved, let go, select all, clear.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Call {
    Start { page: usize, x: f32, y: f32, granularity: u32 },
    Extend { page: usize, x: f32, y: f32 },
    Grab { end: usize },
    Drag { page: usize, x: f32, y: f32 },
    Release,
    All,
    Clear,
}

/// A selection's ends and which way each one's line reads.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Range {
    pub start: Caret,
    pub end: Caret,
    pub start_rtl: u32,
    pub end_rtl: u32,
}

/// The selection as the apps show it: its range, its highlight (page, first character, end), its text.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    pub range: Option<Range>,
    pub hits: Vec<(usize, usize, usize)>,
    pub text: String,
}

impl Session {
    fn range(&self) -> Option<Range> {
        let mut r = ReaderSelectionRange::default();
        // SAFETY: this trial's selection.
        (unsafe { reader_selection_range(self.sel, &mut r) } == 1).then_some(Range {
            start: Caret { page: r.start_page as usize, index: r.start_index as usize },
            end: Caret { page: r.end_page as usize, index: r.end_index as usize },
            start_rtl: r.start_rtl,
            end_rtl: r.end_rtl,
        })
    }

    fn text(&self) -> Result<String, Failure> {
        let mut t = ptr::null_mut();
        // SAFETY: this trial's selection; the string is read, then freed.
        unsafe {
            status("selection-text", reader_selection_text(self.sel, &mut t))?;
            let mut n = 0;
            let p = reader_string_utf8(t, &mut n);
            let s = if p.is_null() { String::new() } else { String::from_utf8_lossy(std::slice::from_raw_parts(p, n)).into_owned() };
            reader_string_free(t);
            Ok(s)
        }
    }

    /// The highlight as the apps draw it: (page, first character, end) per page with any.
    fn hits(&self) -> Result<Vec<(usize, usize, usize)>, Failure> {
        let mut h = ptr::null_mut();
        // SAFETY: this trial's selection; the search handle is read, then freed.
        unsafe {
            status("selection-rects", reader_selection_rects(self.sel, 0, reader_page_count(self.doc), &mut h))?;
            let mut n = 0;
            let p = reader_search_hits(h, &mut n);
            let out = if p.is_null() { vec![] } else { std::slice::from_raw_parts(p, n).iter().map(|x| (x.page as usize, x.start as usize, x.end as usize)).collect() };
            reader_search_free(h);
            Ok(out)
        }
    }
}

/// What every step leaves true of the selection, against the core's text pages.
fn invariants(pages: &[Arc<TextPage>], shown: &Shown) -> Result<(), Failure> {
    let Some(r) = shown.range else {
        expect_eq!("nothing-highlighted", &shown.hits, &Vec::<(usize, usize, usize)>::new());
        expect_eq!("no-text", &shown.text, &String::new());
        return Ok(());
    };
    let (a, b) = (r.start, r.end);
    if (a.page, a.index) >= (b.page, b.index) {
        return Err(Failure::assert("runs-forward", format!("{a:?} to {b:?}")));
    }
    // Every character between the ends, page by page, and nothing else.
    let mut want = Vec::new();
    let mut chars = String::new();
    for p in a.page..=b.page {
        let n = pages.get(p).map_or(0, |tp| tp.chars.len());
        let lo = if p == a.page { a.index } else { 0 };
        let hi = if p == b.page { b.index } else { n };
        if p >= pages.len() || lo > n || hi > n {
            return Err(Failure::assert("ends-on-the-page", format!("{a:?} to {b:?}, page {p} has {n}")));
        }
        if lo < hi {
            want.push((p, lo, hi));
            chars.extend(pages[p].chars[lo..hi].iter().map(|c| c.c));
        }
    }
    expect_eq!("contiguous", &shown.hits, &want);
    expect_eq!("text-between-ends", norm(&shown.text), norm(&chars));
    // Each end says which way its line reads, where its letters settle it.
    if let Some(rtl) = reads_rtl(&pages[a.page], a.index) {
        expect_eq!("start-direction", r.start_rtl, rtl as u32);
    }
    if let Some(rtl) = reads_rtl(&pages[b.page], b.index.saturating_sub(1)) {
        expect_eq!("end-direction", r.end_rtl, rtl as u32);
    }
    Ok(())
}

pub struct PhoneHost;

impl Host for PhoneHost {
    type App = Session;
    type Action = Call;
    type Reply = ();
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let bytes = fixture()?;
        let dir = common::trial_dir(ctx, "selection")?;
        let file = dir.join("pages.pdf");
        common::ok("tmp", std::fs::write(&file, bytes))?;
        let c = CString::new(file.to_str().unwrap_or_default()).map_err(|e| Failure::assert("path", e.to_string()))?;
        let (mut doc, mut sel) = (ptr::null_mut(), ptr::null_mut());
        // SAFETY: a path and out-pointers; the handles are freed when the session drops.
        unsafe {
            status("open", reader_open_path(c.as_ptr(), ptr::null(), 0, &mut doc))?;
            status("selection-new", reader_selection_new(doc, &mut sel))?;
        }
        Ok(Session { doc, sel, held: None, bug: ctx.bug.as_deref() == Some(BUG), _dir: dir })
    }

    fn act(&self, app: &mut Session, call: Call, _ctx: &HostCtx) -> Result<(), Failure> {
        let sel = app.sel;
        match call {
            // SAFETY (each call): this trial's selection.
            Call::Start { page, x, y, granularity } => status("press", unsafe { reader_selection_start(sel, page as u32, x, y, granularity) })?,
            Call::Extend { page, x, y } => status("extend", unsafe { reader_selection_extend(sel, page as u32, x, y) })?,
            Call::Grab { end } => {
                let r = app.range().ok_or_else(|| Failure::assert("grab", "no selection to grab"))?;
                let moving = if end == 0 { READER_SELECTION_START } else { READER_SELECTION_END };
                app.held = Some(Held { fixed: if end == 0 { r.end } else { r.start }, moving });
            }
            Call::Drag { page, x, y } => {
                let now = app.range();
                let bug = app.bug;
                let held = app.held.as_mut().ok_or_else(|| Failure::assert("drag", "no handle held"))?;
                // As the apps: the end that isn't the one staying moves (past it the ends swap, and
                // the finger holds the end that was the other); the planted bug keeps the first.
                if !bug {
                    held.moving = if now.map(|r| r.start) == Some(held.fixed) { READER_SELECTION_END } else { READER_SELECTION_START };
                }
                let moving = held.moving;
                status("drag", unsafe { reader_selection_move(sel, moving, page as u32, x, y) })?;
            }
            Call::Release => app.held = None,
            Call::All => status("all", unsafe { reader_selection_all(sel) })?,
            Call::Clear => unsafe { reader_selection_clear(sel) },
        }
        Ok(())
    }

    fn observe(&self, app: &Session, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| Ok(Shown { range: app.range(), hits: app.hits()?, text: app.text()? }))();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }
}

/// What the person is doing: a press still down (a move extends it), a handle held (and the end
/// that stays).
#[derive(Default, Serialize)]
pub struct State {
    pub pressing: bool,
    pub held: Option<Caret>,
}

fn shown_of(w: &World<'_, State>) -> Result<Shown, Failure> {
    let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
    shown.map_err(|e| Failure::assert("read-selection", e))
}

pub struct SelectionTest;

fn variant(name: &str, fields: Vec<(&str, GenDesc)>) -> GenDesc {
    g::object([(name, g::object(fields))])
}

impl Test for SelectionTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "selection".into(),
            description: Some("Text selection through the C interface on Hebrew, Arabic, two-column and English pages: presses, carets, handle drags past the other end, select all, clear".into()),
            max_steps: Some(24),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, PhoneHost)
    }

    fn state(&self) -> State {
        State::default()
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let n = oracle().map_or(1, |p| p.len().max(1));
        let at = || vec![("page", g::int(0, n as i64 - 1)), ("word", g::int(0, 400)), ("spot", g::int(0, SPOTS - 1))];
        let mut c = Vec::new();
        if w.state.held.is_some() {
            c.push(Choice::generated("drag", variant("Drag", at())).weight(12));
            c.push(Choice::exact(Action::Release).weight(3));
            return c;
        }
        let mut press = at();
        press.push(("line", g::frequency([(6, g::constant(false)), (1, g::constant(true))])));
        c.push(Choice::generated("press", variant("Press", press)).weight(6));
        c.push(Choice::generated("point", variant("Point", at())).weight(2));
        if w.state.pressing {
            c.push(Choice::generated("extend", variant("Extend", at())).weight(8));
        }
        if w.snapshot(HOST).is_some_and(|s| !s["Ok"]["range"].is_null()) {
            c.push(Choice::generated("grab", variant("Grab", vec![("end", g::int(0, 1))])).weight(8));
            c.push(Choice::exact(Action::Clear).weight(1));
        }
        c.push(Choice::exact(Action::All).weight(1));
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let pages = oracle()?;
        let call = match action {
            Action::Press { page, word, spot, line } => {
                let (p, at) = point(pages, page, word, spot);
                w.state.pressing = true;
                Call::Start { page: p, x: at.x, y: at.y, granularity: if line { READER_SELECT_LINE } else { READER_SELECT_WORD } }
            }
            Action::Point { page, word, spot } => {
                let (p, at) = point(pages, page, word, spot);
                w.state.pressing = true;
                Call::Start { page: p, x: at.x, y: at.y, granularity: READER_SELECT_CHAR }
            }
            Action::Extend { page, word, spot } => {
                let (p, at) = point(pages, page, word, spot);
                Call::Extend { page: p, x: at.x, y: at.y }
            }
            Action::Grab { end } => {
                let r = shown_of(w)?.range.ok_or_else(|| Failure::assert("grab", "no selection to grab"))?;
                w.state.held = Some(if end == 0 { r.end } else { r.start });
                w.state.pressing = false;
                Call::Grab { end }
            }
            Action::Drag { page, word, spot } => {
                let (p, at) = point(pages, page, word, spot);
                Call::Drag { page: p, x: at.x, y: at.y }
            }
            Action::Release => {
                w.state.held = None;
                Call::Release
            }
            Action::All => {
                w.state.pressing = false;
                Call::All
            }
            Action::Clear => {
                w.state.pressing = false;
                Call::Clear
            }
        };
        w.send(HOST, call);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, _reply: Value) -> Result<(), Failure> {
        let pages = oracle()?;
        let shown = shown_of(w)?;
        match sent.decode::<Call>()? {
            Call::Start { page, x, y, granularity } if granularity != READER_SELECT_CHAR => {
                // It holds the character pressed (or the nearest, on the nearest line).
                if let (Some(i), Some(r)) = (pages[page].char_near(Point::new(x, y)), shown.range) {
                    let inside = (r.start.page, r.start.index) <= (page, i) && (page, i + 1) <= (r.end.page, r.end.index);
                    if !inside && !pages[page].chars[i].c.is_whitespace() {
                        return Err(Failure::assert("press-holds-its-character", format!("character {i} of page {page} outside {r:?}")));
                    }
                }
            }
            Call::Start { .. } => expect_eq!("a-caret-selects-nothing", shown.range.is_some(), false),
            Call::Drag { page, x, y } => {
                // The other end stays; the dragged one is at the finger's caret; empty only when they meet.
                let fixed = w.state.held.ok_or_else(|| Failure::assert("drag", "no handle held"))?;
                let finger = Caret { page, index: pages[page].caret_at(Point::new(x, y)) };
                let (lo, hi) = if (finger.page, finger.index) < (fixed.page, fixed.index) { (finger, fixed) } else { (fixed, finger) };
                let want = (lo != hi).then_some((lo, hi));
                expect_eq!("drag-keeps-the-other-end", shown.range.map(|r| (r.start, r.end)), want);
            }
            Call::All => {
                let last = pages.len() - 1;
                expect_eq!("all-is-everything", shown.range.map(|r| (r.start, r.end)), Some((Caret { page: 0, index: 0 }, Caret { page: last, index: pages[last].chars.len() })));
            }
            Call::Clear => expect_eq!("cleared-selects-nothing", shown.range.is_some(), false),
            _ => {}
        }
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        invariants(oracle()?, &shown_of(w)?)
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(SelectionTest)]
}
