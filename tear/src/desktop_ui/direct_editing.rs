//! Direct editing of a page's own words, pictures and table through the real desktop app on
//! Rune's headless Runtime (the Edit text tool, `Tool::Text`): a heading and a three-line
//! paragraph picked, moved and deleted; a drawn picture picked, moved and deleted; a bordered
//! table's cells picked, typed in, emptied, stepped through with Tab and Shift+Tab, and its rows
//! and columns added and removed from the contextual pill; the invisible words of a scan picked
//! as the scan picture itself; undo and redo; and the tool put down again.
//!
//! After every step what the app shows is checked against the test's model of the document and
//! its selection: the runs' rectangles, the images' rectangles, the table's grid and edges, the
//! tool and typing state, and the chrome that belongs to what's picked and nothing else. In the
//! idle Select tool none of the pill or frames is up, the toolbar holds its default nine tools
//! and never more; the table pill and its frame show exactly while a cell is picked and never
//! offer deleting the only row or column; a picked paragraph shows its frame and both width
//! handles, a picked picture shows its frame and all eight handles; Esc leaves typing for the
//! picked element and selected for nothing; Backspace and Delete clear a selected cell without
//! touching its row, remove selected text or a selected picture, and edit a cell's field while
//! typing in it; Tab and Shift+Tab walk the cells row after row and stay at the ends; and a click
//! on a scan's invisible words in Edit mode picks the scan picture and never opens text editing.
//!
//! --plant-bug lets a click on empty page leave a cell picked (the table pill leaks on, and the
//! selection says a cell is picked when nothing should be). By --bug-name:
//! `desktop-direct-edit-delete-drops-row`: deleting a selected cell presses the pill's
//! delete-row button instead of Delete, losing a row;
//! `desktop-direct-edit-tab-stuck`: Tab and Shift+Tab do nothing while a cell is selected;
//! `desktop-direct-edit-esc-noop`: Esc does nothing while an element is selected (typing stays
//! open, or what was picked stays picked).

use super::{Desktop, FRAME, Pdf, Rt, Snap, settle, stream};
use crate::common;
use reader_core::Point;
use reader_desktop::edit::elements::{self, Element, Kind};
use reader_desktop::edit::markup::{self, Tool};
use reader_desktop::edit::{self, picture};
use reader_desktop::rune::{Key, KeyEvent, Mods};
use reader_ops::Bytes;
use reader_ops::edit::page_images;
use reader_ops::edit::table::{PageTable, TableGeomIn, TableKind};
use reader_ops::edit::text as edit_text;
use serde::{Deserialize, Serialize};
use std::sync::{Arc, OnceLock};
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-direct-editing";
const BUG: &str = "desktop-direct-edit-pill-leaks";
const BUG_DELETE_CELL_DROPS_ROW: &str = "desktop-direct-edit-delete-drops-row";
const BUG_TAB_STUCK: &str = "desktop-direct-edit-tab-stuck";
const BUG_ESC_NOOP: &str = "desktop-direct-edit-esc-noop";

const FILE: &str = "direct-edit-fixture.pdf";
const PAGE_W: f64 = 612.0;
const PAGE_H: f64 = 792.0;
const PAGE_RECT: [f64; 4] = [0.0, 0.0, PAGE_W, PAGE_H];

const HEADING_TEXT: &str = "HEADING ONE";
const PARA_LINES: [&str; 3] = [
    "The quick brown fox jumps over",
    "lazy dog beside the quiet river bank",
    "on a clear summer day",
];
const SCAN_WORD: &str = "SCAN WORD";

const HEADING_BASE: f64 = 60.0;
const HEADING_SIZE: f64 = 16.0;
const PARA_BASES: [f64; 3] = [125.0, 140.0, 155.0];
const PARA_SIZE: f64 = 12.0;
const IMAGE_RECT: [f64; 4] = [380.0, 100.0, 500.0, 200.0];

const TABLE_X0: f64 = 60.0;
const TABLE_X1: f64 = 420.0;
const TABLE_Y0: f64 = 280.0;
const TABLE_ROW_H: f64 = 30.0;
const MAX_ROWS: usize = 6;
const MAX_COLS: usize = 6;

/// Points (page space) of the fixture's click targets that don't move in the model.
const EMPTY_CLICK: [f64; 2] = [520.0, 650.0];
const SCAN_WORD_CLICK: [f64; 2] = [112.0, 96.0];
const HEADING_HOME: [f64; 2] = [116.0, 56.0];
const PARA_HOME: [f64; 2] = [120.0, 136.0];
const IMAGE_HOME: [f64; 2] = [440.0, 150.0];

const TOOLBAR: [&str; 9] = ["tool-highlight", "tool-underline", "tool-strike-through", "tool-note", "tool-draw", "tool-edit-text", "tool-text-box", "tool-sign", "tool-stamps"];

fn color_hex() -> String {
    let mut s = String::new();
    for i in 0..(8 * 8 * 3) {
        s.push_str(&format!("{:02X}", ((i * 37 + 19) % 251) as u8));
    }
    s.push('>');
    s
}

fn image_obj(hex: &str) -> String {
    format!(
        "<< /Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{hex}\nendstream",
        hex.len()
    )
}

