//! Hover preview card for internal PDF links (`LinkTarget::Page`): the part of the destination
//! page the link is about, at a size it can be read at, without delaying clicks or blocking the
//! UI thread. The pointer can go into the card, where a wheel or a drag moves the page, Ctrl/Cmd
//! and the wheel (or a pinch, or − and +) zooms it, and a click goes there.
//!
//! Zooming and moving are the ways to see more, rather than a handle to resize the card with: a
//! corner to drag would be chrome on every hover, for a card that is gone a moment later.
//!
//! Renders run off the UI thread on a latest-wins lane (`Lane::latest`) using the direct render
//! path (`display_list = false`) so `CancelToken` cancels mid-interpretation without churning
//! the global display-list cache. Per `DESIGN.md`, nothing is mounted until the rendered bitmap
//! is ready (no placeholder flash), and the card appears complete on the next frame without
//! covering the hovered link.
//!
//! Desktop and Web only: iOS and Android are touch-first with no pointer hover (see docs/plans.md).

use crate::app::App;
use crate::background::Lane;
use reader_core::{CancelToken, DestFrame, DestPlace, Document, NotePreview, PageTheme, PixelRect, RenderRequest, Size};
use reader_i18n::t;
use rune::{Color, Cursor, Direction, Drag, El, Live, MagnifyEvent, OverscrollBehavior, Phase, Pixels, ScrollSpec, Tx, WheelEvent, col, el, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit, ScrollBar};
use rune_theme_opencode::icons as ic;
use std::collections::VecDeque;
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// The card's picture takes this much of the pane, between a size worth reading in and one that
/// leaves the page behind it in view, display points.
const CARD_PART: [f32; 2] = [0.5, 0.45];
const CARD_LEAST: [f32; 2] = [480.0, 240.0];
const CARD_MOST: [f32; 2] = [760.0, 440.0];
/// Smaller than this it isn't worth showing.
const MIN_CARD_W: f32 = 200.0;
const MIN_CARD_H: f32 = 80.0;
/// The height a card may have goes in steps of this, so links on nearby lines share a preview.
const CARD_STEP: f32 = 20.0;
/// Page left and right of the destination's column, page points.
const SIDE_PT: f32 = 12.0;
/// Text no smaller than this by default, display points, even where the column doesn't fit.
const LEGIBLE: f32 = 9.0;
/// By default no larger than the reader's own zoom, or this when the page is zoomed out.
const COMFORTABLE_ZOOM: f32 = 1.25;
/// The closest the reader can zoom in (these are the zooms people see: without the system's text
/// size, which the app's own points grow by), and what one press of − or + does.
const MAX_ZOOM: f32 = 8.0;
const ZOOM_STEP: f32 = 1.25;
/// Pixels of one preview bitmap, at most (12 MB): a card of the largest size at 2× is 1.3 M, and
/// the rest is page around it, so moving a little needs no render. A larger one (3×) is rendered
/// at the scale that fits. The browser renders on the page's own thread, so less at a time.
const MAX_PX: f64 = if cfg!(target_arch = "wasm32") { 2_000_000.0 } else { 3_000_000.0 };
/// Page rendered around what the card shows, as a part of the card on each side: this much where
/// there are pixels for it, never less than the second, and more is rendered once only the third
/// is left.
const AROUND: f64 = 0.4;
const AROUND_LEAST: f64 = 0.15;
const AROUND_LEFT: f64 = 0.05;
/// Zooming renders once the zoom has rested this long; until then the last bitmap is scaled.
const ZOOM_SETTLE: f64 = 0.1;
/// How long a notched wheel's step glides, as over the pages.
const NOTCH_GLIDE: f64 = 0.24;
/// Height of the footer inside the card, and its controls' inset.
const FOOTER_H: f32 = 32.0;
const FOOTER_INSET: f32 = 4.0;
/// Minimum distance from pane edges and from the hovered link rect.
const EDGE_MARGIN: f32 = 10.0;
const LINK_GAP: f32 = 8.0;
/// A press that travels no further than this is a click.
const CLICK_SLOP: f32 = 4.0;
/// Hover dwell before showing or rendering a preview card, matching Rune's default hover-card
/// open delay (300 ms) so sweeping across a table of contents or citations never flashes cards
/// or schedules main-thread renders on the single-threaded browser build.
const HOVER_DELAY: f64 = 0.3;
/// How long a card stays once the pointer has left its link or the card: enough to cross
/// `LINK_GAP`, and the lines a card above or beside the link leaves between.
const LEAVE_GRACE: f64 = 0.22;
/// Tolerance in seconds when comparing the frame clock against `due_at` (matches Rune's tooltip).
const TICK_EPS: f64 = 1e-3;
/// Scroll quiet window matching `nav::hover`.
const WHEEL_GUARD: Duration = Duration::from_millis(250);
/// Bounded LRU cache of previews as they open: enough for instant re-hovers (4 of the largest at
/// 2×, 16 at 1×) while keeping memory tightly capped. What moving and zooming renders isn't kept.
const CACHE_MAX_ENTRIES: usize = 16;
const CACHE_MAX_BYTES: usize = 24 << 20;
/// A note preview card: about 300 points wide and at most 440 high including its footer.
const NOTE_W: f32 = 300.0;
const NOTE_MIN_H: f32 = 80.0;
const NOTE_MAX_H: f32 = 440.0;
const NOTE_PAD: f32 = 12.0;

/// Copyable summary of a hovered internal link passed from `nav::hover` without cloning
/// `LinkTarget` or querying destination page sizes on the UI thread.
#[derive(Clone, Copy, Debug)]
pub struct InternalLink {
    pub src_page: usize,
    /// Its place in the source page's links, for note previews.
    pub link_index: usize,
    pub link_rect: [f32; 4],
    pub dest_page: usize,
    pub dest_top: Option<f32>,
    pub dest_place: DestPlace,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
struct PreviewKey {
    doc_id: u64,
    layers: u64,
    page: usize,
    link_index: usize,
    /// The destination's top, left and rectangle in whole points (`u32::MAX` where it has none).
    dest: [u32; 6],
    theme: PageTheme,
    /// The largest picture there is room for, in whole display points.
    room: [u16; 2],
    /// Display scale, the reader's zoom and the system's text size, in hundredths.
    scale_q: u16,
    zoom_q: u16,
    ui_q: u16,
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

/// What the card shows of its page.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Camera {
    page: Size,
    /// The picture's size, display points.
    card: [f32; 2],
    /// Display points per page point.
    zoom: f32,
    /// The page point at the picture's top left.
    at: [f32; 2],
    /// Zoomed out and in the furthest.
    zooms: [f32; 2],
}

impl Camera {
    /// The view a preview opens with, in at most `room`: the destination's column across the
    /// card, no larger than the page is being read at (`reading`) and no smaller than its text
    /// can be read at. `ui` is the system's text size. The card is no larger than what it shows.
    fn open(page: Size, frame: &DestFrame, room: [f32; 2], reading: f32, ui: f32) -> Option<Camera> {
        if !(page.w.is_finite() && page.h.is_finite()) || page.w < 1.0 || page.h < 1.0 {
            return None;
        }
        let x0 = (frame.x[0] - SIDE_PT).max(0.0);
        let width = ((frame.x[1] + SIDE_PT).min(page.w) - x0).max(8.0);
        let most = reading.clamp(COMFORTABLE_ZOOM / ui, MAX_ZOOM / ui);
        let least = frame.text.map_or(0.0, |size| LEGIBLE / ui / size.max(1.0)).min(most);
        // What has a height of its own (a figure, a rectangle) is seen whole where it can be read.
        let fits = frame.height.map_or(f32::MAX, |h| room[1] / h.max(1.0));
        let zoom = (room[0] / width).min(fits).min(most).max(least);
        if !zoom.is_finite() || zoom <= 0.0 {
            return None;
        }
        let height = frame.height.unwrap_or(page.h).min(page.h);
        let card = [(width * zoom).clamp(MIN_CARD_W, room[0]).round(), (height * zoom).clamp(MIN_CARD_H, room[1]).round()];
        let mut camera = Camera { page, card, zoom, at: [x0, frame.y], zooms: [zoom.min(card[0] / page.w), MAX_ZOOM / ui] };
        let span = camera.span();
        // Text wider than the card starts where it's read from.
        if frame.rtl && span[0] < width {
            camera.at[0] = x0 + width - span[0];
        }
        // As much of a figure as fits over its caption, rather than its top without it.
        if let Some(end) = frame.end {
            camera.at[1] = camera.at[1].max(end - span[1]);
        }
        // A page out of all proportion has no zoom that numbers this size can hold.
        if !span.iter().chain(&camera.at).all(|v| v.is_finite()) {
            return None;
        }
        camera.settle();
        Some(camera)
    }

    /// The page points the card spans.
    fn span(&self) -> [f32; 2] {
        [self.card[0] / self.zoom, self.card[1] / self.zoom]
    }

    /// Keeps the card on its page; a page smaller than the card sits in its middle.
    fn settle(&mut self) {
        let span = self.span();
        for (i, side) in [self.page.w, self.page.h].into_iter().enumerate() {
            let over = side - span[i];
            self.at[i] = if over > 0.0 { self.at[i].clamp(0.0, over) } else { over * 0.5 };
        }
    }

    /// The page follows the fingers by `d` display points. True when it moved.
    fn pan(&mut self, d: [f32; 2]) -> bool {
        let was = self.at;
        for (at, d) in self.at.iter_mut().zip(d) {
            *at -= if d.is_finite() { d / self.zoom } else { 0.0 };
        }
        self.settle();
        was != self.at
    }

