//! Editing page text through the C interface the phones use: a run set to new text, find and
//! replace over the document, undo and redo, saves read back and the saved file opened again.
//! The test keeps what each line of each page should say and checks the edited document's runs
//! and its text (as reader-core reads it) against that after every step.

use crate::common;
use flate2::read::ZlibDecoder;
use reader::*;
use reader_core::{CancelToken, Document, FindEvent, FindRequest, Query, SearchOptions};
use reader_ops::Bytes;
use reader_ops::edit::{self, FontSpec, StandardFont, text as ops_text};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::{CStr, CString};
use std::fmt::Write as _;
use std::io::Read as _;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::ptr;
use std::sync::{Arc, OnceLock};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq, g};

/// Planted in this host, not in the core: a run is set to its text without the last character.
const BUG: &str = "set-text-drops-last-char";
/// Planted via `--bug-name`: shifts the embedded version/digit run onto a second baseline so
/// mixed Arabic RTL + LTR extraction splits into two lines.
const BUG_BIDI_SPLIT: &str = "page-text-bidi-baseline-split";
/// Planted via `--bug-name`: omits `/FontFile2` from the opaque `/CIDFont+F*` descriptor so
/// `page_styles` falls back to the misleading PDF `/Flags` (TimesRoman) instead of SFNT metadata.
const BUG_OPAQUE_SFNT: &str = "page-text-opaque-sfnt-stripped";
/// Planted via `--bug-name`: maps the omitted subset glyph code directly to its raw ASCII byte in
/// `/ToUnicode` so text extraction leaks the raw ASCII character (such as `'K'` for `0x4B`).
const BUG_UNMAPPED_LEAK: &str = "page-text-unmapped-ascii-leak";
/// Planted via `--bug-name`: writes the bare unvowelled Arabic word into the synthetic PDF so the
/// search highlight span and extracted text miss the expected harakat marks.
const BUG_HARAKAT_DROP: &str = "page-text-harakat-mark-dropped";
/// Planted via `--bug-name`: zeroes the width of the TeX font's 0x2D code so its U+00AD soft
/// hyphens are undrawn and mid-line hyphens disappear from extracted text.
const BUG_SOFT_HYPHEN: &str = "drawn-soft-hyphen-stripped";
/// Planted via `--bug-name`: reverts multi-file hOCR page, line and word IDs to `ppageno + 1`
/// so multi-file exports repeat `page_1` / `line_1_*` / `word_1_*` within one XHTML document.
const BUG_HOCR_DUP_IDS: &str = "hocr-duplicate-ids";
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
    CheckBidi { case: usize, emit_rtl: bool, gap_tenths: u8, size: u8 },
    CheckHarakat { word: usize, mark: u8, trailing_mark: bool, whole_word: bool },
    CheckUnmappedGlyph { type0: bool, source: UnmappedSource, code_idx: usize, mark: u8 },
    CheckOpaqueSfnt { face: usize, cid_num: u8, flags_idx: usize, form_xobject: bool, size_tenths: u16 },
    CheckDrawnSoftHyphen,
    CheckHocrIds { files: u8, pages: u8, spec: HocrSpec },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum HocrSpec {
    First,
    All,
    Second,
    Reversed,
    RepeatedFirst,
    DuplicatePath,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExpectedHocrPage {
    pub file: String,
    pub id_num: usize,
    pub ppageno: usize,
    pub token: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum UnmappedSource {
    PostName,
    UnicodeCmap,
    None,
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
    bug_name: Option<String>,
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
    CheckBidi { case: usize, emit_rtl: bool, gap_tenths: u8, size: u8 },
    CheckHarakat { word: usize, mark: u8, trailing_mark: bool, whole_word: bool },
    CheckUnmappedGlyph { type0: bool, source: UnmappedSource, code_idx: usize, mark: u8 },
    CheckOpaqueSfnt { face: usize, cid_num: u8, flags_idx: usize, form_xobject: bool, size_tenths: u16 },
    CheckDrawnSoftHyphen,
    CheckHocrIds { files: u8, pages: u8, spec: HocrSpec },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct HitInfo {
    pub start: usize,
    pub end: usize,
    pub text: String,
    pub rect_count: usize,
    pub any_empty_rect: bool,
    pub span_width: f32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct SampledSpan {
    pub bold: bool,
    pub italic: bool,
    pub size: f64,
    pub font_label: String,
    pub matches_expected_family: bool,
    pub is_times: bool,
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
    Bidi { lines: usize, text: String },
    Harakat {
        direct: Vec<HitInfo>,
        indexed: Vec<HitInfo>,
        hamza_strict: Vec<(Vec<String>, Vec<String>)>,
        hamza_folded_count: usize,
        latin_strict_count: usize,
        latin_folded_count: usize,
    },
    Unmapped { text: String },
    OpaqueSfnt { spans: Vec<SampledSpan> },
    SoftHyphen {
        searches: Vec<(Option<i32>, String)>,
        text: String,
        export: String,
        replaced: usize,
        refused: usize,
        edited_search: Vec<(Option<i32>, String)>,
        edited_text: String,
    },
    HocrIds {
        hocr: String,
        expected: Vec<ExpectedHocrPage>,
    },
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
        Ok(Session { doc, edit, dir, path: file, bug: ctx.bug.as_deref() == Some(BUG), bug_name: ctx.bug.clone(), calls: 0 })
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
            Call::CheckBidi { case, emit_rtl, gap_tenths, size } => {
                run_bidi_probe(case, emit_rtl, gap_tenths, size, app.bug_name.as_deref() == Some(BUG_BIDI_SPLIT))?
            }
            Call::CheckHarakat { word, mark, trailing_mark, whole_word } => {
                run_harakat_probe(word, mark, trailing_mark, whole_word, app.bug_name.as_deref() == Some(BUG_HARAKAT_DROP))?
            }
            Call::CheckUnmappedGlyph { type0, source, code_idx, mark } => {
                run_unmapped_probe(type0, source, code_idx, mark, app.bug_name.as_deref() == Some(BUG_UNMAPPED_LEAK))?
            }
            Call::CheckOpaqueSfnt { face, cid_num, flags_idx, form_xobject, size_tenths } => {
                run_opaque_sfnt_probe(face, cid_num, flags_idx, form_xobject, size_tenths, app.bug_name.as_deref() == Some(BUG_OPAQUE_SFNT))?
            }
            Call::CheckDrawnSoftHyphen => {
                run_soft_hyphen_probe(&app.dir, app.bug_name.as_deref() == Some(BUG_SOFT_HYPHEN))?
            }
            Call::CheckHocrIds { files, pages, spec } => {
                run_hocr_ids_probe(&app.dir, files, pages, spec, app.bug_name.as_deref() == Some(BUG_HOCR_DUP_IDS))?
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
        c.push(
            Choice::generated(
                "check-bidi",
                g::object([(
                    "CheckBidi",
                    g::object([
                        ("case", g::int(0, BIDI_CASES.len() as i64 - 1)),
                        ("emit_rtl", g::boolean()),
                        ("gap_tenths", g::int(30, 55)),
                        ("size", g::frequency(vec![(1, g::constant(10u8)), (2, g::constant(12u8)), (1, g::constant(14u8))])),
                    ]),
                )]),
            )
            .weight(25),
        );
        c.push(
            Choice::generated(
                "check-harakat",
                g::object([(
                    "CheckHarakat",
                    g::object([
                        ("word", g::int(0, HARAKAT_WORDS.len() as i64 - 1)),
                        ("mark", g::int(0, 7)),
                        ("trailing_mark", g::boolean()),
                        ("whole_word", g::boolean()),
                    ]),
                )]),
            )
            .weight(25),
        );
        c.push(
            Choice::generated(
                "check-unmapped-glyph",
                g::object([(
                    "CheckUnmappedGlyph",
                    g::object([
                        ("type0", g::boolean()),
                        (
                            "source",
                            g::frequency(vec![
                                (2, g::constant(UnmappedSource::PostName)),
                                (2, g::constant(UnmappedSource::UnicodeCmap)),
                                (2, g::constant(UnmappedSource::None)),
                            ]),
                        ),
                        ("code_idx", g::int(0, UNMAPPED_CODES.len() as i64 - 1)),
                        ("mark", g::int(0, 7)),
                    ]),
                )]),
            )
            .weight(25),
        );
        c.push(
            Choice::generated(
                "check-opaque-sfnt",
                g::object([(
                    "CheckOpaqueSfnt",
                    g::object([
                        ("face", g::int(0, SFNT_FACES.len() as i64 - 1)),
                        ("cid_num", g::int(1, 9)),
                        ("flags_idx", g::int(0, SFNT_FLAGS.len() as i64 - 1)),
                        ("form_xobject", g::boolean()),
                        ("size_tenths", g::int(90, 180)),
                    ]),
                )]),
            )
            .weight(25),
        );
        c.push(Choice::exact(Action::CheckDrawnSoftHyphen).weight(60));
        c.push(
            Choice::generated(
                "check-hocr-ids",
                g::object([(
                    "CheckHocrIds",
                    g::object([
                        ("files", g::int(1, 3)),
                        ("pages", g::int(1, 3)),
                        (
                            "spec",
                            g::frequency(vec![
                                (2, g::constant(HocrSpec::First)),
                                (2, g::constant(HocrSpec::All)),
                                (2, g::constant(HocrSpec::Second)),
                                (2, g::constant(HocrSpec::Reversed)),
                                (1, g::constant(HocrSpec::RepeatedFirst)),
                                (2, g::constant(HocrSpec::DuplicatePath)),
                            ]),
                        ),
                    ]),
                )]),
            )
            .weight(60),
        );
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        // The runs as the step began, as the snapshot at quiet shows them.
        let runs = shown_of(w)?.runs;
        let s = &mut *w.state;
        let is_probe = matches!(
            action,
            Action::CheckBidi { .. }
                | Action::CheckHarakat { .. }
                | Action::CheckUnmappedGlyph { .. }
                | Action::CheckOpaqueSfnt { .. }
                | Action::CheckDrawnSoftHyphen
                | Action::CheckHocrIds { .. }
        );
        let by = if is_probe { s.offer } else { s.offer.take() };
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
            Action::CheckBidi { case, emit_rtl, gap_tenths, size } => Call::CheckBidi { case, emit_rtl, gap_tenths, size },
            Action::CheckHarakat { word, mark, trailing_mark, whole_word } => Call::CheckHarakat { word, mark, trailing_mark, whole_word },
            Action::CheckUnmappedGlyph { type0, source, code_idx, mark } => Call::CheckUnmappedGlyph { type0, source, code_idx, mark },
            Action::CheckOpaqueSfnt { face, cid_num, flags_idx, form_xobject, size_tenths } => {
                Call::CheckOpaqueSfnt { face, cid_num, flags_idx, form_xobject, size_tenths }
            }
            Action::CheckDrawnSoftHyphen => Call::CheckDrawnSoftHyphen,
            Action::CheckHocrIds { files, pages, spec } => Call::CheckHocrIds { files, pages, spec },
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
            (Call::CheckBidi { case, .. }, Reply::Bidi { lines, text }) => {
                let want = bidi_expected(case);
                expect_eq!("bidi-single-logical-line", lines, 1);
                expect_eq!("bidi-logical-order", text, want);
                return Ok(());
            }
            (
                Call::CheckHarakat { word, mark, trailing_mark, .. },
                Reply::Harakat { direct, indexed, hamza_strict, hamza_folded_count, latin_strict_count, latin_folded_count },
            ) => {
                let (_, vowelled) = harakat_pair(word, mark, trailing_mark);
                expect_eq!("harakat-direct-count", direct.len(), 1);
                expect_eq!("harakat-indexed-count", indexed.len(), 1);
                let (d, ix) = (&direct[0], &indexed[0]);
                expect_eq!("harakat-span-start", d.start, ix.start);
                expect_eq!("harakat-span-end", d.end, ix.end);
                expect_eq!("harakat-direct-text", d.text, vowelled);
                expect_eq!("harakat-indexed-text", ix.text, vowelled);
                if d.rect_count == 0 || d.any_empty_rect {
                    return Err(Failure::assert("harakat-rects", format!("missing or empty highlight rect: {d:?}")));
                }
                // Fixed-width DW=600 at 12pt gives 7.2pt per glyph (including combining marks).
                let glyphs = vowelled.chars().count() as f32;
                let (min_width, max_width) = ((glyphs - 0.5) * 7.2, (glyphs + 0.5) * 7.2);
                if d.span_width < min_width || d.span_width > max_width {
                    return Err(Failure::assert(
                        "harakat-highlight-covers-word",
                        format!("highlight width {:.2} outside [{min_width:.2}, {max_width:.2}] for {vowelled:?}", d.span_width),
                    ));
                }
                for (form, (ds, is)) in HAMZA_FORMS.iter().zip(&hamza_strict) {
                    let want = vec![(*form).to_string()];
                    expect_eq!("hamza-distinct-direct", ds, &want);
                    expect_eq!("hamza-distinct-indexed", is, &want);
                }
                expect_eq!("hamza-folded-all", hamza_folded_count, HAMZA_FORMS.len());
                expect_eq!("latin-diacritic-strict", latin_strict_count, 0);
                expect_eq!("latin-diacritic-folded", latin_folded_count, 1);
                return Ok(());
            }
            (Call::CheckUnmappedGlyph { source, code_idx, mark, .. }, Reply::Unmapped { text }) => {
                let raw_ascii = UNMAPPED_CODES[code_idx] as char;
                if text.contains(raw_ascii) || text.chars().any(|ch| ch.is_ascii()) {
                    return Err(Failure::assert(
                        "unmapped-no-ascii-leak",
                        format!("leaked ASCII (code 0x{:02X} = {raw_ascii:?}) in {text:?}", UNMAPPED_CODES[code_idx]),
                    ));
                }
                let mark_ch = char::from_u32(0x064B + u32::from(mark)).unwrap();
                let want = match source {
                    UnmappedSource::PostName | UnmappedSource::UnicodeCmap => format!("جنيه{mark_ch}ا"),
                    UnmappedSource::None => "جنيها".to_string(),
                };
                expect_eq!("unmapped-glyph-recovery", text, want);
                return Ok(());
            }
            (Call::CheckOpaqueSfnt { face, form_xobject, size_tenths, .. }, Reply::OpaqueSfnt { spans }) => {
                let spec = &SFNT_FACES[face];
                let want_len = if form_xobject { 2 } else { 1 };
                expect_eq!("opaque-sfnt-span-count", spans.len(), want_len);
                let want_size = size_tenths as f64 / 10.0;
                for sp in &spans {
                    expect_eq!("opaque-sfnt-not-times", sp.is_times, false);
                    if !sp.matches_expected_family {
                        return Err(Failure::assert(
                            "opaque-sfnt-family",
                            format!("expected {:?} ({}), got {}", spec.family, spec.system_name, sp.font_label),
                        ));
                    }
                    expect_eq!("opaque-sfnt-bold", sp.bold, spec.bold);
                    expect_eq!("opaque-sfnt-italic", sp.italic, spec.italic);
                    if (sp.size - want_size).abs() > 0.05 {
                        return Err(Failure::assert("opaque-sfnt-size", format!("expected {want_size:.2} pt, got {:.2} pt", sp.size)));
                    }
                }
                return Ok(());
            }
            (
                Call::CheckDrawnSoftHyphen,
                Reply::SoftHyphen { searches, text, export, replaced, refused, edited_search, edited_text },
            ) => {
                let queries = ["high-impact", "front-end", "cloudnative"];
                expect_eq!("soft-hyphen-search-count", searches.len(), queries.len());
                for (query, (code, output)) in queries.iter().zip(&searches) {
                    if *code != Some(0) {
                        return Err(Failure::assert(
                            "soft-hyphen-search-exit",
                            format!("`search {query}` exited with {code:?}: {output:?}"),
                        ));
                    }
                    if output.trim().is_empty() || !output.contains("page 1:") {
                        return Err(Failure::assert(
                            "soft-hyphen-search-hit",
                            format!("`search {query}` found no hit on page 1: {output:?}"),
                        ));
                    }
                    let bracketed = if *query == "cloudnative" {
                        output.contains("[cloud") && output.contains("native]")
                    } else {
                        output.contains(&format!("[{query}]"))
                    };
                    if !bracketed {
                        return Err(Failure::assert(
                            "soft-hyphen-search-text",
                            format!("`search {query}` output lacks the bracketed match: {output:?}"),
                        ));
                    }
                }
                for wanted in ["high-impact", "front-end"] {
                    if !text.contains(wanted) {
                        return Err(Failure::assert("soft-hyphen-text", format!("`text` lost {wanted:?}: {text:?}")));
                    }
                    if !export.contains(wanted) {
                        return Err(Failure::assert("soft-hyphen-export", format!("`export --to md` lost {wanted:?}: {export:?}")));
                    }
                }
                expect_eq!("soft-hyphen-replace-count", replaced, 1);
                expect_eq!("soft-hyphen-replace-refused", refused, 0);
                let edited_queries = ["high-impact", "K8s"];
                expect_eq!("soft-hyphen-edited-search-count", edited_search.len(), edited_queries.len());
                for (query, (code, output)) in edited_queries.iter().zip(&edited_search) {
                    if *code != Some(0) {
                        return Err(Failure::assert(
                            "soft-hyphen-edited-search-exit",
                            format!("edited `search {query}` exited with {code:?}: {output:?}"),
                        ));
                    }
                    if output.trim().is_empty() || !output.contains("page 1:") {
                        return Err(Failure::assert(
                            "soft-hyphen-edited-search-hit",
                            format!("edited `search {query}` found no hit on page 1: {output:?}"),
                        ));
                    }
                    if !output.contains(&format!("[{query}]")) {
                        return Err(Failure::assert(
                            "soft-hyphen-edited-search-text",
                            format!("edited `search {query}` lacks the bracketed match: {output:?}"),
                        ));
                    }
                }
                for wanted in ["high-impact", "front-end", "K8s"] {
                    if !edited_text.contains(wanted) {
                        return Err(Failure::assert(
                            "soft-hyphen-edited-text",
                            format!("edited `text` lacks {wanted:?}: {edited_text:?}"),
                        ));
                    }
                }
                return Ok(());
            }
            (Call::CheckHocrIds { .. }, Reply::HocrIds { hocr, expected }) => {
                let opts = roxmltree::ParsingOptions { allow_dtd: true, ..Default::default() };
                let doc = common::ok("hocr-valid-xml", roxmltree::Document::parse_with_options(&hocr, opts))?;
                let mut seen_ids = std::collections::HashSet::new();
                for node in doc.descendants() {
                    if let Some(id) = node.attribute("id") {
                        if id.is_empty() {
                            return Err(Failure::assert("hocr-nonempty-id", "empty hOCR id attribute"));
                        }
                        if !seen_ids.insert(id) {
                            return Err(Failure::assert("hocr-unique-ids", format!("duplicate hOCR id {id:?}")));
                        }
                    }
                }
                let pages: Vec<_> = doc
                    .descendants()
                    .filter(|n| n.has_tag_name("div") && n.attribute("class") == Some("ocr_page"))
                    .collect();
                expect_eq!("hocr-page-count", pages.len(), expected.len());
                for (page_node, want) in pages.iter().zip(&expected) {
                    let want_page_id = format!("page_{}", want.id_num);
                    expect_eq!("hocr-page-id", page_node.attribute("id"), Some(want_page_id.as_str()));
                    let title = page_node.attribute("title").unwrap_or("");
                    let want_image = format!("image \"{}\";", want.file);
                    let want_ppageno = format!("ppageno {}", want.ppageno);
                    if !title.contains(&want_image) {
                        return Err(Failure::assert(
                            "hocr-page-image",
                            format!("title {title:?} missing {want_image:?}"),
                        ));
                    }
                    if !title.ends_with(&want_ppageno) {
                        return Err(Failure::assert(
                            "hocr-page-ppageno",
                            format!("title {title:?} missing {want_ppageno:?}"),
                        ));
                    }
                    let line_prefix = format!("line_{}_", want.id_num);
                    let word_prefix = format!("word_{}_", want.id_num);
                    let mut words = Vec::new();
                    let mut line_count = 0usize;
                    for child in page_node.descendants() {
                        match child.attribute("class") {
                            Some("ocr_line") => {
                                line_count += 1;
                                let id = child.attribute("id").unwrap_or("");
                                if !id.starts_with(&line_prefix) {
                                    return Err(Failure::assert(
                                        "hocr-line-id-prefix",
                                        format!("line id {id:?} does not start with {line_prefix:?}"),
                                    ));
                                }
                            }
                            Some("ocrx_word") => {
                                let id = child.attribute("id").unwrap_or("");
                                if !id.starts_with(&word_prefix) {
                                    return Err(Failure::assert(
                                        "hocr-word-id-prefix",
                                        format!("word id {id:?} does not start with {word_prefix:?}"),
                                    ));
                                }
                                if let Some(t) = child.text() {
                                    words.push(t);
                                }
                            }
                            _ => {}
                        }
                    }
                    if line_count == 0 {
                        return Err(Failure::assert("hocr-has-lines", format!("page {want_page_id} emitted no ocr_line spans")));
                    }
                    if !words.iter().any(|w| *w == want.token) {
                        return Err(Failure::assert(
                            "hocr-page-word",
                            format!("page {want_page_id} words {words:?} missing {:?}", want.token),
                        ));
                    }
                }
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
        for (pi, page_runs) in runs.iter().enumerate().take(LINES.len()) {
            let want_runs: usize = s.pages[pi].iter().map(|l| l.split('\n').filter(|x| !norm(x).is_empty()).count()).sum();
            expect_eq!("run-count-matches-lines", page_runs.len(), want_runs);
        }
        expect_eq!("runs-read-as-typed", shaped(runs, &s.pages), want);
        expect_eq!("document-text", shaped(now.text, &s.pages), want);
        expect_eq!("page-count", now.pages, s.pages.len());
        expect_eq!("can-undo", now.can_undo, !s.undo.is_empty());
        expect_eq!("can-redo", now.can_redo, !s.redo.is_empty());
        Ok(())
    }
}

const BIDI_CASES: [&[(bool, &str)]; 5] = [
    &[(true, "استخدمنا"), (false, "Python"), (false, "3.12"), (true, "مع"), (true, "مكتبة")],
    &[(false, "Python"), (false, "3.12"), (true, "في"), (true, "مشروع")],
    &[(true, "استخدمنا"), (false, "Visual"), (false, "Studio"), (false, "1.9"), (true, "مع"), (true, "مكتبة")],
    &[(true, "إصدار"), (false, "Rust"), (false, "1.99.1"), (true, "يدعم"), (false, "Unicode"), (false, "16.0"), (true, "الآن")],
    &[(true, "تحديث"), (false, "Node"), (false, "22.4"), (true, "على"), (true, "خادم"), (false, "2026")],
];

const HARAKAT_WORDS: [&str; 5] = ["الكتاب", "مدرسة", "الطاولة", "مكتبة", "قرشا"];
const HAMZA_FORMS: [&str; 4] = ["أمل", "إمل", "آمل", "امل"];
const UNMAPPED_CODES: [u8; 4] = [0x4B, 0x41, 0x5A, 0x6D];
const SFNT_FLAGS: [u32; 5] = [6, 6 | 64, 6 | (1 << 18), 6 | 64 | (1 << 18), 4];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum SfntFamily {
    Sans,
    Mono,
}

struct SfntFace {
    family: SfntFamily,
    bold: bool,
    italic: bool,
    standard: StandardFont,
    system_name: &'static str,
    packed: &'static [u8],
}

const SFNT_FACES: [SfntFace; 8] = [
    SfntFace { family: SfntFamily::Sans, bold: false, italic: false, standard: StandardFont::Helvetica, system_name: "Liberation Sans", packed: include_bytes!("../../crates/ops/fonts/LiberationSans-Regular.ttf.z") },
    SfntFace { family: SfntFamily::Sans, bold: true, italic: false, standard: StandardFont::HelveticaBold, system_name: "Liberation Sans Bold", packed: include_bytes!("../../crates/ops/fonts/LiberationSans-Bold.ttf.z") },
    SfntFace { family: SfntFamily::Sans, bold: false, italic: true, standard: StandardFont::HelveticaOblique, system_name: "Liberation Sans Italic", packed: include_bytes!("../../crates/ops/fonts/LiberationSans-Italic.ttf.z") },
    SfntFace { family: SfntFamily::Sans, bold: true, italic: true, standard: StandardFont::HelveticaBoldOblique, system_name: "Liberation Sans Bold Italic", packed: include_bytes!("../../crates/ops/fonts/LiberationSans-BoldItalic.ttf.z") },
    SfntFace { family: SfntFamily::Mono, bold: false, italic: false, standard: StandardFont::Courier, system_name: "Liberation Mono", packed: include_bytes!("../../crates/ops/fonts/LiberationMono-Regular.ttf.z") },
    SfntFace { family: SfntFamily::Mono, bold: true, italic: false, standard: StandardFont::CourierBold, system_name: "Liberation Mono Bold", packed: include_bytes!("../../crates/ops/fonts/LiberationMono-Bold.ttf.z") },
    SfntFace { family: SfntFamily::Mono, bold: false, italic: true, standard: StandardFont::CourierOblique, system_name: "Liberation Mono Italic", packed: include_bytes!("../../crates/ops/fonts/LiberationMono-Italic.ttf.z") },
    SfntFace { family: SfntFamily::Mono, bold: true, italic: true, standard: StandardFont::CourierBoldOblique, system_name: "Liberation Mono Bold Italic", packed: include_bytes!("../../crates/ops/fonts/LiberationMono-BoldItalic.ttf.z") },
];

fn sfnt_bytes(face: usize) -> &'static [u8] {
    static CACHE: OnceLock<Vec<Vec<u8>>> = OnceLock::new();
    let all = CACHE.get_or_init(|| {
        SFNT_FACES
            .iter()
            .map(|f| {
                let mut out = Vec::new();
                ZlibDecoder::new(f.packed).read_to_end(&mut out).expect("inflate bundled font");
                out
            })
            .collect()
    });
    &all[face]
}

fn pdf_bytes(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::with_capacity(objs.len());
    for (i, body) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn pdf_stream(extra: &str, data: &[u8]) -> Vec<u8> {
    let mut out = format!("<< {extra} /Length {} >>\nstream\n", data.len()).into_bytes();
    out.extend_from_slice(data);
    out.extend_from_slice(b"\nendstream");
    out
}

fn unicode_page_pdf(content: &str) -> Vec<u8> {
    pdf_bytes(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 800 300] /Resources << /Font << /F1 4 0 R >> >> /Contents 7 0 R >>".to_vec(),
        b"<< /Type /Font /Subtype /Type0 /BaseFont /TestArabic /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode /Identity-H >>".to_vec(),
        b"<< /Type /Font /Subtype /CIDFontType2 /BaseFont /TestArabic /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 6 0 R /DW 600 >>".to_vec(),
        b"<< /Type /FontDescriptor /FontName /TestArabic /Flags 32 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 >>".to_vec(),
        pdf_stream("", content.as_bytes()),
    ])
}

fn hex_utf16(s: &str) -> String {
    let mut out = String::with_capacity(s.len() * 4);
    for u in s.encode_utf16() {
        let _ = write!(out, "{u:04X}");
    }
    out
}

fn bidi_expected(case: usize) -> String {
    BIDI_CASES[case].iter().map(|(_, t)| *t).collect::<Vec<_>>().join(" ")
}

fn run_bidi_probe(case: usize, emit_rtl: bool, gap_tenths: u8, size: u8, split_bug: bool) -> Result<Reply, Failure> {
    let tokens = BIDI_CASES[case];
    // Group consecutive LTR tokens into one LTR run; each RTL token is its own run (glyphs reversed).
    let mut runs: Vec<Vec<(bool, String)>> = Vec::new();
    for &(is_rtl, tok) in tokens {
        if is_rtl {
            runs.push(vec![(true, tok.chars().rev().collect())]);
        } else if let Some(last) = runs.last_mut().filter(|r| !r[0].0) {
            last.push((false, tok.to_string()));
        } else {
            runs.push(vec![(false, tok.to_string())]);
        }
    }
    // RTL paragraph order: last logical run is visually leftmost; tokens inside an LTR run stay L->R.
    let sz = size as f32;
    let gap = gap_tenths as f32 / 10.0;
    let mut x = 40.0f32;
    let mut pieces: Vec<(f32, f32, String)> = Vec::new();
    let mut shifted = false;
    for run in runs.into_iter().rev() {
        for (is_rtl, vis) in run {
            let y = if split_bug && !shifted && !is_rtl && vis.chars().any(|ch| ch.is_ascii_digit()) {
                shifted = true;
                180.0
            } else {
                200.0
            };
            let w = vis.chars().count() as f32 * 0.6 * sz;
            pieces.push((x, y, vis));
            x += w + gap;
        }
    }
    if emit_rtl {
        pieces.reverse();
    }
    let mut content = String::new();
    for (px, py, vis) in pieces {
        let _ = writeln!(content, "BT /F1 {size} Tf 1 0 0 1 {px:.2} {py:.2} Tm <{}> Tj ET", hex_utf16(&vis));
    }
    let doc = common::ok("bidi-open", Document::from_bytes(unicode_page_pdf(&content), None))?;
    let tp = common::ok("bidi-text", doc.text_page(0))?;
    Ok(Reply::Bidi { lines: tp.lines.len(), text: tp.text().to_string() })
}

fn harakat_pair(word: usize, mark: u8, trailing_mark: bool) -> (&'static str, String) {
    let bare = HARAKAT_WORDS[word];
    let m1 = char::from_u32(0x064B + u32::from(mark)).unwrap();
    let m2 = char::from_u32(0x064B + u32::from((mark + 3) % 8)).unwrap();
    let mut vowelled = String::new();
    for (i, ch) in bare.chars().enumerate() {
        vowelled.push(ch);
        if i == 1 {
            vowelled.push(m1);
        }
    }
    if trailing_mark {
        vowelled.push(m2);
    }
    (bare, vowelled)
}

fn find_indexed(doc: &Document, query: &str, opts: SearchOptions) -> Result<Vec<reader_core::SearchHit>, Failure> {
    let q = common::ok("query", Query::new(query, opts))?;
    let req = FindRequest::new(q);
    let mut hits = Vec::new();
    let mut err = None;
    common::ok(
        "doc-find",
        doc.find(&req, &CancelToken::new(), |ev| {
            if let FindEvent::Page(pm) = ev {
                match doc.resolve_matches(pm.page, &pm.matches) {
                    Ok(res) => hits.extend(res),
                    Err(e) => {
                        err = Some(e.to_string());
                        return false;
                    }
                }
            }
            true
        }),
    )?;
    if let Some(e) = err {
        return Err(Failure::assert("resolve-matches", e));
    }
    Ok(hits)
}

fn hit_info(tp: &reader_core::TextPage, h: &reader_core::SearchHit) -> HitInfo {
    let min_x = h.rects.iter().map(|r| r.x0).fold(f32::INFINITY, f32::min);
    let max_x = h.rects.iter().map(|r| r.x1).fold(f32::NEG_INFINITY, f32::max);
    let span_width = if h.rects.is_empty() { 0.0 } else { (max_x - min_x).max(0.0) };
    HitInfo {
        start: h.start,
        end: h.end,
        text: tp.text_range(h.start..h.end).to_string(),
        rect_count: h.rects.len(),
        any_empty_rect: h.rects.iter().any(|r| r.is_empty()),
        span_width,
    }
}

fn run_harakat_probe(word: usize, mark: u8, trailing_mark: bool, whole_word: bool, drop_bug: bool) -> Result<Reply, Failure> {
    let (bare, vowelled) = harakat_pair(word, mark, trailing_mark);
    let drawn = if drop_bug { bare } else { vowelled.as_str() };
    let vis = |s: &str| -> String { s.chars().rev().collect() };
    let line1 = vis(&format!("قالت {drawn} هنا"));
    let line2 = vis(&HAMZA_FORMS.join(" "));
    let content = format!(
        "BT /F1 12 Tf 1 0 0 1 50 220 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 50 180 Tm <{}> Tj ET\n\
         BT /F1 12 Tf 1 0 0 1 50 140 Tm <{}> Tj ET\n",
        hex_utf16(&line1),
        hex_utf16(&line2),
        hex_utf16("café"),
    );
    let doc = common::ok("harakat-open", Document::from_bytes(unicode_page_pdf(&content), None))?;
    let tp = common::ok("harakat-text", doc.text_page(0))?;
    let opts = SearchOptions { whole_word, ignore_diacritics: false, ..Default::default() };
    let direct = tp.find(bare, opts).iter().map(|h| hit_info(&tp, h)).collect();
    let indexed = find_indexed(&doc, bare, opts)?.iter().map(|h| hit_info(&tp, h)).collect();

    let strict = SearchOptions { ignore_diacritics: false, ..Default::default() };
    let folded = SearchOptions { ignore_diacritics: true, ..Default::default() };
    let mut hamza_strict = Vec::with_capacity(HAMZA_FORMS.len());
    for form in HAMZA_FORMS {
        let ds = tp.find(form, strict).into_iter().map(|h| tp.text_range(h.start..h.end).to_string()).collect();
        let is = find_indexed(&doc, form, strict)?.into_iter().map(|h| tp.text_range(h.start..h.end).to_string()).collect();
        hamza_strict.push((ds, is));
    }
    let hamza_folded_count = tp.find("امل", folded).len();
    let latin_strict_count = tp.find("cafe", strict).len();
    let latin_folded_count = tp.find("cafe", folded).len();
    Ok(Reply::Harakat { direct, indexed, hamza_strict, hamza_folded_count, latin_strict_count, latin_folded_count })
}

fn push_be(out: &mut Vec<u8>, vals: &[u32], widths: &[usize]) {
    for (&v, &w) in vals.iter().zip(widths) {
        let b = v.to_be_bytes();
        out.extend_from_slice(&b[4 - w..]);
    }
}

fn build_subset_ttf(
    num_glyphs: u16,
    mac_roman: Option<&[(u8, u8)]>,
    win_symbol: Option<&[(u16, u16)]>,
    win_unicode: Option<&[(u16, u16)]>,
    post_names: Option<&[(u16, &str)]>,
) -> Vec<u8> {
    let n = u32::from(num_glyphs);
    let mut tables: Vec<(&[u8; 4], Vec<u8>)> = Vec::new();
    let mut head = Vec::new();
    push_be(&mut head, &[0x10000, 0x10000, 0, 0x5F0F_3CF5, 0, 1000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 0, 0], &[4, 4, 4, 4, 2, 2, 4, 4, 4, 4, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    tables.push((b"head", head));
    let mut hhea = Vec::new();
    push_be(&mut hhea, &[0x10000, 880, 0xFF88, 0, 1000, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, n], &[4, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    tables.push((b"hhea", hhea));
    let mut maxp = Vec::new();
    push_be(&mut maxp, &[0x10000, n], &[4, 2]);
    maxp.resize(32, 0);
    tables.push((b"maxp", maxp));
    tables.push((b"hmtx", (0..n).flat_map(|_| [0x02, 0x58, 0, 0]).collect()));
    tables.push((b"loca", vec![0; (n as usize + 1) * 2]));
    tables.push((b"glyf", Vec::new()));

    let build_format4 = |entries: &[(u16, u16)]| -> Vec<u8> {
        let mut sorted = entries.to_vec();
        sorted.sort_by_key(|&(c, _)| c);
        let seg_count = sorted.len() + 1;
        let len = 14 + seg_count * 8 + 2;
        let mut sub = Vec::with_capacity(len);
        push_be(&mut sub, &[4, len as u32, 0, (seg_count * 2) as u32, 2, 0, 0], &[2, 2, 2, 2, 2, 2, 2]);
        for &(c, _) in &sorted {
            push_be(&mut sub, &[u32::from(c)], &[2]);
        }
        push_be(&mut sub, &[0xFFFF, 0], &[2, 2]);
        for &(c, _) in &sorted {
            push_be(&mut sub, &[u32::from(c)], &[2]);
        }
        push_be(&mut sub, &[0xFFFF], &[2]);
        for &(c, g) in &sorted {
            push_be(&mut sub, &[u32::from(g.wrapping_sub(c))], &[2]);
        }
        push_be(&mut sub, &[1], &[2]);
        for _ in 0..seg_count {
            push_be(&mut sub, &[0], &[2]);
        }
        sub
    };
    let mut subtables: Vec<(u16, u16, Vec<u8>)> = Vec::new();
    if let Some(map) = mac_roman {
        let mut sub = Vec::with_capacity(262);
        push_be(&mut sub, &[0, 262, 0], &[2, 2, 2]);
        let mut ids = [0u8; 256];
        for &(code, gid) in map {
            ids[code as usize] = gid;
        }
        sub.extend_from_slice(&ids);
        subtables.push((1, 0, sub));
    }
    if let Some(map) = win_symbol {
        subtables.push((3, 0, build_format4(map)));
    }
    if let Some(map) = win_unicode {
        subtables.push((3, 1, build_format4(map)));
    }
    if !subtables.is_empty() {
        subtables.sort_by_key(|&(p, e, _)| (p, e));
        let mut cmap = Vec::new();
        push_be(&mut cmap, &[0, subtables.len() as u32], &[2, 2]);
        let mut off = 4 + 8 * subtables.len();
        for &(p, e, ref sub) in &subtables {
            push_be(&mut cmap, &[u32::from(p), u32::from(e), off as u32], &[2, 2, 4]);
            off += sub.len();
        }
        for (_, _, sub) in subtables {
            cmap.extend_from_slice(&sub);
        }
        tables.push((b"cmap", cmap));
    }

    let mut post = Vec::new();
    if let Some(names) = post_names {
        push_be(&mut post, &[0x0002_0000, 0, 0, 0, 0, 0, 0, 0, 0, n], &[4, 4, 2, 2, 4, 4, 4, 4, 4, 2]);
        let mut idxs = vec![0u16; num_glyphs as usize];
        let mut extra = Vec::new();
        for &(gid, name) in names {
            idxs[usize::from(gid)] = 258 + extra.len() as u16;
            extra.push(name);
        }
        for idx in idxs {
            push_be(&mut post, &[u32::from(idx)], &[2]);
        }
        for name in extra {
            post.push(name.len() as u8);
            post.extend_from_slice(name.as_bytes());
        }
    } else {
        push_be(&mut post, &[0x0003_0000, 0, 0, 0, 0, 0, 0, 0, 0], &[4, 4, 2, 2, 4, 4, 4, 4, 4]);
    }
    tables.push((b"post", post));

    tables.sort_by_key(|t| *t.0);
    let mut out = Vec::new();
    push_be(&mut out, &[0x10000, tables.len() as u32, 0, 0, 0], &[4, 2, 2, 2, 2]);
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        push_be(&mut out, &[0, offset as u32, data.len() as u32], &[4, 4, 4]);
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

fn to_unicode_cmap(two_byte: bool, entries: &[(u16, char)]) -> Vec<u8> {
    let range = if two_byte { "<0000> <FFFF>" } else { "<00> <FF>" };
    let mut chars = String::new();
    for &(code, ch) in entries {
        if two_byte {
            let _ = writeln!(chars, "<{code:04X}> <{:04X}>", ch as u32);
        } else {
            let _ = writeln!(chars, "<{code:02X}> <{:04X}>", ch as u32);
        }
    }
    let body = format!(
        "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n\
         /CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n\
         /CMapName /Subset-UCS def /CMapType 2 def\n\
         1 begincodespacerange {range} endcodespacerange\n\
         {} beginbfchar\n{chars}endbfchar\n\
         endcmap CMapName currentdict /CMap defineresource pop end end",
        entries.len()
    );
    pdf_stream("", body.as_bytes())
}

fn run_unmapped_probe(type0: bool, source: UnmappedSource, code_idx: usize, mark: u8, leak_bug: bool) -> Result<Reply, Failure> {
    let code = UNMAPPED_CODES[code_idx];
    let code16 = u16::from(code);
    let mark_cp = 0x064Bu16 + u16::from(mark);
    let glyph_name = format!("uni{mark_cp:04X}");
    let mac_map = [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (code, code)];
    let sym_map = [(1, 1), (2, 2), (3, 3), (4, 4), (5, 5), (code16, code16)];
    let uni_map = [(mark_cp, code16)];
    let post_entry = [(code16, glyph_name.as_str())];
    let num_glyphs = code16 + 8;
    let ttf = match source {
        UnmappedSource::PostName => build_subset_ttf(num_glyphs, Some(&mac_map), None, None, Some(&post_entry)),
        UnmappedSource::UnicodeCmap => build_subset_ttf(num_glyphs, None, Some(&sym_map), Some(&uni_map), None),
        UnmappedSource::None => build_subset_ttf(num_glyphs, Some(&mac_map), None, None, None),
    };
    let mut entries = vec![(1, 'ج'), (2, 'ن'), (3, 'ي'), (4, 'ه'), (5, 'ا')];
    if leak_bug {
        entries.push((code16, code as char));
    }
    let to_uni = to_unicode_cmap(type0, &entries);
    let font_stream = pdf_stream(&format!("/Length1 {}", ttf.len()), &ttf);
    let bytes = if type0 {
        let content = format!("BT /F1 12 Tf 1 0 0 1 100 100 Tm <0005{code16:04X}0004000300020001> Tj ET");
        pdf_bytes(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 9 0 R >>".to_vec(),
            b"<< /Type /Font /Subtype /Type0 /BaseFont /BAAAAA+SubsetArabic /Encoding /Identity-H /DescendantFonts [5 0 R] /ToUnicode 8 0 R >>".to_vec(),
            format!("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /BAAAAA+SubsetArabic /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /DW 600 /W [{code16} [0]] /FontDescriptor 6 0 R >>").into_bytes(),
            b"<< /Type /FontDescriptor /FontName /BAAAAA+SubsetArabic /Flags 4 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 7 0 R >>".to_vec(),
            font_stream,
            to_uni,
            pdf_stream("", content.as_bytes()),
        ])
    } else {
        let mut widths = vec!["600"; code as usize + 1];
        widths[code as usize] = "0";
        let content = format!("BT /F1 12 Tf 1 0 0 1 100 100 Tm <05{code:02X}04030201> Tj ET");
        pdf_bytes(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 8 0 R >>".to_vec(),
            format!("<< /Type /Font /Subtype /TrueType /BaseFont /BAAAAA+SubsetArabic /FirstChar 0 /LastChar {code} /Widths [{}] /FontDescriptor 5 0 R /ToUnicode 7 0 R >>", widths.join(" ")).into_bytes(),
            b"<< /Type /FontDescriptor /FontName /BAAAAA+SubsetArabic /Flags 4 /FontBBox [0 -200 1000 900] /ItalicAngle 0 /Ascent 900 /Descent -200 /CapHeight 700 /StemV 80 /FontFile2 6 0 R >>".to_vec(),
            font_stream,
            to_uni,
            pdf_stream("", content.as_bytes()),
        ])
    };
    let doc = common::ok("unmapped-open", Document::from_bytes(bytes, None))?;
    let tp = common::ok("unmapped-text", doc.text_page(0))?;
    Ok(Reply::Unmapped { text: tp.text().to_string() })
}

fn run_opaque_sfnt_probe(
    face: usize,
    cid_num: u8,
    flags_idx: usize,
    form_xobject: bool,
    size_tenths: u16,
    strip_font_bug: bool,
) -> Result<Reply, Failure> {
    let spec = &SFNT_FACES[face];
    let ttf = sfnt_bytes(face);
    let base_font = format!("CIDFont+F{cid_num}");
    let flags = SFNT_FLAGS[flags_idx];
    let size_tf = (size_tenths as f64 / 10.0) / 0.75;
    let draw = format!("0.75 0 0 -0.75 0 792 cm\nBT /F1 {size_tf:.4} Tf 1 0 0 -1 100 100 Tm <00240025> Tj ET\n");
    let font_file_ref = if strip_font_bug { "" } else { " /FontFile2 7 0 R" };
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 612 792] >>".to_vec(),
        if form_xobject {
            b"<< /Type /Page /Parent 2 0 R /Resources << /XObject << /Fm 8 0 R >> >> /Contents 9 0 R >>".to_vec()
        } else {
            b"<< /Type /Page /Parent 2 0 R /Resources << /Font << /F1 4 0 R >> >> /Contents 8 0 R >>".to_vec()
        },
        format!("<< /Type /Font /Subtype /Type0 /BaseFont /{base_font} /Encoding /Identity-H /DescendantFonts [5 0 R] >>").into_bytes(),
        format!("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /{base_font} /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /CIDToGIDMap /Identity /DW 600 /FontDescriptor 6 0 R >>").into_bytes(),
        format!("<< /Type /FontDescriptor /FontName /{base_font} /Flags {flags} /Ascent 905 /Descent -211 /CapHeight 716 /ItalicAngle 0 /StemV 80 /FontBBox [-100 -211 1000 905]{font_file_ref} >>").into_bytes(),
        pdf_stream("", ttf),
    ];
    if form_xobject {
        objs.push(pdf_stream("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /Font << /F1 4 0 R >> >>", draw.as_bytes()));
        objs.push(pdf_stream("", b"q /Fm Do Q\nq 1 0 0 1 0 -40 cm /Fm Do Q\n"));
    } else {
        objs.push(pdf_stream("", draw.as_bytes()));
    }
    let bytes = pdf_bytes(&objs);
    let doc = common::ok("sfnt-open", edit::open(Arc::new(Bytes::Owned(bytes)), None, None))?;
    let raw_spans = common::ok("sfnt-styles", ops_text::page_styles(&doc, 0))?;
    let spans = raw_spans
        .into_iter()
        .map(|sp| {
            let st = &sp.style;
            let is_times = matches!(
                st.font,
                Some(FontSpec::Standard(
                    StandardFont::TimesRoman | StandardFont::TimesBold | StandardFont::TimesItalic | StandardFont::TimesBoldItalic
                ))
            );
            let matches_expected_family = match &st.font {
                None => spec.standard == StandardFont::Helvetica,
                Some(FontSpec::Standard(sf)) => *sf == spec.standard,
                Some(FontSpec::System(name)) => name.eq_ignore_ascii_case(spec.system_name),
                _ => false,
            };
            SampledSpan {
                bold: st.bold,
                italic: st.italic,
                size: st.size,
                font_label: format!("{:?}", st.font),
                matches_expected_family,
                is_times,
            }
        })
        .collect();
    Ok(Reply::OpaqueSfnt { spans })
}

const SOFT_HYPHEN_LINES: [&str; 3] = [
    "Seeking high-impact work in front-end systems that run Kubernetes and cloud-",
    "native platforms and modern Front-",
    "End systems.",
];

/// A TeX-like PDF whose Helvetica maps ASCII '-' (0x2D) to U+00AD in /ToUnicode. With the bug,
/// 0x2D is given width 0 so its soft hyphens are undrawn and stripped from mid-line text.
fn soft_hyphen_pdf(strip_hyphens_bug: bool) -> Vec<u8> {
    let mut content = String::new();
    for (k, line) in SOFT_HYPHEN_LINES.iter().enumerate() {
        let y = 640.0 - 12.0 * k as f64;
        let line = line.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
        let _ = writeln!(content, "BT /F1 10 Tf 40 {y} Td ({line}) Tj ET");
    }
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap\n1 begincodespacerange <00> <FF> endcodespacerange\n\
                3 beginbfrange <20> <2C> <0020> <2D> <2D> <00AD> <2E> <7E> <002E> endbfrange\nendcmap end end";
    let widths = if strip_hyphens_bug {
        let widths = (32..=126).map(|code| if code == 0x2D { "0" } else { "500" }).collect::<Vec<_>>().join(" ");
        format!("/FirstChar 32 /LastChar 126 /Widths [{widths}]")
    } else {
        String::new()
    };
    common::pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
        format!("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 6 0 R {widths} >>"),
        format!("<< /Length {} >>\nstream\n{cmap}endstream", cmap.len()),
    ])
}

fn run_cli(bin: &Path, args: &[&str]) -> Result<(Option<i32>, String, String), Failure> {
    let out = common::ok("cli-run", Command::new(bin).args(args).output())?;
    Ok((
        out.status.code(),
        String::from_utf8_lossy(&out.stdout).into_owned(),
        String::from_utf8_lossy(&out.stderr).into_owned(),
    ))
}

fn checked_cli(bin: &Path, args: &[&str]) -> Result<(Option<i32>, String), Failure> {
    let (code, stdout, stderr) = run_cli(bin, args)?;
    if code != Some(0) {
        return Err(Failure::assert(
            "cli-exit",
            format!("`{}` exited with {code:?}: {stderr:?}", args.join(" ")),
        ));
    }
    Ok((code, stdout))
}

/// Drives the real CLI and paragraph replacement on a synthetic drawn-soft-hyphen PDF, returning
/// every observable output for the invariant to check.
fn run_soft_hyphen_probe(dir: &Path, strip_hyphens_bug: bool) -> Result<Reply, Failure> {
    let pdf = soft_hyphen_pdf(strip_hyphens_bug);
    let file = dir.join("soft-hyphen.pdf");
    common::ok("soft-hyphen-write", std::fs::write(&file, &pdf))?;
    let shown = file.to_str().ok_or_else(|| Failure::assert("path", format!("{} isn't UTF-8", file.display())))?;
    let cli = crate::agent_tools::cli_binary()?;
    let searches = ["high-impact", "front-end", "cloudnative"]
        .iter()
        .map(|query| checked_cli(&cli, &["search", shown, *query]))
        .collect::<Result<Vec<_>, Failure>>()?;
    let (_, text) = checked_cli(&cli, &["text", shown])?;
    let (_, export) = checked_cli(&cli, &["export", shown, "--to", "md"])?;

    let view = common::ok("soft-hyphen-open", Document::from_bytes(pdf.clone(), None))?;
    let tp = common::ok("soft-hyphen-text", view.text_page(0))?;
    let hits: Vec<reader_export::replace::Match> = tp
        .find("Kubernetes", SearchOptions::default())
        .into_iter()
        .map(|h| reader_export::replace::Match {
            page: 0,
            start: h.start,
            end: h.end,
            rects: tp.range_rects(h.start..h.end).into_iter().map(|r| [r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64]).collect(),
        })
        .collect();
    let mut doc = common::ok("soft-hyphen-edit", edit::open(Arc::new(Bytes::Owned(pdf)), None, None))?;
    let done = common::ok("soft-hyphen-replace", reader_export::replace::replace(&mut doc, &view, &hits, "K8s", &CancelToken::new()))?;
    let saved = common::ok("soft-hyphen-save", doc.to_bytes(&edit::SaveOptions::default()))?;
    let edited = dir.join("soft-hyphen-edited.pdf");
    common::ok("soft-hyphen-save-file", std::fs::write(&edited, saved))?;
    let edited_shown = edited.to_str().ok_or_else(|| Failure::assert("path", format!("{} isn't UTF-8", edited.display())))?;
    let edited_search = ["high-impact", "K8s"]
        .iter()
        .map(|query| checked_cli(&cli, &["search", edited_shown, *query]))
        .collect::<Result<Vec<_>, Failure>>()?;
    let (_, edited_text) = checked_cli(&cli, &["text", edited_shown])?;
    Ok(Reply::SoftHyphen {
        searches,
        text,
        export,
        replaced: done.replaced,
        refused: done.refused.len(),
        edited_search,
        edited_text,
    })
}

fn hocr_probe_pdf(file_idx: usize, page_count: usize) -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        String::new(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    let mut kids = Vec::with_capacity(page_count);
    for pi in 0..page_count {
        let page_obj = objs.len() + 1;
        let content_obj = page_obj + 1;
        kids.push(format!("{page_obj} 0 R"));
        let stream = format!(
            "BT /F1 12 Tf 72 720 Td (Doc{file_idx}Page{pi} Alpha) Tj ET\nBT /F1 12 Tf 72 690 Td (LineTwo Beta{file_idx}{pi}) Tj ET\n"
        );
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {content_obj} 0 R /Resources << /Font << /F1 3 0 R >> >> >>"
        ));
        objs.push(format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()));
    }
    objs[1] = format!("<< /Type /Pages /Kids [{}] /Count {page_count} >>", kids.join(" "));
    common::pdf(&objs)
}

