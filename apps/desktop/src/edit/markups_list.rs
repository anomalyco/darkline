//! The markups list: a bottom drawer over the pages listing every markup and measurement of the
//! document in a sortable, filterable table, with inline subject and label editing, review
//! status menus, calibrated totals and CSV / PDF summary export.
//!
//! The rows are scanned from the editor's annotation tree once per document revision and cached in
//! `State`, so drawing the drawer never walks the PDF's annotations on every frame.

use crate::app::App;
use crate::chrome;
use reader_core::measure::{
    AnnotStatus, MeasureKind, format_area, format_length, format_volume, ltr_isolate,
};
use reader_i18n::t;
use reader_ops::edit::Op;
use reader_ops::edit::annots;
use reader_ops::edit::markup_summary::{
    MarkupRow, export_markup_summary_pdf, extract_all_markups, summarize, write_markups_csv,
};
use reader_ops::pdf::Ref;
use rune::time::Instant;
use rune::{
    Color, Cursor, Direction, Drag, El, FileDialogOptions, Icon, Key, KeyEvent, Phase, ScrollSpec, TextEdit,
    TextStyle, Tx, col, el, icon, row, text, text_input,
};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, ScrollBar};
use rune_theme_opencode::icons as ic;
use std::cell::RefCell;
use std::cmp::Ordering;
use std::sync::Arc;
use std::time::Duration;

/// The drawer's height when opened or reset.
pub const DEFAULT_H: f32 = 240.0;
/// The shortest the drawer may grow.
pub const MIN_H: f32 = 124.0;
/// The tallest the drawer may grow.
pub const MAX_H: f32 = 520.0;
/// The room always left for the document above the drawer.
pub const MIN_DOC_H: f32 = 160.0;

/// Below this height the footer totals are hidden to keep the rows readable.
const FOOTER_MIN_H: f32 = 152.0;
/// How long a neutral confirmation pill stays up.
const SHOWN: Duration = Duration::from_secs(4);
/// Arrow keys resize the drawer by this many points.
const KEY_STEP: f32 = 16.0;

static SORT_UP: Icon = Icon {
    name: "markups-sort-up",
    view: 16.0,
    body: r#"<path d="M4.5 9.5L8 6.5L11.5 9.5" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};
static SORT_DOWN: Icon = Icon {
    name: "markups-sort-down",
    view: 16.0,
    body: r#"<path d="M4.5 6.5L8 9.5L11.5 6.5" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"#,
};

/// Which page filter is active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum PageFilter {
    #[default]
    All,
    Current,
}

/// Which markup type filter is active.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum KindFilter {
    #[default]
    All,
    Measurements,
    Drawings,
    Text,
    Notes,
}

impl KindFilter {
    fn matches(self, row: &MarkupRow) -> bool {
        match self {
            KindFilter::All => true,
            KindFilter::Measurements => row.is_measurement,
            KindFilter::Drawings => {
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
            KindFilter::Text => {
                !row.is_measurement
                    && matches!(
                        row.kind.as_str(),
                        "Highlight" | "Underline" | "StrikeOut" | "Squiggly" | "FreeText"
                    )
            }
            KindFilter::Notes => !row.is_measurement && row.kind == "Note",
        }
    }
}

/// A sortable table column.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Page,
    Kind,
    Subject,
    Label,
    Value,
    Author,
    Status,
    Colour,
    Modified,
}

impl Field {
    fn id(self) -> &'static str {
        match self {
            Field::Page => "page",
            Field::Kind => "type",
            Field::Subject => "subject",
            Field::Label => "label",
            Field::Value => "value",
            Field::Author => "author",
            Field::Status => "status",
            Field::Colour => "colour",
            Field::Modified => "modified",
        }
    }
}

/// An inline-editable text field of a row.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum EditField {
    Subject,
    Label,
}

/// The row field being edited, and the value it had when editing began.
#[derive(Clone, Debug)]
struct Editing {
    tab: u64,
    page: usize,
    annot: Ref,
    field: EditField,
    original: String,
}

/// Cached markup rows for one document revision.
struct Cache {
    tab: u64,
    rev: u64,
    has_editor: bool,
    rows: Arc<Vec<MarkupRow>>,
}

impl Default for Cache {
    fn default() -> Self {
        Self { tab: u64::MAX, rev: u64::MAX, has_editor: false, rows: Arc::new(Vec::new()) }
    }
}

/// The markups list drawer's state.
pub struct State {
    pub open: bool,
    pub height: f32,
    pub query: TextEdit,
    page: PageFilter,
    kind: KindFilter,
    status: Option<AnnotStatus>,
    sort: Field,
    desc: bool,
    editing: Option<Editing>,
    text: TextEdit,
    cache: RefCell<Cache>,
    hint: Option<(String, Instant)>,
    error: Option<String>,
    editor_failed_tab: Option<u64>,
    editor_failed_rev: u64,
}

impl Default for State {
    fn default() -> Self {
        Self {
            open: false,
            height: DEFAULT_H,
            query: TextEdit::default(),
            page: PageFilter::All,
            kind: KindFilter::All,
            status: None,
            sort: Field::Page,
            desc: false,
            editing: None,
            text: TextEdit::default(),
            cache: RefCell::new(Cache::default()),
            hint: None,
            error: None,
            editor_failed_tab: None,
            editor_failed_rev: 0,
        }
    }
}

/// The drawer is shown: open, on a document that isn't in reading mode or presenting.
pub fn shown(s: &App) -> bool {
    s.edit.ml.open
        && s.tab().is_some_and(|t| t.doc.is_some() && !t.reading.on)
        && !crate::present::is_active(s)
}

/// The drawer's height in points, or zero when hidden. Never takes the document below
/// `MIN_DOC_H`, and never grows past `MAX_H`.
pub fn effective_height(s: &App, available_col_h: f32) -> f32 {
    if !shown(s) {
        return 0.0;
    }
    s.edit.ml.height.clamp(MIN_H, MAX_H.min((available_col_h - MIN_DOC_H).max(MIN_H)))
}

fn max_height(available_col_h: f32) -> f32 {
    MAX_H.min((available_col_h - MIN_DOC_H).max(MIN_H))
}

fn cache_key(tab: &crate::tab::Tab) -> (u64, u64, bool) {
    (tab.id, tab.edit.rev(), tab.edit.editor.is_some())
}

fn ensure_rows(s: &App) -> (Arc<Vec<MarkupRow>>, bool) {
    let Some(tab) = s.tab() else { return (Arc::new(Vec::new()), false) };
    let key = cache_key(tab);
    {
        let cache = s.edit.ml.cache.borrow();
        if cache.tab == key.0 && cache.rev == key.1 && cache.has_editor == key.2 {
            return (cache.rows.clone(), false);
        }
    }
    let rows = match tab.edit.editor.as_ref() {
        Some(ed) => extract_all_markups(&ed.doc).unwrap_or_default(),
        None => Vec::new(),
    };
    let rows = Arc::new(rows);
    let mut cache = s.edit.ml.cache.borrow_mut();
    cache.tab = key.0;
    cache.rev = key.1;
    cache.has_editor = key.2;
    cache.rows = rows.clone();
    (rows, true)
}

fn rows(s: &App) -> Arc<Vec<MarkupRow>> {
    ensure_rows(s).0
}

/// Toggle the markups list drawer.
pub fn toggle(s: &mut App) {
    if s.edit.ml.open {
        close(s);
    } else {
        open(s);
    }
}

