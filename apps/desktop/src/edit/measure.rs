//! Measure: calibrated lengths, perimeters, areas and counts over the pages.
//!
//! The tool lives in a floating capsule at the foot of the pages: four measuring kinds, the page's
//! drawing scale (presets or calibration on the page), a colour and Undo, with Done to leave.
//! Length is a drag or two clicks; perimeter and area take clicks (Return or a double click
//! finishes, Backspace takes back a point); count places a numbered badge per click. Shift turns a
//! segment to 45 degree steps. Measurements are ordinary reader-ops markup annotations carrying
//! `MeasureData`, so they save in the file and export as a takeoff CSV.

use crate::app::App;
use crate::chrome;
use reader_core::Point;
use reader_core::measure::{
    MeasureData, MeasureKind, Preset, Scale, Unit, format_length, label_font_size, ltr_isolate,
    parse_decimal, segment_length, snap_angle_45,
};
use reader_i18n::t;
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::measure as ops_measure;
use reader_ops::edit::{EditDoc, Op, OpResult};
use rune::shape::Shape as Drawn;
use rune::time::Instant;
use rune::{
    Color, Cursor, Drag, El, FileDialogOptions, Icon, LineCap, Phase, TextEdit, TextStyle, Tx,
    canvas, col, el, row, text,
};
use rune_kit::{
    Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, Placement, Popover,
    SegmentedControl, TextInput,
};
use rune_theme_opencode::icons as ic;
use std::time::Duration;

/// How long a neutral confirmation pill stays up.
const SHOWN: Duration = Duration::from_secs(4);
/// Below this page-width the capsule shows compact controls.
const NARROW: f32 = 560.0;
/// The popover body width; padding makes the surface about 268 points wide.
const POP_W: f32 = 244.0;
/// A preview stroke's width in screen points.
const LINE_W: f32 = 1.5;
/// A dimension tick's half length in screen points.
const TICK: f32 = 5.0;
/// A vertex marker's radius in screen points.
const VERTEX: f32 = 3.0;

/// The toolbar, menu and pill icon: a ruler.
pub const ICON: Icon = Icon {
    name: "measure",
    view: 16.0,
    body: r#"<path d="M2 11.5L11.5 2L14 4.5L4.5 14L2 11.5Z" stroke="currentColor" stroke-linejoin="round"/><path d="M4.5 8.8L5.8 10.1M6.4 6.9L7.7 8.2M8.3 5L9.6 6.3M10.2 3.1L11.5 4.4" stroke="currentColor" stroke-linecap="round"/>"#,
};

static LENGTH_ICON: Icon = Icon {
    name: "measure-length",
    view: 16.0,
    body: r#"<path d="M2.5 5V11M13.5 5V11M2.5 8H13.5" stroke="currentColor" stroke-linecap="round"/>"#,
};
static PERIMETER_ICON: Icon = Icon {
    name: "measure-perimeter",
    view: 16.0,
    body: r#"<path d="M3 12L5 4L12.5 5.5L10.5 12.5" fill="none" stroke="currentColor" stroke-linejoin="round" stroke-linecap="round"/><circle cx="3" cy="12" r="1.4" fill="currentColor"/><circle cx="5" cy="4" r="1.4" fill="currentColor"/><circle cx="12.5" cy="5.5" r="1.4" fill="currentColor"/><circle cx="10.5" cy="12.5" r="1.4" fill="currentColor"/>"#,
};
static AREA_ICON: Icon = Icon {
    name: "measure-area",
    view: 16.0,
    body: r#"<path d="M2.5 12.5L5 3.5L13.5 6L11.5 13L2.5 12.5Z" fill="currentColor" fill-opacity="0.22" stroke="none"/><path d="M4.2 10.8L8.7 5.2M6.9 11.7L11.6 6.2" fill="none" stroke="currentColor" stroke-linecap="round"/><path d="M2.5 12.5L5 3.5L13.5 6L11.5 13L2.5 12.5Z" fill="none" stroke="currentColor" stroke-linejoin="round"/>"#,
};
static COUNT_ICON: Icon = Icon {
    name: "measure-count",
    view: 16.0,
    body: r#"<circle cx="5" cy="5" r="1.6" fill="currentColor"/><circle cx="11" cy="5" r="1.6" fill="currentColor"/><circle cx="5" cy="11" r="1.6" fill="currentColor"/><circle cx="11" cy="11" r="1.6" fill="currentColor"/>"#,
};
static SCALE_ICON: Icon = Icon {
    name: "measure-scale",
    view: 16.0,
    body: r#"<path d="M3 12.5L12.5 3L14 4.5L4.5 14L3 12.5Z" stroke="currentColor" stroke-linejoin="round"/><path d="M5.5 9.5V7.5M8 7V5M10.5 4.5V2.5M5.5 12.5L7 11" stroke="currentColor" stroke-linecap="round"/>"#,
};

const KINDS: [MeasureKind; 4] = [MeasureKind::Length, MeasureKind::Perimeter, MeasureKind::Area, MeasureKind::Count];

/// What calibration is doing.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
enum CalibState {
    #[default]
    Idle,
    /// Waiting for the first point.
    First,
    /// The first point is down; waiting for the second.
    Second { page: usize, p0: [f64; 2] },
    /// Two points are down: the scale popover asks for the known distance.
    Input { page: usize, pt_dist: f64 },
}

/// Default measurement colour index in `markup::COLORS` (blue, readable on white paper; 0 is yellow).
const DEFAULT_COLOR: usize = 2;

pub struct State {
    /// Measure mode is on.
    pub on: bool,
    pub kind: MeasureKind,
    /// Index into `markup::COLORS`.
    pub color: usize,
    pub subject: Option<String>,
    pub label: Option<String>,
    /// Positive depth for an area's volume, when valid.
    pub depth_val: Option<f64>,
    depth_text: TextEdit,
    depth_invalid: bool,
    /// Unit a calibrated or uncalibrated measurement displays in.
    pub unit: Unit,
    pub scale_open: bool,
    pub color_open: bool,
    /// Calibrate or apply presets to every page instead of the current one.
    scope_all: bool,
    calib: CalibState,
    calib_text: TextEdit,
    calib_invalid: bool,
    draft_page: Option<usize>,
    draft_pts: Vec<[f64; 2]>,
    /// A length drag is in progress.
    length_drag: bool,
    /// Pointer position over a page, for the live preview.
    hover: Option<(usize, [f64; 2])>,
    hint: Option<(String, Instant)>,
    pub error: Option<String>,
}

impl State {
    /// Whether this state holds an input method composition.
    pub(super) fn composing(&self) -> bool {
        let State {
            on: _, kind: _, color: _, subject: _,
            label: _, depth_val: _, depth_text, depth_invalid: _,
            unit: _, scale_open: _, color_open: _, scope_all: _,
            calib: _, calib_text, calib_invalid: _, draft_page: _,
            draft_pts: _, length_drag: _, hover: _, hint: _,
            error: _,
        } = self;
        depth_text.is_composing() || calib_text.is_composing()
    }
}

impl Default for State {
    fn default() -> Self {
        Self {
            on: false,
            kind: MeasureKind::default(),
            color: DEFAULT_COLOR,
            subject: None,
            label: None,
            depth_val: None,
            depth_text: TextEdit::default(),
            depth_invalid: false,
            unit: Unit::default(),
            scale_open: false,
            color_open: false,
            scope_all: false,
            calib: CalibState::Idle,
            calib_text: TextEdit::default(),
            calib_invalid: false,
            draft_page: None,
            draft_pts: Vec::new(),
            length_drag: false,
            hover: None,
            hint: None,
            error: None,
        }
    }
}

