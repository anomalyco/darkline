//! Hover preview card for internal PDF links (`LinkTarget::Page { page, top }`), showing a
//! cropped slice of the destination page without delaying clicks or blocking the UI thread.
//!
//! Renders run off the UI thread on a latest-wins lane (`Lane::latest`) using the direct render
//! path (`display_list = false`) so `CancelToken` cancels mid-interpretation without churning
//! the global display-list cache. Per `DESIGN.md`, nothing is mounted until the rendered bitmap
//! is ready (no placeholder flash), and the card appears complete on the next frame without
//! stealing pointer events or covering the hovered link.
//!
//! Desktop and Web only: iOS and Android are touch-first with no pointer hover (see docs/plans.md).

use crate::app::App;
use crate::background::Lane;
use reader_core::{CancelToken, Document, PageTheme, PixelRect, RenderRequest};
use reader_i18n::t;
use rune::{Color, El, Pixels, Tx, col, el, row, text};
use rune_kit::Kit;
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// Maximum logical dimensions of the preview image, in display points.
const MAX_CARD_W: f32 = 400.0;
const MAX_CARD_H: f32 = 260.0;
const MIN_CARD_W: f32 = 80.0;
const MIN_CARD_H: f32 = 60.0;
/// Cap logical zoom on tiny pages so postage-stamp pages aren't over-magnified.
const MAX_PREVIEW_ZOOM: f32 = 1.5;
/// Context shown above the destination `top`, in PDF page-space points (~24–36 pt).
const CONTEXT_TOP_PT: f32 = 28.0;
/// Hard pixel ceiling per preview bitmap, guarding against huge or malformed pages.
const MAX_PX_W: u32 = 800;
const MAX_PX_H: u32 = 600;
/// Height of the destination page-label footer strip inside the card.
const FOOTER_H: f32 = 24.0;
/// Minimum distance from pane edges and from the hovered link rect.
const EDGE_MARGIN: f32 = 10.0;
const LINK_GAP: f32 = 8.0;
/// Hover dwell before showing or rendering a preview card, matching Rune's default hover-card
/// open delay (300 ms) so sweeping across a table of contents or citations never flashes cards
/// or schedules main-thread renders on the single-threaded browser build.
const HOVER_DELAY: f64 = 0.3;
/// Tolerance in seconds when comparing the frame clock against `due_at` (matches Rune's tooltip).
const TICK_EPS: f64 = 1e-3;
/// Scroll quiet window matching `nav::hover`.
const WHEEL_GUARD: Duration = Duration::from_millis(250);
/// Bounded LRU cache limits: enough for instant re-hovers while keeping memory tightly capped.
const CACHE_MAX_ENTRIES: usize = 16;
const CACHE_MAX_BYTES: usize = 16 << 20;

/// Copyable summary of a hovered internal link passed from `nav::hover` without cloning
/// `LinkTarget` or querying destination page sizes on the UI thread.
#[derive(Clone, Copy, Debug)]
pub struct InternalLink {
    pub src_page: usize,
    pub link_rect: [f32; 4],
    pub dest_page: usize,
    pub dest_top: Option<f32>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PreviewKey {
    doc_id: u64,
    layers: u64,
    page: usize,
    /// Sanitized destination `top` quantized to whole points (`u32::MAX` for `None` / non-finite).
    top_q: u32,
    theme: PageTheme,
    /// Available card image bounds `[max_w, max_h]` quantized to whole display points.
    max_card: [u16; 2],
    /// Display scale quantized to hundredths.
    scale_q: u16,
}

/// Snapshot of the source view camera at hover capture so any scroll, zoom, resize or scale
/// change immediately invalidates the active preview.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct SourceCamera {
    scroll: [u32; 2],
    zoom: u32,
    scale: u32,
    viewport: [u32; 2],
}

impl SourceCamera {
    fn of(view: &crate::tab::View, viewport: [f32; 2], scale: f32) -> Self {
        Self {
            scroll: [view.scroll[0].to_bits(), view.scroll[1].to_bits()],
            zoom: view.layout.zoom.to_bits(),
            scale: scale.to_bits(),
            viewport: [viewport[0].to_bits(), viewport[1].to_bits()],
        }
    }
}

#[derive(Clone)]
struct CachedPreview {
    pixels: Pixels,
    bytes: usize,
    logical_size: [f32; 2],
    /// Raw PDF `/PageLabels` label (formatted with `t::page_n` at view time so live locale
    /// switches take effect immediately).
    page_label: Option<String>,
}

#[derive(Clone)]
struct ReadyPreview {
    pixels: Pixels,
    logical_size: [f32; 2],
    page_label: Option<String>,
}

