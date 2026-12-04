//! Editing page text through the C interface the phones use: a run set to new text, find and
//! replace over the document, undo and redo, saves read back and the saved file opened again.
//! The test keeps what each line of each page should say and checks the edited document's runs
//! and its text (as reader-core reads it) against that after every step.

use crate::common;
use reader::*;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use tear_host::{Choice, Ctx, ErasedTest, Failure, Test, TestInfo, expect_eq};

/// Planted in this host, not in the core: a run is set to its text without the last character.
const BUG: &str = "set-text-drops-last-char";
const PAGE_H: f64 = 792.0;

/// The fixture's lines, page by page: font resource, size, baseline (from the page's foot) and
/// text. Mixed faces and sizes, unevenly spaced, so no two lines make a paragraph. F1 is
/// Helvetica, F2 Times with its widths, F3 Times without (a standard font may leave them out).
type Line = (&'static str, f64, f64, &'static str);
const LINES: [&[Line]; 2] = [
    &[("F1", 20.0, 720.0, "the cat sat"), ("F2", 14.0, 680.0, "a dog and a cat"), ("F1", 11.0, 655.0, "Fish (raw) 42"), ("F2", 17.0, 610.0, "the mat")],
    &[("F2", 16.0, 700.0, "cat cat dog"), ("F1", 12.0, 660.0, "Cafe au lait"), ("F2", 10.0, 640.0, "the end"), ("F3", 13.0, 600.0, "Lorem ipsum")],
];
/// Times-Roman's widths for codes 32 to 126 (its AFM's).
const TIMES_ASCII: &str = "250 333 408 500 500 833 778 180 333 333 500 564 250 333 250 278 500 500 500 500 500 500 500 500 500 500 278 278 564 564 564 444 921 722 667 667 722 611 556 722 722 333 389 722 611 889 722 722 556 722 667 556 611 722 722 944 722 722 611 333 278 333 469 500 333 444 500 444 500 444 333 500 500 278 278 500 278 778 500 500 500 500 333 389 278 500 500 722 500 500 444 480 200 480 541";
/// Known: a line in Times, Times-Bold or another standard font but Helvetica and Courier, its
/// widths left out, can't be edited ("an encoding the editor can't read"; see the findings).
const TIMES_BUG: &str = "standard-font-without-widths-blocked";
/// Known: a case-sensitive search matches regardless of case on a page with no capital letters
/// (see the findings), so replace changes text the query doesn't match.
const CASE_BUG: &str = "case-sensitive-search-ignores-case-on-lowercase-pages";

/// What a run may be set to: WinAnsi text the standard fonts have, escapes a string needs, and
/// emptied.
const TYPED: [&str; 8] = ["the dog", "cat", "", "Caf\u{e9} cr\u{e8}me", "(a) b\\c", "x  y", "THE CAT SAT ON IT", "mat cat"];
/// The third page: a paragraph in Helvetica 12 (baselines 14 apart from 700 down, ragged right)
/// and a line in Times close below it, which a paragraph growing pushes down and closing up pulls
/// up (once a shorter paragraph leaves it more than a line and a half away, it stays put).
const PARA: [&str; 4] = ["When the cat sat on the mat, the dog", "lay by the door and watched the rain", "fall on the garden all day long until", "night came."];
const BELOW: &str = "Signed below";
/// What the paragraph may be set to: shorter (closing up offered), longer, long enough to push
/// the line below down, and with what a string escapes.
const PARAS: [&str; 4] = [
    "When the cat sat on the mat, the dog sat at the door.",
    "When the cat sat on the mat, the dog lay by the door and watched the rain fall on the garden all day long until night came. Then the cat went in and the dog followed it.",
    "When the cat sat on the mat, the dog lay by the door and watched the rain fall on the garden all day long until night came. Then the cat went in and the dog followed it, and the house was quiet again until the morning, when the rain stopped and the sun came out over the wet garden.",
    "Caf\u{e9} (open) all day: the cat \\ the dog sat on the mat by the door, waiting for the rain to end.",
];
const LEADING: f32 = 14.0;
/// Known: a paragraph whose last line has a descender (g, p, y...) can't grow into the blank space
/// below it: "It doesn't fit" (see the findings).
const DESCENDER_BUG: &str = "paragraph-descender-leaves-no-room";
const QUERIES: [&str; 6] = ["cat", "the", "dog", "a", "Cat", "at"];
const WITH: [&str; 5] = ["dog", "cat", "", "kitten", "\u{e9}t\u{e9}"];

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    SetText { page: usize, line: usize, text: String },
    Replace { query: String, with: String, case: bool },
    Undo,
    Redo,
    SaveAs { reopen: bool },
    Save,
    SetParagraph { text: String },
    CloseUp,
}