/// Simulates the pre-fix hOCR ID bug by rewriting every `ocr_page` block's page/line/word IDs
/// back to `ppageno + 1` instead of sequential document-order numbers.
fn plant_hocr_duplicate_ids(html: &str) -> String {
    const MARKER: &str = "<div class=\"ocr_page\"";
    let mut parts = html.split(MARKER);
    let mut out = parts.next().unwrap_or_default().to_string();
    for chunk in parts {
        out.push_str(MARKER);
        let rewritten = (|| {
            let id_start = chunk.find("id=\"page_")? + "id=\"page_".len();
            let id_end = id_start + chunk[id_start..].find('"')?;
            let old_p = &chunk[id_start..id_end];
            let pp_start = chunk.find("ppageno ")? + "ppageno ".len();
            let pp_end = pp_start + chunk[pp_start..].find('"')?;
            let pp: usize = chunk[pp_start..pp_end].parse().ok()?;
            let new_p = (pp + 1).to_string();
            Some(
                chunk
                    .replace(&format!("id=\"page_{old_p}\""), &format!("id=\"page_{new_p}\""))
                    .replace(&format!("id=\"line_{old_p}_"), &format!("id=\"line_{new_p}_"))
                    .replace(&format!("id=\"word_{old_p}_"), &format!("id=\"word_{new_p}_")),
            )
        })();
        out.push_str(rewritten.as_deref().unwrap_or(chunk));
    }
    out
}

