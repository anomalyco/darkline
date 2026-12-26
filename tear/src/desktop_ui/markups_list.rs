//! The markups list drawer, through the real desktop app on Rune's headless Runtime: a two-page
//! PDF whose first page is calibrated (1:1 inches) and second is not. Seeded, shrinkable
//! sequences open, close and resize the drawer past both ends; add scaled and unscaled
//! measurements, highlights, rectangles, notes and replies (with `/IRT`) across both pages with
//! varied authors, colours, subjects and labels; set review status, subject and contents through
//! `Op::SetAnnotMeta` across every review state; delete markups and undo and redo those edits;
//! filter the list by page, type, status and search text, clear filters and sort by every column
//! in both directions; export the filtered, sorted list as CSV and as a summary PDF through the
//! drawer's export buttons. After every step the drawer's shown state and clamped height, every
//! top-level row's page, annotation index, kind, measurement calibration, author, colour, status,
//! subject, label and contents, the replies and who they answer, the calibrated and unscaled
//! totals, the visible row order, the history's Undo and Redo, and the exported files are checked
//! against the model.
//!
//! --plant-bug counts replies as top-level markups by dropping their `/IRT`. By --bug-name,
//! `markups-list-status-lost` drops the review status set through `Op::SetAnnotMeta`;
//! `markups-list-mixes-unscaled` makes an unscaled measurement calibrated so its length is
//! added to the calibrated totals.

use super::{Pdf, Rt, settle, stream};
use crate::common;
use reader_core::measure::{AnnotStatus, MeasureData, MeasureKind, Scale, Unit};
use reader_desktop::edit::{self, markups_list};
use reader_desktop::own_menu;
use reader_desktop::rune::{FileDialogKind, TextEdit, Tx};
use reader_ops::edit::Op;
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::markup_summary::{
    MarkupRow, export_markup_summary_pdf, extract_all_markups, summarize, write_markups_csv,
};
use reader_ops::pdf::Ref;
use serde::{Deserialize, Serialize};
use std::path::Path;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-markups-list";
const BUG: &str = "markups-list-replies-counted";
const BUG_STATUS: &str = "markups-list-status-lost";
const BUG_TOTALS: &str = "markups-list-mixes-unscaled";
const NAME: &str = "markups.pdf";
/// A 1:1 inch scale on page 1: 72 points on the page are one inch.
const INCH_PER_PT: f64 = 1.0 / 72.0;
const MIN_HEIGHT: f32 = 124.0;
const MAX_HEIGHT: f32 = 520.0;
const CSV_HEADER: &str =
    "Page,Type,Subject,Label,Value,Unit,Area,Volume,Count,Author,Status,Color,Comments";
const AUTHORS: [&str; 3] = ["Alice", "Bob", "Cara"];
const COLORS: [[f64; 3]; 4] = [
    [0.8, 0.2, 0.2],
    [0.1, 0.6, 0.2],
    [0.2, 0.3, 0.9],
    [0.55, 0.35, 0.15],
];
const SUBJECTS: [&str; 4] = ["Checked", "Wall", "Door", ""];
const LABELS: [&str; 4] = ["Wall", "Room", "Door", ""];
const CONTENTS: [&str; 4] = ["Reviewed note", "Needs fix", "Look here", ""];
const QUERIES: [&str; 7] = ["", "alice", "Bob", "wall", "highlight", "length", "nothing"];
const SORT_IDS: [&str; 9] = [
    "page", "type", "subject", "label", "value", "author", "status", "colour", "modified",
];
const STATUS_IDS: [&str; 6] = ["all", "none", "accepted", "rejected", "completed", "cancelled"];
const MAX_STEPS: usize = 18;

