//! Arrange on sheets: N-up pages per sheet and saddle-stitch booklets, in a rune-kit `Dialog`
//! with a live preview of each sheet drawn on a worker that always takes the newest request.
//! Applying is one `Op::Impose`, undone like any edit and saved incrementally, with a short
//! neutral hint pill saying what was arranged.

use crate::app::App;
use crate::chrome::{self, Countdown};
use reader_core::{CancelToken, Document, RenderRequest};
use reader_i18n::t;
use reader_ops::edit::impose::{grid_dims, ImposeLayout, ImposeSpec, NUpOrder};
use reader_ops::edit::{EditDoc, Op};
use rune::time::Instant;
use rune::{El, Pixels, ScrollSpec, TextEdit, Tx, col, el, row, text};
use rune_kit::{
    Button, ButtonVariant, Checkbox, ControlSize, Field, IconButton, IconButtonVariant, Kit,
    SegmentedControl, Select, SelectAppearance, TextInput,
};
use rune_theme_opencode::icons as ic;
use std::cell::RefCell;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// How long the done hint pill stays, unless the pointer rests on it.
const SHOWN: Duration = Duration::from_secs(4);

/// The preview box, in points.
const PREVIEW: [f32; 2] = [232.0, 300.0];

/// Paper the dialog offers, in points (portrait).
const PAPERS: [(&str, f64, f64); 5] = [
    ("Letter", 612.0, 792.0),
    ("A4", 595.28, 841.89),
    ("Legal", 612.0, 1008.0),
    ("A3", 841.89, 1190.55),
    ("A5", 419.53, 595.28),
];

const UNITS: [(&str, f64); 3] = [("mm", 72.0 / 25.4), ("in", 72.0), ("pt", 1.0)];

/// Pages per sheet choices, and their labels (numbers, not words, so the same in every language).
const PER_SHEET: [u8; 5] = [2, 4, 6, 9, 16];
const SHEET_NUMBERS: [&str; 5] = ["2", "4", "6", "9", "16"];
const UNIT_NAMES: [&str; 3] = ["mm", "in", "pt"];

/// The order choices' labels, in `NUpOrder` order (RowLtr, ColLtr, RowRtl).
const ORDER_LABELS: [fn() -> &'static str; 3] = [
    t::impose_order_row_ltr,
    t::impose_order_col_ltr,
    t::impose_order_row_rtl,
];

fn order_labels() -> Vec<String> {
    ORDER_LABELS.iter().map(|f| f().to_string()).collect()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Mode {
    #[default]
    NUp,
    Booklet,
}

pub struct State {
    pub open: bool,
    pub mode: Mode,
    per_sheet_idx: usize,
    binding_rtl: bool,
    sheet_idx: usize,
    landscape: bool,
    orient_user_set: bool,
    order_idx: usize,
    gutter: TextEdit,
    margin: TextEdit,
    unit: usize,
    auto_rotate: bool,
    scope: usize,
    range: TextEdit,
    preview_sheet: usize,
    preview: Option<(Pixels, f32, f32)>,
    total_sheets: usize,
    order_open: bool,
    job: u64,
    jobs: Option<crate::background::Lane<Job>>,
    rx: Option<Receiver<(u64, Rendered)>>,
    pub error: Option<String>,
    pub pressed: bool,
    pub done: Option<(String, Instant)>,
    pub failed: Option<String>,
}

impl Default for State {
    fn default() -> Self {
        State {
            open: false,
            mode: Mode::NUp,
            per_sheet_idx: 1,
            binding_rtl: false,
            sheet_idx: 0,
            landscape: false,
            orient_user_set: false,
            order_idx: 0,
            gutter: TextEdit::new("4"),
            margin: TextEdit::new("10"),
            unit: 0,
            auto_rotate: true,
            scope: 0,
            range: TextEdit::new(""),
            preview_sheet: 0,
            preview: None,
            total_sheets: 0,
            order_open: false,
            job: 0,
            jobs: None,
            rx: None,
            error: None,
            pressed: false,
            done: None,
            failed: None,
        }
    }
}

thread_local! {
    /// The dialog's state, kept out of `App` so this module can exist without changing `Edit`;
    /// its text fields point back into it through the lens functions below.
    static STATE: RefCell<Box<State>> = RefCell::new(Box::new(State::default()));
    /// The running countdown of the done hint. Kept outside `State` so its `Tween` survives
    /// frames and hover can pause it.
    static HINT: RefCell<Option<(Instant, Countdown)>> = const { RefCell::new(None) };
}

fn with_state<R>(f: impl FnOnce(&mut State) -> R) -> R {
    STATE.with(|cell| {
        let mut guard = cell.borrow_mut();
        f(&mut guard)
    })
}

/// Text-input lenses return a pointer into the heap-allocated state. The edit control only calls
/// them synchronously while handling input, never while `with_state` holds a borrow, so the
/// returned reference is valid for the duration of the call.
#[allow(unsafe_code)]
fn gutter_lens(_: &mut App) -> &mut TextEdit {
    let p: *mut TextEdit = STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        &mut st.gutter as *mut TextEdit
    });
    unsafe { &mut *p }
}