    /// Zooms by `factor` about the picture's point `about`. True when it changed.
    fn zoom_by(&mut self, factor: f32, about: [f32; 2]) -> bool {
        let to = (self.zoom * factor).clamp(self.zooms[0], self.zooms[1]);
        if !to.is_finite() || !about.iter().all(|v| v.is_finite()) || (to - self.zoom).abs() < 1e-4 {
            return false;
        }
        for (at, p) in self.at.iter_mut().zip(about) {
            *at += p / self.zoom - p / to;
        }
        self.zoom = to;
        self.settle();
        true
    }
}

/// A part of the page to render: `rect` in pixels of the whole page at `scale` pixels a point.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Crop {
    scale: f32,
    rect: PixelRect,
}

impl Crop {
    /// What `camera` shows on a display of `display_scale`, and up to `around` of the card's size
    /// on each side of it, in at most `MAX_PX` pixels.
    fn of(camera: &Camera, display_scale: f32, around: f64) -> Option<Crop> {
        let page = camera.page;
        let span = camera.span().map(f64::from);
        let seen = [span[0], span[1]].into_iter().zip([page.w, page.h]).map(|(s, p)| (s * (1.0 + 2.0 * AROUND_LEAST)).min(f64::from(p))).product::<f64>();
        let scale = f64::from(camera.zoom) * f64::from(display_scale);
        let fits = (MAX_PX / seen.max(1e-6)).sqrt();
        // The whole page's pixel size stays far from `u32`'s end on absurdly long pages.
        let whole = f64::from(u32::MAX / 4) / f64::from(page.w.max(page.h));
        let scale = scale.min(fits).min(whole) as f32;
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let (fw, fh) = RenderRequest::full_pixels(page, scale);
        let mut around = around;
        loop {
            let side = |i: usize, full: u32| {
                let px = f64::from(scale);
                let from: f64 = ((f64::from(camera.at[i]) - around * span[i]) * px).floor().clamp(0.0, f64::from(full));
                let to = ((f64::from(camera.at[i]) + (1.0 + around) * span[i]) * px).ceil().clamp(from, f64::from(full));
                (from as u32, (to - from) as u32)
            };
            if !span.iter().chain(&camera.at.map(f64::from)).all(|v| v.is_finite()) {
                return None;
            }
            let ((x, w), (y, h)) = (side(0, fw), side(1, fh));
            if w == 0 || h == 0 {
                return None;
            }
            // Rounding out to whole pixels may go over by a row and a column.
            if around <= AROUND_LEAST || f64::from(w) * f64::from(h) <= MAX_PX {
                return RenderRequest::fits(w, h).then_some(Crop { scale, rect: PixelRect::new(x, y, w, h) });
            }
            around = (around * 0.75).max(AROUND_LEAST);
        }
    }

    /// Its place on the page, `[x, y, w, h]` in page points.
    fn on_page(&self) -> [f32; 4] {
        [self.rect.x, self.rect.y, self.rect.w, self.rect.h].map(|v| v as f32 / self.scale)
    }

    /// Whether it still does for `camera`: as sharp as a render now would be, with page left
    /// around what the card shows unless the page ends there.
    fn serves(&self, camera: &Camera, display_scale: f32) -> bool {
        let Some(now) = Crop::of(camera, display_scale, 0.0) else { return true };
        if (self.scale / now.scale - 1.0).abs() > 0.005 {
            return false;
        }
        // In page points: the two scales differ by a little.
        let (have, span) = (self.on_page(), camera.span());
        [camera.page.w, camera.page.h].into_iter().enumerate().all(|(i, full)| {
            let spare = span[i] * AROUND_LEFT as f32;
            let px = 1.0 / self.scale;
            let (from, to) = (camera.at[i].max(0.0), (camera.at[i] + span[i]).min(full));
            (have[i] <= 0.0 || have[i] + spare <= from) && (have[i] + have[i + 2] + px >= full || have[i] + have[i + 2] >= to + spare)
        })
    }
}

/// A rendered part of the page.
#[derive(Clone)]
struct Shot {
    pixels: Pixels,
    crop: Crop,
}

/// A notched mouse wheel's step on its way, as the pages' (DESIGN.md: approved exception): page
/// points from and to, since `start` on the frame clock.
struct Glide {
    start: f64,
    from: [f32; 2],
    to: [f32; 2],
}
/// A preview as it opens.
#[derive(Clone)]
struct Opened {
    shot: Shot,
    camera: Camera,
    /// Raw PDF `/PageLabels` label (formatted at view time so live locale switches take effect
    /// immediately).
    page_label: Option<String>,
}

struct Ready {
    shot: Shot,
    camera: Camera,
    /// As it opened: where the zoom's percentage goes back to.
    home: Camera,
    page_label: Option<String>,
    /// The bitmap's place in the card, moved without building the view again.
    offset: Live<[f32; 2]>,
    display_scale: f32,
    /// The pointer has been in the card, or moved it: page around what it shows is rendered too.
    entered: bool,
    /// When the zoom has rested.
    settled_at: Option<f64>,
    /// The last render failed; tried again once the view changes.
    failed: bool,
    dragging: bool,
    glide: Option<Glide>,
}

impl Ready {
    fn new(o: Opened, display_scale: f32) -> Self {
        let ready = Self { shot: o.shot, camera: o.camera, home: o.camera, page_label: o.page_label, offset: Live::new([0.0, 0.0]), display_scale, entered: false, settled_at: None, failed: false, dragging: false, glide: None };
        ready.place();
        ready
    }

    /// Puts the bitmap where the camera has it, on a whole device pixel so text stays crisp.
    fn place(&self) {
        let r = self.shot.crop.on_page();
        let snap = |v: f32| (v * self.display_scale).round() / self.display_scale;
        self.offset.snap([0, 1].map(|i| snap((r[i] - self.camera.at[i]) * self.camera.zoom)));
    }

    /// A notched wheel's step by `d` display points: a quarter of the way now, the rest gliding.
    fn notch(&mut self, d: [f32; 2], now: f64) -> bool {
        let from = self.camera.at;
        let mut to = self.camera;
        // On from where the last step was going, unless this one turns back.
        if let Some(g) = self.glide.take() {
            for i in 0..2 {
                if (g.to[i] - from[i]) * d[i] <= 0.0 {
                    to.at[i] = g.to[i];
                }
            }
        }
        to.pan(d);
        let to = to.at;
        if to == from {
            return false;
        }
        self.camera.at = [0, 1].map(|i| from[i] + (to[i] - from[i]) * 0.25);
        self.glide = Some(Glide { start: now, from: self.camera.at, to });
        true
    }

    /// One frame of it.
    fn glide(&mut self, now: f64) {
        let Some(g) = &self.glide else { return };
        let elapsed = now - g.start;
        if elapsed >= NOTCH_GLIDE {
            self.camera.at = g.to;
            self.glide = None;
        } else {
            self.camera.at = [0, 1].map(|i| rune::WheelCurve::FAST_START_SPRING.sample(g.from[i], 0.0, g.to[i], elapsed.max(0.0) as f32).0);
        }
        self.place();
    }

    fn stale(&self) -> bool {
        self.entered
            && !self.failed
            && !self.shot.crop.serves(&self.camera, self.display_scale)
            // A card so dense that there are no pixels for page around it is as good as it gets.
            && Crop::of(&self.camera, self.display_scale, AROUND) != Some(self.shot.crop)
    }
}

/// What a render is for.
enum Work {
    /// A link's preview: where to look, then that.
    Open { key: PreviewKey, top: Option<f32>, place: DestPlace, room: [f32; 2], reading: f32, ui: f32 },
    /// More of an open preview's page, or closer.
    More(Camera),
}

struct RenderJob {
    seq: u64,
    doc: Document,
    page: usize,
    src_page: usize,
    theme: PageTheme,
    display_scale: f32,
    cancel: CancelToken,
    work: Work,
}

enum Outcome {
    Note(NotePreview),
    /// `None` on render failure or invalid dimensions so `poll()` always clears `in_flight`.
    Bitmap(Option<(Bitmap, Camera, Option<String>)>),
}

struct RenderResult {
    seq: u64,
    /// The preview it opens, to keep it by.
    key: Option<PreviewKey>,
    outcome: Outcome,
}

struct Bitmap {
    size: [u32; 2],
    data: Vec<u8>,
    crop: Crop,
}

struct PendingRender {
    /// Frame-clock deadline (`tx.clock() + HOVER_DELAY`) before cache lookup or render dispatch.
    due_at: f64,
    work: Work,
}

struct ActiveHover {
    /// Pane that owns the hovered link (`None`: single pane; `Some(0 | 1)`: split pane).
    side: Option<usize>,
    /// Tab id of the hovered pane, guarding against tab switches and closes.
    tab_id: u64,
    /// Source view camera when hover was captured.
    source: SourceCamera,
    /// Hovered link rectangle in pane-local view points `[x0, y0, x1, y1]`.
    link_rect: [f32; 4],
    link: InternalLink,
    doc: Document,
    display_scale: f32,
    key: PreviewKey,
    /// Waiting for `HOVER_DELAY` before showing a cached preview or dispatching a render job.
    pending: Option<PendingRender>,
    /// A note's text preview, shown instead of a page bitmap when the link names a note.
    note: Option<NotePreview>,
    /// Present only once the bitmap has landed (from cache or worker).
    ready: Option<Ready>,
    /// Currently running render job, cancelled if the hover moves or clears.
    in_flight: Option<(u64, CancelToken)>,
    /// The pointer is in the card.
    over_card: bool,
    /// The pointer is on neither the link nor the card: when the card goes.
    leave_at: Option<f64>,
}

