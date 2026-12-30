//! Remove watermarks: finds watermark and stamp annotations, marked watermarks, watermark
//! layers and repeated faint artwork on a worker, lists what it found with a live preview of
//! the first page of the selected item (with the checked ones taken out), and removes the
//! checked ones as one undoable edit.

use crate::app::App;
use crate::chrome::{self, Countdown};
use reader_i18n::t;
use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::edit::watermarks::{WatermarkItem, WatermarkKind, scan_watermarks};
use reader_ops::edit::{EditDoc, Op};
use rune::time::Instant;
use rune::{El, Pixels, ScrollSpec, Tx, col, el, row, text};
use rune_kit::{Button, ButtonVariant, Checkbox, ControlSize, Kit, Progress};
use std::cell::RefCell;
use std::collections::BTreeSet;
use std::sync::mpsc::{Receiver, TryRecvError, channel};
use std::time::Duration;

/// How long the done hint pill stays, unless the pointer rests on it.
const DONE_LIFE: Duration = Duration::from_secs(4);
/// The preview's box, in points.
const PREVIEW: [f32; 2] = [232.0, 300.0];
/// The list's column width, beside the preview and the dialog's inset and gap.
const LIST_W: f32 = 312.0;

thread_local! {
    /// The running countdown of the done hint. Kept outside `State` so its `Tween` survives
    /// frames and hover can pause it.
    static HINT: RefCell<Option<(Instant, Countdown)>> = const { RefCell::new(None) };
}

#[derive(Default)]
pub struct State {
    pub open: bool,
    scanning: bool,
    items: Vec<WatermarkItem>,
    checked: Vec<bool>,
    selected: usize,
    scan_rx: Option<Receiver<Result<Vec<WatermarkItem>, String>>>,
    preview_lane: Option<crate::background::Lane<PreviewJob>>,
    preview_rx: Option<Receiver<(u64, Rendered)>>,
    preview: Option<(Pixels, f32, f32)>,
    error: Option<String>,
    pressed: bool,
    done: Option<(String, Instant)>,
    failed: Option<String>,
    job: u64,
}

/// A preview's pixels (width, height, RGBA), or why it couldn't be drawn.
type Rendered = Result<(u32, u32, Vec<u8>), String>;

struct PreviewJob {
    job: u64,
    doc: EditDoc,
    base: Document,
    page: usize,
    ids: Vec<String>,
    scale: f32,
}

/// Open the dialog for the active document and look for watermarks on a worker.
pub fn open(s: &mut App, _tx: &mut Tx) {
    if s.tab().is_none_or(|t| t.doc.is_none()) {
        return;
    }
    let Some(ed) = super::editor(s) else { return };
    let doc = ed.doc.clone();
    let cancel = CancelToken::new();
    let (scan_tx, scan_rx) = channel();
    let _ = crate::background::spawn("watermark-scan", move || {
        let res = scan_watermarks(&doc, &cancel).map_err(|e| e.to_string());
        let _ = scan_tx.send(res);
        crate::boot::wake();
    });
    close(s);
    s.popup = None;
    let (preview_lane, preview_rx) = worker();
    let st = &mut s.edit.wm;
    st.open = true;
    st.scanning = true;
    st.items.clear();
    st.checked.clear();
    st.selected = 0;
    st.scan_rx = Some(scan_rx);
    st.preview_lane = Some(preview_lane);
    st.preview_rx = Some(preview_rx);
    st.preview = None;
    st.error = None;
    st.pressed = false;
    st.job = 0;
}

/// Close the dialog; the scan and preview workers end with their channels.
pub fn close(s: &mut App) {
    let st = &mut s.edit.wm;
    st.open = false;
    st.scanning = false;
    st.items.clear();
    st.checked.clear();
    st.selected = 0;
    st.scan_rx = None;
    st.preview_lane = None;
    st.preview_rx = None;
    st.preview = None;
    st.error = None;
    st.pressed = false;
}

/// The preview worker: renders the newest job, dropping the ones it hasn't started.
fn worker() -> (crate::background::Lane<PreviewJob>, Receiver<(u64, Rendered)>) {
    let (out, rx) = channel();
    let lane = crate::background::Lane::latest("watermark-preview", move |job: PreviewJob| {
        reader_core::memtag::set(reader_core::memtag::Tag::Edit);
        let id = job.job;
        if out.send((id, render(job))).is_err() {
            return false;
        }
        crate::boot::wake();
        true
    })
    .expect("spawn preview");
    (lane, rx)
}

