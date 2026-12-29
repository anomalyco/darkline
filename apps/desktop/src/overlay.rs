//! Visual overlay of two revisions: the active tab's document as old (red) and a chosen PDF as
//! new (blue), composited in place with adjustable opacity, offset, two-point alignment and PDF
//! export.

use crate::app::App;
use reader_core::compare::overlay::{OverlayMode, OverlayOptions, align_offset_from_points, composite_overlay};
use reader_core::measure::ltr_isolate;
use reader_core::{Bitmap, CancelToken, Document, PageTheme, RenderRequest, Size};
use reader_i18n::t;
use reader_ops::edit::overlay::export_overlay_pdf;
use rune::time::Instant;
use rune::{Color, Cursor, Drag, El, FileDialogOptions, Phase, Pixels, PointerButton, Tx, WheelEvent, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit, Placement, Popover, ScrollBar, SegmentedControl, Slider};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// How long the export confirmation stays up.
const HINT_SHOWN: Duration = Duration::from_secs(4);
/// A wheel's zoom per point it scrolls.
const WHEEL_ZOOM: f32 = 0.0025;
/// Steps of the quantized zoom in the render key (0.001).
const ZOOM_STEPS: f32 = 1000.0;
/// Export rasterisation scale, in dots per inch.
const EXPORT_DPI: f32 = 300.0;

/// The two clicks of a two-point alignment: the reference point on the old drawing first, then
/// the matching point on the new one.
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum AlignStep {
    First,
    Second([f64; 2]),
}

#[derive(Clone, PartialEq)]
struct RenderKey {
    old_id: u64,
    new_doc_id: u64,
    new_name: String,
    page: usize,
    scale_q: u32,
    zoom_q: i32,
    mode: OverlayMode,
    oa_q: i32,
    ob_q: i32,
    dx_q: i32,
    dy_q: i32,
    dark: bool,
}

struct Rendered {
    key: RenderKey,
    px: Pixels,
    /// Page size in points (composited page dimensions divided by the render scale).
    page_w: f32,
    page_h: f32,
}

struct RenderOutput {
    width: u32,
    height: u32,
    data: Vec<u8>,
    page_w: f32,
    page_h: f32,
}

struct RenderMsg {
    key: RenderKey,
    result: Result<RenderOutput, String>,
}

struct Pending {
    key: RenderKey,
    rx: Receiver<RenderMsg>,
    cancel: CancelToken,
}

enum ExportRun {
    Generate {
        rx: Receiver<Result<Vec<u8>, String>>,
        target: crate::files::Target,
    },
    Write,
}

/// Interactive overlay preview budget: fits typical GPU texture limits and avoids WASM OOM at 16x zoom.
const MAX_PREVIEW_SIDE: f32 = 4096.0;
const MAX_PREVIEW_PX: f32 = 16_777_216.0;

pub struct State {
    pub active: bool,
    pub new_doc: Option<Document>,
    pub new_path: Option<PathBuf>,
    pub new_name: String,
    pub opts: OverlayOptions,
    pub adjust_open: bool,
    pub align_step: Option<AlignStep>,
    align_saved: Option<(f32, f32, OverlayMode)>,
    pub page: usize,
    pub zoom: f32,
    rendered: Option<Rendered>,
    pending: Option<Pending>,
    failed: Option<RenderKey>,
    export: Option<ExportRun>,
    pub hint: Option<(String, Instant)>,
    pub error: Option<String>,
    render_error: bool,
}

impl Default for State {
    fn default() -> Self {
        Self {
            active: false,
            new_doc: None,
            new_path: None,
            new_name: String::new(),
            opts: OverlayOptions {
                mode: OverlayMode::Both,
                opacity_a: 1.0,
                opacity_b: 1.0,
                offset_x_pt: 0.0,
                offset_y_pt: 0.0,
                dark: false,
            },
            adjust_open: false,
            align_step: None,
            align_saved: None,
            page: 0,
            zoom: 1.0,
            rendered: None,
            pending: None,
            failed: None,
            export: None,
            hint: None,
            error: None,
            render_error: false,
        }
    }
}

fn old_name(s: &App) -> String {
    s.tab()
        .map(|tab| {
            if !tab.title.is_empty() {
                tab.title.clone()
            } else {
                tab.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
            }
        })
        .unwrap_or_default()
}

pub fn page_count(s: &App) -> usize {
    let old = s.tab().and_then(|t| t.doc.as_ref()).map_or(0, |d| d.page_count());
    let new = s.overlay.new_doc.as_ref().map_or(0, |d| d.page_count());
    old.max(new).max(1)
}

pub fn busy(s: &App) -> bool {
    s.overlay.active
        && (s.overlay.pending.is_some()
            || (s.overlay.rendered.is_none() && s.overlay.failed.is_none() && s.overlay.new_doc.is_some()))
}

pub fn zoom_step(s: &mut App, up: bool) {
    if !active(s) {
        return;
    }
    let next = if up { s.overlay.zoom * 1.25 } else { s.overlay.zoom * 0.8 };
    if next.is_finite() {
        s.overlay.zoom = next.clamp(0.1, 16.0);
        s.overlay.hint = None;
    }
}