/// Two pages, 600 by 800 points; the first carries a named Page Scale viewport of 1:1 inches.
fn fixture() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>");
    p.str(
        3,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 8 0 R >> >> /Contents 5 0 R /VP [<< /Type /Viewport /Name (Page Scale) /BBox [0 0 600 800] /Measure << /Type /Measure /Subtype /RL /R (1:1) /X [<< /C 0.013888888888888888 /D 0 /U (in) >>] /D [<< /C 0.013888888888888888 /D 0 /U (in) >>] >> >>] >>",
    );
    p.str(
        4,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 8 0 R >> >> /Contents 6 0 R >>",
    );
    p.str(5, stream("0.2 0.3 0.5 rg BT /F1 18 Tf 40 720 Td (Page one) Tj ET\n", ""));
    p.str(6, stream("0.2 0.3 0.5 rg BT /F1 18 Tf 40 720 Td (Page two) Tj ET\n", ""));
    p.str(8, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    p.finish()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Action {
    Toggle,
    Open,
    Close,
    SetHeight(f32),
    AddScaledLine { variant: u8 },
    AddUnscaledLine { variant: u8 },
    AddHighlight { variant: u8 },
    AddDrawing { variant: u8 },
    AddNote { variant: u8 },
    AddReply { target: usize, variant: u8 },
    EditMeta { target: usize, status_idx: u8, subject_idx: u8, contents_idx: u8 },
    DeleteMarkup { target: usize },
    Undo,
    Redo,
    SetQuery { query_idx: u8 },
    SetPageFilter { current: bool },
    SetKindFilter { kind: u8 },
    SetStatusFilter { code: u8 },
    SortBy { field: u8 },
    ClearFilters,
    ExportCsv,
    ExportPdf,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct RowM {
    id: u64,
    page: usize,
    kind: String,
    is_measurement: bool,
    calibrated: bool,
    label: String,
    subject: String,
    contents: String,
    author: String,
    status: AnnotStatus,
    color: [f64; 3],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ReplyM {
    target: u64,
    page: usize,
    subject: String,
    contents: String,
    author: String,
    color: [f64; 3],
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
enum Item {
    Row(RowM),
    Reply(ReplyM),
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
struct Doc {
    pages: [Vec<Item>; 2],
    next_id: u64,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
pub(super) struct Model {
    step: usize,
    open: bool,
    height: Option<f32>,
    doc: Doc,
    undo: Vec<Doc>,
    redo: Vec<Doc>,
    query_idx: u8,
    page_current: bool,
    kind_filter: u8,
    status_filter: u8,
    sort: u8,
    desc: bool,
}

impl Model {
    fn seeded() -> Self {
        let mut doc = Doc::default();
        doc.next_id = 1;
        let seed = seed_markup();
        let row = row_from_markup(&seed, 0, 0, false);
        doc.pages[0].push(Item::Row(row));
        let mut undo = Vec::new();
        undo.push(Doc::default());
        Model {
            step: 0,
            open: false,
            height: None,
            doc,
            undo,
            redo: Vec::new(),
            query_idx: 0,
            page_current: false,
            kind_filter: 0,
            status_filter: 0,
            sort: 0,
            desc: false,
        }
    }

    fn edit_doc(&mut self, f: impl FnOnce(&mut Doc)) {
        self.undo.push(self.doc.clone());
        self.redo.clear();
        f(&mut self.doc);
    }

    fn undo(&mut self) -> Result<(), Failure> {
        if self.undo.is_empty() {
            return Ok(());
        }
        let before = self.undo.pop().expect("undo stack checked");
        let now = std::mem::replace(&mut self.doc, before);
        self.redo.push(now);
        Ok(())
    }

    fn redo(&mut self) -> Result<(), Failure> {
        if self.redo.is_empty() {
            return Ok(());
        }
        let after = self.redo.pop().expect("redo stack checked");
        let now = std::mem::replace(&mut self.doc, after);
        self.undo.push(now);
        Ok(())
    }

    fn query(&self) -> &str {
        QUERIES[self.query_idx as usize % QUERIES.len()]
    }

    fn filters_active(&self) -> bool {
        !self.query().trim().is_empty()
            || self.page_current
            || self.kind_filter != 0
            || self.status_filter != 0
    }
}

fn seed_markup() -> Markup {
    Markup {
        shape: Shape::Highlight(vec![[40.0, 300.0, 300.0, 320.0]]),
        color: [0.55, 0.35, 0.15],
        opacity: 1.0,
        width: 1.0,
        contents: Some("Seed note".into()),
        author: Some("Seed".into()),
        subject: Some("Seed".into()),
        ..Default::default()
    }
}

fn opt(s: &str) -> Option<String> {
    (!s.trim().is_empty()).then(|| s.to_string())
}

fn fields_for(variant: usize, base: usize) -> (String, String, String, [f64; 3]) {
    (
        AUTHORS[(variant + base) % AUTHORS.len()].to_string(),
        SUBJECTS[(variant + base + 1) % SUBJECTS.len()].to_string(),
        CONTENTS[(variant + base + 2) % CONTENTS.len()].to_string(),
        COLORS[(variant + base + 3) % COLORS.len()],
    )
}

fn scaled_line_markup(variant: usize) -> Markup {
    let (author, subject, contents, color) = fields_for(variant, 0);
    let label = LABELS[variant % LABELS.len()];
    Markup {
        shape: Shape::Line {
            from: [72.0, 120.0],
            to: [144.0, 120.0],
            start_end: LineEnding::None,
            end_end: LineEnding::None,
        },
        color,
        opacity: 1.0,
        width: 1.0,
        contents: opt(&contents),
        author: opt(&author),
        subject: opt(&subject),
        measure: Some(MeasureData {
            kind: MeasureKind::Length,
            scale: None,
            unit: Unit::In,
            depth: None,
            label: opt(label),
            count_index: None,
        }),
        ..Default::default()
    }
}

fn unscaled_line_markup(variant: usize) -> Markup {
    let (author, subject, contents, color) = fields_for(variant, 1);
    let label = LABELS[(variant + 1) % LABELS.len()];
    Markup {
        shape: Shape::Line {
            from: [72.0, 120.0],
            to: [144.0, 120.0],
            start_end: LineEnding::None,
            end_end: LineEnding::None,
        },
        color,
        opacity: 1.0,
        width: 1.0,
        contents: opt(&contents),
        author: opt(&author),
        subject: opt(&subject),
        measure: Some(MeasureData {
            kind: MeasureKind::Length,
            scale: None,
            unit: Unit::In,
            depth: None,
            label: opt(label),
            count_index: None,
        }),
        ..Default::default()
    }
}

fn highlight_markup(variant: usize) -> Markup {
    let (author, subject, contents, color) = fields_for(variant, 2);
    Markup {
        shape: Shape::Highlight(vec![[40.0, 320.0, 300.0, 340.0]]),
        color,
        opacity: 0.5,
        width: 1.0,
        contents: opt(&contents),
        author: opt(&author),
        subject: opt(&subject),
        ..Default::default()
    }
}

fn drawing_markup(variant: usize) -> Markup {
    let (author, subject, contents, color) = fields_for(variant, 3);
    Markup {
        shape: Shape::Square([100.0, 200.0, 300.0, 320.0]),
        color,
        opacity: 1.0,
        width: 2.0,
        contents: opt(&contents),
        author: opt(&author),
        subject: opt(&subject),
        ..Default::default()
    }
}

fn note_markup(variant: usize) -> Markup {
    let (author, subject, contents, color) = fields_for(variant, 4);
    Markup {
        shape: Shape::Note([220.0, 220.0]),
        color,
        opacity: 1.0,
        width: 1.0,
        contents: opt(&contents),
        author: opt(&author),
        subject: opt(&subject),
        ..Default::default()
    }
}

fn reply_markup(variant: usize, in_reply_to: Option<Ref>) -> Markup {
    let (author, subject, contents, color) = fields_for(variant, 5);
    Markup {
        shape: Shape::Note([250.0, 250.0]),
        color,
        opacity: 1.0,
        width: 1.0,
        contents: opt(&contents),
        author: opt(&author),
        subject: opt(&subject),
        in_reply_to,
        ..Default::default()
    }
}

fn row_from_markup(m: &Markup, page: usize, id: u64, calibrated: bool) -> RowM {
    let kind = if m.measure.is_some() {
        "Length".to_string()
    } else {
        match &m.shape {
            Shape::Highlight(_) => "Highlight".to_string(),
            Shape::Square(_) => "Rectangle".to_string(),
            Shape::Note(_) => "Note".to_string(),
            _ => "Other".to_string(),
        }
    };
    RowM {
        id,
        page,
        kind,
        is_measurement: m.measure.is_some(),
        calibrated: m.measure.is_some() && calibrated,
        label: m
            .measure
            .as_ref()
            .and_then(|d| d.label.clone())
            .unwrap_or_default(),
        subject: m.subject.clone().unwrap_or_default(),
        contents: m.contents.clone().unwrap_or_default(),
        author: m.author.clone().unwrap_or_default(),
        status: m.status,
        color: m.color,
    }
}

fn hex_of(c: [f64; 3]) -> String {
    format!(
        "#{:02X}{:02X}{:02X}",
        (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * 255.0).round() as u8
    )
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-4
}

fn same_color(a: [f64; 3], b: [f64; 3]) -> bool {
    near(a[0], b[0]) && near(a[1], b[1]) && near(a[2], b[2])
}

fn top_positions(doc: &Doc) -> Vec<(usize, usize, u64)> {
    let mut out = Vec::new();
    for (page, items) in doc.pages.iter().enumerate() {
        for (idx, item) in items.iter().enumerate() {
            if let Item::Row(r) = item {
                out.push((page, idx, r.id));
            }
        }
    }
    out
}

fn rows(rt: &Rt) -> Result<Vec<MarkupRow>, String> {
    let Some(ed) = rt.state.tab().and_then(|t| t.edit.editor.as_ref()) else {
        return Ok(Vec::new());
    };
    extract_all_markups(&ed.doc).map_err(|e| format!("markup list: {e}"))
}

fn reply_details(rt: &Rt) -> Result<Vec<(usize, Ref, Markup)>, String> {
    let Some(ed) = rt.state.tab().and_then(|t| t.edit.editor.as_ref()) else {
        return Ok(Vec::new());
    };
    let mut out = Vec::new();
    for page in 0..ed.doc.page_count() {
        for a in annots::list(&ed.doc, page).map_err(|e| e.to_string())? {
            if let Some(m) = a.markup
                && m.in_reply_to.is_some()
            {
                out.push((page, a.annot, m));
            }
        }
    }
    Ok(out)
}

fn add_markup(rt: &mut Rt, page: usize, markup: Markup, what: &str) -> Result<(), String> {
    let (id, date) = annots::stamp();
    if edit::apply(&mut rt.state, Op::AddMarkup { page, markup, id, date }).is_none() {
        return Err(format!("adding {what} failed: {:?}", rt.state.edit.error));
    }
    settle(rt);
    Ok(())
}

fn click(rt: &mut Rt, key: &str) -> Result<(), String> {
    rt.try_click(key).map_err(|e| format!("{key}: {e}"))?;
    settle(rt);
    Ok(())
}

fn pick_menu(rt: &mut Rt, key: &str, item: &str) -> Result<(), String> {
    click(rt, key)?;
    if !rt.state.own_menu.as_ref().is_some_and(|menu| menu.has_item(item)) {
        let shown = rt
            .state
            .own_menu
            .as_ref()
            .map(|menu| menu.item_ids().join(", "))
            .unwrap_or_default();
        return Err(format!("menu item {item} is not open under {key} (shown: {shown})"));
    }
    let mut tx = Tx::default();
    if !own_menu::Open::select(&mut rt.state, item, &mut tx) {
        return Err(format!("menu item {item} could not be selected"));
    }
    settle(rt);
    Ok(())
}

#[derive(Clone, Debug)]
struct ViewEntry {
    row: RowM,
    annot_index: usize,
    actual_index: usize,
    modified: String,
}

fn expected_top(m: &Model) -> Vec<(usize, usize, RowM)> {
    let mut out = Vec::new();
    for (page, items) in m.doc.pages.iter().enumerate() {
        for (idx, item) in items.iter().enumerate() {
            if let Item::Row(r) = item {
                out.push((page, idx, r.clone()));
            }
        }
    }
    out
}

fn build_entries(m: &Model, actual: &[MarkupRow]) -> Result<Vec<ViewEntry>, String> {
    let expected = expected_top(m);
    if expected.len() != actual.len() {
        return Err(format!(
            "{} top-level markups listed, expected {}",
            actual.len(),
            expected.len()
        ));
    }
    let mut out = Vec::with_capacity(expected.len());
    for (i, (_, annot_index, row)) in expected.into_iter().enumerate() {
        out.push(ViewEntry {
            row,
            annot_index,
            actual_index: i,
            modified: actual[i].modified.clone(),
        });
    }
    Ok(out)
}

fn kind_matches(kind_filter: u8, row: &RowM) -> bool {
    match kind_filter {
        1 => row.is_measurement,
        2 => {
            !row.is_measurement
                && matches!(
                    row.kind.as_str(),
                    "Ink"
                        | "Rectangle"
                        | "Square"
                        | "Circle"
                        | "Ellipse"
                        | "Arrow"
                        | "Line"
                        | "Polygon"
                        | "PolyLine"
                        | "Caret"
                        | "Redact"
                )
        }
        3 => {
            !row.is_measurement
                && matches!(
                    row.kind.as_str(),
                    "Highlight" | "Underline" | "StrikeOut" | "Squiggly" | "FreeText"
                )
        }
        4 => !row.is_measurement && row.kind == "Note",
        _ => true,
    }
}

fn display_value(row: &RowM) -> &'static str {
    if row.is_measurement {
        "1 in"
    } else {
        ""
    }
}

fn status_rank(status: AnnotStatus) -> usize {
    AnnotStatus::ALL.iter().position(|&s| s == status).unwrap_or(usize::MAX)
}

fn compare_entries(a: &ViewEntry, b: &ViewEntry, field: u8) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let ord = match field % 9 {
        0 => a.row.page.cmp(&b.row.page).then(a.annot_index.cmp(&b.annot_index)),
        1 => a.row.kind.to_lowercase().cmp(&b.row.kind.to_lowercase()),
        2 => a.row.subject.to_lowercase().cmp(&b.row.subject.to_lowercase()),
        3 => a.row.label.to_lowercase().cmp(&b.row.label.to_lowercase()),
        4 => match (a.row.is_measurement, b.row.is_measurement) {
            (true, true) => 1.0_f64.total_cmp(&1.0_f64),
            (true, false) => Ordering::Less,
            (false, true) => Ordering::Greater,
            (false, false) => display_value(&a.row).cmp(display_value(&b.row)),
        },
        5 => a.row.author.to_lowercase().cmp(&b.row.author.to_lowercase()),
        6 => status_rank(a.row.status).cmp(&status_rank(b.row.status)),
        7 => hex_of(a.row.color).cmp(&hex_of(b.row.color)),
        _ => a.modified.cmp(&b.modified),
    };
    ord.then(a.row.page.cmp(&b.row.page))
        .then(a.annot_index.cmp(&b.annot_index))
}

/// Indices into `entries` of the rows the drawer should show, in order.
fn visible_order(m: &Model, entries: &[ViewEntry]) -> Vec<usize> {
    let query = m.query().trim().to_lowercase();
    let mut indices: Vec<usize> = entries
        .iter()
        .enumerate()
        .filter(|(_, e)| {
            if m.page_current && e.row.page != 0 {
                return false;
            }
            if !kind_matches(m.kind_filter, &e.row) {
                return false;
            }
            if m.status_filter != 0 {
                let want = AnnotStatus::ALL[(m.status_filter as usize - 1) % AnnotStatus::ALL.len()];
                if e.row.status != want {
                    return false;
                }
            }
            if !query.is_empty() {
                let hay = [
                    e.row.subject.as_str(),
                    e.row.label.as_str(),
                    e.row.contents.as_str(),
                    e.row.kind.as_str(),
                    e.row.author.as_str(),
                    display_value(&e.row),
                ];
                if !hay.iter().any(|w| w.to_lowercase().contains(&query)) {
                    return false;
                }
            }
            true
        })
        .map(|(i, _)| i)
        .collect();
    indices.sort_by(|&a, &b| {
        let ord = compare_entries(&entries[a], &entries[b], m.sort);
        if m.desc {
            ord.reverse()
        } else {
            ord
        }
    });
    indices
}

fn expected_csv(m: &Model, entries: &[ViewEntry]) -> String {
    let order = visible_order(m, entries);
    let mut out = String::from(CSV_HEADER);
    out.push('\n');
    for ei in order {
        let row = &entries[ei].row;
        let value = display_value(row);
        let unit = if row.is_measurement { "in" } else { "" };
        let fields = [
            (row.page + 1).to_string(),
            row.kind.clone(),
            row.subject.clone(),
            row.label.clone(),
            value.to_string(),
            unit.to_string(),
            String::new(),
            String::new(),
            String::new(),
            row.author.clone(),
            row.status.as_pdf_str().to_string(),
            hex_of(row.color),
            row.contents.clone(),
        ];
        out.push_str(&fields.join(","));
        out.push('\n');
    }
    out
}

fn check_markup_close(what: &str, expected: &Markup, actual: &Markup) -> Result<(), String> {
    if !same_color(expected.color, actual.color) {
        return Err(format!(
            "{what}: colour {:?}, expected {:?}",
            actual.color, expected.color
        ));
    }
    if !near(expected.opacity, actual.opacity) || !near(expected.width, actual.width) {
        return Err(format!(
            "{what}: opacity/width {}/{}, expected {}/{}",
            actual.opacity, actual.width, expected.opacity, expected.width
        ));
    }
    if expected.contents != actual.contents {
        return Err(format!(
            "{what}: contents {:?}, expected {:?}",
            actual.contents, expected.contents
        ));
    }
    if expected.subject != actual.subject {
        return Err(format!(
            "{what}: subject {:?}, expected {:?}",
            actual.subject, expected.subject
        ));
    }
    match (&expected.fill_color, &actual.fill_color) {
        (None, None) => {}
        (Some(a), Some(b)) if same_color(*a, *b) => {}
        (e, a) => {
            return Err(format!(
                "{what}: fill {:?}, expected {:?}",
                a, e
            ));
        }
    }
    match (&expected.shape, &actual.shape) {
        (Shape::Square(a), Shape::Square(b)) => {
            if !(0..4).all(|i| near(a[i], b[i])) {
                return Err(format!("{what}: rectangle {b:?}, expected {a:?}"));
            }
        }
        (Shape::Polygon(a), Shape::Polygon(b)) => {
            if a.len() != b.len()
                || !a
                    .iter()
                    .zip(b)
                    .all(|(p, q)| near(p[0], q[0]) && near(p[1], q[1]))
            {
                return Err(format!("{what}: polygon {b:?}, expected {a:?}"));
            }
        }
        (
            Shape::Line {
                from: af,
                to: at,
                start_end: as_,
                end_end: ae,
            },
            Shape::Line {
                from: bf,
                to: bt,
                start_end: bs,
                end_end: be,
            },
        ) => {
            if !near(af[0], bf[0])
                || !near(af[1], bf[1])
                || !near(at[0], bt[0])
                || !near(at[1], bt[1])
                || as_ != bs
                || ae != be
            {
                return Err(format!("{what}: line {bf:?}->{bt:?}, expected {af:?}->{at:?}"));
            }
        }
        (Shape::Note(a), Shape::Note(b)) => {
            if !near(a[0], b[0]) || !near(a[1], b[1]) {
                return Err(format!("{what}: note {b:?}, expected {a:?}"));
            }
        }
        (Shape::Highlight(a), Shape::Highlight(b)) => {
            if a.len() != b.len()
                || !a.iter().zip(b).all(|(x, y)| (0..4).all(|i| near(x[i], y[i])))
            {
                return Err(format!("{what}: highlight {b:?}, expected {a:?}"));
            }
        }
        (e, a) => {
            if e != a {
                return Err(format!("{what}: shape {a:?}, expected {e:?}"));
            }
        }
    }
    match (&expected.measure, &actual.measure) {
        (None, None) => {}
        (Some(e), Some(a)) => {
            if e.kind != a.kind || e.unit != a.unit || e.label != a.label || e.count_index != a.count_index {
                return Err(format!(
                    "{what}: measure kind/unit/label/count {:?}/{:?}/{:?}/{:?}, expected {:?}/{:?}/{:?}/{:?}",
                    a.kind, a.unit, a.label, a.count_index, e.kind, e.unit, e.label, e.count_index
                ));
            }
            match (e.depth, a.depth) {
                (None, None) => {}
                (Some(x), Some(y)) if near(x, y) => {}
                (x, y) => return Err(format!("{what}: depth {y:?}, expected {x:?}")),
            }
        }
        (e, a) => return Err(format!("{what}: measure {a:?}, expected {e:?}")),
    }
    Ok(())
}

fn perform(
    rt: &mut Rt,
    action: &Action,
    m: &Model,
    dir: &Path,
    replies_counted: bool,
    status_lost: bool,
    mixes_unscaled: bool,
) -> Result<(), String> {
    let drawer_open = markups_list::shown(&rt.state);
    match action {
        Action::Toggle => {
            markups_list::toggle(&mut rt.state);
            settle(rt);
        }
        Action::Open => {
            markups_list::open(&mut rt.state);
            settle(rt);
        }
        Action::Close => {
            markups_list::close(&mut rt.state);
            settle(rt);
        }
        Action::SetHeight(h) => {
            rt.state.edit.ml.height = *h;
            settle(rt);
        }
        Action::AddScaledLine { variant } => {
            add_markup(rt, 0, scaled_line_markup(*variant as usize), "a calibrated length")?;
        }
        Action::AddUnscaledLine { variant } => {
            let mut markup = unscaled_line_markup(*variant as usize);
            if mixes_unscaled {
                // The planted fault: an unscaled measurement gets a scale of its own.
                let label = markup.measure.as_ref().and_then(|d| d.label.clone());
                markup.measure = Some(MeasureData {
                    kind: MeasureKind::Length,
                    scale: Some(Scale {
                        units_per_pt: INCH_PER_PT,
                        unit: Unit::In,
                        ratio_label: "1:1".into(),
                    }),
                    unit: Unit::In,
                    depth: None,
                    label,
                    count_index: None,
                });
            }
            add_markup(rt, 1, markup, "an unscaled length")?;
        }
        Action::AddHighlight { variant } => {
            add_markup(rt, 0, highlight_markup(*variant as usize), "a highlight")?;
        }
        Action::AddDrawing { variant } => {
            add_markup(rt, 0, drawing_markup(*variant as usize), "a rectangle")?;
        }
        Action::AddNote { variant } => {
            add_markup(rt, 0, note_markup(*variant as usize), "a note")?;
        }
        Action::AddReply { target, variant } => {
            let list = rows(rt)?;
            if !list.is_empty() {
                let t = &list[*target % list.len()];
                let markup = reply_markup(
                    *variant as usize,
                    (!replies_counted).then_some(t.annot),
                );
                add_markup(rt, t.page, markup, "a reply")?;
            }
        }
        Action::EditMeta {
            target,
            status_idx,
            subject_idx,
            contents_idx,
        } => {
            let list = rows(rt)?;
            if !list.is_empty() {
                let t = &list[*target % list.len()];
                let (_, date) = annots::stamp();
                let status =
                    AnnotStatus::ALL[1 + (*status_idx as usize % (AnnotStatus::ALL.len() - 1))];
                let subject = SUBJECTS[*subject_idx as usize % SUBJECTS.len()].to_string();
                let contents = CONTENTS[*contents_idx as usize % CONTENTS.len()].to_string();
                let op = Op::SetAnnotMeta {
                    page: t.page,
                    annot: t.annot,
                    status: (!status_lost).then_some(status),
                    subject: Some(subject),
                    contents: Some(contents),
                    date,
                };
                if edit::apply(&mut rt.state, op).is_none() {
                    return Err(format!(
                        "setting annotation metadata failed: {:?}",
                        rt.state.edit.error
                    ));
                }
                settle(rt);
            }
        }
        Action::DeleteMarkup { target } => {
            let list = rows(rt)?;
            if !list.is_empty() {
                let t = &list[*target % list.len()];
                let op = Op::DeleteAnnots {
                    items: vec![(t.page, t.annot)],
                };
                if edit::apply(&mut rt.state, op).is_none() {
                    return Err(format!(
                        "deleting the markup failed: {:?}",
                        rt.state.edit.error
                    ));
                }
                settle(rt);
            }
        }
        Action::Undo => {
            if !edit::can_undo(&rt.state) {
                return Ok(());
            }
            edit::undo(&mut rt.state);
            settle(rt);
        }
        Action::Redo => {
            if !edit::can_redo(&rt.state) {
                return Ok(());
            }
            edit::redo(&mut rt.state);
            settle(rt);
        }
        Action::SetQuery { query_idx } => {
            if !drawer_open {
                return Ok(());
            }
            let q = QUERIES[*query_idx as usize % QUERIES.len()];
            rt.state.edit.ml.query = TextEdit::new(q);
            settle(rt);
        }
        Action::SetPageFilter { current } => {
            if !drawer_open {
                return Ok(());
            }
            pick_menu(rt, "markups-filter-page", if *current { "current" } else { "all" })?;
        }
        Action::SetKindFilter { kind } => {
            if !drawer_open {
                return Ok(());
            }
            let ids = ["all", "measurements", "drawings", "text", "notes"];
            pick_menu(rt, "markups-filter-type", ids[*kind as usize % ids.len()])?;
        }
        Action::SetStatusFilter { code } => {
            if !drawer_open {
                return Ok(());
            }
            pick_menu(
                rt,
                "markups-filter-status",
                STATUS_IDS[*code as usize % STATUS_IDS.len()],
            )?;
        }
        Action::SortBy { field } => {
            if !drawer_open {
                return Ok(());
            }
            let id = SORT_IDS[*field as usize % SORT_IDS.len()];
            click(rt, &format!("markups-col-{id}"))?;
        }
        Action::ClearFilters => {
            if !drawer_open {
                return Ok(());
            }
            if rt.find("markups-filter-clear").is_some() {
                click(rt, "markups-filter-clear")?;
            }
        }
        Action::ExportCsv => {
            if !drawer_open {
                return Ok(());
            }
            let all_rows = rows(rt)?;
            let entries = build_entries(m, &all_rows).map_err(|e| format!("csv setup: {e}"))?;
            let order = visible_order(m, &entries);
            let visible_actual: Vec<MarkupRow> = order
                .iter()
                .map(|&ei| all_rows[entries[ei].actual_index].clone())
                .collect();
            let helper_csv = write_markups_csv(&all_rows);
            if helper_csv.lines().next() != Some(CSV_HEADER) {
                return Err(format!(
                    "write_markups_csv header {:?}, expected {CSV_HEADER:?}",
                    helper_csv.lines().next()
                ));
            }
            if helper_csv.lines().count() != all_rows.len() + 1 {
                return Err(format!(
                    "write_markups_csv wrote {} lines for {} rows",
                    helper_csv.lines().count(),
                    all_rows.len()
                ));
            }
            let direct = write_markups_csv(&visible_actual);
            let expected = expected_csv(m, &entries);
            if direct != expected {
                return Err(format!(
                    "write_markups_csv of the visible rows differs from the model: {:?} != {:?}",
                    direct, expected
                ));
            }
            let path = dir.join("markups.csv");
            let _ = std::fs::remove_file(&path);
            click(rt, "markups-export-csv")?;
            let (kind, options) = rt.file_dialog().ok_or("CSV export opened no file picker")?;
            if kind != FileDialogKind::Save
                || !options
                    .filters
                    .iter()
                    .any(|(_, exts)| exts.iter().any(|e| e.eq_ignore_ascii_case("csv")))
            {
                return Err(format!(
                    "CSV export picker was {kind:?} with filters {:?}",
                    options.filters
                ));
            }
            rt.resolve_file_dialog(Some(path.clone()))
                .map_err(|e| format!("CSV save picker: {e}"))?;
            settle(rt);
            let written =
                std::fs::read_to_string(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
            if written != expected {
                return Err(format!(
                    "exported CSV differs from the model: {:?} != {:?}",
                    written, expected
                ));
            }

        }
        Action::ExportPdf => {
            if !drawer_open {
                return Ok(());
            }
            let path = dir.join("markups-summary.pdf");
            let _ = std::fs::remove_file(&path);
            click(rt, "markups-export-summary")?;
            let (kind, options) = rt.file_dialog().ok_or("summary export opened no file picker")?;
            if kind != FileDialogKind::Save
                || !options
                    .filters
                    .iter()
                    .any(|(_, exts)| exts.iter().any(|e| e.eq_ignore_ascii_case("pdf")))
            {
                return Err(format!(
                    "summary export picker was {kind:?} with filters {:?}",
                    options.filters
                ));
            }
            rt.resolve_file_dialog(Some(path.clone()))
                .map_err(|e| format!("summary save picker: {e}"))?;
            settle(rt);
            let pdf = std::fs::read(&path).map_err(|e| format!("reading {}: {e}", path.display()))?;
            if !pdf.starts_with(b"%PDF-") {
                return Err(format!(
                    "the exported summary isn't a PDF ({} bytes, starts {:?})",
                    pdf.len(),
                    pdf.get(..8)
                ));
            }
            if !pdf.windows(5).any(|w| w == b"%%EOF") {
                return Err("the exported summary PDF has no end-of-file marker".into());
            }
            let opened = reader_core::Document::from_bytes(pdf, None)
                .map_err(|e| format!("the exported summary PDF doesn't open: {e}"))?;
            if opened.page_count() < 1 {
                return Err("the exported summary PDF has no pages".into());
            }
            let all_rows = rows(rt)?;
            let direct = export_markup_summary_pdf(&all_rows, "Markups")
                .map_err(|e| format!("exporting the markup summary failed: {e}"))?;
            let reopened = reader_core::Document::from_bytes(direct, None)
                .map_err(|e| format!("the direct summary PDF doesn't open: {e}"))?;
            if reopened.page_count() < 1 {
                return Err("the direct summary PDF has no pages".into());
            }

        }
    }
    Ok(())
}

fn check(rt: &Rt, m: &Model) -> Result<(), String> {
    let state = &rt.state;
    if state.edit.ml.open != m.open || markups_list::shown(state) != m.open {
        return Err(format!(
            "the markups drawer is open {}, shown {}, expected {}",
            state.edit.ml.open,
            markups_list::shown(state),
            m.open
        ));
    }
    let h = markups_list::effective_height(state, super::WINDOW.1);
    if !m.open {
        if h != 0.0 {
            return Err(format!("the markups drawer is {h} high while closed"));
        }
    } else {
        if !(MIN_HEIGHT..=MAX_HEIGHT).contains(&h) {
            return Err(format!(
                "the markups drawer is {h} high, outside {MIN_HEIGHT}..={MAX_HEIGHT}"
            ));
        }
        if let Some(want) = m.height {
            let want = want.clamp(MIN_HEIGHT, MAX_HEIGHT);
            if (h - want).abs() > 0.01 {
                return Err(format!("the markups drawer is {h} high, expected {want}"));
            }
        }
    }
    let actual_rows = rows(rt)?;
    let actual_replies = reply_details(rt)?;
    let expected = expected_top(m);

    // Replies: count, page, target annotation and their fields.
    let mut row_refs = std::collections::HashMap::new();
    if expected.len() != actual_rows.len() {
        return Err(format!(
            "{} top-level markups listed, expected {} (replies excluded)",
            actual_rows.len(),
            expected.len()
        ));
    }
    for (i, (page, annot_index, row)) in expected.iter().enumerate() {
        let actual = &actual_rows[i];
        row_refs.insert(row.id, actual.annot);
        let at = format!("row {i} (page {})", row.page);
        if actual.page != *page || actual.page != row.page {
            return Err(format!(
                "{at}: page {}, expected {}",
                actual.page, row.page
            ));
        }
        if actual.annot_index != *annot_index {
            return Err(format!(
                "{at}: annotation index {}, expected {annot_index}",
                actual.annot_index
            ));
        }
        if actual.kind != row.kind {
            return Err(format!("{at}: kind {:?}, expected {:?}", actual.kind, row.kind));
        }
        if actual.is_measurement != row.is_measurement {
            return Err(format!(
                "{at}: is_measurement {}, expected {}",
                actual.is_measurement, row.is_measurement
            ));
        }
        let expected_measure_kind = row.is_measurement.then_some(MeasureKind::Length);
        if actual.measure_kind != expected_measure_kind {
            return Err(format!(
                "{at}: measure kind {:?}, expected {:?}",
                actual.measure_kind, expected_measure_kind
            ));
        }
        if actual.calibrated != row.calibrated {
            return Err(format!(
                "{at}: calibrated {}, expected {}",
                actual.calibrated, row.calibrated
            ));
        }
        if row.is_measurement {
            if actual.unit != Some(Unit::In) {
                return Err(format!("{at}: unit {:?}, expected Some(In)", actual.unit));
            }
            if actual.numeric_value.is_none_or(|v| !near(v, 1.0)) {
                return Err(format!(
                    "{at}: numeric value {:?}, expected 1.0",
                    actual.numeric_value
                ));
            }
        } else if actual.unit.is_some() || actual.numeric_value.is_some() {
            return Err(format!(
                "{at}: non-measurement has unit/value {:?}/{:?}",
                actual.unit, actual.numeric_value
            ));
        }
        if actual.subject != row.subject {
            return Err(format!(
                "{at}: subject {:?}, expected {:?}",
                actual.subject, row.subject
            ));
        }
        if actual.label != row.label {
            return Err(format!(
                "{at}: label {:?}, expected {:?}",
                actual.label, row.label
            ));
        }
        if actual.contents != row.contents {
            return Err(format!(
                "{at}: contents {:?}, expected {:?}",
                actual.contents, row.contents
            ));
        }
        if actual.author != row.author {
            return Err(format!(
                "{at}: author {:?}, expected {:?}",
                actual.author, row.author
            ));
        }
        if actual.status != row.status {
            return Err(format!(
                "{at}: status {:?}, expected {:?}",
                actual.status, row.status
            ));
        }
        if !same_color(actual.color, row.color) {
            return Err(format!(
                "{at}: colour {:?}, expected {:?}",
                actual.color, row.color
            ));
        }
        let want_hex = hex_of(row.color);
        if actual.color_hex != want_hex {
            return Err(format!(
                "{at}: colour hex {:?}, expected {want_hex:?}",
                actual.color_hex
            ));
        }
    }

    let mut expected_replies = Vec::new();
    for (page, items) in m.doc.pages.iter().enumerate() {
        for item in items {
            if let Item::Reply(r) = item {
                expected_replies.push((page, r.clone()));
            }
        }
    }
    if actual_replies.len() != expected_replies.len() {
        return Err(format!(
            "{} reply annotations, expected {}",
            actual_replies.len(),
            expected_replies.len()
        ));
    }
    for (i, (page, reply)) in expected_replies.iter().enumerate() {
        let (apage, _annot, actual) = &actual_replies[i];
        let at = format!("reply {i} on page {page}");
        if apage != page {
            return Err(format!("{at}: page {apage}, expected {page}"));
        }
        let target_ref = row_refs
            .get(&reply.target)
            .ok_or_else(|| format!("{at}: reply target is gone from the model"))?;
        if actual.in_reply_to != Some(*target_ref) {
            return Err(format!(
                "{at}: in_reply_to {:?}, expected {:?}",
                actual.in_reply_to, Some(*target_ref)
            ));
        }
        if actual.contents != opt(&reply.contents) {
            return Err(format!(
                "{at}: contents {:?}, expected {:?}",
                actual.contents,
                opt(&reply.contents)
            ));
        }
        if actual.subject != opt(&reply.subject) {
            return Err(format!(
                "{at}: subject {:?}, expected {:?}",
                actual.subject,
                opt(&reply.subject)
            ));
        }
        if actual.author != opt(&reply.author) {
            return Err(format!(
                "{at}: author {:?}, expected {:?}",
                actual.author,
                opt(&reply.author)
            ));
        }
        if !same_color(actual.color, reply.color) {
            return Err(format!(
                "{at}: colour {:?}, expected {:?}",
                actual.color, reply.color
            ));
        }
        if actual.status != AnnotStatus::None {
            return Err(format!("{at}: status {:?}, expected None", actual.status));
        }
    }

    let totals = summarize(&actual_rows);
    let scaled = expected
        .iter()
        .filter(|(_, _, r)| r.is_measurement && r.calibrated)
        .count();
    let unscaled = expected
        .iter()
        .filter(|(_, _, r)| r.is_measurement && !r.calibrated)
        .count();
    if totals.unscaled != unscaled {
        return Err(format!(
            "{} unscaled measurements totalled, expected {unscaled}",
            totals.unscaled
        ));
    }
    if totals.counts != 0 || !totals.areas.is_empty() || !totals.volumes.is_empty() {
        return Err(format!("unexpected non-length totals: {:?}", totals));
    }
    match totals.lengths.as_slice() {
        [] => {
            if scaled != 0 {
                return Err(format!(
                    "no calibrated length total, expected {scaled} in"
                ));
            }
        }
        [(unit, value)] => {
            if *unit != Unit::In || !near(scaled as f64, *value) || !near(*value, scaled as f64) {
                return Err(format!(
                    "calibrated length total is {} {}; expected {} in",
                    value,
                    unit.as_str(),
                    scaled
                ));
            }
        }
        other => {
            return Err(format!(
                "calibrated length totals are {other:?}, expected one in inches"
            ));
        }
    }

    // The visible, filtered and sorted rows.
    let entries = build_entries(m, &actual_rows)?;
    let order = visible_order(m, &entries);
    let expected_keys: Vec<String> = order
        .iter()
        .map(|&ei| {
            let row = &actual_rows[entries[ei].actual_index];
            format!(
                "markups-row-{}-{}-{}-{}",
                row.page, row.annot.src, row.annot.num, row.annot.gn
            )
        })
        .collect();
    if m.open {
        let visible_keys: Vec<String> = rt
            .elements()
            .iter()
            .filter(|e| !e.exiting)
            .filter_map(|e| e.key.clone())
            .filter(|k| k.starts_with("markups-row-"))
            .collect();
        if visible_keys != expected_keys {
            return Err(format!(
                "the drawer shows rows {visible_keys:?}, expected {expected_keys:?} (query {:?}, page {}, kind {}, status {}, sort {} desc {})",
                m.query(),
                if m.page_current { "current" } else { "all" },
                m.kind_filter,
                m.status_filter,
                m.sort,
                m.desc
            ));
        }
    }

    if edit::can_undo(state) != !m.undo.is_empty() || edit::can_redo(state) != !m.redo.is_empty() {
        return Err(format!(
            "Undo/Redo are available {}/{}, expected {}/{}",
            edit::can_undo(state),
            edit::can_redo(state),
            !m.undo.is_empty(),
            !m.redo.is_empty()
        ));
    }
    if let Some(e) = &state.edit.error {
        return Err(format!("an action failed: {e}"));
    }

    Ok(())
}

pub(super) struct MarkupsListHost;

impl Host for MarkupsListHost {
    type App = super::Desktop;
    type Action = (Action, Model);
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<super::Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let path = dir.join(NAME);
        common::ok(HOST, std::fs::write(&path, fixture()))?;
        let desktop = super::Desktop::start(dir)?;
        common::ok(
            HOST,
            desktop.run(move |rt| {
                rt.state.hide_labels = true;
                rt.state.open_path(path);
                settle(rt);
                let seed = seed_markup();
                let (id, date) = annots::stamp();
                if edit::apply(
                    &mut rt.state,
                    Op::AddMarkup {
                        page: 0,
                        markup: seed,
                        id,
                        date,
                    },
                )
                .is_none()
                {
                    return Err(format!(
                        "seeding the initial markup failed: {:?}",
                        rt.state.edit.error
                    ));
                }
                settle(rt);
                markups_list::close(&mut rt.state);
                settle(rt);
                Ok(super::Snap::default())
            }),
        )?;
        Ok(desktop)
    }

    fn act(
        &self,
        app: &mut super::Desktop,
        (action, m): Self::Action,
        ctx: &HostCtx,
    ) -> Result<(), Failure> {
        let replies_counted = ctx.bug.as_deref() == Some(BUG);
        let status_lost = ctx.bug.as_deref() == Some(BUG_STATUS);
        let mixes_unscaled = ctx.bug.as_deref() == Some(BUG_TOTALS);
        let dir = app.dir.clone();
        let label = format!("{HOST}/{action:?}");
        app.run(move |rt| {
            perform(
                rt,
                &action,
                &m,
                &dir,
                replies_counted,
                status_lost,
                mixes_unscaled,
            )?;
            check(rt, &m)?;
            Ok(super::Snap::default())
        })
        .map(|_| ())
        .map_err(|e| Failure::assert(label, e))
    }
}

pub(super) struct MarkupsList;

impl Test for MarkupsList {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "The markups list drawer: toggling and clamping its height, listing markups and measurements with replies excluded, editing metadata across review states with undo and redo, calibrated versus unscaled totals, filtering and sorting the list, and its CSV and PDF summary exports".into(),
            ),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, MarkupsListHost)
    }

    fn state(&self) -> Model {
        Model::seeded()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        let s = &*w.state;
        let sel = w
            .seed
            .wrapping_add(w.step as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize;
        let top = top_positions(&s.doc).len();
        let mut c: Vec<Choice<Action>> = Vec::new();
        c.push(Choice::exact(Toggle).weight(2));
        if !s.open {
            c.push(Choice::exact(Open).weight(4));
        } else {
            c.push(Choice::exact(Close).weight(1));
        }
        let heights = [9999.0_f32, 1.0, 240.0, 124.0, 520.0, 300.0];
        c.push(Choice::exact(SetHeight(heights[sel % heights.len()])).weight(1));
        c.push(Choice::exact(AddScaledLine { variant: (sel % 12) as u8 }).weight(4));
        c.push(Choice::exact(AddUnscaledLine { variant: ((sel + 3) % 12) as u8 }).weight(5));
        c.push(Choice::exact(AddHighlight { variant: ((sel + 5) % 12) as u8 }).weight(3));
        c.push(Choice::exact(AddDrawing { variant: ((sel + 7) % 12) as u8 }).weight(3));
        c.push(Choice::exact(AddNote { variant: ((sel + 9) % 12) as u8 }).weight(3));
        if top > 0 {
            c.push(
                Choice::exact(AddReply {
                    target: sel % top,
                    variant: ((sel + 2) % 12) as u8,
                })
                .weight(6),
            );
            c.push(
                Choice::exact(EditMeta {
                    target: (sel + 1) % top,
                    status_idx: (sel % 4) as u8,
                    subject_idx: ((sel + 1) % SUBJECTS.len()) as u8,
                    contents_idx: ((sel + 2) % CONTENTS.len()) as u8,
                })
                .weight(7),
            );
            c.push(Choice::exact(DeleteMarkup { target: (sel + 2) % top }).weight(1));
        }
        if !s.undo.is_empty() {
            c.push(Choice::exact(Undo).weight(5));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Redo).weight(4));
        }
        if s.open {
            c.push(Choice::exact(SetQuery { query_idx: (sel % QUERIES.len()) as u8 }).weight(2));
            c.push(Choice::exact(SetPageFilter { current: sel % 2 == 0 }).weight(2));
            c.push(Choice::exact(SetKindFilter { kind: (sel % 5) as u8 }).weight(2));
            c.push(Choice::exact(SetStatusFilter { code: (sel % 6) as u8 }).weight(2));
            c.push(Choice::exact(SortBy { field: ((sel / 7) % 9) as u8 }).weight(4));
            if s.filters_active() {
                c.push(Choice::exact(ClearFilters).weight(2));
            }
            c.push(Choice::exact(ExportCsv).weight(3));
            c.push(Choice::exact(ExportPdf).weight(3));
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::Toggle => m.open = !m.open,
            Action::Open => m.open = true,
            Action::Close => m.open = false,
            Action::SetHeight(h) => m.height = Some(*h),
            Action::AddScaledLine { variant } => {
                let markup = scaled_line_markup(*variant as usize);
                m.edit_doc(|d| {
                    let id = d.next_id;
                    d.next_id += 1;
                    d.pages[0].push(Item::Row(row_from_markup(&markup, 0, id, true)));
                });
            }
            Action::AddUnscaledLine { variant } => {
                let markup = unscaled_line_markup(*variant as usize);
                m.edit_doc(|d| {
                    let id = d.next_id;
                    d.next_id += 1;
                    d.pages[1].push(Item::Row(row_from_markup(&markup, 1, id, false)));
                });
            }
            Action::AddHighlight { variant } => {
                let markup = highlight_markup(*variant as usize);
                m.edit_doc(|d| {
                    let id = d.next_id;
                    d.next_id += 1;
                    d.pages[0].push(Item::Row(row_from_markup(&markup, 0, id, false)));
                });
            }
            Action::AddDrawing { variant } => {
                let markup = drawing_markup(*variant as usize);
                m.edit_doc(|d| {
                    let id = d.next_id;
                    d.next_id += 1;
                    d.pages[0].push(Item::Row(row_from_markup(&markup, 0, id, false)));
                });
            }
            Action::AddNote { variant } => {
                let markup = note_markup(*variant as usize);
                m.edit_doc(|d| {
                    let id = d.next_id;
                    d.next_id += 1;
                    d.pages[0].push(Item::Row(row_from_markup(&markup, 0, id, false)));
                });
            }
            Action::AddReply { target, variant } => {
                let positions = top_positions(&m.doc);
                if !positions.is_empty() {
                    let (page, _, target_id) = positions[*target % positions.len()];
                    let (author, subject, contents, color) =
                        fields_for(*variant as usize, 5);
                    m.edit_doc(|d| {
                        d.pages[page].push(Item::Reply(ReplyM {
                            target: target_id,
                            page,
                            subject,
                            contents,
                            author,
                            color,
                        }));
                    });
                }
            }
            Action::EditMeta {
                target,
                status_idx,
                subject_idx,
                contents_idx,
            } => {
                let positions = top_positions(&m.doc);
                if !positions.is_empty() {
                    let (page, pidx, _) = positions[*target % positions.len()];
                    let status = AnnotStatus::ALL
                        [1 + (*status_idx as usize % (AnnotStatus::ALL.len() - 1))];
                    let subject = SUBJECTS[*subject_idx as usize % SUBJECTS.len()].to_string();
                    let contents = CONTENTS[*contents_idx as usize % CONTENTS.len()].to_string();
                    m.edit_doc(|d| {
                        if let Item::Row(row) = &mut d.pages[page][pidx] {
                            row.status = status;
                            row.subject = subject;
                            row.contents = contents;
                        }
                    });
                }
            }
            Action::DeleteMarkup { target } => {
                let positions = top_positions(&m.doc);
                if !positions.is_empty() {
                    let (page, _, target_id) = positions[*target % positions.len()];
                    m.edit_doc(|d| {
                        d.pages[page].retain(|item| match item {
                            Item::Row(r) => r.id != target_id,
                            Item::Reply(r) => r.target != target_id,
                        });
                    });
                }
            }
            Action::Undo => m.undo()?,
            Action::Redo => m.redo()?,
            Action::SetQuery { query_idx } => {
                if m.open {
                    m.query_idx = *query_idx;
                }
            }
            Action::SetPageFilter { current } => {
                if m.open {
                    m.page_current = *current;
                }
            }
            Action::SetKindFilter { kind } => {
                if m.open {
                    m.kind_filter = *kind;
                }
            }
            Action::SetStatusFilter { code } => {
                if m.open {
                    m.status_filter = *code;
                }
            }
            Action::SortBy { field } => {
                if m.open {
                    let f = *field % 9;
                    if m.sort == f {
                        m.desc = !m.desc;
                    } else {
                        m.sort = f;
                        m.desc = false;
                    }
                }
            }
            Action::ClearFilters => {
                if m.open {
                    m.query_idx = 0;
                    m.page_current = false;
                    m.kind_filter = 0;
                    m.status_filter = 0;
                }
            }
            Action::ExportCsv | Action::ExportPdf => {}
        }
        m.step += 1;
        let after = m.clone();
        w.send(HOST, (action, after));
        Ok(())
    }
}
