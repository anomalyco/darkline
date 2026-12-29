//! A page's own tables, for the Edit tool: the cell picked or typed in, Tab from cell to cell, and
//! the pill of what can be done to its rows and columns, which only shows while a cell is picked.
//!
//! Tables are found by the export's reading of the page (`reader_export::page_tables`, on a
//! worker) and read into cells by the editor's (`reader_ops::edit::table`). A table just changed
//! can stop looking like one (cut to one row, given an empty column): those are remembered with the
//! edit that made them (`Known`), so undoing it forgets them.

use super::elements::{self, Element};
use crate::app::App;
use crate::own_menu::{Item, Rows};
use reader_core::{CancelToken, PageTheme};
use reader_i18n::t;
use reader_ops::edit::table::{self as engine, Cell, PageTable, TableChange, TableGeomIn, TableKind, TableSpan};
use reader_ops::edit::fonts::vertical_metrics;
use reader_ops::edit::{Align, FontSpec, Op, OpResult, StandardFont};
use reader_view_core::tiles::solid_color;
use rune::{Color, El, Icon, TextEdit, TextStyle, Tx, text, text_input};
use rune_kit::{ControlSize, IconButton, IconButtonVariant, Kit};
use rune_theme_opencode::icons as ic;
use std::cell::{Cell as Counter, RefCell};
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