pub fn set_zoom(s: &mut App, zoom: f32) {
    if active(s) && zoom.is_finite() && zoom > 0.0 {
        s.overlay.zoom = zoom.clamp(0.1, 16.0);
        s.overlay.hint = None;
    }
}

pub fn fit(s: &mut App, fit_width: bool) {
    if !active(s) || s.canvas[0] <= 48.0 || s.canvas[1] <= 96.0 {
        return;
    }
    let (pw, ph) = page_points(s, s.overlay.page);
    if pw <= 0.0 || ph <= 0.0 {
        return;
    }
    let zw = (s.canvas[0] - 48.0) / pw;
    let z = if fit_width { zw } else { zw.min((s.canvas[1] - 96.0) / ph) };
    set_zoom(s, z);
}

fn page_points(s: &App, page: usize) -> (f32, f32) {
    let old = s.tab().and_then(|t| t.doc.as_ref()).filter(|d| page < d.page_count()).and_then(|d| d.page_size(page).ok());
    let new = s.overlay.new_doc.as_ref().filter(|d| page < d.page_count()).and_then(|d| d.page_size(page).ok());
    let w = old.iter().chain(new.iter()).map(|sz| sz.w).fold(0.0_f32, f32::max).max(1.0);
    let h = old.iter().chain(new.iter()).map(|sz| sz.h).fold(0.0_f32, f32::max).max(1.0);
    (w, h)
}

fn tint_dot(color: Color) -> El {
    el().size(8.0, 8.0).radius(4.0).fill(color).a11y_hidden()
}

fn red_for(dark: bool) -> Color {
    if dark { Color::srgb_u8(0xE5, 0x48, 0x4D) } else { Color::srgb_u8(0xD9, 0x38, 0x3A) }
}

fn blue_for(dark: bool) -> Color {
    if dark { Color::srgb_u8(0x3B, 0x9E, 0xFF) } else { Color::srgb_u8(0x1D, 0x6F, 0xD6) }
}

pub fn active(s: &App) -> bool {
    s.overlay.active
}

pub fn popover_open(s: &App) -> bool {
    active(s) && s.overlay.adjust_open
}

pub fn open_picker(_s: &mut App, tx: &mut Tx) {
    let options = FileDialogOptions { title: t::overlay_pick_title().into(), ..Default::default() }.filter("PDF", &["pdf"]);
    crate::files::ask_open(tx, options, |s: &mut App, paths: Vec<PathBuf>, _tx: &mut Tx| {
        let mut iter = paths.into_iter();
        let Some(path) = iter.next() else { return };
        for extra in iter {
            crate::files::release(&extra);
        }
        open_with_path(s, path);
    });
}

pub fn open_with_path(s: &mut App, path: PathBuf) {
    match crate::files::open_document(&path, None) {
        Ok(doc) => {
            let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.to_string_lossy().into_owned());
            activate(s, doc, Some(path), name);
        }
        Err(e) => {
            if s.overlay.new_path.as_deref() != Some(path.as_path()) {
                crate::files::release(&path);
            }
            tracing::debug!("overlay: can't open {}: {}", path.display(), e);
            s.overlay.error = Some(t::overlay_open_failed().into());
            s.overlay.render_error = false;
            s.overlay.hint = None;
        }
    }
}

fn activate(s: &mut App, doc: Document, path: Option<PathBuf>, name: String) {
    if let Some(prev) = s.overlay.pending.take() {
        prev.cancel.cancel();
    }
    if let Some(prev_path) = s.overlay.new_path.take()
        && path.as_deref() != Some(prev_path.as_path())
    {
        crate::files::release(&prev_path);
    }
    s.overlay.active = true;
    s.overlay.new_doc = Some(doc);
    s.overlay.new_path = path;
    s.overlay.new_name = name;
    s.overlay.opts = OverlayOptions {
        mode: OverlayMode::Both,
        opacity_a: 1.0,
        opacity_b: 1.0,
        offset_x_pt: 0.0,
        offset_y_pt: 0.0,
        dark: s.dark_pages(),
    };
    s.overlay.adjust_open = false;
    s.overlay.align_step = None;
    s.overlay.align_saved = None;
    s.overlay.rendered = None;
    s.overlay.failed = None;
    s.overlay.hint = None;
    s.overlay.error = None;
    s.overlay.render_error = false;
    let count = page_count(s);
    let page = s.tab().map(|tab| tab.view.current.unwrap_or(tab.view.vis.current)).unwrap_or(0).min(count - 1);
    s.overlay.page = page;
    if let Some(tab) = s.tab_mut() {
        let clamped = page.min(tab.view.layout.len().saturating_sub(1));
        tab.view.current = Some(clamped);
        tab.view.vis.current = clamped;
    }
    s.overlay.zoom = if s.canvas[0] > 100.0 && s.canvas[1] > 100.0 {
        let (pw, ph) = page_points(s, page);
        ((s.canvas[0] - 48.0) / pw).min((s.canvas[1] - 96.0) / ph).clamp(0.25, 2.0)
    } else {
        1.0
    };
}