#[allow(unsafe_code)]
fn margin_lens(_: &mut App) -> &mut TextEdit {
    let p: *mut TextEdit = STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        &mut st.margin as *mut TextEdit
    });
    unsafe { &mut *p }
}

#[allow(unsafe_code)]
fn range_lens(_: &mut App) -> &mut TextEdit {
    let p: *mut TextEdit = STATE.with(|cell| {
        let mut st = cell.borrow_mut();
        &mut st.range as *mut TextEdit
    });
    unsafe { &mut *p }
}

/// A preview's pixels (width, height, RGBA), or why it couldn't be drawn.
type Rendered = Result<(u32, u32, Vec<u8>), String>;

struct Job {
    job: u64,
    doc: EditDoc,
    base: Document,
    page: usize,
    spec: ImposeSpec,
    scale: f32,
}

/// What a valid dialog state will impose.
struct Plan {
    spec: ImposeSpec,
    pages: usize,
    sheets: usize,
    sheet: [f64; 2],
    landscape: bool,
    mode: Mode,
}

fn order_at(i: usize) -> NUpOrder {
    match i {
        1 => NUpOrder::ColLtr,
        2 => NUpOrder::RowRtl,
        _ => NUpOrder::RowLtr,
    }
}

fn paper_names() -> Vec<&'static str> {
    PAPERS.iter().map(|p| match p.0 {
        "Letter" => t::paper_letter(),
        "Legal" => t::paper_legal(),
        n => n,
    }).collect()
}

fn paper_label(idx: usize) -> &'static str {
    let p = PAPERS.get(idx).copied().unwrap_or(PAPERS[0]);
    match p.0 {
        "Letter" => t::paper_letter(),
        "Legal" => t::paper_legal(),
        n => n,
    }
}

/// A gutter or margin as points, or `None` when it isn't a finite number 0 or more.
fn amount(edit: &TextEdit, unit: usize) -> Option<f64> {
    let raw = edit.text.trim().replace(',', ".");
    let v: f64 = raw.parse().ok()?;
    let k = UNITS.get(unit).copied().unwrap_or(UNITS[0]).1;
    (v.is_finite() && v >= 0.0).then_some(v * k)
}

/// The sheets' size in points in the orientation the mode uses (booklets are always landscape).
fn effective_sheet(st: &State) -> ([f64; 2], bool) {
    let (pw, ph) = PAPERS.get(st.sheet_idx).map(|p| (p.1, p.2)).unwrap_or((612.0, 792.0));
    let landscape = match st.mode {
        Mode::Booklet => true,
        Mode::NUp => st.landscape,
    };
    (if landscape { [ph, pw] } else { [pw, ph] }, landscape)
}

/// Which source pages the dialog arranges.
fn chosen_pages(s: &App, st: &State) -> Result<Vec<usize>, String> {
    let n = s.tab().map_or(0, |t| t.view.layout.len());
    match st.scope {
        1 => Ok(super::page_commands::for_dialog(s).unwrap_or_else(|| (0..n).collect())),
        2 => reader_core::parse_page_range(&st.range.text, n).map_err(|e| e.message),
        _ => Ok((0..n).collect()),
    }
}