fn fixture() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>");
    p.str(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>");
    let hex = color_hex();
    p.str(6, image_obj(&hex));
    p.str(7, image_obj(&hex));
    p.str(3, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> /XObject << /Im0 6 0 R >> >> /Contents 8 0 R >>");
    p.str(4, "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 7 0 R >> >> /Contents 9 0 R >>");
    p.str(8, stream(&page0_content(), ""));
    p.str(9, stream(&page1_content(), ""));
    p.finish()
}

fn page0_content() -> String {
    let mut c = String::new();
    c.push_str(&format!("BT /F1 {HEADING_SIZE} Tf 60 {} Td ({HEADING_TEXT}) Tj ET\n", PAGE_H - HEADING_BASE));
    c.push_str(&format!(
        "BT /F1 {PARA_SIZE} Tf {} TL 60 {} Td ({}) Tj T* ({}) Tj T* ({}) Tj ET\n",
        PARA_BASES[1] - PARA_BASES[0],
        PAGE_H - PARA_BASES[0],
        PARA_LINES[0],
        PARA_LINES[1],
        PARA_LINES[2]
    ));
    let [x0, y0, x1, y1] = IMAGE_RECT;
    c.push_str(&format!("q {} 0 0 {} {} {} cm /Im0 Do Q\n", x1 - x0, y1 - y0, x0, PAGE_H - y1));

    let xs = [TABLE_X0, 180.0, 300.0, TABLE_X1];
    let ys = [TABLE_Y0, 310.0, 340.0, 370.0];
    let to_pdf = |y: f64| PAGE_H - y;
    c.push_str("0 0 0 RG 0.75 w\n");
    for y in ys {
        let py = to_pdf(y);
        c.push_str(&format!("60 {py} m 420 {py} l S\n"));
    }
    for x in xs {
        let py0 = to_pdf(ys[3]);
        let py1 = to_pdf(ys[0]);
        c.push_str(&format!("{x} {py0} m {x} {py1} l S\n"));
    }
    for (r, row) in table_initial_cells().iter().enumerate() {
        for (col, text) in row.iter().enumerate() {
            let x = xs[col] + 6.0;
            let baseline = ys[r] + 19.0;
            c.push_str(&format!("BT /F1 10 Tf {x} {} Td ({text}) Tj ET\n", to_pdf(baseline)));
        }
    }
    c
}

fn page1_content() -> String {
    format!(
        "q {PAGE_W} 0 0 {PAGE_H} 0 0 cm /Im1 Do Q\nBT 3 Tr /F1 12 Tf 100 {} Td ({SCAN_WORD}) Tj 0 Tr ET\n",
        PAGE_H - 100.0
    )
}

fn table_initial_cells() -> Vec<Vec<String>> {
    vec![
        vec!["A1".into(), "B1".into(), "C1".into()],
        vec!["A2".into(), "B2".into(), "C2".into()],
        vec!["A3".into(), "B3".into(), "C3".into()],
    ]
}

// ---- The model the app is checked against ---------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Picked {
    None,
    Heading,
    Para,
    Image0,
    Scan,
    Cell { row: usize, col: usize },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct CellEdit {
    row: usize,
    col: usize,
    field: String,
    all: bool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Grid {
    rows: usize,
    cols: usize,
    cells: Vec<Vec<String>>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct DocState {
    heading: Option<[f64; 4]>,
    para: Option<[f64; 4]>,
    image0: Option<[f64; 4]>,
    scan: Option<[f64; 4]>,
    table: Grid,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Model {
    doc: DocState,
    undo: Vec<DocState>,
    redo: Vec<DocState>,
    tool_active: bool,
    picked: Picked,
    typing_text: Option<Picked>,
    typing_cell: Option<CellEdit>,
}

fn union_rect(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

/// Page 0's heading and paragraph rectangles as the engine reads them at open: the model starts
/// from what the document itself says its runs occupy.
fn initial_rects() -> (Option<[f64; 4]>, Option<[f64; 4]>) {
    static INIT: OnceLock<(Option<[f64; 4]>, Option<[f64; 4]>)> = OnceLock::new();
    *INIT.get_or_init(|| {
        let doc = reader_ops::edit::open(Arc::new(Bytes::Owned(fixture())), None, None).expect("the fixture opens");
        let runs = edit_text::runs(&doc, 0).expect("page 0 runs read");
        let heading = runs.iter().find(|r| r.visible && r.text == HEADING_TEXT).map(|r| r.rect);
        let lines: Vec<[f64; 4]> = runs.iter().filter(|r| r.visible && PARA_LINES.iter().any(|l| *l == r.text)).map(|r| r.rect).collect();
        let para = lines.into_iter().reduce(union_rect);
        (heading, para)
    })
}

fn initial_grid() -> Grid {
    let cells = table_initial_cells();
    Grid { rows: cells.len(), cols: cells[0].len(), cells }
}

fn initial_model() -> Model {
    let (heading, para) = initial_rects();
    Model {
        doc: DocState { heading, para, image0: Some(IMAGE_RECT), scan: Some(PAGE_RECT), table: initial_grid() },
        undo: Vec::new(),
        redo: Vec::new(),
        tool_active: false,
        picked: Picked::None,
        typing_text: None,
        typing_cell: None,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Action {
    ToggleEdit,
    ClickHeading,
    ClickPara,
    DoubleClickHeading,
    DragHeading { dx: i32, dy: i32 },
    ClickImage,
    DragImage { dx: i32, dy: i32 },
    ClickCell { row: usize, col: usize },
    EnterCellTyping,
    TypeInCell { text: String },
    PressTab { shift: bool },
    PressEscape,
    PressDelete,
    PressBackspace,
    ClickPillAddRow,
    ClickPillDeleteRow,
    ClickPillAddCol,
    ClickPillDeleteCol,
    ClickEmpty,
    ClickScanWord,
    Undo,
    Redo,
}

fn rect_center(r: [f64; 4]) -> [f64; 2] {
    [(r[0] + r[2]) / 2.0, (r[1] + r[3]) / 2.0]
}

fn drag_rect(r: [f64; 4], dx: f64, dy: f64) -> [f64; 4] {
    let w = r[2] - r[0];
    let h = r[3] - r[1];
    let x = (r[0] + dx).clamp(PAGE_RECT[0], (PAGE_RECT[2] - w).max(PAGE_RECT[0]));
    let y = (r[1] + dy).clamp(PAGE_RECT[1], (PAGE_RECT[3] - h).max(PAGE_RECT[1]));
    [x, y, x + w, y + h]
}

fn table_geometry(t: &Grid) -> TableGeomIn {
    let xs: Vec<f64> = (0..=t.cols).map(|c| TABLE_X0 + (TABLE_X1 - TABLE_X0) * c as f64 / t.cols as f64).collect();
    let ys: Vec<f64> = (0..=t.rows).map(|r| TABLE_Y0 + TABLE_ROW_H * r as f64).collect();
    TableGeomIn { rect: [TABLE_X0, TABLE_Y0, TABLE_X1, TABLE_Y0 + TABLE_ROW_H * t.rows as f64], xs, ys, spans: Vec::new(), kind: TableKind::Lattice }
}

fn cell_rect(t: &Grid, row: usize, col: usize) -> [f64; 4] {
    let g = table_geometry(t);
    [g.xs[col], g.ys[row], g.xs[col + 1], g.ys[row + 1]]
}

fn cell_center(t: &Grid, row: usize, col: usize) -> [f64; 2] {
    rect_center(cell_rect(t, row, col))
}

fn grid_of(table: &PageTable) -> Grid {
    let mut cells = vec![vec![String::new(); table.cols]; table.rows];
    for c in &table.cells {
        if c.row < table.rows && c.col < table.cols {
            cells[c.row][c.col] = c.text.clone();
        }
    }
    Grid { rows: table.rows, cols: table.cols, cells }
}

impl Model {
    fn commit_text(&mut self) {
        self.typing_text = None;
    }

    fn commit_cell(&mut self) {
        let Some(ce) = self.typing_cell.take() else { return };
        let cur = self.doc.table.cells[ce.row][ce.col].clone();
        if ce.field != cur {
            let old = self.doc.clone();
            self.doc.table.cells[ce.row][ce.col] = ce.field;
            self.undo.push(old);
            self.redo.clear();
            self.picked = Picked::Cell { row: ce.row, col: ce.col };
        }
    }

    fn commit_all(&mut self) {
        self.commit_text();
        self.commit_cell();
    }

    fn clear_pick(&mut self) {
        self.picked = Picked::None;
    }

    fn click_text(&mut self, kind: Picked) {
        if !self.tool_active {
            return;
        }
        // A click inside the text field being typed in goes to the field, not the page.
        if self.typing_text == Some(kind) {
            return;
        }
        self.commit_all();
        let exists = match kind {
            Picked::Heading => self.doc.heading.is_some(),
            Picked::Para => self.doc.para.is_some(),
            _ => false,
        };
        if !exists {
            self.clear_pick();
            return;
        }
        if self.picked == kind {
            self.picked = Picked::None;
            self.typing_text = Some(kind);
        } else {
            self.picked = kind;
            self.typing_text = None;
        }
    }

    fn edit_table(&mut self, change: TableChangeModel) {
        if !self.tool_active {
            return;
        }
        let Picked::Cell { .. } = self.picked else { return };
        match change {
            TableChangeModel::DeleteRow if self.doc.table.rows <= 1 => return,
            TableChangeModel::DeleteCol if self.doc.table.cols <= 1 => return,
            _ => {}
        }
        self.commit_all();
        let Picked::Cell { row, col } = self.picked else { return };
        let old = self.doc.clone();
        let table = &mut self.doc.table;
        match change {
            TableChangeModel::AddRow => {
                let at = row + 1;
                let cols = table.cols;
                table.cells.insert(at, vec![String::new(); cols]);
                table.rows += 1;
                self.picked = Picked::Cell { row: at, col };
            }
            TableChangeModel::DeleteRow => {
                if table.rows <= 1 {
                    return;
                }
                table.cells.remove(row);
                table.rows -= 1;
                let r = row.min(table.rows - 1);
                self.picked = Picked::Cell { row: r, col };
            }
            TableChangeModel::AddCol => {
                let at = col + 1;
                for r in table.cells.iter_mut() {
                    r.insert(at, String::new());
                }
                table.cols += 1;
                self.picked = Picked::Cell { row, col: at };
            }
            TableChangeModel::DeleteCol => {
                if table.cols <= 1 {
                    return;
                }
                for r in table.cells.iter_mut() {
                    r.remove(col);
                }
                table.cols -= 1;
                let c = col.min(table.cols - 1);
                self.picked = Picked::Cell { row, col: c };
            }
        }
        self.undo.push(old);
        self.redo.clear();
    }

    fn undo(&mut self) {
        self.commit_all();
        if let Some(prev) = self.undo.pop() {
            let cur = std::mem::replace(&mut self.doc, prev);
            self.redo.push(cur);
            match self.picked {
                Picked::Image0 | Picked::Scan => {}
                _ => self.picked = Picked::None,
            }
        }
        self.typing_text = None;
        self.typing_cell = None;
    }

    fn redo(&mut self) {
        self.commit_all();
        if let Some(next) = self.redo.pop() {
            let cur = std::mem::replace(&mut self.doc, next);
            self.undo.push(cur);
            match self.picked {
                Picked::Image0 | Picked::Scan => {}
                _ => self.picked = Picked::None,
            }
        }
        self.typing_text = None;
        self.typing_cell = None;
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum TableChangeModel {
    AddRow,
    DeleteRow,
    AddCol,
    DeleteCol,
}

fn apply_model(m: &mut Model, action: &Action) {
    match action {
        Action::ToggleEdit => {
            m.commit_all();
            m.clear_pick();
            m.typing_text = None;
            m.typing_cell = None;
            m.tool_active = !m.tool_active;
        }
        Action::ClickHeading => m.click_text(Picked::Heading),
        Action::ClickPara => m.click_text(Picked::Para),
        Action::DoubleClickHeading => {
            if !m.tool_active || m.doc.heading.is_none() {
                return;
            }
            m.commit_all();
            m.picked = Picked::None;
            m.typing_text = Some(Picked::Heading);
            m.typing_cell = None;
        }
        Action::DragHeading { dx, dy } => {
            if !m.tool_active {
                return;
            }
            // A drag across the text field being typed in selects its words, not the heading.
            if m.typing_text == Some(Picked::Heading) {
                return;
            }
            m.commit_all();
            if let Some(r) = m.doc.heading {
                let new_r = drag_rect(r, *dx as f64, *dy as f64);
                if new_r != r {
                    let old = m.doc.clone();
                    m.doc.heading = Some(new_r);
                    m.undo.push(old);
                    m.redo.clear();
                }
                m.picked = Picked::Heading;
            } else {
                m.clear_pick();
            }
            m.typing_text = None;
            m.typing_cell = None;
        }
        Action::ClickImage => {
            if !m.tool_active {
                return;
            }
            m.commit_all();
            m.picked = if m.doc.image0.is_some() { Picked::Image0 } else { Picked::None };
            m.typing_text = None;
            m.typing_cell = None;
        }
        Action::DragImage { dx, dy } => {
            if !m.tool_active {
                return;
            }
            m.commit_all();
            if let Some(r) = m.doc.image0 {
                let new_r = drag_rect(r, *dx as f64, *dy as f64);
                if new_r != r {
                    let old = m.doc.clone();
                    m.doc.image0 = Some(new_r);
                    m.undo.push(old);
                    m.redo.clear();
                }
                m.picked = Picked::Image0;
            } else {
                m.clear_pick();
            }
            m.typing_text = None;
            m.typing_cell = None;
        }
        Action::ClickCell { row, col } => {
            if !m.tool_active {
                return;
            }
            if *row >= m.doc.table.rows || *col >= m.doc.table.cols {
                return;
            }
            // A click in the cell's own field while typing in it moves the caret there, keeping
            // the field and its words open.
            if let Some(ce) = m.typing_cell.as_mut() {
                if ce.row == *row && ce.col == *col {
                    ce.all = false;
                    return;
                }
            }
            m.commit_all();
            if m.picked == (Picked::Cell { row: *row, col: *col }) {
                let field = m.doc.table.cells[*row][*col].clone();
                m.typing_cell = Some(CellEdit { row: *row, col: *col, field, all: false });
                m.typing_text = None;
            } else {
                m.picked = Picked::Cell { row: *row, col: *col };
                m.typing_cell = None;
                m.typing_text = None;
            }
        }
        Action::EnterCellTyping => {
            if !m.tool_active || m.typing_cell.is_some() || m.typing_text.is_some() {
                return;
            }
            if let Picked::Cell { row, col } = m.picked {
                let field = m.doc.table.cells[row][col].clone();
                m.typing_cell = Some(CellEdit { row, col, field, all: false });
            }
        }
        Action::TypeInCell { text } => {
            if !m.tool_active {
                return;
            }
            if let Some(ce) = m.typing_cell.as_mut() {
                if ce.all {
                    ce.field = text.clone();
                    ce.all = false;
                } else {
                    ce.field.push_str(text);
                }
            }
        }
        Action::PressTab { shift } => {
            if !m.tool_active {
                return;
            }
            let Picked::Cell { .. } = m.picked else { return };
            let was_typing = m.typing_cell.is_some();
            m.commit_cell();
            let Picked::Cell { row, col } = m.picked else { return };
            let rows = m.doc.table.rows;
            let cols = m.doc.table.cols;
            let idx = row * cols + col;
            let next = if *shift {
                idx.checked_sub(1)
            } else if idx + 1 < rows * cols {
                Some(idx + 1)
            } else {
                None
            };
            if let Some(ni) = next {
                let nr = ni / cols;
                let nc = ni % cols;
                m.picked = Picked::Cell { row: nr, col: nc };
                if was_typing {
                    let field = m.doc.table.cells[nr][nc].clone();
                    m.typing_cell = Some(CellEdit { row: nr, col: nc, field, all: true });
                }
            }
        }
        Action::PressEscape => {
            if let Some(kind) = m.typing_text.take() {
                m.typing_cell = None;
                m.picked = kind;
            } else if m.typing_cell.take().is_some() {
                // A cell being typed in goes back to picked, its typed words left out.
            } else if m.picked != Picked::None {
                m.picked = Picked::None;
            } else if m.tool_active {
                m.tool_active = false;
            }
        }
        Action::PressDelete | Action::PressBackspace => {
            let backspace = matches!(action, Action::PressBackspace);
            if m.typing_text.is_some() {
                return;
            }
            if let Some(ce) = m.typing_cell.as_mut() {
                if ce.all {
                    ce.field.clear();
                    ce.all = false;
                } else if backspace {
                    ce.field.pop();
                }
                return;
            }
            if !m.tool_active {
                return;
            }
            match m.picked {
                Picked::Cell { row, col } => {
                    if !m.doc.table.cells[row][col].is_empty() {
                        let old = m.doc.clone();
                        m.doc.table.cells[row][col].clear();
                        m.undo.push(old);
                        m.redo.clear();
                    }
                }
                Picked::Heading => {
                    if m.doc.heading.is_some() {
                        let old = m.doc.clone();
                        m.doc.heading = None;
                        m.undo.push(old);
                        m.redo.clear();
                        m.picked = Picked::None;
                    }
                }
                Picked::Para => {
                    if m.doc.para.is_some() {
                        let old = m.doc.clone();
                        m.doc.para = None;
                        m.undo.push(old);
                        m.redo.clear();
                        m.picked = Picked::None;
                    }
                }
                Picked::Image0 => {
                    if m.doc.image0.is_some() {
                        let old = m.doc.clone();
                        m.doc.image0 = None;
                        m.undo.push(old);
                        m.redo.clear();
                        m.picked = Picked::None;
                    }
                }
                Picked::Scan => {
                    if m.doc.scan.is_some() {
                        let old = m.doc.clone();
                        m.doc.scan = None;
                        m.undo.push(old);
                        m.redo.clear();
                        m.picked = Picked::None;
                    }
                }
                Picked::None => {}
            }
        }
        Action::ClickPillAddRow => m.edit_table(TableChangeModel::AddRow),
        Action::ClickPillDeleteRow => m.edit_table(TableChangeModel::DeleteRow),
        Action::ClickPillAddCol => m.edit_table(TableChangeModel::AddCol),
        Action::ClickPillDeleteCol => m.edit_table(TableChangeModel::DeleteCol),
        Action::ClickEmpty => {
            if !m.tool_active {
                return;
            }
            m.commit_all();
            m.clear_pick();
            m.typing_text = None;
            m.typing_cell = None;
        }
        Action::ClickScanWord => {
            if !m.tool_active {
                return;
            }
            m.commit_all();
            m.typing_text = None;
            m.typing_cell = None;
            m.picked = if m.doc.scan.is_some() { Picked::Scan } else { Picked::None };
        }
        Action::Undo => m.undo(),
        Action::Redo => m.redo(),
    }
}

// ---- Host: the real app, driven in its own thread --------------------------------------------

fn settle_work(rt: &mut Rt) {
    settle(rt);
    for _ in 0..60 {
        if !elements::busy(&rt.state) {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(1));
        rt.invalidate();
        rt.frame(FRAME);
    }
    rt.invalidate();
    rt.frame(FRAME);
}

fn viewport_rect(rt: &Rt) -> Result<[f32; 4], String> {
    rt.presented("viewport").map(|r| r.0).ok_or_else(|| "the pages aren't shown".to_string())
}

fn window_at(rt: &Rt, page: usize, pt: [f64; 2]) -> Result<(f32, f32), String> {
    let vp = viewport_rect(rt)?;
    let t = rt.state.tab().ok_or("no tab")?;
    let p = t.view.layout.to_view(page, Point::new(pt[0] as f32, pt[1] as f32));
    Ok((vp[0] + p.x - t.view.scroll[0], vp[1] + p.y - t.view.scroll[1]))
}

fn show_page(rt: &mut Rt, page: usize, pt: [f64; 2]) {
    let (vp, scale) = (rt.state.viewport, rt.state.scale);
    if let Some(t) = rt.state.tab_mut() {
        let l = &t.view.layout;
        if page < l.tops.len() && vp[1] > 0.0 {
            t.view.scroll[1] = l.tops[page] + pt[1] as f32 * l.zoom - vp[1] / 3.0;
            t.view.apply_scroll(vp, scale);
        }
    }
    settle_work(rt);
}

fn click_at(rt: &mut Rt, page: usize, pt: [f64; 2]) -> Result<(), String> {
    show_page(rt, page, pt);
    let (x, y) = window_at(rt, page, pt)?;
    rt.pointer_move(x, y);
    rt.frame(FRAME);
    rt.pointer_down(x, y);
    rt.frame(FRAME);
    rt.pointer_up(x, y);
    rt.frame(FRAME);
    settle_work(rt);
    Ok(())
}

fn drag_at(rt: &mut Rt, page: usize, from: [f64; 2], to: [f64; 2]) -> Result<(), String> {
    show_page(rt, page, from);
    let (x0, y0) = window_at(rt, page, from)?;
    let (x1, y1) = window_at(rt, page, to)?;
    rt.pointer_move(x0, y0);
    rt.frame(FRAME);
    rt.pointer_down(x0, y0);
    rt.frame(FRAME);
    rt.pointer_move((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    rt.frame(FRAME);
    rt.pointer_move(x1, y1);
    rt.frame(FRAME);
    rt.pointer_up(x1, y1);
    rt.frame(FRAME);
    settle_work(rt);
    Ok(())
}

fn send_key(rt: &mut Rt, key: Key, mods: Mods) {
    rt.key(KeyEvent { key, mods });
    rt.frame(FRAME);
    settle_work(rt);
}

fn click_key(rt: &mut Rt, key: &str) -> Result<(), String> {
    rt.try_click(key).map_err(|e| format!("click {key}: {e}"))?;
    settle_work(rt);
    Ok(())
}

fn adjust_view(rt: &mut Rt, m: &Model) {
    let focus = match m.picked {
        Picked::Heading => m.doc.heading.map(|r| (0, rect_center(r))),
        Picked::Para => m.doc.para.map(|r| (0, rect_center(r))),
        Picked::Image0 => m.doc.image0.map(|r| (0, rect_center(r))),
        Picked::Scan => Some((1, SCAN_WORD_CLICK)),
        Picked::Cell { row, col } => Some((0, cell_center(&m.doc.table, row, col))),
        Picked::None => m.typing_text.and_then(|kind| match kind {
            Picked::Heading => m.doc.heading.map(|r| (0, rect_center(r))),
            Picked::Para => m.doc.para.map(|r| (0, rect_center(r))),
            _ => None,
        }),
    };
    if let Some((page, pt)) = focus {
        show_page(rt, page, pt);
    }
}

struct Planted {
    pill_leaks: bool,
    delete_drops_row: bool,
    tab_stuck: bool,
    esc_noop: bool,
}

fn perform(rt: &mut Rt, action: &Action, before: &Model, p: &Planted) -> Result<(), String> {
    let active = before.tool_active;
    match action {
        Action::ToggleEdit => click_key(rt, "tool-edit-text")?,
        Action::Undo => {
            edit::undo(&mut rt.state);
            settle_work(rt);
        }
        Action::Redo => {
            edit::redo(&mut rt.state);
            settle_work(rt);
        }
        Action::PressEscape => {
            if !p.esc_noop || before.picked == Picked::None && before.typing_text.is_none() && before.typing_cell.is_none() {
                send_key(rt, Key::Escape, Mods::default());
            }
        }
        _ if !active => {}
        Action::ClickHeading => {
            let pt = before.doc.heading.map(rect_center).unwrap_or(HEADING_HOME);
            click_at(rt, 0, pt)?;
        }
        Action::ClickPara => {
            let pt = before.doc.para.map(rect_center).unwrap_or(PARA_HOME);
            click_at(rt, 0, pt)?;
        }
        Action::DoubleClickHeading => {
            if let Some(r) = before.doc.heading {
                let pt = rect_center(r);
                let already = before.picked == Picked::Heading && before.typing_text.is_none() && before.typing_cell.is_none();
                if already {
                    send_key(rt, Key::Enter, Mods::default());
                } else {
                    click_at(rt, 0, pt)?;
                    click_at(rt, 0, pt)?;
                }
            }
        }
        Action::DragHeading { dx, dy } => {
            let start = before.doc.heading.map(rect_center).unwrap_or(HEADING_HOME);
            let to = [start[0] + *dx as f64, start[1] + *dy as f64];
            drag_at(rt, 0, start, to)?;
        }
        Action::ClickImage => {
            let pt = before.doc.image0.map(rect_center).unwrap_or(IMAGE_HOME);
            click_at(rt, 0, pt)?;
        }
        Action::DragImage { dx, dy } => {
            let start = before.doc.image0.map(rect_center).unwrap_or(IMAGE_HOME);
            let to = [start[0] + *dx as f64, start[1] + *dy as f64];
            drag_at(rt, 0, start, to)?;
        }
        Action::ClickCell { row, col } => {
            if *row < before.doc.table.rows && *col < before.doc.table.cols {
                let cr = cell_rect(&before.doc.table, *row, *col);
                let same = before.picked == (Picked::Cell { row: *row, col: *col });
                let pt = if same { [(cr[2] - 3.0).max(cr[0] + 1.0), (cr[1] + cr[3]) / 2.0] } else { rect_center(cr) };
                click_at(rt, 0, pt)?;
            }
        }
        Action::EnterCellTyping => {
            if before.picked_kind_cell() && before.typing_cell.is_none() && before.typing_text.is_none() {
                if let Picked::Cell { row, col } = before.picked {
                    show_page(rt, 0, cell_center(&before.doc.table, row, col));
                }
                send_key(rt, Key::Enter, Mods::default());
            }
        }
        Action::TypeInCell { text } => {
            if before.typing_cell.is_some() {
                if let Some(ce) = &before.typing_cell {
                    show_page(rt, 0, cell_center(&before.doc.table, ce.row, ce.col));
                }
                for ch in text.chars() {
                    rt.key(KeyEvent { key: Key::Text(ch.to_string()), mods: Mods::default() });
                    rt.frame(FRAME);
                }
                settle_work(rt);
            }
        }
        Action::PressTab { shift } => {
            if before.picked_kind_cell() {
                if let Picked::Cell { row, col } = before.picked {
                    show_page(rt, 0, cell_center(&before.doc.table, row, col));
                }
                if p.tab_stuck {
                    // The planted fault: the key goes nowhere.
                } else {
                    send_key(rt, Key::Tab, Mods { shift: *shift, ..Mods::default() });
                }
            }
        }
        Action::PressDelete | Action::PressBackspace => {
            let back = matches!(action, Action::PressBackspace);
            if before.typing_text.is_some() {
                // A line being typed in isn't what this action is about.
            } else if before.typing_cell.is_some() {
                if let Some(ce) = &before.typing_cell {
                    show_page(rt, 0, cell_center(&before.doc.table, ce.row, ce.col));
                }
                let key = if back { Key::Backspace } else { Key::Delete };
                send_key(rt, key, Mods::default());
            } else if before.picked != Picked::None {
                if p.delete_drops_row && before.picked_kind_cell() {
                    show_page(rt, 0, cell_center(&before.doc.table, 0, 0));
                    if rt.find("table-delete-row").is_some() {
                        rt.try_click("table-delete-row").map_err(|e| format!("click table-delete-row: {e}"))?;
                        settle_work(rt);
                    } else {
                        let key = if back { Key::Backspace } else { Key::Delete };
                        send_key(rt, key, Mods::default());
                    }
                } else {
                    let key = if back { Key::Backspace } else { Key::Delete };
                    send_key(rt, key, Mods::default());
                }
            }
        }
        Action::ClickPillAddRow | Action::ClickPillDeleteRow | Action::ClickPillAddCol | Action::ClickPillDeleteCol => {
            if before.picked_kind_cell() {
                let (rows, cols) = (before.doc.table.rows, before.doc.table.cols);
                let key = match action {
                    Action::ClickPillAddRow => Some("table-add-row-below"),
                    Action::ClickPillDeleteRow => (rows > 1).then_some("table-delete-row"),
                    Action::ClickPillAddCol => Some("table-add-column-right"),
                    Action::ClickPillDeleteCol => (cols > 1).then_some("table-delete-column"),
                    _ => None,
                };
                if let Some(key) = key {
                    show_page(rt, 0, cell_center(&before.doc.table, 0, 0));
                    click_key(rt, key)?;
                }
            }
        }
        Action::ClickEmpty => {
            click_at(rt, 0, EMPTY_CLICK)?;
            if p.pill_leaks {
                // The planted fault: a cell stays picked after a click on empty page, so the pill
                // and its frame are still up though nothing should be picked.
                let pt = cell_center(&before.doc.table, 0, 0);
                elements::edit_table_at(&mut rt.state, 0, pt);
                settle_work(rt);
            }
        }
        Action::ClickScanWord => {
            click_at(rt, 1, SCAN_WORD_CLICK)?;
        }
    }
    Ok(())
}

impl Model {
    fn picked_kind_cell(&self) -> bool {
        matches!(self.picked, Picked::Cell { .. })
    }
}

pub(super) struct Observed {
    picked: Picked,
    typing_text: bool,
    typing_cell: bool,
    text_flows: Option<(bool, f32)>,
}

fn observed(rt: &Rt, m: &Model) -> Result<Observed, String> {
    let st = &rt.state;
    let kind = elements::picked_kind(st);
    let mut text_flows = None;
    let picked = match kind {
        None => Picked::None,
        Some(Kind::Text) => {
            let cur = elements::current(st).ok_or("Text picked without a current pick")?;
            match &cur.what {
                Element::Text(t) => {
                    if cur.page != 0 {
                        return Err(format!("text picked on page {}", cur.page));
                    }
                    let z = st.tab().map_or(1.0, |t| t.view.layout.zoom);
                    text_flows = Some((t.flows, (t.rect[3] - t.rect[1]) as f32 * z));
                    if t.lines.len() == 1 { Picked::Heading } else { Picked::Para }
                }
                _ => return Err("Text picked without a text element".into()),
            }
        }
        Some(Kind::Cell) => {
            let cur = elements::current(st).ok_or("Cell picked without a current pick")?;
            match &cur.what {
                Element::Cell { table, row, col } => {
                    if cur.page != 0 {
                        return Err(format!("cell picked on page {}", cur.page));
                    }
                    if let Some(why) = &table.why {
                        return Err(format!("picked table can't be changed: {why}"));
                    }
                    if table.rows != m.doc.table.rows || table.cols != m.doc.table.cols {
                        return Err(format!("picked table is {}x{}, expected {}x{}", table.rows, table.cols, m.doc.table.rows, m.doc.table.cols));
                    }
                    let cells = grid_of(table);
                    if cells.cells != m.doc.table.cells {
                        return Err(format!("picked table cells {:?}, expected {:?}", cells.cells, m.doc.table.cells));
                    }
                    let want = table_geometry(&m.doc.table);
                    if table.geom.xs.len() != want.xs.len()
                        || table.geom.ys.len() != want.ys.len()
                        || table.geom.xs.iter().zip(&want.xs).any(|(a, b)| (a - b).abs() > 0.75)
                        || table.geom.ys.iter().zip(&want.ys).any(|(a, b)| (a - b).abs() > 0.75)
                    {
                        return Err(format!("picked table edges {:?}/{:?}, expected {:?}/{:?}", table.geom.xs, table.geom.ys, want.xs, want.ys));
                    }
                    Picked::Cell { row: *row, col: *col }
                }
                _ => return Err("Cell picked without a cell element".into()),
            }
        }
        Some(Kind::Image) => {
            let (page, _) = picture::current(st).ok_or("Image picked without a picture pick")?;
            match *page {
                0 => Picked::Image0,
                1 => Picked::Scan,
                other => return Err(format!("an image picked on page {other}")),
            }
        }
    };
    let typing_text = st.edit.te.open.is_some();
    let typing = elements::typing(st);
    let typing_cell = typing && !typing_text && matches!(picked, Picked::Cell { .. });
    Ok(Observed { picked, typing_text, typing_cell, text_flows })
}

fn same_rect(a: [f64; 4], b: [f64; 4], tol: f64) -> bool {
    a.iter().zip(b).all(|(x, y)| (x - y).abs() <= tol)
}

fn check_rect(name: &str, got: Option<[f64; 4]>, want: Option<[f64; 4]>, tol: f64) -> Result<(), String> {
    match (got, want) {
        (None, None) => Ok(()),
        (Some(a), Some(b)) if same_rect(a, b, tol) => Ok(()),
        _ => Err(format!("{name} is {got:?}, expected {want:?}")),
    }
}

fn check_toolbar(rt: &Rt) -> Result<(), String> {
    let mut keys: Vec<String> = rt
        .elements()
        .into_iter()
        .filter_map(|e| e.key)
        .filter(|k| k.starts_with("tool-") && !k.starts_with("tool-wrap-") && k != "tool-group")
        .collect();
    keys.sort();
    keys.dedup();
    let mut want: Vec<String> = TOOLBAR.iter().map(|k| (*k).to_string()).collect();
    want.sort();
    if keys != want {
        return Err(format!("toolbar buttons {keys:?}, expected the default nine {want:?}"));
    }
    Ok(())
}

fn check(rt: &Rt, m: &Model) -> Result<(), String> {
    let st = &rt.state;
    let tab = st.tab().ok_or("no tab")?;
    let ed = tab.edit.editor.as_ref().ok_or("no editor")?;

    if let Some(e) = &st.edit.error {
        return Err(format!("sidebar edit error: {e}"));
    }
    if let Some(e) = elements::current_error(st) {
        return Err(format!("inline edit error: {e}"));
    }
    if rt.find("element-error").is_some() {
        return Err("element-error is shown".into());
    }

    let active = st.edit.mk.tool == Tool::Text;
    if active != m.tool_active {
        return Err(format!("Edit text tool active={active}, expected {}", m.tool_active));
    }

    let runs = edit_text::runs(&ed.doc, 0).map_err(|e| format!("page 0 runs: {e}"))?;
    let heading = runs.iter().find(|r| r.visible && r.text == HEADING_TEXT).map(|r| r.rect);
    let mut para_lines: Vec<[f64; 4]> = runs.iter().filter(|r| r.visible && PARA_LINES.iter().any(|l| *l == r.text)).map(|r| r.rect).collect();
    let para = if para_lines.is_empty() {
        None
    } else if para_lines.len() == 3 {
        Some(para_lines.drain(..).reduce(union_rect).unwrap())
    } else {
        return Err(format!("page 0 has {} paragraph lines, expected 3", para_lines.len()));
    };
    check_rect("heading", heading, m.doc.heading, 1.0)?;
    check_rect("paragraph", para, m.doc.para, 1.0)?;

    let imgs0 = page_images::list(&ed.doc, 0).map_err(|e| format!("page 0 images: {e}"))?;
    let image0 = match imgs0.as_slice() {
        [] => None,
        [one] => Some(one.rect),
        many => return Err(format!("page 0 has {} images, expected at most 1", many.len())),
    };
    let imgs1 = page_images::list(&ed.doc, 1).map_err(|e| format!("page 1 images: {e}"))?;
    let scan = match imgs1.as_slice() {
        [] => None,
        [one] => Some(one.rect),
        many => return Err(format!("page 1 has {} images, expected at most 1", many.len())),
    };
    check_rect("page 0 image", image0, m.doc.image0, 1.0)?;
    check_rect("page 1 scan image", scan, m.doc.scan, 1.0)?;

    let obs = observed(rt, m)?;
    if obs.picked != m.picked {
        return Err(format!("picked {:?}, expected {:?}", obs.picked, m.picked));
    }
    if obs.typing_text != m.typing_text.is_some() {
        return Err(format!("text editing open={}, expected {}", obs.typing_text, m.typing_text.is_some()));
    }
    if obs.typing_cell != m.typing_cell.is_some() {
        return Err(format!("cell editing open={}, expected {}", obs.typing_cell, m.typing_cell.is_some()));
    }
    if elements::typing(st) != (obs.typing_text || obs.typing_cell) {
        return Err(format!("typing={}, expected text={} cell={}", elements::typing(st), obs.typing_text, obs.typing_cell));
    }

    let want_geom = table_geometry(&m.doc.table);
    let tables = reader_ops::edit::table::page_tables(&ed.doc, 0, vec![want_geom.clone()], &[]).map_err(|e| format!("table read: {e}"))?;
    if tables.len() != 1 {
        return Err(format!("page 0 has {} tables, expected 1", tables.len()));
    }
    let t = &tables[0];
    if t.rows != m.doc.table.rows || t.cols != m.doc.table.cols {
        return Err(format!("table is {}x{}, expected {}x{}", t.rows, t.cols, m.doc.table.rows, m.doc.table.cols));
    }
    let cells = grid_of(t);
    if cells.cells != m.doc.table.cells {
        return Err(format!("table cells {:?}, expected {:?}", cells.cells, m.doc.table.cells));
    }
    if t.geom.xs.len() != want_geom.xs.len()
        || t.geom.ys.len() != want_geom.ys.len()
        || t.geom.xs.iter().zip(&want_geom.xs).any(|(a, b)| (a - b).abs() > 0.75)
        || t.geom.ys.iter().zip(&want_geom.ys).any(|(a, b)| (a - b).abs() > 0.75)
    {
        return Err(format!("table edges {:?}/{:?}, expected {:?}/{:?}", t.geom.xs, t.geom.ys, want_geom.xs, want_geom.ys));
    }

    let has = |k: &str| rt.find(k).is_some();
    let picked_text = matches!(m.picked, Picked::Heading | Picked::Para);
    let picked_cell = m.picked_kind_cell();
    let picked_image = matches!(m.picked, Picked::Image0 | Picked::Scan);

    // Nothing of the Edit tool's chrome belongs in the idle Select tool.
    if !m.tool_active {
        for k in ["table-pill", "text-select-frame", "table-frame", "table-cell-frame", "sign-frame", "text-handle-left", "text-handle-right"] {
            if has(k) {
                return Err(format!("{k} is shown with the Select tool"));
            }
        }
        for n in 0..8 {
            if has(&format!("sign-handle-{n}")) {
                return Err(format!("sign-handle-{n} is shown with the Select tool"));
            }
        }
    }

    let pill = m.tool_active && picked_cell;
    if has("table-pill") != pill {
        return Err(format!("table-pill present={}, expected {pill}", has("table-pill")));
    }
    if has("table-frame") != pill {
        return Err(format!("table-frame present={}, expected {pill}", has("table-frame")));
    }
    if has("table-cell-frame") != (pill && !obs.typing_cell) {
        return Err(format!("table-cell-frame present={}, expected {}", has("table-cell-frame"), pill && !obs.typing_cell));
    }
    if has("table-cell-edit") != (pill && obs.typing_cell) {
        return Err(format!("table-cell-edit present={}, expected {}", has("table-cell-edit"), pill && obs.typing_cell));
    }
    if pill {
        let (rows, cols) = (m.doc.table.rows, m.doc.table.cols);
        if has("table-delete-row") != (rows > 1) {
            return Err(format!("table-delete-row present={} with {rows} rows", has("table-delete-row")));
        }
        if has("table-delete-column") != (cols > 1) {
            return Err(format!("table-delete-column present={} with {cols} columns", has("table-delete-column")));
        }
        if !has("table-add-row-below") || !has("table-add-column-right") {
            return Err("the table pill is missing an add-row or add-column button".into());
        }
    } else {
        for k in ["table-delete-row", "table-delete-column", "table-add-row-below", "table-add-column-right"] {
            if has(k) {
                return Err(format!("{k} is shown without a picked cell"));
            }
        }
    }

    let text_frame = m.tool_active && picked_text && !obs.typing_text;
    if has("text-select-frame") != text_frame {
        return Err(format!("text-select-frame present={}, expected {text_frame}", has("text-select-frame")));
    }
    let want_handles = if text_frame {
        let (flows, height) = obs.text_flows.ok_or("picked text has no flows")?;
        if m.picked == Picked::Para && (!flows || height < 24.0) {
            return Err(format!("picked paragraph isn't reflowable or is too short: flows={flows}, height={height}"));
        }
        flows && height >= 24.0
    } else {
        false
    };
    if has("text-handle-left") != want_handles || has("text-handle-right") != want_handles {
        return Err(format!("text handles present {}/{}, expected {want_handles}", has("text-handle-left"), has("text-handle-right")));
    }

    let sign_frame = m.tool_active && picked_image;
    if has("sign-frame") != sign_frame {
        return Err(format!("sign-frame present={}, expected {sign_frame}", has("sign-frame")));
    }
    for n in 0..8 {
        let key = format!("sign-handle-{n}");
        if has(&key) != sign_frame {
            return Err(format!("{key} present={}, expected {sign_frame}", has(&key)));
        }
    }

    let mut field_obs = None;
    for e in rt.elements() {
        if e.key.as_deref() == Some("table-cell-edit") {
            field_obs = e.text;
            break;
        }
    }
    if let Some(ce) = &m.typing_cell {
        if let Some(text) = field_obs {
            if text != ce.field {
                return Err(format!("cell field shows {text:?}, expected {:?}", ce.field));
            }
        }
    }

    check_toolbar(rt)?;
    Ok(())
}

fn check_open(rt: &Rt) -> Result<(), String> {
    let st = &rt.state;
    if st.edit.mk.tool != Tool::Select {
        return Err("the fixture didn't open in the Select tool".into());
    }
    for k in ["table-pill", "text-select-frame", "table-frame", "table-cell-frame", "sign-frame", "element-error"] {
        if rt.find(k).is_some() {
            return Err(format!("{k} is shown on the idle page"));
        }
    }
    check_toolbar(rt)?;
    Ok(())
}

pub(super) struct DirectEditingHost;

impl Host for DirectEditingHost {
    type App = Desktop;
    type Action = (Action, Model, Model);
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let path = dir.join(FILE);
        std::fs::write(&path, fixture()).map_err(|e| Failure::assert("fixture", e.to_string()))?;
        let desktop = Desktop::start(dir)?;
        common::ok(
            HOST,
            desktop.run(move |rt| {
                rt.state.open_path(path);
                settle_work(rt);
                rt.state.hide_labels = true;
                settle_work(rt);
                // Create the editor once (arming Edit text makes it) and put the tool back down,
                // so every later check reads the fixture through the editor's own readers.
                markup::set_tool(&mut rt.state, Tool::Text);
                settle_work(rt);
                markup::set_tool(&mut rt.state, Tool::Select);
                settle_work(rt);
                check_open(rt)?;
                Ok(Snap::default())
            }),
        )?;
        Ok(desktop)
    }

    fn act(&self, app: &mut Desktop, (action, before, after): Self::Action, ctx: &HostCtx) -> Result<(), Failure> {
        let bug = ctx.bug.as_deref();
        let planted = Planted {
            pill_leaks: bug == Some(BUG),
            delete_drops_row: bug == Some(BUG_DELETE_CELL_DROPS_ROW),
            tab_stuck: bug == Some(BUG_TAB_STUCK),
            esc_noop: bug == Some(BUG_ESC_NOOP),
        };
        let label = format!("{HOST}/{action:?}");
        app.run(move |rt| {
            settle_work(rt);
            perform(rt, &action, &before, &planted)?;
            settle_work(rt);
            adjust_view(rt, &after);
            check(rt, &after).map_err(|e| format!("after {action:?}: {e}"))?;
            Ok(Snap::default())
        })
        .map_err(|e| Failure::assert(label, e))?;
        Ok(())
    }
}

pub(super) struct DirectEditing;

impl Test for DirectEditing {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some("Direct page editing through the real desktop app: picking, dragging and deleting the page's text and picture, picking, typing in, clearing and stepping through a table's cells, changing its rows and columns from the contextual pill, picking a scan's picture through its invisible words, undo and redo, and every piece of chrome staying with what's picked and nothing else".into()),
            max_steps: Some(16),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, DirectEditingHost)
    }

    fn state(&self) -> Model {
        initial_model()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        let m = &*w.state;
        let mut c = Vec::new();
        if !m.tool_active {
            c.push(Choice::exact(ToggleEdit).weight(6));
            if !m.undo.is_empty() {
                c.push(Choice::exact(Undo).weight(2));
            }
            if !m.redo.is_empty() {
                c.push(Choice::exact(Redo).weight(2));
            }
            return c;
        }
        c.push(Choice::exact(ToggleEdit).weight(2));
        c.push(Choice::exact(ClickEmpty).weight(3));
        c.push(Choice::exact(PressEscape).weight(2));
        if !m.undo.is_empty() {
            c.push(Choice::exact(Undo).weight(2));
        }
        if !m.redo.is_empty() {
            c.push(Choice::exact(Redo).weight(2));
        }
        if m.doc.heading.is_some() {
            c.push(Choice::exact(ClickHeading).weight(2));
            c.push(Choice::exact(DoubleClickHeading).weight(1));
            // While typing in the heading, dragging twice selects and then moves words inside the
            // open text field (standard field drag-and-drop), rather than moving the heading box.
            if m.typing_text != Some(Picked::Heading) {
                for (dx, dy) in [(-40, 0), (40, 0), (0, -12), (0, 12)] {
                    let r = drag_rect(m.doc.heading.unwrap(), dx as f64, dy as f64);
                    if r[0] >= 40.0 && r[1] >= 20.0 && r[2] <= 560.0 && r[3] <= 90.0 {
                        c.push(Choice::exact(DragHeading { dx, dy }).weight(1));
                    }
                }
            }
        }
        if m.doc.para.is_some() {
            c.push(Choice::exact(ClickPara).weight(2));
        }
        if m.doc.image0.is_some() {
            c.push(Choice::exact(ClickImage).weight(2));
            for (dx, dy) in [(-30, 0), (30, 0), (0, -20), (0, 20)] {
                let r = drag_rect(m.doc.image0.unwrap(), dx as f64, dy as f64);
                if r[0] >= 280.0 && r[1] >= 20.0 && r[2] <= 590.0 && r[3] <= 260.0 {
                    c.push(Choice::exact(DragImage { dx, dy }).weight(1));
                }
            }
        }
        c.push(Choice::exact(ClickScanWord).weight(if m.doc.scan.is_some() { 2 } else { 1 }));
        for row in 0..m.doc.table.rows {
            for col in 0..m.doc.table.cols {
                if m.doc.table.rows * m.doc.table.cols <= 20 || (row == 0 && col == 0) {
                    c.push(Choice::exact(ClickCell { row, col }).weight(1));
                }
            }
        }
        if m.picked_kind_cell() {
            if m.typing_cell.is_none() {
                c.push(Choice::exact(EnterCellTyping).weight(4));
            }
            c.push(Choice::exact(PressTab { shift: false }).weight(3));
            c.push(Choice::exact(PressTab { shift: true }).weight(3));
            if m.doc.table.rows < MAX_ROWS {
                c.push(Choice::exact(ClickPillAddRow).weight(1));
            }
            if m.doc.table.rows > 1 {
                c.push(Choice::exact(ClickPillDeleteRow).weight(1));
            }
            if m.doc.table.cols < MAX_COLS {
                c.push(Choice::exact(ClickPillAddCol).weight(1));
            }
            if m.doc.table.cols > 1 {
                c.push(Choice::exact(ClickPillDeleteCol).weight(1));
            }
        }
        if let Some(ce) = &m.typing_cell {
            for text in ["X", "42", "Red"] {
                if text != ce.field.as_str() {
                    c.push(Choice::exact(TypeInCell { text: text.to_string() }).weight(2));
                }
            }
        }
        if m.typing_text.is_none() && (m.typing_cell.is_some() || m.picked != Picked::None) {
            c.push(Choice::exact(PressDelete).weight(2));
            c.push(Choice::exact(PressBackspace).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let before = w.state.clone();
        apply_model(&mut w.state, &action);
        let after = w.state.clone();
        w.send(HOST, (action, before, after));
        Ok(())
    }
}