#[derive(Default, Serialize)]
pub struct State {
    /// Each page's lines as typed (an emptied line stays, saying nothing).
    pub pages: Vec<Vec<String>>,
    pub undo: Vec<Vec<Vec<String>>>,
    pub redo: Vec<Vec<Vec<String>>>,
    /// How far closing up the space the last paragraph edit left would pull the text below up.
    pub offer: Option<f32>,
}

// The other tests' fixture, unused here: named so this test's crate alone builds clean.

/// Each page's runs as the session lists them: text and box, exactly.
type Runs = Vec<Vec<(String, [f32; 4])>>;

pub struct Session {
    doc: *mut ReaderDocument,
    edit: *mut ReaderEdit,
    dir: PathBuf,
    bug: bool,
    /// The runs as they were before each step undo can take back, and after each redo can.
    before: Vec<Runs>,
    after: Vec<Runs>,
}

// SAFETY: the handles are this trial's alone, used from one thread at a time; the interface
// locks a session for each call, as the phones call it from any thread.
unsafe impl Send for Session {}

fn c(s: &str) -> CString {
    CString::new(s).unwrap()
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

fn fixture() -> Vec<u8> {
    let para: Vec<Line> = PARA.iter().enumerate().map(|(k, t)| ("F1", 12.0, 700.0 - 14.0 * k as f64, *t)).chain([("F2", 12.0, 630.0, BELOW)]).collect();
    let content = |lines: &[Line]| {
        let mut s = String::new();
        for (f, size, y, t) in lines {
            s.push_str(&format!("BT /{f} {size} Tf 72 {y} Td ({t}) Tj ET\n"));
        }
        format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len() + 1)
    };
    let res = "/Resources << /Font << /F1 7 0 R /F2 8 0 R /F3 9 0 R >> >>";
    // Past ASCII only é and è are typed: the rest take a width that's never drawn.
    let high: Vec<&str> = (127..=255).map(|c| if c == 232 || c == 233 { "444" } else { "500" }).collect();
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 10 0 R] /Count 3 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 5 0 R {res} >>"),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 6 0 R {res} >>"),
        content(LINES[0]),
        content(LINES[1]),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        format!("<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /Encoding /WinAnsiEncoding /FirstChar 32 /LastChar 255 /Widths [{TIMES_ASCII} {}] >>", high.join(" ")),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Times-Roman /Encoding /WinAnsiEncoding >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 11 0 R {res} >>"),
        content(&para),
    ])
}

/// Text as a reader compares it: spaces in a row as one, none at the ends.
fn norm(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
}

/// Each page's runs, top to bottom, blank ones left out.
fn runs_of(e: *const ReaderEdit, pages: usize) -> Result<Runs, Failure> {
    let mut out = Vec::new();
    for p in 0..pages {
        let mut r = ptr::null_mut();
        // SAFETY: a live session; the list is read, then freed once.
        let mut list = unsafe {
            status("text-runs", reader_edit_text_runs(e, p as u32, ReaderRect { x0: 0.0, y0: 0.0, x1: 612.0, y1: PAGE_H as f32 }, &mut r))?;
            let (mut n, mut sl) = (0, 0);
            let items = std::slice::from_raw_parts(reader_runs_items(r, &mut n), n).to_vec();
            let strings = std::slice::from_raw_parts(reader_runs_strings(r, &mut sl), sl).to_vec();
            reader_runs_free(r);
            items.iter().map(|i| (String::from_utf8_lossy(&strings[i.text_offset as usize..(i.text_offset + i.text_len) as usize]).into_owned(), [i.rect.x0, i.rect.y0, i.rect.x1, i.rect.y1], i.index)).collect::<Vec<_>>()
        };
        list.sort_by(|a, b| a.1[1].total_cmp(&b.1[1]).then(a.2.cmp(&b.2)));
        out.push(list.into_iter().map(|(t, r, _)| (t, r)).collect());
    }
    Ok(out)
}

