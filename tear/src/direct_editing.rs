//! Direct editing of page content on a synthetic 3-page document: moving, deleting and re-flowing
//! text runs and paragraphs, moving, resizing and deleting the images a page draws (including an
//! image XObject shared between two pages through the page tree's resources and one page's
//! rotated page), editing cells and rows/columns of a bordered lattice table, lift previews, undo
//! and redo, incremental and rewritten saves read back both by the editor and by the reader, and
//! crash recovery from the journal.
//!
//! The test keeps what a reader expects the document to be (page text runs and their boxes,
//! rendered page images, a table's cell grid and even rules, the footer that must never move) and
//! checks the real reopened PDF against it after every step, including that an unused image
//! XObject is retired from a rewritten file only when no page draws it any more. The suite keeps
//! invisible OCR text in the fixture to check that a run's visibility is reported truthfully.
//!
//! --plant-bug: deleting the shared image on page 0 also deletes page 1's copy. By --bug-name:
//!  direct-edit-shared-image-corrupt: the default above;
//!  direct-edit-text-move-wrong-delta: moving text halves its horizontal delta;
//!  direct-edit-text-delete-kept: deleting text does nothing;
//!  direct-edit-reflow-ignored: re-flowing a paragraph does nothing;
//!  direct-edit-table-wrong-row: deleting a row past the first deletes row 0 instead;
//!  direct-edit-table-cell-stale: editing a cell leaves its text as it was;
//!  direct-edit-table-noop-form-blocked: paint-free full-page form XObject blocks table edits;
//!  direct-edit-double-undo: undo takes back two steps.

use crate::common::{self, ok};
use reader_core::{Bitmap, CancelToken, Document, RenderRequest};
use reader_export::{Format, Options as ExportOptions, TableMethod, Tables as ExportTables};
use reader_ops::Bytes;
use reader_ops::edit::content;
use reader_ops::edit::journal::{Fit, Journal};
use reader_ops::edit::table::{TableChange, TableGeomIn, TableKind, TableSpan};
use reader_ops::edit::text::{Grow, TextTarget};
use reader_ops::edit::{self, EditDoc, LiftTarget, Op, OpResult, SaveMode, SaveOptions, page_images};
use reader_ops::pdf::Obj;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

/// Planted in this host, not in the core: deleting the shared image on page 0 also deletes it on
/// page 1.
const BUG: &str = "direct-edit-shared-image-corrupt";
const BUG_TEXT_MOVE: &str = "direct-edit-text-move-wrong-delta";
const BUG_TEXT_DELETE: &str = "direct-edit-text-delete-kept";
const BUG_REFLOW: &str = "direct-edit-reflow-ignored";
const BUG_TABLE_ROW: &str = "direct-edit-table-wrong-row";
const BUG_TABLE_CELL: &str = "direct-edit-table-cell-stale";
const BUG_TABLE_NOOP_FORM: &str = "direct-edit-table-noop-form-blocked";
const BUG_UNDO: &str = "direct-edit-double-undo";