/// The imposition `st` asks for, its page and sheet counts, or why it can't be made.
fn plan_for(s: &App, st: &State) -> Result<Plan, String> {
    let gutter = amount(&st.gutter, st.unit).ok_or_else(|| t::impose_err_number().to_string())?;
    let margin = amount(&st.margin, st.unit).ok_or_else(|| t::impose_err_number().to_string())?;
    let pages = chosen_pages(s, st)?;
    let (sheet, landscape) = effective_sheet(st);
    let layout = match st.mode {
        Mode::NUp => ImposeLayout::NUp {
            per_sheet: PER_SHEET.get(st.per_sheet_idx).copied().unwrap_or(4),
            order: order_at(st.order_idx),
            auto_rotate: st.auto_rotate,
        },
        Mode::Booklet => ImposeLayout::Booklet { rtl_binding: st.binding_rtl },
    };
    let spec = ImposeSpec { pages: Some(pages.clone()), layout, sheet, gutter, margin };
    let (cols, rows) = match layout {
        ImposeLayout::NUp { per_sheet, .. } => grid_dims(per_sheet, sheet[0] > sheet[1]),
        ImposeLayout::Booklet { .. } => grid_dims(2, true),
    };
    let cell_w = (sheet[0] - 2.0 * margin - (cols.saturating_sub(1)) as f64 * gutter) / cols as f64;
    let cell_h = (sheet[1] - 2.0 * margin - (rows.saturating_sub(1)) as f64 * gutter) / rows as f64;
    if !(cell_w > 18.0 && cell_h > 18.0) {
        return Err(t::impose_err_tight().to_string());
    }
    let sheets = match st.mode {
        Mode::NUp => {
            let per = usize::from(PER_SHEET.get(st.per_sheet_idx).copied().unwrap_or(4));
            pages.len().div_ceil(per)
        }
        Mode::Booklet => {
            let padded = pages.len().div_ceil(4) * 4;
            (padded / 4).max(1)
        }
    };
    Ok(Plan { spec, pages: pages.len(), sheets, sheet, landscape, mode: st.mode })
}

/// Pages ▸ Arrange on sheets… or Make a booklet….
pub fn open(s: &mut App, mode: Mode, tx: &mut Tx) {
    let _ = tx;
    if s.tab().is_none_or(|t| t.doc.is_none()) || super::editor(s).is_none() {
        return;
    }
    // Two pages selected or more: the dialog starts on them (`page_commands::for_dialog`).
    let selected = super::page_commands::for_dialog(s).is_some();
    with_state(|st| {
        st.open = true;
        st.mode = mode;
        if !st.orient_user_set {
            st.landscape = matches!(mode, Mode::Booklet);
        }
        st.scope = if selected {
            1
        } else if st.scope == 1 {
            0
        } else {
            st.scope
        };
        st.error = None;
        st.pressed = false;
        st.done = None;
        st.failed = None;
        st.preview = None;
        st.preview_sheet = 0;
        st.total_sheets = 0;
        st.order_open = false;
        st.jobs = None;
        st.rx = None;
        let (jobs, rx) = worker();
        st.jobs = Some(jobs);
        st.rx = Some(rx);
    });
    HINT.with(|h| *h.borrow_mut() = None);
    s.popup = None;
    refresh(s);
}

pub fn close(s: &mut App) {
    let _ = s;
    with_state(|st| {
        st.open = false;
        st.order_open = false;
        // The worker ends with its channel.
        st.jobs = None;
        st.rx = None;
        st.preview = None;
        st.error = None;
        st.pressed = false;
    });
}

/// The preview worker: renders the newest job, dropping the ones it hasn't started.
fn worker() -> (crate::background::Lane<Job>, Receiver<(u64, Rendered)>) {
    let (out, rx) = channel();
    let jobs = crate::background::Lane::latest("impose-preview", move |job: Job| {
        reader_core::memtag::set(reader_core::memtag::Tag::Edit);
        let id = job.job;
        if out.send((id, render(job))).is_err() {
            return false;
        }
        crate::boot::wake();
        true
    })
    .expect("spawn preview");
    (jobs, rx)
}

fn render(job: Job) -> Rendered {
    let mut d = job.doc;
    d.apply(Op::Impose { spec: job.spec }).map_err(|e| e.to_string())?;
    let doc = d.overlay().and_then(|o| job.base.with_overlay(o)).map_err(|e| e.to_string())?;
    let b = doc.render(&RenderRequest::page(job.page, job.scale), &CancelToken::new()).map_err(|e| e.to_string())?;
    Ok((b.width, b.height, b.data))
}