struct RenderJob {
    seq: u64,
    key: PreviewKey,
    doc: Document,
    page: usize,
    top: Option<f32>,
    theme: PageTheme,
    max_card: [f32; 2],
    display_scale: f32,
    cancel: CancelToken,
}

struct RenderedBitmap {
    width: u32,
    height: u32,
    data: Vec<u8>,
    logical_size: [f32; 2],
    page_label: Option<String>,
}

struct RenderResult {
    seq: u64,
    key: PreviewKey,
    /// `None` on render failure or invalid dimensions so `poll()` always clears `in_flight`.
    bitmap: Option<RenderedBitmap>,
}

struct PendingRender {
    /// Frame-clock deadline (`tx.clock() + HOVER_DELAY`) before cache lookup or render dispatch.
    due_at: f64,
    doc: Document,
    top: Option<f32>,
    max_card: [f32; 2],
    display_scale: f32,
}

struct ActiveHover {
    /// Pane that owns the hovered link (`None`: single pane; `Some(0 | 1)`: split pane).
    side: Option<usize>,
    /// Tab id of the hovered pane, guarding against tab switches and closes.
    tab_id: u64,
    /// Source view camera when hover was captured.
    camera: SourceCamera,
    /// Hovered link rectangle in pane-local view points `[x0, y0, x1, y1]`.
    link_rect: [f32; 4],
    theme: PageTheme,
    key: PreviewKey,
    /// Waiting for `HOVER_DELAY` before showing a cached preview or dispatching a render job.
    pending: Option<PendingRender>,
    /// Present only once the bitmap has landed (from cache or worker).
    ready: Option<ReadyPreview>,
    /// Currently running render job, cancelled if the hover moves or clears.
    in_flight: Option<(u64, CancelToken)>,
}

#[derive(Default)]
pub struct State {
    lane: Option<Lane<RenderJob>>,
    rx: Option<Receiver<RenderResult>>,
    seq: u64,
    active: Option<ActiveHover>,
    cache: VecDeque<(PreviewKey, CachedPreview)>,
    cache_bytes: usize,
}

impl State {
    fn cache_get(&mut self, key: &PreviewKey) -> Option<ReadyPreview> {
        let pos = self.cache.iter().position(|(k, _)| k == key)?;
        let entry = self.cache.remove(pos)?;
        let ready = ReadyPreview {
            pixels: entry.1.pixels.clone(),
            logical_size: entry.1.logical_size,
            page_label: entry.1.page_label.clone(),
        };
        self.cache.push_back(entry);
        Some(ready)
    }

    fn cache_insert(&mut self, key: PreviewKey, pixels: Pixels, bytes: usize, logical_size: [f32; 2], page_label: Option<String>) {
        if bytes == 0 || bytes > CACHE_MAX_BYTES {
            return;
        }
        if let Some(pos) = self.cache.iter().position(|(k, _)| *k == key)
            && let Some((_, old)) = self.cache.remove(pos)
        {
            self.cache_bytes = self.cache_bytes.saturating_sub(old.bytes);
        }
        while !self.cache.is_empty() && (self.cache.len() >= CACHE_MAX_ENTRIES || self.cache_bytes + bytes > CACHE_MAX_BYTES) {
            if let Some((_, evicted)) = self.cache.pop_front() {
                self.cache_bytes = self.cache_bytes.saturating_sub(evicted.bytes);
            }
        }
        self.cache_bytes += bytes;
        self.cache.push_back((key, CachedPreview { pixels, bytes, logical_size, page_label }));
    }

    fn cancel_active(&mut self) -> bool {
        let Some(active) = self.active.take() else { return false };
        if let Some((_, cancel)) = active.in_flight {
            cancel.cancel();
        }
        active.ready.is_some()
    }

    /// Release cached previews and cancel any active hover for a closed or replaced document.
    pub fn forget_doc(&mut self, doc_id: u64) {
        if self.active.as_ref().is_some_and(|a| a.key.doc_id == doc_id) {
            self.cancel_active();
        }
        let mut i = 0;
        while i < self.cache.len() {
            if self.cache[i].0.doc_id == doc_id {
                if let Some((_, removed)) = self.cache.remove(i) {
                    self.cache_bytes = self.cache_bytes.saturating_sub(removed.bytes);
                }
            } else {
                i += 1;
            }
        }
    }