const HOST: &str = "session";
const PAGE_W: f64 = 612.0;
const PAGE_H: f64 = 792.0;
/// Helvetica 12 pt ascent and descent of a standard font in the text walk (0.8 em, -0.2 em).
const TOP: f64 = 9.6;
const BOTTOM: f64 = 2.4;
const HEADING_TEXT: &str = "HEADING ALPHA";
const PARA_LINES: [&str; 3] = ["The quick brown fox jumps over the", "lazy dog near the quiet river bank", "on a clear day"];
const PARA_TEXT: &str = "The quick brown fox jumps over the lazy dog near the quiet river bank on a clear day";
const PARA_LEADING: f64 = 18.0;
const HEADING_BASE: f64 = 45.0;
const PARA_BASE: [f64; 3] = [120.0, 138.0, 156.0];
const OCR_TEXT: &str = "HIDDEN OCR";
const OCR_BASE: f64 = 740.0;
const FOOTER_ONE: &str = "FOOTER ONE";
const FOOTER_TWO: &str = "FOOTER TWO";
/// Baseline of the first footer line, immediately below the initial 3-row table (which ends at
/// y = 290), so adding a row pushes both footer lines down.
const FOOTER_BASE: f64 = 415.0;
const FOOTER_LEADING: f64 = 14.0;
const WATERMARK_TEXT: &str = "DRAFT WATERMARK";
const WATERMARK_COLOR: [f32; 3] = [0.85, 0.85, 0.85];
const CELL_BLUE: [f32; 3] = [0.1, 0.3, 0.7];
const CELL_FONT: &str = "Helvetica";
const CELL_FONT_ALT: &str = "Courier";
const CELL_PAD_LEFT: f64 = 6.0;
const CELL_SIZE: f64 = 10.0;
/// Standard Helvetica 10 pt ascent/descent of the text walk (0.8 em / -0.2 em) and baseline lift.
const CELL_TOP: f64 = 8.0;
const CELL_BASELINE_LIFT: f64 = (0.718 - 0.207) * CELL_SIZE / 2.0;
const ROT_TEXT: &str = "ROTATED TEXT";
/// Page-space rectangle edges of the rotated page's text run (user origin (80, 500), ascent and
/// descent turning with the page).
const ROT_TEXT_RECT_TOP: f64 = 80.0;
const ROT_TEXT_RECT_LEFT: f64 = 500.0 - BOTTOM;
const ROT_TEXT_RECT_RIGHT: f64 = 500.0 + TOP;
/// Re-flow widths offered; the paragraph wraps to 4 lines at 130 and 2 at 250 and 330, each away
/// from a line-break boundary.
const REFLOW_WIDTHS: [f64; 3] = [130.0, 250.0, 330.0];
/// Raw RGB bytes of the fixture images, chosen as ASCII so the PDF fixture is plain text: the
/// rewritten file is checked for their 12-byte runs to tell whether the XObjects were retired.
const SHARED_SEQ: &[u8] = b"HXZHXZHXZHXZ";
const SOLO_SEQ: &[u8] = b"ABCABCABCABC";
const ROT_SEQ: &[u8] = b"QWEQWEQWEQWE";
const TABLE_X0: f64 = 60.0;
const TABLE_X1: f64 = 420.0;
const TABLE_Y0: f64 = 310.0;
const TABLE_ROW_H: f64 = 30.0;
const MAX_ROWS: usize = 6;
const MAX_COLS: usize = 5;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ImgId {
    Shared,
    Solo,
    Rot,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum TextId {
    Heading,
    Para,
    RotText,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    MoveHeading { dx: f64, dy: f64 },
    MovePara { dx: f64, dy: f64 },
    ReflowPara { width: f64 },
    DeleteHeading,
    DeletePara,
    MoveRotText { dx: f64, dy: f64 },
    MoveImage { page: usize, which: ImgId, dx: f64, dy: f64 },
    ResizeImage { page: usize, which: ImgId, w: f64, h: f64, aspect: bool },
    DeleteImage { page: usize, which: ImgId },
    CheckLiftText { which: TextId },
    CheckLiftImage { page: usize, which: ImgId },
    EditCell { row: usize, col: usize, val: String },
    AddRow { at: usize },
    DeleteRow { row: usize },
    AddCol { at: usize },
    DeleteCol { col: usize },
    DeleteTable,
    Undo,
    Redo,
    SaveCopy { incremental: bool },
    Crash,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunObs {
    pub text: String,
    pub rect: [f64; 4],
    pub visible: bool,
    #[serde(default)]
    pub color: [f32; 3],
    #[serde(default)]
    pub font: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct TableObs {
    pub rows: usize,
    pub cols: usize,
    pub xs: Vec<f64>,
    pub ys: Vec<f64>,
    pub cells: Vec<Vec<String>>,
    #[serde(default)]
    pub why: Option<String>,
}

/// What the reopened PDF looks like to a reader and to the editor's own readers.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct DocObs {
    pub pages: usize,
    pub runs: Vec<Vec<RunObs>>,
    pub images: Vec<Vec<[f64; 4]>>,
    pub tables: Vec<TableObs>,
    #[serde(default)]
    pub markdown: Option<Vec<Vec<String>>>,
    pub has_shared: bool,
    pub has_solo: bool,
    pub has_rot: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ImageM {
    pub page: usize,
    pub which: ImgId,
    pub rect: Option<[f64; 4]>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct LineM {
    pub text: String,
    pub rect: [f64; 4],
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ParaM {
    pub left: f64,
    pub baselines: Vec<f64>,
    pub width: Option<f64>,
}

/// The document as the test expects it: text, page images, and the table's cell grid and per-cell
/// style (None once deleted). Geometry of the table is derived from its row and column counts.
#[derive(Clone, Debug, Serialize, Deserialize, Default)]
pub struct Model {
    #[serde(default)]
    pub heading: Option<LineM>,
    #[serde(default)]
    pub para: Option<ParaM>,
    #[serde(default)]
    pub rot_text: Option<LineM>,
    #[serde(default)]
    pub images: Vec<ImageM>,
    #[serde(default)]
    pub table: Option<Vec<Vec<String>>>,
    #[serde(default)]
    pub table_colors: Option<Vec<Vec<[f32; 3]>>>,
    #[serde(default)]
    pub table_fonts: Option<Vec<Vec<String>>>,
    #[serde(default)]
    pub table_bg: Option<Vec<Vec<bool>>>,
    #[serde(default = "initial_footer_y")]
    pub footer_y: f64,
    #[serde(default)]
    pub shifted_below: f64,
}

fn initial_footer_y() -> f64 {
    FOOTER_BASE
}

#[derive(Default, Serialize)]
pub struct State {
    pub model: Model,
    pub undo: Vec<Model>,
    pub redo: Vec<Model>,
    #[serde(skip)]
    pub pending_redo: Vec<Model>,
    #[serde(skip)]
    pub expect_refuse: bool,
}

pub struct Session {
    doc: EditDoc,
    base: Document,
    file: PathBuf,
    dir: PathBuf,
    shared_bug: bool,
    text_move_bug: bool,
    text_delete_bug: bool,
    reflow_bug: bool,
    table_row_bug: bool,
    table_cell_bug: bool,
    table_noop_form_bug: bool,
    undo_bug: bool,
    geom: Option<TableGeomIn>,
    undo_geoms: Vec<Option<TableGeomIn>>,
    redo_geoms: Vec<Option<TableGeomIn>>,
    shared_id: String,
    solo_id: String,
    rot_id: String,
    calls: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Done,
    Saved { mode: String, obs: DocObs },
    Table { shifted_below: f64 },
    Refused(String),
    Replayed(usize),
    Lifted { ink_inside: bool, ink_outside: bool, under_cleared: bool, under_changed: bool },
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    pub obs: DocObs,
    pub replay: Result<(), String>,
    pub can_undo: bool,
    pub can_redo: bool,
    pub history: usize,
}

fn open_file(path: &Path) -> Result<EditDoc, Failure> {
    let bytes = Bytes::open(path).map_err(|e| Failure::assert("open", e.to_string()))?;
    edit::open(Arc::new(bytes), None, Some(path)).map_err(|e| Failure::assert("open", e.to_string()))
}

fn rect_near(a: [f64; 4], b: [f64; 4], tol: f64) -> bool {
    (0..4).all(|i| (a[i] - b[i]).abs() <= tol)
}

fn shift_rect(r: [f64; 4], dx: f64, dy: f64) -> [f64; 4] {
    [r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]
}

fn union_rect(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn overlaps(a: [f64; 4], b: [f64; 4], gap: f64) -> bool {
    a[0] < b[2] + gap && a[2] > b[0] - gap && a[1] < b[3] + gap && a[3] > b[1] - gap
}

fn has_seq(bytes: &[u8], seq: &[u8]) -> bool {
    !seq.is_empty() && bytes.windows(seq.len()).any(|w| w == seq)
}

// ---- independent Helvetica metrics and wrapping for the fixture's standard font ----

fn helv_w(c: char) -> f64 {
    match c {
        ' ' => 278.0,
        '!' => 278.0,
        '"' => 355.0,
        '#' => 556.0,
        '$' => 556.0,
        '%' => 889.0,
        '&' => 667.0,
        '\'' => 191.0,
        '(' => 333.0,
        ')' => 333.0,
        '*' => 389.0,
        '+' => 584.0,
        ',' => 278.0,
        '-' => 333.0,
        '.' => 278.0,
        '/' => 278.0,
        '0'..='9' => 556.0,
        ':' => 278.0,
        ';' => 278.0,
        '<' => 584.0,
        '=' => 584.0,
        '>' => 584.0,
        '?' => 556.0,
        '@' => 1015.0,
        'A' => 667.0,
        'B' => 667.0,
        'C' => 722.0,
        'D' => 722.0,
        'E' => 667.0,
        'F' => 611.0,
        'G' => 778.0,
        'H' => 722.0,
        'I' => 278.0,
        'J' => 500.0,
        'K' => 667.0,
        'L' => 556.0,
        'M' => 833.0,
        'N' => 722.0,
        'O' => 778.0,
        'P' => 667.0,
        'Q' => 778.0,
        'R' => 722.0,
        'S' => 667.0,
        'T' => 611.0,
        'U' => 722.0,
        'V' => 667.0,
        'W' => 944.0,
        'X' => 667.0,
        'Y' => 667.0,
        'Z' => 611.0,
        '[' => 278.0,
        '\\' => 278.0,
        ']' => 278.0,
        '^' => 469.0,
        '_' => 556.0,
        '`' => 333.0,
        'a' => 556.0,
        'b' => 556.0,
        'c' => 500.0,
        'd' => 556.0,
        'e' => 556.0,
        'f' => 278.0,
        'g' => 556.0,
        'h' => 556.0,
        'i' => 222.0,
        'j' => 222.0,
        'k' => 500.0,
        'l' => 222.0,
        'm' => 833.0,
        'n' => 556.0,
        'o' => 556.0,
        'p' => 556.0,
        'q' => 556.0,
        'r' => 333.0,
        's' => 500.0,
        't' => 278.0,
        'u' => 556.0,
        'v' => 500.0,
        'w' => 722.0,
        'x' => 500.0,
        'y' => 500.0,
        'z' => 500.0,
        '{' => 334.0,
        '|' => 260.0,
        '}' => 334.0,
        '~' => 584.0,
        _ => 556.0,
    }
}

fn helv_width(s: &str, size: f64) -> f64 {
    s.chars().map(helv_w).sum::<f64>() * size / 1000.0
}

fn wrap_para(width: f64) -> Vec<String> {
    let tol = (0.12_f64 * 12.0).max(1.0);
    let mut lines = Vec::new();
    let mut cur = String::new();
    for word in PARA_TEXT.split(' ') {
        let cand = if cur.is_empty() { word.to_string() } else { format!("{cur} {word}") };
        if cur.is_empty() || helv_width(&cand, 12.0) <= width + tol {
            cur = cand;
        } else {
            lines.push(std::mem::take(&mut cur));
            cur = word.to_string();
        }
    }
    if !cur.is_empty() {
        lines.push(cur);
    }
    lines
}

fn heading_initial() -> LineM {
    let rect = [60.0, HEADING_BASE - TOP, 60.0 + helv_width(HEADING_TEXT, 12.0), HEADING_BASE + BOTTOM];
    LineM { text: HEADING_TEXT.to_string(), rect }
}

fn para_lines(m: &ParaM) -> Vec<String> {
    match m.width {
        Some(w) => wrap_para(w),
        None => PARA_LINES.iter().map(|s| (*s).to_string()).collect(),
    }
}

fn para_line_rects(m: &ParaM) -> Vec<[f64; 4]> {
    let lines = para_lines(m);
    lines
        .into_iter()
        .enumerate()
        .map(|(k, text)| {
            let base = m.baselines.get(k).copied().unwrap_or_else(|| m.baselines.last().copied().unwrap_or(PARA_BASE[2]) + PARA_LEADING * (k + 1 - m.baselines.len()) as f64);
            [m.left, base - TOP, m.left + helv_width(&text, 12.0), base + BOTTOM]
        })
        .collect()
}

fn para_rect(m: &ParaM) -> [f64; 4] {
    let rects = para_line_rects(m);
    let mut r = rects[0];
    for l in &rects[1..] {
        r = union_rect(r, *l);
    }
    r
}

fn rot_text_initial() -> LineM {
    let rect = [ROT_TEXT_RECT_LEFT, ROT_TEXT_RECT_TOP, ROT_TEXT_RECT_RIGHT, ROT_TEXT_RECT_TOP + helv_width(ROT_TEXT, 12.0)];
    LineM { text: ROT_TEXT.to_string(), rect }
}

fn footer_rect_at(text: &str, y: f64) -> [f64; 4] {
    [60.0, y - TOP, 60.0 + helv_width(text, 12.0), y + BOTTOM]
}

fn ocr_rect() -> [f64; 4] {
    [60.0, OCR_BASE - TOP, 60.0 + helv_width(OCR_TEXT, 12.0), OCR_BASE + BOTTOM]
}

fn table_geometry(rows: usize, cols: usize) -> (Vec<f64>, Vec<f64>) {
    let xs = (0..=cols).map(|c| TABLE_X0 + (TABLE_X1 - TABLE_X0) * c as f64 / cols as f64).collect();
    let ys = (0..=rows).map(|r| TABLE_Y0 + TABLE_ROW_H * r as f64).collect();
    (xs, ys)
}

fn initial_model() -> Model {
    let mut colors = vec![vec![[0.0f32; 3]; 3]; 3];
    colors[1][1] = CELL_BLUE;
    let mut fonts = vec![vec![CELL_FONT.to_string(); 3]; 3];
    fonts[1][2] = CELL_FONT_ALT.to_string();
    let mut bg = vec![vec![false; 3]; 3];
    for b in &mut bg[0] {
        *b = true;
    }
    Model {
        heading: Some(heading_initial()),
        para: Some(ParaM { left: 60.0, baselines: PARA_BASE.to_vec(), width: None }),
        rot_text: Some(rot_text_initial()),
        images: vec![
            ImageM { page: 0, which: ImgId::Shared, rect: Some([60.0, 420.0, 160.0, 500.0]) },
            ImageM { page: 0, which: ImgId::Solo, rect: Some([300.0, 420.0, 400.0, 500.0]) },
            ImageM { page: 1, which: ImgId::Shared, rect: Some([420.0, 60.0, 520.0, 140.0]) },
            ImageM { page: 2, which: ImgId::Rot, rect: Some([600.0, 300.0, 640.0, 360.0]) },
        ],
        table: Some((0..3).map(|r| (0..3).map(|c| format!("R{}C{}", r, c)).collect()).collect()),
        table_colors: Some(colors),
        table_fonts: Some(fonts),
        table_bg: Some(bg),
        footer_y: FOOTER_BASE,
        shifted_below: 0.0,
    }
}

fn img_mut(m: &mut Model, page: usize, which: ImgId) -> Option<&mut ImageM> {
    m.images.iter_mut().find(|im| im.page == page && im.which == which)
}

/// Predict the push-down of an added row (and update the table and footer in the model). Refuses
/// the same way the core does when the row or the shifted footer wouldn't fit on the page.
fn add_row_model(m: &mut Model, at: usize) -> Result<f64, ()> {
    let rows = m.table.as_ref().map(|g| g.len()).ok_or(())?;
    if at > rows || rows == 0 {
        return Err(());
    }
    let h = TABLE_ROW_H;
    let old_bottom = TABLE_Y0 + rows as f64 * h;
    let new_bottom = old_bottom + h;
    if new_bottom > PAGE_H - 1.0 {
        return Err(());
    }
    let footer_top = m.footer_y - TOP;
    let max_bottom = m.footer_y + FOOTER_LEADING + BOTTOM;
    let threshold = old_bottom - 0.5;
    let shift = if footer_top >= threshold && footer_top < new_bottom + 2.0 {
        if max_bottom + h > PAGE_H - 1.0 {
            return Err(());
        }
        h
    } else {
        0.0
    };
    let cols = m.table.as_ref().and_then(|g| g.first()).map(|r| r.len()).ok_or(())?;
    let bg_ref = m.table_bg.as_ref().ok_or(())?;
    let row_shaded = |r: usize| bg_ref.get(r).is_some_and(|row| row.iter().any(|&b| b));
    let row_unshaded = |r: usize| bg_ref.get(r).is_some_and(|row| row.iter().all(|&b| !b));
    let src_row = if rows > 1 && (at == 0 || (at == 1 && row_shaded(0) && row_unshaded(1))) {
        1
    } else if at > 0 {
        at - 1
    } else {
        0
    };
    let new_colors = m.table_colors.as_ref().and_then(|g| g.get(src_row)).cloned().ok_or(())?;
    let new_fonts = m.table_fonts.as_ref().and_then(|g| g.get(src_row)).cloned().ok_or(())?;
    let new_bg = bg_ref.get(src_row).cloned().ok_or(())?;
    m.table.as_mut().ok_or(())?.insert(at, vec![String::new(); cols]);
    m.table_colors.as_mut().ok_or(())?.insert(at, new_colors);
    m.table_fonts.as_mut().ok_or(())?.insert(at, new_fonts);
    m.table_bg.as_mut().ok_or(())?.insert(at, new_bg);
    refresh_empty_styles(m);
    m.footer_y += shift;
    m.shifted_below = shift;
    Ok(shift)
}

/// Delete a row from the model; false when it is the only row (so the core refuses and the model
/// and history must stay put).
fn delete_row_model(m: &mut Model, row: usize) -> bool {
    let Some(grid) = m.table.as_ref() else { return false };
    if grid.len() == 1 {
        return false;
    }
    if let Some(g) = m.table.as_mut() {
        g.remove(row);
    }
    if let Some(g) = m.table_colors.as_mut() {
        g.remove(row);
    }
    if let Some(g) = m.table_fonts.as_mut() {
        g.remove(row);
    }
    if let Some(g) = m.table_bg.as_mut() {
        g.remove(row);
    }
    refresh_empty_styles(m);
    m.shifted_below = 0.0;
    true
}

fn add_col_model(m: &mut Model, at: usize) -> Result<(), ()> {
    let rows = m.table.as_ref().map(|g| g.len()).ok_or(())?;
    let cols = m.table.as_ref().and_then(|g| g.first()).map(|r| r.len()).ok_or(())?;
    if at > cols || rows == 0 {
        return Err(());
    }
    let src_col = if at > 0 { at - 1 } else { 0 };
    let old_colors = m.table_colors.as_ref().ok_or(())?.clone();
    let old_fonts = m.table_fonts.as_ref().ok_or(())?.clone();
    let old_bg = m.table_bg.as_ref().ok_or(())?.clone();
    let grid = m.table.as_mut().ok_or(())?;
    for r in 0..rows {
        grid[r].insert(at, String::new());
    }
    let colors = m.table_colors.as_mut().ok_or(())?;
    let fonts = m.table_fonts.as_mut().ok_or(())?;
    let bg = m.table_bg.as_mut().ok_or(())?;
    for r in 0..rows {
        colors[r].insert(at, old_colors[r][src_col]);
        fonts[r].insert(at, old_fonts[r][src_col].clone());
        bg[r].insert(at, old_bg[r][src_col]);
    }
    refresh_empty_styles(m);
    m.shifted_below = 0.0;
    Ok(())
}

/// Delete a column from the model; false when it is the only column.
fn delete_col_model(m: &mut Model, col: usize) -> bool {
    let Some(grid) = m.table.as_ref() else { return false };
    if grid[0].len() == 1 {
        return false;
    }
    if let Some(g) = m.table.as_mut() {
        for r in g.iter_mut() {
            r.remove(col);
        }
    }
    if let Some(g) = m.table_colors.as_mut() {
        for r in g.iter_mut() {
            r.remove(col);
        }
    }
    if let Some(g) = m.table_fonts.as_mut() {
        for r in g.iter_mut() {
            r.remove(col);
        }
    }
    if let Some(g) = m.table_bg.as_mut() {
        for r in g.iter_mut() {
            r.remove(col);
        }
    }
    refresh_empty_styles(m);
    m.shifted_below = 0.0;
    true
}

fn delete_table_model(m: &mut Model) {
    m.table = None;
    m.table_colors = None;
    m.table_fonts = None;
    m.table_bg = None;
    m.shifted_below = 0.0;
}

/// After a structural change or clearing a cell the core re-reads the table, so every empty cell
/// takes its font and colour from the nearest filled cell in its column, or its row, or else the
/// closest filled cell; a cell inheriting from the shaded header takes the body style instead.
fn refresh_empty_styles(m: &mut Model) {
    let Some(grid) = m.table.as_ref() else { return };
    if grid.is_empty() || grid[0].is_empty() {
        return;
    }
    let rows = grid.len();
    let cols = grid[0].len();
    let mut fonts = m.table_fonts.clone().unwrap_or_else(|| vec![vec![CELL_FONT.to_string(); cols]; rows]);
    let mut colors = m.table_colors.clone().unwrap_or_else(|| vec![vec![[0.0; 3]; cols]; rows]);
    let sources: Vec<(usize, usize)> = (0..rows)
        .flat_map(|r| (0..cols).filter(move |&c| !grid[r][c].is_empty()).map(move |c| (r, c)))
        .collect();
    for r in 0..rows {
        for c in 0..cols {
            if !grid[r][c].is_empty() {
                continue;
            }
            if sources.is_empty() {
                fonts[r][c] = CELL_FONT.to_string();
                colors[r][c] = [0.0; 3];
                continue;
            }
            let mut pick: Option<(usize, usize)> = None;
            let mut best = usize::MAX;
            for &(sr, sc) in &sources {
                if sc == c {
                    let d = sr.abs_diff(r);
                    if d < best {
                        best = d;
                        pick = Some((sr, sc));
                    }
                }
            }
            if pick.is_none() {
                best = usize::MAX;
                for &(sr, sc) in &sources {
                    if sr == r {
                        let d = sc.abs_diff(c);
                        if d < best {
                            best = d;
                            pick = Some((sr, sc));
                        }
                    }
                }
            }
            if pick.is_none() {
                let mut best_d = f64::INFINITY;
                let (cx0, cy0) = (c as f64 + 0.5, r as f64 + 0.5);
                for &(sr, sc) in &sources {
                    let d = (cx0 - (sc as f64 + 0.5)).powi(2) + (cy0 - (sr as f64 + 0.5)).powi(2);
                    if d < best_d {
                        best_d = d;
                        pick = Some((sr, sc));
                    }
                }
            }
            if let Some((sr, sc)) = pick {
                let mut font = fonts[sr][sc].clone();
                let mut color = colors[sr][sc];
                if sr == 0 && r != 0 {
                    let mut bd = usize::MAX;
                    for &(br, bc) in &sources {
                        if br != 0 && bc == c {
                            let d = br.abs_diff(r);
                            if d < bd {
                                bd = d;
                                font = fonts[br][bc].clone();
                                color = colors[br][bc];
                            }
                        }
                    }
                }
                fonts[r][c] = font;
                colors[r][c] = color;
            }
        }
    }
    m.table_fonts = Some(fonts);
    m.table_colors = Some(colors);
}

fn is_table_action(action: &Action) -> bool {
    matches!(
        action,
        Action::EditCell { .. }
            | Action::AddRow { .. }
            | Action::DeleteRow { .. }
            | Action::AddCol { .. }
            | Action::DeleteCol { .. }
            | Action::DeleteTable
    )
}

// ---- fixture ----

fn stream(dict: &str, data: &str) -> String {
    format!("<< {dict} /Length {} >>\nstream\n{data}\nendstream", data.len())
}

fn image_obj(pixel: [u8; 3]) -> String {
    let one = String::from_utf8(pixel.to_vec()).unwrap_or_default();
    let data = one.repeat(64);
    stream("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8", &data)
}

fn fx_text_font(c: &mut String, x: f64, baseline_page: f64, size: f64, text: &str, font: &str, color: &str) {
    let py = PAGE_H - baseline_page;
    c.push_str(&format!("BT /{font} {size} Tf {color} {x} {py} Td ({text}) Tj ET\n"));
}

fn fx_text(c: &mut String, x: f64, baseline_page: f64, size: f64, text: &str) {
    fx_text_font(c, x, baseline_page, size, text, "F1", "0 0 0 rg");
}

fn fixture() -> Vec<u8> {
    let mut p0 = String::new();
    p0.push_str("q 100 0 0 80 60 292 cm /ImShared Do Q\n");
    p0.push_str("q 100 0 0 80 300 292 cm /ImSolo Do Q\n");
    fx_text(&mut p0, 60.0, HEADING_BASE, 12.0, HEADING_TEXT);
    p0.push_str(&format!(
        "BT /F1 12 Tf {PARA_LEADING} TL 60 {} Td ({}) Tj T* ({}) Tj T* ({}) Tj ET\n",
        PAGE_H - PARA_BASE[0],
        PARA_LINES[0],
        PARA_LINES[1],
        PARA_LINES[2]
    ));
    p0.push_str(&format!("BT /F1 12 Tf 3 Tr 60 {} Td ({OCR_TEXT}) Tj 0 Tr ET\n", PAGE_H - OCR_BASE));

    let xs = [TABLE_X0, 180.0, 300.0, TABLE_X1];
    let ys = [TABLE_Y0, TABLE_Y0 + TABLE_ROW_H, TABLE_Y0 + 2.0 * TABLE_ROW_H, TABLE_Y0 + 3.0 * TABLE_ROW_H];
    let mut p1 = String::new();
    // Paint-free full-page Form XObject before the table (reproduces issue #1052).
    p1.push_str("q /FmNoop Do Q\n");
    p1.push_str("q 100 0 0 80 420 652 cm /ImShared Do Q\n");
    p1.push_str("0.85 0.85 0.85 rg 60 452 360 30 re f\n");
    p1.push_str("0 0 0 RG 0.75 w\n");
    for y in ys {
        let uy = PAGE_H - y;
        for w in xs.windows(2) {
            p1.push_str(&format!("{} {uy} m {} {uy} l S\n", w[0], w[1]));
        }
    }
    for x in xs {
        for w in ys.windows(2) {
            let uy0 = PAGE_H - w[1];
            let uy1 = PAGE_H - w[0];
            p1.push_str(&format!("{x} {uy0} m {x} {uy1} l S\n"));
        }
    }
    p1.push_str(&format!(
        "0.85 g\nBT /F1 50 Tf 0.7071 0.7071 -0.7071 0.7071 72 211 Tm ({WATERMARK_TEXT}) Tj ET\n"
    ));
    for r in 0..3 {
        for c in 0..3 {
            let rect = [xs[c], ys[r], xs[c + 1], ys[r + 1]];
            let text = format!("R{r}C{c}");
            let baseline = (rect[1] + rect[3]) / 2.0 + CELL_BASELINE_LIFT;
            let font = if r == 1 && c == 2 { "F2" } else { "F1" };
            let color = if r == 1 && c == 1 { "0.1 0.3 0.7 rg" } else { "0 0 0 rg" };
            fx_text_font(&mut p1, rect[0] + CELL_PAD_LEFT, baseline, CELL_SIZE, &text, font, color);
        }
    }
    let footer_py = PAGE_H - FOOTER_BASE;
    p1.push_str(&format!(
        "0 g\nBT /F1 12 Tf 60 {footer_py} Td ({FOOTER_ONE}) Tj 0 -{FOOTER_LEADING} Td ({FOOTER_TWO}) Tj ET\n"
    ));

    let mut p2 = String::new();
    p2.push_str("BT /F1 12 Tf 80 500 Td (ROTATED TEXT) Tj ET\n");
    p2.push_str("q 60 0 0 40 300 600 cm /ImRot Do Q\n");

    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 612 792] /Resources << /Font << /F1 6 0 R /F2 13 0 R >> /XObject << /ImShared 7 0 R /ImSolo 8 0 R /ImRot 9 0 R /FmNoop 14 0 R >> >> >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /Contents 10 0 R >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /Contents 11 0 R >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /Rotate 90 /Contents 12 0 R >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
        image_obj([b'H', b'X', b'Z']),
        image_obj([b'A', b'B', b'C']),
        image_obj([b'Q', b'W', b'E']),
        stream("", &p0),
        stream("", &p1),
        stream("", &p2),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>".to_string(),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << >>", "0 TL q Q\n"),
    ];
    common::pdf(&objs)
}

// ---- reading real PDF state back ----

fn table_geoms(found: Vec<reader_export::TableGeom>) -> Vec<TableGeomIn> {
    found
        .into_iter()
        .map(|t| TableGeomIn {
            rect: t.rect,
            xs: t.xs,
            ys: t.ys,
            spans: t
                .spans
                .into_iter()
                .map(|s| TableSpan { row: s.row, col: s.col, rows: s.rows, cols: s.cols })
                .collect(),
            kind: match t.method {
                TableMethod::Lattice => TableKind::Lattice,
                TableMethod::Hybrid => TableKind::Hybrid,
                TableMethod::Stream => TableKind::Stream,
            },
        })
        .collect()
}

fn parse_markdown_table(text: &str) -> Vec<Vec<String>> {
    let mut rows = Vec::new();
    for line in text.lines() {
        let t = line.trim();
        if !(t.starts_with('|') && t.ends_with('|')) {
            continue;
        }
        let cells: Vec<String> = t.trim_matches('|').split('|').map(|c| c.trim().to_string()).collect();
        if cells.iter().all(|c| !c.is_empty() && c.chars().all(|ch| ch == '-' || ch == ':' || ch == ' ')) {
            continue;
        }
        rows.push(cells);
    }
    rows
}

fn page_content_bytes(ed: &EditDoc, page: usize) -> Result<Vec<u8>, String> {
    let pid = ed.page(page).map_err(|e| e.message)?;
    let pd = ed.get_dict(pid).ok_or_else(|| "the page object is missing".to_string())?;
    let mut out = Vec::new();
    match pd.get(b"Contents").map(|c| ed.resolve(c)) {
        Some(Obj::Array(a)) => {
            for o in a {
                if let Obj::Stream(s) = ed.resolve(&o) {
                    out.extend(ed.stream_decoded(&s).ok_or_else(|| "the page stream can't be decoded".to_string())?);
                    out.push(b'\n');
                }
            }
        }
        Some(Obj::Stream(s)) => {
            out.extend(ed.stream_decoded(&s).ok_or_else(|| "the page stream can't be decoded".to_string())?);
        }
        _ => {}
    }
    Ok(out)
}

/// The saved table page must keep transforms (q, Q, cm) outside every BT..ET block.
fn check_page_stream(ed: &EditDoc, page: usize) -> Result<(), String> {
    let bytes = page_content_bytes(ed, page)?;
    let ops = content::parse(&bytes);
    let mut in_bt = false;
    for op in &ops {
        match op.operator.as_str() {
            "BT" => in_bt = true,
            "ET" => in_bt = false,
            "q" | "Q" | "cm" if in_bt => {
                return Err(format!("{} appears inside a BT..ET block on page {}", op.operator, page + 1));
            }
            _ => {}
        }
    }
    Ok(())
}

fn observe_bytes(bytes: &[u8], check_markdown: bool) -> Result<DocObs, Failure> {
    let ed = ok("reopen-edit", edit::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, None))?;
    let view = ok("reopen-reader", Document::from_bytes(bytes.to_vec(), None))?;
    let pages = ed.page_count();
    if pages > 1 {
        check_page_stream(&ed, 1).map_err(|e| Failure::assert("page1-stream", e))?;
    }
    let mut runs = Vec::new();
    let mut images = Vec::new();
    for p in 0..pages {
        let rs = ok("runs", edit::text::runs(&ed, p))?
            .into_iter()
            .map(|r| RunObs { text: r.text, rect: r.rect, visible: r.visible, color: r.color, font: r.font })
            .collect();
        runs.push(rs);
        let is = ok("images", page_images::list(&ed, p))?.into_iter().map(|im| im.rect).collect();
        images.push(is);
    }
    let mut tables = Vec::new();
    let mut markdown = None;
    if pages > 1 {
        let found = ok("export-tables", reader_export::page_tables(&view, 1, &CancelToken::new()))?;
        let geoms = table_geoms(found);
        let pts = ok("edit-tables", edit::table::page_tables(&ed, 1, geoms, &[]))?;
        for t in pts {
            let mut cells = vec![vec![String::new(); t.cols]; t.rows];
            for c in &t.cells {
                if c.row < t.rows && c.col < t.cols {
                    cells[c.row][c.col] = c.text.clone();
                }
            }
            tables.push(TableObs { rows: t.rows, cols: t.cols, xs: t.geom.xs, ys: t.geom.ys, cells, why: t.why });
        }
        let qualifies = tables.len() == 1
            && tables[0].rows >= 2
            && tables[0].cols >= 2
            && tables[0].cells.iter().all(|r| r.iter().all(|c| !c.is_empty()));
        if check_markdown && qualifies {
            let opts = ExportOptions { format: Format::Markdown, tables: ExportTables::Auto, ..Default::default() };
            let mut out = Vec::new();
            ok("export", reader_export::export(&view, &[1], &opts, None, &CancelToken::new(), &mut out))?;
            let text = String::from_utf8_lossy(&out).into_owned();
            markdown = Some(parse_markdown_table(&text));
        }
    }
    Ok(DocObs {
        pages,
        runs,
        images,
        tables,
        markdown,
        has_shared: has_seq(bytes, SHARED_SEQ),
        has_solo: has_seq(bytes, SOLO_SEQ),
        has_rot: has_seq(bytes, ROT_SEQ),
    })
}

fn written_obs(doc: &EditDoc, check_markdown: bool) -> Result<DocObs, Failure> {
    let bytes = ok("to-bytes", doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, new_file: true, ..Default::default() }))?;
    observe_bytes(&bytes, check_markdown)
}