fn kind_label(kind: MeasureKind) -> &'static str {
    match kind {
        MeasureKind::Length => t::measure_length(),
        MeasureKind::Perimeter => t::measure_perimeter(),
        MeasureKind::Area => t::measure_area(),
        MeasureKind::Count => t::measure_count(),
    }
}

fn unit_label(unit: Unit) -> &'static str {
    match unit {
        Unit::Pt => t::measure_unit_pt(),
        Unit::In => t::measure_unit_in(),
        Unit::Ft => t::measure_unit_ft(),
        Unit::FtIn => t::measure_unit_ft_in(),
        Unit::Mm => t::measure_unit_mm(),
        Unit::Cm => t::measure_unit_cm(),
        Unit::M => t::measure_unit_m(),
        Unit::Yd => t::measure_unit_yd(),
    }
}

fn kind_icon(kind: MeasureKind) -> &'static Icon {
    match kind {
        MeasureKind::Length => &LENGTH_ICON,
        MeasureKind::Perimeter => &PERIMETER_ICON,
        MeasureKind::Area => &AREA_ICON,
        MeasureKind::Count => &COUNT_ICON,
    }
}

fn rgb(c: Color) -> [f64; 3] {
    [c.r as f64, c.g as f64, c.b as f64]
}

/// Whether the measure tool is on.
pub fn active(s: &App) -> bool {
    s.edit.ms.on
}

/// Whether a draft shape or a calibration pick is in progress.
pub fn has_draft(s: &App) -> bool {
    let ms = &s.edit.ms;
    !ms.draft_pts.is_empty() || matches!(ms.calib, CalibState::First | CalibState::Second { .. })
}

/// Whether a measure popover is open.
pub fn popover_open(s: &App) -> bool {
    let ms = &s.edit.ms;
    ms.scale_open || ms.color_open
}

/// Clear only the transient draft and preview state.
fn clear_draft(s: &mut App) {
    let ms = &mut s.edit.ms;
    ms.draft_page = None;
    ms.draft_pts.clear();
    ms.length_drag = false;
    ms.hover = None;
}

/// Open the measure tool on its current kind.
pub fn open(s: &mut App) {
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    super::tool_palette::cancel_placing(s);
    if crate::snapshot::active(s) {
        crate::snapshot::close(s);
    }
    if s.edit.cr.on {
        super::crop::close(s);
    }
    super::markup::set_tool(s, super::markup::Tool::Select);
    if super::editor(s).is_none() {
        return;
    }
    let ms = &mut s.edit.ms;
    ms.on = true;
    ms.scale_open = false;
    ms.color_open = false;
    ms.calib = CalibState::Idle;
    ms.calib_text = TextEdit::new("");
    ms.calib_invalid = false;
    ms.draft_page = None;
    ms.draft_pts.clear();
    ms.length_drag = false;
    ms.hover = None;
    ms.error = None;
}

/// Open the measure tool with a specific kind.
pub fn open_kind(s: &mut App, kind: MeasureKind) {
    s.edit.ms.kind = kind;
    open(s);
}

/// Configure a preset for the measure tool (colour, subject, label and area depth) and open it.
pub fn apply_tool_preset(
    s: &mut App,
    kind: MeasureKind,
    color_idx: Option<usize>,
    subject: Option<String>,
    label: Option<String>,
    depth: Option<f64>,
) {
    {
        let ms = &mut s.edit.ms;
        ms.kind = kind;
        if let Some(i) = color_idx {
            ms.color = i % super::markup::COLORS.len();
        }
        ms.subject = subject;
        ms.label = label;
        match depth.filter(|v| v.is_finite() && *v > 0.0) {
            Some(v) => {
                ms.depth_val = Some(v);
                ms.depth_text = TextEdit::new(v.to_string());
                ms.depth_invalid = false;
            }
            None => {
                ms.depth_val = None;
                ms.depth_text = TextEdit::new("");
                ms.depth_invalid = false;
            }
        }
    }
    if !s.edit.ms.on {
        open(s);
    } else {
        clear_draft(s);
        s.edit.ms.scale_open = false;
        s.edit.ms.color_open = false;
        s.edit.ms.calib = CalibState::Idle;
        s.edit.ms.calib_invalid = false;
        s.edit.ms.calib_text = TextEdit::new("");
    }
}

/// Leave measure mode, dropping any draft.
pub fn close(s: &mut App) {
    let ms = &mut s.edit.ms;
    ms.on = false;
    ms.scale_open = false;
    ms.color_open = false;
    ms.calib = CalibState::Idle;
    ms.calib_text = TextEdit::new("");
    ms.calib_invalid = false;
    ms.draft_page = None;
    ms.draft_pts.clear();
    ms.length_drag = false;
    ms.hover = None;
}

/// Cancel calibration, closing the scale popover.
fn cancel_calibration(s: &mut App) {
    let ms = &mut s.edit.ms;
    ms.calib = CalibState::Idle;
    ms.calib_text = TextEdit::new("");
    ms.calib_invalid = false;
    ms.scale_open = false;
    ms.draft_page = None;
    ms.draft_pts.clear();
    ms.hover = None;
}

/// Esc: close a popover, cancel a draft or calibration, else leave the tool.
pub fn escape(s: &mut App) {
    let (scale_open, color_open, calibrating) = {
        let ms = &s.edit.ms;
        (ms.scale_open, ms.color_open, !matches!(ms.calib, CalibState::Idle))
    };
    if scale_open || color_open {
        if calibrating {
            cancel_calibration(s);
        } else if scale_open {
            s.edit.ms.scale_open = false;
        } else {
            s.edit.ms.color_open = false;
        }
        return;
    }
    if calibrating {
        cancel_calibration(s);
        return;
    }
    if has_draft(s) {
        clear_draft(s);
        return;
    }
    close(s);
}

fn set_kind(s: &mut App, kind: MeasureKind) {
    let ms = &mut s.edit.ms;
    if ms.kind != kind {
        ms.draft_page = None;
        ms.draft_pts.clear();
        ms.length_drag = false;
        ms.hover = None;
        if matches!(ms.calib, CalibState::First | CalibState::Second { .. }) {
            ms.calib = CalibState::Idle;
        }
    }
    ms.kind = kind;
}

/// Finish the current draft shape when it has enough points; true when it was written.
pub fn finish_draft(s: &mut App) -> bool {
    let (page, kind, pts) = {
        let ms = &s.edit.ms;
        let Some(page) = ms.draft_page else { return false };
        let pts = ms.draft_pts.clone();
        (page, ms.kind, pts)
    };
    let done = match kind {
        MeasureKind::Length => {
            if pts.len() < 2 {
                false
            } else {
                commit_line(s, page, pts[0], pts[pts.len() - 1])
            }
        }
        MeasureKind::Perimeter => {
            if pts.len() < 2 {
                false
            } else {
                commit_polyline(s, page, pts)
            }
        }
        MeasureKind::Area => {
            if pts.len() < 3 {
                false
            } else {
                commit_polygon(s, page, pts)
            }
        }
        MeasureKind::Count => false,
    };
    if done {
        clear_draft(s);
    }
    done
}