/// Open the markups list drawer.
pub fn open(s: &mut App) {
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    // The annotation list is read from the editor's document; open it once so existing markups
    // are listed before the first edit.
    if s.tab().is_some_and(|t| t.edit.editor.is_none()) {
        let _ = super::editor(s);
    }
    if !s.edit.ml.open {
        s.edit.ml.open = true;
    }
    let _ = ensure_rows(s);
    s.mark_dirty();
    crate::tiles::sync(s);
}

/// Close the markups list drawer.
pub fn close(s: &mut App) {
    if !s.edit.ml.open {
        return;
    }
    s.edit.ml.open = false;
    cancel_edit(s);
    s.mark_dirty();
    crate::tiles::sync(s);
}

/// Whether an inline row edit field is open.
pub fn is_editing(s: &App) -> bool {
    s.edit.ml.editing.is_some()
}

/// Close the inline row edit without changing the annotation.
pub fn cancel_edit(s: &mut App) {
    if s.edit.ml.editing.take().is_some() {
        s.edit.ml.text = TextEdit::default();
        s.mark_dirty();
    }
}

/// Commit the inline row edit to the annotation.
pub fn commit_edit(s: &mut App) {
    let Some(editing) = s.edit.ml.editing.take() else { return };
    let value = s.edit.ml.text.text.trim().to_string();
    s.edit.ml.text = TextEdit::default();
    if value == editing.original.trim() {
        s.mark_dirty();
        return;
    }
    let Some(tab) = s.tab() else { return };
    if tab.id != editing.tab {
        return;
    }
    match editing.field {
        EditField::Subject => {
            apply_meta(s, editing.page, editing.annot, None, Some(value), None);
        }
        EditField::Label => {
            let Some(mut markup) = super::editor(s)
                .and_then(|ed| annots::list(&ed.doc, editing.page).ok())
                .and_then(|list| list.into_iter().find(|a| a.annot == editing.annot))
                .and_then(|a| a.markup)
            else {
                return;
            };
            let Some(md) = markup.measure.as_mut() else {
                return;
            };
            md.label = (!value.is_empty()).then_some(value);
            let page_scale = super::editor(s).and_then(|ed| reader_ops::edit::measure::page_scale(&ed.doc, editing.page));
            let lines = reader_ops::edit::measure::label_lines(&markup.shape, md, page_scale.as_ref(), true);
            if !lines.is_empty() {
                markup.contents = Some(lines.join("\n"));
            }
            let date = annots::stamp().1;
            super::apply(s, Op::EditMarkup { page: editing.page, annot: editing.annot, markup, date });
        }
    }
    s.mark_dirty();
}

fn apply_meta(
    s: &mut App,
    page: usize,
    annot: Ref,
    status: Option<AnnotStatus>,
    subject: Option<String>,
    contents: Option<String>,
) {
    let date = annots::stamp().1;
    super::apply(s, Op::SetAnnotMeta { page, annot, status, subject, contents, date });
}

fn filename_stem(name: &str) -> String {
    std::path::Path::new(name)
        .file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| name.to_string())
}

fn visible_owned(s: &App) -> Vec<MarkupRow> {
    let all = rows(s);
    // When invoked from File > Export while the panel is closed, export every markup instead of
    // silently omitting rows hidden by a leftover filter.
    if !shown(s) {
        return (*all).clone();
    }
    filtered_sorted(s, &all).into_iter().map(|i| all[i].clone()).collect()
}

/// Export the visible markups as CSV.
pub fn export_csv_dialog(s: &mut App, tx: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    if tab.doc.is_none() {
        return;
    }
    let stem = filename_stem(&tab.title);
    if super::editor(s).is_none() {
        s.edit.ml.error = Some(t::measure_export_failed().to_string());
        return;
    }
    let list = visible_owned(s);
    let csv = write_markups_csv(&list).into_bytes();
    let title = t::markups_export_csv().trim_end_matches('…').trim().to_string();
    let options = FileDialogOptions {
        title,
        file_name: Some(format!("{stem} - {}.csv", t::markups_title().to_lowercase())),
        ..Default::default()
    }
    .filter("CSV", &["csv"]);
    crate::files::export_bytes(s, tx, options, csv, t::measure_export_failed().to_string(), |s, result| match result {
        Ok(name) => {
            s.edit.ml.error = None;
            s.edit.ml.hint = Some((t::measure_export_saved(&name), Instant::now()));
        }
        Err(e) => {
            s.edit.ml.error = Some(e);
            s.edit.ml.hint = None;
        }
    });
}

/// Export the visible markups as a PDF summary.
pub fn export_summary_dialog(s: &mut App, tx: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    if tab.doc.is_none() {
        return;
    }
    let stem = filename_stem(&tab.title);
    let title_text = tab.title.clone();
    if super::editor(s).is_none() {
        s.edit.ml.error = Some(t::markups_summary_failed().to_string());
        return;
    }
    let list = visible_owned(s);
    let bytes = match export_markup_summary_pdf(&list, &title_text) {
        Ok(bytes) => bytes,
        Err(_) => {
            s.edit.ml.error = Some(t::markups_summary_failed().to_string());
            s.edit.ml.hint = None;
            return;
        }
    };
    let title = t::markups_export_summary_menu().trim_end_matches('…').trim().to_string();
    let options = FileDialogOptions {
        title,
        file_name: Some(format!("{stem} - {}.pdf", t::markups_title().to_lowercase())),
        ..Default::default()
    }
    .filter("PDF", &["pdf"]);
    crate::files::export_bytes(s, tx, options, bytes, t::markups_summary_failed().to_string(), |s, result| match result {
        Ok(name) => {
            s.edit.ml.error = None;
            s.edit.ml.hint = Some((t::markups_summary_saved(&name), Instant::now()));
        }
        Err(e) => {
            s.edit.ml.error = Some(e);
            s.edit.ml.hint = None;
        }
    });
}

/// The neutral confirmation hint, if one is showing.
pub fn pill_note(s: &App) -> Option<String> {
    s.edit
        .ml
        .hint
        .as_ref()
        .filter(|(_, at)| at.elapsed() < SHOWN)
        .map(|(words, _)| words.clone())
        .filter(|w| !w.is_empty())
}

/// The last export failure, in an error pill.
pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let title = s.edit.ml.error.clone()?;
    Some(chrome::error_pill(
        chrome::Failed { key: "markups-error", title, about: None, fix: None, details: None, close: dismiss_error },
        k,
    ))
}

fn dismiss_error(s: &mut App) {
    s.edit.ml.error = None;
}

/// Refresh the row cache and drop an expired hint; true when anything changed.
pub fn poll(s: &mut App) -> bool {
    let mut changed = false;
    if shown(s) {
        let current = s.tab().map(|t| (t.id, t.edit.rev(), t.edit.editor.is_some()));
        if let Some((tab_id, rev, has_editor)) = current {
            if s.edit.ml.editor_failed_tab.is_some_and(|id| id != tab_id) {
                s.edit.ml.editor_failed_tab = None;
                s.edit.ml.editor_failed_rev = 0;
            }
            let failed_this = s.edit.ml.editor_failed_tab == Some(tab_id)
                && s.edit.ml.editor_failed_rev == rev;
            if has_editor && s.edit.ml.editor_failed_tab == Some(tab_id) {
                s.edit.ml.editor_failed_tab = None;
            }
            if !has_editor && !failed_this {
                if super::editor(s).is_some() {
                    s.edit.ml.editor_failed_tab = None;
                    changed = true;
                } else {
                    s.edit.ml.editor_failed_tab = Some(tab_id);
                    s.edit.ml.editor_failed_rev = rev;
                }
            }
        }
        let (_, refreshed) = ensure_rows(s);
        changed |= refreshed;
    }
    let expired = s.edit.ml.hint.as_ref().is_some_and(|(_, at)| at.elapsed() >= SHOWN);
    if expired {
        s.edit.ml.hint = None;
        changed = true;
    }
    changed
}