/// The run of page `page` on line `line`'s baseline: its index for an edit.
fn run_on(e: *const ReaderEdit, page: usize, line: usize) -> Result<Option<u32>, Failure> {
    let (_, size, y, _) = LINES[page][line];
    let at = (PAGE_H - y - size * 0.3) as f32;
    let mut r = ptr::null_mut();
    // SAFETY: a live session; the list is read, then freed once.
    unsafe {
        status("text-runs", reader_edit_text_runs(e, page as u32, ReaderRect { x0: 0.0, y0: at, x1: 612.0, y1: at }, &mut r))?;
        let mut n = 0;
        let items = std::slice::from_raw_parts(reader_runs_items(r, &mut n), n);
        let found = items.iter().find(|i| i.rect.y0 <= at && at <= i.rect.y1).map(|i| i.index);
        reader_runs_free(r);
        Ok(found)
    }
}

/// Each page's text as reader-core reads document `d`, a line a line, blank ones left out.
fn text_of(d: *const ReaderDocument) -> Result<Vec<Vec<String>>, Failure> {
    // SAFETY: a live document; each page's text read, then freed once.
    unsafe {
        let n = reader_page_count(d);
        let mut out = Vec::new();
        for p in 0..n {
            let mut t = ptr::null_mut();
            status("page-text", reader_text_open(d, p, &mut t))?;
            let mut len = 0;
            let s = String::from_utf8_lossy(std::slice::from_raw_parts(reader_text_utf8(t, &mut len), len)).into_owned();
            reader_text_free(t);
            out.push(s.lines().map(norm).filter(|l| !l.is_empty()).collect());
        }
        Ok(out)
    }
}

/// The edited document's text, as the app's views read it.
fn shown(e: *const ReaderEdit) -> Result<Vec<Vec<String>>, Failure> {
    let mut d = ptr::null_mut();
    // SAFETY: a live session; the handle is closed once.
    unsafe {
        status("edit-document", reader_edit_document(e, &mut d))?;
        let t = text_of(d);
        reader_close(d);
        t
    }
}

fn open_file(path: &Path) -> Result<(*mut ReaderDocument, *mut ReaderEdit), Failure> {
    let (mut d, mut e) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: out-pointers of ours.
    unsafe {
        status("open", reader_open_path(c(path.to_str().unwrap()).as_ptr(), ptr::null(), 0, &mut d))?;
        if let Err(f) = status("edit-begin", reader_edit_begin(d, ptr::null(), 0, ptr::null(), ptr::null(), &mut e)) {
            reader_close(d);
            return Err(f);
        }
    }
    Ok((d, e))
}

fn edit_state(e: *const ReaderEdit) -> Result<ReaderEditState, Failure> {
    let mut st = ReaderEditState::default();
    // SAFETY: a live session.
    status("edit-state", unsafe { reader_edit_state(e, &mut st) })?;
    Ok(st)
}

/// What the lines should read as: blank ones left out, each as a reader compares it.
fn expected(pages: &[Vec<String>]) -> Vec<Vec<String>> {
    shaped(pages.iter().map(|p| p.iter().map(|l| norm(l)).filter(|l| !l.is_empty()).collect()).collect())
}

/// The paragraph's page as one line: where its lines break is the edit's to say.
fn shaped(mut pages: Vec<Vec<String>>) -> Vec<Vec<String>> {
    for p in pages.iter_mut().skip(LINES.len()) {
        *p = vec![p.join(" ")];
    }
    pages
}

type Blocks = (Vec<Vec<ReaderRect>>, Vec<(u32, String)>);

