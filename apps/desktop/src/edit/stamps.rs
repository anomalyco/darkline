//! Stamps (a watermark across the page, or a stamp at an edge) and page or Bates numbers, in a
//! rune-kit `Dialog` with a live preview of the page they'd change: the edit applied to a copy
//! of the document (cheap: the copy shares the file) and the page drawn small on a worker that
//! always takes the newest request, so dragging a slider or typing never waits for a render.
//! Applying is one `Op::Stamp`, undone like any edit.

use reader_i18n::{Msg, msg, t};
use crate::app::App;
use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::edit::{Anchor, EditDoc, Numbering, Op, StampFont, StampSpec, number_labels, stamp_labels};
use rune::{Color, El, Pixels, TextEdit, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Dialog, Field, Kit, SegmentedControl, Select, SelectAppearance, Slider, TextInput};
use std::sync::mpsc::{Receiver, channel};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Stamp,
    Number,
}

pub struct State {
    pub open: Option<Kind>,
    pub text: TextEdit,
    pub watermark: bool,
    /// 0..9, top-left to bottom-right.
    pub anchor: usize,
    pub size: f32,
    pub color: usize,
    pub opacity: f32,
    pub selected_only: bool,
    pub bates: bool,
    pub format: usize,
    /// The formats' menu is open (shown where their examples don't fit side by side).
    pub format_open: bool,
    pub start: TextEdit,
    pub prefix: TextEdit,
    pub digits: TextEdit,
    job: u64,
    jobs: Option<crate::background::Lane<Job>>,
    rx: Option<Receiver<(u64, Rendered)>>,
    pub preview: Option<(Pixels, f32, f32)>,
    pub error: Option<String>,
    /// OK was pressed with something missing: the note says what, in full ink.
    pub pressed: bool,
}

impl Default for State {
    fn default() -> Self {
        State {
            open: None,
            text: TextEdit::new("CONFIDENTIAL"),
            watermark: true,
            anchor: 2,
            size: 72.0,
            color: 5,
            opacity: 0.25,
            selected_only: false,
            bates: false,
            format: 0,
            format_open: false,
            start: TextEdit::new("1"),
            prefix: TextEdit::new(""),
            digits: TextEdit::new("6"),
            job: 0,
            jobs: None,
            rx: None,
            preview: None,
            error: None,
            pressed: false,
        }
    }
}

/// A preview's pixels (width, height, RGBA), or why it couldn't be drawn.
type Rendered = Result<(u32, u32, Vec<u8>), String>;

struct Job {
    job: u64,
    doc: EditDoc,
    base: Document,
    page: usize,
    items: Vec<(usize, String)>,
    spec: StampSpec,
    scale: f32,
}

const ANCHORS: [(Anchor, Msg); 9] = [
    (Anchor::TopLeft, msg::AT_TOP_LEFT),
    (Anchor::Top, msg::AT_TOP),
    (Anchor::TopRight, msg::AT_TOP_RIGHT),
    (Anchor::Left, msg::AT_LEFT),
    (Anchor::Center, msg::AT_CENTRE),
    (Anchor::Right, msg::AT_RIGHT),
    (Anchor::BottomLeft, msg::AT_BOTTOM_LEFT),
    (Anchor::Bottom, msg::AT_BOTTOM),
    (Anchor::BottomRight, msg::AT_BOTTOM_RIGHT),
];

/// The page number formats: each one's label, and its template, drawn on the pages in the
/// current language.
fn formats() -> [(String, String); 4] {
    [
        ("1".into(), "{n}".into()),
        (t::stamp_format_page(1), t::stamp_format_page("{n}")),
        (t::stamp_format_of(1, 9), t::stamp_format_of("{n}", "{pages}")),
        ("1 / 9".into(), "{n} / {pages}".into()),
    ]
}
/// The preview's box, in points.
const PREVIEW: [f32; 2] = [232.0, 300.0];

/// The format menu over the dialog is open (its Esc is the menu's).
pub fn format_open(s: &App) -> bool {
    s.edit.st.format_open
}