/// Drives the real CLI `text --format hocr` across single- and multi-file inputs and returns the
/// raw XHTML output together with the expected page IDs, local `ppageno` values and page tokens.
fn run_hocr_ids_probe(dir: &Path, files: u8, pages: u8, spec: HocrSpec, dup_ids_bug: bool) -> Result<Reply, Failure> {
    let files = files.clamp(1, 3) as usize;
    let pages = pages.clamp(1, 3) as usize;
    let mut paths = Vec::with_capacity(files);
    for fi in 0..files {
        let path = dir.join(format!("hocr-{fi}-{pages}.pdf"));
        common::ok("hocr-write", std::fs::write(&path, hocr_probe_pdf(fi, pages)))?;
        let shown = path.to_str().ok_or_else(|| Failure::assert("path", format!("{} isn't UTF-8", path.display())))?.to_string();
        paths.push(shown);
    }
    let input_files: Vec<(usize, String)> = if spec == HocrSpec::DuplicatePath {
        vec![(0, paths[0].clone()), (0, paths[0].clone())]
    } else {
        paths.into_iter().enumerate().collect()
    };
    let (page_arg, selected): (&str, Vec<usize>) = match spec {
        HocrSpec::All => ("all", (0..pages).collect()),
        HocrSpec::First | HocrSpec::DuplicatePath => ("1", vec![0]),
        HocrSpec::Second => if pages >= 2 { ("2", vec![1]) } else { ("1", vec![0]) },
        HocrSpec::Reversed => if pages >= 2 { ("2,1", vec![1, 0]) } else { ("1", vec![0]) },
        HocrSpec::RepeatedFirst => ("1,1", vec![0]),
    };
    let many = input_files.len() > 1;
    let mut seq = 0usize;
    let mut expected = Vec::new();
    for (fi, file) in &input_files {
        for &pp in &selected {
            seq += 1;
            let id_num = if many { seq } else { pp + 1 };
            expected.push(ExpectedHocrPage {
                file: file.clone(),
                id_num,
                ppageno: pp,
                token: format!("Doc{fi}Page{pp}"),
            });
        }
    }
    let cli = crate::agent_tools::cli_binary()?;
    let mut args = vec!["text"];
    for (_, file) in &input_files {
        args.push(file.as_str());
    }
    args.extend(["--format", "hocr", "-p", page_arg]);
    let (_, mut hocr) = checked_cli(&cli, &args)?;
    if dup_ids_bug && many {
        hocr = plant_hocr_duplicate_ids(&hocr);
    }
    Ok(Reply::HocrIds { hocr, expected })
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(TextTest)]
}