    fn ensure_worker(&mut self, waker: Option<rune::Waker>) -> Option<&Lane<RenderJob>> {
        if self.lane.is_none() {
            let (tx, rx) = channel::<RenderResult>();
            let lane = Lane::latest("link-preview", move |job: RenderJob| {
                reader_core::memtag::set(reader_core::memtag::Tag::Pixels);
                if job.cancel.is_cancelled() {
                    return true;
                }
                let bitmap = render_job(&job);
                // Release per-thread decoded page streams and font caches so the preview worker
                // doesn't pin heavy page data after the render finishes.
                reader_core::trim_thread_caches();
                if job.cancel.is_cancelled() {
                    return true;
                }
                // Always send a completion message for non-cancelled jobs (even when `bitmap` is
                // `None`) so `poll()` clears `active.in_flight` instead of staying stuck.
                if tx.send(RenderResult { seq: job.seq, key: job.key, bitmap }).is_err() {
                    return false;
                }
                if let Some(w) = &waker {
                    w();
                } else {
                    crate::boot::wake();
                }
                true
            })
            .ok()?;
            self.lane = Some(lane);
            self.rx = Some(rx);
        }
        self.lane.as_ref()
    }

    /// Whether a hover is waiting on its dwell delay before dispatching.
    #[cfg(test)]
    pub(crate) fn pending(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.pending.is_some())
    }

    /// Whether a render job is currently in flight for the active hover.
    #[cfg(test)]
    pub(crate) fn busy(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.in_flight.is_some())
    }

    /// Current formatted preview caption text, if a preview is ready.
    #[cfg(test)]
    pub(crate) fn caption(&self) -> Option<String> {
        let active = self.active.as_ref()?;
        let ready = active.ready.as_ref()?;
        Some(format_caption(ready.page_label.as_deref(), active.key.page))
    }

    /// Number of entries currently cached.
    #[cfg(test)]
    pub(crate) fn cached_len(&self) -> usize {
        self.cache.len()
    }
}

/// Format the destination page label (`doc.page_label(page)` when defined, else 1-based page number).
fn format_caption(label: Option<&str>, page: usize) -> String {
    match label {
        Some(label) => t::page_n(label),
        None => t::page_n(page + 1),
    }
}

/// Whether any mode, tool, menu, popover, dialog, or focus state suppresses link hover previews.
fn blocked(s: &App) -> bool {
    let platform_blocked = {
        #[cfg(feature = "agents")]
        let agents = s.agents.connect.is_some();
        #[cfg(not(feature = "agents"))]
        let agents = false;
        #[cfg(target_arch = "wasm32")]
        let drive = crate::drive::asking(s);
        #[cfg(not(target_arch = "wasm32"))]
        let drive = false;
        agents || drive
    };
    platform_blocked
        || !s.window_focused
        || s.space.is_some()
        || s.panning.is_some()
        || s.split_drop.is_some()
        || s.drop_hover
        || s.custom.open
        || crate::present::is_active(s)
        || crate::reading::active(s)
        || crate::edit::markup::busy(s)
        || crate::edit::markup::armed(s)
        || crate::edit::markup::bubble_open(s)
        || s.edit.cr.on
        || s.snapshot.on
        || s.edit.te.open.is_some()
        || crate::edit::text_box::typing(s)
        || crate::edit::elements::typing(s)
        || crate::edit::markups_list::is_editing(s)
        || crate::overlay::active(s)
        || crate::overlay::popover_open(s)
        || s.popup.is_some()
        || s.own_menu.is_some()
        || s.custom.menu.is_some()
        || s.edit.page_menu.is_some()
        || s.layout_open
        || s.aa_open
        || crate::edit::markup::popover_open(s)
        || crate::edit::measure::popover_open(s)
        || crate::edit::sign::menu_open(s)
        || crate::edit::stamping::menu_open(s)
        || crate::edit::stamps::format_open(s)
        || crate::scan::popover_open(s)
        || crate::scene3d::popover_open(s)
        || crate::scene3d::active(s)
        || s.palette.open
        || s.settings.open
        || crate::settings::on_shortcuts(s)
        || s.viewer.open.is_some()
        || s.edit.closing.is_some()
        || s.recovery.offer
        || s.recovery.changed.is_some()
        || s.recovery.failed.is_some()
        || s.recovery.result.is_some()
        || s.about.open
        || s.whats_new.open
        || s.export.open.is_some()
        || s.image_export.open.is_some()
        || crate::media::asking(s)
        || crate::edit::dialog_open(s)
        || crate::groups::dialog_open(s)
        || crate::print::dialog_open(s)
        || crate::js::dialog_open(s)
        || s.pending_gotor.is_some()
        || crate::synctex::dialog_open(s)
}