fn obs_same(a: &DocObs, b: &DocObs) -> Result<(), String> {
    if a.pages != b.pages {
        return Err(format!("page counts differ: live={}, replayed={}", a.pages, b.pages));
    }
    if a.runs.len() != b.runs.len() {
        return Err("run page counts differ".into());
    }
    for (p, (ra, rb)) in a.runs.iter().zip(&b.runs).enumerate() {
        if ra.len() != rb.len() {
            return Err(format!("page {p}: run counts differ: live={}, replayed={}", ra.len(), rb.len()));
        }
        for (x, y) in ra.iter().zip(rb) {
            if x.text != y.text
                || x.visible != y.visible
                || !rect_near(x.rect, y.rect, 1e-5)
                || x.font != y.font
                || (0..3).any(|k| (x.color[k] - y.color[k]).abs() > 1e-4)
            {
                return Err(format!("page {p}: run differs: live={x:?}, replayed={y:?}"));
            }
        }
    }
    let pages = a.images.len().max(b.images.len());
    for p in 0..pages {
        let empty = Vec::new();
        let ia = a.images.get(p).unwrap_or(&empty);
        let ib = b.images.get(p).unwrap_or(&empty);
        if ia.len() != ib.len() {
            return Err(format!("page {p}: image counts differ: live={}, replayed={}", ia.len(), ib.len()));
        }
        for (x, y) in ia.iter().zip(ib) {
            if !rect_near(*x, *y, 1e-5) {
                return Err(format!("page {p}: image rect differs: live={x:?}, replayed={y:?}"));
            }
        }
    }
    if a.tables.len() != b.tables.len() {
        return Err(format!("table counts differ: live={}, replayed={}", a.tables.len(), b.tables.len()));
    }
    for (ta, tb) in a.tables.iter().zip(&b.tables) {
        if ta.rows != tb.rows || ta.cols != tb.cols || ta.cells != tb.cells {
            return Err(format!("table cells differ: live={:?}, replayed={:?}", ta.cells, tb.cells));
        }
        if ta.xs.len() != tb.xs.len()
            || ta.ys.len() != tb.ys.len()
            || ta.xs.iter().zip(&tb.xs).any(|(x, y)| (x - y).abs() > 1e-5)
            || ta.ys.iter().zip(&tb.ys).any(|(x, y)| (x - y).abs() > 1e-5)
        {
            return Err(format!("table geometry differs: live={:?}/{:?}, replayed={:?}/{:?}", ta.xs, ta.ys, tb.xs, tb.ys));
        }
    }
    if a.markdown != b.markdown {
        return Err(format!("markdown table differs: live={:?}, replayed={:?}", a.markdown, b.markdown));
    }
    if (a.has_shared, a.has_solo, a.has_rot) != (b.has_shared, b.has_solo, b.has_rot) {
        return Err("image byte presence differs from replay".into());
    }
    Ok(())
}