// ---- Table model ----

fn filtered_sorted(s: &App, all: &[MarkupRow]) -> Vec<usize> {
    let ml = &s.edit.ml;
    let query = ml.query.text.trim().to_lowercase();
    let current = s.tab().map(|t| t.view.vis.current);
    let mut indices: Vec<usize> = all
        .iter()
        .enumerate()
        .filter(|(_, row)| {
            if ml.page == PageFilter::Current && current != Some(row.page) {
                return false;
            }
            if !ml.kind.matches(row) {
                return false;
            }
            if let Some(status) = ml.status
                && row.status != status
            {
                return false;
            }
            if !query.is_empty() {
                let hay = [
                    row.subject.as_str(),
                    row.label.as_str(),
                    row.contents.as_str(),
                    row.kind.as_str(),
                    row.author.as_str(),
                    row.display_value.as_str(),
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
        let ord = compare_rows(&all[a], &all[b], ml.sort);
        if ml.desc { ord.reverse() } else { ord }
    });
    indices
}

fn status_rank(status: AnnotStatus) -> usize {
    AnnotStatus::ALL.iter().position(|&s| s == status).unwrap_or(usize::MAX)
}

fn compare_rows(a: &MarkupRow, b: &MarkupRow, field: Field) -> Ordering {
    let ord = match field {
        Field::Page => a.page.cmp(&b.page).then(a.annot_index.cmp(&b.annot_index)),
        Field::Kind => a.kind.to_lowercase().cmp(&b.kind.to_lowercase()),
        Field::Subject => a.subject.to_lowercase().cmp(&b.subject.to_lowercase()),
        Field::Label => a.label.to_lowercase().cmp(&b.label.to_lowercase()),
        Field::Value => match (a.numeric_value, b.numeric_value) {
            (Some(x), Some(y)) => x.total_cmp(&y),
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (None, None) => a.display_value.cmp(&b.display_value),
        },
        Field::Author => a.author.to_lowercase().cmp(&b.author.to_lowercase()),
        Field::Status => status_rank(a.status).cmp(&status_rank(b.status)),
        Field::Colour => a.color_hex.cmp(&b.color_hex),
        Field::Modified => a.modified.cmp(&b.modified),
    };
    ord.then(a.page.cmp(&b.page)).then(a.annot_index.cmp(&b.annot_index))
}

const WIDE_COLS: [(Field, f32); 9] = [
    (Field::Page, 4.0),
    (Field::Kind, 9.0),
    (Field::Subject, 18.0),
    (Field::Label, 13.0),
    (Field::Value, 12.0),
    (Field::Author, 11.0),
    (Field::Status, 11.0),
    (Field::Colour, 5.0),
    (Field::Modified, 12.0),
];
const MEDIUM_COLS: [(Field, f32); 7] = [
    (Field::Page, 5.0),
    (Field::Kind, 9.0),
    (Field::Subject, 19.0),
    (Field::Label, 14.0),
    (Field::Value, 14.0),
    (Field::Status, 12.0),
    (Field::Colour, 6.0),
];
const COMPACT_COLS: [(Field, f32); 6] = [
    (Field::Page, 5.0),
    (Field::Kind, 12.0),
    (Field::Subject, 20.0),
    (Field::Label, 14.0),
    (Field::Value, 15.0),
    (Field::Status, 12.0),
];
const NARROW_COLS: [(Field, f32); 4] = [
    (Field::Page, 7.0),
    (Field::Subject, 27.0),
    (Field::Value, 25.0),
    (Field::Status, 11.0),
];
/// Beside a docked panel a drawer can be narrower than 360 pt, where four columns leave the
/// subject only a few characters: keep the page, what it is and its status, readable.
const TINY_COLS: [(Field, f32); 3] = [
    (Field::Page, 9.0),
    (Field::Subject, 64.0),
    (Field::Status, 27.0),
];

fn layout_cols(drawer_w: f32) -> Vec<(Field, f32)> {
    let spec: &[(Field, f32)] = if drawer_w >= 1020.0 {
        &WIDE_COLS
    } else if drawer_w >= 760.0 {
        &MEDIUM_COLS
    } else if drawer_w >= 520.0 {
        &COMPACT_COLS
    } else if drawer_w >= 360.0 {
        &NARROW_COLS
    } else {
        &TINY_COLS
    };
    let inner = (drawer_w - 20.0).max(0.0);
    let total: f32 = spec.iter().map(|(_, w)| *w).sum();
    let total = if total > 0.0 { total } else { 1.0 };
    let mut cols: Vec<(Field, f32)> =
        spec.iter().map(|&(field, weight)| (field, inner * weight / total)).collect();
    // "Page" plus its sort chevron needs room at every width tier; take it from Subject.
    const PAGE_MIN_W: f32 = 54.0;
    if let Some(pi) = cols.iter().position(|(field, _)| *field == Field::Page)
        && cols[pi].1 < PAGE_MIN_W
        && let Some(si) = cols.iter().position(|(field, _)| *field == Field::Subject)
    {
        let need = PAGE_MIN_W - cols[pi].1;
        let take = need.min(cols[si].1);
        cols[si].1 -= take;
        cols[pi].1 += take;
    }
    // Keep combined area/volume readouts (e.g. "27.88 m² / 4.18 m³") readable without clipping;
    // borrow spare width from Subject and Label before shrinking Value.
    const VALUE_MIN_W: f32 = 152.0;
    if let Some(vi) = cols.iter().position(|(field, _)| *field == Field::Value)
        && cols[vi].1 < VALUE_MIN_W
    {
        let mut need = VALUE_MIN_W - cols[vi].1;
        for donor in [Field::Subject, Field::Label] {
            if let Some(di) = cols.iter().position(|(field, _)| *field == donor) {
                let spare = (cols[di].1 - 80.0).max(0.0);
                let take = need.min(spare);
                cols[di].1 -= take;
                cols[vi].1 += take;
                need -= take;
            }
        }
    }
    cols
}

fn field_label(field: Field) -> &'static str {
    match field {
        Field::Page => t::markups_col_page(),
        Field::Kind => t::markups_col_type(),
        Field::Subject => t::markups_col_subject(),
        Field::Label => t::markups_col_label(),
        Field::Value => t::markups_col_value(),
        Field::Author => t::markups_col_author(),
        Field::Status => t::markups_col_status(),
        Field::Colour => t::markups_col_colour(),
        Field::Modified => t::markups_col_modified(),
    }
}

fn kind_text(row: &MarkupRow) -> String {
    if row.is_measurement {
        return match row.measure_kind {
            Some(MeasureKind::Length) => t::measure_length().to_string(),
            Some(MeasureKind::Perimeter) => t::measure_perimeter().to_string(),
            Some(MeasureKind::Area) => t::measure_area().to_string(),
            Some(MeasureKind::Count) => t::measure_count().to_string(),
            None => row.kind.clone(),
        };
    }
    match row.kind.as_str() {
        "Highlight" => t::markup_highlight().to_string(),
        "Underline" => t::markup_underline().to_string(),
        "StrikeOut" => t::markup_strike_through().to_string(),
        "Note" => t::markup_note().to_string(),
        "Rectangle" | "Square" => t::markup_rectangle().to_string(),
        "Circle" | "Ellipse" => t::markup_ellipse().to_string(),
        "Arrow" => t::markup_arrow().to_string(),
        "Line" => t::markup_line().to_string(),
        "FreeText" => t::markup_text_box().to_string(),
        "Redact" => t::markup_redact().to_string(),
        other => other.to_string(),
    }
}

fn status_label(status: AnnotStatus) -> &'static str {
    match status {
        AnnotStatus::None => t::markups_status_none(),
        AnnotStatus::Accepted => t::markups_status_accepted(),
        AnnotStatus::Rejected => t::markups_status_rejected(),
        AnnotStatus::Completed => t::markups_status_completed(),
        AnnotStatus::Cancelled => t::markups_status_cancelled(),
    }
}