/// Backspace: take back the last draft point, or step calibration back.
pub fn remove_last_point(s: &mut App) -> bool {
    let ms = &mut s.edit.ms;
    if let CalibState::Second { .. } = ms.calib {
        ms.calib = CalibState::First;
        ms.hover = None;
        return true;
    }
    if let CalibState::First = ms.calib {
        ms.calib = CalibState::Idle;
        ms.hover = None;
        return true;
    }
    if ms.draft_pts.pop().is_some() {
        if ms.draft_pts.is_empty() {
            ms.draft_page = None;
            ms.length_drag = false;
        }
        return true;
    }
    false
}

// ---- On-page interaction ----

fn page_point_in(s: &App, page: usize, d: &Drag) -> Option<[f64; 2]> {
    let tab = s.tab()?;
    let l = &tab.view.layout;
    let sz = l.sizes.get(page)?;
    let left = *l.lefts.get(page)?;
    let top = *l.tops.get(page)?;
    let x = ((tab.view.scroll[0] + d.x - left) / l.zoom).clamp(0.0, sz.w);
    let y = ((tab.view.scroll[1] + d.y - top) / l.zoom).clamp(0.0, sz.h);
    Some([x as f64, y as f64])
}

/// A page's size in points (layout when known, else the document's own page size).
fn page_dims(s: &App, page: usize) -> (f64, f64) {
    if let Some(sz) = s.tab().and_then(|t| t.view.layout.sizes.get(page).copied()) {
        return (sz.w as f64, sz.h as f64);
    }
    if let Some(sz) = s.tab().and_then(|t| t.doc.as_ref()).and_then(|d| d.page_size(page).ok()) {
        return (sz.w as f64, sz.h as f64);
    }
    (0.0, 0.0)
}

/// The viewer's drag while measuring.
pub fn on_drag(s: &mut App, d: &mut Drag, shift: bool) -> bool {
    if !s.edit.ms.on {
        return false;
    }
    let Some(tab) = s.tab() else { return false };
    if tab.doc.is_none() || tab.view.layout.is_empty() || tab.view.pinch != 1.0 || tab.view.layout.arrange.grid() {
        return false;
    }
    let (page, pt, zoom) = {
        let l = &tab.view.layout;
        let (page, _) = l.to_page(Point::new(tab.view.scroll[0] + d.x, tab.view.scroll[1] + d.y));
        let Some(pt) = page_point_in(s, page, d) else { return true };
        (page, pt, l.zoom as f64)
    };

    // Calibration takes two clicks.
    match s.edit.ms.calib {
        CalibState::First => {
            if d.phase == Phase::Down && d.clicks <= 1 {
                s.edit.ms.calib = CalibState::Second { page, p0: pt };
                s.edit.ms.hover = Some((page, pt));
            }
            return true;
        }
        CalibState::Second { page: cp, p0 } => {
            if d.phase == Phase::Down && d.clicks <= 1 {
                if page == cp {
                    let p1 = if shift { snap_angle_45(p0, pt) } else { pt };
                    let pt_dist = segment_length(p0, p1);
                    if pt_dist > 0.0 {
                        s.edit.ms.calib = CalibState::Input { page: cp, pt_dist };
                        s.edit.ms.scale_open = true;
                        s.edit.ms.calib_text = TextEdit::new("");
                        s.edit.ms.calib_invalid = false;
                        s.edit.ms.draft_page = None;
                        s.edit.ms.draft_pts.clear();
                        s.edit.ms.length_drag = false;
                        s.edit.ms.hover = None;
                    }
                } else {
                    s.edit.ms.calib = CalibState::Second { page, p0: pt };
                    s.edit.ms.hover = Some((page, pt));
                }
            }
            return true;
        }
        CalibState::Input { .. } => return true,
        CalibState::Idle => {}
    }

    if d.phase == Phase::Down && super::editor(s).is_none() {
        return true;
    }
    let kind = s.edit.ms.kind;
    match kind {
        MeasureKind::Count => {
            if d.phase == Phase::Down {
                commit_count(s, page, pt);
                s.edit.ms.hover = Some((page, pt));
            }
            true
        }
        MeasureKind::Length => {
            match d.phase {
                Phase::Down => {
                    let second = {
                        let ms = &mut s.edit.ms;
                        // A fresh press ends any gesture whose release was missed.
                        ms.length_drag = false;
                        if !ms.draft_pts.is_empty() && ms.draft_page == Some(page) {
                            Some(ms.draft_pts[0])
                        } else {
                            ms.draft_page = Some(page);
                            ms.draft_pts.clear();
                            ms.draft_pts.push(pt);
                            ms.length_drag = true;
                            ms.hover = Some((page, pt));
                            None
                        }
                    };
                    if let Some(first) = second {
                        let end = if shift { snap_angle_45(first, pt) } else { pt };
                        if segment_length(first, end) > 0.0 {
                            s.edit.ms.draft_pts.clear();
                            s.edit.ms.draft_page = None;
                            s.edit.ms.hover = None;
                            commit_line(s, page, first, end);
                        }
                    }
                }
                Phase::Move => {
                    let ms = &mut s.edit.ms;
                    if ms.length_drag
                        && ms.draft_page == Some(page)
                        && let Some(&first) = ms.draft_pts.first()
                    {
                        let end = if shift { snap_angle_45(first, pt) } else { pt };
                        ms.draft_pts.truncate(1);
                        ms.draft_pts.push(end);
                        ms.hover = Some((page, end));
                    }
                }
                Phase::Up => {
                    let mut pending: Option<([f64; 2], [f64; 2])> = None;
                    {
                        let ms = &mut s.edit.ms;
                        if ms.length_drag {
                            ms.length_drag = false;
                            if !d.cancelled() && ms.draft_page == Some(page) && ms.draft_pts.len() >= 2 {
                                let first = ms.draft_pts[0];
                                let end = *ms.draft_pts.last().unwrap_or(&first);
                                if segment_length(first, end) * zoom >= 2.0 {
                                    pending = Some((first, end));
                                } else {
                                    ms.draft_pts.truncate(1);
                                    ms.hover = Some((page, first));
                                }
                            }
                        }
                    }
                    if let Some((first, end)) = pending {
                        s.edit.ms.draft_pts.clear();
                        s.edit.ms.draft_page = None;
                        s.edit.ms.hover = None;
                        commit_line(s, page, first, end);
                    }
                }
            }
            true
        }
        MeasureKind::Perimeter | MeasureKind::Area => {
            match d.phase {
                Phase::Down => {
                    if d.clicks >= 2 {
                        if !s.edit.ms.draft_pts.is_empty() {
                            finish_draft(s);
                        }
                    } else {
                        let ms = &mut s.edit.ms;
                        if ms.draft_page != Some(page) {
                            ms.draft_pts.clear();
                            ms.draft_page = Some(page);
                        }
                        let p = if shift {
                            ms.draft_pts.last().map_or(pt, |last| snap_angle_45(*last, pt))
                        } else {
                            pt
                        };
                        if ms.draft_pts.last().is_none_or(|last| segment_length(*last, p) > 1e-6) {
                            ms.draft_pts.push(p);
                        }
                        ms.hover = Some((page, p));
                    }
                }
                Phase::Move => {
                    let ms = &mut s.edit.ms;
                    if ms.draft_page == Some(page)
                        && let Some(&last) = ms.draft_pts.last()
                    {
                        let p = if shift { snap_angle_45(last, pt) } else { pt };
                        ms.hover = Some((page, p));
                    }
                }
                Phase::Up => {}
            }
            true
        }
    }
}

