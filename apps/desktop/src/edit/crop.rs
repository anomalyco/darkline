//! Crop and page size. Crop is a mode: its row under the
//! toolbar, a box on the page with handles and its size, first fitted to what the page draws
//! (`reader_ops::edit::crop::content_bounds`); Return crops, Esc leaves. The box goes to this page,
//! every page, the odd or even ones, or a range. Cropping hides what's outside the box (the crop
//! box); Redact removes it. Reset Crop gives pages their whole media box again. Page Size… puts
//! pages on other paper (`Op::Resize`): scaled to fit, or kept at their size and centred. Each is
//! one edit, undone with the others and saved as an incremental update.

use crate::chrome;
use reader_i18n::t;
use crate::app::App;
use reader_core::Point;
use reader_ops::edit::Op;
use reader_ops::edit::crop::{Fit, content_bounds};
use reader_ops::edit::split_merge::auto_crop_boxes;
use rune::time::Instant;
use rune::{Color, Cursor, Drag, El, Icon, Phase, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Field, Kit, SegmentedControl, TextInput};
use std::time::Duration;

/// Space left around what a page draws when the box is fitted to it, in points.
const PADDING: f64 = 6.0;
/// How long a Trim margins confirmation pill stays up.
const TRIM_SHOWN: Duration = Duration::from_secs(4);
/// How near a handle a press must land, in screen points.
const GRAB: f64 = 7.0;
/// The smallest box, in page points.
const MIN: f64 = 4.0;

/// The toolbar's, ⋯'s and the menu's icon: two crop marks.
pub static ICON: Icon = Icon { name: "crop", view: 16.0, body: r#"<path d="M4.5 1.5V11.5H14.5M1.5 4.5H11.5V14.5" stroke="currentColor" stroke-linecap="square" stroke-linejoin="round" fill="none"/>"# };

/// Which pages an edit goes to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scope {
    #[default]
    This,
    All,
    Odd,
    Even,
    Range,
    /// The pages selected when the mode or dialog opened (`State::selected`).
    Selected,
}

/// The page choices, the selected pages first when the mode or dialog opened with two or more
/// selected (`page_commands::for_dialog`).
fn scopes(cr: &State) -> Vec<(Scope, String)> {
    let selected = (!cr.selected.is_empty()).then(|| (Scope::Selected, t::scope_selected(cr.selected.len() as u64)));
    selected.into_iter().chain([(Scope::This, t::scope_this_page()), (Scope::All, t::scope_all()), (Scope::Odd, t::scope_odd()), (Scope::Even, t::scope_even()), (Scope::Range, t::scope_range())].map(|(sc, w)| (sc, w.to_string()))).collect()
}

/// The selected pages to offer as the mode or dialog opens, and the choice to start on: those
/// pages when there are some, else the last choice (but not a selection that's gone).
fn take_selection(s: &mut App) {
    let pages = super::page_commands::for_dialog(s).unwrap_or_default();
    let cr = &mut s.edit.cr;
    cr.scope = match (pages.is_empty(), cr.scope) {
        (false, _) => Scope::Selected,
        (true, Scope::Selected) => Scope::This,
        (true, sc) => sc,
    };
    cr.selected = pages;
}

/// What a press on the box took hold of.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Grab {
    /// A new box from this point.
    New([f64; 2]),
    /// The whole box, from where the press was.
    Move([f64; 2], [f64; 4]),
    /// Edges: left, top, right, bottom (which move), and the box as it was.
    Edges([bool; 4], [f64; 4]),
}

/// Paper the Page Size dialog offers, in points (portrait).
const PAPERS: [(&str, f64, f64); 5] = [("Letter", 612.0, 792.0), ("A4", 595.28, 841.89), ("Legal", 612.0, 1008.0), ("A3", 841.89, 1190.55), ("A5", 419.53, 595.28)];
const UNITS: [(&str, f64); 3] = [("mm", 72.0 / 25.4), ("in", 72.0), ("pt", 1.0)];

pub struct State {
    pub on: bool,
    /// The page the box is on, and the box (page space: points from the shown page's top-left).
    pub page: usize,
    pub rect: Option<[f64; 4]>,
    grab: Option<Grab>,
    pub scope: Scope,
    /// The pages selected (two or more) when the mode or dialog opened: pressing the page to draw
    /// the box lets go of the sidebar's selection, and the choice keeps them.
    pub selected: Vec<usize>,
    pub range: TextEdit,
    /// The Page Size dialog.
    pub size_open: bool,
    /// 0 = Paper size, 1 = Margins.
    pub size_mode: usize,
    paper: usize,
    pub width: TextEdit,
    pub height: TextEdit,
    unit: usize,
    fit: Fit,
    pub error: Option<String>,
    /// Add margins mode fields (in `unit`).
    pub m_top: TextEdit,
    pub m_right: TextEdit,
    pub m_bottom: TextEdit,
    pub m_left: TextEdit,
    pub m_link: bool,
    /// False = keep in place, true = centre on page.
    pub m_centre: bool,
    pub m_pressed: bool,
    pub m_error: Option<String>,
    /// The last Trim margins confirmation and when it was made (4 seconds, `done_pill`).
    pub trim_done: Option<(String, Instant)>,
    /// A Trim margins failure from the Command Palette, where the crop bar needn't be open.
    pub trim_error: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        State {
            on: false,
            page: 0,
            rect: None,
            grab: None,
            scope: Scope::This,
            selected: Vec::new(),
            range: TextEdit::new(""),
            size_open: false,
            size_mode: 0,
            paper: 0,
            width: TextEdit::new("210"),
            height: TextEdit::new("297"),
            unit: 0,
            fit: Fit::Scale,
            error: None,
            m_top: TextEdit::new("10"),
            m_right: TextEdit::new("10"),
            m_bottom: TextEdit::new("10"),
            m_left: TextEdit::new("10"),
            m_link: true,
            m_centre: false,
            m_pressed: false,
            m_error: None,
            trim_done: None,
            trim_error: None,
        }
    }
}

// ---- The mode ----

/// Pages ▸ Crop…, and ⋯ ▸ Crop pages….
pub fn open(s: &mut App, _tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    super::tool_palette::cancel_placing(s);
    super::measure::close(s);
    super::markup::set_tool(s, super::markup::Tool::Select);
    // Cropping is an edit: the editor opens (it changes nothing by itself).
    if super::editor(s).is_none() {
        return;
    }
    let page = s.tab().map(|t| t.view.current_page(s.viewport)).unwrap_or(0);
    s.edit.cr = State { on: true, page, scope: s.edit.cr.scope, range: s.edit.cr.range.clone(), paper: s.edit.cr.paper, unit: s.edit.cr.unit, fit: s.edit.cr.fit, ..Default::default() };
    take_selection(s);
    fit_box(s);
}

/// Leave the mode, cropping nothing.
pub fn close(s: &mut App) {
    s.edit.cr.on = false;
    s.edit.cr.rect = None;
    s.edit.cr.grab = None;
    s.edit.cr.error = None;
}