/// Ask the worker for a new preview of the sheet in view and update the sheet count.
fn refresh(s: &mut App) {
    let Some((doc, base)) = super::editor(s).map(|ed| (ed.doc.clone(), ed.base.clone())) else { return };
    let ui_scale = s.scale.max(1.0);
    with_state(|st| {
        if !st.open {
            return;
        }
        st.error = None;
        let plan = match plan_for(s, st) {
            Ok(p) => p,
            Err(_) => {
                st.total_sheets = 0;
                st.preview_sheet = 0;
                st.preview = None;
                st.job += 1;
                return;
            }
        };
        st.total_sheets = plan.sheets;
        if plan.sheets == 0 {
            st.preview_sheet = 0;
            st.preview = None;
            st.job += 1;
            return;
        }
        if st.preview_sheet >= plan.sheets {
            st.preview_sheet = plan.sheets - 1;
        }
        let fit = (PREVIEW[0] as f64 / plan.sheet[0]).min(PREVIEW[1] as f64 / plan.sheet[1]) as f32;
        st.job += 1;
        let job = Job {
            job: st.job,
            doc,
            base,
            page: st.preview_sheet,
            spec: plan.spec,
            scale: fit * ui_scale,
        };
        if let Some(jobs) = &st.jobs {
            jobs.send(job);
        }
    });
}

/// Whether the dialog is open.
pub fn is_open() -> bool {
    STATE.with(|cell| cell.borrow().open)
}

/// The preview worker's results and the done hint's countdown. True when the view changed.
pub fn poll(s: &mut App) -> bool {
    let scale = s.scale.max(1.0);
    let mut changed = false;
    with_state(|st| {
        let Some(rx) = &st.rx else { return };
        while let Ok((job, r)) = rx.try_recv() {
            if job != st.job {
                continue;
            }
            match r {
                Ok((w, h, data)) => {
                    let px = Pixels::new();
                    px.set(w, h, data);
                    st.preview = Some((px, w as f32 / scale, h as f32 / scale));
                    changed = true;
                }
                Err(e) => {
                    if st.open {
                        st.error = Some(e);
                        changed = true;
                    }
                }
            }
        }
    });
    let started = with_state(|st| st.done.as_ref().map(|(_, at)| *at));
    if let Some(started) = started {
        let now = Instant::now();
        let expired = HINT.with(|h| {
            let mut h = h.borrow_mut();
            if h.as_ref().is_none_or(|(at, _)| *at != started) {
                *h = Some((started, Countdown::new(SHOWN, started)));
            }
            h.as_ref().and_then(|(_, c)| c.until).is_some_and(|until| now >= until)
        });
        if expired {
            with_state(|st| st.done = None);
            HINT.with(|h| *h.borrow_mut() = None);
            changed = true;
        }
    } else {
        HINT.with(|h| *h.borrow_mut() = None);
    }
    changed
}

fn step_sheet(s: &mut App, delta: isize) {
    let moved = with_state(|st| {
        if st.total_sheets == 0 {
            return false;
        }
        let last = st.total_sheets - 1;
        let cur = st.preview_sheet.min(last) as isize;
        let next = (cur + delta).clamp(0, last as isize) as usize;
        if next == st.preview_sheet {
            return false;
        }
        st.preview_sheet = next;
        true
    });
    if moved {
        refresh(s);
    }
}

/// The page(s) requested, checking the numeric fields first, then applying one undoable edit,
/// closing the dialog and setting the neutral done hint.
fn apply(s: &mut App) {
    let plan = with_state(|st| plan_for(s, st));
    let plan = match plan {
        Ok(p) => p,
        Err(_) => {
            with_state(|st| st.pressed = true);
            return;
        }
    };
    let Plan { spec, pages, sheets, mode, .. } = plan;
    if super::apply(s, Op::Impose { spec }).is_some() {
        close(s);
        let msg = match mode {
            Mode::NUp => t::impose_done_nup(pages as u64, sheets as u64),
            Mode::Booklet => t::impose_done_booklet(sheets as u64),
        };
        let now = Instant::now();
        with_state(|st| {
            st.done = Some((msg, now));
            st.failed = None;
            st.pressed = false;
        });
        HINT.with(|h| *h.borrow_mut() = Some((now, Countdown::new(SHOWN, now))));
    } else {
        let msg = t::impose_failed().to_string();
        close(s);
        with_state(|st| {
            st.done = None;
            st.failed = Some(msg);
        });
        HINT.with(|h| *h.borrow_mut() = None);
    }
}