/// Track the pointer over a page for the live preview.
pub fn hover(s: &mut App, page: usize, pt: [f64; 2], shift: bool) -> bool {
    let ms = &mut s.edit.ms;
    if !ms.on {
        return ms.hover.take().is_some();
    }
    let snapped = match ms.calib {
        CalibState::Second { page: cp, p0 } if cp == page && shift => snap_angle_45(p0, pt),
        CalibState::Second { .. } => pt,
        _ => match ms.kind {
            MeasureKind::Length => {
                if shift && ms.draft_pts.len() == 1 {
                    snap_angle_45(ms.draft_pts[0], pt)
                } else {
                    pt
                }
            }
            MeasureKind::Perimeter | MeasureKind::Area => {
                if shift {
                    ms.draft_pts.last().map_or(pt, |last| snap_angle_45(*last, pt))
                } else {
                    pt
                }
            }
            MeasureKind::Count => pt,
        },
    };
    let next = Some((page, snapped));
    if ms.hover != next {
        ms.hover = next;
        true
    } else {
        false
    }
}

/// The pointer over the pages while measuring.
pub fn cursor(s: &App) -> Option<Cursor> {
    let ms = &s.edit.ms;
    (ms.on || matches!(ms.calib, CalibState::First | CalibState::Second { .. })).then_some(Cursor::Crosshair)
}

// ---- Writing measurements ----

fn current_page_scale_in_doc(ed: &EditDoc, page: usize) -> Option<Scale> {
    ops_measure::page_scale(ed, page)
}

/// The page's calibrated scale from the editor when open, else from the shown document.
pub fn current_page_scale(s: &App, page: usize) -> Option<Scale> {
    if let Some(ed) = s.tab().and_then(|t| t.edit.editor.as_ref()) {
        return current_page_scale_in_doc(&ed.doc, page);
    }
    s.tab().and_then(|t| t.doc.as_ref()).and_then(|d| d.page_scale(page))
}

fn make_markup(s: &App, page: usize, shape: Shape, kind: MeasureKind, depth: Option<f64>, count_index: Option<u32>) -> Markup {
    let scale = current_page_scale(s, page);
    let unit = scale.as_ref().map_or(s.edit.ms.unit, |sc| sc.unit);
    let label = s.edit.ms.label.clone().filter(|l| !l.trim().is_empty());
    let md = MeasureData { kind, scale: scale.clone(), unit, depth, label, count_index };
    let lines = reader_ops::edit::measure::label_lines(&shape, &md, scale.as_ref(), true);
    let contents = (!lines.is_empty()).then(|| lines.join("\n"));
    let subject = s.edit.ms.subject.clone().filter(|v| !v.trim().is_empty());
    Markup {
        shape,
        color: rgb(super::markup::color(s.edit.ms.color, false)),
        opacity: 1.0,
        width: 2.0,
        contents,
        subject,
        measure: Some(md),
        ..Markup::default()
    }
}

fn add_markup(s: &mut App, page: usize, m: Markup) -> bool {
    let (id, date) = annots::stamp();
    matches!(super::apply(s, Op::AddMarkup { page, markup: m, id, date }), Some(OpResult::Annot(_)))
}

fn commit_line(s: &mut App, page: usize, from: [f64; 2], to: [f64; 2]) -> bool {
    let shape = Shape::Line { from, to, start_end: LineEnding::Butt, end_end: LineEnding::Butt };
    let m = make_markup(s, page, shape, MeasureKind::Length, None, None);
    add_markup(s, page, m)
}

fn commit_polyline(s: &mut App, page: usize, pts: Vec<[f64; 2]>) -> bool {
    let shape = Shape::PolyLine(pts);
    let m = make_markup(s, page, shape, MeasureKind::Perimeter, None, None);
    add_markup(s, page, m)
}

fn commit_polygon(s: &mut App, page: usize, pts: Vec<[f64; 2]>) -> bool {
    let depth = s.edit.ms.depth_val.filter(|v| v.is_finite() && *v > 0.0);
    let shape = Shape::Polygon(pts);
    let m = make_markup(s, page, shape, MeasureKind::Area, depth, None);
    add_markup(s, page, m)
}

fn commit_count(s: &mut App, page: usize, pt: [f64; 2]) -> bool {
    if s.tab().and_then(|t| t.edit.editor.as_ref()).is_none() && super::editor(s).is_none() {
        return false;
    }
    let (pw, ph) = page_dims(s, page);
    let r = label_font_size(pw, ph) * 0.72;
    let shape = Shape::Circle([pt[0] - r, pt[1] - r, pt[0] + r, pt[1] + r]);
    let subject = s.edit.ms.subject.clone().unwrap_or_default();
    let idx = s.tab().and_then(|t| t.edit.editor.as_ref()).map_or(1, |ed| ops_measure::next_count_index(&ed.doc, &subject));
    let m = make_markup(s, page, shape, MeasureKind::Count, None, Some(idx));
    add_markup(s, page, m)
}

/// Place a count badge at page point `pt` on `page` (also drives the tool headlessly).
pub fn place_count_direct(s: &mut App, page: usize, pt: [f64; 2]) {
    let _ = commit_count(s, page, pt);
}

// ---- Drawing scale ----

fn target_pages(s: &App, page: usize) -> Vec<usize> {
    if s.edit.ms.scope_all {
        let n = s.tab().map_or(0, |t| t.view.layout.len());
        (0..n).collect()
    } else {
        vec![page]
    }
}

/// Apply `Op::SetPageScale` to `pages` directly, reporting the outcome in the neutral hint.
pub fn set_page_scale_direct(s: &mut App, pages: Vec<usize>, scale: Option<Scale>) {
    let cleared = scale.is_none();
    match super::apply(s, Op::SetPageScale { pages, scale, date: annots::stamp().1 }) {
        Some(OpResult::Count(n)) => {
            s.edit.ms.error = None;
            let msg = if cleared {
                t::measure_scale_cleared().to_string()
            } else if n > 0 {
                t::measure_updated(n as u64)
            } else {
                t::measure_scale_applied().to_string()
            };
            s.edit.ms.hint = Some((msg, Instant::now()));
        }
        _ => {
            s.edit.ms.error = s.edit.error.clone();
        }
    }
}

fn preset_matches(scale: Option<&Scale>, p: &Preset) -> bool {
    scale.and_then(|s| s.matching_preset()).is_some_and(|m| m.id == p.id)
}

fn apply_preset(s: &mut App, p: Preset, page: usize) {
    let pages = target_pages(s, page);
    let scale = Scale::from_preset(&p);
    set_page_scale_direct(s, pages, Some(scale));
    s.edit.ms.scale_open = false;
    s.edit.ms.calib = CalibState::Idle;
    s.edit.ms.calib_invalid = false;
}

fn clear_scale_at(s: &mut App, page: usize) {
    let pages = target_pages(s, page);
    set_page_scale_direct(s, pages, None);
    s.edit.ms.scale_open = false;
    s.edit.ms.calib = CalibState::Idle;
    s.edit.ms.calib_text = TextEdit::new("");
    s.edit.ms.calib_invalid = false;
}

fn start_calibrate(s: &mut App) {
    let ms = &mut s.edit.ms;
    ms.scale_open = false;
    ms.color_open = false;
    ms.calib = CalibState::First;
    ms.calib_text = TextEdit::new("");
    ms.calib_invalid = false;
    ms.draft_page = None;
    ms.draft_pts.clear();
    ms.length_drag = false;
    ms.hover = None;
}