/// The editable blocks of two lines or more on page `page` (split by hand before the line whose
/// top-left is `split`, if given), each its lines' boxes; and every block's line count and why
/// it's edited a line at a time, if it is.
fn paragraphs(e: *const ReaderEdit, page: usize, split: Option<[f32; 2]>) -> Result<Blocks, Failure> {
    let mut b = ptr::null_mut();
    let manual: Vec<ReaderBlockManual> = split.iter().map(|p| ReaderBlockManual { kind: READER_BLOCK_SPLIT, x: p[0], y: p[1] }).collect();
    // SAFETY: a live session; `manual` holds its count; the list is read, then freed once.
    unsafe {
        status("text-blocks", reader_edit_text_blocks(e, page as u32, manual.as_ptr(), manual.len(), ptr::null(), &mut b))?;
        let (mut n, mut ln) = (0, 0);
        let items = std::slice::from_raw_parts(reader_text_blocks_items(b, &mut n), n).to_vec();
        let lines = std::slice::from_raw_parts(reader_text_blocks_lines(b, &mut ln), ln).to_vec();
        let mut sl = 0;
        let strings = std::slice::from_raw_parts(reader_text_blocks_strings(b, &mut sl), sl).to_vec();
        reader_text_blocks_free(b);
        let whys = items.iter().map(|i| (i.lines_count, String::from_utf8_lossy(&strings[i.why_offset as usize..(i.why_offset + i.why_len) as usize]).into_owned())).collect();
        Ok((items.iter().filter(|i| i.editable != 0 && i.lines_count > 1).map(|i| lines[i.lines_offset as usize..(i.lines_offset + i.lines_count) as usize].to_vec()).collect(), whys))
    }
}

/// `line` with each match of `query` (left to right, none overlapping) replaced, and how many.
fn replaced(line: &str, query: &str, with: &str, case: bool) -> (String, usize) {
    let fold = |c: char| if case { c } else { c.to_lowercase().next().unwrap_or(c) };
    let (l, q): (Vec<char>, Vec<char>) = (line.chars().collect(), query.chars().collect());
    let (mut out, mut n, mut i) = (String::new(), 0, 0);
    while i < l.len() {
        if i + q.len() <= l.len() && l[i..i + q.len()].iter().zip(&q).all(|(a, b)| fold(*a) == fold(*b)) {
            out.push_str(with);
            n += 1;
            i += q.len();
        } else {
            out.push(l[i]);
            i += 1;
        }
    }
    (out, n)
}

/// Lines an edit didn't change keep their runs exactly (text and box): pages 0 and 1 line by line
/// (each line saying something is one run), the paragraph's page whole unless the edit was to it
/// (set anew, it may break its lines anew; closing up moves the line below).
fn untouched(was: &[Vec<String>], now: &[Vec<String>], para: bool, before: &Runs, after: &Runs) -> Result<(), Failure> {
    for (p, (w, n)) in was.iter().zip(now).enumerate() {
        if p >= LINES.len() {
            if !para {
                expect_eq!("other-pages-untouched", &after[p], &before[p]);
            }
            continue;
        }
        let (mut i, mut j) = (0, 0);
        for (a, b) in w.iter().zip(n) {
            let (sa, sb) = (!norm(a).is_empty(), !norm(b).is_empty());
            if a == b
                && sa
                && let (Some(x), Some(y)) = (before[p].get(i), after[p].get(j))
            {
                expect_eq!("other-runs-untouched", (p, y), (p, x));
            }
            i += sa as usize;
            j += sb as usize;
        }
    }
    Ok(())
}

/// Whether paragraph `lines` of page `page` set to `text` fits where it is, judged from its preview
/// (as reader_paragraph_preview draws it) and the line below (`runs`' last): that line pushed down
/// when it's within a line and a half, else blank space down to it. None where it's too close to
/// tell. With it, whether the preview said it overflows.
fn fits(e: *const ReaderEdit, page: usize, lines: &[ReaderRect], text: &str, runs: &[(String, [f32; 4])]) -> Result<(Option<bool>, bool), Failure> {
    let mut p = ptr::null_mut();
    let mut info = ReaderParagraphInfo::default();
    let t = c(text);
    // SAFETY: a live session; `lines` holds its count; the paragraph is freed once.
    let low = unsafe {
        status("paragraph-open", reader_paragraph_open(e, page as u32, lines.as_ptr(), lines.len(), 0.0, &mut p))?;
        let r = reader_paragraph_preview(p, t.as_ptr(), &mut info);
        let mut n = 0;
        let carets = if r == ReaderStatus::Ok { std::slice::from_raw_parts(reader_paragraph_carets(p, &mut n), n).to_vec() } else { Vec::new() };
        reader_paragraph_free(p);
        status("paragraph-preview", r)?;
        carets.iter().map(|c| c.baseline).fold(f32::MIN, f32::max)
    };
    let below = runs.last().map_or(PAGE_H as f32, |r| r.1[1]);
    let bottom = lines.last().map_or(0.0, |l| l.y1);
    // A descender's depth under the last baseline.
    let new_bottom = low + 0.22 * 12.0;
    let fit = if below - bottom < 1.6 * LEADING - 1.0 || new_bottom < below - 1.0 {
        Some(true)
    } else if below - bottom > 1.6 * LEADING + 1.0 && new_bottom > below + 1.0 {
        Some(false)
    } else {
        None
    };
    Ok((fit, info.overflow != 0))
}