pub fn close(s: &mut App) {
    if let Some(prev) = s.overlay.pending.take() {
        prev.cancel.cancel();
    }
    if let Some(path) = s.overlay.new_path.take() {
        crate::files::release(&path);
    }
    // Keep an in-flight export and any status/error pill so closing the overlay never drops a
    // finished export notice or write failure.
    let export = s.overlay.export.take();
    let hint = s.overlay.hint.take();
    let error = if s.overlay.render_error { None } else { s.overlay.error.take() };
    s.overlay = State { export, hint, error, ..State::default() };
}

pub fn toggle_from_compare(s: &mut App) {
    if active(s) {
        close(s);
        return;
    }
    let Some(c) = s.compare.as_ref() else { return };
    let (old_id, new_id) = (c.old, c.new);
    let Some(old_i) = s.tabs.iter().position(|tab| tab.id == old_id) else { return };
    let Some(new_i) = s.tabs.iter().position(|tab| tab.id == new_id) else { return };
    let Some(new_doc) = s.tabs.get(new_i).and_then(|tab| tab.doc.clone()) else { return };
    let name = s.tabs.get(new_i).map(|tab| {
        if !tab.title.is_empty() {
            tab.title.clone()
        } else {
            tab.path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
        }
    }).unwrap_or_default();
    if s.active != old_i {
        s.activate(old_i);
    }
    activate(s, new_doc, None, name);
}

fn dismiss_error(s: &mut App) {
    s.overlay.error = None;
    s.overlay.render_error = false;
}

pub fn error_pill(s: &App, k: &Kit) -> Option<El> {
    if s.tabs.is_empty() {
        return None;
    }
    let title = s.overlay.error.clone()?;
    Some(crate::chrome::error_pill(
        crate::chrome::Failed { key: "overlay-error", title, about: None, fix: None, details: None, close: dismiss_error },
        k,
    ))
}

pub fn pill_note(s: &App) -> Option<String> {
    if s.overlay.error.is_some() {
        return None;
    }
    s.overlay.hint.as_ref().map(|(words, _)| words.clone())
}

fn op_q(v: f32) -> i32 {
    (v.clamp(0.0, 1.0) * 100.0).round() as i32
}

fn off_q(v: f32) -> i32 {
    (v * 10.0).round() as i32
}

fn zoom_q(v: f32) -> i32 {
    (v * ZOOM_STEPS).round() as i32
}

fn desired_key(s: &App) -> Option<RenderKey> {
    if !active(s) || s.overlay.new_doc.is_none() {
        return None;
    }
    let opts = &s.overlay.opts;
    Some(RenderKey {
        old_id: s.tab().and_then(|tab| tab.doc.as_ref()).map_or(0, |doc| doc.id()),
        new_doc_id: s.overlay.new_doc.as_ref().map_or(0, |doc| doc.id()),
        new_name: s.overlay.new_name.clone(),
        page: s.overlay.page,
        scale_q: (s.scale.max(1.0) * ZOOM_STEPS).round() as u32,
        zoom_q: zoom_q(s.overlay.zoom),
        mode: opts.mode,
        oa_q: op_q(opts.opacity_a),
        ob_q: op_q(opts.opacity_b),
        dx_q: off_q(opts.offset_x_pt),
        dy_q: off_q(opts.offset_y_pt),
        dark: opts.dark,
    })
}

fn sync_page(s: &mut App) -> bool {
    let count = page_count(s);
    let cur = s.overlay.page;
    let want = s.tab().map(|tab| {
        // When `new` has more pages than `old`, `tab.view` stays clamped to `old`'s last page;
        // only follow `tab.view` when it moved away from that clamped position.
        let old_last = tab.view.layout.len().saturating_sub(1);
        let cur_clamped = cur.min(old_last);
        let vis = tab.view.vis.current;
        match tab.view.current {
            Some(current) if current != cur_clamped => current,
            _ if vis != cur_clamped => vis,
            _ => cur,
        }
    }).unwrap_or(cur);
    let page = want.min(count - 1);
    let changed = page != cur;
    s.overlay.page = page;
    if let Some(tab) = s.tab_mut() {
        let clamped = page.min(tab.view.layout.len().saturating_sub(1));
        if tab.view.current != Some(clamped) {
            tab.view.current = Some(clamped);
        }
        if tab.view.vis.current != clamped {
            tab.view.vis.current = clamped;
        }
    }
    changed
}

pub fn set_page(s: &mut App, page: usize) {
    let page = page.min(page_count(s) - 1);
    if s.overlay.page == page {
        return;
    }
    s.overlay.page = page;
    s.overlay.hint = None;
    if let Some(tab) = s.tab_mut() {
        let clamped = page.min(tab.view.layout.len().saturating_sub(1));
        tab.view.current = Some(clamped);
        tab.view.vis.current = clamped;
    }
}

fn request(page: usize, scale: f32) -> RenderRequest {
    let mut req = RenderRequest::page(page, scale);
    // Always render on light paper: the overlay palette does its own inversion for dark pages.
    req.theme = PageTheme::from_dark(false);
    req.background = [255, 255, 255, 255];
    req
}