fn sync_calib(s: &mut App, _tx: &mut Tx) {
    let raw = s.edit.ms.calib_text.text.trim().to_string();
    if raw.is_empty() {
        return;
    }
    let good = matches!(parse_decimal(&raw), Some(v) if v.is_finite() && v > 0.0);
    s.edit.ms.calib_invalid = !good;
}

fn apply_calibration(s: &mut App) {
    let (page, pt_dist) = match s.edit.ms.calib {
        CalibState::Input { page, pt_dist } => (page, pt_dist),
        _ => return,
    };
    let raw = s.edit.ms.calib_text.text.clone();
    let Some(dist) = parse_decimal(&raw).filter(|v| v.is_finite() && *v > 0.0) else {
        s.edit.ms.calib_invalid = true;
        return;
    };
    let Some(scale) = Scale::from_calibration(pt_dist, dist, s.edit.ms.unit) else {
        s.edit.ms.calib_invalid = true;
        return;
    };
    let pages = target_pages(s, page);
    set_page_scale_direct(s, pages, Some(scale));
    let ms = &mut s.edit.ms;
    ms.calib = CalibState::Idle;
    ms.calib_text = TextEdit::new("");
    ms.calib_invalid = false;
    ms.scale_open = false;
}

fn sync_depth(s: &mut App, _tx: &mut Tx) {
    let raw = s.edit.ms.depth_text.text.trim().to_string();
    let ms = &mut s.edit.ms;
    if raw.is_empty() {
        ms.depth_val = None;
        ms.depth_invalid = false;
        return;
    }
    match parse_decimal(&raw) {
        Some(v) if v.is_finite() && v >= 0.0 => {
            ms.depth_val = (v > 0.0).then_some(v);
            ms.depth_invalid = false;
        }
        _ => {
            ms.depth_val = None;
            ms.depth_invalid = true;
        }
    }
}

fn open_unit_menu(s: &mut App) {
    use crate::own_menu::{At, Item, Row};
    let now = s.edit.ms.unit;
    let rows: Vec<Row> = Unit::ALL
        .iter()
        .map(|u| Row::Item(Item::new(format!("measure-unit-{}", u.as_str()), unit_label(*u)).checked(*u == now)))
        .collect();
    crate::own_menu::open(s, t::measure_calibrate_unit(), rows, At::Under("measure-calib-unit".into()), |s, picked, _tx| {
        if let Some(u) = picked.strip_prefix("measure-unit-").and_then(Unit::parse) {
            s.edit.ms.unit = u;
        }
    });
}

// ---- Capsule and popovers ----

fn open_tool_menu(s: &mut App) {
    use crate::own_menu::{At, Item, Row};
    let now = s.edit.ms.kind;
    let rows: Vec<Row> = KINDS
        .iter()
        .map(|k| Row::Item(Item::new(k.as_str(), kind_label(*k)).checked(*k == now)))
        .collect();
    crate::own_menu::open(s, t::measure_tool(), rows, At::Under("measure-tool-menu".into()), |s, picked, _tx| {
        if let Some(k) = MeasureKind::parse(picked) {
            set_kind(s, k);
        }
    });
}

fn open_more_menu(s: &mut App) {
    use crate::own_menu::{At, Item, Row, Rows};
    let now = s.edit.ms.color;
    let swatches: Vec<Row> = (0..super::markup::COLORS.len())
        .map(|i| Row::Item(Item::new(format!("measure-color-{i}"), super::markup::COLORS[i].0.text()).swatch(super::markup::color(i, false)).checked(i == now)))
        .collect();
    let rows = Rows::new()
        .item(Item::new("measure-colour", t::colour()).swatch(super::markup::color(now, false)).submenu(swatches))
        .group()
        .item(Item::new("measure-undo", t::undo()).icon(&super::markup::UNDO).shortcut_of("undo"))
        .done();
    crate::own_menu::open(s, t::measure_more_tools(), rows, At::Under("measure-more".into()), |s, picked, _tx| {
        if picked == "measure-undo" {
            super::undo(s);
        } else if let Some(i) = picked.strip_prefix("measure-color-").and_then(|v| v.parse::<usize>().ok()) {
            s.edit.ms.color = i % super::markup::COLORS.len();
        }
    });
}

fn scale_trigger(s: &App, k: &Kit, wide: bool) -> El {
    let open_now = s.edit.ms.scale_open;
    if wide {
        let page = s.tab().map(|t| t.view.current_page(s.viewport)).unwrap_or(0);
        let scale = current_page_scale(s, page);
        let accessible = scale.as_ref().map_or_else(|| t::measure_set_scale().to_string(), |sc| sc.display_label());
        let shown = scale.as_ref().map_or_else(|| t::measure_set_scale().to_string(), |sc| ltr_isolate(&sc.display_label()));
        Button::new(accessible)
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Large)
            .label_with(move |font, ink| text(shown.clone()).font(font.features(chrome::TNUM)).color(ink))
            .help(t::measure_scale_title())
            .on_press(|s: &mut App| {
                if s.edit.ms.scale_open && matches!(s.edit.ms.calib, CalibState::Input { .. }) {
                    cancel_calibration(s);
                } else {
                    s.edit.ms.scale_open = !s.edit.ms.scale_open;
                }
                s.edit.ms.color_open = false;
            })
            .build(k)
            .key("measure-scale")
            .preserve_focus_on_press(true)
    } else {
        IconButton::new(&SCALE_ICON)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Large)
            .label(t::measure_set_scale())
            .help(t::measure_set_scale())
            .expanded(open_now)
            .on_press(|s: &mut App| {
                if s.edit.ms.scale_open && matches!(s.edit.ms.calib, CalibState::Input { .. }) {
                    cancel_calibration(s);
                } else {
                    s.edit.ms.scale_open = !s.edit.ms.scale_open;
                }
                s.edit.ms.color_open = false;
            })
            .build(k)
            .key("measure-scale")
            .preserve_focus_on_press(true)
    }
}

fn scale_popover(s: &App, k: &Kit, wide: bool) -> Popover {
    let trigger = scale_trigger(s, k, wide);
    Popover::new("measure-scale-pop")
        .label(t::measure_scale_title())
        .title(t::measure_scale_title())
        .width(268.0)
        .gutter(8.0)
        .trigger(trigger)
        .open(s.edit.ms.scale_open)
        .placement(Placement::Top)
        .on_close(|s: &mut App| {
            if matches!(s.edit.ms.calib, CalibState::Input { .. }) {
                cancel_calibration(s);
            } else {
                s.edit.ms.scale_open = false;
            }
        })
}

fn colour_popover(s: &App, k: &Kit) -> Popover {
    let i = s.edit.ms.color;
    let trigger = Button::new(t::colour())
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .label_with(move |font, ink| {
            row()
                .gap(6.0)
                .center_y()
                .child(super::markup::swatch(super::markup::color(i, false), 14.0, chrome::kit(false)))
                .child(text(t::colour()).font(font).color(ink))
        })
        .help(t::colour())
        .on_press(|s: &mut App| {
            if matches!(s.edit.ms.calib, CalibState::Input { .. }) {
                cancel_calibration(s);
            }
            let ms = &mut s.edit.ms;
            ms.color_open = !ms.color_open;
            ms.scale_open = false;
        })
        .build(k)
        .key("measure-colour")
        .preserve_focus_on_press(true);
    Popover::new("measure-colour-pop")
        .label(t::colour())
        .gutter(8.0)
        .trigger(trigger)
        .open(s.edit.ms.color_open)
        .placement(Placement::Top)
        .on_close(|s: &mut App| s.edit.ms.color_open = false)
}