impl ActiveHover {
    fn cancel_render(&mut self) {
        if let Some((_, cancel)) = self.in_flight.take() {
            cancel.cancel();
        }
    }

    fn shown(&self) -> bool {
        self.ready.is_some() || self.note.is_some()
    }
}

#[derive(Default)]
pub struct State {
    lane: Option<Lane<RenderJob>>,
    rx: Option<Receiver<RenderResult>>,
    seq: u64,
    active: Option<ActiveHover>,
    /// Another link the pointer is over while a card is still up: it takes over when that goes,
    /// so links crossed on the way into the card don't take it away.
    next: Option<Box<ActiveHover>>,
    /// The link whose card Esc closed, until the pointer leaves it.
    closed: Option<LinkId>,
    /// Where the card was last laid out in the window, `[x, y, w, h]`.
    card_at: [f32; 4],
    cache: VecDeque<(PreviewKey, Opened)>,
    cache_bytes: usize,
}

/// A link where it's shown: its pane, tab, page and rectangle.
type LinkId = (Option<usize>, u64, usize, [u32; 4]);

fn bytes_of(o: &Opened) -> usize {
    (o.shot.crop.rect.w as usize).saturating_mul(o.shot.crop.rect.h as usize).saturating_mul(4)
}

impl State {
    fn cache_get(&mut self, key: &PreviewKey) -> Option<Opened> {
        let pos = self.cache.iter().position(|(k, _)| k == key)?;
        let entry = self.cache.remove(pos)?;
        let opened = entry.1.clone();
        self.cache.push_back(entry);
        Some(opened)
    }

    fn cache_insert(&mut self, key: PreviewKey, opened: Opened) {
        let bytes = bytes_of(&opened);
        if bytes == 0 || bytes > CACHE_MAX_BYTES {
            return;
        }
        if let Some(pos) = self.cache.iter().position(|(k, _)| *k == key)
            && let Some((_, old)) = self.cache.remove(pos)
        {
            self.cache_bytes = self.cache_bytes.saturating_sub(bytes_of(&old));
        }
        while !self.cache.is_empty() && (self.cache.len() >= CACHE_MAX_ENTRIES || self.cache_bytes + bytes > CACHE_MAX_BYTES) {
            if let Some((_, evicted)) = self.cache.pop_front() {
                self.cache_bytes = self.cache_bytes.saturating_sub(bytes_of(&evicted));
            }
        }
        self.cache_bytes += bytes;
        self.cache.push_back((key, opened));
    }

    fn cancel_active(&mut self) -> bool {
        self.next = None;
        let Some(mut active) = self.active.take() else { return false };
        active.cancel_render();
        active.shown()
    }

    /// Release cached previews and cancel any active hover for a closed or replaced document.
    pub fn forget_doc(&mut self, doc_id: u64) {
        if self.next.as_ref().is_some_and(|a| a.key.doc_id == doc_id) {
            self.next = None;
        }
        if self.active.as_ref().is_some_and(|a| a.key.doc_id == doc_id) {
            self.cancel_active();
        }
        let mut i = 0;
        while i < self.cache.len() {
            if self.cache[i].0.doc_id == doc_id {
                if let Some((_, removed)) = self.cache.remove(i) {
                    self.cache_bytes = self.cache_bytes.saturating_sub(bytes_of(&removed));
                }
            } else {
                i += 1;
            }
        }
    }