/// The box fitted to what the box's page draws (the whole page if it draws nothing).
fn fit_box(s: &mut App) {
    let page = s.edit.cr.page;
    let Some(tab) = s.tab() else { return };
    let Some(sz) = tab.view.layout.sizes.get(page).copied() else { return };
    let (w, h) = (sz.w as f64, sz.h as f64);
    let found = tab.doc.as_ref().and_then(|d| content_bounds(d, page).ok().flatten());
    s.edit.cr.rect = Some(match found {
        Some(b) => [(b[0] - PADDING).max(0.0), (b[1] - PADDING).max(0.0), (b[2] + PADDING).min(w), (b[3] + PADDING).min(h)],
        None => [0.0, 0.0, w, h],
    });
    if s.trace {
        eprintln!("trace: crop box fitted on page {}: {:?}", page + 1, s.edit.cr.rect.map(|r| r.map(|v| v.round())));
    }
}

/// The pages `scope` names in a document of `n` pages, `current` being this page.
fn scope_pages(scope: Scope, range: &str, current: usize, selected: &[usize], n: usize) -> Result<Vec<usize>, String> {
    Ok(match scope {
        Scope::Selected => selected.iter().copied().filter(|p| *p < n).collect(),
        Scope::This => vec![current.min(n.saturating_sub(1))],
        Scope::All => (0..n).collect(),
        Scope::Odd => (0..n).step_by(2).collect(),
        Scope::Even => (1..n).step_by(2).collect(),
        Scope::Range => reader_core::parse_page_range(range, n).map_err(|e| e.message)?,
    })
}

fn pages(s: &App) -> Result<Vec<usize>, String> {
    let n = s.tab().map_or(0, |t| t.view.layout.len());
    let cr = &s.edit.cr;
    let current = if cr.on { cr.page } else { s.tab().map_or(0, |t| t.view.current_page(s.viewport)) };
    scope_pages(cr.scope, &cr.range.text, current, &cr.selected, n)
}

/// Return: the box goes to the chosen pages (clipped to each), and the mode closes.
pub fn apply(s: &mut App) {
    // No box yet: say so where the row's note is, rather than grey the button.
    let Some(r) = s.edit.cr.rect else {
        s.edit.cr.error = Some(t::crop_needs_box().into());
        return;
    };
    let list = match pages(s) {
        Ok(p) => p,
        Err(e) => {
            s.edit.cr.error = Some(e);
            return;
        }
    };
    let Some(tab) = s.tab() else { return };
    let boxes: Vec<(usize, [f64; 4])> = list
        .iter()
        .filter_map(|&p| {
            let sz = tab.view.layout.sizes.get(p)?;
            let b = [r[0].max(0.0), r[1].max(0.0), r[2].min(sz.w as f64), r[3].min(sz.h as f64)];
            (b[2] - b[0] >= 1.0 && b[3] - b[1] >= 1.0).then_some((p, b))
        })
        .collect();
    if boxes.is_empty() {
        s.edit.cr.error = Some(t::crop_misses_pages().into());
        return;
    }
    let n = boxes.len();
    if super::apply(s, Op::Crop { boxes }).is_some() {
        if s.trace {
            eprintln!("trace: cropped {n} pages to {:?}", r.map(|v| v.round()));
        }
        close(s);
    } else {
        s.edit.cr.error = s.edit.error.clone();
    }
}

/// Reset Crop: the chosen pages show their whole media box again; the box fits the page anew.
fn reset(s: &mut App) {
    match pages(s) {
        Ok(p) => {
            if super::apply(s, Op::Uncrop { pages: p }).is_some() {
                s.edit.cr.error = None;
                fit_box(s);
            }
        }
        Err(e) => s.edit.cr.error = Some(e),
    }
}

fn trim_message(trimmed: usize, skipped: usize) -> String {
    if skipped == 0 {
        t::trim_done(trimmed as u64)
    } else {
        t::trim_done_skipped(trimmed as u64, skipped as u64)
    }
}

/// The auto-crop boxes for `list`, from the document as it currently shows (edits included).
fn trim_boxes(s: &App, list: &[usize]) -> Result<Vec<(usize, [f64; 4])>, String> {
    let Some(doc) = s.tab().and_then(|t| t.doc.as_ref()) else { return Ok(Vec::new()) };
    auto_crop_boxes(doc, list, PADDING).map_err(|e| e.to_string())
}

/// Trim margins from the crop bar: crop the chosen pages to their content plus `PADDING` in one
/// edit, then close the mode and show how many pages were trimmed.
pub fn trim_margins_in_bar(s: &mut App) {
    let list = match pages(s) {
        Ok(p) => p,
        Err(e) => {
            s.edit.cr.error = Some(e);
            return;
        }
    };
    let boxes = match trim_boxes(s, &list) {
        Ok(b) => b,
        Err(e) => {
            s.edit.cr.error = Some(e);
            return;
        }
    };
    if boxes.is_empty() {
        s.edit.cr.trim_done = None;
        s.edit.cr.error = Some(t::trim_nothing().to_string());
        return;
    }
    let trimmed = boxes.len();
    let skipped = list.len().saturating_sub(trimmed);
    let msg = trim_message(trimmed, skipped);
    if super::apply(s, Op::Crop { boxes }).is_some() {
        if s.trace {
            eprintln!("trace: trimmed margins on {trimmed} pages ({skipped} skipped)");
        }
        close(s);
        s.edit.cr.trim_error = None;
        s.edit.cr.trim_done = Some((msg, Instant::now()));
    } else {
        s.edit.cr.error = s.edit.error.clone();
    }
}

/// Trim margins from the Command Palette: the pages selected in the sidebar when two or more
/// are, else every page; one undoable edit and a confirmation pill.
pub fn trim_margins_direct(s: &mut App) {
    let n = s.tab().map_or(0, |t| t.view.layout.len());
    let list = super::page_commands::for_dialog(s).unwrap_or_else(|| (0..n).collect());
    let boxes = match trim_boxes(s, &list) {
        Ok(b) => b,
        Err(e) => {
            s.edit.cr.trim_done = None;
            s.edit.cr.trim_error = Some(e);
            return;
        }
    };
    if boxes.is_empty() {
        s.edit.cr.trim_done = None;
        s.edit.cr.trim_error = Some(t::trim_nothing().to_string());
        return;
    }
    let trimmed = boxes.len();
    let skipped = list.len().saturating_sub(trimmed);
    let msg = trim_message(trimmed, skipped);
    if super::apply(s, Op::Crop { boxes }).is_some() {
        if s.trace {
            eprintln!("trace: trimmed margins on {trimmed} pages from palette ({skipped} skipped)");
        }
        s.edit.cr.trim_error = None;
        s.edit.cr.trim_done = Some((msg, Instant::now()));
    } else {
        s.edit.cr.trim_done = None;
        s.edit.cr.trim_error = s.edit.error.clone();
    }
}