/// Available logical card image bounds `[max_w, max_h]` inside `viewport`, or `None` when the pane
/// is too small to host a readable preview.
fn card_bounds(viewport: [f32; 2]) -> Option<[f32; 2]> {
    if !viewport[0].is_finite() || !viewport[1].is_finite() || viewport[0] <= 0.0 || viewport[1] <= 0.0 {
        return None;
    }
    let max_w = (viewport[0] - 2.0 * EDGE_MARGIN - 2.0).min(MAX_CARD_W);
    let max_h = ((viewport[1] - 2.0 * EDGE_MARGIN - FOOTER_H - 2.0) * 0.45).min(MAX_CARD_H);
    if max_w < MIN_CARD_W || max_h < MIN_CARD_H {
        return None;
    }
    Some([max_w.round(), max_h.round()])
}

fn quantize_top(top: Option<f32>) -> u32 {
    match top {
        Some(t) if t.is_finite() => t.clamp(0.0, 1_000_000.0).round() as u32,
        _ => u32::MAX,
    }
}

/// Resolve destination page geometry and render the cropped slice on the worker thread.
fn render_job(job: &RenderJob) -> Option<RenderedBitmap> {
    if job.page >= job.doc.page_count() || job.cancel.is_cancelled() {
        return None;
    }
    let size = job.doc.page_size(job.page).ok()?;
    if !size.w.is_finite() || !size.h.is_finite() || size.w < 1.0 || size.h < 1.0 {
        return None;
    }
    let [max_w, max_h] = job.max_card;
    let zoom = (max_w / size.w).min(MAX_PREVIEW_ZOOM);
    if !zoom.is_finite() || zoom <= 0.0 {
        return None;
    }
    let img_w = (size.w * zoom).clamp(1.0, max_w);
    let img_h = (size.h * zoom).clamp(1.0, max_h);
    let slice_h_pt = (img_h / zoom).min(size.h);

    // Cap device pixel dimensions to MAX_PX_W x MAX_PX_H and guard full-page pixel coordinates
    // against u32 overflow on absurdly extreme aspect-ratio pages.
    let mut render_scale = (zoom * job.display_scale).min(64.0);
    render_scale = render_scale.min(MAX_PX_W as f32 / size.w).min(MAX_PX_H as f32 / slice_h_pt.max(1.0));
    let max_full_side = f64::from(u32::MAX / 4);
    let cap_full = (max_full_side / f64::from(size.w.max(size.h))) as f32;
    render_scale = render_scale.min(cap_full);
    if !render_scale.is_finite() || render_scale <= 0.0 {
        return None;
    }

    let (fw, fh) = RenderRequest::full_pixels(size, render_scale);
    if fw == 0 || fh == 0 {
        return None;
    }
    let reg_w = ((f64::from(size.w) * f64::from(render_scale)).ceil() as u32).clamp(1, fw.min(MAX_PX_W));
    let reg_h = ((f64::from(slice_h_pt) * f64::from(render_scale)).ceil() as u32).clamp(1, fh.min(MAX_PX_H));
    if !RenderRequest::fits(reg_w, reg_h) {
        return None;
    }

    // Sanitize destination `top` (already in rotated/cropped page space, y-down) and include a
    // small context margin above it so headings/labels just above the anchor stay visible.
    let dest_top = job.top.filter(|t| t.is_finite()).map(|t| t.clamp(0.0, size.h));
    let max_y0 = (size.h - slice_h_pt).max(0.0);
    let y0_pt = match dest_top {
        Some(t) => (t - CONTEXT_TOP_PT).clamp(0.0, max_y0).round().clamp(0.0, max_y0),
        None => 0.0,
    };
    let reg_y = ((f64::from(y0_pt) * f64::from(render_scale)).floor().max(0.0) as u32).min(fh.saturating_sub(reg_h));
    let region = PixelRect::new(0, reg_y, reg_w, reg_h);

    // Match the displayed aspect ratio to the exact rendered pixel crop so text never stretches.
    let display_w = img_w.round().max(1.0);
    let display_h = (display_w * (reg_h as f32 / reg_w as f32)).round().clamp(1.0, max_h.ceil());

    let mut req = RenderRequest::page(job.page, render_scale).region(region);
    req.theme = job.theme;
    req.no_zoom = false;
    // Render directly rather than recording into the global display-list cache: full-page
    // recording doesn't take `CancelToken` and would stall cancellation on dense pages and churn
    // the viewer's cached display lists.
    req.display_list = false;
    req.provisional_ok = false;

    let bitmap = job.doc.render(&req, &job.cancel).ok()?;
    if job.cancel.is_cancelled() || bitmap.width == 0 || bitmap.height == 0 {
        return None;
    }
    let expected = (bitmap.width as usize).checked_mul(bitmap.height as usize)?.checked_mul(4)?;
    if bitmap.data.len() != expected {
        return None;
    }
    let page_label = job.doc.page_label(job.page);
    Some(RenderedBitmap {
        width: bitmap.width,
        height: bitmap.height,
        data: bitmap.data,
        logical_size: [display_w, display_h],
        page_label,
    })
}