fn schedule_render(s: &mut App, key: RenderKey) {
    let old = s.tab().and_then(|tab| tab.doc.clone());
    let new = s.overlay.new_doc.clone();
    let opts = s.overlay.opts;
    let page = key.page;
    let zoom = if key.zoom_q > 0 { key.zoom_q as f32 / ZOOM_STEPS } else { 1.0 };
    let desired = zoom * s.scale.max(1.0);
    let desired = if desired.is_finite() && desired > 0.0 { desired } else { 1.0 };
    let cancel = CancelToken::new();
    let cancel_work = cancel.clone();
    let key_work = key.clone();
    let (tx, rx) = channel();
    let spawned = crate::background::spawn("overlay-render", move || {
        let size_a = old.as_ref().filter(|doc| page < doc.page_count()).and_then(|doc| doc.page_size(page).ok());
        let size_b = new.as_ref().filter(|doc| page < doc.page_count()).and_then(|doc| doc.page_size(page).ok());
        let w_pt = size_a.iter().chain(size_b.iter()).map(|sz| sz.w).fold(0.0_f32, f32::max).max(1.0);
        let h_pt = size_a.iter().chain(size_b.iter()).map(|sz| sz.h).fold(0.0_f32, f32::max).max(1.0);
        let side_cap = MAX_PREVIEW_SIDE / w_pt.max(h_pt);
        let px_cap = (MAX_PREVIEW_PX / (w_pt * h_pt).max(1.0)).sqrt();
        let capped = desired.min(side_cap).min(px_cap);
        let fitted = RenderRequest::fitting_scale(Size::new(w_pt, h_pt), capped);
        let scale = if fitted.is_finite() && fitted > 0.0 { fitted } else { 1.0 };
        let req = request(page, scale);
        let draw = |doc: &Option<Document>| -> Result<Option<Bitmap>, String> {
            let Some(doc) = doc.as_ref() else { return Ok(None) };
            if page >= doc.page_count() {
                return Ok(None);
            }
            doc.render_complete(&req, &cancel_work).map(Some).map_err(|e| e.message)
        };
        let result = (|| -> Result<RenderOutput, String> {
            let a = draw(&old)?;
            if cancel_work.is_cancelled() {
                return Err(String::new());
            }
            let b = draw(&new)?;
            if cancel_work.is_cancelled() {
                return Err(String::new());
            }
            let out = composite_overlay(a.as_ref(), b.as_ref(), scale, &opts);
            let page_w = out.width as f32 / scale;
            let page_h = out.height as f32 / scale;
            Ok(RenderOutput { width: out.width, height: out.height, data: out.data, page_w, page_h })
        })();
        if cancel_work.is_cancelled() {
            return;
        }
        if let Err(why) = &result
            && !why.is_empty()
        {
            tracing::warn!("overlay render failed: {why}");
        }
        let _ = tx.send(RenderMsg { key: key_work, result });
        crate::boot::wake();
    });
    match spawned {
        Ok(()) => {
            if let Some(prev) = s.overlay.pending.replace(Pending { key, rx, cancel }) {
                prev.cancel.cancel();
            }
        }
        Err(e) => {
            tracing::warn!("overlay render spawn failed: {e}");
            s.overlay.failed = Some(key);
            s.overlay.error = Some(t::overlay_render_failed().into());
            s.overlay.render_error = true;
        }
    }
}

pub fn poll(s: &mut App) -> bool {
    let mut changed = false;
    if let Some((_, at)) = &s.overlay.hint
        && at.elapsed() >= HINT_SHOWN
    {
        s.overlay.hint = None;
        changed = true;
    }
    let export_ready = match s.overlay.export.as_ref() {
        Some(ExportRun::Generate { rx, .. }) => match rx.try_recv() {
            Ok(res) => Some(res),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(Err("overlay export worker disconnected".into())),
        },
        _ => None,
    };
    if let Some(result) = export_ready
        && let Some(ExportRun::Generate { target, .. }) = s.overlay.export.take()
    {
        changed = true;
        match result {
            Ok(bytes) => {
                let name = crate::files::file_name(&target);
                s.overlay.export = Some(ExportRun::Write);
                crate::files::write_target(&target, bytes, move |s: &mut App, write_res| {
                    s.overlay.export = None;
                    match write_res {
                        Ok(()) => {
                            s.overlay.error = None;
                            s.overlay.render_error = false;
                            s.overlay.hint = Some((t::overlay_export_done(name), Instant::now()));
                        }
                        Err(why) => {
                            tracing::warn!("overlay export write failed: {why}");
                            s.overlay.error = Some(t::overlay_export_failed().into());
                            s.overlay.render_error = false;
                            s.overlay.hint = None;
                        }
                    }
                    s.mark_dirty();
                });
            }
            Err(why) => {
                if !why.is_empty() {
                    tracing::warn!("overlay export failed: {why}");
                }
                s.overlay.error = Some(t::overlay_export_failed().into());
                s.overlay.render_error = false;
                s.overlay.hint = None;
            }
        }
    }
    if !active(s) {
        return changed;
    }
    let dark = s.dark_pages();
    if s.overlay.opts.dark != dark {
        s.overlay.opts.dark = dark;
        changed = true;
    }
    if sync_page(s) {
        changed = true;
    }
    let render_ready = match s.overlay.pending.as_ref() {
        Some(p) => match p.rx.try_recv() {
            Ok(msg) => Some(msg),
            Err(std::sync::mpsc::TryRecvError::Empty) => None,
            Err(std::sync::mpsc::TryRecvError::Disconnected) => Some(RenderMsg {
                key: p.key.clone(),
                result: Err("overlay render worker disconnected".into()),
            }),
        },
        None => None,
    };
    if let Some(msg) = render_ready
        && s.overlay.pending.as_ref().is_some_and(|p| p.key == msg.key)
    {
        s.overlay.pending = None;
        changed = true;
        let RenderMsg { key, result } = msg;
        match result {
            Ok(out) => {
                let px = Pixels::from_rgba(out.width, out.height, out.data);
                s.overlay.rendered = Some(Rendered { key, px, page_w: out.page_w, page_h: out.page_h });
                s.overlay.failed = None;
                if s.overlay.render_error {
                    s.overlay.error = None;
                    s.overlay.render_error = false;
                }
            }
            Err(why) => {
                s.overlay.failed = Some(key);
                if !why.is_empty() {
                    tracing::warn!("overlay render failed: {why}");
                    s.overlay.error = Some(t::overlay_render_failed().into());
                    s.overlay.render_error = true;
                }
            }
        }
    }
    let Some(key) = desired_key(s) else { return changed };
    if s.overlay.failed.as_ref().is_some_and(|f| f != &key) {
        s.overlay.failed = None;
        changed = true;
    }
    let have = s.overlay.rendered.as_ref().is_some_and(|r| r.key == key);
    let waiting = s.overlay.pending.as_ref().is_some_and(|p| p.key == key);
    let failed = s.overlay.failed.as_ref() == Some(&key);
    if !have && !waiting && !failed {
        schedule_render(s, key);
        changed = true;
    }
    changed
}