/// A size in points as people read it: millimetres and inches.
fn size_words(w: f64, h: f64) -> String {
    let d = reader_i18n::decimal;
    format!("{} × {} mm ({} × {} in)", d(w * 25.4 / 72.0, 0), d(h * 25.4 / 72.0, 0), d(w / 72.0, 2), d(h / 72.0, 2))
}

fn scope_picker(s: &App, k: &Kit, key: &'static str, fixed_w: Option<f32>) -> El {
    let cr = &s.edit.cr;
    let choices = scopes(cr);
    let i = choices.iter().position(|(x, _)| *x == cr.scope).unwrap_or(0);
    let words: Vec<String> = choices.iter().map(|(_, w)| w.clone()).collect();
    let of: Vec<Scope> = choices.iter().map(|(x, _)| *x).collect();
    let mut seg = SegmentedControl::new(&words, Some(i)).label(t::crop_apply_to()).on_pick(move |s: &mut App, i, tx: &mut Tx| {
        s.edit.cr.scope = of.get(i).copied().unwrap_or_default();
        s.edit.cr.error = None;
        if s.edit.cr.size_open && s.edit.cr.size_mode == 1 {
            s.edit.cr.m_pressed = false;
            refresh_margin(s);
        }
        if s.edit.cr.scope == Scope::Range {
            tx.focus("crop-range", true);
        }
    });
    if let Some(w) = fixed_w {
        // Inside the Page Size dialog: align the control to the exact content width, leaving
        // room for the range field beside it when that scope is chosen.
        let seg_w = if cr.scope == Scope::Range { (w - 8.0 - 96.0).max(120.0) } else { w };
        seg = seg.width(Some(seg_w));
    } else {
        let avail = (s.canvas[0] - 12.0).max(160.0);
        // `.fit()` uses equal columns (N * widest label), which exceeds narrow frames even when the
        // labels themselves fit proportionally. Switch to `.width(Some(avail))` whenever equal columns
        // would exceed `avail`, so rune-kit sizes segments to their labels (or truncates cleanly).
        let widest = words.iter().map(|w| rune::text::measure(w, &[], k.ty.small_medium, None).0 + 24.0).fold(0.0_f32, f32::max);
        let equal_w = widest * words.len() as f32 + 16.0;
        seg = if s.canvas[0] > 0.0 && equal_w > avail { seg.width(Some(avail)) } else { seg.fit() };
    }
    let mut r = match fixed_w {
        Some(w) => row().w(w).gaps(8.0, 8.0).center_y().flex_wrap().min_w(0.0),
        None => row().gaps(4.0, 6.0).center_y().flex_wrap().shrink().min_w(0.0),
    }
    .child(seg.build(k).key(key));
    if cr.scope == Scope::Range {
        let bad = pages(s).is_err() && !cr.range.text.trim().is_empty();
        r = r.child(
            TextInput::new(&cr.range)
                .label(t::pages_field())
                .placeholder("1-3, 8")
                .width(Some(96.0))
                .invalid(bad)
                .on_edit(|s: &mut App| &mut s.edit.cr.range)
                .on_submit(|s: &mut App, _tx: &mut Tx| if s.edit.cr.size_open { if s.edit.cr.size_mode == 1 { apply_margins(s) } else { resize(s) } } else { apply(s) })
                .build(k)
                .key("crop-range"),
        );
    }
    r
}

/// What Crop does, in a pill at the foot of the pages while the crop row is up (it had squeezed
/// into two small lines at the end of the row).
pub fn pill(s: &App) -> Option<String> {
    let cr = &s.edit.cr;
    (cr.on && cr.error.is_none() && !s.tabs.is_empty()).then(|| t::crop_note().into())
}

/// Trim margins' confirmation: a neutral hint pill with its time left along its foot, leaving
/// after 4 seconds (DESIGN.md: a confirmation is a neutral hint pill that leaves with its
/// countdown line).
pub fn done_pill(s: &App, k: &Kit) -> Option<El> {
    let (msg, at) = s.edit.cr.trim_done.as_ref()?;
    let c = &k.c;
    let timer = crate::chrome::Countdown::new(TRIM_SHOWN, *at);
    let widest = rune::text::measure(msg, &[], k.ty.small_medium, None).0.ceil();
    let avail = if s.canvas[0] > 0.0 { (s.canvas[0] - 32.0).max(0.0) } else { f32::INFINITY };
    let w = (widest + 24.0).min(avail.max(48.0));
    let p = row()
        .key("trim-done-pill")
        .role("status")
        .min_h(28.0)
        .w(w)
        .px(12.0)
        .radius(14.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .fill(c.bg_base)
        .child(text(msg.as_str()).font(k.ty.small_medium).color(c.text_base).wrap().shrink().min_w(0.0))
        .child(timer.line("trim-done-time", w, 14.0, k));
    Some(row().w_full().px(16.0).justify_center().child(k.elevate(p, &k.elevation.floating)))
}

/// A crop that couldn't be made, or a Trim margins that found nothing from the palette, in the
/// status pills' place: an error pill until it's closed or the next try works (DESIGN.md: errors).
pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let cr = &s.edit.cr;
    if s.tabs.is_empty() {
        return None;
    }
    let (key, e) = if cr.on && let Some(e) = cr.error.clone() {
        ("crop-error", e)
    } else {
        let e = cr.trim_error.clone()?;
        ("trim-error", e)
    };
    Some(crate::chrome::error_pill(
        crate::chrome::Failed {
            key,
            title: e,
            about: None,
            fix: None,
            details: None,
            close: |s: &mut App| {
                s.edit.cr.error = None;
                s.edit.cr.trim_error = None;
            },
        },
        k,
    ))
}

/// Expire Trim margins' confirmation after its 4 seconds. True when the view changed.
pub fn poll(s: &mut App) -> bool {
    let Some((_, at)) = &s.edit.cr.trim_done else { return false };
    if at.elapsed() < TRIM_SHOWN {
        return false;
    }
    s.edit.cr.trim_done = None;
    true
}

/// The mode's row under the toolbar.
pub fn row_el(s: &App, k: &Kit) -> Option<El> {
    let cr = &s.edit.cr;
    if !cr.on || s.tabs.is_empty() {
        return None;
    }
    let small = |label: &str, key: &'static str, f: fn(&mut App)| Button::new(label).variant(ButtonVariant::GhostMuted).control_size(ControlSize::Large).on_press(f).build(k).key(key).preserve_focus_on_press(true);
    let actions = row()
        .gaps(4.0, 4.0)
        .center_y()
        .flex_wrap()
        .shrink()
        .min_w(0.0)
        .child(
            Button::new(t::crop_trim_margins())
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Large)
                .help(t::crop_trim_margins_help())
                .on_press(trim_margins_in_bar)
                .build(k)
                .key("crop-trim")
                .preserve_focus_on_press(true),
        )
        .child(small(t::crop_fit_to_content(), "crop-auto", fit_box))
        .child(small(t::crop_reset(), "crop-reset", reset))
        .child(small(t::page_size(), "crop-size", show_size));
    let left = row()
        .gaps(4.0, 4.0)
        .center_y()
        .flex_wrap()
        .shrink()
        .min_w(0.0)
        .child(scope_picker(s, k, "crop-scope", None))
        .children((!crate::chrome::narrow_frame(s)).then(|| el().w(1.0).h(16.0).mx(6.0).fill(k.c.border_muted)))
        .child(actions);
    let right = row()
        .gap(4.0)
        .center_y()
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).control_size(ControlSize::Large).help("Esc").on_press(close).build(k).key("crop-cancel").preserve_focus_on_press(true))
        .child(Button::new(t::crop_button()).variant(ButtonVariant::Submit).control_size(ControlSize::Large).help(t::crop_button_help()).on_press(apply).build(k).key("crop-apply").preserve_focus_on_press(true));
    Some(crate::chrome::mode_row("crop-row", k, left, right))
}


