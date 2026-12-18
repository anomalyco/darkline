//! Editing page text through the C interface the phones use: a run set to new text, find and
//! replace over the document, undo and redo, saves read back and the saved file opened again.
//! The test keeps what each line of each page should say and checks the edited document's runs
//! and its text (as reader-core reads it) against that after every step.

use crate::common;
use reader::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

/// Planted in this host, not in the core: a run is set to its text without the last character.
const BUG: &str = "set-text-drops-last-char";
const HOST: &str = "session";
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

/// What a run may be set to: WinAnsi text the standard fonts have, escapes a string needs,
/// mixed Latin + Cyrillic (layout-switcher replacement), pure Cyrillic, and emptied.
const TYPED: [&str; 10] = [
    "the dog",
    "cat",
    "",
    "Caf\u{e9} cr\u{e8}me",
    "(a) b\\c",
    "x  y",
    "THE CAT SAT ON IT",
    "mat cat",
    "the \u{0448}\u{0442}\u{0432}\u{044b} \u{0444}\u{0442}\u{043d} sat",
    "\u{041f}\u{0440}\u{0438}\u{0432}\u{0435}\u{0442} \u{043c}\u{0438}\u{0440}",
];
/// The third page: a paragraph in Helvetica 12 (baselines 14 apart from 700 down, ragged right)
/// and a line in Times close below it, which a paragraph growing pushes down and closing up pulls
/// up (once a shorter paragraph leaves it more than a line and a half away, it stays put).
const PARA: [&str; 4] = ["When the cat sat on the mat, the dog", "lay by the door and watched the rain", "fall on the garden all day long until", "night came."];
const BELOW: &str = "Signed below";
/// What the paragraph may be set to: shorter (closing up offered), longer, long enough to push
/// the line below down, and with what a string escapes.
const PARAS: [&str; 5] = [
    "When the cat sat on the mat, the dog sat at the door.",
    "When the cat sat on the mat, the dog lay by the door and watched the rain fall on the garden all day long until night came. Then the cat went in and the dog followed it.",
    "When the cat sat on the mat, the dog lay by the door and watched the rain fall on the garden all day long until night came. Then the cat went in and the dog followed it, and the house was quiet again until the morning, when the rain stopped and the sun came out over the wet garden.",
    "Caf\u{e9} (open) all day: the cat \\ the dog sat on the mat by the door, waiting for the rain to end.",
    "When the cat sat on the mat, the dog\nlay by the door and watched the rain\nfall on the garden all day long until\nnight came.",
];
const LEADING: f32 = 14.0;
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
    /// The runs as they were before each step undo can take back, and after each redo can.
    pub before: Vec<Runs>,
    pub after: Vec<Runs>,
    /// The step under way.
    pub step: Step,
}

/// What a step began from: the lines and the runs, whether it edits the paragraph, the close-up
/// it takes; for a replace, the lines as replaced, the matches, those in the paragraph.
#[derive(Default, Serialize)]
pub struct Step {
    pub prev: Vec<Vec<String>>,
    pub runs: Runs,
    pub para: bool,
    pub by: Option<f32>,
    pub next: Vec<Vec<String>>,
    pub want: usize,
    pub in_para: usize,
}

/// Each page's runs as the session lists them: text and box, exactly.
type Runs = Vec<Vec<(String, [f32; 4])>>;

pub struct Session {
    doc: *mut ReaderDocument,
    edit: *mut ReaderEdit,
    dir: PathBuf,
    /// The file the session's in-place saves write: moved to a copy once Save As makes one.
    path: PathBuf,
    bug: bool,
    /// Calls so far, naming the copies saved.
    calls: usize,
}

// SAFETY: the handles are this trial's alone, used from one thread at a time; the interface
// locks a session for each call, as the phones call it from any thread.
unsafe impl Send for Session {}