fn scale_action_row(k: &Kit, key: String, label: String) -> El {
    row()
        .key(key)
        .w_full()
        .h(24.0)
        .radius(k.radius.md)
        .justify_start()
        .center_y()
        .gap(6.0)
        .role("button")
        .label(label)
        .focusable(true)
        .focus_ring(2.0, 1.0, k.c.border_focus)
        .cursor(Cursor::Pointer)
        .press_on_return()
}

fn preset_group(s: &App, k: &Kit, page: usize, arch: bool) -> El {
    let scale = current_page_scale(s, page);
    let header = if arch { t::measure_scale_presets_arch() } else { t::measure_scale_presets_metric() };
    let mut group = col().w_full().gap(2.0).child(text(header).font(k.ty.small_medium).color(k.c.text_muted));
    for p in reader_core::measure::PRESETS.iter().copied().filter(|p| p.arch == arch) {
        let active = preset_matches(scale.as_ref(), &p);
        let slot = if active {
            row().w(16.0).center().child(rune::icon(&ic::CHECK, 12.0).color(k.c.icon_accent).a11y_hidden())
        } else {
            el().w(16.0)
        };
        let ink = if active { k.c.text_base } else { k.c.text_muted };
        let item = scale_action_row(k, format!("measure-preset-{}", p.id), p.label.to_string())
            .child(slot)
            .child(text(p.label).font(k.ty.ui).color(ink).truncate().shrink().min_w(0.0))
            .on_press(move |s: &mut App| apply_preset(s, p, page));
        group = group.child(k.interactive(item));
    }
    group
}

fn scale_body(s: &App, k: &Kit) -> El {
    let ms = &s.edit.ms;
    let page = match ms.calib {
        CalibState::Input { page, .. } => page,
        _ => s.tab().map(|t| t.view.current_page(s.viewport)).unwrap_or(0),
    };
    let scope = SegmentedControl::new(&[t::measure_scale_this_page(), t::measure_scale_all_pages()], Some(if ms.scope_all { 1 } else { 0 }))
        .label(t::measure_scale_title())
        .width(Some(POP_W))
        .on_pick(|s: &mut App, i, _tx: &mut Tx| s.edit.ms.scope_all = i == 1)
        .build(k)
        .key("measure-scale-scope");
    let mut body = col().w(POP_W).gap(10.0).child(scope);

    if matches!(ms.calib, CalibState::Input { .. }) {
        let dist = col()
            .w_full()
            .gap(4.0)
            .child(text(t::measure_calibrate_distance()).font(k.ty.small_medium).color(k.c.text_muted))
            .child(
                TextInput::new(&ms.calib_text)
                    .label(t::measure_calibrate_distance())
                    .width(Some(POP_W))
                    .invalid(ms.calib_invalid)
                    .on_edit(|s: &mut App| &mut s.edit.ms.calib_text)
                    .on_change(sync_calib)
                    .on_submit(|s: &mut App, _tx: &mut Tx| apply_calibration(s))
                    .build(k)
                    .key("measure-calib-dist"),
            );
        body = body.child(dist);
        let unit_btn = Button::new(unit_label(ms.unit))
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Large)
            .icon(&ic::CHEVRON_DOWN)
            .help(t::measure_calibrate_unit())
            .on_press(open_unit_menu)
            .build(k)
            .key("measure-calib-unit")
            .w_full();
        body = body.child(
            col()
                .w_full()
                .gap(4.0)
                .child(text(t::measure_calibrate_unit()).font(k.ty.small_medium).color(k.c.text_muted))
                .child(unit_btn),
        );
        if ms.calib_invalid {
            body = body.child(chrome::inline_error("measure-calib-error", t::measure_calibrate_invalid().to_string(), k).w_full());
        }
        body = body.child(
            row()
                .w_full()
                .gap(8.0)
                .center_y()
                .child(el().grow(1.0))
                .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).control_size(ControlSize::Large).on_press(cancel_calibration).build(k).key("measure-calib-cancel"))
                .child(Button::new(t::measure_calibrate_apply()).variant(ButtonVariant::Submit).control_size(ControlSize::Large).on_press(apply_calibration).build(k).key("measure-calib-apply")),
        );
        return body;
    }

    body = body.child(k.interactive(
        scale_action_row(k, "measure-calibrate-btn".to_string(), t::measure_calibrate().to_string())
            .child(rune::icon(&SCALE_ICON, 16.0).color(k.c.icon_muted).a11y_hidden())
            .child(text(t::measure_calibrate()).font(k.ty.ui).color(k.c.text_muted).truncate().shrink().min_w(0.0))
            .on_press(start_calibrate),
    ));
    body = body.child(preset_group(s, k, page, true));
    body = body.child(preset_group(s, k, page, false));
    if ms.kind == MeasureKind::Area {
        let depth = col()
            .w_full()
            .gap(4.0)
            .child(text(t::measure_depth()).font(k.ty.small_medium).color(k.c.text_muted))
            .child(
                TextInput::new(&ms.depth_text)
                    .label(t::measure_depth())
                    .placeholder(t::measure_depth_placeholder())
                    .width(Some(POP_W))
                    .invalid(ms.depth_invalid)
                    .on_edit(|s: &mut App| &mut s.edit.ms.depth_text)
                    .on_change(sync_depth)
                    .build(k)
                    .key("measure-depth-input"),
            );
        body = body.child(depth);
        if ms.depth_invalid {
            body = body.child(chrome::inline_error("measure-depth-error", t::measure_depth_invalid().to_string(), k).w_full());
        }
    }
    if current_page_scale(s, page).is_some() {
        body = body.child(k.interactive(
            scale_action_row(k, "measure-scale-clear".to_string(), t::measure_scale_clear().to_string())
                .child(text(t::measure_scale_clear()).font(k.ty.ui).color(k.c.text_base).truncate().shrink().min_w(0.0))
                .on_press(move |s: &mut App| clear_scale_at(s, page)),
        ));
    }
    body
}

fn besides_calibrating(s: &App) -> bool {
    matches!(s.edit.ms.calib, CalibState::First | CalibState::Second { .. })
}