fn status_icon(status: AnnotStatus) -> &'static Icon {
    match status {
        AnnotStatus::None => &ic::DASH,
        AnnotStatus::Accepted => &ic::CHECK,
        AnnotStatus::Rejected => &ic::XMARK_SMALL,
        AnnotStatus::Completed => &ic::CIRCLE_CHECK,
        AnnotStatus::Cancelled => &ic::CIRCLE_X,
    }
}

fn status_id(status: AnnotStatus) -> &'static str {
    match status {
        AnnotStatus::None => "none",
        AnnotStatus::Accepted => "accepted",
        AnnotStatus::Rejected => "rejected",
        AnnotStatus::Completed => "completed",
        AnnotStatus::Cancelled => "cancelled",
    }
}

fn status_from_id(id: &str) -> Option<AnnotStatus> {
    match id {
        "none" => Some(AnnotStatus::None),
        "accepted" => Some(AnnotStatus::Accepted),
        "rejected" => Some(AnnotStatus::Rejected),
        "completed" => Some(AnnotStatus::Completed),
        "cancelled" => Some(AnnotStatus::Cancelled),
        _ => None,
    }
}

fn swatch_color(rgb: [f64; 3]) -> Color {
    let [r, g, b] = rgb.map(|v| rune::color::srgb_decode(v.clamp(0.0, 1.0) as f32));
    Color { r, g, b, a: 1.0 }
}

// ---- Filters ----

fn filters_active(s: &App) -> bool {
    let ml = &s.edit.ml;
    !ml.query.text.trim().is_empty()
        || ml.page != PageFilter::All
        || ml.kind != KindFilter::All
        || ml.status.is_some()
}

fn clear_filters(s: &mut App) {
    let ml = &mut s.edit.ml;
    ml.query = TextEdit::default();
    ml.page = PageFilter::All;
    ml.kind = KindFilter::All;
    ml.status = None;
    s.mark_dirty();
}

fn open_type_menu(s: &mut App) {
    use crate::own_menu::{At, Item, Rows};
    let current = s.edit.ml.kind;
    let rows = Rows::new()
        .item(Item::new("all", t::markups_filter_type_all()).checked(current == KindFilter::All))
        .item(Item::new("measurements", t::markups_filter_type_measurements()).checked(current == KindFilter::Measurements))
        .item(Item::new("drawings", t::markups_filter_type_drawings()).checked(current == KindFilter::Drawings))
        .item(Item::new("text", t::markups_filter_type_text()).checked(current == KindFilter::Text))
        .item(Item::new("notes", t::markups_filter_type_notes()).checked(current == KindFilter::Notes));
    crate::own_menu::open(s, t::markups_filter_type(), rows.done(), At::Under("markups-filter-type".into()), |s, picked, _| {
        s.edit.ml.kind = match picked {
            "measurements" => KindFilter::Measurements,
            "drawings" => KindFilter::Drawings,
            "text" => KindFilter::Text,
            "notes" => KindFilter::Notes,
            _ => KindFilter::All,
        };
        s.mark_dirty();
    });
}

fn open_page_menu(s: &mut App) {
    use crate::own_menu::{At, Item, Rows};
    let current = s.edit.ml.page;
    let rows = Rows::new()
        .item(Item::new("all", t::markups_filter_page_all()).checked(current == PageFilter::All))
        .item(Item::new("current", t::markups_filter_page_current()).checked(current == PageFilter::Current));
    crate::own_menu::open(s, t::markups_filter_page(), rows.done(), At::Under("markups-filter-page".into()), |s, picked, _| {
        s.edit.ml.page = if picked == "current" { PageFilter::Current } else { PageFilter::All };
        s.mark_dirty();
    });
}

fn open_status_filter_menu(s: &mut App) {
    use crate::own_menu::{At, Item, Rows};
    let current = s.edit.ml.status;
    let mut rows = Rows::new().item(Item::new("all", t::markups_filter_status_all()).checked(current.is_none()));
    for status in AnnotStatus::ALL {
        rows = rows.item(
            Item::new(status_id(status), status_label(status))
                .icon(status_icon(status))
                .checked(current == Some(status)),
        );
    }
    crate::own_menu::open(s, t::markups_filter_status(), rows.done(), At::Under("markups-filter-status".into()), |s, picked, _| {
        s.edit.ml.status = if picked == "all" { None } else { status_from_id(picked) };
        s.mark_dirty();
    });
}

fn open_all_filters_menu(s: &mut App) {
    use crate::own_menu::{At, Item, Rows};
    let active_filters = filters_active(s);
    let ml = &s.edit.ml;
    let mut rows = Rows::new()
        .item(Item::new("page:all", t::markups_filter_page_all()).checked(ml.page == PageFilter::All))
        .item(Item::new("page:current", t::markups_filter_page_current()).checked(ml.page == PageFilter::Current))
        .group()
        .item(Item::new("type:all", t::markups_filter_type_all()).checked(ml.kind == KindFilter::All))
        .item(Item::new("type:measurements", t::markups_filter_type_measurements()).checked(ml.kind == KindFilter::Measurements))
        .item(Item::new("type:drawings", t::markups_filter_type_drawings()).checked(ml.kind == KindFilter::Drawings))
        .item(Item::new("type:text", t::markups_filter_type_text()).checked(ml.kind == KindFilter::Text))
        .item(Item::new("type:notes", t::markups_filter_type_notes()).checked(ml.kind == KindFilter::Notes))
        .group()
        .item(Item::new("status:all", t::markups_filter_status_all()).checked(ml.status.is_none()));
    for status in AnnotStatus::ALL {
        rows = rows.item(Item::new(format!("status:{}", status_id(status)), status_label(status)).checked(ml.status == Some(status)));
    }
    if active_filters {
        rows = rows.group().item(Item::new("clear", t::markups_filter_clear()));
    }
    crate::own_menu::open(s, t::filter(), rows.done(), At::Under("markups-filter".into()), |s, picked, _| {
        if picked == "clear" {
            clear_filters(s);
            return;
        }
        if let Some(rest) = picked.strip_prefix("page:") {
            s.edit.ml.page = if rest == "current" { PageFilter::Current } else { PageFilter::All };
        } else if let Some(rest) = picked.strip_prefix("type:") {
            s.edit.ml.kind = match rest {
                "measurements" => KindFilter::Measurements,
                "drawings" => KindFilter::Drawings,
                "text" => KindFilter::Text,
                "notes" => KindFilter::Notes,
                _ => KindFilter::All,
            };
        } else if let Some(rest) = picked.strip_prefix("status:") {
            s.edit.ml.status = if rest == "all" { None } else { status_from_id(rest) };
        }
        s.mark_dirty();
    });
}