// ---- The box ----

fn page_point(s: &App, page: usize, d: &Drag) -> Option<[f64; 2]> {
    let tab = s.tab()?;
    let l = &tab.view.layout;
    let sz = l.sizes.get(page)?;
    let x = ((tab.view.scroll[0] + d.x - l.lefts[page]) / l.zoom).clamp(0.0, sz.w);
    let y = ((tab.view.scroll[1] + d.y - l.tops[page]) / l.zoom).clamp(0.0, sz.h);
    Some([x as f64, y as f64])
}

/// Which edges of `r` a point at `p` grabs (within `slack` page points), if any.
fn edges_at(r: [f64; 4], p: [f64; 2], slack: f64) -> Option<[bool; 4]> {
    let inside_x = p[0] > r[0] - slack && p[0] < r[2] + slack;
    let inside_y = p[1] > r[1] - slack && p[1] < r[3] + slack;
    let e = [
        inside_y && (p[0] - r[0]).abs() <= slack,
        inside_x && (p[1] - r[1]).abs() <= slack,
        inside_y && (p[0] - r[2]).abs() <= slack,
        inside_x && (p[1] - r[3]).abs() <= slack,
    ];
    e.iter().any(|x| *x).then_some(e)
}

/// Whether `r` already covers the entire page `sz`, so moving it is a no-op and dragging inside
/// should draw a new box (matching Preview and other PDF crop tools).
fn covers_page(r: [f64; 4], sz: reader_core::Size) -> bool {
    r[0] <= 0.5 && r[1] <= 0.5 && r[2] >= f64::from(sz.w) - 0.5 && r[3] >= f64::from(sz.h) - 0.5
}

/// The viewer's drag while cropping: a new box, the box moved, or its edges and corners pulled.
pub fn on_drag(s: &mut App, d: &mut Drag) -> bool {
    if !s.edit.cr.on {
        return false;
    }
    let Some(tab) = s.tab() else { return false };
    if tab.view.layout.is_empty() || tab.view.pinch != 1.0 {
        return true;
    }
    let zoom = tab.view.layout.zoom as f64;
    if d.phase == Phase::Down {
        let (page, _) = tab.view.layout.to_page(Point::new(tab.view.scroll[0] + d.x, tab.view.scroll[1] + d.y));
        let Some(pt) = page_point(s, page, d) else { return true };
        let sz = s.tab().and_then(|t| t.view.layout.sizes.get(page).copied());
        let cr = &mut s.edit.cr;
        let same = page == cr.page;
        cr.page = page;
        cr.error = None;
        cr.grab = Some(match cr.rect.filter(|_| same) {
            Some(r) => match edges_at(r, pt, GRAB / zoom) {
                Some(e) => Grab::Edges(e, r),
                None if !sz.is_some_and(|s| covers_page(r, s)) && pt[0] > r[0] && pt[0] < r[2] && pt[1] > r[1] && pt[1] < r[3] => Grab::Move(pt, r),
                None => Grab::New(pt),
            },
            None => Grab::New(pt),
        });
        return true;
    }
    let page = s.edit.cr.page;
    let Some(pt) = page_point(s, page, d) else { return true };
    let Some(sz) = s.tab().and_then(|t| t.view.layout.sizes.get(page).copied()) else { return true };
    let (w, h) = (sz.w as f64, sz.h as f64);
    let cr = &mut s.edit.cr;
    match cr.grab {
        Some(Grab::New(a)) => {
            if (pt[0] - a[0]).abs() >= MIN || (pt[1] - a[1]).abs() >= MIN {
                cr.rect = Some([a[0].min(pt[0]), a[1].min(pt[1]), a[0].max(pt[0]), a[1].max(pt[1])]);
            }
        }
        Some(Grab::Move(from, r)) => {
            let dx = (pt[0] - from[0]).clamp(-r[0], w - r[2]);
            let dy = (pt[1] - from[1]).clamp(-r[1], h - r[3]);
            cr.rect = Some([r[0] + dx, r[1] + dy, r[2] + dx, r[3] + dy]);
        }
        Some(Grab::Edges(e, r)) => {
            let mut n = r;
            if e[0] {
                n[0] = pt[0].min(r[2] - MIN);
            }
            if e[1] {
                n[1] = pt[1].min(r[3] - MIN);
            }
            if e[2] {
                n[2] = pt[0].max(r[0] + MIN);
            }
            if e[3] {
                n[3] = pt[1].max(r[1] + MIN);
            }
            cr.rect = Some(n);
        }
        None => {}
    }
    if d.phase == Phase::Up {
        let how = cr.grab.take();
        if s.trace {
            eprintln!("trace: crop box on page {}: {:?} after {:?}", s.edit.cr.page + 1, s.edit.cr.rect.map(|r| r.map(|v| v.round())), how.map(|g| g.word()));
        }
    }
    true
}

impl Grab {
    fn word(self) -> &'static str {
        match self {
            Grab::New(_) => "new",
            Grab::Move(..) => "move",
            Grab::Edges(..) => "edges",
        }
    }
}

/// The pointer over the pages while cropping: resize over an edge, move inside, a cross outside.
pub fn cursor(s: &App) -> Option<Cursor> {
    let cr = &s.edit.cr;
    if !cr.on {
        return None;
    }
    Some(match cr.grab {
        Some(Grab::Move(..)) => Cursor::Move,
        Some(Grab::Edges(e, _)) if (e[0] || e[2]) && !(e[1] || e[3]) => Cursor::ResizeColumn,
        Some(Grab::Edges(e, _)) if (e[1] || e[3]) && !(e[0] || e[2]) => Cursor::ResizeRow,
        _ => Cursor::Crosshair,
    })
}