pub fn open(s: &mut App, kind: Kind, tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) || super::editor(s).is_none() {
        return;
    }
    // Two pages selected or more: the dialog starts on them (`page_commands::for_dialog`).
    let selected = super::page_commands::for_dialog(s).is_some();
    let st = &mut s.edit.st;
    if st.open != Some(kind) {
        // Each opens with its own defaults for what they share.
        match kind {
            Kind::Stamp => {
                (st.size, st.opacity) = if st.watermark { (72.0, 0.25) } else { (36.0, 0.6) };
                st.color = if st.watermark { 5 } else { 4 };
            }
            Kind::Number => {
                st.size = 10.0;
                st.anchor = if st.bates { 8 } else { 7 };
            }
        }
    }
    st.open = Some(kind);
    st.selected_only = selected;
    s.popup = None;
    let st = &mut s.edit.st;
    st.error = None;
    st.pressed = false;
    st.preview = None;
    // The words come selected in their field, so typing replaces them (the default
    // "CONFIDENTIAL", or the last ones used) rather than adding to them.
    if kind == Kind::Stamp {
        let n = st.text.text.len();
        st.text.set_selection(0, n);
        tx.focus_when_shown("stamp-text", false);
    }
    let (jobs, rx) = worker();
    st.jobs = Some(jobs);
    st.rx = Some(rx);
    refresh(s);
}

fn close(s: &mut App) {
    let st = &mut s.edit.st;
    st.open = None;
    // The worker ends with its channel.
    st.jobs = None;
    st.rx = None;
    st.preview = None;
}