fn open_export_menu(s: &mut App) {
    use crate::own_menu::{At, Item, Rows};
    let rows = Rows::new()
        .item(Item::new("markups-export-csv", t::markups_export_csv()))
        .item(Item::new("markups-export-summary", t::markups_export_summary()))
        .done();
    crate::own_menu::open(s, t::export_button(), rows, At::Under("markups-export-menu".into()), |s, picked, tx| match picked {
        "markups-export-csv" => export_csv_dialog(s, tx),
        "markups-export-summary" => export_summary_dialog(s, tx),
        _ => {}
    });
}

fn page_button_label(page: PageFilter) -> &'static str {
    match page {
        PageFilter::All => t::markups_filter_page(),
        PageFilter::Current => t::markups_filter_page_current(),
    }
}

fn type_button_label(kind: KindFilter) -> &'static str {
    match kind {
        KindFilter::All => t::markups_filter_type(),
        KindFilter::Measurements => t::markups_filter_type_measurements(),
        KindFilter::Drawings => t::markups_filter_type_drawings(),
        KindFilter::Text => t::markups_filter_type_text(),
        KindFilter::Notes => t::markups_filter_type_notes(),
    }
}

fn status_button_label(status: Option<AnnotStatus>) -> &'static str {
    match status {
        None => t::markups_filter_status(),
        Some(status) => status_label(status),
    }
}

fn filter_button(
    k: &Kit,
    label: &'static str,
    open: bool,
    key: &'static str,
    press: fn(&mut App),
) -> El {
    Button::new(label)
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .expanded(open)
        .label_with(move |font, ink| {
            row()
                .gap(2.0)
                .center_y()
                .child(text(label).font(font).color(ink))
                .child(icon(&ic::CHEVRON_DOWN, 10.0).color(ink).a11y_hidden())
        })
        .on_press(press)
        .build(k)
        .key(key)
}

// ---- Sorting, selection and editing ----

fn sort_by(s: &mut App, field: Field) {
    let ml = &mut s.edit.ml;
    if ml.sort == field {
        ml.desc = !ml.desc;
    } else {
        ml.sort = field;
        ml.desc = false;
    }
    s.mark_dirty();
}

fn select_row(s: &mut App, page: usize, annot: Ref, rect: [f32; 4]) {
    super::markup::close_bubble(s);
    s.edit.mk.picked = Some((page, annot));
    let (viewport, scale) = (s.viewport, s.scale);
    let Some(tab) = s.tab_mut() else { return };
    let l = &tab.view.layout;
    if page >= l.len() {
        return;
    }
    let marker = super::notes::MARKER;
    let z = l.zoom;
    let (top, bottom) = (l.tops[page] + rect[1] * z, l.tops[page] + rect[3].max(rect[1] + marker / z) * z);
    if top < tab.view.scroll[1] || bottom > tab.view.scroll[1] + viewport[1] {
        tab.view.scroll[1] = top - viewport[1] * 0.35;
    }
    let x = l.lefts[page] + rect[0] * z;
    if x < tab.view.scroll[0] || x + marker > tab.view.scroll[0] + viewport[0] {
        tab.view.scroll[0] = x - viewport[0] * 0.2;
    }
    tab.view.apply_scroll(viewport, scale);
    crate::tiles::sync(s);
}

fn start_edit(s: &mut App, page: usize, annot: Ref, field: EditField, value: String) {
    let Some(tab_id) = s.tab().map(|t| t.id) else { return };
    s.edit.mk.picked = Some((page, annot));
    s.edit.ml.editing = Some(Editing { tab: tab_id, page, annot, field, original: value.clone() });
    s.edit.ml.text = TextEdit::new(value);
    s.mark_dirty();
}

fn open_status_menu(s: &mut App, page: usize, annot: Ref, current: AnnotStatus, key: String) {
    use crate::own_menu::{At, Item, Rows};
    let mut rows = Rows::new();
    for status in AnnotStatus::ALL {
        rows = rows.item(
            Item::new(status_id(status), status_label(status))
                .icon(status_icon(status))
                .checked(status == current),
        );
    }
    crate::own_menu::open(s, t::markups_col_status(), rows.done(), At::Under(key), move |s, picked, _| {
        let Some(status) = status_from_id(picked) else { return };
        apply_meta(s, page, annot, Some(status), None, None);
        s.mark_dirty();
    });
}

// ---- Drawing ----

fn resize_handle(k: &Kit, available_col_h: f32) -> El {
    let c = &k.c;
    col()
        .key("markups-resize")
        .role("separator")
        .label(t::markups_resize_help())
        .help(t::markups_resize_help())
        .w_full()
        .h(8.0)
        .justify_center()
        .cursor(Cursor::ResizeRow)
        .focusable(true)
        .focus_ring(2.0, -1.0, c.border_focus)
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| {
            if d.phase == Phase::Down {
                d.data = if d.clicks == 2 { DEFAULT_H } else { s.edit.ml.height };
            }
            if d.phase != Phase::Move && d.phase != Phase::Down {
                return;
            }
            let next = (d.data - d.dy).clamp(MIN_H, max_height(available_col_h));
            if (s.edit.ml.height - next).abs() > f32::EPSILON {
                s.edit.ml.height = next;
                s.mark_dirty();
                tx.instant();
            }
        })
        .on_key(move |s: &mut App, ev: &KeyEvent, tx: &mut Tx| match &ev.key {
            Key::Up => {
                nudge_height(s, KEY_STEP, available_col_h, tx);
                true
            }
            Key::Down => {
                nudge_height(s, -KEY_STEP, available_col_h, tx);
                true
            }
            _ => false,
        })
        .child(el().w_full().h(1.0).fill(c.border_muted))
}

fn nudge_height(s: &mut App, delta: f32, available_col_h: f32, tx: &mut Tx) {
    let next = (s.edit.ml.height + delta).clamp(MIN_H, max_height(available_col_h));
    if (s.edit.ml.height - next).abs() > f32::EPSILON {
        s.edit.ml.height = next;
        s.mark_dirty();
        tx.instant();
    }
}

fn label_w(s: &str, font: TextStyle) -> f32 {
    rune::text::measure(s, &[], font, None).0.ceil()
}

fn button_w(s: &str, font: TextStyle) -> f32 {
    label_w(s, font) + 20.0
}

fn filter_button_w(s: &str, font: TextStyle) -> f32 {
    label_w(s, font) + 32.0
}