/// The box on page `i` (at zoom `z`): the rest of the page dimmed, the box's edge, its eight
/// handles and its size.
pub fn overlay(s: &App, i: usize, z: f32, k: &Kit, mut e: El) -> El {
    let cr = &s.edit.cr;
    if !cr.on || cr.page != i {
        return e;
    }
    let (Some(r), Some(sz)) = (cr.rect, s.tab().and_then(|t| t.view.layout.sizes.get(i).copied())) else { return e };
    let (w, h) = (sz.w * z, sz.h * z);
    let [x0, y0, x1, y1] = r.map(|v| v as f32 * z);
    let dim = Color { r: 0.0, g: 0.0, b: 0.0, a: 0.35 };
    for (key, x, y, ww, hh) in [("crop-dim-top", 0.0, 0.0, w, y0), ("crop-dim-bottom", 0.0, y1, w, h - y1), ("crop-dim-left", 0.0, y0, x0, y1 - y0), ("crop-dim-right", x1, y0, w - x1, y1 - y0)] {
        if ww > 0.0 && hh > 0.0 {
            e = e.child(el().key(key).absolute(x, y).size(ww, hh).fill(dim));
        }
    }
    e = e.child(el().key("crop-box").absolute(x0, y0).size(x1 - x0, y1 - y0).border(1.5, k.c.border_focus));
    let hs = 7.0;
    let (mx, my) = ((x0 + x1) / 2.0, (y0 + y1) / 2.0);
    for (n, (hx, hy)) in [(x0, y0), (mx, y0), (x1, y0), (x1, my), (x1, y1), (mx, y1), (x0, y1), (x0, my)].into_iter().enumerate() {
        e = e.child(el().key(format!("crop-handle-{n}")).absolute(hx - hs / 2.0, hy - hs / 2.0).size(hs, hs).fill(Color::WHITE).border(1.5, k.c.border_focus));
    }
    let label = text(size_words(r[2] - r[0], r[3] - r[1])).font(k.ty.small.features(crate::chrome::TNUM)).color(Color::WHITE);
    let pill = row().key("crop-size-label").px(6.0).py(2.0).radius(11.0).fill(Color { r: 0.0, g: 0.0, b: 0.0, a: 0.7 }).child(label);
    // Above the box so it never covers content inside the crop area; inside only when the box is at the page top.
    let ly = if y0 < 28.0 { y0 + 6.0 } else { y0 - 26.0 };
    e.child(pill.absolute(x0 + 6.0, ly))
}

// ---- Page Size ----

/// Pages ▸ Page size…
pub fn open_size(s: &mut App, _tx: &mut Tx) {
    if s.tab().is_some_and(|t| t.doc.is_some()) && super::editor(s).is_some() {
        show_dialog(s, 0);
    }
}

/// Pages ▸ Margins ▸ Add margins…: the Page Size dialog in its Margins mode.
pub fn open_margins(s: &mut App, _tx: &mut Tx) {
    show_dialog(s, 1);
}

fn show_size(s: &mut App) {
    show_dialog(s, 0);
}

fn reset_invalid_margins(s: &mut App) {
    // Valid margins carry over to the next operation. An invalid draft would immediately
    // show the previous validation error, even after Cancel or a change of document.
    if margin_live_error(s).is_some() {
        let cr = &mut s.edit.cr;
        for field in [&mut cr.m_top, &mut cr.m_right, &mut cr.m_bottom, &mut cr.m_left] {
            field.replace_text("10");
        }
    }
}

fn close_size(s: &mut App) {
    reset_invalid_margins(s);
    s.edit.cr.size_open = false;
    s.edit.cr.error = None;
    s.edit.cr.m_error = None;
    s.edit.cr.m_pressed = false;
}

fn show_dialog(s: &mut App, mode: usize) {
    take_selection(s);
    reset_invalid_margins(s);
    s.edit.cr.size_mode = mode.min(1);
    s.edit.cr.size_open = true;
    s.edit.cr.error = None;
    s.edit.cr.m_error = None;
    s.edit.cr.m_pressed = false;
    if s.trace {
        eprintln!("trace: page size dialog open (mode {})", s.edit.cr.size_mode);
    }
}

/// The paper chosen, in points (portrait), or why it can't be had.
fn paper(s: &App) -> Result<[f64; 2], String> {
    let cr = &s.edit.cr;
    if let Some(p) = PAPERS.get(cr.paper) {
        return Ok([p.1, p.2]);
    }
    let k = UNITS[cr.unit].1;
    let num = |t: &TextEdit| t.text.trim().replace(',', ".").parse::<f64>().ok().filter(|v| *v > 0.0);
    match (num(&cr.width), num(&cr.height)) {
        (Some(w), Some(h)) if w * k >= 18.0 && h * k >= 18.0 && w * k <= 14_400.0 && h * k <= 14_400.0 => Ok([w * k, h * k]),
        _ => Err(t::page_size_invalid().into()),
    }
}

fn resize(s: &mut App) {
    let size = match paper(s) {
        Ok(p) => p,
        Err(e) => return s.edit.cr.error = Some(e),
    };
    let list = match pages(s) {
        Ok(p) => p,
        Err(e) => return s.edit.cr.error = Some(e),
    };
    let n = list.len();
    if super::apply(s, Op::Resize { pages: list, size, fit: s.edit.cr.fit }).is_some() {
        if s.trace {
            eprintln!("trace: resized {n} pages to {:.0} x {:.0} points ({:?})", size[0], size[1], s.edit.cr.fit);
        }
        close_size(s);
        s.edit.cr.error = None;
        if s.edit.cr.on {
            fit_box(s);
        }
    } else {
        s.edit.cr.error = s.edit.error.clone();
    }
}


fn margin_num(edit: &TextEdit) -> Option<f64> {
    let v = edit.text.trim().replace(',', ".").parse::<f64>().ok()?;
    (v.is_finite() && v >= 0.0).then_some(v)
}

/// The four margins in points, ordered top, right, bottom, left.
fn margin_points(cr: &State) -> Result<[f64; 4], String> {
    let unit = UNITS[cr.unit.min(UNITS.len() - 1)].1;
    let parse = |e: &TextEdit| margin_num(e).ok_or_else(|| t::margin_err_number().to_string());
    Ok([parse(&cr.m_top)? * unit, parse(&cr.m_right)? * unit, parse(&cr.m_bottom)? * unit, parse(&cr.m_left)? * unit])
}

fn margin_too_large(s: &App, add: [f64; 4]) -> bool {
    let [top, right, bottom, left] = add;
    let Ok(list) = pages(s) else { return false };
    let Some(tab) = s.tab() else { return false };
    list.iter().any(|&p| {
        tab.view.layout.sizes.get(p).is_some_and(|sz| {
            sz.w as f64 + left + right > 14_400.0 || sz.h as f64 + top + bottom > 14_400.0
        })
    })
}

fn margin_live_error(s: &App) -> Option<String> {
    let add = match margin_points(&s.edit.cr) {
        Ok(a) => a,
        Err(e) => return Some(e),
    };
    if add.iter().all(|v| *v == 0.0) {
        return Some(t::margin_err_zero().to_string());
    }
    margin_too_large(s, add).then(|| t::margin_err_too_large().to_string())
}

fn refresh_margin(s: &mut App) {
    s.edit.cr.m_error = margin_live_error(s);
}