/// Block `lines`' text as an edit of it starts.
fn block_text(e: *const ReaderEdit, page: usize, lines: &[ReaderRect]) -> Result<String, Failure> {
    let mut p = ptr::null_mut();
    // SAFETY: a live session; `lines` holds its count; the paragraph is freed once.
    unsafe {
        status("paragraph-open", reader_paragraph_open(e, page as u32, lines.as_ptr(), lines.len(), 0.0, &mut p))?;
        let n = reader_paragraph_text(p, ptr::null_mut(), 0);
        let mut buf = vec![0u8; n];
        reader_paragraph_text(p, buf.as_mut_ptr(), n);
        reader_paragraph_free(p);
        Ok(String::from_utf8_lossy(&buf).into_owned())
    }
}

/// Whether the paragraph's last line (its runs above the line below it, a set paragraph's line
/// may be several) has ink under its box.
fn descends(runs: &[(String, [f32; 4])]) -> bool {
    let above = &runs[..runs.len().saturating_sub(1)];
    let low = above.iter().map(|r| r.1[1]).fold(f32::MIN, f32::max);
    above.iter().filter(|r| (r.1[1] - low).abs() < 0.5).any(|r| r.0.contains(['g', 'j', 'p', 'q', 'y', 'Q', ',', ';', '(', ')']))
}

/// After a save the session goes on from the saved file: nothing to undo or redo past it.
fn saved(app: &mut Session, s: &mut State) {
    s.undo.clear();
    s.redo.clear();
    s.offer = None;
    app.before.clear();
    app.after.clear();
}

pub struct TextTest;