fn render(job: PreviewJob) -> Rendered {
    let mut d = job.doc;
    if !job.ids.is_empty() {
        d.apply(Op::RemoveWatermarks { ids: job.ids }).map_err(|e| e.to_string())?;
    }
    let doc = d.overlay().and_then(|o| job.base.with_overlay(o)).map_err(|e| e.to_string())?;
    let b = doc.render(&RenderRequest::page(job.page, job.scale), &CancelToken::new()).map_err(|e| e.to_string())?;
    Ok((b.width, b.height, b.data))
}

/// Ask for a new preview: the first page of the selected item, with the checked ones removed.
fn refresh(s: &mut App) {
    let page = {
        let st = &s.edit.wm;
        let Some(item) = st.items.get(st.selected) else { return };
        let Some(&p) = item.pages.first() else { return };
        p.saturating_sub(1)
    };
    let ids: Vec<String> = {
        let st = &s.edit.wm;
        st.items
            .iter()
            .zip(&st.checked)
            .filter(|(_, c)| **c)
            .map(|(it, _)| it.id.clone())
            .collect()
    };
    let Some(size) = s.tab().and_then(|t| t.view.layout.sizes.get(page).copied()) else { return };
    let scale = s.scale;
    let Some(ed) = super::editor(s) else { return };
    let (doc, base) = (ed.doc.clone(), ed.base.clone());
    let fit = (PREVIEW[0] / size.w).min(PREVIEW[1] / size.h);
    let st = &mut s.edit.wm;
    st.job += 1;
    st.error = None;
    if let Some(lane) = &st.preview_lane {
        lane.send(PreviewJob { job: st.job, doc, base, page, ids, scale: fit * scale.max(1.0) });
    }
}