/// Replay `doc.history()` onto a fresh open of `file`, save it whole, and check that the reopened
/// result matches the live document's saved result, overlay flags, root/info presence and save
/// plan.
fn replay_check(file: &Path, doc: &EditDoc, live: &DocObs) -> Result<(), String> {
    let mut fresh = open_file(file).map_err(|f| f.message)?;
    for op in doc.history() {
        fresh.apply(op.clone()).map_err(|e| format!("replay apply: {e}"))?;
    }
    let replayed = written_obs(&fresh, false).map_err(|f| format!("{}: {}", f.name.unwrap_or_default(), f.message))?;
    obs_same(live, &replayed)?;
    if doc.has_overlay() != fresh.has_overlay() {
        return Err(format!("has_overlay differs: live={}, replayed={}", doc.has_overlay(), fresh.has_overlay()));
    }
    if doc.info_ref().is_some() != fresh.info_ref().is_some() {
        return Err(format!("info_ref presence differs: live={:?}, replayed={:?}", doc.info_ref(), fresh.info_ref()));
    }
    if doc.root().is_some() != fresh.root().is_some() {
        return Err(format!("root presence differs: live={:?}, replayed={:?}", doc.root(), fresh.root()));
    }
    let ra = doc.save_to(&mut Vec::new(), &SaveOptions::default()).map_err(|e| format!("save live: {e}"))?;
    let rb = fresh.save_to(&mut Vec::new(), &SaveOptions::default()).map_err(|e| format!("save replay: {e}"))?;
    if (&ra.mode, &ra.reason, ra.objects) != (&rb.mode, &rb.reason, rb.objects) {
        return Err(format!("save plan differs: live=({}, {}, {}), replayed=({}, {}, {})", ra.mode, ra.reason, ra.objects, rb.mode, rb.reason, rb.objects));
    }
    Ok(())
}

fn alpha_any(b: &Bitmap, rect: [f64; 4]) -> bool {
    let x0 = (rect[0].floor().max(0.0) as u32).min(b.width);
    let y0 = (rect[1].floor().max(0.0) as u32).min(b.height);
    let x1 = (rect[2].ceil().max(0.0) as u32).min(b.width);
    let y1 = (rect[3].ceil().max(0.0) as u32).min(b.height);
    for y in y0..y1 {
        for x in x0..x1 {
            if b.data[((y * b.width + x) * 4 + 3) as usize] > 0 {
                return true;
            }
        }
    }
    false
}

fn alpha_outside(b: &Bitmap, rect: [f64; 4]) -> bool {
    let r = [rect[0] - 2.0, rect[1] - 2.0, rect[2] + 2.0, rect[3] + 2.0];
    for y in 0..b.height {
        for x in 0..b.width {
            if b.data[((y * b.width + x) * 4 + 3) as usize] == 0 {
                continue;
            }
            let p = [x as f64, y as f64, x as f64 + 1.0, y as f64 + 1.0];
            let inside = p[0] >= r[0] && p[1] >= r[1] && p[2] <= r[2] && p[3] <= r[3];
            if !inside {
                return true;
            }
        }
    }
    false
}

fn render(doc: &Document, page: usize) -> Result<Bitmap, String> {
    doc.render(&RenderRequest { annotations: false, background: [0, 0, 0, 0], ..RenderRequest::page(page, 1.0) }, &CancelToken::new())
        .map_err(|e| format!("render page {page}: {e}"))
}

impl Session {
    fn view(&self) -> Result<Document, Failure> {
        if self.doc.history().is_empty() {
            return Ok(self.base.clone());
        }
        ok("overlay", self.doc.overlay().and_then(|o| self.base.with_overlay(o)))
    }

    fn image_id(&self, which: ImgId) -> &str {
        match which {
            ImgId::Shared => &self.shared_id,
            ImgId::Solo => &self.solo_id,
            ImgId::Rot => &self.rot_id,
        }
    }

    fn find_image(&self, page: usize, which: ImgId) -> Result<(usize, [f64; 4]), String> {
        let list = page_images::list(&self.doc, page).map_err(|e| e.message)?;
        let id = self.image_id(which);
        list.iter()
            .find(|im| im.object.as_deref() == Some(id))
            .map(|im| (im.index, im.rect))
            .ok_or_else(|| format!("page {} shows no image {which:?}", page + 1))
    }

    fn apply_edit(&mut self, op: Op) -> Result<OpResult, String> {
        let old_geom = self.geom.clone();
        match self.doc.apply(op) {
            Ok(res) => {
                self.undo_geoms.push(old_geom);
                self.redo_geoms.clear();
                if let OpResult::Table { table, .. } = &res {
                    self.geom = table.as_ref().map(|t| t.geom.clone());
                }
                Ok(res)
            }
            Err(e) => Err(e.message),
        }
    }

    fn apply_table(&mut self, op: Op) -> Result<f64, Reply> {
        match self.apply_edit(op) {
            Ok(OpResult::Table { table, .. }) => Ok(table.map_or(0.0, |t| t.shifted_below)),
            Ok(_) => Err(Reply::Refused("table edit returned no table".into())),
            Err(m) => Err(Reply::Refused(m)),
        }
    }