fn cancel_align(s: &mut App) {
    s.overlay.align_step = None;
    if let Some((ox, oy, mode)) = s.overlay.align_saved.take() {
        s.overlay.opts.offset_x_pt = ox;
        s.overlay.opts.offset_y_pt = oy;
        s.overlay.opts.mode = mode;
    } else {
        s.overlay.opts.mode = OverlayMode::Both;
    }
    s.overlay.hint = None;
}

fn start_align(s: &mut App) {
    s.overlay.align_saved = Some((s.overlay.opts.offset_x_pt, s.overlay.opts.offset_y_pt, s.overlay.opts.mode));
    s.overlay.align_step = Some(AlignStep::First);
    s.overlay.opts.mode = OverlayMode::Old;
    s.overlay.opts.offset_x_pt = 0.0;
    s.overlay.opts.offset_y_pt = 0.0;
    s.overlay.adjust_open = false;
    s.overlay.hint = None;
}

fn reset(s: &mut App) {
    s.overlay.opts.mode = OverlayMode::Both;
    s.overlay.opts.opacity_a = 1.0;
    s.overlay.opts.opacity_b = 1.0;
    s.overlay.opts.offset_x_pt = 0.0;
    s.overlay.opts.offset_y_pt = 0.0;
    s.overlay.align_step = None;
    s.overlay.hint = None;
}

fn set_opacity(s: &mut App, which: u8, value: f32) {
    let value = value.clamp(0.0, 1.0);
    if which == 0 {
        s.overlay.opts.opacity_a = value;
    } else {
        s.overlay.opts.opacity_b = value;
    }
    s.overlay.hint = None;
}

fn bump_opacity(s: &mut App, which: u8, delta: i32) {
    let current = if which == 0 { s.overlay.opts.opacity_a } else { s.overlay.opts.opacity_b };
    let stepped = ((current * 100.0).round() as i32 + delta).clamp(0, 100) as f32 / 100.0;
    set_opacity(s, which, stepped);
}

fn bump_offset(s: &mut App, vertical: bool, delta: i32) {
    let current = if vertical { s.overlay.opts.offset_y_pt } else { s.overlay.opts.offset_x_pt };
    let next = ((current * 10.0).round() + delta as f32 * 10.0) / 10.0;
    let next = if next == 0.0 { 0.0 } else { next };
    if vertical {
        s.overlay.opts.offset_y_pt = next;
    } else {
        s.overlay.opts.offset_x_pt = next;
    }
    s.overlay.hint = None;
}

fn signed_pt(value: f32) -> String {
    let number = reader_i18n::decimal(f64::from(value.abs()), 1);
    if value > 0.0 {
        format!("+{number}")
    } else if value < 0.0 {
        format!("−{number}")
    } else {
        number
    }
}