pub static ICON: Icon = Icon { name: "table", view: 16.0, body: r#"<path d="M2.5 2.5H13.5V13.5H2.5V2.5ZM2.5 6.5H13.5M6.5 6.5V13.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
static ROW_ABOVE: Icon = Icon { name: "table-row-above", view: 16.0, body: r#"<path d="M2.5 9.5H13.5V13.5H2.5V9.5ZM8 2.5V6.5M6 4.5H10" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
static ROW_BELOW: Icon = Icon { name: "table-row-below", view: 16.0, body: r#"<path d="M2.5 2.5H13.5V6.5H2.5V2.5ZM8 9.5V13.5M6 11.5H10" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
static ROW_DELETE: Icon = Icon { name: "table-row-delete", view: 16.0, body: r#"<path d="M2.5 2.5H13.5V6.5H2.5V2.5ZM6.5 10L9.5 13M9.5 10L6.5 13" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
static COLUMN_LEFT: Icon = Icon { name: "table-column-left", view: 16.0, body: r#"<path d="M9.5 2.5H13.5V13.5H9.5V2.5ZM2.5 8H6.5M4.5 6V10" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
static COLUMN_RIGHT: Icon = Icon { name: "table-column-right", view: 16.0, body: r#"<path d="M2.5 2.5H6.5V13.5H2.5V2.5ZM9.5 8H13.5M11.5 6V10" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };
static COLUMN_DELETE: Icon = Icon { name: "table-column-delete", view: 16.0, body: r#"<path d="M2.5 2.5H6.5V13.5H2.5V2.5ZM10 6.5L13 9.5M13 6.5L10 9.5" fill="none" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round"/>"# };

/// The pill (DESIGN.md: bars and pills): its items one inset in all round, each a capsule
/// concentric with it.
const ITEM: f32 = 28.0;
const PAD: f32 = 4.0;
const GAP: f32 = 2.0;
const HEIGHT: f32 = ITEM + 2.0 * PAD;
/// How far it stands from its table, and from the foot of the pages, where the status pills are.
const OFF: f32 = 8.0;
const FOOT: f32 = 44.0;
/// How far inside a cell what's drawn on it stays, clear of the table's rules.
const RULE: f32 = 1.5;

type Tables = Arc<Mutex<HashMap<(u64, usize), Vec<Arc<PageTable>>>>>;

/// Where a document's page (`Document::id`) has tables.
type Found = ((u64, usize), Vec<[f64; 4]>);

/// The tables of page `page` as edits here left them, as of the edit marked `mark`
/// (`EditDoc::marks`): they count while that edit does.
struct Known {
    tab: u64,
    page: usize,
    mark: u64,
    tables: Vec<TableGeomIn>,
}

/// The most of those kept: undoing further back than this leaves a table to be found again.
const KNOWN: usize = 32;

/// `new` kept among `known`, `marks` its document's edits now: what was undone and can't come back
/// goes, and past `KNOWN` the oldest that a later edit of its page stands for.
fn keep(known: &mut Vec<Known>, new: Known, marks: &[u64]) {
    known.retain(|k| k.tab != new.tab || marks.contains(&k.mark) && (k.page, k.mark) != (new.page, new.mark));
    known.push(new);
    while known.len() > KNOWN {
        let later = |i: usize, k: &Known| known[i + 1..].iter().any(|l| (l.tab, l.page) == (k.tab, k.page));
        let old = known.iter().enumerate().position(|(i, k)| later(i, k)).unwrap_or(0);
        known.remove(old);
    }
}

/// A cell being typed in.
struct Typing {
    tab: u64,
    page: usize,
    table: Arc<PageTable>,
    row: usize,
    col: usize,
    from: String,
}

#[derive(Default)]
pub struct State {
    tables: Tables,
    asked: RefCell<HashSet<(u64, usize)>>,
    told: Arc<AtomicU64>,
    drawn_told: Counter<u64>,
    known: Vec<Known>,
    typing: Option<Typing>,
    pub(crate) text: TextEdit,
    /// Cells of tabs behind whose text couldn't be kept, with why: open again when their tab is.
    held: Vec<(Typing, TextEdit, String)>,
    /// Whether the page's menu offers Edit table at a point, by page (from the shown document
    /// alone: asking doesn't open the editor).
    found: RefCell<Option<Found>>,
}

impl State {
    /// Whether this state holds an input method composition.
    pub(super) fn composing(&self) -> bool {
        let State {
            tables: _, asked: _, told: _, drawn_told: _,
            known: _, typing: _, text, held,
            found: _,
        } = self;
        text.is_composing() || held.iter().any(|(_, t, _)| t.is_composing())
    }
}

// ---- Which tables a page has ----

fn geom(g: reader_export::TableGeom) -> TableGeomIn {
    TableGeomIn {
        rect: g.rect,
        xs: g.xs,
        ys: g.ys,
        spans: g.spans.iter().map(|s| TableSpan { row: s.row, col: s.col, rows: s.rows, cols: s.cols }).collect(),
        kind: match g.method {
            reader_export::TableMethod::Lattice => TableKind::Lattice,
            reader_export::TableMethod::Hybrid => TableKind::Hybrid,
            reader_export::TableMethod::Stream => TableKind::Stream,
        },
    }
}

/// The tables of page `page` that edits here made, as they are now.
fn known(s: &App, page: usize) -> Vec<TableGeomIn> {
    let Some(tab) = s.tab() else { return Vec::new() };
    let Some(ed) = tab.edit.editor.as_ref() else { return Vec::new() };
    let (marks, history) = (ed.doc.marks(), ed.doc.history());
    // The page's place, size or turning changed since: what's found on it now stands alone.
    let turned = |o: &Op| {
        matches!(
            o,
            Op::Rotate { .. } | Op::Crop { .. } | Op::Uncrop { .. } | Op::Resize { .. } | Op::ExpandPages { .. } | Op::SetPages { .. } | Op::InsertBlank { .. } | Op::InsertImages { .. } | Op::InsertScans { .. } | Op::Impose { .. }
        )
    };
    let last = s.edit.el.cells.known.iter().filter(|k| k.tab == tab.id && k.page == page).filter_map(|k| marks.iter().position(|m| *m == k.mark).map(|i| (i, k))).max_by_key(|(i, _)| *i);
    last.filter(|(i, _)| !history.iter().skip(i + 1).any(turned)).map(|(_, k)| k.tables.clone()).unwrap_or_default()
}

/// Page `page` of `doc` read into tables, with the ones `known`.
fn read(doc: &reader_core::Document, ed: &reader_ops::pdf::EditDoc, page: usize, known: &[TableGeomIn]) -> Vec<Arc<PageTable>> {
    let found: Vec<TableGeomIn> = reader_export::page_tables(doc, page, &CancelToken::new()).unwrap_or_default().into_iter().map(geom).collect();
    let all = engine::page_tables(ed, page, found.clone(), known).unwrap_or_else(|_| {
        // One that can't be read doesn't hide the others.
        found.into_iter().filter_map(|g| engine::page_tables(ed, page, vec![g], &[]).ok()).flatten().collect()
    });
    all.into_iter().map(Arc::new).collect()
}

/// Page `page`'s tables once a worker has read them; none till then. `now`: read here if they
/// aren't.
fn tables(s: &App, page: usize, now: bool) -> Option<Vec<Arc<PageTable>>> {
    let st = &s.edit.el.cells;
    let tab = s.tab()?;
    let (doc, ed) = (tab.doc.as_ref()?, tab.edit.editor.as_ref()?);
    let key = (doc.id(), page);
    let cached = || st.tables.lock().ok().and_then(|c| c.get(&key).cloned());
    if let Some(t) = cached() {
        return Some(t);
    }
    if now {
        let t = read(doc, &ed.doc, page, &known(s, page));
        if let Ok(mut c) = st.tables.lock() {
            c.retain(|k, _| k.0 == key.0);
            c.insert(key, t.clone());
        }
        return Some(t);
    }
    let first = {
        let mut asked = st.asked.borrow_mut();
        asked.retain(|k| k.0 == key.0);
        asked.insert(key)
    };
    if first {
        let (doc, ed, known, out, told, trace) = (doc.clone(), ed.doc.clone(), known(s, page), st.tables.clone(), st.told.clone(), s.trace);
        elements::off(s, "tables", move || {
            let t0 = rune::time::now();
            let t = read(&doc, &ed, page, &known);
            if trace {
                eprintln!("trace: edit: page {} read as {} tables in {:.1} ms", page + 1, t.len(), t0.elapsed().as_secs_f32() * 1000.0);
            }
            if let Ok(mut c) = out.lock() {
                c.retain(|k, _| k.0 == key.0);
                c.insert(key, t);
            }
            told.fetch_add(1, Ordering::Release);
            crate::boot::wake();
        });
        return cached();
    }
    None
}

/// The tables of page `page` that are edited as tables, if they're known: one whose page can't be
/// written again is left to its lines.
pub(super) fn areas(s: &App, page: usize) -> Option<Vec<[f64; 4]>> {
    Some(tables(s, page, false)?.iter().filter(|t| t.why.is_none()).map(|t| t.geom.rect).collect())
}

fn within(r: &[f64; 4], pt: [f64; 2]) -> bool {
    pt[0] >= r[0] && pt[0] <= r[2] && pt[1] >= r[1] && pt[1] <= r[3]
}

/// The table and cell under `pt` of page `page`.
pub(super) fn at(s: &App, page: usize, pt: [f64; 2], now: bool) -> Option<(Arc<PageTable>, usize, usize)> {
    tables(s, page, now)?.into_iter().rev().filter(|t| t.why.is_none() && within(&t.geom.rect, pt)).find_map(|t| {
        let c = t.cells.iter().find(|c| within(&c.rect, pt)).map(|c| (c.row, c.col))?;
        Some((t, c.0, c.1))
    })
}

/// The cell at (`row`, `col`) of `t`, merged ones by any place they cover.
pub(super) fn cell(t: &PageTable, row: usize, col: usize) -> Option<&Cell> {
    t.cells.iter().find(|c| (c.row..c.row + c.rows).contains(&row) && (c.col..c.col + c.cols).contains(&col))
}

/// Whether the page's menu offers Edit table at `pt` of page `page`.
pub fn offered(s: &App, page: usize, pt: [f64; 2]) -> bool {
    let Some(doc) = s.tab().and_then(|t| t.doc.as_ref()) else { return false };
    let key = (doc.id(), page);
    let mut found = s.edit.el.cells.found.borrow_mut();
    if found.as_ref().is_none_or(|f| f.0 != key) {
        *found = Some((key, reader_export::page_tables(doc, page, &CancelToken::new()).unwrap_or_default().iter().map(|t| t.rect).collect()));
    }
    found.as_ref().is_some_and(|f| f.1.iter().any(|r| within(r, pt)))
}

// ---- The picked cell ----

fn picked(s: &App) -> Option<(usize, Arc<PageTable>, usize, usize)> {
    let p = elements::current(s)?;
    match &p.what {
        Element::Cell { table, row, col } => Some((p.page, table.clone(), *row, *col)),
        Element::Text(_) => None,
    }
}

pub(super) fn is_picked(s: &App, page: usize, table: &PageTable, row: usize, col: usize) -> bool {
    picked(s).is_some_and(|(p, t, r, c)| p == page && t.geom.rect == table.geom.rect && (r, c) == (row, col))
}

/// A cell of the tab shown is being typed in.
pub(crate) fn typing(s: &App) -> bool {
    s.edit.el.cells.typing.as_ref().is_some_and(|t| s.tab().is_some_and(|tab| tab.id == t.tab))
}

#[cfg(any(test, feature = "updates"))]
pub(super) fn has_uncommitted(s: &App) -> bool {
    let c = &s.edit.el.cells;
    !c.held.is_empty() || c.typing.as_ref().is_some_and(|t| t.from != c.text.text)
}

#[cfg(any(test, feature = "fs"))]
pub(super) fn has_uncommitted_in(s: &App, tab: u64) -> bool {
    let c = &s.edit.el.cells;
    c.held.iter().any(|h| h.0.tab == tab) || c.typing.as_ref().is_some_and(|t| t.tab == tab && t.from != c.text.text)
}

/// A tab behind with a cell whose text couldn't be kept (`tab`: that tab only), by its place.
pub(super) fn held_in(s: &App, tab: Option<u64>) -> Option<usize> {
    let held = &s.edit.el.cells.held;
    s.tabs.iter().position(|t| tab.is_none_or(|id| id == t.id) && held.iter().any(|h| h.0.tab == t.id))
}

/// The tab shown has a cell whose text couldn't be kept while it was behind: open as it was left,
/// saying why. True when it did.
fn bring_back(s: &mut App) -> bool {
    let Some(id) = s.tab().map(|t| t.id) else { return false };
    let st = &mut s.edit.el.cells;
    if st.typing.is_some() {
        return false;
    }
    let Some(i) = st.held.iter().position(|h| h.0.tab == id) else { return false };
    let (t, text, words) = st.held.remove(i);
    if !elements::active(s) {
        super::markup::set_tool(s, super::markup::Tool::Text);
    }
    let at = cell(&t.table, t.row, t.col).map_or(t.table.geom.rect, |c| c.rect);
    elements::select(s, t.page, Element::Cell { table: t.table.clone(), row: t.row, col: t.col });
    s.edit.el.error = Some(elements::Failed { tab: id, page: t.page, at, words });
    s.edit.el.cells.text = text;
    s.edit.el.cells.typing = Some(t);
    s.edit.el.focus = Some("table-cell-edit");
    true
}

/// The picked cell typed in: the caret at `pt`, or its text selected (`all`), or the caret after it.
pub(super) fn open(s: &mut App, pt: Option<[f64; 2]>, all: bool) {
    let Some((page, table, row, col)) = picked(s) else { return };
    let Some(c) = cell(&table, row, col).cloned() else { return };
    if let Some(why) = &c.why {
        s.edit.te.note = Some(why.clone());
        return;
    }
    let Some(tab) = s.tab().map(|t| (t.id, t.view.layout.zoom)) else { return };
    let mut field = TextEdit::new(c.text.clone());
    let end = c.text.len();
    match pt {
        Some(pt) if !all => {
            let at = caret(&c, pt, tab.1);
            field.set_selection(at, at);
        }
        _ => field.set_selection(if all { 0 } else { end }, end),
    }
    field.focused = true;
    let st = &mut s.edit.el.cells;
    st.text = field;
    st.typing = Some(Typing { tab: tab.0, page, table, row, col, from: c.text });
    s.edit.el.focus = Some("table-cell-edit");
}

/// Where in cell `c`'s text a click at `pt` puts the caret: the line under it, then the nearest
/// place between its letters.
fn caret(c: &Cell, pt: [f64; 2], z: f32) -> usize {
    let Place { left, width, top, style } = place(c, &c.text, z);
    let lines = rune::text::measure_line_metrics(&c.text, style, Some(width));
    let mut y = (pt[1] - c.rect[1]) as f32 * z - top;
    let mut line = lines.last();
    for l in &lines {
        if y < l.line_height {
            line = Some(l);
            break;
        }
        y -= l.line_height;
    }
    let Some(l) = line else { return c.text.len() };
    let words = &c.text[l.range.clone()];
    let at = |b: usize| rune::text::measure(&words[..b], &[], style, None).0;
    let slack = (width - at(words.len())).max(0.0);
    let x = (pt[0] - c.rect[0]) as f32 * z - left - match c.align { Align::Left => 0.0, Align::Center => slack / 2.0, Align::Right => slack };
    let places = words.char_indices().map(|(i, _)| i).chain(std::iter::once(words.len()));
    l.range.start + places.min_by(|a, b| (at(*a) - x).abs().total_cmp(&(at(*b) - x).abs())).unwrap_or(0)
}

/// Esc in a cell: as it was, and picked.
pub fn cancel(s: &mut App) {
    s.edit.el.cells.typing = None;
    s.edit.el.error = None;
}

/// Typing given up with nothing kept.
pub(super) fn discard(s: &mut App) {
    s.edit.el.cells.typing = None;
}

pub(super) fn discard_tab(s: &mut App, tab: u64) {
    let st = &mut s.edit.el.cells;
    if st.typing.as_ref().is_some_and(|t| t.tab == tab) {
        st.typing = None;
    }
    st.held.retain(|h| h.0.tab != tab);
    st.known.retain(|k| k.tab != tab);
}

/// What's typed in a cell kept as its text, as one edit; the cell is picked. False when it can't
/// be: it stays open, saying why (in a tab behind, once that tab is shown again: what's done in
/// this one goes ahead).
pub(super) fn commit(s: &mut App) -> bool {
    if bring_back(s) {
        return false;
    }
    let words = s.edit.el.cells.text.text.clone();
    let Some(t) = s.edit.el.cells.typing.take() else { return true };
    if words == t.from {
        return true;
    }
    let op = Op::EditCell { page: t.page, table: t.table.geom.clone(), row: t.row, col: t.col, text: words.clone() };
    if s.tab().is_none_or(|tab| tab.id != t.tab) {
        // Its tab went behind: the edit is made there.
        if let Some(i) = s.tabs.iter().position(|tab| tab.id == t.tab)
            && !super::apply_at(s, i, op)
        {
            let why = t::edit_couldnt_change_table(s.edit.error.take().unwrap_or_default());
            let text = std::mem::take(&mut s.edit.el.cells.text);
            s.edit.el.cells.held.push((t, text, why));
        }
        return true;
    }
    let face = cell(&t.table, t.row, t.col).map(|c| Face { cell: c.clone(), words });
    let before = known(s, t.page);
    match super::apply(s, op) {
        Some(OpResult::Table { table: Some(table), .. }) => {
            remember(s, t.page, before, &t.table, Some(&table));
            if let Some(f) = face {
                elements::linger_cell(s, t.page, f);
            }
            elements::select(s, t.page, Element::Cell { table: Arc::new(table), row: t.row, col: t.col });
            true
        }
        Some(_) => true,
        None => {
            let at = cell(&t.table, t.row, t.col).map_or(t.table.geom.rect, |c| c.rect);
            elements::fail(s, t.page, at, t::edit_couldnt_change_table);
            s.edit.el.cells.typing = Some(t);
            false
        }
    }
}

/// The page's tables after an edit turned `old` into `new` (none: deleted), kept with the edit.
/// What was below it went only as far as the edit says: a row taken out leaves it, and one put in
/// may have had room.
fn remember(s: &mut App, page: usize, mut tables: Vec<TableGeomIn>, old: &PageTable, new: Option<&PageTable>) {
    let r = old.geom.rect;
    tables.retain(|t| !(t.rect[0] < r[2] && t.rect[2] > r[0] && t.rect[1] < r[3] && t.rect[3] > r[1]));
    if let Some(n) = new {
        let dy = n.shifted_below;
        for t in tables.iter_mut().filter(|t| t.rect[1] >= r[3]) {
            (t.rect[1], t.rect[3]) = (t.rect[1] + dy, t.rect[3] + dy);
            t.ys.iter_mut().for_each(|y| *y += dy);
        }
        tables.push(n.geom.clone());
    }
    let Some(tab) = s.tab() else { return };
    let Some((mark, marks)) = tab.edit.editor.as_ref().map(|e| (e.doc.state_mark(), e.doc.marks().to_vec())) else { return };
    let id = tab.id;
    let open: HashSet<u64> = s.tabs.iter().map(|t| t.id).collect();
    let known = &mut s.edit.el.cells.known;
    known.retain(|k| open.contains(&k.tab));
    keep(known, Known { tab: id, page, mark, tables }, &marks);
}

/// Tab and ⇧Tab: the next or previous cell, row after row, picked, or typed in with its text
/// selected if one was being. At the table's end it stays, picked.
pub fn step(s: &mut App, forward: bool) {
    let was = typing(s);
    if !commit(s) {
        return;
    }
    let Some((page, table, row, col)) = picked(s) else { return };
    let Some(now) = table.cells.iter().position(|c| (c.row..c.row + c.rows).contains(&row) && (c.col..c.col + c.cols).contains(&col)) else { return };
    let next = if forward { now.checked_add(1).filter(|n| *n < table.cells.len()) } else { now.checked_sub(1) };
    let Some((r, c)) = next.map(|n| (table.cells[n].row, table.cells[n].col)) else { return };
    elements::select(s, page, Element::Cell { table, row: r, col: c });
    if was {
        open(s, None, true);
    }
}

/// An arrow on a picked cell: the one beside it that way.
pub fn go(s: &mut App, rows: isize, cols: isize) {
    let Some((page, table, row, col)) = picked(s) else { return };
    let Some(c) = cell(&table, row, col) else { return };
    let past = |at: usize, len: usize, by: isize| match by {
        0 => Some(at),
        1.. => Some(at + len),
        _ => at.checked_sub(1),
    };
    let (Some(r), Some(q)) = (past(c.row, c.rows, rows), past(c.col, c.cols, cols)) else { return };
    if let Some((r, q)) = cell(&table, r, q).map(|c| (c.row, c.col)) {
        elements::select(s, page, Element::Cell { table, row: r, col: q });
    }
}

/// The picked cell emptied.
pub(super) fn clear(s: &mut App) {
    let Some((page, table, row, col)) = picked(s) else { return };
    let Some(from) = cell(&table, row, col).map(|c| c.text.clone()).filter(|t| !t.is_empty()) else { return };
    let Some(tab) = s.tab().map(|t| t.id) else { return };
    s.edit.el.cells.text = TextEdit::new("");
    s.edit.el.cells.typing = Some(Typing { tab, page, table, row, col, from });
    commit(s);
    s.edit.el.cells.typing = None;
}

/// A pill button's or the menu's command, by its id, on the picked cell.
pub(super) fn run(s: &mut App, id: &str) {
    if !commit(s) {
        return;
    }
    let Some((page, table, row, col)) = picked(s) else { return };
    let Some(c) = cell(&table, row, col) else { return };
    let at = c.rect;
    // The change, and the cell picked after it: the new one, or what took the deleted one's place.
    let (change, to) = match id {
        "table-add-row-above" => (TableChange::AddRow { at: c.row }, (c.row, c.col)),
        "table-add-row-below" => (TableChange::AddRow { at: c.row + c.rows }, (c.row + c.rows, c.col)),
        "table-delete-row" => (TableChange::DeleteRow { row: c.row }, (c.row.min(table.rows.saturating_sub(2)), c.col)),
        "table-add-column-left" => (TableChange::AddColumn { at: c.col }, (c.row, c.col)),
        "table-add-column-right" => (TableChange::AddColumn { at: c.col + c.cols }, (c.row, c.col + c.cols)),
        "table-delete-column" => (TableChange::DeleteColumn { col: c.col }, (c.row, c.col.min(table.cols.saturating_sub(2)))),
        "table-delete" => (TableChange::DeleteTable, (0, 0)),
        "table-clear-cell" => return clear(s),
        _ => return,
    };
    s.edit.el.error = None;
    let before = known(s, page);
    match super::apply(s, Op::EditTable { page, table: table.geom.clone(), change }) {
        Some(OpResult::Table { table: new, .. }) => {
            remember(s, page, before, &table, new.as_ref());
            match new {
                Some(new) => {
                    let (row, col) = cell(&new, to.0, to.1).map_or((0, 0), |c| (c.row, c.col));
                    elements::select(s, page, Element::Cell { table: Arc::new(new), row, col });
                }
                None => s.edit.el.picked = None,
            }
        }
        Some(_) => {}
        None => elements::fail(s, page, at, t::edit_couldnt_change_table),
    }
}

/// A worker has read a page's tables since the view last drew them, or a cell left open came back
/// with its tab.
pub(super) fn poll(s: &mut App) -> bool {
    if !s.edit.el.cells.held.is_empty() {
        let open: HashSet<u64> = s.tabs.iter().map(|t| t.id).collect();
        s.edit.el.cells.held.retain(|h| open.contains(&h.0.tab));
    }
    let back = bring_back(s);
    let c = &s.edit.el.cells;
    let told = c.told.load(Ordering::Acquire);
    c.drawn_told.replace(told) != told || back
}

// ---- Drawing ----

/// Where a cell's text is set, in view points from its top left: across from `left`, `width` wide,
/// its first line's box starting `top` down.
struct Place {
    left: f32,
    width: f32,
    top: f32,
    style: TextStyle,
}

/// Where the edit sets `words` in cell `c` (`reader_ops::edit::table`), at zoom `z`: where its text
/// was, so opening it moves nothing. The side it's aligned to keeps the inset it was measured at;
/// one line keeps its baseline (an empty cell's is in the middle), and more start at the inset
/// above.
fn place(c: &Cell, words: &str, z: f32) -> Place {
    let style = style(c, z);
    let pad = (0.35 * c.size).clamp(2.0, 6.0);
    let left = if c.align == Align::Left { c.pad_left.max(1.0) } else { pad };
    let right = if c.align == Align::Right { c.pad_right.max(1.0) } else { pad };
    let width = ((c.rect[2] - c.rect[0] - left - right) as f32 * z).max(1.0);
    let one = !words.contains('\n') && rune::text::measure(words, &[], style, Some(width)).1 < style.line_height * 1.5;
    let font = StandardFont::from_name(&c.font).unwrap_or(StandardFont::Helvetica);
    let (ascent, descent) = vertical_metrics(&FontSpec::Standard(font), c.size);
    let middle = (c.rect[1] + c.rect[3]) / 2.0;
    let baseline = match (c.baseline.filter(|b| (c.rect[1]..=c.rect[3]).contains(b)), one) {
        (Some(b), _) => b,
        (None, true) => middle + (ascent - descent) / 2.0,
        (None, false) => c.rect[1] + c.pad_top.max(0.5) + ascent,
    };
    // How far down its line's box this type's baseline is.
    let drop = rune::text::measure_line_metrics("x", style, None).first().map_or(style.size, |l| l.baseline - l.block_min);
    Place { left: left as f32 * z, width, top: ((baseline - c.rect[1]) as f32 * z - drop).max(0.0), style }
}

/// The type cell `c` is typed in at zoom `z`: its size, weight and slant, in a face of its kind.
fn style(c: &Cell, z: f32) -> TextStyle {
    let has = |w: &str| c.font.contains(w);
    let size = (c.size as f32 * z).max(4.0);
    let mut f = TextStyle::new(size, if has("Bold") { 700.0 } else { 400.0 });
    f.family = if has("Courier") {
        rune::Family::Mono
    } else if has("Times") {
        crate::reading::view::SERIF
    } else {
        rune::Family::Sans
    };
    f.italic = has("Italic") || has("Oblique");
    f.line_height = size * 1.2;
    f
}

fn on_page(c: [f32; 3], theme: PageTheme, text: bool) -> Color {
    let [r, g, b] = c.map(|v| (v.clamp(0.0, 1.0) * 255.0).round() as u8);
    solid_color(Some(theme.ink([r, g, b, 255], text)))
}

/// What a cell stands on: its own fill, or the paper.
fn ground(c: &Cell, theme: PageTheme) -> Color {
    c.bg.map_or_else(|| solid_color(Some(theme.paper())), |b| on_page(b, theme, false))
}

fn aligned(a: Align) -> rune::Align {
    match a {
        Align::Left => rune::Align::Start,
        Align::Center => rune::Align::Center,
        Align::Right => rune::Align::End,
    }
}

/// A cell as it was typed, over the page until its new pixels are on screen.
pub(super) struct Face {
    cell: Cell,
    words: String,
}

impl Face {
    pub(super) fn at_rest(&self, s: &App, z: f32) -> El {
        let theme = s.tab().map(|t| t.view.page_theme).unwrap_or_default();
        let c = &self.cell;
        let words = self.words.trim();
        let p = place(c, words, z);
        // The rules round it are the page's: it's drawn inside them.
        let e = elements::boxed(c.rect, z, -RULE).key("element-linger-ink").fill(ground(c, theme));
        e.child(text(words.to_string()).font(p.style).color(on_page(c.color, theme, true)).wrap().align(aligned(c.align)).absolute(p.left - RULE, p.top - RULE).w(p.width))
    }
}

/// The picked cell's table and the cell on page `i` at zoom `z`, or the field it's typed in.
pub(super) fn overlay(s: &App, i: usize, z: f32, k: &Kit, ink: Color, mut e: El) -> El {
    let Some((_, table, row, col)) = picked(s).filter(|p| p.0 == i) else { return e };
    // Outside the table's own rules, and the cell's inside them: on them, neither would show.
    e = e.child(elements::boxed(table.geom.rect, z, 3.0).key("table-frame").radius(2.0).border(1.0, Color { a: 0.45, ..ink }));
    let Some(c) = cell(&table, row, col) else { return e };
    if !typing(s) {
        return e.child(elements::boxed(c.rect, z, -RULE).key("table-cell-frame").fill(Color { a: 0.08, ..ink }).border(1.5, ink));
    }
    let theme = s.tab().map(|t| t.view.page_theme).unwrap_or_default();
    let paper = crate::chrome::kit(s.dark_pages());
    let field = &s.edit.el.cells.text;
    let p = place(c, &field.text, z);
    let [x0, y0, x1, y1] = c.rect.map(|v| v as f32 * z);
    let colour = on_page(c.color, theme, true);
    let refused = s.edit.el.error.is_some();
    let input = text_input(field, p.style)
        .key("table-cell-edit")
        .label(t::markup_edit_text())
        .absolute(x0 + RULE, y0 + RULE)
        .w(x1 - x0 - 2.0 * RULE)
        // More lines than it holds make it taller, as the edit makes its row.
        .min_h(y1 - y0 - 2.0 * RULE)
        .pl(p.left - RULE)
        .pr(x1 - x0 - p.left - p.width - RULE)
        .pt((p.top - RULE).max(0.0))
        .fill(ground(c, theme))
        .border(1.5, if refused { paper.c.danger.border } else { ink })
        .color(colour)
        .caret(colour, paper.selection())
        .align(aligned(c.align))
        .on_edit(|s: &mut App| &mut s.edit.el.cells.text)
        .on_submit(|s: &mut App, _tx: &mut Tx| s.edit.el.cells.text.insert("\n"))
        // A click elsewhere keeps it. Its own menu, and the pill (which leaves the keys with it),
        // act on it.
        .on_focus_change(|s: &mut App, on, _tx: &mut Tx| {
            if !on && s.own_menu.is_none() {
                commit(s);
            }
        });
    e = e.child(input);
    if let Some(bar) = super::text_edit::missing_fonts(&c.text, &field.text, k) {
        e = e.child(bar.absolute(x0, y1 + 6.0));
    }
    e
}

/// The pill's items in order (none: the rule between rows and columns): what can't be done (the
/// last row or column deleted) isn't there.
type Tool = (&'static str, &'static Icon, &'static str, bool);

fn tools(t: &PageTable) -> Vec<Option<Tool>> {
    let mut v = vec![Some(("table-add-row-above", &ROW_ABOVE, t::table_add_row_above(), false)), Some(("table-add-row-below", &ROW_BELOW, t::table_add_row_below(), false))];
    if t.rows > 1 {
        v.push(Some(("table-delete-row", &ROW_DELETE, t::table_delete_row(), true)));
    }
    v.extend([None, Some(("table-add-column-left", &COLUMN_LEFT, t::table_add_column_left(), false)), Some(("table-add-column-right", &COLUMN_RIGHT, t::table_add_column_right(), false))]);
    if t.cols > 1 {
        v.push(Some(("table-delete-column", &COLUMN_DELETE, t::table_delete_column(), true)));
    }
    v
}

pub(super) fn pill_shows(s: &App) -> bool {
    picked(s).is_some()
}

/// The pill over page `i`'s picked table, among the pages so it scrolls with them, of one size
/// whatever the zoom: above the table, else under it, else at the view's edge farther from the
/// cell, which it never covers.
pub fn pill(s: &App, v: &crate::tab::View, i: usize, k: &Kit) -> Option<El> {
    let (_, table, row, col) = picked(s).filter(|p| p.0 == i)?;
    let z = v.layout.zoom;
    let page = v.layout.page_rect(i);
    let [vw, vh] = s.viewport;
    let inset = crate::chrome::INSET;
    let on_view = |r: [f64; 4]| {
        let [x0, y0, x1, y1] = r.map(|n| n as f32 * z);
        let (dx, dy) = (page.x0 - v.scroll[0], page.y0 - v.scroll[1]);
        [x0 + dx, y0 + dy, x1 + dx, y1 + dy]
    };
    let r = on_view(table.geom.rect);
    if r[3] < 0.0 || r[1] > vh || r[2] < 0.0 || r[0] > vw {
        return None;
    }
    let items = tools(&table);
    let rules = items.iter().filter(|i| i.is_none()).count() as f32;
    // A rule is a point wide with 4 each side.
    let w = 2.0 * PAD + (items.len() as f32 - rules) * ITEM + rules * 9.0 + (items.len() as f32 - 1.0) * GAP;
    let (top, foot) = (if s.search_open { crate::chrome::below_find(s) } else { inset }, vh - FOOT);
    let y = if r[1] - OFF - HEIGHT >= top {
        r[1] - OFF - HEIGHT
    } else if r[3] + OFF + HEIGHT <= foot {
        r[3] + OFF
    } else {
        let c = cell(&table, row, col).map_or(r, |c| on_view(c.rect));
        if c[1] - top >= foot - c[3] { top } else { (foot - HEIGHT).max(top) }
    };
    let mid = (r[0].max(inset) + r[2].min(vw - inset)) / 2.0;
    let x = (mid - w / 2.0).min(vw - inset - w).max(inset);
    let ck = crate::chrome::capsule_kit(k.dark);
    let buttons = items.into_iter().map(|t| match t {
        None => super::markup::strip_rule(k),
        Some((id, glyph, words, danger)) => {
            let b = IconButton::new(glyph).variant(IconButtonVariant::GhostMuted).control_size(ControlSize::Large).help(words).on_press(move |s: &mut App| run(s, id));
            let ink = k.c.danger.fg;
            let b = if danger { b.skin_with(move |skin| skin.ink(ink).icon(ink)) } else { b };
            b.build(ck).key(id).preserve_focus_on_press(true)
        }
    });
    let bar = rune::row()
        .key("table-pill")
        .role("toolbar")
        .label(t::edit_table())
        .absolute(x + v.scroll[0], y + v.scroll[1] - v.origin_y)
        .size(w, HEIGHT)
        .origin(0.5, 0.5)
        .live_scale(&v.unscale)
        .padding(PAD)
        .gap(GAP)
        .center_y()
        .radius(HEIGHT / 2.0)
        .fill(k.c.bg_base)
        .border(1.0, k.c.border_base)
        .cursor(rune::Cursor::Default)
        .hit()
        // Between its buttons a press is still the pill's, not the page's under it.
        .preserve_focus_on_press(true)
        .on_press(|_: &mut App| {})
        .children(buttons);
    Some(k.elevate(bar, &k.elevation.floating))
}

/// The cell's menu, but what removes something.
pub(super) fn menu_rows(_: &PageTable) -> Rows {
    Rows::new()
        .item(Item::new("type", t::markup_edit_text()).icon(&super::text_edit::ICON).shortcut_of("edit-text-box"))
        .group()
        .item(Item::new("table-add-row-above", t::table_add_row_above()).icon(&ROW_ABOVE))
        .item(Item::new("table-add-row-below", t::table_add_row_below()).icon(&ROW_BELOW))
        .group()
        .item(Item::new("table-add-column-left", t::table_add_column_left()).icon(&COLUMN_LEFT))
        .item(Item::new("table-add-column-right", t::table_add_column_right()).icon(&COLUMN_RIGHT))
}

/// What the cell's menu removes, last (DESIGN.md).
pub(super) fn menu_removals(rows: Rows, table: &PageTable) -> Rows {
    rows.item(Item::new("table-clear-cell", t::table_clear_cell()).icon(&ic::XMARK_SMALL).shortcut_of("delete-selected").danger())
        .item_if(table.rows > 1, Item::new("table-delete-row", t::table_delete_row()).icon(&ROW_DELETE).danger())
        .item_if(table.cols > 1, Item::new("table-delete-column", t::table_delete_column()).icon(&COLUMN_DELETE).danger())
        .item(Item::new("table-delete", t::table_delete()).icon(&ic::TRASH).danger())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What's remembered of changed tables stays few, and each page's newest stays.
    #[test]
    fn what_is_known_of_tables_stays_bounded() {
        let known = |page: usize, mark: u64| Known { tab: 1, page, mark, tables: Vec::new() };
        let mut all = Vec::new();
        let mut marks = Vec::new();
        for mark in 1..=100 {
            marks.push(mark);
            keep(&mut all, known(if mark == 1 { 7 } else { 0 }, mark), &marks);
        }
        assert_eq!(all.len(), KNOWN);
        assert!(all.iter().any(|k| k.page == 7), "a page's only one isn't pushed out by another's");
        assert_eq!(all.last().map(|k| k.mark), Some(100));
        // Undone past, and another edit made: what can't come back goes.
        marks.truncate(80);
        marks.push(101);
        keep(&mut all, known(0, 101), &marks);
        assert!(all.iter().all(|k| marks.contains(&k.mark)));
    }
}