/// Update hover preview state from `nav::hover` (called inside `split::route`, so `s.tab()` and
/// `s.viewport` belong to the pane on `side`). Returns true when the visible view changed.
pub fn hover(s: &mut App, side: Option<usize>, hovered: Option<InternalLink>, pressing: bool, tx: &mut Tx) -> bool {
    if pressing || blocked(s) {
        return dismiss(s);
    }
    let Some(link) = hovered else {
        return dismiss(s);
    };
    if !link.link_rect.iter().all(|v| v.is_finite()) {
        return dismiss(s);
    }
    let viewport = s.viewport;
    let scale = s.scale;
    let display_scale = if scale.is_finite() && scale > 0.0 { scale.clamp(0.5, 4.0) } else { 1.0 };
    let Some(max_card) = card_bounds(viewport) else {
        return dismiss(s);
    };

    let (tab_id, doc, theme, camera, link_rect, key) = {
        let Some(tab) = s.tab() else { return dismiss(s) };
        if tab.start
            || tab.error.is_some()
            || tab.reading.shows()
            || tab.view.layout.is_empty()
            || tab.view.layout.arrange.grid()
            || tab.view.pinch != 1.0
            || tab.view.notching()
            || tab.view.coasting()
            || tab.view.bar_press.is_some()
            || tab.view.bar_hover.is_some()
            || tab.view.wheel_at.is_some_and(|t| t.elapsed() < WHEEL_GUARD)
        {
            return dismiss(s);
        }
        let Some(doc) = tab.doc.clone() else { return dismiss(s) };
        if link.src_page >= tab.view.layout.len() || link.dest_page >= doc.page_count() {
            return dismiss(s);
        }
        let pr = tab.view.layout.page_rect(link.src_page);
        let z = tab.view.layout.zoom;
        if !z.is_finite() || z <= 0.0 {
            return dismiss(s);
        }
        let rect = [
            pr.x0 + link.link_rect[0] * z - tab.view.scroll[0],
            pr.y0 + link.link_rect[1] * z - tab.view.scroll[1],
            pr.x0 + link.link_rect[2] * z - tab.view.scroll[0],
            pr.y0 + link.link_rect[3] * z - tab.view.scroll[1],
        ];
        if !rect.iter().all(|v| v.is_finite()) {
            return dismiss(s);
        }
        let camera = SourceCamera::of(&tab.view, viewport, scale);
        let key = PreviewKey {
            doc_id: doc.id(),
            layers: doc.layer_generation(),
            page: link.dest_page,
            top_q: quantize_top(link.dest_top),
            theme: tab.view.page_theme,
            max_card: [max_card[0] as u16, max_card[1] as u16],
            scale_q: (display_scale * 100.0).round() as u16,
        };
        (tab.id, doc, tab.view.page_theme, camera, rect, key)
    };

    // Moving the pointer across the same link rect keeps the preview (and its dwell timer) steady
    // without rebuilding or touching PDF page sizes.
    if let Some(active) = &mut s.link_preview.active
        && active.side == side
        && active.tab_id == tab_id
        && active.key == key
        && active.camera == camera
    {
        let moved_link = (0..4).any(|i| (active.link_rect[i] - link_rect[i]).abs() > 0.5);
        if moved_link {
            active.link_rect = link_rect;
            return active.ready.is_some();
        }
        return false;
    }

    let was_showing = s.link_preview.cancel_active();
    let due_at = tx.clock() + HOVER_DELAY;
    tx.wake_after(Duration::from_secs_f64(HOVER_DELAY));
    s.link_preview.active = Some(ActiveHover {
        side,
        tab_id,
        camera,
        link_rect,
        theme,
        key,
        pending: Some(PendingRender { due_at, doc, top: link.dest_top, max_card, display_scale }),
        ready: None,
        in_flight: None,
    });
    was_showing
}

/// Dismiss any active preview and cancel any in-flight render. Returns true if a visible preview
/// was removed.
pub fn dismiss(s: &mut App) -> bool {
    s.link_preview.cancel_active()
}

/// Pointer left pane `side`: dismiss only if the preview belongs to that pane.
pub fn on_pane_leave(s: &mut App, side: Option<usize>) -> bool {
    if s.link_preview.active.as_ref().is_some_and(|a| a.side == side) {
        s.link_preview.cancel_active()
    } else {
        false
    }
}