fn header(s: &App, k: &Kit, drawer_w: f32, total: usize, visible: usize) -> El {
    let c = &k.c;
    let ml = &s.edit.ml;
    let active = filters_active(s);
    let count_text = if active { t::markups_count_filtered(visible as u64, total as u64) } else { format!("{total}") };
    let split_file = crate::split::shown(s).then(|| s.tab().map(|t| t.title.clone())).flatten();
    let gap = 6.0_f32;
    let inner = (drawer_w - 20.0).max(0.0);
    let close_w = 24.0_f32;
    let small = k.ty.small;
    let title_w = label_w(t::markups_title(), k.ty.ui_medium) + gap + label_w(&count_text, small);
    let split_w = split_file.as_ref().map_or(0.0, |t| gap + label_w(t, small).min(160.0));
    let title_block_w = title_w + split_w;
    let search_desired = (drawer_w * 0.18).clamp(110.0, 220.0);
    let filters_w = filter_button_w(page_button_label(ml.page), small)
        + filter_button_w(type_button_label(ml.kind), small)
        + filter_button_w(status_button_label(ml.status), small);
    let clear_w = button_w(t::markups_filter_clear(), small);
    let csv_w = button_w(t::markups_export_csv(), small);
    let summary_w = button_w(t::markups_export_summary(), small);
    let export_menu_w = button_w(t::export_button(), small);
    let filter_single_w = label_w(t::filter(), small) + 38.0;
    let clear = if active { clear_w } else { 0.0 };
    let a_children = 9.0 + if active { 1.0 } else { 0.0 };
    let a_total = title_block_w + search_desired + filters_w + clear + csv_w + summary_w + close_w + gap * (a_children - 1.0);
    // Three layouts: all filters and both exports by name; a single filter and an export menu; and
    // a compact row with icon buttons and a shorter search field. Pick the first that fits the
    // drawer's real width in the current language, so nothing overlaps or leaves the panel.
    let (layout, show_title, show_clear, search_w) = if a_total + 8.0 <= inner {
        (0u8, true, active, search_desired)
    } else {
        let b_children = 6.0 + if active { 1.0 } else { 0.0 };
        let b_rest = title_block_w + filter_single_w + clear + export_menu_w + close_w + gap * (b_children - 1.0);
        let b_room = inner - b_rest;
        if b_room >= 86.0 {
            (1u8, true, active, search_desired.min(b_room - 6.0))
        } else {
            let icons = close_w * 3.0;
            let mut picked = (false, false, 0.0_f32);
            for (t, cflag) in [(true, active), (true, false), (false, active), (false, false)] {
                let children = 5.0 + if t { 1.0 } else { 0.0 } + if cflag { 1.0 } else { 0.0 };
                let base = if t { title_block_w } else { 0.0 }
                    + if cflag { clear_w } else { 0.0 }
                    + icons
                    + gap * (children - 1.0);
                let room = inner - base;
                if room >= 56.0 {
                    picked = (t, cflag, search_desired.min(room - 6.0));
                    break;
                }
            }
            if picked.2 <= 0.0 {
                let base = icons + gap * 4.0;
                picked = (false, false, (inner - base - 4.0).max(24.0));
            }
            (2u8, picked.0, picked.1, picked.2)
        }
    };
    let mut head = row().key("markups-head").w_full().h(40.0).px(10.0).gap(gap).center_y();
    if show_title {
        let mut titles = row()
            .key("markups-title")
            .gap(gap)
            .center_y()
            .shrink()
            .min_w(0.0)
            .child(text(t::markups_title()).font(k.ty.ui_medium).color(c.text_base).truncate().min_w(0.0).shrink())
            .child(text(count_text).font(k.ty.small.features(chrome::TNUM)).color(c.text_muted));
        if let Some(file) = &split_file {
            titles = titles.child(
                text(file.clone())
                    .key("markups-split-file")
                    .font(k.ty.small)
                    .color(c.text_faint)
                    .truncate()
                    .max_w(160.0)
                    .min_w(0.0)
                    .shrink(),
            );
        }
        head = head.child(titles);
    }
    // The input clips a long placeholder without an ellipsis. Keep the complete meaning in
    // its accessible name, and show the shortest localized prompt that fits.
    let hint = [t::markups_search_placeholder(), t::filter(), t::find()]
        .into_iter()
        .find(|s| label_w(s, k.ty.ui) + 18.0 <= search_w)
        .unwrap_or_default();
    head = head.child(
        text_input(&ml.query, k.ty.ui)
            .key("markups-search")
            .dir(Direction::Auto)
            .single_line()
            .label(t::markups_search_placeholder())
            .placeholder(hint.to_string(), c.text_muted)
            .w(search_w)
            .h(28.0)
            .px(8.0)
            .py(4.0)
            .radius(k.radius.md)
            .fill(c.bg_base)
            .border(1.0, c.border_base)
            .color(c.text_base)
            .caret(c.text_base, k.selection())
            .on_edit(|s: &mut App| &mut s.edit.ml.query),
    );
    match layout {
        0 => {
            head = head
                .child(filter_button(
                    k,
                    page_button_label(ml.page),
                    crate::own_menu::open_under(s, "markups-filter-page"),
                    "markups-filter-page",
                    open_page_menu,
                ))
                .child(filter_button(
                    k,
                    type_button_label(ml.kind),
                    crate::own_menu::open_under(s, "markups-filter-type"),
                    "markups-filter-type",
                    open_type_menu,
                ))
                .child(filter_button(
                    k,
                    status_button_label(ml.status),
                    crate::own_menu::open_under(s, "markups-filter-status"),
                    "markups-filter-status",
                    open_status_filter_menu,
                ));
            if show_clear {
                head = head.child(clear_button(k));
            }
            head = head
                .child(el().grow(1.0))
                .child(
                    Button::new(t::markups_export_csv())
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press(export_csv_dialog)
                        .build(k)
                        .key("markups-export-csv"),
                )
                .child(
                    Button::new(t::markups_export_summary())
                        .variant(ButtonVariant::GhostMuted)
                        .control_size(ControlSize::Small)
                        .on_press(export_summary_dialog)
                        .build(k)
                        .key("markups-export-summary"),
                );
        }
        1 => {
            head = head.child(
                Button::new(t::filter())
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .icon(&ic::SLIDERS)
                    .expanded(crate::own_menu::open_under(s, "markups-filter"))
                    .on_press(open_all_filters_menu)
                    .build(k)
                    .key("markups-filter"),
            );
            if show_clear {
                head = head.child(clear_button(k));
            }
            head = head.child(el().grow(1.0)).child(
                Button::new(t::export_button())
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .expanded(crate::own_menu::open_under(s, "markups-export-menu"))
                    .on_press(open_export_menu)
                    .build(k)
                    .key("markups-export-menu"),
            );
        }
        _ => {
            head = head.child(
                IconButton::new(&ic::SLIDERS)
                    .variant(IconButtonVariant::GhostMuted)
                    .label(t::filter())
                    .help(t::filter())
                    .expanded(crate::own_menu::open_under(s, "markups-filter"))
                    .on_press(open_all_filters_menu)
                    .build(k)
                    .key("markups-filter"),
            );
            if show_clear {
                head = head.child(clear_button(k));
            }
            head = head.child(el().grow(1.0)).child(
                IconButton::new(&ic::DOWNLOAD)
                    .variant(IconButtonVariant::GhostMuted)
                    .label(t::export_button())
                    .help(t::export_button())
                    .expanded(crate::own_menu::open_under(s, "markups-export-menu"))
                    .on_press(open_export_menu)
                    .build(k)
                    .key("markups-export-menu"),
            );
        }
    }
    head.child(
        IconButton::new(&ic::XMARK_SMALL)
            .variant(IconButtonVariant::GhostMuted)
            .label(t::close())
            .help(t::close())
            .on_press(close)
            .build(k)
            .key("markups-close"),
    )
}

fn clear_button(k: &Kit) -> El {
    Button::new(t::markups_filter_clear())
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(clear_filters)
        .build(k)
        .key("markups-filter-clear")
}