fn dismiss_failed(_s: &mut App) {
    with_state(|st| st.failed = None);
}

// ---- The dialog ----

fn input(edit: &TextEdit, key: &str, label: &str, pick: fn(&mut App) -> &mut TextEdit, invalid: bool, k: &Kit) -> El {
    TextInput::new(edit)
        .label(label)
        .width(None)
        .invalid(invalid)
        .on_edit(pick)
        .on_change(|s: &mut App, _tx: &mut Tx| refresh(s))
        .on_submit(|s: &mut App, _tx: &mut Tx| apply(s))
        .build(k)
        .key(key.to_string())
}

fn scope_choices(s: &App) -> Vec<(usize, String)> {
    let mut out = vec![(0, t::impose_scope_all().to_string())];
    if let Some(pages) = super::page_commands::for_dialog(s) {
        out.push((1, t::impose_scope_selected(pages.len() as u64)));
    }
    out.push((2, t::impose_scope_range().to_string()));
    out
}

fn controls(s: &App, k: &Kit, st: &State, plan: &Result<Plan, String>, layer: &mut Vec<El>) -> El {
    let col_w = chrome::dialog_body_w(s, 600.0, 16.0).min(296.0);
    let mut c = col().w(col_w).gap(14.0).shrink();
    let mode_idx = match st.mode {
        Mode::NUp => 0,
        Mode::Booklet => 1,
    };
    c = c.child(
        Field::new()
            .label(t::impose_mode())
            .control(
                SegmentedControl::new(&[t::impose_mode_nup(), t::impose_mode_booklet()], Some(mode_idx))
                    .label(t::impose_mode())
                    .width(Some(col_w))
                    .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                        with_state(|st| {
                            let next = if i == 1 { Mode::Booklet } else { Mode::NUp };
                            if st.mode != next {
                                st.mode = next;
                                if !st.orient_user_set {
                                    st.landscape = matches!(next, Mode::Booklet);
                                }
                                st.preview_sheet = 0;
                            }
                        });
                        refresh(s);
                    })
                    .build(k)
                    .key("impose-mode")
                    .on_mount(|_: &mut App, tx: &mut Tx| chrome::reveal_dialog_control(tx, "impose-mode")),
            )
            .build(k),
    );
    match st.mode {
        Mode::NUp => {
            c = c.child(
                Field::new()
                    .label(t::impose_per_sheet())
                    .control(
                        SegmentedControl::new(&SHEET_NUMBERS, Some(st.per_sheet_idx.min(SHEET_NUMBERS.len() - 1)))
                            .label(t::impose_per_sheet())
                            .width(Some(col_w))
                            .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                                with_state(|st| {
                                    st.per_sheet_idx = i.min(PER_SHEET.len() - 1);
                                    st.preview_sheet = 0;
                                });
                                refresh(s);
                            })
                            .build(k)
                            .key("impose-n"),
                    )
                    .build(k),
            );
        }
        Mode::Booklet => {
            c = c.child(
                Field::new()
                    .label(t::impose_binding())
                    .control(
                        SegmentedControl::new(&[t::impose_binding_left(), t::impose_binding_right()], Some(st.binding_rtl as usize))
                            .label(t::impose_binding())
                            .width(Some(col_w))
                            .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                                with_state(|st| {
                                    st.binding_rtl = i == 1;
                                    st.preview_sheet = 0;
                                });
                                refresh(s);
                            })
                            .build(k)
                            .key("impose-binding"),
                    )
                    .build(k),
            );
        }
    }
    let papers = paper_names();
    c = c.child(
        Field::new()
            .label(t::impose_sheet())
            .control(
                SegmentedControl::new(&papers, Some(st.sheet_idx.min(PAPERS.len() - 1)))
                    .label(t::impose_sheet())
                    .width(Some(col_w))
                    .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                        with_state(|st| {
                            st.sheet_idx = i.min(PAPERS.len() - 1);
                            st.preview_sheet = 0;
                        });
                        refresh(s);
                    })
                    .build(k)
                    .key("impose-sheet"),
            )
            .build(k),
    );
    if st.mode == Mode::NUp {
        c = c.child(
            Field::new()
                .label(t::impose_orientation())
                .control(
                    SegmentedControl::new(&[t::impose_orient_portrait(), t::impose_orient_landscape()], Some(st.landscape as usize))
                        .label(t::impose_orientation())
                        .width(Some(col_w))
                        .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                            with_state(|st| {
                                st.landscape = i == 1;
                                st.orient_user_set = true;
                                st.preview_sheet = 0;
                            });
                            refresh(s);
                        })
                        .build(k)
                        .key("impose-orient"),
                )
                .build(k),
        );
    } else {
        c = c.child(
            text(t::impose_booklet_orient_note())
                .font(k.ty.small)
                .color(k.c.text_muted)
                .wrap_anywhere()
                .w_full()
                .key("impose-booklet-orient"),
        );
    }
    if st.mode == Mode::NUp {
        let labels = order_labels();
        let order = Select::new("impose-order", &labels)
            .appearance(SelectAppearance::Field)
            .width(col_w)
            .label(t::impose_order())
            .current(labels.get(st.order_idx).map(String::as_str))
            .open(st.order_open)
            .on_toggle(|_s: &mut App| with_state(|st| st.order_open = !st.order_open))
            .on_close(|_s: &mut App| with_state(|st| st.order_open = false))
            .on_choose(|s: &mut App, v, _tx: &mut Tx| {
                with_state(|st| {
                    let labels = order_labels();
                    if let Some(i) = labels.iter().position(|l| l.as_str() == v) {
                        st.order_idx = i;
                    }
                    st.order_open = false;
                    st.preview_sheet = 0;
                });
                refresh(s);
            })
            .build(k, layer);
        c = c.child(Field::new().label(t::impose_order()).control(order).build(k));
    }
    let gutter_bad = amount(&st.gutter, st.unit).is_none();
    let margin_bad = amount(&st.margin, st.unit).is_none();
    // Keep both values aligned, giving each its translated label's natural width. The
    // existing wrapping row puts the unit picker on the next line when space runs out.
    let value_width = |label: &str| rune::text::measure(label, &[], k.ty.ui_medium, None).0.ceil().clamp(76.0, col_w.max(76.0));
    let gutter_w = value_width(t::impose_gutter());
    let margin_w = value_width(t::impose_margin());
    let unit_w = if gutter_w + margin_w + 144.0 <= col_w { 128.0 } else { col_w };
    c = c.child(
        row()
            .w(col_w)
            .gap(8.0)
            .items_start()
            .flex_wrap()
            .child(
                col().w(gutter_w).child(
                    Field::new()
                        .label(t::impose_gutter())
                        .control(input(&st.gutter, "impose-gutter", t::impose_gutter(), gutter_lens, gutter_bad, k))
                        .build(k),
                ),
            )
            .child(
                col().w(margin_w).child(
                    Field::new()
                        .label(t::impose_margin())
                        .control(input(&st.margin, "impose-margin", t::impose_margin(), margin_lens, margin_bad, k))
                        .build(k),
                ),
            )
            .child(
                col().w(unit_w).child(
                    Field::new()
                        .label(t::page_size_unit())
                        .control(
                            SegmentedControl::new(&UNIT_NAMES, Some(st.unit.min(UNIT_NAMES.len() - 1)))
                                .label(t::page_size_unit())
                                .width(Some(unit_w))
                                .on_pick(|s: &mut App, i, _tx: &mut Tx| {
                                    with_state(|st| st.unit = i.min(UNITS.len() - 1));
                                    refresh(s);
                                })
                                .build(k)
                                .key("impose-unit"),
                        )
                        .build(k),
                ),
            ),
    );
    let inline = st.error.clone().or_else(|| plan.as_ref().err().cloned());
    if let Some(e) = inline {
        c = c.child(chrome::inline_error("impose-error", e, k).w_full());
    }
    if st.mode == Mode::NUp {
        c = c.child(
            Checkbox::new(st.auto_rotate)
                .label(t::impose_auto_rotate()).wrap_anywhere()
                .on_toggle(|s: &mut App| {
                    with_state(|st| st.auto_rotate = !st.auto_rotate);
                    refresh(s);
                })
                .build(k)
                .key("impose-rotate"),
        );
    }
    let choices = scope_choices(s);
    let current = choices.iter().position(|(v, _)| *v == st.scope).unwrap_or(0);
    let words: Vec<String> = choices.iter().map(|(_, w)| w.clone()).collect();
    let values: Vec<usize> = choices.iter().map(|(v, _)| *v).collect();
    c = c.child(
        Field::new()
            .label(t::impose_pages())
            .control(
                SegmentedControl::new(&words, Some(current))
                    .label(t::impose_pages())
                    .width(Some(col_w))
                    .on_pick(move |s: &mut App, i, tx: &mut Tx| {
                        let scope = values.get(i).copied().unwrap_or(0);
                        with_state(|st| {
                            st.scope = scope;
                            st.preview_sheet = 0;
                        });
                        if scope == 2 {
                            tx.focus("impose-range", true);
                        }
                        refresh(s);
                    })
                    .build(k)
                    .key("impose-scope"),
            )
            .build(k),
    );
    if st.scope == 2 {
        let bad = chosen_pages(s, st).is_err() && !st.range.text.trim().is_empty();
        c = c.child(
            TextInput::new(&st.range)
                .label(t::impose_pages())
                .placeholder("1-3, 8")
                .width(Some(col_w))
                .invalid(bad)
                .on_edit(range_lens)
                .on_change(|s: &mut App, _tx: &mut Tx| refresh(s))
                .on_submit(|s: &mut App, _tx: &mut Tx| apply(s))
                .build(k)
                .key("impose-range"),
        );
    }
    if st.mode == Mode::Booklet && let Ok(plan) = plan {
        let padded = plan.pages.div_ceil(4) * 4;
        let blanks = padded.saturating_sub(plan.pages);
        c = c.child(
            text(t::impose_booklet_padding(blanks as u64, plan.sheets as u64, plan.pages as u64))
                .font(k.ty.small.features(chrome::TNUM))
                .color(k.c.text_muted)
                .wrap_anywhere()
                .w_full()
                .key("impose-padding"),
        );
    }
    c
}