/// The floating bottom capsule while measuring.
pub fn pill(s: &App, k: &Kit) -> Option<El> {
    let ms = &s.edit.ms;
    if !ms.on && !popover_open(s) {
        return None;
    }
    let ck = chrome::capsule_kit(k.dark);
    let items: Vec<El> = if besides_calibrating(s) {
        let words = if matches!(ms.calib, CalibState::First) { t::measure_calibrate_first() } else { t::measure_calibrate_second() };
        vec![
            row()
                .key("measure-calib-prompt")
                .min_h(28.0)
                .px(8.0)
                .center_y()
                .child(text(words).font(ck.ty.small_medium).color(ck.c.text_muted)),
            Button::new(t::cancel())
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Large)
                .on_press(cancel_calibration)
                .build(ck)
                .key("measure-calib-cancel")
                .preserve_focus_on_press(true),
        ]
    } else if s.canvas[0] >= NARROW {
        let mut items = Vec::new();
        for kind in KINDS {
            items.push(
                IconButton::new(kind_icon(kind))
                    .variant(IconButtonVariant::GhostMuted)
                    .control_size(ControlSize::Large)
                    .label(kind_label(kind))
                    .help(kind_label(kind))
                    .pressed(ms.kind == kind)
                    .on_press(move |s: &mut App| set_kind(s, kind))
                    .build(ck)
                    .key(format!("measure-tool-{}", kind.as_str()))
                    .preserve_focus_on_press(true),
            );
        }
        items.push(super::markup::strip_rule(ck));
        items.push(scale_popover(s, ck, true).build(ck, &mut Vec::new()));
        items.push(colour_popover(s, ck).build(ck, &mut Vec::new()));
        items.push(
            super::markup::strip_button(ck, Some(&super::markup::UNDO), t::undo(), false)
                .shortcut(crate::keymap::label("undo"))
                .on_press(super::undo)
                .build(ck)
                .key("measure-undo")
                .preserve_focus_on_press(true),
        );
        items.push(
            Button::new(t::done())
                .variant(ButtonVariant::Submit)
                .control_size(ControlSize::Large)
                .on_press(done)
                .build(ck)
                .key("measure-done")
                .preserve_focus_on_press(true),
        );
        items
    } else {
        let label = kind_label(ms.kind);
        let tool = Button::new(label)
            .variant(ButtonVariant::GhostMuted)
            .control_size(ControlSize::Large)
            .label_with(move |font, ink| {
                row()
                    .gap(4.0)
                    .center_y()
                    .child(text(label).font(font).color(ink))
                    .child(rune::icon(&ic::CHEVRON_DOWN, 14.0).color(ink))
            })
            .help(t::measure_tool())
            .on_press(open_tool_menu)
            .build(ck)
            .key("measure-tool-menu")
            .preserve_focus_on_press(true);
        let scale = scale_popover(s, ck, false).build(ck, &mut Vec::new());
        let more = IconButton::new(&ic::OUTLINE_DOTS)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Large)
            .label(t::measure_more_tools())
            .help(t::measure_more_tools())
            .on_press(open_more_menu)
            .build(ck)
            .key("measure-more")
            .preserve_focus_on_press(true);
        let done_btn = Button::new(t::done())
            .variant(ButtonVariant::Submit)
            .control_size(ControlSize::Large)
            .on_press(done)
            .build(ck)
            .key("measure-done")
            .preserve_focus_on_press(true);
        vec![tool, scale, more, done_btn]
    };
    let capsule = row()
        .key("measure-pill")
        .min_h(44.0)
        .px(6.0)
        .gaps(4.0, 2.0)
        .center_y()
        .shrink()
        .min_w(0.0)
        .radius(22.0)
        .fill(ck.c.bg_base)
        .border(1.0, ck.c.border_base)
        .hit()
        .children(items);
    Some(
        row()
            .key("measure-pill-bar")
            .pin(Some(chrome::INSET), None, Some(chrome::INSET), Some(20.0))
            .justify_center()
            .child(k.elevate(capsule, &k.elevation.floating)),
    )
}

fn done(s: &mut App) {
    finish_draft(s);
    close(s);
}

/// The popovers' layers (the scale popover and the colour swatches).
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if s.edit.ms.scale_open {
        let body = scale_body(s, k);
        let wide = s.canvas[0] >= NARROW;
        let _ = scale_popover(s, k, wide).padding(12.0).child(body).build(k, layer);
    }
    if s.edit.ms.color_open {
        let at = s.edit.ms.color;
        let swatches = row().gap(6.0).focus_group().children((0..super::markup::COLORS.len()).map(|i| {
            let ring = if i == at { k.c.border_focus } else { Color { a: 0.0, ..k.c.border_focus } };
            let name = super::markup::COLORS[i].0.text();
            let e = el()
                .key(format!("measure-color-{i}"))
                .role("button")
                .label(name)
                .help(name)
                .focusable(true)
                .press_on_return()
                .focus_selected(i == at);
            if i == at { e.autofocus() } else { e }
                .padding(2.0)
                .radius(12.0)
                .border(2.0, ring)
                .child(super::markup::swatch(super::markup::color(i, false), 18.0, k))
                .on_press(move |s: &mut App| {
                    s.edit.ms.color = i % super::markup::COLORS.len();
                    s.edit.ms.color_open = false;
                })
        }));
        let _ = colour_popover(s, k).padding(8.0).child(swatches).build(k, layer);
    }
}

// ---- Live overlay ----

fn circle_points(center: [f32; 2], r: f32) -> Vec<[f32; 2]> {
    (0..24)
        .map(|i| i as f32 * std::f32::consts::TAU / 24.0)
        .map(|a| [center[0] + r * a.cos(), center[1] + r * a.sin()])
        .collect()
}

fn add_ticks(d: Drawn, a: [f32; 2], b: [f32; 2], color: Color) -> Drawn {
    let (dx, dy) = (b[0] - a[0], b[1] - a[1]);
    let len = (dx * dx + dy * dy).sqrt();
    if len <= 0.001 {
        return d;
    }
    let (nx, ny) = (-dy / len, dx / len);
    d.line([a[0] - nx * TICK, a[1] - ny * TICK], [a[0] + nx * TICK, a[1] + ny * TICK], LINE_W, LineCap::Butt, color)
        .line([b[0] - nx * TICK, b[1] - ny * TICK], [b[0] + nx * TICK, b[1] + ny * TICK], LINE_W, LineCap::Butt, color)
}

fn draw_length(d: Drawn, a: [f32; 2], b: [f32; 2], color: Color) -> Drawn {
    let d = d.line(a, b, LINE_W, LineCap::Butt, color);
    add_ticks(d, a, b, color)
}

fn draw_vertices(mut d: Drawn, pts: &[[f32; 2]], color: Color) -> Drawn {
    for p in pts {
        d = d.fill(circle_points(*p, VERTEX), color);
    }
    d
}

fn shape_md(s: &App, page: usize, kind: MeasureKind, depth: Option<f64>) -> MeasureData {
    let scale = current_page_scale(s, page);
    let unit = scale.as_ref().map_or(s.edit.ms.unit, |sc| sc.unit);
    let label = s.edit.ms.label.clone().filter(|l| !l.trim().is_empty());
    MeasureData { kind, scale, unit, depth, label, count_index: None }
}