/// The preview worker: renders the newest job, dropping the ones it hasn't started.
fn worker() -> (crate::background::Lane<Job>, Receiver<(u64, Rendered)>) {
    let (out, rx) = channel();
    let jobs = crate::background::Lane::latest("stamp-preview", move |job: Job| {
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
    if !job.items.is_empty() {
        d.apply(Op::Stamp { items: job.items, spec: job.spec }).map_err(|e| e.to_string())?;
    }
    let doc = d.overlay().and_then(|o| job.base.with_overlay(o)).map_err(|e| e.to_string())?;
    let b = doc.render(&RenderRequest::page(job.page, job.scale), &CancelToken::new()).map_err(|e| e.to_string())?;
    Ok((b.width, b.height, b.data))
}

/// The pages the edit goes on.
fn targets(s: &App) -> Vec<usize> {
    let Some(tab) = s.tab() else { return vec![] };
    if s.edit.st.selected_only
        && let Some(pages) = super::page_commands::for_dialog(s)
    {
        return pages;
    }
    (0..tab.view.layout.len()).collect()
}

fn rgb(c: Color) -> [f64; 3] {
    [c.r as f64, c.g as f64, c.b as f64]
}

fn spec(s: &App) -> StampSpec {
    let st = &s.edit.st;
    let (font, anchor, rotate, color, opacity) = match st.open {
        Some(Kind::Number) => (StampFont::Helvetica, ANCHORS[st.anchor].0, 0.0, [0.0; 3], 1.0),
        _ if st.watermark => (StampFont::HelveticaBold, Anchor::Center, 45.0, rgb(super::markup::color(st.color, false)), st.opacity as f64),
        _ => (StampFont::HelveticaBold, ANCHORS[st.anchor].0, 0.0, rgb(super::markup::color(st.color, false)), st.opacity as f64),
    };
    StampSpec { font, size: st.size as f64, color, opacity, rotate, anchor, margin: 28.0, offset: (0.0, 0.0), under: false, face: None, origin: None, invisible: false, letter_spacing: 0.0, ocg: None }
}

fn number(t: &TextEdit) -> Option<u64> {
    t.text.trim().parse().ok()
}

/// What goes on each target page, or why nothing can.
fn items(s: &App) -> Result<Vec<(usize, String)>, &'static str> {
    let st = &s.edit.st;
    let Some(tab) = s.tab() else { return Err("") };
    let pages = targets(s);
    let n = tab.view.layout.len();
    match st.open {
        Some(Kind::Number) => {
            let start = number(&st.start).ok_or(t::stamp_start_invalid())?;
            let bates = if st.bates {
                let digits = number(&st.digits).filter(|d| (1..=12).contains(d)).ok_or(t::stamp_digits_invalid())? as usize;
                Some((st.prefix.text.trim().to_string(), digits))
            } else {
                None
            };
            let format = if st.bates { "{n}".to_string() } else { formats()[st.format].1.clone() };
            Ok(number_labels(&Numbering { format, start, bates }, &pages, n))
        }
        _ => {
            let t = st.text.text.trim();
            if t.is_empty() {
                return Err(t::stamp_text_needed());
            }
            let file = tab.path.file_stem().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default();
            Ok(stamp_labels(t, &pages, n, &file))
        }
    }
}

/// Ask for a new preview of the page in view (or the first page the edit goes on).
fn refresh(s: &mut App) {
    let pages = targets(s);
    let (viewport, scale) = (s.viewport, s.scale);
    let Some(tab) = s.tab() else { return };
    let here = tab.view.current_page(viewport);
    let page = if pages.contains(&here) { here } else { pages.first().copied().unwrap_or(0) };
    let Some(size) = tab.view.layout.sizes.get(page).copied() else { return };
    let items: Vec<(usize, String)> = items(s).unwrap_or_default().into_iter().filter(|(p, _)| *p == page).collect();
    let spec = spec(s);
    let Some(ed) = super::editor(s) else { return };
    let (doc, base) = (ed.doc.clone(), ed.base.clone());
    let fit = (PREVIEW[0] / size.w).min(PREVIEW[1] / size.h);
    let st = &mut s.edit.st;
    st.job += 1;
    st.error = None;
    if let Some(jobs) = &st.jobs {
        jobs.send(Job { job: st.job, doc, base, page, items, spec, scale: fit * scale.max(1.0) });
    }
}

/// The preview worker's results. True when the dialog changed.
pub fn poll(s: &mut App) -> bool {
    let scale = s.scale.max(1.0);
    let st = &mut s.edit.st;
    let Some(rx) = &st.rx else { return false };
    let mut changed = false;
    while let Ok((job, r)) = rx.try_recv() {
        match r {
            Ok((w, h, data)) => {
                // An older one still beats an empty box; the newest replaces it.
                if job == st.job || st.preview.is_none() {
                    let px = Pixels::new();
                    px.set(w, h, data);
                    st.preview = Some((px, w as f32 / scale, h as f32 / scale));
                    changed = true;
                }
            }
            Err(e) if job == st.job => {
                st.error = Some(e);
                changed = true;
            }
            Err(_) => {}
        }
    }
    changed
}

fn apply(s: &mut App) {
    let Ok(items) = items(s) else {
        s.edit.st.pressed = true;
        return;
    };
    let spec = spec(s);
    close(s);
    super::apply(s, Op::Stamp { items, spec });
}

// ---- The dialog ----

/// Where on the page: a small sheet of paper with a spot for each of the nine places.
fn grid(s: &App, k: &Kit) -> El {
    let paper = crate::chrome::kit(false);
    let mut g = col().key("stamp-position").role("radiogroup").label(t::stamp_position()).size(64.0, 80.0).padding(6.0).justify_between().radius(4.0).fill(paper.c.bg_base).border(1.0, k.c.border_base);
    for r in 0..3 {
        let mut line = row().w_full().justify_between();
        for c in 0..3 {
            let i = r * 3 + c;
            let on = s.edit.st.anchor == i;
            let dot = el().size(10.0, 10.0).radius(5.0).fill(if on { k.c.border_focus } else { paper.c.border_base });
            line = line.child(
                el().key(format!("stamp-at-{i}"))
                    .role("radio")
                    .label(ANCHORS[i].1.text())
                    .help(ANCHORS[i].1.text())
                    .checked(on)
                    .size(16.0, 16.0)
                    .center()
                    .cursor(rune::Cursor::Pointer)
                    .child(dot)
                    .on_press(move |s: &mut App| {
                        s.edit.st.anchor = i;
                        refresh(s);
                    }),
            );
        }
        g = g.child(line);
    }
    g
}

fn swatches(s: &App, k: &Kit) -> El {
    row().gap(6.0).role("radiogroup").label(t::colour()).children((0..super::markup::COLORS.len()).map(|i| {
        let on = i == s.edit.st.color;
        let ring = if on { k.c.border_focus } else { Color { a: 0.0, ..k.c.border_focus } };
        let name = super::markup::COLORS[i].0.text();
        el().key(format!("stamp-color-{i}"))
            .role("radio")
            .label(name)
            .help(name)
            .checked(on)
            .padding(2.0)
            .radius(12.0)
            .border(2.0, ring)
            .child(super::markup::swatch(super::markup::color(i, false), 16.0, k))
            .on_press(move |s: &mut App| {
                s.edit.st.color = i;
                refresh(s);
            })
    }))
}

/// A labelled slider with its value shown beside the label; fractions step by 5%, the rest by 1.
fn slider(key: &str, label: &str, value: f32, range: std::ops::RangeInclusive<f32>, shown: String, set: fn(&mut App, f32), k: &Kit) -> El {
    let step = if *range.end() <= 1.0 { 0.05 } else { 1.0 };
    let head = row().w_full().justify_between().child(text(label.to_string()).font(k.ty.ui_medium).color(k.c.text_base)).child(text(shown.clone()).font(k.ty.ui).color(k.c.text_muted).dir(rune::Direction::Auto));
    let s = Slider::new(key, value)
        .range(range)
        .step(step)
        .label(label)
        .hide_label()
        .value_text(shown)
        .width(296.0)
        .on_change(move |s: &mut App, v, _done| {
            set(s, v);
            refresh(s);
        })
        .build(k);
    col().w_full().gap(6.0).child(head).child(s)
}

fn input(edit: &TextEdit, key: &str, label: &str, pick: fn(&mut App) -> &mut TextEdit, invalid: bool, k: &Kit) -> El {
    TextInput::new(edit).label(label).width(None).invalid(invalid).on_edit(pick).on_change(|s: &mut App, _tx: &mut Tx| refresh(s)).on_submit(|s: &mut App, _tx: &mut Tx| apply(s)).build(k).key(key.to_string())
}

fn controls(s: &App, k: &Kit, layer: &mut Vec<El>) -> El {
    let st = &s.edit.st;
    let mut c = col().w(296.0).gap(14.0);
    match st.open {
        Some(Kind::Number) => {
            let style = SegmentedControl::new(&[t::stamp_page_numbers(), t::stamp_bates()], Some(st.bates as usize)).width(Some(296.0)).label(t::stamp_style()).on_pick(|s: &mut App, i, _tx: &mut Tx| {
                s.edit.st.bates = i == 1;
                s.edit.st.anchor = if i == 1 { 8 } else { 7 };
                refresh(s);
            });
            c = c.child(style.build(k).key("number-style"));
            if st.bates {
                c = c.child(Field::new().label(t::stamp_prefix()).control(input(&st.prefix, "number-prefix", t::stamp_prefix(), |s| &mut s.edit.st.prefix, false, k)).build(k));
                c = c.child(
                    row()
                        .w_full()
                        .gap(12.0)
                        .child(col().grow(1.0).child(Field::new().label(t::stamp_start_at()).control(input(&st.start, "number-start", t::stamp_start_at(), |s| &mut s.edit.st.start, number(&st.start).is_none(), k)).build(k)))
                        .child(col().grow(1.0).child(Field::new().label(t::stamp_digits()).control(input(&st.digits, "number-digits", t::stamp_digits(), |s| &mut s.edit.st.digits, number(&st.digits).is_none_or(|d| !(1..=12).contains(&d)), k)).build(k))),
                );
            } else {
                let labels: Vec<String> = formats().into_iter().map(|f| f.0).collect();
                let format = SegmentedControl::new(&labels, Some(st.format)).width(Some(296.0)).label(t::stamp_format()).on_pick(|s: &mut App, i, _tx: &mut Tx| {
                    s.edit.st.format = i;
                    refresh(s);
                });
                // The formats by example, side by side where they read whole; a menu of them where
                // they don't (in Russian).
                let format = if format.labels_fit(k) {
                    format.build(k).key("number-format")
                } else {
                    Select::new("number-format", &labels)
                        .appearance(SelectAppearance::Field)
                        .width(296.0)
                        .label(t::stamp_format())
                        .current(labels.get(st.format).map(String::as_str))
                        .open(st.format_open)
                        .on_toggle(|s: &mut App| s.edit.st.format_open = !s.edit.st.format_open)
                        .on_close(|s: &mut App| s.edit.st.format_open = false)
                        .on_choose(|s: &mut App, v, _tx: &mut Tx| {
                            s.edit.st.format = formats().iter().position(|f| f.0 == v).unwrap_or(0);
                            s.edit.st.format_open = false;
                            refresh(s);
                        })
                        .build(k, layer)
                };
                c = c.child(Field::new().label(t::stamp_format()).control(format).build(k));
                c = c.child(Field::new().label(t::stamp_start_at()).control(input(&st.start, "number-start", t::stamp_start_at(), |s| &mut s.edit.st.start, number(&st.start).is_none(), k)).build(k));
            }
            c = c.child(Field::new().label(t::stamp_position()).control(grid(s, k)).build(k));
            c = c.child(slider("number-size", t::stamp_size(), st.size, 6.0..=24.0, format!("{:.0} pt", st.size), |s, v| s.edit.st.size = v, k));
        }
        _ => {
            let style = SegmentedControl::new(&[t::stamp_watermark(), t::stamp_stamp()], Some(!st.watermark as usize)).width(Some(296.0)).label(t::stamp_style()).on_pick(|s: &mut App, i, _tx: &mut Tx| {
                let st = &mut s.edit.st;
                if st.watermark != (i == 0) {
                    st.watermark = i == 0;
                    (st.size, st.opacity, st.color) = if st.watermark { (72.0, 0.25, 5) } else { (36.0, 0.6, 4) };
                }
                refresh(s);
            });
            c = c.child(style.build(k).key("stamp-style"));
            c = c.child(
                col()
                    .w_full()
                    .gap(6.0)
                    .child(Field::new().label(t::stamp_text()).control(input(&st.text, "stamp-text", t::stamp_text(), |s| &mut s.edit.st.text, st.text.text.trim().is_empty(), k)).build(k))
                    .child(text(t::stamp_text_help("{page}", "{pages}", "{file}")).font(k.ty.small).color(k.c.text_muted).wrap().w_full()),
            );
            if !st.watermark {
                c = c.child(Field::new().label(t::stamp_position()).control(grid(s, k)).build(k));
            }
            c = c.child(Field::new().label(t::colour()).control(swatches(s, k)).build(k));
            c = c.child(slider("stamp-size", t::stamp_size(), st.size, 12.0..=144.0, format!("{:.0} pt", st.size), |s, v| s.edit.st.size = v, k));
            c = c.child(slider("stamp-opacity", t::stamp_opacity(), st.opacity, 0.1..=1.0, t::zoom_percent(format_args!("{:.0}", st.opacity * 100.0)), |s, v| s.edit.st.opacity = v, k));
        }
    }
    // Which pages, when two or more are selected in the sidebar or the grid.
    if let Some(pages) = super::page_commands::for_dialog(s) {
        let n = pages.len();
        let selected = t::stamp_selected_pages(n as u64);
        let pick = SegmentedControl::new(&[t::stamp_all_pages().to_string(), selected], Some(st.selected_only as usize)).width(Some(296.0)).label(t::pages_field()).on_pick(|s: &mut App, i, _tx: &mut Tx| {
            s.edit.st.selected_only = i == 1;
            refresh(s);
        });
        c = c.child(Field::new().label(t::pages_field()).control(pick.build(k).key("stamp-pages")).build(k));
    }
    c
}

fn preview(s: &App, k: &Kit) -> El {
    let frame = col().key("stamp-preview").w(PREVIEW[0]).h(PREVIEW[1]).center();
    match &s.edit.st.preview {
        // On paper in both modes, the page's own edge.
        Some((px, w, h)) => frame.child(el().key("stamp-preview-page").size(*w, *h).pixels(px).border(1.0, k.c.border_base).label(t::stamp_preview())),
        None => frame.child(text(t::stamp_preview()).font(k.ty.small).color(k.c.text_muted)),
    }
}

pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let Some(kind) = s.edit.st.open else { return };
    let (title, desc, ok) = match kind {
        Kind::Number => (t::number_pages_title(), t::number_pages_about(), t::number_pages_title()),
        Kind::Stamp => (t::stamp_title(), t::stamp_about(), t::stamp_add()),
    };
    let n = targets(s).len();
    let why = items(s).err();
    let mut foot = row().w_full().padding(16.0).gap(8.0).center_y();
    // What's missing reads in full ink once OK was pressed without it.
    let pressed = why.is_some() && s.edit.st.pressed;
    // An error said under what failed, until it's fixed (DESIGN.md: errors).
    let note = match (&s.edit.st.error, why) {
        (Some(e), _) => crate::chrome::inline_error("stamp-note", e.clone(), k),
        (None, Some(w)) => text(w.to_string()).font(k.ty.small).color(if pressed { k.c.text_base } else { k.c.text_muted }).wrap().key("stamp-note"),
        (None, None) => text(t::stamp_on_pages(n as u64)).font(k.ty.small).color(k.c.text_muted).wrap().key("stamp-note"),
    };
    foot = foot
        .child(note.grow(1.0).min_w(0.0))
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("stamp-cancel"))
        .child(Button::new(ok).variant(ButtonVariant::Submit).on_press(apply).build(k).key("stamp-ok"));
    let body = row().w_full().px(16.0).gap(20.0).items_start().child(controls(s, k, layer)).child(preview(s, k));
    Dialog::new("stamps", title).close_button(false).description(desc).width(600.0).fit().open(true).on_close(close).child(body).child(foot).build(k, layer);
}