    fn lift_check(&self, page: usize, target: LiftTarget, rect: [f64; 4]) -> Result<Reply, Failure> {
        let l = match edit::lift(&self.doc, page, &target) {
            Ok(l) => l,
            Err(e) => return Ok(Reply::Refused(e.message)),
        };
        let live_view = self.view()?;
        let under_view = ok("overlay-under", self.base.with_overlay(l.under))?;
        let ink_view = ok("overlay-ink", self.base.with_overlay(l.ink))?;
        let live = ok("render-live", render(&live_view, page))?;
        let under = ok("render-under", render(&under_view, page))?;
        let ink = ok("render-ink", render(&ink_view, page))?;
        let ink_inside = alpha_any(&ink, rect);
        let ink_outside = alpha_outside(&ink, rect);
        let under_cleared = !alpha_any(&under, rect);
        let under_changed = under.data != live.data;
        Ok(Reply::Lifted { ink_inside, ink_outside, under_cleared, under_changed })
    }

    fn table_geom(&self) -> Option<TableGeomIn> {
        self.geom.clone()
    }

    fn paragraph_lines(&self) -> Result<Vec<[f64; 4]>, String> {
        let runs = edit::text::runs(&self.doc, 0).map_err(|e| e.message)?;
        let mut lines: Vec<[f64; 4]> = runs
            .iter()
            .filter(|r| r.visible && r.text != HEADING_TEXT)
            .map(|r| r.rect)
            .collect();
        lines.sort_by(|a, b| a[1].total_cmp(&b[1]).then(a[0].total_cmp(&b[0])));
        Ok(lines)
    }

    fn heading_run(&self) -> Result<Option<(usize, [f64; 4])>, String> {
        let runs = edit::text::runs(&self.doc, 0).map_err(|e| e.message)?;
        Ok(runs.into_iter().find(|r| r.visible && r.text == HEADING_TEXT).map(|r| (r.index, r.rect)))
    }
}

pub struct SessionHost;