fn c(s: &str) -> Result<CString, Failure> {
    CString::new(s).map_err(|e| Failure::assert("cstring", e.to_string()))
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

/// Each page's text of the document at `path`, as a reader opens it.
fn read_path(path: &Path) -> Result<Vec<Vec<String>>, Failure> {
    let shown = path.to_str().ok_or_else(|| Failure::assert("path", format!("{} isn't UTF-8", path.display())))?;
    let p = c(shown)?;
    let mut d = ptr::null_mut();
    // SAFETY: a document of ours, closed once.
    unsafe {
        status("open-saved", reader_open_path(p.as_ptr(), ptr::null(), 0, &mut d))?;
        let t = text_of(d);
        reader_close(d);
        t
    }
}

fn open_file(path: &Path) -> Result<(*mut ReaderDocument, *mut ReaderEdit), Failure> {
    let shown = path.to_str().ok_or_else(|| Failure::assert("path", format!("{} isn't UTF-8", path.display())))?;
    let p = c(shown)?;
    let (mut d, mut e) = (ptr::null_mut(), ptr::null_mut());
    // SAFETY: out-pointers of ours.
    unsafe {
        status("open", reader_open_path(p.as_ptr(), ptr::null(), 0, &mut d))?;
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
    shaped(pages.iter().map(|p| p.iter().flat_map(|l| l.split('\n')).map(norm).filter(|l| !l.is_empty()).collect()).collect(), pages)
}

/// The paragraph's page as one line (and any bottom line split with Return as one joined block):
/// where their lines break is the edit's to say; every unsplit line stays strictly one run.
fn shaped(mut pages: Vec<Vec<String>>, state_pages: &[Vec<String>]) -> Vec<Vec<String>> {
    for (pi, p) in pages.iter_mut().enumerate() {
        if pi >= LINES.len() {
            *p = vec![p.join(" ")];
        } else if state_pages[pi].last().is_some_and(|l| l.contains('\n')) && p.len() >= 2 {
            let tail = p.split_off(p.len() - 2).join(" ");
            p.push(tail);
        }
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
            let ca = a.split('\n').filter(|l| !norm(l).is_empty()).count();
            let cb = b.split('\n').filter(|l| !norm(l).is_empty()).count();
            if a == b {
                for k in 0..ca {
                    if let (Some(x), Some(y)) = (before[p].get(i + k), after[p].get(j + k)) {
                        expect_eq!("other-runs-untouched", (p, y), (p, x));
                    }
                }
            }
            i += ca;
            j += cb;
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
    let t = c(text)?;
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
    // The paragraph's lines under the block (reading mode told it as two) move down with it.
    let rest = runs[..runs.len().saturating_sub(1)].iter().filter(|r| r.1[1] >= bottom - 0.5).map(|r| r.1[3]).fold(bottom, f32::max);
    // A descender's depth under the last baseline.
    let new_bottom = low + 0.22 * 12.0 + rest - bottom;
    let fit = if below - rest < 1.6 * LEADING - 1.0 || new_bottom < below - 1.0 {
        Some(true)
    } else if below - rest > 1.6 * LEADING + 1.0 && new_bottom > below + 1.0 {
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

/// What the app is asked: as the actions, the replace with what the paragraph would read as
/// replaced (so a preview can tell whether it fits).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Call {
    SetText { page: usize, line: usize, text: String },
    Replace { query: String, with: String, case: bool, para_now: Option<String> },
    Undo,
    Redo,
    SaveAs { reopen: bool },
    Save,
    SetParagraph { text: String },
    CloseUp,
}

/// A paragraph edit: down to a line (no paragraph to edit), none found (each block's lines and why),
/// or the block's text as the edit started, whether its preview said it fits (none: too close to
/// tell) and overflows, and then the close-up offered, or the refusal.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Para {
    OneLine,
    NotFound(String),
    Set { from: String, fit: Option<bool>, overflow: bool, offer: Option<f32> },
    Refused { from: String, fit: Option<bool>, overflow: bool, why: String },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Done,
    /// The run on the line (none found: nothing set), and what checking the text refused.
    SetText { run: Option<u32>, refused: u32 },
    Paragraph(Para),
    /// The replace's status (and its message), how many it replaced, what it refused (eight at
    /// most, and how many), and whether the paragraph would fit replaced.
    Replaced { status: String, why: String, n: u32, kinds: Vec<(u32, u32, u32, u32)>, refused: usize, fit: Option<bool> },
    /// The saved copy's text as reader-core reads it.
    Saved(Vec<Vec<String>>),
}

/// The session as the app shows it: each page's runs (text and box), the edited document's text,
/// its state.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    pub runs: Runs,
    pub text: Vec<Vec<String>>,
    pub pages: usize,
    pub can_undo: bool,
    pub can_redo: bool,
}

fn set_paragraph(app: &mut Session, text: &str, runs: &Runs) -> Result<Para, Failure> {
    let page = LINES.len();
    let (mut found, mut whys) = paragraphs(app.edit, page, None)?;
    // Grown into the space above the line below, the paragraph reads as one block with it: split
    // by hand, as a person would.
    if found.is_empty() && runs[page].len() > 2 {
        let r = runs[page].last().unwrap().1;
        (found, whys) = paragraphs(app.edit, page, Some([r[0], r[1]]))?;
    }
    let Some(lines) = found.first() else {
        // Down to a line (a replace emptied words), or broken by hand after an explicit Return:
        // no longer a flowing paragraph (edited a line at a time).
        let hand_broken = whys.iter().any(|(_, w)| w.contains("broken by hand"));
        return Ok(if runs[page].len() > 2 && !hand_broken { Para::NotFound(format!("{whys:?} {:?}", runs[page])) } else { Para::OneLine });
    };
    // Reading mode may tell the paragraph as two blocks: the edit sets the first one's.
    let from = norm(&block_text(app.edit, page, lines)?);
    let (fit, overflow) = fits(app.edit, page, lines, text, &runs[page])?;
    let t = c(text)?;
    let (mut close, mut st) = (ReaderCloseUp::default(), ReaderEditState::default());
    // SAFETY: a live session; `lines` holds its count; out-records of ours.
    let r = unsafe { reader_edit_set_paragraph(app.edit, page as u32, lines.as_ptr(), lines.len(), t.as_ptr(), READER_GROW_PUSH, 0.0, &mut close, &mut st) };
    let why = last_error();
    if r != ReaderStatus::Ok && why.contains("doesn't fit") {
        return Ok(Para::Refused { from, fit, overflow, why });
    }
    status("set-paragraph", r)?;
    Ok(Para::Set { from, fit, overflow, offer: (close.offered != 0).then_some(close.by) })
}

pub struct SessionHost;

impl Host for SessionHost {
    type App = Session;
    type Action = Call;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "page-text")?;
        let file = dir.join("doc.pdf");
        common::ok("tmp", std::fs::write(&file, fixture()))?;
        let (doc, edit) = open_file(&file)?;
        Ok(Session { doc, edit, dir, path: file, bug: ctx.bug.as_deref() == Some(BUG), calls: 0 })
    }

    fn act(&self, app: &mut Session, call: Call, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.calls += 1;
        let pages = LINES.len() + 1;
        let mut st = ReaderEditState::default();
        Ok(match call {
            Call::SetParagraph { text } => {
                let runs = runs_of(app.edit, pages)?;
                Reply::Paragraph(set_paragraph(app, &text, &runs)?)
            }
            Call::CloseUp => {
                // SAFETY: a live session.
                status("close-up", unsafe { reader_edit_close_up(app.edit, &mut st) })?;
                Reply::Done
            }
            Call::SetText { page, line, text } => {
                let Some(index) = run_on(app.edit, page, line)? else { return Ok(Reply::SetText { run: None, refused: 0 }) };
                let typed = if app.bug && text.chars().count() > 3 { text[..text.char_indices().last().unwrap().0].to_string() } else { text.clone() };
                let t = c(&typed)?;
                let mut set = ReaderTextSetting::default();
                // SAFETY: a live session; out-records of ours.
                unsafe {
                    status("check-text", reader_edit_check_text(app.edit, page as u32, index, t.as_ptr(), &mut set))?;
                    if set.refused == 0 {
                        status("set-text", reader_edit_set_text(app.edit, page as u32, index, t.as_ptr(), &mut set, &mut st))?;
                    }
                }
                Reply::SetText { run: Some(index), refused: set.refused }
            }
            Call::Replace { query, with, case, para_now } => {
                // The paragraph's matches are one edit: whether it fits as replaced, judged first.
                let pp = LINES.len();
                let runs = runs_of(app.edit, pages)?;
                let fit = match (paragraphs(app.edit, pp, None)?.0.first(), &para_now) {
                    (Some(lines), Some(now)) => fits(app.edit, pp, lines, now, &runs[pp])?.0,
                    _ => None,
                };
                let (mut n, mut refused) = (0u32, 0usize);
                let mut why = [ReaderRefusal::default(); 8];
                let flags = if case { READER_SEARCH_CASE_SENSITIVE } else { 0 };
                let (q, w) = (c(&query)?, c(&with)?);
                // SAFETY: a live session; out-records of ours, `why` holding 8.
                let r = unsafe { reader_edit_replace(app.edit, q.as_ptr(), flags, -1, 0, 0, w.as_ptr(), &mut n, why.as_mut_ptr(), why.len(), &mut refused, &mut st) };
                let kinds = why.iter().take(refused.min(8)).map(|r| (r.page, r.start, r.end, r.kind)).collect();
                Reply::Replaced { status: format!("{r:?}"), why: last_error(), n, kinds, refused, fit }
            }
            Call::Undo => {
                // SAFETY: a live session.
                status("undo", unsafe { reader_edit_undo(app.edit, &mut st) })?;
                Reply::Done
            }
            Call::Redo => {
                // SAFETY: a live session.
                status("redo", unsafe { reader_edit_redo(app.edit, &mut st) })?;
                Reply::Done
            }
            Call::SaveAs { reopen } => {
                let out = app.dir.join(format!("copy-{}.pdf", app.calls));
                let shown = out.to_str().ok_or_else(|| Failure::assert("path", format!("{} isn't UTF-8", out.display())))?;
                let path = c(shown)?;
                let mut rep = ReaderSaveReport::default();
                // SAFETY: a live session; out-records of ours.
                status("save-as", unsafe { reader_edit_save_as(app.edit, path.as_ptr(), -1, ptr::null(), &mut rep, &mut st) })?;
                let read = read_path(&out)?;
                // Save As rebases the session on the copy: an in-place save now writes there.
                app.path = out.clone();
                if reopen {
                    let (doc, edit) = open_file(&out)?;
                    // SAFETY: ours, ended and closed once.
                    unsafe {
                        reader_edit_end(app.edit);
                        reader_close(app.doc);
                    }
                    (app.doc, app.edit) = (doc, edit);
                }
                Reply::Saved(read)
            }
            Call::Save => {
                let mut rep = ReaderSaveReport::default();
                // SAFETY: a live session opened from a path.
                status("save", unsafe { reader_edit_save(app.edit, -1, &mut rep, &mut st) })?;
                // Read the file it wrote in place, as a reader would.
                Reply::Saved(read_path(&app.path)?)
            }
        })
    }

    fn observe(&self, app: &Session, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| {
            let st = edit_state(app.edit)?;
            Ok(Shown { runs: runs_of(app.edit, st.page_count as usize)?, text: shown(app.edit)?, pages: st.page_count as usize, can_undo: st.can_undo != 0, can_redo: st.can_redo != 0 })
        })();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, app: Session, _ctx: &HostCtx) {
        // SAFETY: ours, ended and closed once.
        unsafe {
            reader_edit_end(app.edit);
            reader_close(app.doc);
        }
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

fn shown_of(w: &World<'_, State>) -> Result<Shown, Failure> {
    let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
    shown.map_err(|e| Failure::assert("read-session", e))
}

/// After a save the session goes on from the saved file: nothing to undo or redo past it.
fn saved(s: &mut State) {
    s.undo.clear();
    s.redo.clear();
    s.offer = None;
    s.before.clear();
    s.after.clear();
}

pub struct TextTest;

impl Test for TextTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "page-text".into(),
            description: Some("Page text edits through the C interface: runs set, find and replace, undo/redo, saves reopened".into()),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SessionHost)
    }

    fn state(&self) -> State {
        let mut pages: Vec<Vec<String>> = LINES.iter().map(|p| p.iter().map(|l| l.3.to_string()).collect()).collect();
        pages.push(vec![PARA.join(" "), BELOW.into()]);
        State { pages, ..Default::default() }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let mut c = Vec::new();
        for (p, lines) in s.pages.iter().enumerate().take(LINES.len()) {
            for (l, now) in lines.iter().enumerate() {
                // An emptied run is gone from the page; a line already split with Return becomes a
                // two-line block whose line break Replace may reflow (Undo restores the single line).
                if norm(now).is_empty() || now.contains('\n') {
                    continue;
                }
                for t in TYPED {
                    c.push(Choice::exact(Action::SetText { page: p, line: l, text: (*t).into() }));
                }
                // On the bottom line (plenty of blank space below), also test Enter creating a new line.
                if l + 1 == lines.len() {
                    c.push(Choice::exact(Action::SetText { page: p, line: l, text: "first line\nsecond line".into() }));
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

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        // The runs as the step began, as the snapshot at quiet shows them.
        let runs = shown_of(w)?.runs;
        let s = &mut *w.state;
        let by = s.offer.take();
        let pp = LINES.len();
        let para = matches!(action, Action::SetParagraph { .. } | Action::CloseUp) || matches!(&action, Action::Replace { query, with, case } if replaced(&s.pages[pp][0], query, with, *case).1 > 0);
        s.step = Step { prev: s.pages.clone(), runs, para, by, ..Step::default() };
        let call = match action {
            Action::SetText { page, line, text } => Call::SetText { page, line, text },
            Action::Replace { query, with, case } => {
                let mut next = s.pages.clone();
                for l in next.iter_mut().flatten() {
                    let (t, n) = replaced(l, &query, &with, case);
                    *l = t;
                    s.step.want += n;
                }
                let (para_now, in_para) = replaced(&s.pages[pp][0], &query, &with, case);
                (s.step.next, s.step.in_para) = (next, in_para);
                Call::Replace { query, with, case, para_now: (in_para > 0).then_some(para_now) }
            }
            Action::Undo => {
                let back = s.undo.pop().unwrap_or_default();
                s.redo.push(std::mem::replace(&mut s.pages, back));
                Call::Undo
            }
            Action::Redo => {
                let next = s.redo.pop().unwrap_or_default();
                s.undo.push(std::mem::replace(&mut s.pages, next));
                Call::Redo
            }
            Action::SaveAs { reopen } => Call::SaveAs { reopen },
            Action::Save => Call::Save,
            Action::SetParagraph { text } => Call::SetParagraph { text },
            Action::CloseUp => Call::CloseUp,
        };
        w.send(HOST, call);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let call: Call = sent.decode()?;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let now = shown_of(w)?;
        let s = &mut *w.state;
        let pp = LINES.len();
        let step = std::mem::take(&mut s.step);
        match (call, reply) {
            (Call::SetText { page, line, text }, Reply::SetText { run, refused }) => {
                if run.is_none() {
                    return Err(Failure::assert("run-on-its-line", format!("page {page} line {line}: no run there")));
                }
                expect_eq!("check-refuses-nothing", refused, 0);
                s.pages[page][line] = match s.pages[page][line].split_once('\n') {
                    Some((_, rest)) if !text.contains('\n') => format!("{text}\n{rest}"),
                    _ => text,
                };
            }
            (Call::Replace { .. }, Reply::Replaced { status, why, n, mut kinds, refused, fit }) => {
                let (mut next, mut want) = (step.next.clone(), step.want);
                if want == 0 {
                    // Nothing changed, so no undo step either.
                    if status != format!("{:?}", ReaderStatus::InvalidArgument) {
                        return Err(Failure::assert("replace-without-a-match-refused", format!("{status}: replaced {n}, refused {kinds:?}; the text now {:?}", now.text)));
                    }
                    return Ok(());
                }
                if status != format!("{:?}", ReaderStatus::Ok) {
                    return Err(Failure::assert("replace", format!("{status}: {why}")));
                }
                // Refused for room (the paragraph's every match), where it's too long to fit.
                if refused == step.in_para && kinds.iter().all(|k| k.0 as usize == pp && k.3 == READER_REFUSED_OTHER) && step.in_para > 0 {
                    if fit == Some(true) {
                        return Err(Failure::assert("replace-refused-with-room", format!("{kinds:?}")));
                    }
                    next[pp][0] = step.prev[pp][0].clone();
                    want -= step.in_para;
                    kinds.clear();
                }
                expect_eq!("replace-refuses-nothing", kinds, Vec::<(u32, u32, u32, u32)>::new());
                expect_eq!("replace-count", n as usize, want);
                s.pages = next;
            }
            (Call::SetParagraph { text }, Reply::Paragraph(p)) => {
                let (from, fit, overflow, offer, refused) = match p {
                    Para::OneLine => return Ok(()),
                    Para::NotFound(whys) => return Err(Failure::assert("paragraph-found", format!("no paragraph on page {pp}: {whys}"))),
                    Para::Set { from, fit, overflow, offer } => (from, fit, overflow, offer, None),
                    Para::Refused { from, fit, overflow, why } => (from, fit, overflow, None, Some(why)),
                };
                let whole = norm(&step.prev[pp][0]);
                let Some(at) = whole.find(&from) else {
                    return Err(Failure::assert("paragraph-text-as-shown", format!("block {from:?} isn't in {whole:?}")));
                };
                if let Some(why) = refused {
                    if fit == Some(true) {
                        return Err(Failure::assert("paragraph-refused-with-room", format!("{why} (the preview's overflow {overflow})")));
                    }
                    // Too long for where it is: refused, nothing changed.
                    return Ok(());
                }
                s.pages[pp][0] = format!("{}{}{}", &whole[..at], text, &whole[at + from.len()..]);
                s.offer = offer;
            }
            (Call::CloseUp, Reply::Done) => {
                // The line below comes up by what was offered, and only it moves.
                let by = step.by.unwrap_or_default();
                let (was, is) = (step.runs[pp].last().cloned().unwrap_or_default(), now.runs[pp].last().cloned().unwrap_or_default());
                expect_eq!("close-up-keeps-the-line-below", &is.0, &was.0);
                if ((was.1[1] - is.1[1]) - by).abs() > 0.05 {
                    return Err(Failure::assert("close-up-moves-it-as-offered", format!("offered {by}, it went from {:?} to {:?}", was.1, is.1)));
                }
            }
            (Call::Undo, _) => {
                let was = s.before.pop().unwrap_or_default();
                expect_eq!("undo-restores-runs-exactly", now.runs, was);
                s.after.push(step.runs);
                return Ok(());
            }
            (Call::Redo, _) => {
                let was = s.after.pop().unwrap_or_default();
                expect_eq!("redo-restores-runs-exactly", now.runs, was);
                s.before.push(step.runs);
                return Ok(());
            }
            (Call::SaveAs { .. }, Reply::Saved(read)) => {
                expect_eq!("saved-copy-reads-back", shaped(read, &s.pages), expected(&s.pages));
                saved(s);
                return Ok(());
            }
            (Call::Save, Reply::Saved(read)) => {
                expect_eq!("saved-in-place-reads-back", shaped(read, &s.pages), expected(&s.pages));
                saved(s);
                return Ok(());
            }
            (call, reply) => return Err(Failure::assert("reply", format!("{reply:?} to {call:?}"))),
        }
        untouched(&step.prev, &s.pages, step.para, &step.runs, &now.runs)?;
        s.undo.push(step.prev);
        s.redo.clear();
        s.before.push(step.runs);
        s.after.clear();
        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let now = shown_of(w)?;
        let want = expected(&s.pages);
        let runs: Vec<Vec<String>> = now.runs.into_iter().map(|p| p.into_iter().map(|r| norm(&r.0)).filter(|t| !t.is_empty()).collect()).collect();
        // Verify that every unsplit line stays strictly one run and every split bottom line has 2 runs.
        for pi in 0..LINES.len() {
            let want_runs: usize = s.pages[pi].iter().map(|l| l.split('\n').filter(|x| !norm(x).is_empty()).count()).sum();
            expect_eq!("run-count-matches-lines", runs[pi].len(), want_runs);
        }
        expect_eq!("runs-read-as-typed", shaped(runs, &s.pages), want);
        expect_eq!("document-text", shaped(now.text, &s.pages), want);
        expect_eq!("page-count", now.pages, s.pages.len());
        expect_eq!("can-undo", now.can_undo, !s.undo.is_empty());
        expect_eq!("can-redo", now.can_redo, !s.redo.is_empty());
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(TextTest)]
}