/// The scan and preview results, and the done hint's expiry. True when the view changed.
pub fn poll(s: &mut App) -> bool {
    let mut changed = false;
    let mut refresh_preview = false;

    let scan_result = s.edit.wm.scan_rx.as_ref().map(|rx| rx.try_recv());
    match scan_result {
        Some(Ok(Ok(items))) => {
            let st = &mut s.edit.wm;
            st.scanning = false;
            st.scan_rx = None;
            st.items = items;
            st.checked = st.items.iter().map(|it| it.default_checked).collect();
            st.selected = 0;
            st.preview = None;
            refresh_preview = !st.items.is_empty();
            changed = true;
        }
        Some(Ok(Err(_))) | Some(Err(TryRecvError::Disconnected)) => {
            let st = &mut s.edit.wm;
            st.scanning = false;
            st.scan_rx = None;
            st.items.clear();
            st.checked.clear();
            st.selected = 0;
            st.error = Some(t::wm_scan_failed().to_string());
            changed = true;
        }
        _ => {}
    }
    if refresh_preview && s.edit.wm.open {
        refresh(s);
    }

    let scale = s.scale.max(1.0);
    let mut results = Vec::new();
    if let Some(rx) = s.edit.wm.preview_rx.as_ref() {
        while let Ok(r) = rx.try_recv() {
            results.push(r);
        }
    }
    for (job, r) in results {
        let st = &mut s.edit.wm;
        match r {
            Ok((w, h, data)) => {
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

    // Done hint expiry.
    if let Some(started) = s.edit.wm.done.as_ref().map(|(_, at)| *at) {
        let now = Instant::now();
        let expired = HINT.with(|h| {
            let mut h = h.borrow_mut();
            if h.as_ref().is_none_or(|(at, _)| *at != started) {
                *h = Some((started, Countdown::new(DONE_LIFE, started)));
            }
            h.as_ref().and_then(|(_, c)| c.until).is_some_and(|until| now >= until)
        });
        if expired {
            s.edit.wm.done = None;
            HINT.with(|h| *h.borrow_mut() = None);
            changed = true;
        }
    } else {
        HINT.with(|h| *h.borrow_mut() = None);
    }

    changed
}

fn kind_label(kind: WatermarkKind) -> &'static str {
    match kind {
        WatermarkKind::Annotation => t::wm_kind_annotation(),
        WatermarkKind::MarkedContent => t::wm_kind_marked(),
        WatermarkKind::Layer => t::wm_kind_layer(),
        WatermarkKind::StampAnnotation => t::wm_kind_stamp(),
        WatermarkKind::RepeatedArtwork => t::wm_kind_artwork(),
    }
}

fn pages_label(pages: &[usize]) -> String {
    match pages {
        [] => String::new(),
        [one] => t::page_n(*one as u64),
        _ => {
            let first = pages[0];
            let last = *pages.last().unwrap_or(&first);
            if last >= first && last - first + 1 == pages.len() {
                format!("{} {}–{}", t::pages(), first, last)
            } else {
                let shown: Vec<String> = pages.iter().take(4).map(|p| p.to_string()).collect();
                if pages.len() > 4 {
                    format!("{} {}…", t::pages(), shown.join(", "))
                } else {
                    format!("{} {}", t::pages(), shown.join(", "))
                }
            }
        }
    }
}

fn checked_pages(s: &App) -> usize {
    let st = &s.edit.wm;
    let mut pages = BTreeSet::new();
    for (item, on) in st.items.iter().zip(&st.checked) {
        if *on {
            pages.extend(item.pages.iter().copied());
        }
    }
    pages.len()
}

pub fn apply(s: &mut App) {
    let (ids, count) = {
        let st = &s.edit.wm;
        let ids: Vec<String> = st
            .items
            .iter()
            .zip(&st.checked)
            .filter(|(_, c)| **c)
            .map(|(it, _)| it.id.clone())
            .collect();
        let count = ids.len();
        (ids, count)
    };
    if ids.is_empty() {
        s.edit.wm.pressed = true;
        return;
    }
    close(s);
    if super::apply(s, Op::RemoveWatermarks { ids }).is_some() {
        s.edit.wm.done = Some((t::wm_done(count as u64), Instant::now()));
        s.edit.wm.failed = None;
    } else {
        s.edit.wm.failed = Some(t::wm_failed().to_string());
    }
}

fn undo_removal(s: &mut App) {
    s.edit.wm.done = None;
    HINT.with(|h| *h.borrow_mut() = None);
    super::undo(s);
}

fn dismiss_failed(s: &mut App) {
    s.edit.wm.failed = None;
}

/// The neutral hint pill after removing watermarks, with Undo and its time left along the foot.
/// Hover pauses it.
pub fn pill(s: &App, k: &Kit) -> Option<El> {
    let (words, started) = s.edit.wm.done.as_ref()?;
    let words = words.clone();
    let started = *started;
    let c = &k.c;
    let avail = if s.viewport[0] > 0.0 { (s.viewport[0] - 32.0).max(48.0) } else { 320.0 };
    let pill_w = 320.0_f32.min(avail);
    let line = HINT.with(|h| {
        let mut h = h.borrow_mut();
        if h.as_ref().is_none_or(|(at, _)| *at != started) {
            *h = Some((started, Countdown::new(DONE_LIFE, started)));
        }
        h.as_ref().expect("hint timer just set").1.line("wm-done-time", pill_w, 14.0, k)
    });
    let undo = Button::new(t::undo())
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Small)
        .on_press(undo_removal)
        .build(chrome::capsule_kit(k.dark))
        .key("wm-undo");
    let p = row()
        .key("wm-pill")
        .role("status")
        .w(pill_w)
        .min_h(28.0)
        .pl(12.0)
        .pr(4.0)
        .gap(6.0)
        .radius(14.0)
        .clip_rounded(14.0)
        .center_y()
        .shrink()
        .fill(c.bg_base)
        .child(
            text(words)
                .font(k.ty.small_medium.features(chrome::TNUM))
                .color(c.text_muted)
                .wrap_anywhere()
                .shrink()
                .min_w(0.0)
                .py(5.0),
        )
        .child(undo)
        .child(line)
        .on_hover_change(move |_s: &mut App, over: bool, tx: &mut Tx| {
            HINT.with(|h| {
                let mut h = h.borrow_mut();
                if h.as_ref().is_none_or(|(at, _)| *at != started) {
                    *h = Some((started, Countdown::new(DONE_LIFE, started)));
                }
                if let Some((_, timer)) = h.as_mut() {
                    timer.hover(over, tx);
                }
            });
        });
    Some(row().w_full().px(16.0).justify_center().child(k.elevate(p, &k.elevation.floating)))
}

/// The last removal failure: an error pill with Close.
pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    let title = s.edit.wm.failed.clone()?;
    Some(chrome::error_pill(
        chrome::Failed { key: "wm-error", title, about: None, fix: None, details: None, close: dismiss_failed },
        k,
    ))
}