fn align_click(s: &mut App, x: f32, y: f32) {
    let Some(step) = s.overlay.align_step else { return };
    // Ignore clicks while the unshifted Old/New render for this step is still in flight.
    if s.overlay.pending.is_some() {
        return;
    }
    let zoom = s.overlay.zoom;
    if !zoom.is_finite() || zoom <= 0.0 {
        return;
    }
    let (page_w, page_h) = s.overlay.rendered.as_ref().map_or((0.0, 0.0), |r| (r.page_w, r.page_h));
    let raw_x = f64::from(x / zoom);
    let raw_y = f64::from(y / zoom);
    let pt = [
        if page_w > 0.0 { raw_x.clamp(0.0, f64::from(page_w)) } else { raw_x },
        if page_h > 0.0 { raw_y.clamp(0.0, f64::from(page_h)) } else { raw_y },
    ];
    match step {
        AlignStep::First => {
            s.overlay.align_step = Some(AlignStep::Second(pt));
            s.overlay.opts.mode = OverlayMode::New;
        }
        AlignStep::Second(old_pt) => {
            let unshifted = [pt[0] - f64::from(s.overlay.opts.offset_x_pt), pt[1] - f64::from(s.overlay.opts.offset_y_pt)];
            let (dx, dy) = align_offset_from_points(old_pt, unshifted);
            s.overlay.opts.offset_x_pt = dx;
            s.overlay.opts.offset_y_pt = dy;
            s.overlay.opts.mode = OverlayMode::Both;
            s.overlay.align_step = None;
            s.overlay.align_saved = None;
        }
    }
    s.overlay.hint = None;
}

fn export_overlay(s: &mut App, tx: &mut Tx) {
    if !active(s) || s.overlay.export.is_some() {
        return;
    }
    let Some(old_doc) = s.tab().and_then(|tab| tab.doc.clone()) else {
        s.overlay.error = Some(t::overlay_export_failed().into());
        return;
    };
    let Some(new_doc) = s.overlay.new_doc.clone() else {
        s.overlay.error = Some(t::overlay_export_failed().into());
        return;
    };
    let mut opts = s.overlay.opts;
    // Exported PDFs keep original light colours regardless of the on-screen page theme.
    opts.dark = false;
    let old_file = old_name(s);
    let new_file = s.overlay.new_name.clone();
    let stem = s.tab().and_then(|tab| tab.path.file_stem()).map(|n| n.to_string_lossy().into_owned()).filter(|n| !n.is_empty()).unwrap_or_else(|| old_file.clone());
    let stem = if stem.is_empty() { t::overlay_toggle().to_string() } else { stem };
    let file_name = format!("{stem} - {}.pdf", t::overlay_toggle());
    let options = FileDialogOptions {
        title: t::overlay_export().trim_end_matches('…').trim_end().to_string(),
        file_name: Some(file_name),
        ..Default::default()
    }
    .filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, move |s: &mut App, target, _tx: &mut Tx| {
        let (result_tx, result_rx) = channel();
        let spawned = crate::background::spawn("overlay-export", move || {
            let out = export_overlay_pdf(&old_doc, &new_doc, EXPORT_DPI, &opts, &old_file, &new_file)
                .map_err(|e| e.message);
            let _ = result_tx.send(out);
            crate::boot::wake();
        });
        if spawned.is_ok() {
            s.overlay.export = Some(ExportRun::Generate { rx: result_rx, target });
            s.overlay.error = None;
            s.overlay.render_error = false;
        } else {
            s.overlay.error = Some(t::overlay_export_failed().into());
            s.overlay.render_error = false;
        }
    });
}

pub fn row_el(s: &App, k: &Kit) -> Option<El> {
    if !active(s) {
        return None;
    }
    let ov = &s.overlay;
    if let Some(step) = ov.align_step {
        let words = match step {
            AlignStep::First => t::overlay_align_first(),
            AlignStep::Second(_) => t::overlay_align_second(),
        };
        let lead = row().center_y().shrink().min_w(0.0).child(text(words).font(k.ty.ui).color(k.c.text_base));
        let trail = row().center_y().child(
            Button::new(t::cancel())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Large)
                .on_press(cancel_align)
                .build(k)
                .key("overlay-align-cancel")
                .preserve_focus_on_press(true),
        );
        return Some(crate::chrome::mode_row("overlay-bar", k, lead, trail));
    }
    let labels = [t::overlay_old(), t::overlay_both(), t::overlay_new()];
    let at = match ov.opts.mode {
        OverlayMode::Old => 0,
        OverlayMode::Both => 1,
        OverlayMode::New => 2,
    };
    let old_file = old_name(s);
    let new_file = ov.new_name.clone();
    let old_help = if old_file.is_empty() { t::overlay_old().to_string() } else { old_file.clone() };
    let new_help = if new_file.is_empty() { t::overlay_new().to_string() } else { new_file.clone() };
    let both_help = if !old_file.is_empty() && !new_file.is_empty() {
        format!("{} / {}", old_file, new_file)
    } else {
        t::overlay_both().to_string()
    };
    let mode = SegmentedControl::new(&labels, Some(at))
        .label(t::overlay_toggle())
        .help(0, old_help)
        .help(1, both_help)
        .help(2, new_help)
        .trailing(0, tint_dot(red_for(k.dark)))
        .trailing(2, tint_dot(blue_for(k.dark)))
        .fit()
        .on_pick(|s: &mut App, i: usize, _tx: &mut Tx| {
            s.overlay.opts.mode = match i {
                0 => OverlayMode::Old,
                1 => OverlayMode::Both,
                _ => OverlayMode::New,
            };
            s.overlay.hint = None;
        })
        .build(k)
        .key("overlay-mode");
    let lead = row().gaps(4.0, 6.0).center_y().flex_wrap().shrink().min_w(0.0).child(mode);
    let adjust = Button::new(t::overlay_adjust())
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .pressed(ov.adjust_open)
        .on_press(|s: &mut App| s.overlay.adjust_open = !s.overlay.adjust_open)
        .build(k)
        .key("overlay-adjust")
        .preserve_focus_on_press(true);
    let export = crate::chrome::busy_button(t::overlay_export(), ov.export.is_some(), ButtonVariant::GhostMuted, k)
        .control_size(ControlSize::Large)
        .on_press(export_overlay)
        .build(k)
        .key("overlay-export")
        .preserve_focus_on_press(true);
    let close_button = Button::new(t::close())
        .variant(ButtonVariant::Ghost)
        .control_size(ControlSize::Large)
        .on_press(close)
        .build(k)
        .key("overlay-close")
        .preserve_focus_on_press(true);
    let trail = row().gaps(4.0, 4.0).center_y().flex_wrap().shrink().min_w(0.0).child(adjust).child(export).child(close_button);
    Some(crate::chrome::mode_row("overlay-bar", k, lead, trail))
}