/// Dismiss an active preview if it belongs to `doc_id` (e.g. after layer visibility changes).
pub fn dismiss_doc(s: &mut App, doc_id: u64) {
    if s.link_preview.active.as_ref().is_some_and(|a| a.key.doc_id == doc_id) {
        s.link_preview.cancel_active();
    }
}

/// Release cached previews and cancel any active hover for a closed or replaced document.
pub fn forget_doc(s: &mut App, doc_id: u64) {
    s.link_preview.forget_doc(doc_id);
}

/// Resolve the tab, view, and viewport currently displayed in `side`.
fn pane_target(s: &App, side: Option<usize>) -> Option<(&crate::tab::Tab, &crate::tab::View, [f32; 2])> {
    if crate::split::shown(s) {
        let sp = s.split.as_ref()?;
        let side = side?;
        if sp.focus == side {
            let tab = s.tab()?;
            Some((tab, &tab.view, s.viewport))
        } else if crate::split::two(s) {
            let (tab, view) = crate::split::other_view(s)?;
            Some((tab, view, view.viewport))
        } else {
            None
        }
    } else {
        if side.is_some() {
            return None;
        }
        let tab = s.tab()?;
        Some((tab, &tab.view, s.viewport))
    }
}

/// Single validity check shared by `poll()` and `overlay()`: guarantees a stale preview can never
/// render even if view state, camera, theme, layers, or document changed before the next `poll()`.
fn active_valid(s: &App, active: &ActiveHover) -> Option<[f32; 2]> {
    if blocked(s) {
        return None;
    }
    let (tab, view, viewport) = pane_target(s, active.side)?;
    let ok = tab.id == active.tab_id
        && !tab.start
        && tab.error.is_none()
        && !tab.reading.shows()
        && !view.layout.is_empty()
        && !view.layout.arrange.grid()
        && view.pinch == 1.0
        && !view.notching()
        && !view.coasting()
        && view.bar_press.is_none()
        && view.bar_hover.is_none()
        && view.page_theme == active.theme
        && SourceCamera::of(view, viewport, s.scale) == active.camera
        && tab.doc.as_ref().is_some_and(|d| d.id() == active.key.doc_id && d.layer_generation() == active.key.layers);
    ok.then_some(viewport)
}

/// Drain finished async preview renders, validate the active hover against current app state, and
/// start a pending hover once its dwell delay has elapsed. Returns true when the visible view
/// changed.
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut results = Vec::new();
    if let Some(rx) = &s.link_preview.rx {
        while let Ok(res) = rx.try_recv() {
            results.push(res);
        }
    }
    let mut changed = false;
    for res in results {
        let matches_active = s.link_preview.active.as_ref().is_some_and(|a| a.key == res.key && a.in_flight.as_ref().is_some_and(|(seq, _)| *seq == res.seq));
        let Some(bm) = res.bitmap else {
            // Render failed or target was invalid: clear `in_flight` so the state never stalls.
            if matches_active && let Some(active) = &mut s.link_preview.active {
                active.in_flight = None;
            }
            continue;
        };
        // Discard results for documents that closed while the render was in flight.
        let doc_open = s.tabs.iter().any(|t| t.doc.as_ref().is_some_and(|d| d.id() == res.key.doc_id));
        if !doc_open {
            if matches_active && let Some(active) = &mut s.link_preview.active {
                active.in_flight = None;
            }
            continue;
        }
        let bytes = bm.data.len();
        let pixels = Pixels::from_rgba(bm.width, bm.height, bm.data);
        s.link_preview.cache_insert(res.key, pixels.clone(), bytes, bm.logical_size, bm.page_label.clone());
        if matches_active && let Some(active) = &mut s.link_preview.active {
            active.ready = Some(ReadyPreview { pixels, logical_size: bm.logical_size, page_label: bm.page_label });
            active.in_flight = None;
            changed = true;
        }
    }

    if let Some(active) = &s.link_preview.active
        && active_valid(s, active).is_none()
    {
        changed |= s.link_preview.cancel_active();
        return changed;
    }

    let due = s.link_preview.active.as_ref().and_then(|a| a.pending.as_ref().map(|p| (p.due_at, a.key, a.theme)));
    if let Some((due_at, key, theme)) = due {
        if now + TICK_EPS < due_at {
            tx.wake_after(Duration::from_secs_f64(due_at - now));
            return changed;
        }
        let Some(pending) = s.link_preview.active.as_mut().and_then(|a| a.pending.take()) else {
            return changed;
        };
        if let Some(ready) = s.link_preview.cache_get(&key) {
            if let Some(active) = &mut s.link_preview.active {
                active.ready = Some(ready);
                changed = true;
            }
            return changed;
        }
        let waker = s.waker.clone();
        s.link_preview.seq = s.link_preview.seq.wrapping_add(1);
        let seq = s.link_preview.seq;
        let cancel = CancelToken::new();
        if let Some(lane) = s.link_preview.ensure_worker(waker) {
            lane.send(RenderJob {
                seq,
                key,
                doc: pending.doc,
                page: key.page,
                top: pending.top,
                theme,
                max_card: pending.max_card,
                display_scale: pending.display_scale,
                cancel: cancel.clone(),
            });
            if let Some(active) = &mut s.link_preview.active {
                active.in_flight = Some((seq, cancel));
            }
        }
    }

    changed
}