// ---- The dialog ----

fn row_el(s: &App, i: usize, item: &WatermarkItem, k: &Kit) -> El {
    let st = &s.edit.wm;
    let selected = st.selected == i;
    let checked = st.checked.get(i).copied().unwrap_or(false);
    let c = &k.c;
    let label = format!("“{}”", item.label);
    let kind = kind_label(item.kind);
    let pages = pages_label(&item.pages);
    let places = t::wm_places(item.occurrences as u64);
    let sub = if pages.is_empty() { format!("{kind} · {places}") } else { format!("{kind} · {pages} · {places}") };
    let tick = Checkbox::new(checked)
        .label(item.label.clone())
        .hide_label()
        .on_toggle(move |s: &mut App| {
            {
                let st = &mut s.edit.wm;
                if let Some(c) = st.checked.get_mut(i) {
                    *c = !*c;
                }
                st.selected = i;
                st.pressed = false;
            }
            refresh(s);
        })
        .build(k)
        .key(format!("wm-check-{i}"));
    let words = col()
        .gap(2.0)
        .grow(1.0)
        .shrink()
        .min_w(0.0)
        .child(text(label).font(k.ty.ui_medium).color(c.text_base).truncate())
        .child(text(sub).font(k.ty.small.features(chrome::TNUM)).color(c.text_muted).truncate());
    let r = row()
        .key(format!("wm-row-{i}"))
        .role("option")
        .label(item.label.clone())
        .checked(selected)
        .w_full()
        .h(48.0)
        .px(8.0)
        .gap(8.0)
        .center_y()
        .radius(k.radius.md)
        .focusable(true)
        .focus_selected(selected)
        .child(tick)
        .child(words);
    let r = if selected { r.fill(c.pressed) } else { r };
    k.interactive(r.hover_group())
        .on_press(move |s: &mut App| {
            if s.edit.wm.selected != i {
                s.edit.wm.selected = i;
                refresh(s);
            }
        })
        .on_focus_change(move |s: &mut App, on: bool, _tx: &mut Tx| {
            if on && s.edit.wm.selected != i {
                s.edit.wm.selected = i;
                refresh(s);
            }
        })
}

fn preview(s: &App, k: &Kit) -> El {
    let paper = crate::chrome::kit(false);
    let frame = col()
        .key("wm-preview")
        .w(PREVIEW[0])
        .h(PREVIEW[1])
        .center()
        .radius(k.radius.md)
        .fill(paper.c.bg_base)
        .border(1.0, k.c.border_base);
    match &s.edit.wm.preview {
        Some((px, w, h)) => frame.child(el().key("wm-preview-page").size(*w, *h).pixels(px).label(t::stamp_preview())),
        None => frame.child(text(t::stamp_preview()).font(k.ty.small).color(k.c.text_muted)),
    }
}

pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let st = &s.edit.wm;
    if !st.open {
        return;
    }
    let pages = s.tab().and_then(|t| t.doc.as_ref()).map_or(0, |d| d.page_count());
    let body_h = chrome::dialog_body_h(s, 216.0, 360.0).max(180.0);
    let dialog = chrome::dialog("watermarks", t::wm_title(), None, k).width(600.0).on_close(close);

    if st.scanning {
        let total = pages.max(1);
        let body = col()
            .key("wm-body")
            .w_full()
            .min_h(body_h)
            .px(16.0)
            .center()
            .gap(12.0)
            .child(text(t::wm_scanning("…", total)).font(k.ty.ui).color(k.c.text_muted).wrap_anywhere().align(rune::Align::Center))
            .child(row().w_full().max_w(240.0).child(Progress::new(None).build(k).key("wm-progress")));
        dialog.child(body).finish().build(k, layer);
        return;
    }

    if st.items.is_empty() {
        let mut body = col().key("wm-body").w_full().min_h(body_h).px(16.0).center().gap(12.0);
        if let Some(e) = &st.error {
            body = body.child(chrome::inline_error("wm-error", e.clone(), k).w_full());
        } else {
            body = body
                .child(text(t::wm_empty_title()).font(k.ty.ui_medium).color(k.c.text_base).wrap_anywhere().align(rune::Align::Center))
                .child(text(t::wm_empty_about(pages as u64)).font(k.ty.ui).color(k.c.text_muted).wrap_anywhere().align(rune::Align::Center))
                .child(
                    Button::new(t::wm_empty_add())
                        .variant(ButtonVariant::Outline)
                        .on_press(|s: &mut App, tx: &mut Tx| {
                            close(s);
                            super::stamps::open(s, super::stamps::Kind::Stamp, tx);
                        })
                        .build(k)
                        .key("wm-add")
                        .on_mount(|_: &mut App, tx: &mut Tx| chrome::reveal_dialog_control(tx, "wm-add")),
                );
        }
        let foot = row()
            .w_full()
            .padding(16.0)
            .gap(8.0)
            .justify_end()
            .child(Button::new(t::close()).variant(ButtonVariant::Submit).on_press(close).build(k).key("wm-close"));
        dialog.child(body).actions(foot).build(k, layer);
        return;
    }

    let total = st.items.len();
    let checked_count = st.checked.iter().filter(|c| **c).count();
    let all = total > 0 && checked_count == total;
    let any = checked_count > 0;
    let select_all = Checkbox::new(all)
        .indeterminate(!all && any)
        .label(t::wm_select_all())
        .on_toggle(|s: &mut App| {
            {
                let st = &mut s.edit.wm;
                let all = !st.checked.is_empty() && st.checked.iter().all(|c| *c);
                let target = !all;
                st.checked.fill(target);
                st.pressed = false;
            }
            refresh(s);
        })
        .build(k)
        .key("wm-all");
    let head = row()
        .key("wm-list-head")
        .w_full()
        .gap(8.0)
        .center_y()
        .justify_between()
        .flex_wrap()
        .child(select_all)
        .child(
            text(t::wm_selected_count(checked_count as u64, total as u64))
                .font(k.ty.small.features(chrome::TNUM))
                .color(k.c.text_muted),
        );
    let mut list = col()
        .key("wm-list")
        .role("listbox")
        .label(t::wm_title())
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .gap(2.0)
        .scroll(ScrollSpec::default())
        .scroll_edge_fade(16.0);
    for (i, item) in st.items.iter().enumerate() {
        list = list.child(row_el(s, i, item, k));
    }
    let content_w = chrome::dialog_body_w(s, 600.0, 16.0);
    let wide = content_w >= LIST_W + 24.0 + PREVIEW[0];
    let left = col().key("wm-left").w(if wide { LIST_W } else { content_w }).h(body_h).gap(8.0).child(head).child(list);
    let mut body = row().key("wm-body").w_full().px(16.0).gap(24.0).items_start().flex_wrap().child(left);
    let page = preview(s, k);
    body = body.child(if content_w >= PREVIEW[0] { page } else { chrome::wide_form(page, PREVIEW[0]) });

    let affected = checked_pages(s);
    let note = match &st.error {
        Some(e) => chrome::inline_error("wm-note", e.clone(), k),
        None if checked_count == 0 && st.pressed => text(t::wm_foot_none().to_string()).font(k.ty.small).color(k.c.text_base).wrap_anywhere().key("wm-note"),
        None => text(t::wm_foot(checked_count as u64, affected as u64)).font(k.ty.small).color(k.c.text_muted).wrap_anywhere().key("wm-note"),
    };
    let foot = row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .center_y()
        .flex_wrap()
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(close).build(k).key("wm-cancel"))
        .child(Button::new(t::wm_btn(checked_count as u64)).variant(ButtonVariant::Submit).on_press(apply).build(k).key("wm-ok"));
    dialog.child(body).child(note.w_full().px(16.0).py(8.0)).actions(foot).build(k, layer);
}