fn preview_panel(s: &App, k: &Kit, st: &State) -> El {
    let frame = col()
        .key("impose-preview")
        .w(PREVIEW[0])
        .h(PREVIEW[1])
        .center()
        .fill(k.c.layer_02)
        .border(1.0, k.c.border_base);
    let frame = match &st.preview {
        Some((px, w, h)) => {
            let inner = [PREVIEW[0] - 4.0, PREVIEW[1] - 4.0];
            let scale = (inner[0] / w.max(1.0)).min(inner[1] / h.max(1.0));
            frame.child(
                el()
                    .key("impose-preview-page-frame")
                    .padding(1.0)
                    .fill(if k.dark { k.c.border_base } else { rune::Color::srgb_u8(0xB8, 0xB8, 0xB8) })
                    .child(
                        el()
                            .key("impose-preview-page")
                            .size((*w * scale).max(1.0), (*h * scale).max(1.0))
                            .pixels(px)
                            .fill(rune::Color::WHITE),
                    ),
            )
        }
        None => frame,
    };
    let total = st.total_sheets;
    let current = if total == 0 { 0 } else { st.preview_sheet.min(total - 1) + 1 };
    let prev = IconButton::new(&ic::CHEVRON_LEFT)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .help(t::impose_prev_sheet())
        .label(t::impose_prev_sheet())
        .disabled(current == 0 || current <= 1)
        .on_press(|s: &mut App| step_sheet(s, -1))
        .build(k)
        .key("impose-prev-sheet")
        .preserve_focus_on_press(true);
    let next = IconButton::new(&ic::CHEVRON_RIGHT)
        .variant(IconButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .help(t::impose_next_sheet())
        .label(t::impose_next_sheet())
        .disabled(current == 0 || current >= total)
        .on_press(|s: &mut App| step_sheet(s, 1))
        .build(k)
        .key("impose-next-sheet")
        .preserve_focus_on_press(true);
    let stepper = row()
        .key("impose-sheet-step")
        .w_full()
        .gap(6.0)
        .center_y()
        .justify_center()
        .child(prev)
        .child(
            text(t::impose_sheet_of(current as u64, total as u64))
                .font(k.ty.small.features(chrome::TNUM))
                .color(k.c.text_muted),
        )
        .child(next);
    let _ = s;
    col().w(PREVIEW[0]).gap(10.0).items_center().shrink().child(frame).child(stepper)
}

/// The Arrange on sheets dialog, while open.
pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    with_state(|st| {
        if !st.open {
            return;
        }
        let plan = plan_for(s, st);
        let summary = match &plan {
            Ok(p) => match p.mode {
                Mode::NUp => t::impose_foot_nup(
                    p.sheets as u64,
                    p.pages,
                    paper_label(st.sheet_idx),
                    if p.landscape { t::impose_orient_landscape() } else { t::impose_orient_portrait() },
                ),
                Mode::Booklet => t::impose_foot_booklet(p.sheets as u64, p.pages),
            },
            Err(_) => String::new(),
        };
        let controls = controls(s, k, st, &plan, layer);
        let preview = preview_panel(s, k, st);
        let content_w = chrome::dialog_body_w(s, 600.0, 16.0);
        let fixed_h = chrome::dialog_body_h(s, 190.0, 490.0);
        let mut inner = row().w_full().gap(20.0).items_start().flex_wrap().child(controls);
        inner = inner.child(if content_w >= PREVIEW[0] { preview } else { chrome::wide_form(preview, PREVIEW[0]) });
        let scroll = col()
            .key("impose-scroll")
            .w_full()
            .h(fixed_h)
            .scroll(ScrollSpec::default())
            .scroll_edge_fade(16.0)
            .child(inner);
        let body = col().w_full().px(16.0).child(scroll);
        let ok = match st.mode {
            Mode::NUp => t::impose_btn_nup(),
            Mode::Booklet => t::impose_btn_booklet(),
        };
        let foot = row()
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .center_y()
            .flex_wrap()
            .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("impose-cancel"))
            .child(Button::new(ok).variant(ButtonVariant::Submit).on_press(apply).build(k).key("impose-ok"));
        chrome::dialog("impose", t::impose_title(), None, k)
            .width(600.0)
            .on_close(close)
            .child(body)
            .child(text(summary).font(k.ty.small.features(chrome::TNUM)).color(k.c.text_muted).wrap_anywhere().w_full().px(16.0).py(8.0).key("impose-foot"))
            .actions(foot)
            .build(k, layer);
    });
}