impl Host for SessionHost {
    type App = Session;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let dir = common::trial_dir(ctx, "direct-editing")?;
        let file = dir.join("doc.pdf");
        let bytes = fixture();
        std::fs::write(&file, &bytes).map_err(|e| Failure::assert("tmp", e.to_string()))?;
        let doc = open_file(&file)?;
        let base = ok("reader", Document::from_bytes(bytes, None))?;
        let p0 = ok("images", page_images::list(&doc, 0))?;
        let p1 = ok("images", page_images::list(&doc, 1))?;
        let p2 = ok("images", page_images::list(&doc, 2))?;
        let shared_id = p0.first().and_then(|im| im.object.clone()).ok_or_else(|| Failure::assert("fixture", "page 0 lacks the shared image"))?;
        let solo_id = p0.get(1).and_then(|im| im.object.clone()).ok_or_else(|| Failure::assert("fixture", "page 0 lacks the solo image"))?;
        let rot_id = p2.first().and_then(|im| im.object.clone()).ok_or_else(|| Failure::assert("fixture", "page 2 lacks the rotated image"))?;
        let shared1 = p1.first().and_then(|im| im.object.clone());
        if shared1.as_deref() != Some(shared_id.as_str()) {
            return Err(Failure::assert("fixture", format!("page 1's shared image object {shared1:?} differs from page 0's {shared_id}")));
        }
        let bug = |name: &str| ctx.bug.as_deref() == Some(name);
        let geom = Some(TableGeomIn {
            rect: [TABLE_X0, TABLE_Y0, TABLE_X1, TABLE_Y0 + 3.0 * TABLE_ROW_H],
            xs: vec![60.0, 180.0, 300.0, 420.0],
            ys: vec![TABLE_Y0, TABLE_Y0 + TABLE_ROW_H, TABLE_Y0 + 2.0 * TABLE_ROW_H, TABLE_Y0 + 3.0 * TABLE_ROW_H],
            spans: vec![],
            kind: TableKind::Lattice,
        });
        Ok(Session {
            doc,
            base,
            file,
            dir,
            shared_bug: bug(BUG),
            text_move_bug: bug(BUG_TEXT_MOVE),
            text_delete_bug: bug(BUG_TEXT_DELETE),
            reflow_bug: bug(BUG_REFLOW),
            table_row_bug: bug(BUG_TABLE_ROW),
            table_cell_bug: bug(BUG_TABLE_CELL),
            table_noop_form_bug: bug(BUG_TABLE_NOOP_FORM),
            undo_bug: bug(BUG_UNDO),
            geom,
            undo_geoms: Vec::new(),
            redo_geoms: Vec::new(),
            shared_id,
            solo_id,
            rot_id,
            calls: 0,
        })
    }

    fn act(&self, app: &mut Session, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.calls += 1;
        match action {
            Action::MoveHeading { dx, dy } => {
                let Some((index, _)) = app.heading_run().map_err(|e| Failure::assert("heading", e))? else {
                    return Ok(Reply::Refused("page 0 shows no heading".into()));
                };
                let delta = if app.text_move_bug { [dx / 2.0, dy] } else { [dx, dy] };
                match app.apply_edit(Op::MoveText { page: 0, target: TextTarget::Run(index), delta }) {
                    Ok(_) => {}
                    Err(m) => return Ok(Reply::Refused(m)),
                }
            }
            Action::DeleteHeading => {
                let Some((index, _)) = app.heading_run().map_err(|e| Failure::assert("heading", e))? else {
                    return Ok(Reply::Refused("page 0 shows no heading".into()));
                };
                if app.text_delete_bug {
                    return Ok(Reply::Done);
                }
                match app.apply_edit(Op::DeleteText { page: 0, target: TextTarget::Run(index) }) {
                    Ok(_) => {}
                    Err(m) => return Ok(Reply::Refused(m)),
                }
            }
            Action::MovePara { dx, dy } => {
                let lines = app.paragraph_lines().map_err(|e| Failure::assert("para", e))?;
                if lines.is_empty() {
                    return Ok(Reply::Refused("page 0 shows no paragraph".into()));
                }
                let delta = if app.text_move_bug { [dx / 2.0, dy] } else { [dx, dy] };
                match app.apply_edit(Op::MoveText { page: 0, target: TextTarget::Block(lines), delta }) {
                    Ok(_) => {}
                    Err(m) => return Ok(Reply::Refused(m)),
                }
            }
            Action::ReflowPara { width } => {
                let lines = app.paragraph_lines().map_err(|e| Failure::assert("para", e))?;
                if lines.is_empty() {
                    return Ok(Reply::Refused("page 0 shows no paragraph".into()));
                }
                if app.reflow_bug {
                    return Ok(Reply::Done);
                }
                let left = lines.iter().map(|r| r[0]).fold(f64::INFINITY, f64::min);
                let op = Op::ReflowText { page: 0, lines, x: [left, left + width], grow: Grow::Push };
                match app.apply_edit(op) {
                    Ok(_) => {}
                    Err(m) => return Ok(Reply::Refused(m)),
                }
            }
            Action::DeletePara => {
                let lines = app.paragraph_lines().map_err(|e| Failure::assert("para", e))?;
                if lines.is_empty() {
                    return Ok(Reply::Refused("page 0 shows no paragraph".into()));
                }
                if app.text_delete_bug {
                    return Ok(Reply::Done);
                }
                match app.apply_edit(Op::DeleteText { page: 0, target: TextTarget::Block(lines) }) {
                    Ok(_) => {}
                    Err(m) => return Ok(Reply::Refused(m)),
                }
            }
            Action::MoveRotText { dx, dy } => {
                let runs = edit::text::runs(&app.doc, 2).map_err(|e| Failure::assert("rot-text", e.message))?;
                let Some(run) = runs.into_iter().find(|r| r.visible && r.text == ROT_TEXT) else {
                    return Ok(Reply::Refused("page 2 shows no rotated text".into()));
                };
                let delta = if app.text_move_bug { [dx / 2.0, dy] } else { [dx, dy] };
                match app.apply_edit(Op::MoveText { page: 2, target: TextTarget::Run(run.index), delta }) {
                    Ok(_) => {}
                    Err(m) => return Ok(Reply::Refused(m)),
                }
            }
            Action::MoveImage { page, which, dx, dy } => {
                let (index, r) = match app.find_image(page, which) {
                    Ok(v) => v,
                    Err(m) => return Ok(Reply::Refused(m)),
                };
                let rect = shift_rect(r, dx, dy);
                match app.apply_edit(Op::MovePageImage { page, index, rect }) {
                    Ok(_) => {}
                    Err(m) => return Ok(Reply::Refused(m)),
                }
            }
            Action::ResizeImage { page, which, w, h, aspect: _ } => {
                let (index, r) = match app.find_image(page, which) {
                    Ok(v) => v,
                    Err(m) => return Ok(Reply::Refused(m)),
                };
                let rect = [r[0], r[1], r[0] + w, r[1] + h];
                match app.apply_edit(Op::MovePageImage { page, index, rect }) {
                    Ok(_) => {}
                    Err(m) => return Ok(Reply::Refused(m)),
                }
            }
            Action::DeleteImage { page, which } => {
                let (index, _) = match app.find_image(page, which) {
                    Ok(v) => v,
                    Err(m) => return Ok(Reply::Refused(m)),
                };
                match app.apply_edit(Op::RemovePageImage { page, index }) {
                    Ok(_) => {}
                    Err(m) => return Ok(Reply::Refused(m)),
                }
                if app.shared_bug
                    && page == 0
                    && which == ImgId::Shared
                    && let Ok((other, _)) = app.find_image(1, ImgId::Shared)
                {
                    let _ = app.apply_edit(Op::RemovePageImage { page: 1, index: other });
                }
            }
            Action::CheckLiftText { which } => {
                let (page, target, rect) = match which {
                    TextId::Heading => {
                        let Some((index, rect)) = app.heading_run().map_err(|e| Failure::assert("heading", e))? else {
                            return Ok(Reply::Refused("page 0 shows no heading".into()));
                        };
                        (0, LiftTarget::Text(TextTarget::Run(index)), rect)
                    }
                    TextId::Para => {
                        let lines = app.paragraph_lines().map_err(|e| Failure::assert("para", e))?;
                        if lines.is_empty() {
                            return Ok(Reply::Refused("page 0 shows no paragraph".into()));
                        }
                        let rect = lines.iter().skip(1).fold(lines[0], |a, b| union_rect(a, *b));
                        (0, LiftTarget::Text(TextTarget::Block(lines)), rect)
                    }
                    TextId::RotText => {
                        let runs = edit::text::runs(&app.doc, 2).map_err(|e| Failure::assert("rot-text", e.message))?;
                        let Some(run) = runs.into_iter().find(|r| r.visible && r.text == ROT_TEXT) else {
                            return Ok(Reply::Refused("page 2 shows no rotated text".into()));
                        };
                        (2, LiftTarget::Text(TextTarget::Run(run.index)), run.rect)
                    }
                };
                return app.lift_check(page, target, rect);
            }
            Action::CheckLiftImage { page, which } => {
                let (index, rect) = match app.find_image(page, which) {
                    Ok(v) => v,
                    Err(m) => return Ok(Reply::Refused(m)),
                };
                return app.lift_check(page, LiftTarget::Image(index), rect);
            }
            Action::EditCell { row, col, val } => {
                let Some(geom) = app.table_geom() else {
                    return Ok(Reply::Refused("page 1 shows no table".into()));
                };
                if app.table_noop_form_bug {
                    return Ok(Reply::Refused("This table is drawn inside a reusable form, so it can't be edited yet.".into()));
                }
                if app.table_cell_bug {
                    return Ok(Reply::Table { shifted_below: 0.0 });
                }
                let op = Op::EditCell { page: 1, table: geom, row, col, text: val };
                let shifted_below = match app.apply_table(op) {
                    Ok(v) => v,
                    Err(r) => return Ok(r),
                };
                return Ok(Reply::Table { shifted_below });
            }
            Action::AddRow { at } => {
                let Some(geom) = app.table_geom() else {
                    return Ok(Reply::Refused("page 1 shows no table".into()));
                };
                let op = Op::EditTable { page: 1, table: geom, change: TableChange::AddRow { at } };
                let shifted_below = match app.apply_table(op) {
                    Ok(v) => v,
                    Err(r) => return Ok(r),
                };
                return Ok(Reply::Table { shifted_below });
            }
            Action::DeleteRow { row } => {
                let Some(geom) = app.table_geom() else {
                    return Ok(Reply::Refused("page 1 shows no table".into()));
                };
                let target = if app.table_row_bug && row > 0 { 0 } else { row };
                let op = Op::EditTable { page: 1, table: geom, change: TableChange::DeleteRow { row: target } };
                let shifted_below = match app.apply_table(op) {
                    Ok(v) => v,
                    Err(r) => return Ok(r),
                };
                return Ok(Reply::Table { shifted_below });
            }
            Action::AddCol { at } => {
                let Some(geom) = app.table_geom() else {
                    return Ok(Reply::Refused("page 1 shows no table".into()));
                };
                let op = Op::EditTable { page: 1, table: geom, change: TableChange::AddColumn { at } };
                let shifted_below = match app.apply_table(op) {
                    Ok(v) => v,
                    Err(r) => return Ok(r),
                };
                return Ok(Reply::Table { shifted_below });
            }
            Action::DeleteCol { col } => {
                let Some(geom) = app.table_geom() else {
                    return Ok(Reply::Refused("page 1 shows no table".into()));
                };
                let op = Op::EditTable { page: 1, table: geom, change: TableChange::DeleteColumn { col } };
                let shifted_below = match app.apply_table(op) {
                    Ok(v) => v,
                    Err(r) => return Ok(r),
                };
                return Ok(Reply::Table { shifted_below });
            }
            Action::DeleteTable => {
                let Some(geom) = app.table_geom() else {
                    return Ok(Reply::Refused("page 1 shows no table".into()));
                };
                let op = Op::EditTable { page: 1, table: geom, change: TableChange::DeleteTable };
                let shifted_below = match app.apply_table(op) {
                    Ok(v) => v,
                    Err(r) => return Ok(r),
                };
                return Ok(Reply::Table { shifted_below });
            }
            Action::Undo => {
                if app.undo_bug {
                    if app.doc.can_undo() {
                        if let Err(e) = app.doc.undo_many(2) {
                            return Ok(Reply::Refused(e.message));
                        }
                        for _ in 0..2 {
                            if let Some(prev) = app.undo_geoms.pop() {
                                let cur = app.geom.clone();
                                app.redo_geoms.push(cur);
                                app.geom = prev;
                            }
                        }
                    }
                } else {
                    let cur = app.geom.clone();
                    match app.doc.undo() {
                        Ok(()) => {
                            if let Some(prev) = app.undo_geoms.pop() {
                                app.redo_geoms.push(cur);
                                app.geom = prev;
                            }
                        }
                        Err(e) => return Ok(Reply::Refused(e.message)),
                    }
                }
            }
            Action::Redo => {
                let cur = app.geom.clone();
                match app.doc.redo() {
                    Ok(()) => {
                        app.undo_geoms.push(cur);
                        if let Some(next) = app.redo_geoms.pop() {
                            app.geom = next;
                        }
                    }
                    Err(e) => return Ok(Reply::Refused(e.message)),
                }
            }
            Action::SaveCopy { incremental } => {
                let out = app.dir.join(format!("copy-{}.pdf", app.calls));
                let mode = if incremental { SaveMode::Incremental } else { SaveMode::Rewrite };
                return match app.doc.save(&out, false, &SaveOptions { mode, ..Default::default() }) {
                    Ok(r) => {
                        let bytes = ok("read-copy", std::fs::read(&out))?;
                        let obs = observe_bytes(&bytes, true)?;
                        Ok(Reply::Saved { mode: r.mode, obs })
                    }
                    Err(e) => Ok(Reply::Refused(e.message)),
                };
            }
            Action::Crash => {
                let j = Journal::of(&app.doc, 0).map_err(|e| Failure::assert("journal", e.message))?;
                let jdir = app.dir.join("journals");
                let path = j.write(&jdir).map_err(|e| Failure::assert("journal-write", e.to_string()))?;
                let back = Journal::read(&path).map_err(|e| Failure::assert("journal-read", e.to_string()))?;
                if !matches!(back.fit(), Fit::Same) {
                    return Err(Failure::assert("journal-fits", "the unchanged file doesn't fit its journal".to_string()));
                }
                let mut doc = back.open(None).map_err(|e| Failure::assert("journal-open", e.to_string()))?;
                let (n, err) = back.replay(&mut doc);
                if let Some(e) = err {
                    return Err(Failure::assert("journal-replays", format!("stopped after {n}: {e}")));
                }
                app.doc = doc;
                app.redo_geoms.clear();
                let _ = std::fs::remove_file(&path);
                return Ok(Reply::Replayed(n));
            }
        }
        Ok(Reply::Done)
    }

    fn observe(&self, app: &Session, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| -> Result<Shown, Failure> {
            let obs = written_obs(&app.doc, false)?;
            let replay = replay_check(&app.file, &app.doc, &obs);
            Ok(Shown {
                obs,
                replay,
                can_undo: app.doc.can_undo(),
                can_redo: app.doc.can_redo(),
                history: app.doc.history().len(),
            })
        })();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, app: Session, _ctx: &HostCtx) {
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

fn cell_color(m: &Model, row: usize, col: usize) -> [f32; 3] {
    m.table_colors
        .as_ref()
        .and_then(|g| g.get(row))
        .and_then(|r| r.get(col))
        .copied()
        .unwrap_or([0.0; 3])
}

fn cell_font(m: &Model, row: usize, col: usize) -> &str {
    m.table_fonts
        .as_ref()
        .and_then(|g| g.get(row))
        .and_then(|r| r.get(col))
        .map(|s| s.as_str())
        .unwrap_or(CELL_FONT)
}

fn compare_table(m: &Model, obs: &DocObs, require_markdown: bool) -> Result<(), String> {
    let rs = obs.runs.get(1).ok_or("missing page 1 runs")?;
    let mut expected_runs = vec![FOOTER_ONE.to_string(), FOOTER_TWO.to_string(), WATERMARK_TEXT.to_string()];
    if let Some(grid) = &m.table {
        for row in grid {
            for c in row {
                if !c.is_empty() {
                    expected_runs.push(c.clone());
                }
            }
        }
    }
    let mut actual_runs: Vec<String> = rs.iter().filter(|r| r.visible).map(|r| r.text.clone()).collect();
    expected_runs.sort();
    actual_runs.sort();
    if actual_runs != expected_runs {
        return Err(format!("page 1 visible runs differ: expected={expected_runs:?}, actual={actual_runs:?}"));
    }
    let footer1 = rs.iter().find(|r| r.visible && r.text == FOOTER_ONE).ok_or("page 1 lost its first footer line")?;
    let footer2 = rs.iter().find(|r| r.visible && r.text == FOOTER_TWO).ok_or("page 1 lost its second footer line")?;
    let want1 = footer_rect_at(FOOTER_ONE, m.footer_y);
    let want2 = footer_rect_at(FOOTER_TWO, m.footer_y + FOOTER_LEADING);
    if !rect_near(footer1.rect, want1, 0.5) {
        return Err(format!("page 1 first footer line moved: {:?} vs {:?}", footer1.rect, want1));
    }
    if !rect_near(footer2.rect, want2, 0.5) {
        return Err(format!("page 1 second footer line moved: {:?} vs {:?}", footer2.rect, want2));
    }
    if ((footer2.rect[1] - footer1.rect[1]) - FOOTER_LEADING).abs() > 0.5 {
        return Err(format!("page 1 footer lines overprint: {:?} vs {:?}", footer1.rect, footer2.rect));
    }
    let watermark = rs.iter().find(|r| r.visible && r.text == WATERMARK_TEXT).ok_or("page 1 lost its diagonal watermark")?;
    if (0..3).any(|k| (watermark.color[k] - WATERMARK_COLOR[k]).abs() > 0.02) {
        return Err(format!("page 1 watermark color changed: {:?}", watermark.color));
    }
    match &m.table {
        None => {
            if !obs.tables.is_empty() {
                return Err(format!("page 1 still detects a table after deletion: {:?}", obs.tables));
            }
            if obs.markdown.is_some() {
                return Err("page 1 still exports a Markdown table after deletion".into());
            }
        }
        Some(grid) => {
            let rows = grid.len();
            let cols = grid[0].len();
            let all_filled = grid.iter().all(|r| r.iter().all(|c| !c.is_empty()));
            let exact = rows >= 2 && cols >= 2 && all_filled;
            if obs.tables.is_empty() {
                if exact {
                    return Err(format!("page 1 table wasn't detected: expected {rows}x{cols}"));
                }
            } else {
                if obs.tables.len() != 1 {
                    return Err(format!("page 1 detects {} tables, expected 1", obs.tables.len()));
                }
                let t = &obs.tables[0];
                if let Some(why) = &t.why {
                    return Err(format!("page 1 table falsely refused editability: {why}"));
                }
                if t.rows != rows || t.cols != cols {
                    return Err(format!("table is {}x{}, expected {rows}x{cols}", t.rows, t.cols));
                }
                let (xs, ys) = table_geometry(rows, cols);
                if t.xs.len() != xs.len() || t.ys.len() != ys.len() {
                    return Err(format!("table edges have wrong length: {:?}/{:?}", t.xs, t.ys));
                }
                for (i, (a, b)) in t.xs.iter().zip(&xs).enumerate() {
                    if (a - b).abs() > 0.7 {
                        return Err(format!("table xs[{i}] = {a}, expected {b}"));
                    }
                }
                for (i, (a, b)) in t.ys.iter().zip(&ys).enumerate() {
                    if (a - b).abs() > 0.7 {
                        return Err(format!("table ys[{i}] = {a}, expected {b}"));
                    }
                }
                if t.cells != *grid {
                    return Err(format!("table cells differ: actual={:?}, expected={:?}", t.cells, grid));
                }
                // Every cell's run stays at its exact cell position, in its cell's color and font.
                let mut wanted: Vec<(String, f64, f64, [f32; 3], String)> = Vec::new();
                for (r, row) in grid.iter().enumerate() {
                    for (c, text) in row.iter().enumerate() {
                        if text.is_empty() {
                            continue;
                        }
                        let baseline = (ys[r] + ys[r + 1]) / 2.0 + CELL_BASELINE_LIFT;
                        wanted.push((
                            text.clone(),
                            xs[c] + CELL_PAD_LEFT,
                            baseline - CELL_TOP,
                            cell_color(m, r, c),
                            cell_font(m, r, c).to_string(),
                        ));
                    }
                }
                let actual_cells: Vec<&RunObs> = rs
                    .iter()
                    .filter(|r| r.visible && r.text != FOOTER_ONE && r.text != FOOTER_TWO && r.text != WATERMARK_TEXT)
                    .collect();
                if actual_cells.len() != wanted.len() {
                    return Err(format!("page 1 has {} cell runs, expected {}", actual_cells.len(), wanted.len()));
                }
                let mut used = vec![false; wanted.len()];
                for a in actual_cells {
                    let hit = wanted.iter().enumerate().position(|(i, (text, x0, y0, _, _))| {
                        !used[i] && a.text == *text && (a.rect[0] - x0).abs() <= 0.5 && (a.rect[1] - y0).abs() <= 0.5
                    });
                    let Some(i) = hit else {
                        let near_text: Vec<_> = wanted
                            .iter()
                            .filter(|(text, _, _, _, _)| *text == a.text)
                            .map(|(_, x0, y0, _, _)| format!("({x0:.2}, {y0:.2})"))
                            .collect();
                        return Err(format!("page 1 cell run {:?} at ({:.2}, {:.2}) isn't where the model expects: {near_text:?}", a.text, a.rect[0], a.rect[1]));
                    };
                    used[i] = true;
                    let (text, _, _, color, font) = &wanted[i];
                    if (0..3).any(|k| (a.color[k] - color[k]).abs() > 0.02) {
                        return Err(format!("page 1 cell run {text:?} color {:?} != expected {color:?}", a.color));
                    }
                    if a.font != *font {
                        return Err(format!("page 1 cell run {text:?} font {:?} != expected {font:?}", a.font));
                    }
                }
            }
            if exact {
                match &obs.markdown {
                    None if require_markdown => return Err("Markdown export didn't re-detect the non-empty table".into()),
                    None => {}
                    Some(rows_md) => {
                        if rows_md != grid {
                            return Err(format!("Markdown table differs: actual={rows_md:?}, expected={grid:?}"));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

fn compare_obs(m: &Model, obs: &DocObs, rewritten: bool, require_markdown: bool) -> Result<(), String> {
    if obs.pages != 3 {
        return Err(format!("document has {} pages, expected 3", obs.pages));
    }
    let runs0 = obs.runs.first().ok_or("missing page 0 runs")?;
    let invisible: Vec<&RunObs> = runs0.iter().filter(|r| !r.visible).collect();
    if invisible.len() != 1 || invisible[0].text != OCR_TEXT || !rect_near(invisible[0].rect, ocr_rect(), 0.5) {
        return Err(format!("page 0 invisible OCR run wrong: {invisible:?}"));
    }
    let mut visible0: Vec<&RunObs> = runs0.iter().filter(|r| r.visible).collect();
    if let Some(h) = &m.heading {
        let found: Vec<&RunObs> = visible0.iter().filter(|r| r.text == h.text).copied().collect();
        if found.len() != 1 {
            return Err(format!("page 0 heading {HEADING_TEXT:?} found {} times", found.len()));
        }
        if !rect_near(found[0].rect, h.rect, 0.5) {
            return Err(format!("page 0 heading rect {:?} != expected {:?}", found[0].rect, h.rect));
        }
        visible0.retain(|r| r.text != h.text);
    } else if visible0.iter().any(|r| r.text == HEADING_TEXT) {
        return Err("page 0 heading still visible after deletion".into());
    }
    visible0.sort_by(|a, b| a.rect[1].total_cmp(&b.rect[1]).then(a.rect[0].total_cmp(&b.rect[0])));
    match &m.para {
        None => {
            if !visible0.is_empty() {
                return Err(format!("page 0 still has visible text after paragraph deletion: {:?}", visible0.iter().map(|r| &r.text).collect::<Vec<_>>()));
            }
        }
        Some(p) => {
            let lines = para_lines(p);
            let rects = para_line_rects(p);
            if visible0.len() != lines.len() {
                return Err(format!("page 0 has {} paragraph runs, expected {} ({lines:?})", visible0.len(), lines.len()));
            }
            for (r, (text, rect)) in visible0.iter().zip(lines.iter().zip(&rects)) {
                if &r.text != text {
                    return Err(format!("page 0 paragraph line text {:?} != expected {:?}", r.text, text));
                }
                if !rect_near([r.rect[0], r.rect[1], 0.0, r.rect[3]], [rect[0], rect[1], 0.0, rect[3]], 0.5) || (r.rect[2] - rect[2]).abs() > 1.2 {
                    return Err(format!("page 0 paragraph line rect {:?} != expected {:?} for {text:?}", r.rect, rect));
                }
            }
        }
    }
    let runs2 = obs.runs.get(2).ok_or("missing page 2 runs")?;
    match &m.rot_text {
        None => {
            if runs2.iter().any(|r| r.visible) {
                return Err("page 2 has unexpected visible text".into());
            }
        }
        Some(rt) => {
            let visible2: Vec<&RunObs> = runs2.iter().filter(|r| r.visible).collect();
            if visible2.len() != 1 || visible2[0].text != rt.text {
                return Err(format!("page 2 visible runs differ: {:?}", visible2));
            }
            if !rect_near(visible2[0].rect, rt.rect, 0.7) {
                return Err(format!("page 2 rotated text rect {:?} != expected {:?}", visible2[0].rect, rt.rect));
            }
        }
    }
    compare_table(m, obs, require_markdown)?;
    for page in 0..3 {
        let expected: Vec<[f64; 4]> = m.images.iter().filter(|im| im.page == page).filter_map(|im| im.rect).collect();
        let actual = obs.images.get(page).cloned().unwrap_or_default();
        if expected.len() != actual.len() {
            return Err(format!("page {page} has {} images, expected {} ({expected:?} vs {actual:?})", actual.len(), expected.len()));
        }
        for (i, (a, e)) in actual.iter().zip(&expected).enumerate() {
            if !rect_near(*a, *e, 0.4) {
                return Err(format!("page {page} image {i} rect {a:?} != expected {e:?}"));
            }
        }
    }
    let shared_used = m.images.iter().any(|im| im.which == ImgId::Shared && im.rect.is_some());
    let solo_used = m.images.iter().any(|im| im.which == ImgId::Solo && im.rect.is_some());
    let rot_used = m.images.iter().any(|im| im.which == ImgId::Rot && im.rect.is_some());
    if shared_used && !obs.has_shared {
        return Err("shared image XObject is missing from the saved file while a page still draws it".into());
    }
    if solo_used && !obs.has_solo {
        return Err("solo image XObject is missing from the saved file while page 0 still draws it".into());
    }
    if rot_used && !obs.has_rot {
        return Err("rotated page's image XObject is missing from the saved file while page 2 still draws it".into());
    }
    if rewritten && !shared_used && obs.has_shared {
        return Err("shared image XObject stayed in the rewritten file after both pages stopped drawing it".into());
    }
    if rewritten && !solo_used && obs.has_solo {
        return Err("solo image XObject stayed in the rewritten file after page 0 stopped drawing it".into());
    }
    if rewritten && !rot_used && obs.has_rot {
        return Err("rotated page's image XObject stayed in the rewritten file after page 2 stopped drawing it".into());
    }
    Ok(())
}

fn fits_region(page: usize, r: [f64; 4], min_x: f64, min_y: f64, max_x: f64, max_y: f64) -> bool {
    let (pw, ph) = if page == 2 { (PAGE_H, PAGE_W) } else { (PAGE_W, PAGE_H) };
    r[0] >= min_x && r[1] >= min_y && r[2] <= max_x.min(pw) && r[3] <= max_y.min(ph) && r[2] > r[0] + 1.0 && r[3] > r[1] + 1.0
}

fn fits_image_region(m: &Model, page: usize, which: ImgId, r: [f64; 4]) -> bool {
    let (min_x, min_y, max_x, max_y) = match page {
        0 => (20.0, 300.0, 580.0, 620.0),
        1 => (20.0, 15.0, 580.0, 190.0),
        2 => (570.0, 20.0, 780.0, 590.0),
        _ => return false,
    };
    if !fits_region(page, r, min_x, min_y, max_x, max_y) {
        return false;
    }
    for other in &m.images {
        if other.page == page && other.which != which
            && let Some(o) = other.rect
            && overlaps(r, o, 12.0)
        {
            return false;
        }
    }
    true
}

pub struct DirectEditingTest;

impl Test for DirectEditingTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "direct-editing".into(),
            description: Some("Direct page editing: text runs and paragraphs moved, deleted and re-flowed; page images moved, resized and deleted (including a shared image XObject and a rotated page); lattice table cells and rows/columns edited; lifts, undo/redo, save copies and journal recovery".into()),
            max_steps: Some(20),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, SessionHost)
    }

    fn state(&self) -> State {
        State { model: initial_model(), undo: Vec::new(), redo: Vec::new(), pending_redo: Vec::new(), expect_refuse: false }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let m = &s.model;
        let mut c = Vec::new();
        let step = s.undo.len() as u64;
        if let Some(h) = &m.heading {
            for (dx, dy) in [(-15.0, 0.0), (15.0, 0.0), (0.0, -10.0), (0.0, 10.0)] {
                let r = shift_rect(h.rect, dx, dy);
                if r[0] >= 20.0 && r[2] <= 520.0 && r[1] >= 15.0 && r[3] <= 78.0 {
                    c.push(Choice::exact(Action::MoveHeading { dx, dy }).weight(2));
                }
            }
            c.push(Choice::exact(Action::DeleteHeading));
            c.push(Choice::exact(Action::CheckLiftText { which: TextId::Heading }).weight(1));
        }
        if let Some(p) = &m.para {
            let r = para_rect(p);
            for (dx, dy) in [(-15.0, 0.0), (15.0, 0.0), (0.0, -12.0), (0.0, 12.0)] {
                let nr = shift_rect(r, dx, dy);
                if nr[0] >= 25.0 && nr[2] <= 560.0 && nr[1] >= 85.0 && nr[3] <= 185.0 {
                    c.push(Choice::exact(Action::MovePara { dx, dy }).weight(2));
                }
            }
            for width in REFLOW_WIDTHS {
                if p.width != Some(width) {
                    let test = ParaM { left: p.left, baselines: p.baselines.clone(), width: Some(width) };
                    let nr = para_rect(&test);
                    if nr[0] >= 25.0 && nr[2] <= 585.0 && nr[1] >= 85.0 && nr[3] <= 195.0 {
                        c.push(Choice::exact(Action::ReflowPara { width }).weight(2));
                    }
                }
            }
            c.push(Choice::exact(Action::DeletePara));
            c.push(Choice::exact(Action::CheckLiftText { which: TextId::Para }).weight(1));
        }
        if let Some(rt) = &m.rot_text {
            for (dx, dy) in [(-12.0, 0.0), (12.0, 0.0), (0.0, -15.0), (0.0, 15.0)] {
                let r = shift_rect(rt.rect, dx, dy);
                if r[0] >= 20.0 && r[2] <= 545.0 && r[1] >= 20.0 && r[3] <= 590.0 {
                    c.push(Choice::exact(Action::MoveRotText { dx, dy }).weight(2));
                }
            }
            c.push(Choice::exact(Action::CheckLiftText { which: TextId::RotText }).weight(1));
        }
        for im in &m.images {
            let Some(r) = im.rect else { continue };
            for (dx, dy) in [(-15.0, 0.0), (15.0, 0.0), (0.0, -15.0), (0.0, 15.0)] {
                let nr = shift_rect(r, dx, dy);
                if fits_image_region(m, im.page, im.which, nr) {
                    c.push(Choice::exact(Action::MoveImage { page: im.page, which: im.which, dx, dy }).weight(2));
                }
            }
            let aspect = (r[3] - r[1]) / (r[2] - r[0]).max(1e-6);
            for w in [70.0, 120.0] {
                let h = (w * aspect).round();
                let nr = [r[0], r[1], r[0] + w, r[1] + h];
                if fits_image_region(m, im.page, im.which, nr) {
                    c.push(Choice::exact(Action::ResizeImage { page: im.page, which: im.which, w, h, aspect: true }).weight(1));
                }
            }
            for (w, h) in [(140.0, 50.0), (70.0, 110.0), (50.0, 120.0)] {
                let nr = [r[0], r[1], r[0] + w, r[1] + h];
                if fits_image_region(m, im.page, im.which, nr) {
                    c.push(Choice::exact(Action::ResizeImage { page: im.page, which: im.which, w, h, aspect: false }).weight(1));
                }
            }
            c.push(Choice::exact(Action::DeleteImage { page: im.page, which: im.which }).weight(1));
            c.push(Choice::exact(Action::CheckLiftImage { page: im.page, which: im.which }).weight(1));
        }
        if let Some(grid) = &m.table {
            let rows = grid.len();
            let cols = grid[0].len();
            let tokens = ["V1", "V2", "Item 9", ""];
            for k in 0..3usize {
                let r = (w.seed as usize + step as usize + k * 7) % rows;
                let col = ((w.seed as usize / 3) + step as usize + k * 5) % cols;
                let mut idx = (w.seed as usize + step as usize + k * 3) % tokens.len();
                let mut val = tokens[idx];
                while val == grid[r][col].as_str() {
                    idx = (idx + 1) % tokens.len();
                    val = tokens[idx];
                }
                c.push(Choice::exact(Action::EditCell { row: r, col, val: val.to_string() }).weight(2));
            }
            if rows < MAX_ROWS {
                for at in 0..=rows {
                    c.push(Choice::exact(Action::AddRow { at }).weight(1));
                }
            }
            if rows > 1 {
                for row in 0..rows {
                    c.push(Choice::exact(Action::DeleteRow { row }).weight(1));
                }
            } else {
                c.push(Choice::exact(Action::DeleteRow { row: 0 }).weight(1));
            }
            if cols < MAX_COLS {
                for at in 0..=cols {
                    c.push(Choice::exact(Action::AddCol { at }).weight(1));
                }
            }
            if cols > 1 {
                for col in 0..cols {
                    c.push(Choice::exact(Action::DeleteCol { col }).weight(1));
                }
            } else {
                c.push(Choice::exact(Action::DeleteCol { col: 0 }).weight(1));
            }
            c.push(Choice::exact(Action::DeleteTable).weight(1));
        }
        if !s.undo.is_empty() {
            c.push(Choice::exact(Action::Undo).weight(4));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(3));
        }
        c.push(Choice::exact(Action::SaveCopy { incremental: true }).weight(2));
        c.push(Choice::exact(Action::SaveCopy { incremental: false }).weight(2));
        c.push(Choice::exact(Action::Crash).weight(2));
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        let before = s.model.clone();
        let mut edited = true;
        s.pending_redo.clear();
        s.expect_refuse = false;
        match &action {
            Action::MoveHeading { dx, dy } => {
                let h = s.model.heading.as_mut().ok_or_else(|| Failure::assert("heading", "no heading to move"))?;
                h.rect = shift_rect(h.rect, *dx, *dy);
            }
            Action::DeleteHeading => s.model.heading = None,
            Action::MovePara { dx, dy } => {
                let p = s.model.para.as_mut().ok_or_else(|| Failure::assert("para", "no paragraph to move"))?;
                p.left += dx;
                for b in &mut p.baselines {
                    *b += dy;
                }
            }
            Action::ReflowPara { width } => {
                let p = s.model.para.as_mut().ok_or_else(|| Failure::assert("para", "no paragraph to reflow"))?;
                let new_lines = wrap_para(*width).len();
                let old_n = p.baselines.len();
                let mut baselines = Vec::with_capacity(new_lines);
                for k in 0..new_lines {
                    if k < old_n {
                        baselines.push(p.baselines[k]);
                    } else {
                        let last = *p.baselines.last().unwrap_or(&PARA_BASE[0]);
                        baselines.push(last + PARA_LEADING * (k + 1 - old_n) as f64);
                    }
                }
                p.baselines = baselines;
                p.width = Some(*width);
            }
            Action::DeletePara => s.model.para = None,
            Action::MoveRotText { dx, dy } => {
                let rt = s.model.rot_text.as_mut().ok_or_else(|| Failure::assert("rot-text", "no rotated text"))?;
                rt.rect = shift_rect(rt.rect, *dx, *dy);
            }
            Action::MoveImage { page, which, dx, dy } => {
                let im = img_mut(&mut s.model, *page, *which).ok_or_else(|| Failure::assert("image", "no such image"))?;
                let r = im.rect.ok_or_else(|| Failure::assert("image", "image already deleted"))?;
                im.rect = Some(shift_rect(r, *dx, *dy));
            }
            Action::ResizeImage { page, which, w, h, .. } => {
                let im = img_mut(&mut s.model, *page, *which).ok_or_else(|| Failure::assert("image", "no such image"))?;
                let r = im.rect.ok_or_else(|| Failure::assert("image", "image already deleted"))?;
                im.rect = Some([r[0], r[1], r[0] + w, r[1] + h]);
            }
            Action::DeleteImage { page, which } => {
                let im = img_mut(&mut s.model, *page, *which).ok_or_else(|| Failure::assert("image", "no such image"))?;
                im.rect = None;
            }
            Action::CheckLiftText { .. } | Action::CheckLiftImage { .. } => edited = false,
            Action::EditCell { row, col, val } => {
                let grid = s.model.table.as_mut().ok_or_else(|| Failure::assert("table", "no table"))?;
                grid[*row][*col] = val.trim().to_string();
                refresh_empty_styles(&mut s.model);
                s.model.shifted_below = 0.0;
            }
            Action::AddRow { at } => {
                if s.model.table.is_none() {
                    return Err(Failure::assert("table", "no table"));
                }
                if add_row_model(&mut s.model, *at).is_err() {
                    edited = false;
                    s.expect_refuse = true;
                }
            }
            Action::DeleteRow { row } => {
                if s.model.table.is_none() {
                    return Err(Failure::assert("table", "no table"));
                }
                if !delete_row_model(&mut s.model, *row) {
                    edited = false;
                }
            }
            Action::AddCol { at } => {
                if s.model.table.is_none() {
                    return Err(Failure::assert("table", "no table"));
                }
                if add_col_model(&mut s.model, *at).is_err() {
                    edited = false;
                    s.expect_refuse = true;
                }
            }
            Action::DeleteCol { col } => {
                if s.model.table.is_none() {
                    return Err(Failure::assert("table", "no table"));
                }
                if !delete_col_model(&mut s.model, *col) {
                    edited = false;
                }
            }
            Action::DeleteTable => {
                if s.model.table.is_none() {
                    return Err(Failure::assert("table", "no table"));
                }
                delete_table_model(&mut s.model);
            }
            Action::Undo => {
                edited = false;
                let prev = s.undo.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                let now = std::mem::replace(&mut s.model, prev);
                s.redo.push(now);
            }
            Action::Redo => {
                edited = false;
                let next = s.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                let now = std::mem::replace(&mut s.model, next);
                s.undo.push(now);
            }
            Action::SaveCopy { .. } => edited = false,
            Action::Crash => {
                edited = false;
                s.redo.clear();
            }
        }
        if edited {
            let redo_before = std::mem::take(&mut s.redo);
            s.pending_redo = redo_before;
            s.undo.push(before);
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let s = &mut *w.state;
        let expect_refuse = std::mem::replace(&mut s.expect_refuse, false);
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let action = sent.decode::<Action>()?;
        match (&action, reply) {
            (Action::SaveCopy { incremental }, Reply::Saved { mode, obs }) => {
                expect_eq!("save-mode", mode, if *incremental { "incremental" } else { "rewrite" });
                compare_obs(&s.model, &obs, !*incremental, true).map_err(|e| Failure::assert("saved-copy-reads-back", e))?;
                Ok(())
            }
            (Action::SaveCopy { .. }, Reply::Refused(why)) => Err(Failure::assert("save", why)),
            (Action::DeleteRow { .. }, Reply::Refused(why)) if s.model.table.as_ref().is_some_and(|g| g.len() == 1) => {
                if !why.contains("only row") {
                    return Err(Failure::assert("delete-only-row", format!("refused without saying it is the only row: {why}")));
                }
                Ok(())
            }
            (Action::DeleteCol { .. }, Reply::Refused(why)) if s.model.table.as_ref().is_some_and(|g| g[0].len() == 1) => {
                if !why.contains("only column") {
                    return Err(Failure::assert("delete-only-col", format!("refused without saying it is the only column: {why}")));
                }
                Ok(())
            }
            (Action::Crash, Reply::Replayed(n)) => {
                expect_eq!("journal-replay-count", n, s.undo.len());
                Ok(())
            }
            (Action::CheckLiftText { .. } | Action::CheckLiftImage { .. }, Reply::Lifted { ink_inside, ink_outside, under_cleared, under_changed }) => {
                expect_eq!("lift-ink-inside", ink_inside, true);
                expect_eq!("lift-ink-outside", ink_outside, false);
                expect_eq!("lift-under-cleared", under_cleared, true);
                expect_eq!("lift-under-changed", under_changed, true);
                Ok(())
            }
            (Action::CheckLiftText { .. } | Action::CheckLiftImage { .. }, Reply::Refused(why)) => Err(Failure::assert("lift", why)),
            (act, Reply::Refused(why)) if is_table_action(act) => {
                if expect_refuse {
                    if matches!(act, Action::AddRow { .. } | Action::EditCell { .. }) && !why.contains("room") {
                        return Err(Failure::assert("table-refusal", format!("refused without saying there is no room: {why}")));
                    }
                    Ok(())
                } else {
                    if let Some(before) = s.undo.pop() {
                        s.model = before;
                        s.redo = std::mem::take(&mut s.pending_redo);
                    }
                    Err(Failure::assert("table-refusal", why))
                }
            }
            (act, Reply::Table { shifted_below }) if is_table_action(act) => {
                if expect_refuse {
                    return Err(Failure::assert("table-reply", "the model expected a refusal but the table edit succeeded".to_string()));
                }
                if (s.model.shifted_below - shifted_below).abs() > 0.1 {
                    return Err(Failure::assert(
                        "shifted-below",
                        format!("table reported shifted_below {shifted_below}, the model expected {}", s.model.shifted_below),
                    ));
                }
                Ok(())
            }
            (_, Reply::Refused(why)) => Err(Failure::assert("unexpected-refusal", why)),
            (Action::Crash, Reply::Done) | (Action::SaveCopy { .. }, Reply::Done) => {
                Err(Failure::assert("reply", "expected a save/replay answer".to_string()))
            }
            (_, Reply::Table { .. }) | (_, Reply::Lifted { .. }) | (_, Reply::Saved { .. }) | (_, Reply::Replayed(_)) => {
                Err(Failure::assert("reply", "unexpected reply for this action".to_string()))
            }
            _ => Ok(()),
        }
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let shown = shown.map_err(|e| Failure::assert("read-session", e))?;
        compare_obs(&s.model, &shown.obs, true, false).map_err(|e| Failure::assert("document-matches-model", e))?;
        shown.replay.map_err(|e| Failure::assert("matches-replay", e))?;
        expect_eq!("history", shown.history, s.undo.len());
        expect_eq!("can-undo", shown.can_undo, !s.undo.is_empty());
        expect_eq!("can-redo", shown.can_redo, !s.redo.is_empty());
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(DirectEditingTest)]
}