fn table_header(s: &App, k: &Kit, cols: &[(Field, f32)]) -> El {
    let c = &k.c;
    let ml = &s.edit.ml;
    let mut bar = row()
        .key("markups-cols")
        .w_full()
        .h(28.0)
        .px(10.0)
        .center_y()
        .border_sides([0.0, 0.0, 1.0, 0.0], c.border_muted);
    for &(field, w) in cols {
        let active = ml.sort == field;
        let label = field_label(field);
        let help = if active {
            if ml.desc { t::markups_sort_desc() } else { t::markups_sort_asc() }
        } else {
            label
        };
        let is_value = field == Field::Value;
        let mut heading = text(label)
            .font(k.ty.small_medium.features(chrome::TNUM))
            .color(c.text_muted)
            .truncate()
            .min_w(0.0)
            .grow(1.0)
            .shrink();
        if is_value {
            heading = heading.align(rune::Align::End);
        }
        let mut cell = row()
            .key(format!("markups-col-{}", field.id()))
            .role("button")
            .label(label)
            .help(help)
            .w(w)
            .h(28.0)
            .px(4.0)
            .gap(3.0)
            .center_y()
            .focusable(true)
            .focus_ring(2.0, -1.0, c.border_focus)
            .cursor(Cursor::Pointer)
            .on_press(move |s: &mut App| sort_by(s, field))
            .press_on_return()
            .child(heading);
        if is_value {
            cell = cell.justify_end().pr(16.0);
        }
        if active {
            cell = cell.child(
                icon(if ml.desc { &SORT_DOWN } else { &SORT_UP }, 10.0)
                    .color(c.text_accent)
                    .a11y_hidden(),
            );
        }
        bar = bar.child(cell);
    }
    bar
}

fn editing_input(s: &App, field: EditField, w: f32, k: &Kit) -> El {
    let c = &k.c;
    let label = match field {
        EditField::Subject => t::markups_col_subject(),
        EditField::Label => t::markups_col_label(),
    };
    text_input(&s.edit.ml.text, k.ty.small)
        .key("markups-edit")
        .dir(Direction::Auto)
        .autofocus()
        .single_line()
        .label(label)
        .placeholder(label.to_string(), c.text_faint)
        .w((w - 8.0).max(24.0))
        .h(24.0)
        .px(6.0)
        .py(2.0)
        .radius(k.radius.sm)
        .fill(c.bg_base)
        .border(1.0, c.border_focus)
        .color(c.text_base)
        .caret(c.text_base, k.selection())
        .on_edit(|s: &mut App| &mut s.edit.ml.text)
        .on_key(|s: &mut App, ev: &KeyEvent, _: &mut Tx| match &ev.key {
            Key::Enter => {
                commit_edit(s);
                true
            }
            Key::Escape => {
                cancel_edit(s);
                true
            }
            _ => false,
        })
        .on_focus_change(|s: &mut App, on: bool, _: &mut Tx| {
            if !on {
                commit_edit(s);
            }
        })
}

fn editable_cell(
    s: &App,
    row: &MarkupRow,
    field: EditField,
    w: f32,
    k: &Kit,
) -> El {
    let c = &k.c;
    let can_edit = field != EditField::Label || (row.is_measurement && row.editable);
    let tab_id = s.tab().map(|t| t.id);
    let editing = can_edit && s.edit.ml.editing.as_ref().is_some_and(|e| {
        Some(e.tab) == tab_id && e.page == row.page && e.annot == row.annot && e.field == field
    });
    let value = match field {
        EditField::Subject => row.subject.clone(),
        EditField::Label => row.label.clone(),
    };
    let (page, annot, rect) = (row.page, row.annot, row.rect.map(|v| v as f32));
    let edit_value = value.clone();
    let mut cell = rune::row()
        .w(w)
        .h(32.0)
        .px(4.0)
        .min_w(0.0)
        .center_y()
        .on_press(move |s: &mut App| {
            select_row(s, page, annot, rect);
        })
        .on_double_press(move |s: &mut App| {
            if can_edit {
                start_edit(s, page, annot, field, edit_value.clone());
            }
        });
    if editing {
        cell = cell.child(editing_input(s, field, w, k));
    } else {
        let empty = value.is_empty();
        cell = cell.child(
            text(value)
                .dir(Direction::Auto)
                .font(k.ty.small)
                .color(if empty { c.text_faint } else { c.text_base })
                .truncate()
                .min_w(0.0)
                .grow(1.0)
                .shrink(),
        );
    }
    cell
}

fn status_cell(s: &App, row: &MarkupRow, index: usize, w: f32, drawer_w: f32, k: &Kit) -> El {
    let c = &k.c;
    let key = format!("mu-status-{index}");
    let open = crate::own_menu::open_under(s, &key);
    let label = status_label(row.status);
    let glyph = status_icon(row.status);
    let (page, annot, current) = (row.page, row.annot, row.status);
    let menu_key = key.clone();
    let mut pill = rune::row()
        .key(key)
        .role("button")
        .label(label)
        .help(label)
        .h(22.0)
        .px(6.0)
        .gap(4.0)
        .radius(11.0)
        .center_y()
        .shrink()
        .fill(if open { c.pressed } else { c.bg_base })
        .border(1.0, c.border_muted)
        .focusable(true)
        .focus_ring(2.0, 1.0, c.border_focus)
        .cursor(Cursor::Pointer)
        .expanded(open)
        .on_press(move |s: &mut App| open_status_menu(s, page, annot, current, menu_key.clone()))
        .press_on_return();
    pill = if drawer_w < 520.0 {
        pill.px(4.0).child(icon(glyph, 14.0).color(c.icon_muted).a11y_hidden())
    } else {
        pill.child(icon(glyph, 12.0).color(c.icon_muted).a11y_hidden())
            .child(text(label).font(k.ty.small).color(c.text_base).truncate().min_w(0.0).shrink())
    };
    let pill = k.interactive(pill);
    rune::row().w(w).h(32.0).px(4.0).min_w(0.0).center_y().child(pill)
}

fn row_cell(
    s: &App,
    row: &MarkupRow,
    index: usize,
    field: Field,
    w: f32,
    drawer_w: f32,
    k: &Kit,
) -> El {
    let c = &k.c;
    match field {
        Field::Subject => editable_cell(s, row, EditField::Subject, w, k),
        Field::Label => editable_cell(s, row, EditField::Label, w, k),
        Field::Status => status_cell(s, row, index, w, drawer_w, k),
        Field::Page => rune::row().w(w).h(32.0).px(4.0).min_w(0.0).center_y().child(
            text((row.page + 1).to_string())
                .font(k.ty.small.features(chrome::TNUM))
                .color(c.text_muted)
                .truncate()
                .min_w(0.0)
                .grow(1.0)
                .shrink(),
        ),
        Field::Kind => {
            let mut cell = rune::row().w(w).h(32.0).px(4.0).gap(5.0).min_w(0.0).center_y();
            if drawer_w < 760.0 {
                cell = cell.child(
                    crate::edit::markup::swatch(swatch_color(row.color), 10.0, k).a11y_hidden(),
                );
            }
            cell.child(
                text(kind_text(row))
                    .font(k.ty.small)
                    .color(c.text_base)
                    .truncate()
                    .min_w(0.0)
                    .grow(1.0)
                    .shrink(),
            )
        }
        Field::Value => {
            let value = if row.display_value.is_empty() {
                String::new()
            } else {
                ltr_isolate(&row.display_value)
            };
            rune::row().w(w).h(32.0).px(4.0).pr(16.0).min_w(0.0).center_y().justify_end().child(
                text(value)
                    .font(k.ty.small.features(chrome::TNUM))
                    .color(c.text_base)
                    .truncate()
                    .min_w(0.0)
                    .shrink(),
            )
        }
        Field::Author => rune::row().w(w).h(32.0).px(4.0).min_w(0.0).center_y().child(
            text(row.author.clone())
                .dir(Direction::Auto)
                .font(k.ty.small)
                .color(c.text_muted)
                .truncate()
                .min_w(0.0)
                .grow(1.0)
                .shrink(),
        ),
        Field::Colour => rune::row()
            .w(w)
            .h(32.0)
            .px(4.0)
            .min_w(0.0)
            .center_y()
            .label(row.color_hex.clone())
            .child(crate::edit::markup::swatch(swatch_color(row.color), 12.0, k).a11y_hidden()),
        Field::Modified => rune::row().w(w).h(32.0).px(4.0).min_w(0.0).center_y().child(
            text(row.modified.clone())
                .dir(Direction::Ltr)
                .font(k.ty.small.features(chrome::TNUM))
                .color(c.text_muted)
                .truncate()
                .min_w(0.0)
                .grow(1.0)
                .shrink(),
        ),
    }
}