/// The neutral hint pill after imposing, with its time left along the foot; hover pauses it.
pub fn pill(s: &App, k: &Kit) -> Option<El> {
    let (words, started) = with_state(|st| st.done.as_ref().map(|(w, at)| (w.clone(), *at)))?;
    let c = &k.c;
    let font = k.ty.small_medium.features(chrome::TNUM);
    let avail = if s.viewport[0] > 0.0 { (s.viewport[0] - 32.0).max(48.0) } else { f32::INFINITY };
    let width = (rune::text::measure(&words, &[], font, None).0.ceil() + 20.0).min(avail);
    let line = HINT.with(|h| {
        let mut h = h.borrow_mut();
        if h.as_ref().is_none_or(|(at, _)| *at != started) {
            *h = Some((started, Countdown::new(SHOWN, started)));
        }
        h.as_ref().expect("hint timer just set").1.line("impose-pill-time", width, 12.0, k)
    });
    let p = row()
        .key("impose-pill")
        .role("status")
        .min_h(24.0)
        .py(4.0)
        .px(10.0)
        .radius(12.0)
        .center()
        .shrink()
        .min_w(0.0)
        .fill(c.bg_base)
        .child(
            text(words)
                .font(font)
                .color(c.text_muted)
                .wrap_anywhere()
                .align(rune::Align::Center)
                .shrink()
                .min_w(0.0),
        )
        .child(line)
        .on_hover_change(move |_s: &mut App, over: bool, tx: &mut Tx| {
            HINT.with(|h| {
                let mut h = h.borrow_mut();
                if h.as_ref().is_none_or(|(at, _)| *at != started) {
                    *h = Some((started, Countdown::new(SHOWN, started)));
                }
                if let Some((_, timer)) = h.as_mut() {
                    timer.hover(over, tx);
                }
            });
        });
    Some(chrome::lifted(p, k).key("impose-pill-row").pin(Some(chrome::INSET), None, Some(chrome::INSET), Some(20.0)))
}

/// The last failure: an error pill with Close.
pub fn error_pill(_s: &App, k: &Kit) -> Option<El> {
    let title = with_state(|st| st.failed.clone())?;
    Some(chrome::error_pill(
        chrome::Failed {
            key: "impose-error-pill",
            title,
            about: None,
            fix: None,
            details: None,
            close: dismiss_failed,
        },
        k,
    ))
}