struct PlacedCard {
    x: f32,
    y: f32,
    img_w: f32,
    img_h: f32,
}

/// Position a preview card near `link` inside `viewport`, strictly outside `link` (never covering
/// the hovered link trigger). Prefers full-size below, then above, then right/left; in compact
/// panes, scales down proportionally to fit the largest non-overlapping side or returns `None` if
/// no readable non-overlapping placement exists.
fn place_card(link: [f32; 4], img_size: [f32; 2], viewport: [f32; 2]) -> Option<PlacedCard> {
    let [vw, vh] = viewport;
    let [iw, ih] = img_size;
    if !vw.is_finite() || !vh.is_finite() || !iw.is_finite() || !ih.is_finite() || !link.iter().all(|v| v.is_finite()) {
        return None;
    }
    if vw <= 2.0 * EDGE_MARGIN || vh <= 2.0 * EDGE_MARGIN || iw < 1.0 || ih < 1.0 {
        return None;
    }
    let lx0 = link[0].clamp(0.0, vw);
    let ly0 = link[1].clamp(0.0, vh);
    let lx1 = link[2].clamp(lx0, vw);
    let ly1 = link[3].clamp(ly0, vh);

    let full_w = vw - 2.0 * EDGE_MARGIN;
    let full_h = vh - 2.0 * EDGE_MARGIN;
    let below_h = (vh - EDGE_MARGIN) - (ly1 + LINK_GAP);
    let above_h = (ly0 - LINK_GAP) - EDGE_MARGIN;
    let right_w = (vw - EDGE_MARGIN) - (lx1 + LINK_GAP);
    let left_w = (lx0 - LINK_GAP) - EDGE_MARGIN;

    let full_cw = iw + 2.0;
    let full_ch = ih + FOOTER_H + 2.0;

    let center_x = |cw: f32| ((lx0 + lx1) * 0.5 - cw * 0.5).clamp(EDGE_MARGIN, (vw - EDGE_MARGIN - cw).max(EDGE_MARGIN));
    let center_y = |ch: f32| ((ly0 + ly1) * 0.5 - ch * 0.5).clamp(EDGE_MARGIN, (vh - EDGE_MARGIN - ch).max(EDGE_MARGIN));

    if below_h >= full_ch && full_w >= full_cw {
        return Some(PlacedCard { x: center_x(full_cw).round(), y: (ly1 + LINK_GAP).round(), img_w: iw, img_h: ih });
    }
    if above_h >= full_ch && full_w >= full_cw {
        return Some(PlacedCard { x: center_x(full_cw).round(), y: (ly0 - LINK_GAP - full_ch).round(), img_w: iw, img_h: ih });
    }
    if right_w >= full_cw && full_h >= full_ch {
        return Some(PlacedCard { x: (lx1 + LINK_GAP).round(), y: center_y(full_ch).round(), img_w: iw, img_h: ih });
    }
    if left_w >= full_cw && full_h >= full_ch {
        return Some(PlacedCard { x: (lx0 - LINK_GAP - full_cw).round(), y: center_y(full_ch).round(), img_w: iw, img_h: ih });
    }

    // Compact pane or tall link: proportionally scale the image into the largest non-overlapping
    // side that still meets the minimum readable size, never overlapping the link rect.
    let fit_side = |avail_w: f32, avail_h: f32, place: &dyn Fn(f32, f32) -> (f32, f32)| -> Option<PlacedCard> {
        let aw = avail_w - 2.0;
        let ah = avail_h - FOOTER_H - 2.0;
        if aw < MIN_CARD_W || ah < MIN_CARD_H {
            return None;
        }
        let scale = (aw / iw).min(ah / ih).min(1.0);
        let sw = (iw * scale).floor();
        let sh = (ih * scale).floor();
        if sw < MIN_CARD_W || sh < MIN_CARD_H {
            return None;
        }
        let (x, y) = place(sw + 2.0, sh + FOOTER_H + 2.0);
        Some(PlacedCard { x: x.round(), y: y.round(), img_w: sw, img_h: sh })
    };

    let candidates = [
        fit_side(full_w, below_h, &|cw, _| (center_x(cw), ly1 + LINK_GAP)),
        fit_side(full_w, above_h, &|cw, ch| (center_x(cw), ly0 - LINK_GAP - ch)),
        fit_side(right_w, full_h, &|_, ch| (lx1 + LINK_GAP, center_y(ch))),
        fit_side(left_w, full_h, &|cw, ch| (lx0 - LINK_GAP - cw, center_y(ch))),
    ];
    candidates.into_iter().flatten().max_by(|a, b| (a.img_w * a.img_h).total_cmp(&(b.img_w * b.img_h)))
}