fn row_el(
    s: &App,
    row: &MarkupRow,
    index: usize,
    cols: &[(Field, f32)],
    drawer_w: f32,
    k: &Kit,
) -> El {
    let c = &k.c;
    let selected = s.edit.mk.picked == Some((row.page, row.annot));
    let rect = row.rect.map(|v| v as f32);
    let (page, annot) = (row.page, row.annot);
    let key = format!("markups-row-{page}-{}-{}-{}", annot.src, annot.num, annot.gn);
    let label = if row.subject.trim().is_empty() { kind_text(row) } else { row.subject.clone() };
    let mut r = rune::row()
        .key(key)
        .role("option")
        .label(label)
        .w_full()
        .h(32.0)
        .px(10.0)
        .min_w(0.0)
        .center_y()
        .focusable(true)
        .focus_selected(selected)
        .focus_ring(2.0, -2.0, c.border_focus);
    for &(field, w) in cols {
        r = r.child(row_cell(s, row, index, field, w, drawer_w, k));
    }
    let subject = row.subject.clone();
    let r = k
        .interactive(r.hover_group())
        .on_press(move |s: &mut App| select_row(s, page, annot, rect))
        .on_key(move |s: &mut App, ev: &KeyEvent, _: &mut Tx| match &ev.key {
            Key::Enter => {
                start_edit(s, page, annot, EditField::Subject, subject.clone());
                true
            }
            Key::Escape if is_editing(s) => {
                cancel_edit(s);
                true
            }
            _ => false,
        });
    if selected {
        r.fill(c.pressed)
    } else {
        r
    }
}

fn empty_state(k: &Kit, words: String, action: El, min_h: f32) -> El {
    col()
        .key("markups-empty-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(10.0)
        .child(
            col()
                .key("markups-empty")
                .w_full()
                .min_h(min_h)
                .center()
                .gap(6.0)
                .px(16.0)
                .py(4.0)
                .child(
                    text(words)
                        .font(k.ty.ui)
                        .color(k.c.text_muted)
                        .wrap()
                        .align(rune::Align::Center),
                )
                .child(action),
        )
}

fn footer(k: &Kit, list: &[MarkupRow]) -> Option<El> {
    let totals = summarize(list);
    let mut parts: Vec<String> = Vec::new();
    for (unit, value) in &totals.lengths {
        if value.is_finite() && *value != 0.0 {
            parts.push(t::markups_total_length(format_length(*value, *unit, false)));
        }
    }
    for (unit, value) in &totals.areas {
        if value.is_finite() && *value != 0.0 {
            parts.push(t::markups_total_area(format_area(*value, *unit, false)));
        }
    }
    for (unit, value) in &totals.volumes {
        if value.is_finite() && *value != 0.0 {
            parts.push(t::markups_total_volume(format_volume(*value, *unit, false)));
        }
    }
    if totals.counts > 0 {
        parts.push(t::markups_total_count(u64::from(totals.counts)));
    }
    if totals.unscaled > 0 {
        parts.push(t::markups_total_unscaled(totals.unscaled as u64));
    }
    if parts.is_empty() {
        return None;
    }
    let c = &k.c;
    let mut bar = row()
        .key("markups-totals")
        .role("status")
        .w_full()
        .h(28.0)
        .px(10.0)
        .gap(14.0)
        .center_y()
        .fill(c.layer_01)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted);
    for part in parts {
        bar = bar.child(
            text(part)
                .font(k.ty.small.features(chrome::TNUM))
                .color(c.text_muted)
                .truncate()
                .min_w(0.0)
                .shrink(),
        );
    }
    Some(bar)
}

/// The markups list drawer, or `None` when hidden. `available_col_h` is the room for the pages
/// and the drawer together.
pub fn drawer(s: &App, k: &Kit, available_col_h: f32) -> Option<El> {
    if !shown(s) {
        return None;
    }
    let c = &k.c;
    let h = effective_height(s, available_col_h);
    let drawer_w = s.canvas[0].max(0.0);
    let all = rows(s);
    let indices = filtered_sorted(s, &all);
    let total = all.len();
    let visible = indices.len();
    let filtered: Vec<MarkupRow> = indices.iter().map(|&i| all[i].clone()).collect();
    let cols = layout_cols(drawer_w);
    let footer_el = if h >= FOOTER_MIN_H && filtered.iter().any(|r| r.is_measurement) { footer(k, &filtered) } else { None };
    let foot_h = footer_el.as_ref().map_or(0.0, |_| 28.0);
    let empty = total == 0 || visible == 0;
    let show_cols = !empty || h >= 190.0;
    let cols_h = if show_cols { 28.0 } else { 0.0 };
    let content_h = (h - 8.0 - 40.0 - cols_h - foot_h).max(0.0);

    let mut root = col()
        .key("markups-drawer")
        .role("region")
        .label(t::markups_title())
        .w_full()
        .h(h)
        .fill(c.bg_base);
    root = root.child(resize_handle(k, available_col_h)).child(header(s, k, drawer_w, total, visible));
    if show_cols {
        root = root.child(table_header(s, k, &cols));
    }

    if total == 0 {
        let action = Button::new(t::markups_empty_action())
            .on_press(super::measure::open)
            .build(k)
            .key("markups-empty-action");
        root = root.child(empty_state(k, t::markups_empty().to_string(), action, content_h));
    } else if visible == 0 {
        let action = Button::new(t::markups_filter_clear())
            .variant(ButtonVariant::Ghost)
            .on_press(clear_filters)
            .build(k)
            .key("markups-empty-clear");
        root = root.child(empty_state(k, t::markups_empty_filtered().to_string(), action, content_h));
    } else {
        let mut list = col()
            .key("markups-list")
            .role("listbox")
            .label(t::markups_title())
            .focus_group()
            .w_full()
            .grow(1.0)
            .min_h(0.0)
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(10.0);
        for (index, &i) in indices.iter().enumerate() {
            list = list.child(row_el(s, &all[i], index, &cols, drawer_w, k));
        }
        root = root.child(list.scroll_bar(k));
    }

    if let Some(bar) = footer_el {
        root = root.child(bar);
    }
    Some(root)
}