/// Draw the draft shape, its vertices and live dimension label over page `page`.
pub fn overlay(s: &App, page: usize, z: f32, k: &Kit, mut e: El) -> El {
    let ms = &s.edit.ms;
    if !ms.on {
        return e;
    }
    let Some(tab) = s.tab() else { return e };
    let Some(sz) = tab.view.layout.sizes.get(page) else { return e };
    let (w, h) = (sz.w * z, sz.h * z);
    let (pw, ph) = (sz.w as f64, sz.h as f64);
    let view = |p: &[f64; 2]| [p[0] as f32 * z, p[1] as f32 * z];
    let color = super::markup::color(ms.color, false);
    let hover = ms.hover.filter(|(p, _)| *p == page).map(|(_, p)| p);
    let mut drawn = Drawn::new();
    // (words, page-space anchor)
    let mut label: Option<(String, [f64; 2])> = None;

    match ms.calib {
        CalibState::First => {
            if let Some(h) = hover {
                drawn = drawn.fill(circle_points(view(&h), VERTEX), color);
            }
        }
        CalibState::Second { page: cp, p0 } => {
            if cp == page {
                let p1 = hover.unwrap_or(p0);
                let a = view(&p0);
                let b = view(&p1);
                drawn = draw_length(drawn, a, b, color);
                let len = segment_length(p0, p1);
                if len > 0.0 {
                    label = Some((format_length(len, Unit::Pt, true), [(p0[0] + p1[0]) / 2.0, (p0[1] + p1[1]) / 2.0]));
                }
            }
        }
        CalibState::Input { .. } | CalibState::Idle => {
            if ms.draft_page == Some(page) && !ms.draft_pts.is_empty() {
                match ms.kind {
                    MeasureKind::Length => {
                        let p0 = ms.draft_pts[0];
                        let p1 = if ms.draft_pts.len() >= 2 { ms.draft_pts[1] } else { hover.unwrap_or(p0) };
                        let a = view(&p0);
                        let b = view(&p1);
                        drawn = draw_length(drawn, a, b, color);
                        if segment_length(p0, p1) > 0.0 {
                            let shape = Shape::Line { from: p0, to: p1, start_end: LineEnding::Butt, end_end: LineEnding::Butt };
                            let md = shape_md(s, page, MeasureKind::Length, None);
                            let words = ops_measure::label_lines(&shape, &md, None, false).join("\n");
                            if !words.is_empty() {
                                label = Some((words, [(p0[0] + p1[0]) / 2.0, (p0[1] + p1[1]) / 2.0]));
                            }
                        }
                    }
                    MeasureKind::Perimeter | MeasureKind::Area => {
                        let mut pts = ms.draft_pts.clone();
                        if let Some(h) = hover
                            && pts.last().is_none_or(|last| segment_length(*last, h) > 1e-6)
                        {
                            pts.push(h);
                        }
                        let view_pts: Vec<[f32; 2]> = pts.iter().map(view).collect();
                        let closed = ms.kind == MeasureKind::Area && view_pts.len() >= 3;
                        if closed {
                            drawn = drawn.fill(view_pts.clone(), color.alpha(0.14));
                            drawn = drawn.stroke_with(view_pts.clone(), true, LINE_W, LineCap::Butt, color);
                        } else if view_pts.len() >= 2 {
                            drawn = drawn.stroke_with(view_pts.clone(), false, LINE_W, LineCap::Butt, color);
                        }
                        drawn = draw_vertices(drawn, &view_pts, color);
                        let md = shape_md(s, page, ms.kind, if ms.kind == MeasureKind::Area { ms.depth_val.filter(|v| v.is_finite() && *v > 0.0) } else { None });
                        if ms.kind == MeasureKind::Area && pts.len() >= 3 {
                            let shape = Shape::Polygon(pts.clone());
                            let words = ops_measure::label_lines(&shape, &md, None, false).join("\n");
                            if !words.is_empty() {
                                let c = reader_core::measure::polygon_centroid(&pts);
                                label = Some((words, c));
                            }
                        } else if ms.kind == MeasureKind::Perimeter && pts.len() >= 2 {
                            let shape = Shape::PolyLine(pts.clone());
                            let words = ops_measure::label_lines(&shape, &md, None, false).join("\n");
                            if !words.is_empty() {
                                let a = pts[pts.len() - 2];
                                let b = pts[pts.len() - 1];
                                label = Some((words, [(a[0] + b[0]) / 2.0, (a[1] + b[1]) / 2.0]));
                            }
                        }
                    }
                    MeasureKind::Count => {}
                }
            }
            if matches!(ms.calib, CalibState::Idle)
                && ms.kind == MeasureKind::Count
                && let Some(h) = hover
            {
                let r = label_font_size(pw, ph) * 0.72;
                let c = view(&h);
                let rv = (r as f32 * z).max(2.0);
                let ring = circle_points(c, rv);
                drawn = drawn
                    .stroke_with(ring, true, LINE_W, LineCap::Butt, color)
                    .fill(circle_points(c, VERTEX), color);
            }
        }
    }

    if !drawn.is_empty() {
        e = e.child(canvas(drawn).key("measure-drawing").absolute(0.0, 0.0).size(w, h));
    }
    if let Some((words, anchor)) = label {
        let fs = (label_font_size(pw, ph) as f32 * z).clamp(9.0, 28.0);
        let font = TextStyle::new(fs, 500.0);
        let lines: Vec<&str> = words.split('\n').collect();
        let widest = lines
            .iter()
            .map(|l| rune::text::measure(l, &[], font, None).0)
            .fold(0.0_f32, f32::max);
        let bw = widest + 8.0;
        let bh = fs * 1.25 * lines.len().max(1) as f32 + 2.0;
        let ax = anchor[0] as f32 * z;
        let ay = anchor[1] as f32 * z;
        let lx = (ax - bw / 2.0).clamp(2.0, (w - bw - 2.0).max(2.0));
        let ly = if ay - bh - 8.0 >= 2.0 {
            ay - bh - 8.0
        } else {
            (ay + 8.0).min((h - bh - 2.0).max(2.0))
        };
        let near_black = Color { r: 0.07, g: 0.07, b: 0.07, a: 1.0 };
        e = e.child(
            row()
                .key("measure-label")
                .absolute(lx, ly)
                .px(4.0)
                .py(1.0)
                .radius(4.0)
                .fill(Color::WHITE)
                .border(1.0, color)
                .child(text(words).font(font).color(near_black)),
        );
    }
    let _ = k;
    e
}

// ---- CSV export, hints and errors ----

/// Export the document's measurement takeoff as a CSV file.
pub fn export_csv_dialog(s: &mut App, tx: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    if tab.doc.is_none() {
        return;
    }
    let stem = tab.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if super::editor(s).is_none() {
        s.edit.ms.error = Some(t::measure_export_failed().to_string());
        return;
    }
    let csv = {
        let Some(ed) = s.tab().and_then(|t| t.edit.editor.as_ref()) else {
            s.edit.ms.error = Some(t::measure_export_failed().to_string());
            return;
        };
        match ops_measure::extract_takeoff(&ed.doc) {
            Ok(rows) => ops_measure::write_takeoff_csv(&rows).into_bytes(),
            Err(_) => {
                s.edit.ms.error = Some(t::measure_export_failed().to_string());
                return;
            }
        }
    };
    let title = t::measure_export_csv().trim_end_matches('…').trim_end().to_string();
    let options = FileDialogOptions { title, file_name: Some(format!("{stem} - takeoff.csv")), ..Default::default() }
        .filter("CSV", &["csv"]);
    crate::files::export_bytes(s, tx, options, csv, t::measure_export_failed().to_string(), |s, result| match result {
        Ok(name) => {
            s.edit.ms.error = None;
            s.edit.ms.hint = Some((t::measure_export_saved(&name), Instant::now()));
        }
        Err(e) => {
            s.edit.ms.error = Some(e);
            s.edit.ms.hint = None;
        }
    });
}

/// The neutral confirmation hint, if one is showing.
pub fn pill_note(s: &App) -> Option<String> {
    s.edit.ms.hint.as_ref().map(|(words, _)| words.clone()).filter(|w| !w.is_empty())
}

/// The last export or scale failure, in an error pill.
pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let title = s.edit.ms.error.clone()?;
    Some(chrome::error_pill(
        chrome::Failed { key: "measure-error", title, about: None, fix: None, details: None, close: dismiss_error },
        k,
    ))
}

fn dismiss_error(s: &mut App) {
    s.edit.ms.error = None;
}

/// Drop the confirmation hint once its time is up; true when it changed.
pub fn poll(s: &mut App) -> bool {
    let expired = s.edit.ms.hint.as_ref().is_some_and(|(_, at)| at.elapsed() >= SHOWN);
    if expired {
        s.edit.ms.hint = None;
    }
    expired
}