    /// Drop cached previews while no card is active or waiting to show.
    pub fn trim_cache(&mut self) {
        if self.active.is_none() && self.next.is_none() {
            self.cache.clear();
            self.cache_bytes = 0;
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
                let outcome = render_job(&job);
                // Release per-thread decoded page streams and font caches so the preview worker
                // doesn't pin heavy page data after the render finishes.
                // Without threads these are the pages' own.
                #[cfg(feature = "threads")]
                reader_core::trim_thread_caches();
                if job.cancel.is_cancelled() {
                    return true;
                }
                let key = match &job.work {
                    Work::Open { key, .. } => Some(*key),
                    Work::More(_) => None,
                };
                // Always send a completion message for non-cancelled jobs (even when a bitmap is
                // `None`) so `poll()` clears `active.in_flight` instead of staying stuck.
                if tx.send(RenderResult { seq: job.seq, key, outcome }).is_err() {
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

    /// Sends the active hover's next render.
    fn render(&mut self, work: Work, waker: Option<rune::Waker>) {
        self.seq = self.seq.wrapping_add(1);
        let seq = self.seq;
        let cancel = CancelToken::new();
        let Some(active) = &mut self.active else { return };
        active.cancel_render();
        let job = RenderJob { seq, doc: active.doc.clone(), page: active.key.page, src_page: active.link.src_page, theme: active.key.theme, display_scale: active.display_scale, cancel: cancel.clone(), work };
        if let Some(lane) = self.ensure_worker(waker) {
            lane.send(job);
            if let Some(active) = &mut self.active {
                active.in_flight = Some((seq, cancel));
            }
        }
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

    /// Whether what the card shows still waits for its render.
    #[cfg(test)]
    pub(crate) fn unsettled(&self) -> bool {
        self.active.as_ref().is_some_and(|a| a.in_flight.is_some() || a.ready.as_ref().is_some_and(Ready::stale))
    }

    /// Current formatted preview caption text, if a preview is ready.
    #[cfg(test)]
    pub(crate) fn caption(&self) -> Option<String> {
        let active = self.active.as_ref()?;
        let ready = active.ready.as_ref()?;
        Some(caption(ready.page_label.as_deref(), active.key.page))
    }

    /// The card's zoom, the page point at its top left, and its bitmap's pixels.
    #[cfg(test)]
    pub(crate) fn seen(&self) -> Option<(f32, [f32; 2], [u32; 2])> {
        let ready = self.active.as_ref()?.ready.as_ref()?;
        Some((ready.camera.zoom, ready.camera.at, [ready.shot.crop.rect.w, ready.shot.crop.rect.h]))
    }

    /// Number of entries currently cached, and their bytes.
    #[cfg(test)]
    pub(crate) fn cached(&self) -> (usize, usize) {
        (self.cache.len(), self.cache_bytes)
    }
}

/// The footer's action: the destination page's label (`doc.page_label(page)` when defined, else
/// its 1-based number).
fn caption(label: Option<&str>, page: usize) -> String {
    match label {
        Some(label) => t::mobile_go_to_page_number(label),
        None => t::mobile_go_to_page_number(page + 1),
    }
}

/// Whether any mode, tool, menu, popover, dialog, or focus state suppresses link hover previews.
fn blocked(s: &App) -> bool {
    let platform_blocked = {
        #[cfg(all(feature = "agents", not(feature = "mas")))]
        let agents = s.agents.connect.is_some();
        #[cfg(not(all(feature = "agents", not(feature = "mas"))))]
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
        || crate::book_style::popover_open(s)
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
        || crate::rename::dialog_open(s)
        || crate::print::dialog_open(s)
        || crate::js::dialog_open(s)
        || s.pending_gotor.is_some()
        || crate::synctex::dialog_open(s)
}

/// The largest picture there is room for beside `link` in `viewport`, or `None` when the pane
/// is too small to host a readable preview clear of the link.
fn card_room(link: [f32; 4], viewport: [f32; 2]) -> Option<[f32; 2]> {
    let sides = Sides::of(link, viewport)?;
    let want = [0, 1].map(|i| (viewport[i] * CARD_PART[i]).clamp(CARD_LEAST[i], CARD_MOST[i]));
    let fit = |w: f32, h: f32| {
        let (w, h) = ((w - 2.0).min(want[0]).floor(), (h - FOOTER_H - 2.0).min(want[1]));
        let h = (h / CARD_STEP).floor() * CARD_STEP;
        (w >= MIN_CARD_W && h >= MIN_CARD_H).then_some([w, h])
    };
    // Over or under the link when either has the height; else the side with more room.
    let stacked = fit(sides.full[0], sides.below.max(sides.above));
    let beside = fit(sides.right.max(sides.left), sides.full[1]);
    let area = |r: &[f32; 2]| r[0] * r[1];
    match (stacked, beside) {
        (Some(a), Some(b)) if area(&b) > 1.5 * area(&a) => Some(b),
        (a, b) => a.or(b),
    }
}

/// The room around a link in its pane, edges and gap taken off.
struct Sides {
    link: [f32; 4],
    full: [f32; 2],
    below: f32,
    above: f32,
    right: f32,
    left: f32,
}

impl Sides {
    fn of(link: [f32; 4], viewport: [f32; 2]) -> Option<Sides> {
        let [vw, vh] = viewport;
        if !vw.is_finite() || !vh.is_finite() || !link.iter().all(|v| v.is_finite()) || vw <= 2.0 * EDGE_MARGIN || vh <= 2.0 * EDGE_MARGIN {
            return None;
        }
        let (x0, y0) = (link[0].clamp(0.0, vw), link[1].clamp(0.0, vh));
        let (x1, y1) = (link[2].clamp(x0, vw), link[3].clamp(y0, vh));
        Some(Sides {
            link: [x0, y0, x1, y1],
            full: [vw - 2.0 * EDGE_MARGIN, vh - 2.0 * EDGE_MARGIN],
            below: vh - EDGE_MARGIN - y1 - LINK_GAP,
            above: y0 - LINK_GAP - EDGE_MARGIN,
            right: vw - EDGE_MARGIN - x1 - LINK_GAP,
            left: x0 - LINK_GAP - EDGE_MARGIN,
        })
    }
}

/// Where a card with a picture of size `card` goes in `viewport`: under `link`, else over it,
/// else to its right or left, never on it.
fn place_card(link: [f32; 4], card: [f32; 2], viewport: [f32; 2]) -> Option<[f32; 2]> {
    let s = Sides::of(link, viewport)?;
    let (w, h) = (card[0] + 2.0, card[1] + FOOTER_H + 2.0);
    let [x0, y0, x1, y1] = s.link;
    let middle = |a: f32, b: f32, size: f32, full: f32| ((a + b - size) * 0.5).clamp(EDGE_MARGIN, (EDGE_MARGIN + full - size).max(EDGE_MARGIN)).round();
    // Rounded away from the pane's edges.
    let at = if w <= s.full[0] && h <= s.below {
        [middle(x0, x1, w, s.full[0]), (y1 + LINK_GAP).floor()]
    } else if w <= s.full[0] && h <= s.above {
        [middle(x0, x1, w, s.full[0]), (y0 - LINK_GAP - h).ceil()]
    } else if h <= s.full[1] && w <= s.right {
        [(x1 + LINK_GAP).floor(), middle(y0, y1, h, s.full[1])]
    } else if h <= s.full[1] && w <= s.left {
        [(x0 - LINK_GAP - w).ceil(), middle(y0, y1, h, s.full[1])]
    } else {
        return None;
    };
    Some(at)
}

fn quantize(v: Option<f32>) -> u32 {
    match v {
        Some(v) if v.is_finite() => v.clamp(0.0, 1_000_000.0).round() as u32,
        _ => u32::MAX,
    }
}

/// Finds what to show, for a link's preview, on the worker thread: a note's own words, or its
/// rendered page.
fn render_job(job: &RenderJob) -> Outcome {
    if job.cancel.is_cancelled() {
        return Outcome::Bitmap(None);
    }
    if let Work::Open { key, .. } = &job.work
        && let Some(note) = job.doc.note_preview(job.src_page, key.link_index)
    {
        return Outcome::Note(note);
    }
    Outcome::Bitmap(render_bitmap(job))
}

fn render_bitmap(job: &RenderJob) -> Option<(Bitmap, Camera, Option<String>)> {
    if job.page >= job.doc.page_count() || job.cancel.is_cancelled() {
        return None;
    }
    let (camera, around, label) = match &job.work {
        Work::Open { top, place, room, reading, ui, .. } => {
            let frame = job.doc.dest_frame(job.page, *top, *place).ok()?;
            // Just what the card shows: it's up sooner, and most cards are never gone into.
            (Camera::open(job.doc.page_size(job.page).ok()?, &frame, *room, *reading, *ui)?, 0.0, job.doc.page_label(job.page))
        }
        Work::More(camera) => (*camera, AROUND, None),
    };
    let crop = Crop::of(&camera, job.display_scale, around)?;
    if job.cancel.is_cancelled() {
        return None;
    }
    let mut req = RenderRequest::page(job.page, crop.scale).region(crop.rect);
    req.theme = job.theme;
    req.no_zoom = false;
    // Render directly rather than recording into the global display-list cache: full-page
    // recording doesn't take `CancelToken` and would stall cancellation on dense pages and churn
    // the viewer's cached display lists.
    req.display_list = false;
    req.provisional_ok = false;

    let bitmap = job.doc.render(&req, &job.cancel).ok()?;
    if job.cancel.is_cancelled() || (bitmap.width, bitmap.height) != (crop.rect.w, crop.rect.h) {
        return None;
    }
    let expected = (bitmap.width as usize).checked_mul(bitmap.height as usize)?.checked_mul(4)?;
    if bitmap.data.len() != expected {
        return None;
    }
    Some((Bitmap { size: [bitmap.width, bitmap.height], data: bitmap.data, crop }, camera, label))
}

/// Update hover preview state from `nav::hover` (called inside `split::route`, so `s.tab()` and
/// `s.viewport` belong to the pane on `side`). Returns true when the visible view changed.
pub fn hover(s: &mut App, side: Option<usize>, hovered: Option<InternalLink>, pressing: bool, tx: &mut Tx) -> bool {
    // The pages hear the pointer only off the card, and before the card hears it left.
    if let Some(active) = &mut s.link_preview.active {
        if active.over_card && pressing {
            return false;
        }
        active.over_card = false;
    }
    if pressing || blocked(s) {
        return dismiss(s);
    }
    let Some(link) = hovered else {
        s.link_preview.closed = None;
        return leave(s, tx);
    };
    if !link.link_rect.iter().all(|v| v.is_finite()) {
        return dismiss(s);
    }
    if let Some(closed) = s.link_preview.closed {
        if s.tab().is_some_and(|t| closed == link_id(side, t.id, &link)) {
            return dismiss(s);
        }
        s.link_preview.closed = None;
    }
    let viewport = s.viewport;
    let scale = s.scale;
    let ui = crate::app::sanitize_text_scale(s.text_scale);
    let display_scale = if scale.is_finite() && scale > 0.0 { scale.clamp(0.5, 4.0) } else { 1.0 };

    let hover = {
        let Some(tab) = s.tab() else { return dismiss(s) };
        if tab.start
            || tab.error.is_some()
            || tab.reading.shows()
            || tab.view.layout.is_empty()
            || tab.view.layout.arrange.grid()
            || tab.view.pinch != 1.0
            || tab.view.notching()
            || tab.view.coasting()
            || tab.view.key_scrolling()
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
        let Some(room) = card_room(rect, viewport) else { return dismiss(s) };
        let [x0, y0, x1, y1] = link.dest_place.area.map_or([None; 4], |a| a.map(Some));
        let key = PreviewKey {
            doc_id: doc.id(),
            layers: doc.layer_generation(),
            page: link.dest_page,
            link_index: link.link_index,
            dest: [link.dest_top, link.dest_place.left, x0, y0, x1, y1].map(quantize),
            theme: tab.view.page_theme,
            room: room.map(|v| v as u16),
            scale_q: (display_scale * 100.0).round() as u16,
            zoom_q: (z.min(MAX_ZOOM) * 100.0).round() as u16,
            ui_q: (ui * 100.0).round() as u16,
        };
        let work = Work::Open { key, top: link.dest_top, place: link.dest_place, room, reading: z, ui };
        ActiveHover {
            side,
            tab_id: tab.id,
            source: SourceCamera::of(&tab.view, viewport, scale),
            link_rect: rect,
            link,
            doc,
            display_scale,
            key,
            pending: Some(PendingRender { due_at: tx.clock() + HOVER_DELAY, work }),
            note: None,
            ready: None,
            in_flight: None,
            over_card: false,
            leave_at: None,
        }
    };

    // Moving the pointer across the same link keeps the preview (and its dwell timer) steady.
    let same = |a: &ActiveHover| a.side == side && a.tab_id == hover.tab_id && a.key == hover.key && a.source == hover.source && a.link_rect.iter().zip(hover.link_rect).all(|(a, b)| (a - b).abs() <= 0.5);
    if let Some(active) = s.link_preview.active.as_mut().filter(|a| same(a)) {
        active.leave_at = None;
        s.link_preview.next = None;
        return false;
    }
    if s.link_preview.next.as_deref().is_some_and(same) {
        return false;
    }
    tx.wake_after(Duration::from_secs_f64(HOVER_DELAY));
    // A card that's up has its grace here too, so a link crossed on the way to it doesn't take it
    // away.
    if let Some(active) = s.link_preview.active.as_mut().filter(|a| a.shown()) {
        active.leave_at.get_or_insert(tx.clock() + LEAVE_GRACE);
        tx.wake_after(Duration::from_secs_f64(LEAVE_GRACE));
        s.link_preview.next = Some(Box::new(hover));
        return false;
    }
    s.link_preview.cancel_active();
    s.link_preview.active = Some(hover);
    false
}

fn link_id(side: Option<usize>, tab_id: u64, link: &InternalLink) -> LinkId {
    (side, tab_id, link.src_page, link.link_rect.map(f32::to_bits))
}

/// The pointer is on neither the link nor its card: a card that's up goes after `LEAVE_GRACE`,
/// one that isn't yet never shows.
fn leave(s: &mut App, tx: &mut Tx) -> bool {
    let state = &mut s.link_preview;
    let Some(active) = state.active.as_mut().filter(|a| a.shown()) else { return state.cancel_active() };
    let at = tx.clock() + LEAVE_GRACE;
    state.next = None;
    if active.leave_at.is_none() {
        active.leave_at = Some(at);
        tx.wake_after(Duration::from_secs_f64(LEAVE_GRACE));
    }
    false
}

/// Dismiss any active preview and cancel any in-flight render. Returns true if a visible preview
/// was removed.
pub fn dismiss(s: &mut App) -> bool {
    s.link_preview.cancel_active()
}

/// A press at a point of the window: the card closes unless it's the card's own.
pub fn pressed(s: &mut App, [x, y]: [f32; 2]) {
    let [cx, cy, w, h] = s.link_preview.card_at;
    let up = s.link_preview.active.as_ref().is_some_and(ActiveHover::shown);
    if !(up && x >= cx && x < cx + w && y >= cy && y < cy + h) {
        s.link_preview.cancel_active();
    }
}

/// Esc: closes the card, for as long as the pointer stays on its link. True when one was up.
pub fn escape(s: &mut App) -> bool {
    let Some(id) = s.link_preview.active.as_ref().filter(|a| a.shown() && active_valid(s, a).is_some()).map(|a| link_id(a.side, a.tab_id, &a.link)) else { return false };
    s.link_preview.closed = Some(id);
    s.link_preview.cancel_active()
}

/// Pointer left pane `side` (for its card, or something else over the pane): the preview goes as
/// it does when the pointer leaves the link.
pub fn on_pane_leave(s: &mut App, side: Option<usize>, tx: &mut Tx) -> bool {
    let state = &mut s.link_preview;
    state.closed = None;
    let next = state.next.as_ref().is_some_and(|n| n.side == side);
    match &state.active {
        Some(a) if (a.side == side || next) && !a.over_card => leave(s, tx),
        _ => false,
    }
}

/// Dismiss an active preview if it belongs to `doc_id` (e.g. after layer visibility changes).
pub fn dismiss_doc(s: &mut App, doc_id: u64) {
    if s.link_preview.next.as_ref().is_some_and(|n| n.key.doc_id == doc_id) {
        s.link_preview.next = None;
    }
    if s.link_preview.active.as_ref().is_some_and(|a| a.key.doc_id == doc_id) {
        s.link_preview.cancel_active();
    }
}

/// Release cached previews and cancel any active hover for a closed or replaced document.
pub fn forget_doc(s: &mut App, doc_id: u64) {
    s.link_preview.forget_doc(doc_id);
}

/// Drop cached previews while no hover card is active or waiting.
pub fn trim_cache(s: &mut App) {
    s.link_preview.trim_cache();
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
        && !view.key_scrolling()
        && view.bar_press.is_none()
        && view.bar_hover.is_none()
        && view.page_theme == active.key.theme
        && SourceCamera::of(view, viewport, s.scale) == active.source
        && tab.doc.as_ref().is_some_and(|d| d.id() == active.key.doc_id && d.layer_generation() == active.key.layers);
    ok.then_some(viewport)
}

/// Drain finished async preview renders, validate the active hover against current app state,
/// start a pending hover once its dwell delay has elapsed, and let a card go once the pointer has
/// been away from it. Returns true when the visible view changed.
pub fn poll(s: &mut App, now: f64, tx: &mut Tx) -> bool {
    let mut results = Vec::new();
    if let Some(rx) = &s.link_preview.rx {
        while let Ok(res) = rx.try_recv() {
            results.push(res);
        }
    }
    let mut changed = false;
    for res in results {
        // Discard previews of documents that closed while the render was in flight.
        let open = |id: u64| s.tabs.iter().any(|t| t.doc.as_ref().is_some_and(|d| d.id() == id));
        let keep = res.key.filter(|k| open(k.doc_id));
        let wanted = s.link_preview.active.as_ref().is_some_and(|a| a.in_flight.as_ref().is_some_and(|(seq, _)| *seq == res.seq));
        if keep.is_none() && !wanted {
            continue;
        }
        let (note, opened) = match res.outcome {
            Outcome::Note(note) => (Some(note), None),
            Outcome::Bitmap(opened) => (
                None,
                opened.map(|(b, camera, page_label)| Opened { shot: Shot { pixels: Pixels::from_rgba(b.size[0], b.size[1], b.data), crop: b.crop }, camera, page_label }),
            ),
        };
        if let (Some(key), Some(opened)) = (keep, &opened) {
            s.link_preview.cache_insert(key, opened.clone());
        }
        let Some(active) = s.link_preview.active.as_mut().filter(|a| a.in_flight.as_ref().is_some_and(|(seq, _)| *seq == res.seq)) else { continue };
        active.in_flight = None;
        if let Some(note) = note {
            active.note = Some(note);
            changed = true;
            continue;
        }
        match (&mut active.ready, opened) {
            (Some(ready), Some(opened)) => {
                ready.shot = opened.shot;
                ready.place();
                changed = true;
            }
            (Some(ready), None) => ready.failed = true,
            (None, Some(opened)) => {
                active.ready = Some(Ready::new(opened, active.display_scale));
                changed = true;
            }
            (None, None) => {}
        }
    }

    if let Some(at) = s.link_preview.active.as_ref().and_then(|a| a.leave_at) {
        if now + TICK_EPS < at {
            tx.wake_after(Duration::from_secs_f64(at - now));
        } else {
            let next = s.link_preview.next.take();
            changed |= s.link_preview.cancel_active();
            s.link_preview.active = next.map(|n| *n);
        }
    }

    if let Some(active) = &s.link_preview.active
        && active_valid(s, active).is_none()
    {
        changed |= s.link_preview.cancel_active();
        return changed;
    }

    let waker = s.waker.clone();
    let Some(active) = &mut s.link_preview.active else { return changed };
    if let Some(pending) = &active.pending {
        if now + TICK_EPS < pending.due_at {
            tx.wake_after(Duration::from_secs_f64(pending.due_at - now));
            return changed;
        }
        let key = active.key;
        let Some(PendingRender { work, .. }) = active.pending.take() else { return changed };
        if let Some(opened) = s.link_preview.cache_get(&key) {
            if let Some(active) = &mut s.link_preview.active {
                active.ready = Some(Ready::new(opened, active.display_scale));
            }
            return true;
        }
        s.link_preview.render(work, waker);
        return changed;
    }
    let Some(ready) = &mut active.ready else { return changed };
    if ready.glide.is_some() {
        ready.glide(now);
        if ready.glide.is_some() {
            tx.wake_after(Duration::ZERO);
        }
    }
    if active.in_flight.is_none() {
        // One render at a time: moves made during it are caught up with when it lands.
        if let Some(at) = ready.settled_at {
            if now + TICK_EPS < at {
                tx.wake_after(Duration::from_secs_f64(at - now));
                return changed;
            }
            ready.settled_at = None;
        }
        if ready.stale() {
            let camera = ready.camera;
            s.link_preview.render(Work::More(camera), waker);
        }
    }
    changed
}

/// The card's preview, when it's up.
fn ready_mut(s: &mut App) -> Option<&mut Ready> {
    s.link_preview.active.as_mut()?.ready.as_mut()
}

/// The pointer went into the card, or out of it.
fn over_card(s: &mut App, inside: bool, tx: &mut Tx) {
    let state = &mut s.link_preview;
    let Some(active) = state.active.as_mut().filter(|a| a.over_card != inside) else { return tx.live_only() };
    active.over_card = inside;
    if inside {
        active.leave_at = None;
        state.next = None;
        // Page around it, for when it's moved; without threads once it is, so a click isn't kept
        // waiting.
        if cfg!(feature = "threads")
            && let Some(ready) = &mut active.ready
        {
            ready.entered = true;
        }
    } else {
        leave(s, tx);
    }
}

/// Moves the page in the card by `d` display points.
fn pan(s: &mut App, d: [f32; 2], tx: &mut Tx) {
    let rendering = s.link_preview.active.as_ref().is_some_and(|a| a.in_flight.is_some());
    let Some(ready) = ready_mut(s) else { return tx.live_only() };
    if ready.camera.pan(d) {
        (ready.entered, ready.failed) = (true, false);
        ready.place();
    }
    ready.glide = None;
    // The bitmap moves by itself; the view (and `poll` after it) is only for a new one.
    if rendering || !ready.stale() {
        tx.live_only();
    }
}

/// Zooms the page in the card by `factor` about the picture's point `about` (its middle without).
fn zoom(s: &mut App, factor: f32, about: Option<[f32; 2]>, tx: &mut Tx) {
    let settled_at = tx.clock() + ZOOM_SETTLE;
    let Some(active) = &mut s.link_preview.active else { return };
    let Some(ready) = &mut active.ready else { return };
    let about = about.unwrap_or(ready.camera.card.map(|v| v * 0.5));
    ready.glide = None;
    if !ready.camera.zoom_by(factor, about) {
        return tx.live_only();
    }
    zoomed(active, settled_at, tx);
}

/// The percentage: back to the zoom and place the preview opened with.
fn reset(s: &mut App, tx: &mut Tx) {
    let settled_at = tx.clock() + ZOOM_SETTLE;
    let Some(active) = &mut s.link_preview.active else { return };
    let Some(ready) = &mut active.ready else { return };
    if ready.camera == ready.home {
        return tx.live_only();
    }
    ready.glide = None;
    ready.camera = ready.home;
    zoomed(active, settled_at, tx);
}

fn zoomed(active: &mut ActiveHover, settled_at: f64, tx: &mut Tx) {
    // What's rendering is for the zoom before.
    active.cancel_render();
    let Some(ready) = &mut active.ready else { return };
    (ready.entered, ready.failed, ready.settled_at) = (true, false, Some(settled_at));
    ready.place();
    tx.wake_after(Duration::from_secs_f64(ZOOM_SETTLE));
}

/// A wheel or trackpad over the card: the page in it moves, or with ⌘ zooms, as the pages do.
/// It never goes on to the pages behind.
fn wheel(s: &mut App, e: WheelEvent, tx: &mut Tx) {
    s.alt_tap = None;
    if e.mods.cmd {
        return zoom(s, 1.0 - e.dy / 200.0, Some([e.x, e.y]), tx);
    }
    let d = if e.mods.shift && e.dx == 0.0 { [e.dy, 0.0] } else { [e.dx, e.dy] };
    if !crate::tab::View::glides(&e) || s.reduced_motion.get() || !crate::app::smooth_scroll() {
        return pan(s, d, tx);
    }
    let now = tx.clock();
    if let Some(ready) = ready_mut(s)
        && ready.notch(d, now)
    {
        (ready.entered, ready.failed) = (true, false);
        ready.place();
        tx.wake_after(Duration::ZERO);
    }
    tx.live_only();
}

/// A drag moves the page in the card; a click goes to the destination.
fn drag(s: &mut App, side: Option<usize>, d: &mut Drag, tx: &mut Tx) {
    let Some(ready) = ready_mut(s) else { return };
    match d.phase {
        Phase::Down => {
            d.data_xy = [0.0, 0.0];
            tx.live_only();
        }
        Phase::Move => {
            let started = !ready.dragging && d.dx.hypot(d.dy) > CLICK_SLOP;
            ready.dragging |= started;
            if !ready.dragging {
                return tx.live_only();
            }
            let by = [d.dx - d.data_xy[0], d.dy - d.data_xy[1]];
            d.data_xy = [d.dx, d.dy];
            pan(s, by, tx);
            if started {
                // For the closed hand.
                tx.live_only = false;
            }
        }
        Phase::Up => {
            let dragged = std::mem::take(&mut ready.dragging);
            if !dragged && !d.cancelled() {
                go(s, side);
            }
        }
    }
}

/// Goes to the link's destination, as a click on the link does.
fn go(s: &mut App, side: Option<usize>) {
    let Some((link, note)) = s.link_preview.active.as_ref().map(|a| (a.link, a.note.clone())) else { return };
    let (page, top) = note.map_or((link.dest_page, link.dest_top), |n| (n.page.unwrap_or(link.dest_page), n.top.or(link.dest_top)));
    dismiss(s);
    crate::split::pressed(s, side);
    crate::nav::jump(s, |s| s.go_to_page(page, top));
}

/// The height `t` takes in the note card, breaking where `wrap_anywhere` in `note_overlay` does:
/// Chinese and Japanese have no spaces, and a long URL has to break inside itself.
fn wrapped_height(t: &str, font: rune::TextStyle, max_w: f32) -> f32 {
    let options = rune::text::RichLayoutOptions::default().wrap_anywhere();
    rune::text::measure_with(t, &[], font, Some(max_w), options).1.ceil()
}

fn note_height(note: &NotePreview, k: &Kit, w: f32) -> f32 {
    let body_font = k.ty.ui;
    let title_font = k.ty.ui_medium;
    let max_w = (w - 2.0 * NOTE_PAD).max(1.0);
    let title = note.title.as_deref().filter(|t| !t.trim().is_empty());
    let body_text = (!note.text.trim().is_empty()).then_some(note.text.as_str());
    let mut h = 2.0 * NOTE_PAD;
    if let Some(t) = title {
        h += wrapped_height(t, title_font, max_w);
        if body_text.is_some() {
            h += 4.0;
        }
    }
    if let Some(b) = body_text {
        h += wrapped_height(b, body_font, max_w);
    } else if title.is_none() {
        h += body_font.line_px();
    }
    let max_content = (NOTE_MAX_H - FOOTER_H - 2.0).max(NOTE_MIN_H);
    h.clamp(NOTE_MIN_H, max_content)
}

/// Picks the note card's content size `[w, h]` and position `[x, y]` in `viewport`: full width and
/// full wrapped height where it fits, else shrunk to the largest stacked or beside room clear of
/// `link_rect` (matching `card_room`'s area preference) so long notes scroll in small panes.
fn place_note(note: &NotePreview, k: &Kit, link_rect: [f32; 4], viewport: [f32; 2]) -> Option<([f32; 2], [f32; 2])> {
    let full = note_height(note, k, NOTE_W);
    if let Some(at) = place_card(link_rect, [NOTE_W, full], viewport) {
        return Some(([NOTE_W, full], at));
    }
    let sides = Sides::of(link_rect, viewport)?;
    let fit = |room_w: f32, room_h: f32| -> Option<[f32; 2]> {
        let w = (room_w - 2.0).min(NOTE_W).floor();
        let avail_h = (room_h - FOOTER_H - 2.0).floor();
        if w < MIN_CARD_W || avail_h < NOTE_MIN_H {
            return None;
        }
        let want_h = if w == NOTE_W { full } else { note_height(note, k, w) };
        let h = want_h.min(avail_h);
        (h >= NOTE_MIN_H).then_some([w, h])
    };
    let stacked = fit(sides.full[0], sides.below.max(sides.above));
    let beside = fit(sides.right.max(sides.left), sides.full[1]);
    let size = match (stacked, beside) {
        (Some(a), Some(b)) if b[0] * b[1] > 1.5 * a[0] * a[1] => b,
        (a, b) => a.or(b)?,
    };
    place_card(link_rect, size, viewport).map(|at| (size, at))
}

fn note_overlay(k: &Kit, active: &ActiveHover, note: &NotePreview, viewport: [f32; 2]) -> Option<El> {
    let c = &k.c;
    let ([w, h], [x, y]) = place_note(note, k, active.link_rect, viewport)?;
    let title = note
        .title
        .as_deref()
        .filter(|t| !t.trim().is_empty())
        .map(|t| text(t.to_string()).key("link-preview-note-title").font(k.ty.ui_medium).color(c.text_base).dir(Direction::Auto).wrap_anywhere().w_full());
    let words = (!note.text.trim().is_empty()).then(|| {
        text(note.text.clone()).key("link-preview-note-text").font(k.ty.ui).color(c.text_base).dir(Direction::Auto).wrap_anywhere().w_full().selectable(true)
    });
    let body = col().w_full().px(NOTE_PAD).py(NOTE_PAD).gap(4.0).children(title).children(words);
    let content = col()
        .key("link-preview-note-scroll")
        .w(w)
        .h(h)
        .scroll(ScrollSpec::default())
        .overscroll_behavior(OverscrollBehavior::Contain)
        .scroll_edge_fade(12.0)
        .child(body)
        .scroll_bar(k);
    let side = active.side;
    let footer = row()
        .key("link-preview-footer")
        .w(w)
        .h(FOOTER_H)
        .px(FOOTER_INSET)
        .center_y()
        .fill(c.bg_base)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .on_wheel(|_: &mut App, _: WheelEvent, tx: &mut Tx| {
            tx.live_only();
            true
        })
        .child(
            row().grow(1.0).justify_end().child(
                Button::new(t::link_preview_go_to_note())
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .on_press(move |s: &mut App| go(s, side))
                    .build(k)
                    .key("link-preview-go-note")
                    .min_h(24.0)
                    .preserve_focus_on_press(true),
            ),
        );
    let inner = col().w(w).radius((k.radius.md - 1.0).max(0.0)).clip_soft(0.0).fill(c.bg_base).child(content).child(footer);
    let label = note.title.clone().filter(|t| !t.trim().is_empty()).unwrap_or_else(|| t::notes().to_string());
    let card = col()
        .key("link-preview")
        .absolute(x, y)
        .unmirrored()
        .w(w + 2.0)
        .padding(1.0)
        .radius(k.radius.md)
        .fill(c.bg_base)
        .border(1.0, c.border_base)
        .hit()
        .on_magnify(|_: &mut App, _: MagnifyEvent, tx: &mut Tx| {
            tx.live_only();
            true
        })
        .on_hover_change(|s: &mut App, inside: bool, tx: &mut Tx| over_card(s, inside, tx))
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            s.link_preview.card_at = r;
            tx.live_only();
        })
        .on_press(|_: &mut App| {})
        .role("dialog")
        .label(label)
        .transition(rune::Transition::none())
        .child(inner);
    Some(k.elevate(card, &k.elevation.floating))
}

/// Floating link preview card for pane `side`, when a rendered bitmap or note preview is ready
/// and valid.
pub fn overlay(s: &App, k: &Kit, side: Option<usize>) -> Option<El> {
    let active = s.link_preview.active.as_ref()?;
    if active.side != side {
        return None;
    }
    let viewport = active_valid(s, active)?;
    if let Some(note) = &active.note {
        return note_overlay(k, active, note, viewport);
    }
    let ready = active.ready.as_ref()?;
    let [w, h] = ready.camera.card;
    let [x, y] = place_card(active.link_rect, [w, h], viewport)?;

    let c = &k.c;
    let [pr, pg, pb, _] = active.key.theme.paper();
    let paper = Color::srgb_u8(pr, pg, pb);
    let caption = caption(ready.page_label.as_deref(), active.key.page);
    let [_, _, sw, sh] = ready.shot.crop.on_page().map(|v| v * ready.camera.zoom);

    let picture = el()
        .key("link-preview-image")
        .size(w, h)
        .dir(Direction::Ltr)
        .clip_soft(0.0)
        .fill(paper)
        .cursor(if ready.dragging { Cursor::Grabbing } else { Cursor::Pointer })
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut Tx| drag(s, side, d, tx))
        .on_wheel(|s: &mut App, e: WheelEvent, tx: &mut Tx| {
            wheel(s, e, tx);
            true
        })
        .on_magnify(|s: &mut App, e: MagnifyEvent, tx: &mut Tx| {
            zoom(s, 1.0 + e.delta, Some([e.x, e.y]), tx);
            true
        })
        .child(el().key("link-preview-page").absolute(0.0, 0.0).size(sw, sh).live_offset(&ready.offset).pixels(&ready.shot.pixels));

    let small = |icon, key: &'static str, label: &'static str, factor: f32| {
        IconButton::new(icon)
            .variant(IconButtonVariant::GhostMuted)
            .control_size(ControlSize::Small)
            .label(label)
            .help(label)
            .on_press(move |s: &mut App, tx: &mut Tx| zoom(s, factor, None, tx))
            .build(k)
            .key(key)
            .preserve_focus_on_press(true)
    };
    let percent = t::zoom_percent(format_args!("{:.0}", ready.camera.zoom * crate::app::sanitize_text_scale(s.text_scale) * 100.0));
    let words = caption.clone();
    let footer = row()
        .key("link-preview-footer")
        .w(w)
        .h(FOOTER_H)
        .px(FOOTER_INSET)
        .center_y()
        .fill(c.bg_base)
        .border_sides([1.0, 0.0, 0.0, 0.0], c.border_muted)
        .child(
            row().grow(1.0).shrink().min_w(0.0).clip_soft(0.0).child(
                Button::new(caption.clone())
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .label_with(move |font, ink| text(words).font(font.features(crate::chrome::TNUM)).color(ink).truncate().min_w(0.0).shrink())
                    .on_press(move |s: &mut App| go(s, side))
                    .build(k)
                    .key("link-preview-go")
                    .shrink()
                    .min_w(0.0)
                    .preserve_focus_on_press(true),
            ),
        )
        .child(small(&ic::MINUS, "link-preview-zoom-out", t::zoom_out_help(), 1.0 / ZOOM_STEP))
        .child(
            el().min_w(48.0).center().child(
                Button::new(percent.clone())
                    .variant(ButtonVariant::GhostMuted)
                    .control_size(ControlSize::Small)
                    .label_with(move |font, ink| text(percent).font(font.features(crate::chrome::TNUM)).color(ink))
                    .help(t::sys_zoom_to_fit())
                    .on_press(|s: &mut App, tx: &mut Tx| reset(s, tx))
                    .build(k)
                    .key("link-preview-zoom-fit")
                    .preserve_focus_on_press(true),
            ),
        )
        .child(small(&ic::PLUS, "link-preview-zoom-in", t::zoom_in_help(), ZOOM_STEP));

    let inner = col().w(w).radius((k.radius.md - 1.0).max(0.0)).clip_soft(0.0).child(picture).child(footer);
    let card = col()
        .key("link-preview")
        .absolute(x, y)
        .unmirrored()
        .w(w + 2.0)
        // Rune's border takes no layout space and paints before children; inset by 1 pt so the
        // opaque image and footer don't cover the ring and the card height matches place_card.
        .padding(1.0)
        .radius(k.radius.md)
        .fill(paper)
        .border(1.0, c.border_base)
        // Clicks and wheels on its footer stop here too.
        .hit()
        .on_wheel(|_: &mut App, _: WheelEvent, tx: &mut Tx| {
            tx.live_only();
            true
        })
        .on_magnify(|_: &mut App, _: MagnifyEvent, tx: &mut Tx| {
            tx.live_only();
            true
        })
        .on_hover_change(|s: &mut App, inside: bool, tx: &mut Tx| over_card(s, inside, tx))
        .on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut Tx| {
            s.link_preview.card_at = r;
            tx.live_only();
        })
        .role("group")
        .label(caption)
        // Complete on its first frame, and gone at once: a fading card would still be in the way.
        .transition(rune::Transition::none())
        .child(inner);

    Some(k.elevate(card, &k.elevation.floating))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_card_fits_its_pane_and_never_covers_its_link() {
        for vp in [[800.0, 600.0], [420.0, 500.0], [1600.0, 1000.0]] {
            let [w, h] = vp;
            let links = [
                [0.0, 0.0, 60.0, 18.0],
                [w - 60.0, 0.0, w, 18.0],
                [0.0, h - 18.0, 60.0, h],
                [w - 60.0, h - 18.0, w, h],
                [w * 0.4, h * 0.5 - 20.0, w * 0.6, h * 0.5 + 20.0],
                [10.0, 10.0, 80.0, h - 10.0],
                [w - 80.0, 10.0, w - 10.0, h - 10.0],
                [-40.0, 200.0, 30.0, 220.0],
                [w - 30.0, 200.0, w + 60.0, 220.0],
            ];
            for link in links {
                let room = card_room(link, vp).unwrap_or_else(|| panic!("room for {link:?} in {vp:?}"));
                let [x, y] = place_card(link, room, vp).unwrap_or_else(|| panic!("a place for {link:?} in {vp:?}"));
                let (cw, ch) = (room[0] + 2.0, room[1] + FOOTER_H + 2.0);
                assert!(x >= 0.0 && y >= 0.0 && x + cw <= w && y + ch <= h, "clipped for {link:?}: ({x}, {y}, {cw}, {ch})");
                assert!(!(x < link[2] && x + cw > link[0] && y < link[3] && y + ch > link[1]), "over {link:?}: ({x}, {y}, {cw}, {ch})");
            }
        }
        // A link over the entire pane or a non-finite one has none.
        assert!(card_room([0.0, 0.0, 800.0, 600.0], [800.0, 600.0]).is_none());
        assert!(card_room([f32::NAN, 0.0, 10.0, 10.0], [800.0, 600.0]).is_none());
    }

    /// A crafted page as tall as its numbers go, or a view of nothing, has no preview rather
    /// than a panic on the way to one.
    #[test]
    fn a_page_out_of_all_proportion_does_not_panic() {
        for (w, h) in [(612.0, 3.4e38), (3.4e38, 3.4e38), (1.0, 1e30), (1e7, 1.0), (1.0, 1.0)] {
            let page = Size::new(w, h);
            for height in [None, Some(h), Some(1e-30)] {
                let frame = DestFrame { x: [0.0, w.min(100.0)], y: h * 0.5, height, end: height, text: None, rtl: height.is_some() };
                let Some(mut camera) = Camera::open(page, &frame, [480.0, 80.0], 1.0, 1.0) else { continue };
                for around in [0.0, AROUND] {
                    if let Some(c) = Crop::of(&camera, 2.0, around) {
                        assert!(f64::from(c.rect.w) * f64::from(c.rect.h) <= MAX_PX * 1.01, "{page:?}: {c:?}");
                    }
                }
                camera.zoom_by(1e9, [f32::NAN, 0.0]);
                camera.zoom_by(1e9, [10.0, 10.0]);
                camera.pan([1e30, f32::INFINITY]);
                Crop::of(&camera, 4.0, AROUND);
            }
        }
    }

    fn test_note_app(note: NotePreview, link_rect: [f32; 4], viewport: [f32; 2], text_scale: f32) -> App {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
        ];
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj {o} endobj\n", i + 1).as_bytes());
        }
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for off in offs {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        let doc = Document::from_bytes(pdf, None).expect("open minimal pdf");
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        let mut app = crate::app::init_headless();
        app.text_scale = text_scale;
        (app.viewport, app.canvas, app.scale) = (viewport, viewport, 1.0);
        let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("note-test.pdf"));
        tab.doc = Some(doc.clone());
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, viewport, 1.0);
        (tab.view.placed, tab.view.viewport) = (true, viewport);
        tab.view.apply_scroll(viewport, 1.0);
        let source = SourceCamera::of(&tab.view, viewport, 1.0);
        let key = PreviewKey {
            doc_id: doc.id(),
            layers: doc.layer_generation(),
            page: 0,
            link_index: 0,
            dest: [u32::MAX; 6],
            theme: tab.view.page_theme,
            room: [300, 300],
            scale_q: 100,
            zoom_q: 100,
            ui_q: (text_scale * 100.0).round() as u16,
        };
        app.link_preview.active = Some(ActiveHover {
            side: None,
            tab_id: tab.id,
            source,
            link_rect,
            link: InternalLink { src_page: 0, link_index: 0, link_rect, dest_page: 0, dest_top: None, dest_place: DestPlace::default() },
            doc,
            display_scale: 1.0,
            key,
            pending: None,
            note: Some(note),
            ready: None,
            in_flight: None,
            over_card: false,
            leave_at: None,
        });
        app.tabs = vec![tab];
        app.active = 0;
        app
    }

    fn note_view(s: &App, cx: &mut rune::Cx<App>) -> El {
        let scale = crate::app::sanitize_text_scale(s.text_scale);
        cx.zoom(scale);
        let k = crate::chrome::kit(false);
        let vp = s.viewport;
        let bg = el().key("bg-pages").size(vp[0], vp[1]).hit().on_wheel(|s: &mut App, _: WheelEvent, tx: &mut Tx| {
            if let Some(tab) = s.tab_mut() {
                tab.view.scroll[1] += 100.0;
            }
            tx.live_only();
            true
        });
        el().size(vp[0], vp[1]).child(bg).children(overlay(s, k, None))
    }

    fn note_rt(note: NotePreview, link_rect: [f32; 4], viewport: [f32; 2], text_scale: f32) -> rune::Runtime<App> {
        let app = test_note_app(note, link_rect, viewport, text_scale);
        let mut rt = rune::Runtime::new(app, note_view, (viewport[0] * text_scale, viewport[1] * text_scale), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        rt
    }

    #[test]
    fn note_preview_sizes_cjk_urls_english_scrolls_and_places_in_small_panes() {
        // 1. Medium unbroken CJK footnote fits whole without clipping (was clamped to 80 pt before #1263).
        let cjk = "这是一段没有空格的中文注释文本用来验证电子书脚注预览卡片在遇到中日韩文字时能够正确计算折行后的真实高度而不会像按空格分词那样误判为只有一行从而把下面的文字直接裁切掉影响阅读体验".to_string();
        let rt = note_rt(NotePreview { title: None, text: cjk, page: Some(0), top: None }, [100.0, 60.0, 140.0, 80.0], [900.0, 700.0], 1.0);
        let (scroll, _) = rt.presented("link-preview-note-scroll").expect("cjk scroll viewport");
        let (txt, _) = rt.presented("link-preview-note-text").expect("cjk text");
        let max_scroll = rt.scroll_max_f64("link-preview-note-scroll").expect("scroll max").1;
        assert!(scroll[3] > NOTE_MIN_H + 40.0, "CJK note should grow past 80 pt minimum: scroll={scroll:?}");
        assert!(max_scroll <= 1.0, "medium CJK note should fit without overflow: max_scroll={max_scroll}, scroll={scroll:?}, txt={txt:?}");
        assert!(txt[1] + txt[3] <= scroll[1] + scroll[3] + 1.0, "CJK text must not clip below viewport: txt={txt:?}, scroll={scroll:?}");
        assert!((txt[1] - scroll[1] - NOTE_PAD).abs() <= 2.0, "CJK text starts at top pad: txt={txt:?}, scroll={scroll:?}");
        assert!(rt.a11y_audit().is_empty(), "a11y issues: {:?}", rt.a11y_audit());

        // 2. Long unspaced URL wraps inside NOTE_W - 2*NOTE_PAD without clipping or horizontal overflow.
        let url = "https://example.org/epub/footnotes/section/2027/very-long-unspaced-reference-identifier-segment-that-must-wrap-cleanly-inside-the-note-card".to_string();
        let rt = note_rt(NotePreview { title: None, text: url, page: Some(0), top: None }, [100.0, 60.0, 140.0, 80.0], [900.0, 700.0], 1.0);
        let (_scroll, _) = rt.presented("link-preview-note-scroll").expect("url scroll viewport");
        let (txt, _) = rt.presented("link-preview-note-text").expect("url text");
        let max_scroll = rt.scroll_max_f64("link-preview-note-scroll").expect("url scroll max").1;
        assert!(txt[2] <= NOTE_W - 2.0 * NOTE_PAD + 1.0, "URL must wrap within inner width: txt={txt:?}");
        assert!(txt[3] > 60.0, "long URL should wrap onto multiple lines: txt={txt:?}");
        assert!(max_scroll <= 1.0, "wrapped URL should fit without clipping: max_scroll={max_scroll}");

        // 3. Normal English prose breaks at spaces without splitting short words mid-word.
        let english = "A concise footnote explaining the historical context of this chapter and pointing readers to the bibliography for primary archival editions.".to_string();
        let k = crate::chrome::kit(false);
        let max_w = NOTE_W - 2.0 * NOTE_PAD;
        let word_wrap_h = rune::text::measure(&english, &[], k.ty.ui, Some(max_w)).1.ceil();
        let anywhere_h = wrapped_height(&english, k.ty.ui, max_w);
        assert_eq!(anywhere_h, word_wrap_h, "normal English prose must wrap identically to word-wrap");
        let rt = note_rt(NotePreview { title: None, text: english, page: Some(0), top: None }, [100.0, 60.0, 140.0, 80.0], [900.0, 700.0], 1.0);
        assert!(rt.scroll_max_f64("link-preview-note-scroll").unwrap().1 <= 1.0);

        // 4. Short 1-line note sits at top padding inside NOTE_MIN_H (not pushed to the bottom).
        let rt = note_rt(NotePreview { title: None, text: "See note 1.".into(), page: Some(0), top: None }, [100.0, 60.0, 140.0, 80.0], [900.0, 700.0], 1.0);
        let (scroll, _) = rt.presented("link-preview-note-scroll").expect("short scroll");
        let (txt, _) = rt.presented("link-preview-note-text").expect("short text");
        assert!((scroll[3] - NOTE_MIN_H).abs() <= 0.5, "short note uses NOTE_MIN_H: {scroll:?}");
        assert!((txt[1] - scroll[1] - NOTE_PAD).abs() <= 2.0, "short note must sit at top padding, not bottom: txt={txt:?}, scroll={scroll:?}");

        // 5. Very long CJK note clamps to NOTE_MAX_H, scrolls on real wheel events, and never scrolls pages behind.
        let long_cjk = "这是一段很长的中文注释内容，用于测试超过最大高度时的滚动条与滚轮滚动行为。".repeat(24);
        let mut rt = note_rt(NotePreview { title: Some("注释".into()), text: long_cjk, page: Some(0), top: None }, [100.0, 60.0, 140.0, 80.0], [900.0, 700.0], 1.0);
        let (card, _) = rt.presented("link-preview").expect("long cjk card");
        let (scroll, _) = rt.presented("link-preview-note-scroll").expect("long cjk scroll");
        let (footer, _) = rt.presented("link-preview-footer").expect("long cjk footer");
        assert!(card[3] <= NOTE_MAX_H + 0.5, "card height clamped to NOTE_MAX_H: {card:?}");
        let max_scroll = rt.scroll_max_f64("link-preview-note-scroll").expect("long cjk scroll max").1;
        assert!(max_scroll > 100.0, "long CJK note must be scrollable inside viewport: max_scroll={max_scroll}");
        let mid_x = scroll[0] + scroll[2] * 0.5;
        let mid_y = scroll[1] + scroll[3] * 0.5;
        rt.wheel_event(WheelEvent::new(0.0, -120.0).precise(true).at(mid_x, mid_y));
        rt.frame(0.05);
        let off = rt.scroll_offset_f64("link-preview-note-scroll").expect("scroll offset").1;
        assert!(off > 20.0, "wheel over note body must scroll the note viewport: off={off}");
        assert_eq!(rt.state.tab().unwrap().view.scroll[1], 0.0, "wheel over note body must not reach pages behind");
        // Wheel over footer must also not reach pages behind.
        rt.wheel_event(WheelEvent::new(0.0, -80.0).precise(true).at(footer[0] + footer[2] * 0.5, footer[1] + footer[3] * 0.5));
        rt.frame(0.05);
        assert_eq!(rt.state.tab().unwrap().view.scroll[1], 0.0, "wheel over footer must not reach pages behind");

        // 6. Title-only and whitespace-only body never produce spurious overflow or empty body gap.
        let long_title = "A multi-line footnote heading that wraps cleanly across several lines without a body paragraph".to_string();
        for blank in ["", "   \n\n\n\n   "] {
            let rt = note_rt(NotePreview { title: Some(long_title.clone()), text: blank.into(), page: Some(0), top: None }, [100.0, 60.0, 140.0, 80.0], [900.0, 700.0], 1.0);
            assert!(rt.presented("link-preview-note-title").is_some());
            assert!(rt.presented("link-preview-note-text").is_none(), "blank body should not mount empty text element");
            assert!(rt.scroll_max_f64("link-preview-note-scroll").unwrap().1 <= 1.0, "title-only note must not overflow for blank={blank:?}");
        }

        // 7. RTL Arabic note fits cleanly without overflow.
        let rtl = "هذه ملاحظة هامشية طويلة باللغة العربية لاختبار حساب الارتفاع واتجاه النص التلقائي داخل بطاقة المعاينة".to_string();
        let rt = note_rt(NotePreview { title: Some("ملاحظة".into()), text: rtl, page: Some(0), top: None }, [100.0, 60.0, 140.0, 80.0], [900.0, 700.0], 1.0);
        assert!(rt.scroll_max_f64("link-preview-note-scroll").unwrap().1 <= 1.0);

        // 8. Small / short landscape & narrow viewports + 2x text_scale place beside or narrow instead of dropping the card.
        let big = "这是一段用于测试小窗口和侧边布局的中文注释内容。".repeat(16);
        let rt = note_rt(NotePreview { title: None, text: big.clone(), page: Some(0), top: None }, [40.0, 110.0, 60.0, 130.0], [1000.0, 240.0], 1.0);
        let (card, _) = rt.presented("link-preview").expect("short landscape pane places note beside link");
        assert!(card[0] >= 60.0 + LINK_GAP - 1.0, "placed to the right of link: {card:?}");
        assert!(card[1] >= 0.0 && card[1] + card[3] <= 240.0 + 0.5, "fits inside 240 pt height: {card:?}");
        assert!(rt.scroll_max_f64("link-preview-note-scroll").unwrap().1 > 0.0);

        let rt = note_rt(NotePreview { title: None, text: big.clone(), page: Some(0), top: None }, [40.0, 165.0, 60.0, 185.0], [1000.0, 350.0], 1.0);
        let (scroll, _) = rt.presented("link-preview-note-scroll").expect("prefers taller beside placement");
        assert!(scroll[3] > 200.0, "should choose taller beside room (~296) over cramped stacked (~113): {scroll:?}");

        let rt = note_rt(NotePreview { title: None, text: big.clone(), page: Some(0), top: None }, [20.0, 20.0, 80.0, 40.0], [260.0, 500.0], 1.0);
        let (card, _) = rt.presented("link-preview").expect("narrow 260 pt pane shrinks card width");
        assert!(card[2] <= 260.0 && card[2] >= MIN_CARD_W, "narrow card fits pane: {card:?}");

        let rt = note_rt(NotePreview { title: None, text: big, page: Some(0), top: None }, [40.0, 40.0, 80.0, 60.0], [500.0, 360.0], 2.0);
        let (card, _) = rt.presented("link-preview").expect("2x text scale note card fits");
        assert!(card[0] >= 0.0 && card[1] >= 0.0 && card[0] + card[2] <= 500.0 + 0.5 && card[1] + card[3] <= 360.0 + 0.5, "2x scale card fits viewport: {card:?}");
    }
}