impl Test for TextTest {
    type App = Session;
    type Action = Action;
    type Reply = Value;
    type State = State;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "page-text".into(),
            description: Some("Page text edits through the C interface: runs set, find and replace, undo/redo, saves reopened".into()),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            services: None,
            rounds: None,
        }
    }

    fn open(&self, ctx: &mut Ctx<State>) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "page-text")?;
        let file = dir.join("doc.pdf");
        common::ok("tmp", std::fs::write(&file, fixture()))?;
        let (doc, edit) = open_file(&file)?;
        let mut pages: Vec<Vec<String>> = LINES.iter().map(|p| p.iter().map(|l| l.3.to_string()).collect()).collect();
        pages.push(vec![PARA.join(" "), BELOW.into()]);
        ctx.state = State { pages, ..Default::default() };
        Ok(Session { doc, edit, dir, bug: ctx.bug.as_deref() == Some(BUG), before: vec![], after: vec![] })
    }

    fn choices(&self, _app: &Session, ctx: &Ctx<State>) -> Vec<Choice<Action>> {
        let s = &ctx.state;
        let mut c = Vec::new();
        for (p, lines) in s.pages.iter().enumerate().take(LINES.len()) {
            for (l, now) in lines.iter().enumerate() {
                // An emptied run is gone from the page: nothing left to tap.
                if norm(now).is_empty() {
                    continue;
                }
                // The line in Times without widths ends a trial on the known bug: tried now and then.
                let typed: &[&str] = if LINES[p][l].0 == "F3" { &TYPED[..1] } else { &TYPED };
                for t in typed {
                    c.push(Choice::exact(Action::SetText { page: p, line: l, text: (*t).into() }));
                }
            }
        }
        for q in QUERIES {
            for w in WITH.iter().filter(|w| **w != q) {
                c.push(Choice::exact(Action::Replace { query: q.into(), with: (*w).into(), case: true }));
                if q == "Cat" {
                    c.push(Choice::exact(Action::Replace { query: q.into(), with: (*w).into(), case: false }));
                }
            }
        }
        for t in PARAS {
            c.push(Choice::exact(Action::SetParagraph { text: t.into() }).weight(3));
        }
        if s.offer.is_some() {
            c.push(Choice::exact(Action::CloseUp).weight(20));
        }
        if !s.undo.is_empty() {
            c.push(Choice::exact(Action::Undo).weight(25));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(15));
        }
        c.push(Choice::exact(Action::SaveAs { reopen: false }).weight(8));
        c.push(Choice::exact(Action::SaveAs { reopen: true }).weight(8));
        c.push(Choice::exact(Action::Save).weight(6));
        c
    }

    fn act(&self, app: &mut Session, action: Action, ctx: &mut Ctx<State>) -> Result<Value, Failure> {
        let s = &mut ctx.state;
        let pages = s.pages.len();
        let prev = s.pages.clone();
        let runs = runs_of(app.edit, pages)?;
        let mut st = ReaderEditState::default();
        let offer = s.offer.take();
        let para = matches!(action, Action::SetParagraph { .. } | Action::CloseUp) || matches!(&action, Action::Replace { query, with, case } if replaced(&s.pages[LINES.len()][0], query, with, *case).1 > 0);
        let reply = match action {
            Action::SetParagraph { text } => {
                let page = LINES.len();
                let (mut found, mut whys) = paragraphs(app.edit, page, None)?;
                // Grown into the space above the line below, the paragraph reads as one block with
                // it: split by hand, as a person would.
                if found.is_empty() && runs[page].len() > 2 {
                    let r = runs[page].last().unwrap().1;
                    (found, whys) = paragraphs(app.edit, page, Some([r[0], r[1]]))?;
                }
                let Some(lines) = found.first() else {
                    // Down to a line (a replace emptied words), it's no paragraph: edited as a run.
                    if runs[page].len() > 2 {
                        return Err(Failure::assert("paragraph-found", format!("no paragraph on page {page}: {whys:?} {:?}", runs[page])));
                    }
                    return Ok(json!("one line"));
                };
                // Reading mode may tell the paragraph as two blocks: the edit sets the first one's.
                let from = norm(&block_text(app.edit, page, lines)?);
                let whole = norm(&s.pages[page][0]);
                let Some(at) = whole.find(&from) else {
                    return Err(Failure::assert("paragraph-text-as-shown", format!("block {from:?} isn't in {whole:?}")));
                };
                let whole_now = format!("{}{}{}", &whole[..at], text, &whole[at + from.len()..]);
                let (fit, overflow) = fits(app.edit, page, lines, &text, &runs[page])?;
                let t = c(&text);
                let mut close = ReaderCloseUp::default();
                // SAFETY: a live session; `lines` holds its count; out-records of ours.
                let r = unsafe { reader_edit_set_paragraph(app.edit, page as u32, lines.as_ptr(), lines.len(), t.as_ptr(), READER_GROW_PUSH, 0.0, &mut close, &mut st) };
                let why = last_error();
                if r != ReaderStatus::Ok && why.contains("doesn't fit") {
                    if fit == Some(true) {
                        if descends(&runs[page]) {
                            return Err(Failure::known_bug(DESCENDER_BUG));
                        }
                        return Err(Failure::assert("paragraph-refused-with-room", format!("{why} (the preview's overflow {overflow})")));
                    }
                    // Too long for where it is: refused, nothing changed.
                    return Ok(json!({ "refused": why, "overflow": overflow }));
                }
                status("set-paragraph", r)?;
                s.pages[page][0] = whole_now;
                s.offer = (close.offered != 0).then_some(close.by);
                json!({ "lines": lines.len(), "close_up": s.offer })
            }
            Action::CloseUp => {
                let by = offer.unwrap();
                // SAFETY: a live session.
                status("close-up", unsafe { reader_edit_close_up(app.edit, &mut st) })?;
                // The line below comes up by what was offered, and only it moves.
                let page = LINES.len();
                let now = runs_of(app.edit, pages)?;
                let (was, is) = (runs[page].last().unwrap(), now[page].last().unwrap());
                expect_eq!("close-up-keeps-the-line-below", &is.0, &was.0);
                if ((was.1[1] - is.1[1]) - by).abs() > 0.05 {
                    return Err(Failure::assert("close-up-moves-it-as-offered", format!("offered {by}, it went from {:?} to {:?}", was.1, is.1)));
                }
                json!({ "by": by })
            }
            Action::SetText { page, line, text } => {
                let index = run_on(app.edit, page, line)?.ok_or_else(|| Failure::assert("run-on-its-line", format!("page {page} line {line}: no run there")))?;
                let typed = if app.bug && text.chars().count() > 3 { text[..text.char_indices().last().unwrap().0].to_string() } else { text.clone() };
                let t = c(&typed);
                let mut set = ReaderTextSetting::default();
                // SAFETY: a live session; out-records of ours.
                unsafe {
                    status("check-text", reader_edit_check_text(app.edit, page as u32, index, t.as_ptr(), &mut set))?;
                    expect_eq!("check-refuses-nothing", set.refused, 0);
                    let r = reader_edit_set_text(app.edit, page as u32, index, t.as_ptr(), &mut set, &mut st);
                    if r != ReaderStatus::Ok && LINES[page][line].0 == "F3" && last_error().contains("encoding the editor can't read") {
                        return Err(Failure::known_bug(TIMES_BUG));
                    }
                    status("set-text", r)?;
                }
                s.pages[page][line] = text;
                json!({ "run": index, "substituted": set.substituted })
            }
            Action::Replace { query, with, case } => {
                let mut want = 0;
                let mut next = s.pages.clone();
                for l in next.iter_mut().flatten() {
                    let (t, n) = replaced(l, &query, &with, case);
                    *l = t;
                    want += n;
                }
                // Where the known case bug would show: a capital in the query, a page without any
                // that has the query in another case.
                let lax = case
                    && query.chars().any(char::is_uppercase)
                    && s.pages.iter().any(|p| !p.iter().flat_map(|l| l.chars()).any(char::is_uppercase) && p.iter().any(|l| replaced(l, &query, &with, false).1 > 0));
                // The paragraph's matches are one edit: whether it fits as replaced, judged first.
                let pp = LINES.len();
                let (in_para, para_now) = { let (t, k) = replaced(&s.pages[pp][0], &query, &with, case); (k, t) };
                let fit = match paragraphs(app.edit, pp, None)?.0.first() {
                    Some(lines) if in_para > 0 => fits(app.edit, pp, lines, &para_now, &runs[pp])?.0,
                    _ => None,
                };
                let (mut n, mut refused) = (0u32, 0usize);
                let mut why = [ReaderRefusal::default(); 8];
                let flags = if case { READER_SEARCH_CASE_SENSITIVE } else { 0 };
                let (q, w) = (c(&query), c(&with));
                // SAFETY: a live session; out-records of ours, `why` holding 8.
                let r = unsafe { reader_edit_replace(app.edit, q.as_ptr(), flags, -1, 0, 0, w.as_ptr(), &mut n, why.as_mut_ptr(), why.len(), &mut refused, &mut st) };
                if want == 0 {
                    // Nothing changed, so no undo step either.
                    let kinds: Vec<_> = why.iter().take(refused.min(8)).map(|r| (r.page, r.start, r.end, r.kind)).collect();
                    if r != ReaderStatus::InvalidArgument {
                        if lax {
                            return Err(Failure::known_bug(CASE_BUG));
                        }
                        return Err(Failure::assert("replace-without-a-match-refused", format!("{r:?}: replaced {n}, refused {kinds:?}; the text now {:?}", shown(app.edit)?)));
                    }
                    return Ok(json!({ "matches": 0 }));
                }
                status("replace", r)?;
                let on_f3 = LINES.iter().zip(&s.pages).any(|(l, p)| l.iter().zip(p).any(|(l, t)| l.0 == "F3" && replaced(t, &query, &with, case).1 > 0));
                if refused > 0 && on_f3 && why.iter().take(refused.min(8)).all(|r| r.kind == READER_REFUSED_TEXT) {
                    return Err(Failure::known_bug(TIMES_BUG));
                }
                let mut kinds: Vec<_> = why.iter().take(refused.min(8)).map(|r| (r.page, r.start, r.end, r.kind)).collect();
                // Refused for room (the paragraph's every match), where it's too long to fit.
                if refused == in_para && kinds.iter().all(|k| k.0 as usize == pp && k.3 == READER_REFUSED_OTHER) && in_para > 0 {
                    if fit == Some(true) {
                        if descends(&runs[pp]) {
                            return Err(Failure::known_bug(DESCENDER_BUG));
                        }
                        return Err(Failure::assert("replace-refused-with-room", format!("{kinds:?}")));
                    }
                    next[pp][0] = s.pages[pp][0].clone();
                    want -= in_para;
                    kinds.clear();
                }
                expect_eq!("replace-refuses-nothing", kinds, Vec::<(u32, u32, u32, u32)>::new());
                if lax && n as usize != want {
                    return Err(Failure::known_bug(CASE_BUG));
                }
                expect_eq!("replace-count", n as usize, want);
                s.pages = next;
                json!({ "replaced": n })
            }
            Action::Undo => {
                // SAFETY: a live session.
                status("undo", unsafe { reader_edit_undo(app.edit, &mut st) })?;
                let back = s.undo.pop().unwrap();
                s.redo.push(std::mem::replace(&mut s.pages, back));
                let was = app.before.pop().unwrap();
                expect_eq!("undo-restores-runs-exactly", runs_of(app.edit, pages)?, was);
                app.after.push(runs);
                return Ok(json!("undone"));
            }
            Action::Redo => {
                // SAFETY: a live session.
                status("redo", unsafe { reader_edit_redo(app.edit, &mut st) })?;
                let next = s.redo.pop().unwrap();
                s.undo.push(std::mem::replace(&mut s.pages, next));
                let was = app.after.pop().unwrap();
                expect_eq!("redo-restores-runs-exactly", runs_of(app.edit, pages)?, was);
                app.before.push(runs);
                return Ok(json!("redone"));
            }
            Action::SaveAs { reopen } => {
                let out = app.dir.join(format!("copy-{}.pdf", ctx.step));
                let path = c(out.to_str().unwrap());
                let mut rep = ReaderSaveReport::default();
                // SAFETY: a live session; out-records of ours.
                status("save-as", unsafe { reader_edit_save_as(app.edit, path.as_ptr(), -1, ptr::null(), &mut rep, &mut st) })?;
                let mut d = ptr::null_mut();
                // SAFETY: a document of ours, closed once.
                let read = unsafe {
                    status("open-saved", reader_open_path(path.as_ptr(), ptr::null(), 0, &mut d))?;
                    let t = text_of(d);
                    reader_close(d);
                    t?
                };
                expect_eq!("saved-copy-reads-back", shaped(read), expected(&s.pages));
                if reopen {
                    let (doc, edit) = open_file(&out)?;
                    // SAFETY: ours, ended and closed once.
                    unsafe {
                        reader_edit_end(app.edit);
                        reader_close(app.doc);
                    }
                    (app.doc, app.edit) = (doc, edit);
                }
                saved(app, s);
                return Ok(json!({ "incremental": rep.incremental, "kept_text": rep.kept_text, "reopened": reopen }));
            }
            Action::Save => {
                let mut rep = ReaderSaveReport::default();
                // SAFETY: a live session opened from a path.
                status("save", unsafe { reader_edit_save(app.edit, -1, &mut rep, &mut st) })?;
                saved(app, s);
                return Ok(json!({ "incremental": rep.incremental, "kept_text": rep.kept_text }));
            }
        };
        untouched(&prev, &s.pages, para, &runs, &runs_of(app.edit, pages)?)?;
        s.undo.push(prev);
        s.redo.clear();
        app.before.push(runs);
        app.after.clear();
        Ok(reply)
    }

    fn check(&self, app: &Session, ctx: &Ctx<State>) -> Result<(), Failure> {
        let s = &ctx.state;
        let want = expected(&s.pages);
        let runs = runs_of(app.edit, s.pages.len())?.into_iter().map(|p| p.into_iter().map(|r| norm(&r.0)).filter(|t| !t.is_empty()).collect()).collect();
        expect_eq!("runs-read-as-typed", shaped(runs), want);
        expect_eq!("document-text", shaped(shown(app.edit)?), want);
        let st = edit_state(app.edit)?;
        expect_eq!("page-count", st.page_count as usize, s.pages.len());
        expect_eq!("can-undo", st.can_undo != 0, !s.undo.is_empty());
        expect_eq!("can-redo", st.can_redo != 0, !s.redo.is_empty());
        Ok(())
    }

    fn observe(&self, app: &Session) -> Value {
        json!({ "text": shown(app.edit).ok(), "state": edit_state(app.edit).ok().map(|s| json!({ "can_undo": s.can_undo, "can_redo": s.can_redo, "unsaved": s.unsaved })) })
    }

    fn close(&self, app: Session) {
        // SAFETY: ours, ended and closed once.
        unsafe {
            reader_edit_end(app.edit);
            reader_close(app.doc);
        }
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(TextTest)]
}