fn opacity_field(k: &Kit, ov: &State, which: u8) -> El {
    let c = &k.c;
    let (label, value, slider_key, prefix) = if which == 0 {
        (t::overlay_opacity_old(), ov.opts.opacity_a, "overlay-opacity-a", "overlay-oa")
    } else {
        (t::overlay_opacity_new(), ov.opts.opacity_b, "overlay-opacity-b", "overlay-ob")
    };
    let pct = value.clamp(0.0, 1.0) * 100.0;
    let shown = t::zoom_percent(format_args!("{:.0}", pct));
    let head = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(text(label).font(k.ty.ui_medium).color(c.text_base))
        .child(text(shown.clone()).font(k.ty.ui.features(crate::chrome::TNUM)).color(c.text_muted));
    let minus_label = format!("{label} −10%");
    let plus_label = format!("{label} +10%");
    let minus = Button::new("−")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .help(minus_label.clone())
        .on_press(move |s: &mut App| bump_opacity(s, which, -10))
        .build(k)
        .label(minus_label)
        .key(format!("{prefix}-minus"))
        .preserve_focus_on_press(true);
    let plus = Button::new("+")
        .variant(ButtonVariant::GhostMuted)
        .control_size(ControlSize::Small)
        .help(plus_label.clone())
        .on_press(move |s: &mut App| bump_opacity(s, which, 10))
        .build(k)
        .label(plus_label)
        .key(format!("{prefix}-plus"))
        .preserve_focus_on_press(true);
    let slider = Slider::new(slider_key, pct)
        .range(0.0..=100.0)
        .step(1.0)
        .label(label)
        .hide_label()
        .value_text(shown)
        .fill()
        .on_change(move |s: &mut App, v, _done| set_opacity(s, which, v / 100.0))
        .build(k)
        .key(format!("{prefix}-slider"));
    col()
        .w_full()
        .gap(6.0)
        .child(head)
        .child(row().w_full().gap(6.0).center_y().child(minus).child(slider).child(plus))
}

fn offset_field(k: &Kit, ov: &State, vertical: bool) -> El {
    let c = &k.c;
    let (label, value, prefix) = if vertical {
        (t::overlay_offset_y(), ov.opts.offset_y_pt, "overlay-dy")
    } else {
        (t::overlay_offset_x(), ov.opts.offset_x_pt, "overlay-dx")
    };
    let head = row()
        .w_full()
        .justify_between()
        .center_y()
        .child(text(label).font(k.ty.ui_medium).color(c.text_base))
        .child(text(signed_pt(value)).font(k.ty.ui.features(crate::chrome::TNUM)).color(c.text_muted));
    let mut buttons = row().w_full().gap(4.0);
    for (delta, word) in [(-10, "−10"), (-1, "−1"), (1, "+1"), (10, "+10")] {
        let btn_label = format!("{label} {word}");
        let button = Button::new(word)
            .variant(ButtonVariant::Neutral)
            .control_size(ControlSize::Small)
            .help(btn_label.clone())
            .on_press(move |s: &mut App| bump_offset(s, vertical, delta))
            .build(k)
            .label(btn_label)
            .key(format!("{prefix}-{delta}"))
            .preserve_focus_on_press(true)
            .grow(1.0)
            .min_w(0.0)
            .px(4.0);
        buttons = buttons.child(button);
    }
    col().w_full().gap(6.0).child(head).child(buttons)
}

pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if !active(s) {
        return;
    }
    let ov = &s.overlay;
    let c = &k.c;
    let body = col()
        .w_full()
        .gap(10.0)
        .child(opacity_field(k, ov, 0))
        .child(opacity_field(k, ov, 1))
        .child(el().w_full().h(1.0).fill(c.border_muted))
        .child(offset_field(k, ov, false))
        .child(offset_field(k, ov, true))
        .child(el().w_full().h(1.0).fill(c.border_muted))
        .child(
            Button::new(t::overlay_align_two())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Large)
                .on_press(start_align)
                .build(k)
                .key("overlay-align-two")
                .preserve_focus_on_press(true)
                .w_full(),
        )
        .child(
            Button::new(t::overlay_reset())
                .variant(ButtonVariant::GhostMuted)
                .control_size(ControlSize::Large)
                .on_press(reset)
                .build(k)
                .key("overlay-reset")
                .preserve_focus_on_press(true)
                .w_full(),
        );
    let _ = Popover::new("overlay-adjust-pop")
        .label(t::overlay_adjust())
        .anchor_key("overlay-adjust")
        .open(ov.adjust_open)
        .placement(Placement::BottomEnd)
        .width(260.0)
        .padding(14.0)
        .on_close(|s: &mut App| s.overlay.adjust_open = false)
        .child(body)
        .build(k, layer);
}

pub fn view(s: &App, k: &Kit, _dark: bool) -> El {
    let c = &k.c;
    let ov = &s.overlay;
    let ground = k.c.bg_deep;
    let old_file = old_name(s);
    let new_file = ov.new_name.clone();
    let zoom = if ov.zoom.is_finite() && ov.zoom > 0.0 { ov.zoom } else { 1.0 };
    let view_w = if s.canvas[0] > 0.0 { s.canvas[0] } else { crate::WINDOW.0 };
    let window_h = if s.viewport[1] > 0.0 { s.viewport[1] } else { crate::WINDOW.1 };
    let mut page_box = (0.0_f32, 0.0_f32);
    let mut content = row().justify_center().center_y().px(24.0).py(24.0);
    if let Some(rendered) = ov.rendered.as_ref() {
        let w = rendered.page_w * zoom;
        let h = rendered.page_h * zoom;
        page_box = (w + 48.0, h + 48.0);
        let mut picture = el()
            .key("overlay-page")
            .size(w, h)
            .min_w(w)
            .min_h(h)
            .pixels(&rendered.px)
            .role("img")
            .label(t::overlay_toggle());
        if ov.align_step.is_some() {
            picture = picture
                .cursor(Cursor::Crosshair)
                .pointer_buttons([PointerButton::Primary])
                .on_drag(|s: &mut App, d: &mut Drag, _tx: &mut Tx| {
                    if d.phase == Phase::Down {
                        align_click(s, d.x, d.y);
                    }
                });
        }
        let picture = k.elevate(picture.border(1.0, c.border_muted), &k.elevation.raised);
        content = content.child(picture);
    }
    // Size the inner box to at least the zoomed page plus its 24 pt padding so centering never
    // pushes the left or top edge past scroll offset 0 (where it couldn't be scrolled to).
    let content_w = page_box.0.max(view_w);
    let content_h = page_box.1.max((window_h - 48.0).max(0.0));
    let content = content.w(content_w).min_w(content_w).h(content_h).min_h(content_h);
    let scroll = col()
        .key("overlay-scroll")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll_xy()
        .child(content)
        .on_wheel(|s: &mut App, e: WheelEvent, _tx: &mut Tx| {
            // Match the main viewer: scroll pans directly; Cmd/Ctrl + wheel zooms.
            if !crate::app::wheel_zooms(e.mods) {
                return false;
            }
            let delta = if e.dy.abs() >= e.dx.abs() { e.dy } else { e.dx };
            if delta != 0.0 {
                let next = s.overlay.zoom * (-delta * WHEEL_ZOOM).exp();
                if next.is_finite() && next > 0.0 {
                    s.overlay.zoom = next.clamp(0.1, 16.0);
                    s.overlay.hint = None;
                }
            }
            true
        })
        .scroll_bars_xy(k);
    let old_shown = if old_file.is_empty() { t::overlay_old().to_string() } else { old_file.clone() };
    let new_shown = if new_file.is_empty() { t::overlay_new().to_string() } else { new_file.clone() };
    let name_a = ltr_isolate(&old_shown);
    let name_b = ltr_isolate(&new_shown);
    let palette_dark = ov.opts.dark;
    let legend = row()
        .key("overlay-legend")
        .role("status")
        .label(t::overlay_legend(old_shown, new_shown))
        .min_h(28.0)
        .px(10.0)
        .py(4.0)
        .radius(14.0)
        .fill(c.bg_base)
        .gap(12.0)
        .center_y()
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(tint_dot(red_for(palette_dark)))
                .child(text(name_a).font(k.ty.small).color(c.text_muted).single_line()),
        )
        .child(
            row()
                .gap(6.0)
                .center_y()
                .child(tint_dot(blue_for(palette_dark)))
                .child(text(name_b).font(k.ty.small).color(c.text_muted).single_line()),
        );
    let legend = k.elevate(legend, &k.elevation.floating);
    let legend_wrap = row()
        .key("overlay-legend-wrap")
        .pin(Some(0.0), None, Some(0.0), Some(16.0))
        .w_full()
        .justify_center()
        .child(legend);
    let notes: Vec<String> = pill_note(s).into_iter().collect();
    let below: Vec<El> = error_pill(s, k).into_iter().collect();
    col()
        .key("overlay-view")
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .fill(ground)
        .child(scroll)
        .child(legend_wrap)
        .children(crate::chrome::pills(&notes, below, 52.0, k))
}