fn margin_changed(s: &mut App, which: usize) {
    if s.edit.cr.m_link {
        let v = match which {
            0 => s.edit.cr.m_top.text.clone(),
            1 => s.edit.cr.m_right.text.clone(),
            2 => s.edit.cr.m_bottom.text.clone(),
            _ => s.edit.cr.m_left.text.clone(),
        };
        if which != 0 {
            s.edit.cr.m_top.replace_text(v.as_str());
        }
        if which != 1 {
            s.edit.cr.m_right.replace_text(v.as_str());
        }
        if which != 2 {
            s.edit.cr.m_bottom.replace_text(v.as_str());
        }
        if which != 3 {
            s.edit.cr.m_left.replace_text(v.as_str());
        }
    }
    s.edit.cr.m_pressed = false;
    refresh_margin(s);
}

fn margin_dim(w: f64, h: f64, unit: usize) -> String {
    let u = unit.min(UNITS.len() - 1);
    let (factor, digits) = match u {
        0 => (25.4 / 72.0, 0),
        1 => (1.0 / 72.0, 2),
        _ => (1.0, 1),
    };
    let d = reader_i18n::decimal;
    format!("{} × {} {}", d(w * factor, digits), d(h * factor, digits), UNITS[u].0)
}

fn margin_foot(s: &App) -> Option<String> {
    let cr = &s.edit.cr;
    let add = margin_points(cr).ok()?;
    if add.iter().all(|v| *v == 0.0) {
        return Some(t::margin_err_zero().to_string());
    }
    let list = pages(s).ok()?;
    let tab = s.tab()?;
    let sizes: Vec<(f64, f64)> = list
        .iter()
        .filter_map(|&p| tab.view.layout.sizes.get(p).map(|z| (z.w as f64, z.h as f64)))
        .collect();
    let same = !sizes.is_empty() && sizes.len() == list.len() && sizes.windows(2).all(|w| (w[0].0 - w[1].0).abs() < 0.01 && (w[0].1 - w[1].1).abs() < 0.01);
    if same {
        let (w, h) = sizes[0];
        let [top, right, bottom, left] = add;
        let unit = cr.unit.min(UNITS.len() - 1);
        let from = margin_dim(w, h, unit);
        let to = margin_dim(w + left + right, h + top + bottom, unit);
        Some(t::margin_foot_same(list.len() as u64, from, to))
    } else {
        Some(t::margin_foot_mixed(list.len() as u64))
    }
}

fn margin_field(k: &Kit, which: usize, key: &'static str, label: &str, edit: &TextEdit, width: f32, pick: fn(&mut App) -> &mut TextEdit) -> El {
    let input = TextInput::new(edit)
        .label(label)
        .width(Some(width))
        .text_style(k.ty.ui.features(crate::chrome::TNUM))
        .invalid(margin_num(edit).is_none())
        .on_edit(pick)
        .on_change(move |s: &mut App, _tx: &mut Tx| margin_changed(s, which))
        .on_submit(|s: &mut App, _tx: &mut Tx| apply_margins(s))
        .build(k)
        .key(key);
    col().w(width).shrink().child(Field::new().label(label).control(input).build(k))
}

fn apply_margins(s: &mut App) {
    s.edit.cr.m_pressed = true;
    let live = margin_live_error(s);
    s.edit.cr.m_error = live.clone();
    if live.is_some() {
        return;
    }
    let add = match margin_points(&s.edit.cr) {
        Ok(a) => a,
        Err(e) => {
            s.edit.cr.m_error = Some(e);
            return;
        }
    };
    let list = match pages(s) {
        Ok(p) => p,
        Err(e) => {
            s.edit.cr.m_error = Some(e);
            return;
        }
    };
    let n = list.len();
    let centre = s.edit.cr.m_centre;
    if super::apply(s, Op::ExpandPages { pages: list, add, centre }).is_some() {
        if s.trace {
            eprintln!("trace: added margins to {n} pages");
        }
        close_size(s);
        s.edit.cr.m_error = None;
        s.edit.cr.m_pressed = false;
        s.edit.cr.error = None;
        s.edit.cr.trim_error = None;
        if s.edit.cr.on {
            fit_box(s);
        }
        s.edit.cr.trim_done = Some((t::margin_done(n as u64), Instant::now()));
    } else {
        s.edit.cr.m_error = s.edit.error.clone();
    }
}

pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let cr = &s.edit.cr;
    if !cr.size_open {
        return;
    }
    let body_h = chrome::dialog_body_h(s, 216.0, 340.0);
    let content_w = chrome::dialog_body_w(s, 500.0, 16.0);
    let mode_row = row().w_full().child(
        SegmentedControl::new(&[t::size_mode_paper(), t::size_mode_margins()], Some(cr.size_mode.min(1)))
            .label(t::page_size_title())
            .width(Some(content_w))
            .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                s.edit.cr.size_mode = i.min(1);
                s.edit.cr.error = None;
                s.edit.cr.m_error = None;
                s.edit.cr.m_pressed = false;
            })
            .build(k)
            .key("size-mode")
            .on_mount(|_: &mut App, tx: &mut Tx| chrome::reveal_dialog_control(tx, "size-mode")),
    );
    let mut body = col().w_full().gap(14.0).child(mode_row);
    let margin_mode = cr.size_mode == 1;
    if !margin_mode {
        let mut names: Vec<&str> = PAPERS.iter().map(|p| match p.0 { "Letter" => t::paper_letter(), "Legal" => t::paper_legal(), n => n }).collect();
        names.push(t::paper_custom());
        body = body.child(
            Field::new()
                .label(t::page_size_size())
                .control(
                    SegmentedControl::new(&names, Some(cr.paper))
                        .label(t::page_size_size())
                        .width(Some(content_w))
                        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                            s.edit.cr.paper = i;
                            s.edit.cr.error = None;
                        })
                        .build(k)
                        .key("size-paper"),
                )
                .build(k),
        );
        let custom = if cr.paper >= PAPERS.len() {
            let input = |edit: &TextEdit, key: &'static str, label: &str, pick: fn(&mut App) -> &mut TextEdit| {
                TextInput::new(edit).label(label).width(Some(96.0)).on_edit(pick).on_submit(|s: &mut App, _tx: &mut Tx| resize(s)).build(k).key(key)
            };
            let units: Vec<&str> = UNITS.iter().map(|u| u.0).collect();
            row()
                .w_full()
                .min_h(42.0)
                .gap(8.0)
                .center_y()
                .flex_wrap()
                .child(input(&cr.width, "size-width", t::page_size_width(), |s| &mut s.edit.cr.width))
                .child(text("×").font(k.ty.ui).color(k.c.text_muted))
                .child(input(&cr.height, "size-height", t::page_size_height(), |s| &mut s.edit.cr.height))
                .child(SegmentedControl::new(&units, Some(cr.unit)).label(t::page_size_unit()).on_pick(|s: &mut App, i, _tx: &mut Tx| s.edit.cr.unit = i).build(k).key("size-unit"))
        } else {
            el().key("size-custom-slot").w_full().h(42.0)
        };
        body = body.child(custom);
        body = body.child(
            Field::new()
                .label(t::page_size_content())
                .control(
                    SegmentedControl::new(&[t::page_size_scale_to_fit(), t::page_size_keep_centred()], Some((cr.fit == Fit::Centre) as usize))
                        .label(t::page_size_content())
                        .width(Some(content_w))
                        .on_pick(|s: &mut App, i, _tx: &mut Tx| s.edit.cr.fit = if i == 1 { Fit::Centre } else { Fit::Scale })
                        .build(k)
                        .key("size-fit"),
                )
                .build(k),
        );
        body = body.child(Field::new().label(t::pages_field()).control(scope_picker(s, k, "size-scope", Some(content_w))).build(k));
    } else {
        let margin_w = ((content_w - 24.0) / 4.0).floor().clamp(72.0, 111.0);
        let margin_input = |which: usize, key: &'static str, label: &str, edit: &TextEdit, pick: fn(&mut App) -> &mut TextEdit| margin_field(k, which, key, label, edit, margin_w, pick);
        body = body.child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .flex_wrap()
                .child(margin_input(0, "margin-top", t::margin_top(), &cr.m_top, |s| &mut s.edit.cr.m_top))
                .child(margin_input(2, "margin-bottom", t::margin_bottom(), &cr.m_bottom, |s| &mut s.edit.cr.m_bottom))
                .child(margin_input(3, "margin-left", t::margin_left(), &cr.m_left, |s| &mut s.edit.cr.m_left))
                .child(margin_input(1, "margin-right", t::margin_right(), &cr.m_right, |s| &mut s.edit.cr.m_right)),
        );
        let units: Vec<&str> = UNITS.iter().map(|u| u.0).collect();
        body = body.child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .justify_between()
                .flex_wrap()
                .child(
                    Checkbox::new(cr.m_link)
                        .label(t::margin_link())
                        .on_toggle(|s: &mut App| {
                            s.edit.cr.m_link = !s.edit.cr.m_link;
                            if s.edit.cr.m_link {
                                let v = s.edit.cr.m_top.text.clone();
                                s.edit.cr.m_right.replace_text(v.as_str());
                                s.edit.cr.m_bottom.replace_text(v.as_str());
                                s.edit.cr.m_left.replace_text(v.as_str());
                            }
                            s.edit.cr.m_pressed = false;
                            refresh_margin(s);
                        })
                        .build(k)
                        .key("margin-link"),
                )
                .child(
                    SegmentedControl::new(&units, Some(cr.unit.min(units.len() - 1)))
                        .label(t::page_size_unit())
                        .fit()
                        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                            s.edit.cr.unit = i.min(UNITS.len() - 1);
                            s.edit.cr.m_pressed = false;
                            refresh_margin(s);
                        })
                        .build(k)
                        .key("margin-unit"),
                ),
        );
        body = body.child(
            Field::new()
                .label(t::margin_content())
                .control(
                    SegmentedControl::new(&[t::margin_keep(), t::margin_centre()], Some(cr.m_centre as usize))
                        .label(t::margin_content())
                        .width(Some(content_w))
                        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                            s.edit.cr.m_centre = i == 1;
                            s.edit.cr.m_pressed = false;
                        })
                        .build(k)
                        .key("margin-fit"),
                )
                .build(k),
        );
        body = body.child(Field::new().label(t::pages_field()).control(scope_picker(s, k, "margin-scope", Some(content_w))).build(k));
        let live = margin_live_error(s);
        if let Some(e) = live.as_ref().filter(|e| e.as_str() != t::margin_err_zero()) {
            body = body.child(crate::chrome::inline_error("margin-error", e.clone(), k).w_full());
        }
    }
    let foot_note = if !margin_mode {
        // An error said under what failed, until it's fixed (DESIGN.md: errors).
        let note = match (&cr.error, pages(s)) {
            (Some(e), _) => crate::chrome::inline_error("size-note", e.clone(), k),
            (None, Err(e)) => text(e).font(k.ty.small).color(k.c.text_muted).wrap_anywhere().key("size-note"),
            (None, Ok(p)) => text(t::page_size_note(p.len() as u64)).font(k.ty.small).color(k.c.text_muted).wrap_anywhere().key("size-note"),
        };
        note.grow(1.0).min_w(0.0)
    } else {
        let words = match margin_foot(s) {
            Some(w) => w,
            None => match (margin_points(cr), pages(s)) {
                (Ok(_), Err(e)) => e,
                _ => String::new(),
            },
        };
        text(words)
            .font(k.ty.small.features(crate::chrome::TNUM))
            .color(k.c.text_muted)
            .wrap_anywhere()
            .key("margin-foot")
            .grow(1.0)
            .min_w(0.0)
    };
    let primary = if margin_mode {
        Button::new(t::margin_btn()).variant(ButtonVariant::Submit).on_press(apply_margins).build(k).key("margin-ok")
    } else {
        Button::new(t::page_size_change()).variant(ButtonVariant::Submit).on_press(resize).build(k).key("size-ok")
    };
    let scroll = col()
        .key("size-scroll")
        .w_full()
        .h(body_h)
        .scroll(rune::ScrollSpec::default())
        .scroll_edge_fade(16.0)
        .child(body);
    let body = col().w_full().px(16.0).child(scroll);
    let foot = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close_size).build(k).key("size-cancel"))
        .child(primary);
    chrome::dialog("page-size", t::page_size_title(), Some(t::page_size_about().to_string()), k)
        .width(500.0)
        .on_close(close_size)
        .child(body)
        .child(foot_note.w_full().px(16.0).py(8.0))
        .actions(foot)
        .build(k, layer);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn test_app(canvas_w: f32) -> App {
        let mut app = crate::app::init();
        app.viewport = [canvas_w, 720.0];
        app.canvas = [canvas_w, 720.0];
        app.scale = 1.0;
        app.tabs.clear();
        app.tabs.push(crate::tab::Tab::new(1, std::path::PathBuf::from("test.pdf")));
        app.active = 0;
        app.edit.cr.on = true;
        app
    }

    fn rects_overlap(a: [f32; 4], b: [f32; 4]) -> bool {
        let eps = 0.5;
        a[0] + eps < b[0] + b[2] && b[0] + eps < a[0] + a[2] && a[1] + eps < b[1] + b[3] && b[1] + eps < a[1] + a[3]
    }

    /// At narrow widths (360 pt, matching a phone browser or narrow split pane), the Crop bar's
    /// controls wrap cleanly within the frame with zero overlap; at normal desktop width (1200 pt),
    /// the bar stays on a single `ROW_H` line identical to before.
    #[test]
    fn crop_bar_never_overlaps_at_narrow_width_and_stays_single_line_on_desktop() {
        fn view(s: &App, _: &mut rune::Cx<App>) -> El {
            col().w_full().h_full().children(row_el(s, crate::chrome::kit(false)))
        }
        let keys = ["crop-scope", "crop-trim", "crop-auto", "crop-reset", "crop-size", "crop-cancel", "crop-apply"];

        // Narrow (360 pt): every control stays inside [0, 360] and no two controls overlap.
        let mut narrow = rune::Runtime::new(test_app(360.0), view, (360.0, 300.0), rune::Env::new(false, 1.0));
        narrow.frame(0.0);
        let boxes: Vec<(&str, [f32; 4])> = keys
            .iter()
            .map(|&k| {
                let (r, _) = narrow.presented(k).unwrap_or_else(|| panic!("missing {k} at 360 pt"));
                assert!(r[2] > 0.0 && r[3] > 0.0, "{k} must have non-zero size: {r:?}");
                assert!(r[0] >= -0.5 && r[0] + r[2] <= 360.5, "{k} overflows 360 pt frame: {r:?}");
                (k, r)
            })
            .collect();
        for i in 0..boxes.len() {
            for j in (i + 1)..boxes.len() {
                assert!(
                    !rects_overlap(boxes[i].1, boxes[j].1),
                    "{} ({:?}) overlaps {} ({:?}) at 360 pt",
                    boxes[i].0,
                    boxes[i].1,
                    boxes[j].0,
                    boxes[j].1
                );
            }
        }

        // Wide desktop (1200 pt): single ROW_H line, all controls aligned on one row, no overlap.
        let mut wide = rune::Runtime::new(test_app(1200.0), view, (1200.0, 300.0), rune::Env::new(false, 1.0));
        wide.frame(0.0);
        let (bar_rect, _) = wide.presented("crop-row").expect("crop-row at 1200 pt");
        assert!((bar_rect[3] - crate::chrome::ROW_H).abs() < 0.5, "desktop crop bar must remain ROW_H (40 pt), got {:?}", bar_rect);
        let wide_boxes: Vec<(&str, [f32; 4])> = keys
            .iter()
            .map(|&k| {
                let (r, _) = wide.presented(k).unwrap_or_else(|| panic!("missing {k} at 1200 pt"));
                assert!(r[0] >= -0.5 && r[0] + r[2] <= 1200.5, "{k} overflows 1200 pt frame: {r:?}");
                (k, r)
            })
            .collect();
        for i in 0..wide_boxes.len() {
            for j in (i + 1)..wide_boxes.len() {
                assert!(!rects_overlap(wide_boxes[i].1, wide_boxes[j].1));
            }
        }
        let first_cy = wide_boxes[0].1[1] + wide_boxes[0].1[3] * 0.5;
        for (k, r) in &wide_boxes {
            let cy = r[1] + r[3] * 0.5;
            assert!((cy - first_cy).abs() < 2.0, "{k} should share the single desktop row (cy={cy}, expected ~{first_cy})");
        }
    }

    /// Find bar (with Replace open) and floating Redact strip must fit inside a 360 pt pane
    /// without clipping past the left/right edges or overlapping controls.
    #[test]
    fn find_and_floating_strips_fit_narrow_pane() {
        fn find_view(s: &App, _: &mut rune::Cx<App>) -> El {
            el().w_full().h_full().children(crate::chrome::find_bar(s, crate::chrome::kit(false)))
        }
        let mut app = test_app(360.0);
        app.search_open = true;
        app.edit.rp.open = true;
        let mut rt = rune::Runtime::new(app, find_view, (360.0, 200.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let (bar, _) = rt.presented("find-bar").expect("find-bar");
        assert!(bar[0] >= 0.0 && bar[0] + bar[2] <= 360.5, "find-bar overflows 360 pt pane: {bar:?}");
        let (search, _) = rt.presented("search").expect("search input");
        let (close, _) = rt.presented("find-close").expect("find-close");
        assert!(!rects_overlap(search, close), "search ({search:?}) overlaps close ({close:?})");
        assert!(close[0] + close[2] <= 360.5, "find-close overflows 360 pt pane: {close:?}");

        fn redact_view(s: &App, _: &mut rune::Cx<App>) -> El {
            el().w_full().h_full().children(crate::edit::markup::pill(s, crate::chrome::kit(false)))
        }
        let mut rapp = test_app(360.0);
        rapp.edit.mk.tool = crate::edit::markup::Tool::Redact;
        let mut rrt = rune::Runtime::new(rapp, redact_view, (360.0, 200.0), rune::Env::new(false, 1.0));
        rrt.frame(0.0);
        let (pill, _) = rrt.presented("markup-pill").expect("markup-pill");
        assert!(pill[0] >= 0.0 && pill[0] + pill[2] <= 360.5, "markup-pill overflows 360 pt pane: {pill:?}");
    }

    /// Dragging inside a full-page crop box (the default or after Reset) draws a new box instead
    /// of doing nothing; dragging inside a smaller box moves it; dragging an edge handle still
    /// resizes it.
    #[test]
    fn drag_inside_full_page_crop_box_draws_new_box_and_smaller_box_moves() {
        let mut app = test_app(800.0);
        let sizes = std::sync::Arc::new(vec![reader_core::Size { w: 600.0, h: 800.0 }]);
        {
            let tab = app.tab_mut().expect("tab");
            tab.view.layout = crate::layout::Layout::new(sizes, 1.0, [800.0, 900.0], 1.0);
            tab.view.placed = true;
            tab.view.viewport = [800.0, 900.0];
        }
        let (ox, oy) = {
            let l = &app.tab().unwrap().view.layout;
            (l.lefts[0], l.tops[0])
        };
        app.edit.cr.page = 0;
        app.edit.cr.rect = Some([0.0, 0.0, 600.0, 800.0]);
        fn view(_: &App, _: &mut rune::Cx<App>) -> El {
            el().key("stage").w_full().h_full().on_drag(|s: &mut App, d: &mut Drag, _: &mut Tx| {
                on_drag(s, d);
            })
        }
        let mut rt = rune::Runtime::new(app, view, (800.0, 900.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let drag_pts = |rt: &mut rune::Runtime<App>, a: [f32; 2], b: [f32; 2]| {
            rt.pointer_move(ox + a[0], oy + a[1]);
            rt.pointer_down(ox + a[0], oy + a[1]);
            rt.pointer_move(ox + b[0], oy + b[1]);
            rt.pointer_up(ox + b[0], oy + b[1]);
            rt.frame(1.0 / 60.0);
        };

        // 1. Full-page box: dragging inside draws a new crop box around the dragged region.
        drag_pts(&mut rt, [100.0, 120.0], [260.0, 320.0]);
        assert_eq!(rt.state.edit.cr.rect, Some([100.0, 120.0, 260.0, 320.0]));

        // 2. Smaller-than-page box: dragging inside moves it cleanly.
        drag_pts(&mut rt, [150.0, 200.0], [180.0, 240.0]);
        assert_eq!(rt.state.edit.cr.rect, Some([130.0, 160.0, 290.0, 360.0]));

        // 3. Edge handle on a full-page box still resizes the grabbed edge.
        rt.state.edit.cr.rect = Some([0.0, 0.0, 600.0, 800.0]);
        drag_pts(&mut rt, [0.0, 400.0], [50.0, 400.0]);
        assert_eq!(rt.state.edit.cr.rect, Some([50.0, 0.0, 600.0, 800.0]));
    }
}