/// Floating link preview card for pane `side`, when a rendered bitmap is ready and valid.
/// Pointer-transparent (no pointer handlers) so it never blocks clicking the link.
pub fn overlay(s: &App, k: &Kit, side: Option<usize>) -> Option<El> {
    let active = s.link_preview.active.as_ref()?;
    if active.side != side {
        return None;
    }
    let viewport = active_valid(s, active)?;
    let ready = active.ready.as_ref()?;
    let placed = place_card(active.link_rect, ready.logical_size, viewport)?;

    let card_w = placed.img_w + 2.0;
    let c = &k.c;
    let [pr, pg, pb, _] = active.theme.paper();
    let paper = Color::srgb_u8(pr, pg, pb);
    let caption = format_caption(ready.page_label.as_deref(), active.key.page);

    let picture = el().key("link-preview-image").size(placed.img_w, placed.img_h).fill(paper).pixels(&ready.pixels);
    let footer = row()
        .key("link-preview-footer")
        .w(placed.img_w)
        .h(FOOTER_H)
        .px(10.0)
        .center_y()
        .fill(c.bg_base)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(text(caption).font(k.ty.small.features(crate::chrome::TNUM)).color(c.text_muted).single_line().truncate());

    let inner = col().w(placed.img_w).radius((k.radius.md - 1.0).max(0.0)).clip_soft(0.0).child(picture).child(footer);
    let card = col()
        .key("link-preview")
        .absolute(placed.x, placed.y)
        .unmirrored()
        .w(card_w)
        // Rune's border takes no layout space and paints before children; inset by 1 pt so the
        // opaque image and footer don't cover the ring and the card height matches place_card.
        .padding(1.0)
        .radius(k.radius.md)
        .fill(paper)
        .border(1.0, c.border_base)
        .a11y_hidden()
        .child(inner);

    Some(k.elevate(card, &k.elevation.floating))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn place_card_clamps_to_viewport_edges_and_never_covers_link() {
        let vp = [800.0, 600.0];
        let img = [360.0, 220.0];
        let links = [
            [0.0, 0.0, 60.0, 18.0],       // top-left corner
            [740.0, 0.0, 800.0, 18.0],    // top-right corner
            [0.0, 582.0, 60.0, 600.0],    // bottom-left corner
            [740.0, 582.0, 800.0, 600.0], // bottom-right corner
            [350.0, 280.0, 450.0, 320.0], // center (must pick a side that fits)
            [10.0, 10.0, 80.0, 590.0],    // full-height left edge (places right)
            [720.0, 10.0, 790.0, 590.0],  // full-height right edge (places left)
            [-40.0, 200.0, 30.0, 220.0],  // partially clipped off left edge
            [770.0, 200.0, 860.0, 220.0], // partially clipped off right edge
        ];
        for link in links {
            let p = place_card(link, img, vp).unwrap_or_else(|| panic!("expected placement for {link:?}"));
            let (cw, ch) = (p.img_w + 2.0, p.img_h + FOOTER_H + 2.0);
            assert!(p.x >= 0.0 && p.y >= 0.0 && p.x + cw <= vp[0] && p.y + ch <= vp[1], "clipped for {link:?}: ({}, {}, {cw}, {ch})", p.x, p.y);
            let overlaps = p.x < link[2] && p.x + cw > link[0] && p.y < link[3] && p.y + ch > link[1];
            assert!(!overlaps, "overlaps {link:?}: ({}, {}, {cw}, {ch})", p.x, p.y);
        }
        // A link covering the entire pane or a non-finite rect is suppressed rather than clipped.
        assert!(place_card([0.0, 0.0, 800.0, 600.0], img, vp).is_none());
        assert!(place_card([f32::NAN, 0.0, 10.0, 10.0], img, vp).is_none());
    }
}
