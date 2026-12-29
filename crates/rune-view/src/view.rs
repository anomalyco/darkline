//! Camera, scroll, zoom, pinch, layout transitions, overlay scrollbars, and document search state
//! for a PDF viewport.

use crate::background::Lane;
use crate::layout::{Arrange, GAP, Layout, MAX_ZOOM, MIN_ZOOM, Rotation, row_size_rotated};
use crate::nav::{Nav, Spot};
use reader_core::{CancelToken, Document, FindEvent, FindProgress, FindRequest, PageMatches, PageTheme, Point, Query, Rect, SearchHit, SearchOptions, Selection, Size};
use rune::time::Instant;
use rune::{GesturePhase, Live, Spring, Waker, WheelEvent};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::mpsc::{Receiver, channel};
use std::time::Duration;

/// The spring a pull past the ends returns on (the view's offset binding).
pub const RETURN: Spring = Spring::new(0.4, 0.0);
/// Points of pull that show nothing, so stray motion doesn't start a stretch (WebKit's).
const SLACK: f32 = 10.0;
/// A coast that reaches an end overshoots by this many of its last deltas (before the rubber
/// band), held this long before it returns.
const BOUNCE: f32 = 6.0;
const BOUNCE_HOLD: Duration = Duration::from_millis(50);
/// A pause that ends a gesture from a device without phases (most trackpads off macOS).
const IDLE: Duration = Duration::from_millis(100);
/// The spring pages move on to their places in a new layout, zooming or changing pages per row:
/// no bounce, about .3 s.
pub const MOVE: Spring = Spring::new(0.3, 0.0);
/// The spring pages leaving the view move on: a fifth faster.
pub const EXIT: Spring = Spring::new(0.24, 0.0);

/// A page moving to its place in a new layout (`View::rearrange`): it's drawn at its new place,
/// its live offset and scale starting where it was and springing to `to`. A page coming into
/// view slides in at its new size from where it was in the old layout, one leaving it slides
/// out at the size it was toward its new place, either no further off the view than just past
/// its edge; only the pages that stay change size. Released a frame after the view that binds
/// them.
pub struct Flip {
    pub offset: Live<[f32; 2]>,
    pub scale: Live<f32>,
    pub opacity: Live<f32>,
    pub spring: Spring,
    /// Coming into the view or leaving it: drawn under the pages that stay.
    pub passing: bool,
    /// Leaving the view: drawn from its preview alone, on its way off.
    pub leaving: bool,
    /// Where it started and where it goes (offset, scale), and how fast it started (per
    /// second: a change picked up mid-flight keeps its pages' speed), for picking it up again.
    from: ([f32; 2], f32),
    to: ([f32; 2], f32),
    speed: ([f32; 2], f32),
    /// The offsets of what's drawn over the page at one size (notes' markers, `Flip::mark`).
    marks: std::sync::Mutex<Vec<Mark>>,
    /// Gone to rest (`View::release_flips`): a mark asked for after starts where it goes.
    released: std::sync::atomic::AtomicBool,
}

/// The view state a set of layout flips belongs to (`View::rearrange`). Checked in one place
/// (`View::flips_live`): any scroll, layout or viewport change invalidates the flips so a
/// `leaving` flip can never suppress or displace a page that is now in view.
#[derive(Clone, Copy, PartialEq, Eq)]
struct FlipKey {
    scroll: [u32; 2],
    zoom: u32,
    size: [u32; 2],
    arrange: Arrange,
    rotation: Rotation,
    pages: usize,
    viewport: [u32; 2],
}

/// What's drawn over a moving page at one size (`Flip::mark`): its key, the page point it's held
/// at, its offset, and where that goes and how fast it starts.
struct Mark {
    key: usize,
    at: [f32; 2],
    live: Live<[f32; 2]>,
    to: [f32; 2],
    speed: [f32; 2],
}

impl Flip {
    /// The offset for something drawn over this page at one size whatever the page's scale (a
    /// note's marker), held at page point `at` (view points, in the new layout), placed at
    /// `at` beside the page rather than in it: the page's offset plus how far its scale moves
    /// that point. A spring is linear, so it moves exactly as that point of the page does.
    pub fn mark(&self, key: usize, at: [f32; 2]) -> Live<[f32; 2]> {
        let mut marks = self.marks.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(m) = marks.iter().find(|m| m.key == key && m.at == at) {
            return m.live.clone();
        }
        let along = |(o, s): ([f32; 2], f32), d: f32| [o[0] + (s - d) * at[0], o[1] + (s - d) * at[1]];
        let (from, to, speed) = (along(self.from, 1.0), along(self.to, 1.0), along(self.speed, 0.0));
        let released = self.released.load(std::sync::atomic::Ordering::Relaxed);
        let live = Live::new(if released { to } else { from });
        marks.push(Mark { key, at, live: live.clone(), to, speed });
        live
    }
}

/// Where a trackpad gesture is (`View::wheel`).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub enum Gesture {
    #[default]
    Idle,
    /// The fingers are down: the axes the gesture moves (x, y), None until its first delta
    /// picks them, and for a device without phases when its last delta came.
    Fingers { axes: Option<[bool; 2]>, unphased: Option<Instant> },
    /// The coast after the fingers lifted, on their axes.
    Momentum { axes: Option<[bool; 2]> },
    /// A pull returning (`RETURN`) from the offset it was drawn at since `at`; what is left
    /// of the gesture's coast is dropped.
    Return { from: [f32; 2], at: Instant },
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Fit {
    #[default]
    Width,
    Page,
    None,
}

impl Fit {
    pub fn as_str(self) -> &'static str {
        match self {
            Fit::Width => "width",
            Fit::Page => "page",
            Fit::None => "none",
        }
    }
    pub fn parse(s: &str) -> Self {
        match s {
            "page" => Fit::Page,
            "none" => Fit::None,
            _ => Fit::Width,
        }
    }
}

/// What search background workers send back to the view.
pub enum SearchMsg {
    /// A page with matches, in search order (from the current page on, then wrapping).
    Page(PageMatches),
    Progress(FindProgress),
    /// A page's hit rectangles, resolved on the worker.
    Resolved(usize, Vec<SearchHit>),
    Done,
}

/// Document search state. The core text index finds matches across pages; this struct holds
/// per-page match counts and resolved rectangles only for pages requested by the viewport.
#[derive(Default)]
pub struct Search {
    pub query: String,
    /// The query couldn't be compiled (a bad regular expression).
    pub error: Option<String>,
    /// Matches per page, for pages with any.
    pub pages: BTreeMap<usize, usize>,
    pub progress: FindProgress,
    /// The current hit: its page and its index on the page.
    pub current: Option<(usize, usize)>,
    /// The last jump went to the previous hit: the hit pages that way are prefetched.
    pub back: bool,
    /// Hit rectangles of the pages asked for (on screen, or the current hit's).
    pub resolved: HashMap<usize, Vec<SearchHit>>,
    pub asked: HashSet<usize>,
    pub cancel: Option<CancelToken>,
    pub rx: Option<Receiver<SearchMsg>>,
    pub resolve: Option<Lane<usize>>,
    pub done: bool,
    /// A new query's search, and when it started, while this one stays shown.
    pub next: Option<(Box<Search>, Instant)>,
    /// The document's layers changed since this search ran.
    pub stale: bool,
}

impl Search {
    pub fn new(query: String) -> Self {
        Self { query, ..Default::default() }
    }

    pub fn hits_on(&self, page: usize) -> &[SearchHit] {
        self.resolved.get(&page).map_or(&[], |v| v.as_slice())
    }

    /// Hits found so far.
    pub fn total(&self) -> usize {
        self.pages.values().sum()
    }

    /// The current hit's place among all hits (0-based).
    pub fn position(&self) -> Option<usize> {
        let (p, k) = self.current?;
        Some(self.pages.range(..p).map(|(_, c)| c).sum::<usize>() + k)
    }

    /// The next `n` pages with hits after the current hit's, the way the last jump went, wrapping
    /// around as jumps do.
    pub fn ahead(&self, n: usize) -> Vec<usize> {
        let Some((p, _)) = self.current else { return Vec::new() };
        if self.back {
            self.pages.range(..p).rev().chain(self.pages.range(p + 1..).rev()).map(|(p, _)| *p).take(n).collect()
        } else {
            self.pages.range(p + 1..).chain(self.pages.range(..p)).map(|(p, _)| *p).take(n).collect()
        }
    }

    /// Resolve a page's hit rectangles on the worker, once.
    pub fn want(&mut self, page: usize) {
        if self.pages.contains_key(&page)
            && self.asked.insert(page)
            && let Some(lane) = &self.resolve
        {
            lane.send(page);
        }
    }

    /// A page's rectangles resolved inline (e.g. the current hit's page before the worker finishes).
    pub fn put(&mut self, page: usize, hits: Vec<SearchHit>) {
        self.asked.insert(page);
        self.resolved.insert(page, hits);
    }

    /// Drop cached hit state for pages at or past `page_count` (e.g. after deleting trailing pages).
    pub fn retain_pages(&mut self, page_count: usize) {
        self.pages.retain(|&p, _| p < page_count);
        self.resolved.retain(|&p, _| p < page_count);
        self.asked.retain(|&p| p < page_count);
        if self.current.is_some_and(|(p, _)| p >= page_count) {
            self.current = None;
        }
        if let Some((next, _)) = &mut self.next {
            next.retain_pages(page_count);
        }
    }

    pub fn stop(&mut self) {
        if let Some(c) = self.cancel.take() {
            c.cancel();
        }
        self.rx = None;
        self.resolve = None;
        if let Some((mut next, _)) = self.next.take() {
            next.stop();
        }
    }

    /// Start searching `doc` for `query` starting from `from_page`, keeping the previous results
    /// visible until the new search yields its first page or finishes (150 ms hold).
    pub fn start(&mut self, doc: Option<&Document>, query: String, from_page: usize, waker: Option<Waker>) {
        self.stop();
        let mut shown = std::mem::replace(self, Search::new(query.clone()));
        shown.stale = false;
        let Some(doc) = doc.cloned() else { return };
        if query.trim().is_empty() {
            return;
        }
        let q = match Query::new(&query, SearchOptions::default()) {
            Ok(q) => q,
            Err(e) => {
                self.error = Some(e.to_string());
                self.done = true;
                return;
            }
        };
        let (tx, rx) = channel();
        let cancel = CancelToken::new();
        self.rx = Some(rx);
        self.cancel = Some(cancel.clone());
        let wake = move || {
            if let Some(w) = &waker {
                w();
            }
        };
        {
            let (doc, q, tx, cancel, wake) = (doc.clone(), q.clone(), tx.clone(), cancel.clone(), wake.clone());
            if let Ok(lane) = Lane::new("search-resolve", move |page: usize| {
                reader_core::memtag::set(reader_core::memtag::Tag::Index);
                if cancel.is_cancelled() {
                    return false;
                }
                let hits = doc.find_on_page(page, &q, usize::MAX).and_then(|(_, m)| doc.resolve_matches(page, &m)).unwrap_or_default();
                if tx.send(SearchMsg::Resolved(page, hits)).is_err() {
                    return false;
                }
                wake();
                true
            }) {
                self.resolve = Some(lane);
            }
        }
        let next = std::mem::replace(self, shown);
        self.next = Some((Box::new(next), Instant::now()));
        let _ = crate::background::spawn("search", move || {
            reader_core::memtag::set(reader_core::memtag::Tag::Index);
            let req = FindRequest { start: from_page, ..FindRequest::new(q) };
            let _ = doc.find(&req, &cancel, |e| {
                let msg = match e {
                    FindEvent::Page(p) => SearchMsg::Page(p),
                    FindEvent::Progress(p) => SearchMsg::Progress(p),
                };
                let ok = tx.send(msg).is_ok();
                wake();
                ok
            });
            let _ = tx.send(SearchMsg::Done);
            wake();
        });
    }

    /// Drain pending search messages. Returns `(changed, should_jump_to_first_hit)`.
    pub fn drain(&mut self, vis: std::ops::RangeInclusive<usize>, page_count: usize) -> (bool, bool) {
        let search = self.next.as_ref().map_or(&*self, |(next, _)| &**next);
        let Some(rx) = &search.rx else { return (false, false) };
        let mut msgs = Vec::new();
        while let Ok(m) = rx.try_recv() {
            msgs.push(m);
        }
        if msgs.is_empty() {
            return (false, false);
        }
        if let Some((_, at)) = &self.next
            && at.elapsed() < Duration::from_millis(150)
            && !msgs.iter().any(|m| matches!(m, SearchMsg::Page(_) | SearchMsg::Done))
        {
            return (false, false);
        }
        if let Some((next, _)) = self.next.take() {
            *self = *next;
        }
        let mut first_page = false;
        for m in msgs {
            match m {
                SearchMsg::Page(p) => {
                    if p.page >= page_count {
                        continue;
                    }
                    first_page |= self.pages.is_empty();
                    self.pages.insert(p.page, p.count);
                    if vis.contains(&p.page) {
                        self.want(p.page);
                    }
                }
                SearchMsg::Progress(p) => self.progress = p,
                SearchMsg::Resolved(page, hits) => {
                    if page < page_count {
                        self.resolved.insert(page, hits);
                    }
                }
                SearchMsg::Done => self.done = true,
            }
        }
        (true, first_page && self.current.is_none())
    }

    /// Step to the next or previous match relative to `current_page`, resolving its hit rectangles
    /// inline if not yet cached. Returns the target `(page, hit_index, top_y)` when a match exists.
    pub fn step(&mut self, doc: Option<&Document>, current_page: usize, forward: bool) -> Option<(usize, usize, Option<f32>)> {
        let (first, last, last_n) = {
            let (&first, _) = self.pages.first_key_value()?;
            let (&last, &last_n) = self.pages.last_key_value()?;
            (first, last, last_n)
        };
        let next = match self.current {
            None => (self.pages.range(current_page..).next().map_or(first, |(p, _)| *p), 0),
            Some((p, k)) if forward => match self.pages.get(&p) {
                Some(&n) if k + 1 < n => (p, k + 1),
                _ => (self.pages.range(p + 1..).next().map_or(first, |(p, _)| *p), 0),
            },
            Some((p, k)) => match k.checked_sub(1) {
                Some(k) if self.pages.contains_key(&p) => (p, k),
                _ => self.pages.range(..p).next_back().map_or((last, last_n.saturating_sub(1)), |(p, n)| (*p, n.saturating_sub(1))),
            },
        };
        self.current = Some(next);
        self.back = !forward;
        let (p, k) = next;
        if !self.resolved.contains_key(&p)
            && let (Some(doc), Ok(q)) = (doc, Query::new(&self.query, SearchOptions::default()))
        {
            let hits = doc.find_on_page(p, &q, usize::MAX).and_then(|(_, m)| doc.resolve_matches(p, &m)).unwrap_or_default();
            self.put(p, hits);
        }
        let top = self.hits_on(p).get(k).and_then(|h| h.rects.first()).map(|r| r.y0);
        Some((p, k, top))
    }
}

/// Where to put the view once a document is open (from a saved session).
#[derive(Clone, Copy, Debug)]
pub struct Restore {
    pub page: usize,
    pub page_offset: f32,
    pub zoom: f32,
    /// Pages per row, whether the reader locked it, and the spread options the reader chose
    /// (unset: as the file asks).
    pub per_row: u8,
    pub per_row_locked: bool,
    pub cover: Option<bool>,
    pub r2l: Option<bool>,
}

/// The parts of the view that, when they change, need the view rebuilt (rather than only the
/// live camera values moved).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct VisKey {
    pub first: usize,
    pub last: usize,
    pub current: usize,
    pub cell: (i32, i32),
    pub rotation: Rotation,
}

/// The zoom a fit mode gives page `page` arranged as `a` (none in the grid, whose zoom is its
/// own): that page, or its row in a spread, fills the view rather than the document's widest
/// page, so one oversized page leaves the rest at their fit, and a page cropped small fits as a
/// close-up.
pub fn sanitize_ui_scale(scale: f32) -> f32 {
    if scale.is_finite() && scale > 0.0 { scale.clamp(0.25, 5.0) } else { 1.0 }
}

pub fn fit_zoom_of_scaled_rotated(sizes: &[Size], page: usize, a: Arrange, rotation: Rotation, fit: Fit, viewport: [f32; 2], ui_scale: f32) -> Option<f32> {
    let k = sanitize_ui_scale(ui_scale);
    let m = row_size_rotated(sizes, a, page, rotation);
    if m.w <= 0.0 || viewport[0] <= 0.0 || a.grid() {
        return None;
    }
    let cols = if a.per_row == 2 { 2.0 } else { 1.0 };
    let zw = (viewport[0] - (cols + 1.0) * GAP) / (cols * m.w);
    let zh = (viewport[1] - 2.0 * GAP) / m.h.max(1.0);
    let zoom = match fit {
        Fit::Width => zw.min(zh.max(4.0 / k)),
        Fit::Page => zw.min(zh),
        Fit::None => return None,
    };
    Some(zoom.clamp(MIN_ZOOM / k, MAX_ZOOM / k))
}

pub fn fit_zoom_of_scaled(sizes: &[Size], page: usize, a: Arrange, fit: Fit, viewport: [f32; 2], ui_scale: f32) -> Option<f32> {
    fit_zoom_of_scaled_rotated(sizes, page, a, Rotation::Cw0, fit, viewport, ui_scale)
}

pub fn fit_zoom_of(sizes: &[Size], page: usize, a: Arrange, fit: Fit, viewport: [f32; 2]) -> Option<f32> {
    fit_zoom_of_scaled(sizes, page, a, fit, viewport, 1.0)
}

/// The layout and scroll a freshly opened document starts at: a saved position, or the top at
/// the fit zoom of the page it opens at.
pub fn initial_view_scaled(sizes: std::sync::Arc<Vec<Size>>, fit: Fit, restore: Option<Restore>, arrange: Arrange, viewport: [f32; 2], scale: f32, ui_scale: f32) -> (Layout, [f32; 2]) {
    let k = sanitize_ui_scale(ui_scale);
    let page = restore.map_or(0, |r| r.page);
    let zoom = match restore {
        Some(r) if fit == Fit::None => r.zoom / k,
        _ => fit_zoom_of_scaled(&sizes, page, arrange, if fit == Fit::Page { Fit::Page } else { Fit::Width }, viewport, k).unwrap_or(1.0 / k),
    };
    let layout = Layout::arranged(sizes, zoom.clamp(MIN_ZOOM / k, MAX_ZOOM / k), viewport, scale, arrange);
    let mut scroll = [(layout.width - viewport[0]).max(0.0) * 0.5, 0.0];
    if let Some(r) = restore
        && r.page < layout.len()
    {
        let h = layout.display_size(r.page).h * layout.zoom;
        scroll[1] = layout.tops[r.page] - GAP + r.page_offset * (h + GAP);
    }
    let maxy = (layout.height - viewport[1]).max(0.0);
    scroll[1] = ((scroll[1].clamp(0.0, maxy)) * scale).round() / scale;
    scroll[0] = (scroll[0] * scale).round() / scale;
    (layout, scroll)
}

pub fn initial_view(sizes: std::sync::Arc<Vec<Size>>, fit: Fit, restore: Option<Restore>, arrange: Arrange, viewport: [f32; 2], scale: f32) -> (Layout, [f32; 2]) {
    initial_view_scaled(sizes, fit, restore, arrange, viewport, scale, 1.0)
}

/// How far a pull of `over` points past an end shows: UIScrollView's curve, giving less the
/// further it's pulled and never past `size`, after `SLACK`.
fn band(over: f32, size: f32) -> f32 {
    let o = (over.abs() - SLACK).max(0.0);
    if o == 0.0 || size <= 0.0 { 0.0 } else { over.signum() * (1.0 - 1.0 / (o * 0.55 / size + 1.0)) * size }
}

/// The pull that shows as `b` (`band`'s inverse).
fn unband(b: f32, size: f32) -> f32 {
    if b.abs() < 0.1 || size <= 0.0 {
        return 0.0;
    }
    let s = b.abs().min(size * 0.99);
    b.signum() * (s * size / ((size - s) * 0.55) + SLACK)
}

/// Overlay scroll bar geometry constants. Hovered or held, the thumb grows a third and takes
/// `scrollbar_hot`: at 10 it read as a heavy capsule beside the slim resting one (#570). The
/// pointer finds it by `BAR_STRIP`, not by its width.
pub const BAR_W: f32 = 6.0;
pub const BAR_W_HOT: f32 = 8.0;
const BAR_INSET: f32 = 2.0;
pub const BAR_STRIP: f32 = 14.0;
pub const BAR_REVEAL: f32 = 20.0;
const BARS_HOLD: Duration = Duration::from_millis(800);

/// Where a scroll bar's thumb runs along its edge: the track's start and length, the thumb's
/// place on it and its length, and how far the view scrolls on that axis.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BarTrack {
    pub start: f32,
    pub len: f32,
    pub at: f32,
    pub thumb: f32,
    pub max: f32,
}

impl BarTrack {
    /// The scroll that puts the thumb's top at `top` along the track, ends included: the pages
    /// follow the thumb 1:1 in proportion.
    pub fn scroll_at(&self, top: f32) -> f32 {
        let travel = self.len - self.thumb;
        if travel <= 0.0 {
            return 0.0;
        }
        ((top - self.start) / travel).clamp(0.0, 1.0) * self.max
    }
}

/// Where a view is: its layout, zoom, fit, scroll and the grid's current page.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Place {
    pub arrange: Arrange,
    pub zoom: f32,
    pub fit: Fit,
    pub scroll: [f32; 2],
    pub current: Option<usize>,
}

/// How long a notched mouse wheel's step glides (`View::notch`): Rune's own scroll views' and
/// Chromium's fast-start curve.
const NOTCH_GLIDE: f64 = 0.24;

/// Platforms whose window system sends phased touchpad gestures (`Began`..`Ended`) without OS
/// momentum events (Linux and BSD Wayland/X11). macOS AppKit and Windows DirectManipulation
/// deliver native `e.momentum == true` streams, and WASM DOM pixel deltas already carry OS
/// momentum. Matches Rune's `trackpad::NATIVE_DEFAULT` for desktop Unix.
const SYNTH_TRACKPAD_MOMENTUM: bool = cfg!(all(
    unix,
    not(target_os = "macos"),
    not(target_os = "ios"),
    not(target_os = "android"),
));

/// Trackpad release-velocity and exponential coast constants, matching Rune #3188 (`trackpad.rs`
/// and `scrolling.rs`) so the PDF canvas coasts identically to Settings and Read Mode.
const VELOCITY_WINDOW: f64 = 0.06;
const FLING_HOLD: f64 = 0.10;
const MIN_COAST_VELOCITY: f32 = 40.0;
const MAX_COAST_VELOCITY: f32 = 8000.0;
const COAST_STOP_VELOCITY: f64 = 1.0;
/// Exponential deceleration rate (s^-1, iOS normal 0.998 / ms).
const SCROLL_DECAY: f64 = 2.002;
const REVERSAL_HYSTERESIS: f32 = 6.0;
const REVERSAL_MIN_SPAN: f64 = 0.012;
const TIME_EPS: f64 = 1e-9;
const MIN_TIME_SPAN: f64 = 1e-6;
const MIN_TIME_VAR: f64 = 1e-13;
const MAX_COAST_DT: f64 = 0.25;
const VELOCITY_SAMPLES: usize = 16;

#[inline]
fn delta_sign(delta: f32) -> i8 {
    if delta > 0.0 {
        1
    } else if delta < 0.0 {
        -1
    } else {
        0
    }
}

#[inline]
fn add_travel(travel: f32, delta: f32) -> f32 {
    let next = travel + delta;
    if next.is_finite() {
        next
    } else if delta >= 0.0 {
        f32::MAX
    } else {
        f32::MIN
    }
}

/// Fixed-capacity ring buffer of `(time, cumulative_travel)` samples for touchpad release
/// velocity estimation via shifted-time ordinary least squares (OLS), with reversal hysteresis
/// so brief finger-lift pullbacks cannot cancel or flip coasting (mirrors Rune's `VelocityTrack`).
#[derive(Clone, Copy, Debug)]
struct VelocityTrack {
    t: [f64; VELOCITY_SAMPLES],
    x: [f32; VELOCITY_SAMPLES],
    peak: f32,
    head: u8,
    len: u8,
    peak_age: u8,
    dir: i8,
}

impl VelocityTrack {
    const EMPTY: Self = Self {
        t: [0.0; VELOCITY_SAMPLES],
        x: [0.0; VELOCITY_SAMPLES],
        peak: 0.0,
        head: 0,
        len: 0,
        peak_age: 0,
        dir: 0,
    };

    fn new(at: f64, pos: f32) -> Self {
        Self::anchored(at, pos, 0)
    }

    fn seeded(at: f64, delta: f32) -> Self {
        Self::anchored(at, delta, delta_sign(delta))
    }

    #[inline]
    fn anchored(at: f64, pos: f32, dir: i8) -> Self {
        if !at.is_finite() || !pos.is_finite() {
            return Self::EMPTY;
        }
        let mut out = Self::EMPTY;
        out.t[0] = at;
        out.x[0] = pos;
        out.peak = pos;
        out.head = 1;
        out.len = 1;
        out.peak_age = u8::from(dir != 0);
        out.dir = dir;
        out
    }

    #[inline]
    fn back_idx(&self, offset: usize) -> usize {
        (self.head as usize).wrapping_sub(1 + offset) & (VELOCITY_SAMPLES - 1)
    }

    #[inline]
    fn push_slot(&mut self, at: f64, pos: f32) {
        let slot = self.head as usize;
        self.t[slot] = at;
        self.x[slot] = pos;
        self.head = ((slot + 1) & (VELOCITY_SAMPLES - 1)) as u8;
        if (self.len as usize) < VELOCITY_SAMPLES {
            self.len += 1;
        }
    }

    fn record(&mut self, at: f64, delta: f32, pos: f32) {
        if !at.is_finite() || !delta.is_finite() || !pos.is_finite() {
            return;
        }
        if self.len == 0 {
            *self = Self::anchored(at, pos, delta_sign(delta));
            return;
        }
        let last_idx = self.back_idx(0);
        let last_t = self.t[last_idx];
        if at < last_t - TIME_EPS {
            return;
        }
        if at - last_t >= FLING_HOLD {
            *self = Self::anchored(at, pos, delta_sign(delta));
            return;
        }
        let same_ts = at - last_t <= TIME_EPS;
        let mut pullback = false;
        if self.dir == 0 {
            let sign = delta_sign(delta);
            if sign != 0 {
                self.dir = sign;
                self.peak = pos;
                self.peak_age = 1;
            }
        } else {
            let shift = (f64::from(pos) - f64::from(self.peak)) * f64::from(self.dir);
            if shift >= 0.0 {
                self.peak = pos;
                self.peak_age = 1;
            } else {
                let keep = self.peak_age.clamp(1, self.len);
                let peak_t = self.t[self.back_idx(keep as usize - 1)];
                if -shift >= f64::from(REVERSAL_HYSTERESIS)
                    && at - peak_t + TIME_EPS >= REVERSAL_MIN_SPAN
                    && delta_sign(delta) == -self.dir
                {
                    self.len = keep;
                    self.dir = -self.dir;
                    self.peak = pos;
                    self.peak_age = 1;
                } else {
                    pullback = true;
                }
            }
        }
        if same_ts {
            self.x[last_idx] = pos;
        } else {
            self.push_slot(at, pos);
            if pullback {
                self.peak_age = self.peak_age.saturating_add(1).min(self.len);
            }
        }
    }

    fn release_velocity(&self, now: f64) -> f32 {
        if !now.is_finite() || self.len < 2 {
            return 0.0;
        }
        let newest_idx = self.back_idx(0);
        let t_last = self.t[newest_idx];
        if now - t_last >= FLING_HOLD {
            return 0.0;
        }
        let len = self.len as usize;
        let mut count = 1usize;
        while count < len && t_last - self.t[self.back_idx(count)] <= VELOCITY_WINDOW {
            count += 1;
        }
        if count < 2 {
            if t_last - self.t[self.back_idx(1)] < FLING_HOLD {
                count = 2;
            } else {
                return 0.0;
            }
        }
        let span = t_last - self.t[self.back_idx(count - 1)];
        if !span.is_finite() || span <= MIN_TIME_SPAN {
            return 0.0;
        }
        let x_last = f64::from(self.x[newest_idx]);
        let mut sum_dt = 0.0_f64;
        let mut sum_dx = 0.0_f64;
        for k in 0..count {
            let i = self.back_idx(k);
            sum_dt += self.t[i] - t_last;
            sum_dx += f64::from(self.x[i]) - x_last;
        }
        let inv_n = 1.0 / count as f64;
        let mean_dt = sum_dt * inv_n;
        let mean_dx = sum_dx * inv_n;

        let mut var_t = 0.0_f64;
        let mut cov_tx = 0.0_f64;
        for k in 0..count {
            let i = self.back_idx(k);
            let dt = (self.t[i] - t_last) - mean_dt;
            let dx = (f64::from(self.x[i]) - x_last) - mean_dx;
            var_t += dt * dt;
            cov_tx += dt * dx;
        }
        if !var_t.is_finite() || var_t <= MIN_TIME_VAR {
            return 0.0;
        }
        let slope = cov_tx / var_t;
        if !slope.is_finite() || slope.abs() < f64::from(MIN_COAST_VELOCITY) {
            0.0
        } else {
            slope.clamp(f64::from(-MAX_COAST_VELOCITY), f64::from(MAX_COAST_VELOCITY)) as f32
        }
    }
}

/// Active phased trackpad gesture velocity state for synthesized post-lift coasting.
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Copy, Debug, Default)]
enum TrackpadTrack {
    #[default]
    Idle,
    Armed { at: f64 },
    Panning { travel: [f32; 2], vel: [VelocityTrack; 2] },
}

impl TrackpadTrack {
    fn began(&mut self, now: f64) {
        *self = if now.is_finite() { Self::Armed { at: now } } else { Self::Idle };
    }

    fn delta(&mut self, d: [f32; 2], now: f64) {
        if !now.is_finite() || !d[0].is_finite() || !d[1].is_finite() || d == [0.0, 0.0] {
            return;
        }
        match self {
            Self::Idle => {}
            Self::Armed { at } => {
                let at = *at;
                let vel = if now - at > TIME_EPS {
                    std::array::from_fn(|i| {
                        let mut vt = VelocityTrack::new(at, 0.0);
                        vt.record(now, d[i], d[i]);
                        vt
                    })
                } else {
                    std::array::from_fn(|i| VelocityTrack::seeded(now, d[i]))
                };
                *self = Self::Panning { travel: d, vel };
            }
            Self::Panning { travel, vel } => {
                for i in 0..2 {
                    travel[i] = add_travel(travel[i], d[i]);
                    vel[i].record(now, d[i], travel[i]);
                }
            }
        }
    }

    fn release(&mut self, now: f64) -> [f64; 2] {
        match std::mem::take(self) {
            Self::Panning { vel, .. } => [f64::from(vel[0].release_velocity(now)), f64::from(vel[1].release_velocity(now))],
            Self::Idle | Self::Armed { .. } => [0.0, 0.0],
        }
    }

    fn reset(&mut self) {
        *self = Self::Idle;
    }
}

/// A notched mouse wheel's step on its way: from `from` at `start` (the frame clock, seconds)
/// to `to`, last put at `last`, in a layout `size` points across and down.
struct Notch {
    start: f64,
    from: [f32; 2],
    last: [f32; 2],
    to: [f32; 2],
    size: [f32; 2],
}

/// Synthesized post-lift touchpad momentum coasting: exact `f64` position `pos` (so slow tail
/// steps below one device pixel never stall) decelerating exponentially by `SCROLL_DECAY`.
struct Coast {
    last_time: f64,
    pos: [f64; 2],
    vel: [f64; 2],
    last_scroll: [f32; 2],
    size: [f32; 2],
}

/// A view of a document (a pane's camera): its zoom, fit, layout, scroll, pinch and rubber band,
/// selection and Back/Forward.
pub struct View {
    /// Page colours, independent of the surrounding interface.
    pub page_theme: PageTheme,
    pub layout: Layout,
    pub fit: Fit,
    /// The view's top-left in content points (at `layout.zoom`).
    pub scroll: [f32; 2],
    /// Content y the world element is placed from, so coordinates stay small in long files.
    pub origin_y: f32,
    /// Extra scale while a pinch is in progress (1 at rest), and when it last moved and where
    /// the fingers were.
    pub pinch: f32,
    pub pinch_at: Option<(Instant, [f32; 2])>,
    pub offset: Live<[f32; 2]>,
    pub scale: Live<f32>,
    /// One over `scale`: what's drawn at one size over the pages (notes' markers) undoes the
    /// pinch with it, set with it.
    pub unscale: Live<f32>,
    /// How far a trackpad has pulled the view past the content's ends, in points before the
    /// rubber band's resistance: positive past the end, negative before the start. Only the
    /// live offset shows it; `scroll` stays inside the content.
    pub over: [f32; 2],
    pub gesture: Gesture,
    /// The spread options the reader chose, unset while they follow the file's `/PageLayout`
    /// and `/Direction`.
    pub cover: Option<bool>,
    pub r2l: Option<bool>,
    /// The grid's current page (ringed), while it's on screen; otherwise the one in view is.
    pub current: Option<usize>,
    /// Pages per row the reader locked (unset: Auto, zooming steps between counts).
    pub per_row_locked: bool,
    /// The layout before the grid (with its zoom, fit and locked count), where opening a page
    /// goes back to.
    pub back: Option<(Arrange, f32, Fit, bool)>,
    /// The scroll offset and viewport when entering the grid, so toggling the grid back off
    /// returns to the exact place while the viewport, arrangement and pages stay the same.
    pub back_scroll: Option<([f32; 2], [f32; 2])>,
    /// Where a zoom out began, and where it has left the view since.
    pub zoomed_from: Option<(Place, Place)>,
    /// Pages moving to a new layout, `flip_first` onwards; released after `flip_arm` polls,
    /// at `flip_at`, and valid only while the view still matches `flip_for`.
    pub flips: Vec<Flip>,
    pub flip_first: usize,
    pub flip_arm: u8,
    pub flip_at: Option<Instant>,
    flip_for: Option<FlipKey>,
    /// When the last trackpad or wheel scroll came.
    pub wheel_at: Option<Instant>,
    // Pixel wheel deltas can be smaller than one device pixel (e.g. Wayland with low
    // scroll_factor or fractional HiDPI). Snap the displayed position to device pixels,
    // carrying the fractional remainder into the next wheel event so slow gestures never stall.
    wheel_fraction: [f32; 2],
    notch: Option<Notch>,
    trackpad: TrackpadTrack,
    coast: Option<Coast>,
    /// The overlay scroll bars' thumbs (vertical, horizontal) in the viewer's points, and how
    /// much they show.
    pub bars: [Live<[f32; 4]>; 2],
    pub bars_shown: Live<f32>,
    /// The pointer near a scroll bar's edge (it holds an overlay bar up), on a bar's strip (its
    /// axis: 0 across, 1 down), and a press holding a bar: its axis and how far down its thumb
    /// it caught it.
    pub bar_near: bool,
    pub bar_hover: Option<usize>,
    pub bar_press: Option<(usize, f32)>,
    /// Bitmask of scroll-bar pointer regions currently hovered: 1 pane, 2 right gutter, 4 bottom gutter.
    pub bar_in: u8,
    pub selection: Option<Selection>,
    pub restore: Option<Restore>,
    pub vis: VisKey,
    /// Laid out for a real viewport (not yet when the document beat the first layout).
    pub placed: bool,
    /// Back and Forward history and per-page link cache.
    pub nav: Nav,
    /// The size of the pane showing it, in points.
    pub viewport: [f32; 2],
    /// The interface text scale this view's layout zoom is divided by.
    pub ui_scale: f32,
}

impl Default for View {
    fn default() -> Self {
        Self::new()
    }
}

impl View {
    pub fn new() -> Self {
        Self {
            page_theme: PageTheme::Original,
            layout: Layout::default(),
            fit: Fit::Width,
            scroll: [0.0, 0.0],
            origin_y: 0.0,
            pinch: 1.0,
            pinch_at: None,
            offset: Live::new([0.0, 0.0]),
            scale: Live::new(1.0),
            unscale: Live::new(1.0),
            over: [0.0, 0.0],
            gesture: Gesture::Idle,
            cover: None,
            r2l: None,
            current: None,
            per_row_locked: false,
            back: None,
            back_scroll: None,
            zoomed_from: None,
            flips: Vec::new(),
            flip_first: 0,
            flip_arm: 0,
            flip_at: None,
            flip_for: None,
            wheel_at: None,
            wheel_fraction: [0.; 2],
            notch: None,
            trackpad: TrackpadTrack::Idle,
            coast: None,
            bars: [Live::new([0.0; 4]), Live::new([0.0; 4])],
            bars_shown: Live::new(0.0),
            bar_near: false,
            bar_hover: None,
            bar_press: None,
            bar_in: 0,
            selection: None,
            restore: None,
            vis: VisKey::default(),
            placed: false,
            nav: Nav::default(),
            viewport: [0.0, 0.0],
            ui_scale: 1.0,
        }
    }

    pub fn zoom(&self) -> f32 {
        self.layout.zoom
    }

    pub fn user_zoom(&self) -> f32 {
        self.layout.zoom * sanitize_ui_scale(self.ui_scale)
    }

    pub fn zoom_bounds(&self) -> (f32, f32) {
        let k = sanitize_ui_scale(self.ui_scale);
        (MIN_ZOOM / k, MAX_ZOOM / k)
    }

    pub fn place(&self) -> Place {
        Place { arrange: self.layout.arrange, zoom: self.layout.zoom, fit: self.fit, scroll: self.scroll, current: self.current }
    }

    pub fn rotation(&self) -> Rotation {
        self.layout.rotation
    }

    /// Turn the view to `rotation` without touching the document, keeping the page point at
    /// the viewport centre where it is (or the current page for [`Fit::Page`]).
    pub fn set_rotation(&mut self, rotation: Rotation, viewport: [f32; 2], scale: f32) {
        if self.layout.rotation == rotation {
            return;
        }
        if self.layout.is_empty() {
            self.layout.rotation = rotation;
            return;
        }
        self.stop_scroll_motion();
        self.flips.clear();
        self.flip_for = None;
        self.flip_arm = 0;
        self.flip_at = None;
        self.back_scroll = None;
        let anchor = [viewport[0] * 0.5, viewport[1] * 0.5];
        let w = Point::new(self.scroll[0] + anchor[0], self.scroll[1] + anchor[1]);
        let (page, pt) = self.layout.to_page(w);
        let current = self.current_page(viewport);
        let at_top = !self.layout.arrange.grid()
            && self.scroll[1] <= self.layout.tops[current] + 1.0
            && (current == 0 || self.scroll[1] >= self.layout.tops[current] - GAP - 2.0);
        let zoom = fit_zoom_of_scaled_rotated(&self.layout.sizes, page, self.layout.arrange, rotation, self.fit, viewport, self.ui_scale).unwrap_or(self.layout.zoom);
        self.layout = Layout::arranged_rotated(self.layout.sizes.clone(), zoom, viewport, scale, self.layout.arrange, rotation);
        if at_top || (self.fit == Fit::Page && !self.layout.arrange.grid()) {
            self.centre_across(viewport);
            self.go_to(current, None, viewport, scale);
        } else {
            let nw = self.layout.to_view(page, pt);
            self.scroll = [nw.x - anchor[0], nw.y - anchor[1]];
            if self.fit == Fit::Width {
                self.centre_across(viewport);
            }
            self.apply_scroll(viewport, scale);
        }
    }

    /// Snapshot of the current position for Back/Forward navigation history.
    pub fn spot(&self) -> Option<Spot> {
        let l = &self.layout;
        if l.is_empty() {
            return None;
        }
        let page = l.page_at(self.scroll[1]);
        let pt = l.to_page_on(page, Point::new(self.scroll[0], self.scroll[1]));
        Some(Spot {
            page,
            at: [pt.x, pt.y],
            zoom: l.zoom * sanitize_ui_scale(self.ui_scale),
            fit: self.fit,
            arrange: l.arrange,
            per_row_locked: self.per_row_locked,
            current: self.current.filter(|_| l.arrange.grid()),
            rotation: l.rotation,
        })
    }

    /// Restore a saved [`Spot`] (Back/Forward navigation).
    pub fn restore_spot(&mut self, to: Spot, viewport: [f32; 2], scale: f32) {
        if self.layout.is_empty() {
            return;
        }
        self.stop_scroll_motion();
        let page = to.page.min(self.layout.len() - 1);
        let k = sanitize_ui_scale(self.ui_scale);
        let (min_z, max_z) = self.zoom_bounds();
        let rotation = to.rotation;
        let zoom = match to.fit {
            Fit::None => (to.zoom / k).clamp(min_z, max_z),
            f => fit_zoom_of_scaled_rotated(&self.layout.sizes, page, to.arrange, rotation, f, viewport, self.ui_scale).unwrap_or(to.zoom / k).clamp(min_z, max_z),
        };
        let from = self.layout.arrange;
        if to.arrange.grid() && !from.grid() {
            self.back = Some((from, self.layout.zoom, self.fit, self.per_row_locked));
            self.back_scroll = Some((self.scroll, viewport));
        } else if !to.arrange.grid() && from.grid() {
            self.back_scroll = None;
        }
        self.fit = to.fit;
        self.per_row_locked = to.per_row_locked;
        if (zoom - self.layout.zoom).abs() > 1e-4 || to.arrange != from || rotation != self.layout.rotation {
            self.layout = Layout::arranged_rotated(self.layout.sizes.clone(), zoom, viewport, scale, to.arrange, rotation);
        }
        self.current = to.current.filter(|_| to.arrange.grid());
        let l = &self.layout;
        let at = l.to_view(page, Point::new(to.at[0], to.at[1]));
        self.scroll = [at.x, at.y];
        self.apply_scroll(viewport, scale);
    }

    /// The zoom a fit mode gives for a viewport.
    pub fn fit_zoom(&self, fit: Fit, viewport: [f32; 2]) -> Option<f32> {
        self.fit_zoom_in(self.layout.arrange, fit, viewport)
    }

    /// The zoom a fit mode gives arranged as `a`, for the page in view (`fit_zoom_of`).
    pub fn fit_zoom_in(&self, a: Arrange, fit: Fit, viewport: [f32; 2]) -> Option<f32> {
        fit_zoom_of_scaled_rotated(&self.layout.sizes, self.current_page(viewport), a, self.layout.rotation, fit, viewport, self.ui_scale)
    }

    /// Puts the pages' middle across in the view's.
    pub fn centre_across(&mut self, viewport: [f32; 2]) {
        self.scroll[0] = (self.layout.width - viewport[0]).max(0.0) * 0.5;
    }

    /// The document's exact page sizes replace provisional ones: re-lay out, keeping the page
    /// at the top of the view where it is.
    pub fn set_sizes(&mut self, sizes: std::sync::Arc<Vec<Size>>, viewport: [f32; 2], scale: f32) {
        if sizes.len() != self.layout.len() && !self.layout.is_empty() {
            self.back_scroll = None;
            let width = self.layout.width;
            let rotation = self.layout.rotation;
            self.layout = Layout::arranged_rotated(sizes, self.layout.zoom.max(self.zoom_bounds().0), [viewport[0].max(1.0), viewport[1]], scale, self.layout.arrange, rotation);
            self.scroll[0] += (self.layout.width - width) * 0.5;
            self.apply_scroll(viewport, scale);
            return;
        }
        if !self.placed {
            let rotation = self.layout.rotation;
            self.layout = Layout::arranged_rotated(sizes, 1.0 / sanitize_ui_scale(self.ui_scale), [viewport[0].max(1.0), viewport[1]], scale, self.layout.arrange, rotation);
            return;
        }
        self.relay(sizes, |p| p, viewport, scale);
    }

    /// New page sizes, page `p` now `moved(p)`: re-lay out, keeping the page at the top of the
    /// view where it is, and the pages' middle where it is across.
    pub fn relay(&mut self, sizes: std::sync::Arc<Vec<Size>>, moved: impl Fn(usize) -> usize, viewport: [f32; 2], scale: f32) {
        self.back_scroll = None;
        let l = &self.layout;
        let top = if !l.is_empty() { l.page_at(self.scroll[1]) } else { 0 };
        let frac = if !l.is_empty() { (self.scroll[1] - l.tops[top]) / (l.display_size(top).h * l.zoom + GAP) } else { 0.0 };
        let focus = self.current_page(viewport);
        let rotation = l.rotation;
        let (a, zoom, width, was) = (l.arrange, l.zoom, l.width, row_size_rotated(&l.sizes, l.arrange, focus, rotation));
        let (top, focus) = (moved(top), moved(focus));
        let vp = [viewport[0].max(1.0), viewport[1]];
        self.layout = Layout::arranged_rotated(sizes, zoom, vp, scale, a, rotation);
        let refit = if row_size_rotated(&self.layout.sizes, a, focus, rotation) != was { fit_zoom_of_scaled_rotated(&self.layout.sizes, focus, a, rotation, self.fit, viewport, self.ui_scale) } else { None };
        if let Some(z) = refit.filter(|z| (z - zoom).abs() > 1e-4) {
            self.layout = Layout::arranged_rotated(self.layout.sizes.clone(), z, vp, scale, a, rotation);
            self.centre_across(viewport);
            self.go_to(focus, None, viewport, scale);
            return;
        }
        let l = &self.layout;
        if top < l.len() {
            self.scroll[1] = l.tops[top] + frac * (l.display_size(top).h * l.zoom + GAP);
        }
        self.scroll[0] += (l.width - width) * 0.5;
        self.apply_scroll(viewport, scale);
    }

    /// Clamp the scroll to the content and push it to the live offset, on whole device pixels.
    pub fn apply_scroll(&mut self, viewport: [f32; 2], scale: f32) {
        self.wheel_fraction = [0.; 2];
        let scale = if scale.is_finite() { scale.max(0.1) } else { 1.0 };
        let maxx = (self.layout.width - viewport[0]).max(0.0);
        let maxy = (self.layout.height - viewport[1]).max(0.0);
        let snap = |v: f32| (v * scale).round() / scale;
        self.scroll = [snap(self.scroll[0].clamp(0.0, maxx)), snap(self.scroll[1].clamp(0.0, maxy))];
        if self.layout.width <= viewport[0] {
            self.scroll[0] = 0.0;
        }
        let to = self.shown_offset(viewport);
        if self.offset.get() != to {
            self.offset.snap(to);
        }
        self.scale.set(1.0);
        self.unscale.set(1.0);
        self.pinch = 1.0;
        self.place_bars(viewport);
    }

    /// The world's offset: the scroll, and any pull past the ends through the rubber band.
    fn shown_offset(&self, viewport: [f32; 2]) -> [f32; 2] {
        [-self.scroll[0] - band(self.over[0], viewport[0]), -(self.scroll[1] - self.origin_y) - band(self.over[1], viewport[1])]
    }

    /// Whether a wheel event is a notched mouse wheel's step, which glides (`Self::notch`) as
    /// browsers and Rune's own scroll views have it: Rune marks whole-line deltas on Windows and
    /// Linux, a macOS mouse wheel's line deltas and the browser's notches; a precision touchpad,
    /// a trackpad, a touch pan and momentum never are.
    pub fn glides(e: &WheelEvent) -> bool {
        e.notch && !e.precise && !e.touch && !e.momentum
    }

    /// A notched mouse wheel's step by `d` content points at `now` (the frame clock, seconds):
    /// a quarter of the way on this frame, the rest gliding (`Self::step_notch`), or, without
    /// `glide` (Reduce Motion), all of it at once. A step that comes on the way goes on from where
    /// the last was going, or turns back from where it is. An exception to direct input landing
    /// 1:1, approved by the owner (DESIGN.md, #491).
    pub fn notch(&mut self, d: [f32; 2], viewport: [f32; 2], scale: f32, now: f64, glide: bool) {
        let d = [if d[0].is_finite() { d[0] } else { 0.0 }, if d[1].is_finite() { d[1] } else { 0.0 }];
        self.wheel_at = Some(Instant::now());
        self.stop_coast();
        let size = [self.layout.width, self.layout.height];
        let mut to = self.scroll;
        if let Some(n) = self.notch.take().filter(|n| n.last == self.scroll && n.size == size) {
            for i in 0..2 {
                if (n.to[i] - self.scroll[i]) * d[i] >= 0. {
                    to[i] = n.to[i];
                }
            }
        }
        for (i, len) in size.into_iter().enumerate() {
            to[i] = (to[i] + d[i]).clamp(0., (len - viewport[i]).max(0.));
        }
        if !glide {
            self.pan([to[0] - self.scroll[0], to[1] - self.scroll[1]], false, viewport, scale);
            return;
        }
        // Begin on the input frame. Only the remaining distance eases.
        self.pan([(to[0] - self.scroll[0]) * 0.25, (to[1] - self.scroll[1]) * 0.25], false, viewport, scale);
        self.notch = Some(Notch { start: now, from: self.scroll, last: self.scroll, to, size });
    }

    /// One frame of a notch's glide at `now` (the frame clock, seconds), in the actual camera so
    /// hit tests and what's drawn agree even when a press stops it: true when the scroll moved.
    /// Anything else that moved the view, a pinch or a new layout ends it where it is.
    pub fn step_notch(&mut self, now: f64, viewport: [f32; 2], scale: f32) -> bool {
        let Some(mut n) = self.notch.take() else { return false };
        if n.last != self.scroll || self.pinch != 1. || n.size != [self.layout.width, self.layout.height] {
            return false;
        }
        let elapsed = now - n.start;
        let curve = rune::WheelCurve::FAST_START_SPRING;
        for i in 0..2 {
            self.scroll[i] = if elapsed >= NOTCH_GLIDE { n.to[i] } else { curve.sample(n.from[i], 0., n.to[i], elapsed.max(0.) as f32).0 };
        }
        self.apply_scroll(viewport, scale);
        let changed = n.last != self.scroll;
        if elapsed < NOTCH_GLIDE && (0..2).any(|i| (n.to[i] - self.scroll[i]).abs() * scale > 0.5) {
            n.last = self.scroll;
            self.notch = Some(n);
        }
        changed
    }

    /// A notch still gliding: the next frame steps it (`Self::step_notch`).
    pub fn notching(&self) -> bool {
        self.notch.is_some()
    }

    /// Where a notch's glide is going.
    pub fn notch_to(&self) -> Option<[f32; 2]> {
        self.notch.as_ref().map(|n| n.to)
    }

    pub fn stop_notch(&mut self) {
        self.notch = None;
    }

    /// Whether this target synthesizes post-lift touchpad momentum coasting (Linux/BSD).
    pub const fn synth_trackpad_momentum() -> bool {
        SYNTH_TRACKPAD_MOMENTUM
    }

    /// A synthesized touchpad momentum coast still running: the next frame steps it
    /// (`Self::step_coast`).
    pub fn coasting(&self) -> bool {
        self.coast.is_some()
    }

    /// Stop any synthesized touchpad coast and clear in-flight release velocity tracking.
    pub fn stop_coast(&mut self) {
        self.trackpad.reset();
        if self.coast.take().is_some() && matches!(self.gesture, Gesture::Momentum { .. }) {
            self.gesture = Gesture::Idle;
        }
    }

    /// Stop any active scroll motion (notched-wheel glide or synthesized touchpad coast).
    pub fn stop_scroll_motion(&mut self) {
        self.stop_notch();
        self.stop_coast();
    }

    /// One frame of synthesized touchpad momentum coasting at `now` (the frame clock, seconds):
    /// true when the device-pixel-snapped scroll position moved. Stops cleanly when `allow` is
    /// false (Reduce Motion), when anything else moved/zoomed/resized the view, when both moving
    /// axes reach the ends, or once speed falls to `COAST_STOP_VELOCITY`.
    pub fn step_coast(&mut self, now: f64, viewport: [f32; 2], scale: f32, allow: bool) -> bool {
        let Some(mut c) = self.coast.take() else { return false };
        if !allow
            || !now.is_finite()
            || c.last_scroll != self.scroll
            || self.pinch != 1.0
            || c.size != [self.layout.width, self.layout.height]
        {
            if matches!(self.gesture, Gesture::Momentum { .. }) {
                self.gesture = Gesture::Idle;
            }
            return false;
        }
        if now <= c.last_time {
            self.coast = Some(c);
            return false;
        }
        let dt = (now - c.last_time).min(MAX_COAST_DT);
        c.last_time = now;
        let decay = (-SCROLL_DECAY * dt).exp();
        let factor = (1.0 - decay) / SCROLL_DECAY;
        let max = [
            f64::from((self.layout.width - viewport[0]).max(0.0)),
            f64::from((self.layout.height - viewport[1]).max(0.0)),
        ];
        for (i, &limit) in max.iter().enumerate() {
            let next = c.pos[i] + c.vel[i] * factor;
            let clamped = next.clamp(0.0, limit);
            if clamped != next {
                c.pos[i] = clamped;
                c.vel[i] = 0.0;
            } else {
                c.pos[i] = clamped;
                c.vel[i] *= decay;
            }
            self.scroll[i] = c.pos[i] as f32;
        }
        self.apply_scroll(viewport, scale);
        let moved = c.last_scroll != self.scroll;
        if c.vel[0].hypot(c.vel[1]) > COAST_STOP_VELOCITY {
            c.last_scroll = self.scroll;
            self.coast = Some(c);
        } else if matches!(self.gesture, Gesture::Momentum { .. }) {
            self.gesture = Gesture::Idle;
        }
        moved
    }

    /// Pan by `d` content points, carrying any sub-device-pixel rounding remainder into
    /// `wheel_fraction` so slow touchpad gestures never stall below half a device pixel.
    /// Returns whether each axis attempted to move past `[0, max]` (for macOS momentum bounce).
    fn pan_fractional(&mut self, d: [f32; 2], elastic: bool, viewport: [f32; 2], scale: f32) -> [bool; 2] {
        let max = [(self.layout.width - viewport[0]).max(0.0), (self.layout.height - viewport[1]).max(0.0)];
        let mut wanted = [0.0_f32; 2];
        let mut hit = [false; 2];
        for a in 0..2 {
            let mut delta = if d[a].is_finite() { d[a] } else { 0.0 };
            // Anchor elastic overscroll at the exact continuous end (`max[a]` / `0.0`), and
            // non-overscrolled pans at `(scroll + wheel_fraction).clamp(0, max)`, so both
            // rounded-up and rounded-down far edges neither invent phantom `over`, stall
            // sub-pixel elastic pulls, nor double-count the device-pixel snap offset.
            let base = if self.over[a] > 0.0 {
                max[a]
            } else if self.over[a] < 0.0 {
                0.0
            } else {
                (self.scroll[a] + self.wheel_fraction[a]).clamp(0.0, max[a])
            };
            if self.over[a] != 0.0 && delta != 0.0 && delta.signum() != self.over[a].signum() {
                let back = delta.abs().min(self.over[a].abs()) * delta.signum();
                self.over[a] += back;
                delta -= back;
            }
            let to = base + delta;
            let clamped = to.clamp(0.0, max[a]);
            hit[a] = max[a] > 0.0 && delta != 0.0 && to != clamped;
            self.scroll[a] = clamped;
            if elastic && !(a == 0 && max[0] == 0.0) {
                self.over[a] += to - clamped;
            } else {
                self.over[a] = 0.0;
            }
            wanted[a] = clamped;
        }
        self.apply_scroll(viewport, scale);
        for a in 0..2 {
            if self.over[a] == 0.0 && max[a] > 0.0 {
                self.wheel_fraction[a] = wanted[a] - self.scroll[a];
            } else {
                self.wheel_fraction[a] = 0.0;
            }
        }
        hit
    }

    /// A trackpad's scroll by `d` content points (without synthesized coasting; callers with a
    /// frame clock use `Self::wheel_at`).
    pub fn wheel(&mut self, e: &WheelEvent, d: [f32; 2], viewport: [f32; 2], scale: f32) {
        let now = e.time.filter(|t| t.is_finite()).unwrap_or(0.0);
        self.wheel_at(e, d, viewport, scale, now, false);
    }

    /// A trackpad's scroll by `d` content points at frame clock `now` (seconds). When `coast`
    /// is true (Linux/BSD with Reduce Motion off), phased non-momentum touchpad gestures fit
    /// release velocity and launch exponential post-lift coasting (`Self::step_coast`).
    pub fn wheel_at(&mut self, e: &WheelEvent, d: [f32; 2], viewport: [f32; 2], scale: f32, now: f64, coast: bool) {
        let d = [if d[0].is_finite() { d[0] } else { 0.0 }, if d[1].is_finite() { d[1] } else { 0.0 }];
        let inst = Instant::now();
        self.wheel_at = Some(inst);
        // A trackpad takes over from a notch's glide where it is.
        self.stop_notch();
        #[cfg(target_arch = "wasm32")]
        if e.precise && !e.notch {
            // DOM pixel deltas already include the OS's acceleration and
            // momentum. Do not latch an axis or run another gesture curve.
            self.stop_coast();
            self.pan_fractional(d, false, viewport, scale);
            return;
        }
        let event_time = e.time.filter(|t| t.is_finite()).unwrap_or(now);
        let synth = coast && now.is_finite() && e.precise && !e.notch && !e.touch;
        if e.momentum {
            // OS-supplied momentum (macOS AppKit, Windows DirectManipulation): never
            // synthesize a second coast on top of it.
            self.stop_coast();
            match self.gesture {
                Gesture::Return { .. } => return,
                Gesture::Fingers { axes, .. } | Gesture::Momentum { axes } => self.gesture = Gesture::Momentum { axes },
                Gesture::Idle => self.gesture = Gesture::Momentum { axes: None },
            }
        } else if e.phase == GesturePhase::Began {
            self.stop_coast();
            self.catch(viewport, inst);
            self.gesture = Gesture::Fingers { axes: None, unphased: None };
            if synth {
                self.trackpad.began(event_time);
            }
        } else if match self.gesture {
            Gesture::Fingers { unphased: Some(at), .. } => inst - at > IDLE,
            Gesture::Fingers { unphased: None, .. } => false,
            _ => e.phase == GesturePhase::Moved,
        } {
            self.stop_coast();
            self.gesture = Gesture::Fingers { axes: None, unphased: Some(inst) };
        }
        let (axes, fingers) = match &mut self.gesture {
            Gesture::Fingers { axes, unphased } => {
                let phased = unphased.is_none();
                if let Some(at) = unphased {
                    *at = inst;
                }
                (axes, phased)
            }
            Gesture::Momentum { axes } => (axes, false),
            _ => return,
        };
        let max = [(self.layout.width - viewport[0]).max(0.0), (self.layout.height - viewport[1]).max(0.0)];
        if axes.is_none() && d != [0.0, 0.0] {
            let [ax, ay] = [d[0].abs(), d[1].abs()];
            *axes = Some(match [max[0] > 0.0, max[1] > 0.0] {
                [true, true] => [ax * 2.0 >= ay, ay * 2.0 >= ax],
                [false, false] => [ax > ay, ay >= ax],
                scrolls => scrolls,
            });
        }
        let axes = *axes;
        let [x, y] = axes.unwrap_or([true, true]);
        let d = [if x { d[0] } else { 0.0 }, if y { d[1] } else { 0.0 }];
        if synth && fingers && !e.momentum {
            self.trackpad.delta(d, event_time);
        }
        let mac = cfg!(target_os = "macos");
        let hit = if d != [0.0, 0.0] || self.over != [0.0, 0.0] {
            self.pan_fractional(d, mac && fingers, viewport, scale)
        } else {
            [false; 2]
        };
        if e.momentum && mac && let Some(a) = (0..2).find(|&a| hit[a]) {
            self.bounce(a, d[a], viewport, inst);
        }
        if e.phase == GesturePhase::Ended && e.momentum && matches!(self.gesture, Gesture::Momentum { .. }) {
            self.gesture = Gesture::Idle;
        } else if e.phase == GesturePhase::Ended && fingers {
            if self.over != [0.0, 0.0] {
                self.trackpad.reset();
                let from = self.shown_offset(viewport);
                self.settle(viewport);
                self.gesture = Gesture::Return { from, at: inst };
            } else if synth && !e.cancelled {
                let mut vel = self.trackpad.release(event_time);
                let speed = vel[0].hypot(vel[1]);
                if speed > f64::from(MAX_COAST_VELOCITY) {
                    let k = f64::from(MAX_COAST_VELOCITY) / speed;
                    vel[0] *= k;
                    vel[1] *= k;
                }
                let pos = [
                    (f64::from(self.scroll[0]) + f64::from(self.wheel_fraction[0])).clamp(0.0, f64::from(max[0])),
                    (f64::from(self.scroll[1]) + f64::from(self.wheel_fraction[1])).clamp(0.0, f64::from(max[1])),
                ];
                for i in 0..2 {
                    if (vel[i] < 0.0 && pos[i] <= 0.0) || (vel[i] > 0.0 && pos[i] >= f64::from(max[i])) {
                        vel[i] = 0.0;
                    }
                }
                if vel[0].hypot(vel[1]) > COAST_STOP_VELOCITY {
                    self.coast = Some(Coast {
                        last_time: now,
                        pos,
                        vel,
                        last_scroll: self.scroll,
                        size: [self.layout.width, self.layout.height],
                    });
                    self.gesture = Gesture::Momentum { axes };
                } else {
                    self.gesture = Gesture::Idle;
                }
            } else {
                self.trackpad.reset();
                self.gesture = if e.cancelled || synth { Gesture::Idle } else { Gesture::Momentum { axes } };
            }
        }
    }

    fn catch(&mut self, viewport: [f32; 2], now: Instant) {
        if let Gesture::Return { from, at } = self.gesture {
            let t = now.saturating_duration_since(at).as_secs_f32();
            self.over = [0.0, 0.0];
            let rest = self.shown_offset(viewport);
            for a in 0..2 {
                self.over[a] = unband(rest[a] - RETURN.sample(from[a], 0.0, rest[a], t).0, viewport[a]);
            }
        }
    }

    fn bounce(&mut self, a: usize, d: f32, viewport: [f32; 2], now: Instant) {
        let rest = self.shown_offset(viewport);
        let mut peak = rest;
        peak[a] -= band(d.signum() * (SLACK + d.abs() * BOUNCE), viewport[a]);
        self.offset.pulse(peak, rest, BOUNCE_HOLD);
        let top = RETURN.sample(rest[a], 0.0, peak[a], BOUNCE_HOLD.as_secs_f32()).0;
        let mut from = rest;
        from[a] = top;
        self.gesture = Gesture::Return { from, at: now + BOUNCE_HOLD };
    }

    /// Where a pinch by `f`, drawn at offset `off`, lands when it ends.
    pub fn pinched(&self, f: f32, off: [f32; 2], anchor: [f32; 2], viewport: [f32; 2], scale: f32) -> (Layout, [f32; 2], [f32; 2]) {
        if self.layout.is_empty() {
            return (self.layout.clone(), self.scroll, anchor);
        }
        let w = Point::new((anchor[0] - off[0]) / f, (anchor[1] - off[1]) / f + self.origin_y);
        let (page, pt) = self.layout.to_page(w);
        let (min_z, max_z) = self.zoom_bounds();
        let layout = Layout::arranged_rotated(self.layout.sizes.clone(), (self.layout.zoom * f).clamp(min_z, max_z), viewport, scale, self.layout.arrange, self.layout.rotation);
        let nw = layout.to_view(page, pt);
        let max = [(layout.width - viewport[0]).max(0.0), (layout.height - viewport[1]).max(0.0)];
        let scroll = [(nw.x - anchor[0]).clamp(0.0, max[0]), (nw.y - anchor[1]).clamp(0.0, max[1])];
        (layout, scroll, [nw.x - scroll[0], nw.y - scroll[1]])
    }

    /// Scroll by `d` content points on both axes.
    pub fn pan(&mut self, d: [f32; 2], elastic: bool, viewport: [f32; 2], scale: f32) {
        let max = [(self.layout.width - viewport[0]).max(0.0), (self.layout.height - viewport[1]).max(0.0)];
        for a in 0..2 {
            let mut d = if d[a].is_finite() { d[a] } else { 0.0 };
            // Non-elastic callers (bar drag, edge scroll, compare, notch) pass `target - scroll`,
            // so step from `scroll[a]` when not elastic/overscrolled. Elastic pulls anchor at
            // the exact continuous edge (`max[a]` / `0.0`) so rounded far edges never invent
            // phantom `over` or lose stretch per event.
            let base = if self.over[a] > 0.0 {
                max[a]
            } else if self.over[a] < 0.0 {
                0.0
            } else if elastic {
                self.scroll[a].clamp(0.0, max[a])
            } else {
                self.scroll[a]
            };
            if self.over[a] != 0.0 && d != 0.0 && d.signum() != self.over[a].signum() {
                let back = d.abs().min(self.over[a].abs()) * d.signum();
                self.over[a] += back;
                d -= back;
            }
            let to = base + d;
            self.scroll[a] = to.clamp(0.0, max[a]);
            if elastic && !(a == 0 && max[0] == 0.0) {
                self.over[a] += to - self.scroll[a];
            } else {
                self.over[a] = 0.0;
            }
        }
        self.apply_scroll(viewport, scale);
    }

    fn settle(&mut self, viewport: [f32; 2]) {
        if self.over != [0.0, 0.0] {
            self.over = [0.0, 0.0];
            self.offset.set(self.shown_offset(viewport));
        }
    }

    /// Where the scroll bar on axis `a` (0 across, 1 down) runs for the current scroll: its
    /// thumb as long as the view is of the content, at least 24 pt, on a track inset 2 pt from
    /// the edges and clear of the perpendicular bar's hot corner when both axes overflow; none
    /// on an axis the content fits.
    pub fn bar_track(&self, a: usize, viewport: [f32; 2]) -> Option<BarTrack> {
        let (content, other) = if a == 0 { (self.layout.width, self.layout.height) } else { (self.layout.height, self.layout.width) };
        let corner = if other > viewport[1 - a] { BAR_W_HOT + BAR_INSET } else { 0.0 };
        let (view, len) = (viewport[a], viewport[a] - 2.0 * BAR_INSET - corner);
        if self.layout.is_empty() || content <= view || len <= 0.0 {
            return None;
        }
        let thumb = (view / content * len).clamp(24.0_f32.min(len), len);
        let max = content - view;
        let at = (self.scroll[a] / max).clamp(0.0, 1.0) * (len - thumb);
        Some(BarTrack { start: BAR_INSET, len, at, thumb, max })
    }

    /// The scroll bar whose edge the view point `(x, y)` is within `reach` of: the vertical one's
    /// (`Some(1)`), along the right, before the horizontal one's (`Some(0)`), along the bottom.
    pub fn bar_at(&self, viewport: [f32; 2], x: f32, y: f32, reach: f32) -> Option<usize> {
        let [vw, vh] = viewport;
        if self.pinch != 1.0 || !(0.0..=vw).contains(&x) || !(0.0..=vh).contains(&y) {
            return None;
        }
        if x >= vw - reach && self.bar_track(1, viewport).is_some() {
            return Some(1);
        }
        (y >= vh - reach && self.bar_track(0, viewport).is_some()).then_some(0)
    }

    /// The thumbs for the current scroll (`bar_track`), wider while the pointer is on their
    /// strip or holds them.
    pub fn place_bars(&self, viewport: [f32; 2]) {
        let [vw, vh] = viewport;
        let w = |a: usize| if self.bar_hover == Some(a) || self.bar_press.is_some_and(|(p, _)| p == a) { BAR_W_HOT } else { BAR_W };
        let v = self.bar_track(1, viewport).map_or([0.0; 4], |t| [vw - w(1) - BAR_INSET, t.start + t.at, w(1), t.thumb]);
        let h = self.bar_track(0, viewport).map_or([0.0; 4], |t| [t.start + t.at, vh - w(0) - BAR_INSET, t.thumb, w(0)]);
        self.bars[0].set(v);
        self.bars[1].set(h);
    }

    /// An overlay scroll bar shows after a scroll, and fades after a moment as the system's do,
    /// unless the pointer is near its edge or holds it.
    pub fn show_bars(&self) {
        if !rune::system_scroll_bars().is_overlay(rune::system_scroller_overlay()) {
            // Keep `bars_shown` primed while hovered or held so toggling the system setting
            // from "always" to overlay mid-interaction never hides an active bar.
            if self.bar_near || self.bar_press.is_some() {
                self.bars_shown.set(1.0);
            }
            return;
        }
        if self.bar_near || self.bar_press.is_some() {
            self.bars_shown.set(1.0);
        } else {
            self.bars_shown.pulse(1.0, 0.0, BARS_HOLD);
        }
    }

    /// Drop any held or hovered scroll-bar state so a tab switch, focus loss or cancelled drag
    /// never leaves a bar stuck wide or capturing presses.
    pub fn clear_bar(&mut self, viewport: [f32; 2]) {
        self.bar_in = 0;
        if !self.bar_near && self.bar_hover.is_none() && self.bar_press.is_none() {
            return;
        }
        self.bar_near = false;
        self.bar_hover = None;
        self.bar_press = None;
        self.place_bars(viewport);
        self.show_bars();
    }

    /// Re-lay out at `zoom`, keeping the content point under `anchor` (view points) still.
    pub fn zoom_to(&mut self, zoom: f32, anchor: [f32; 2], viewport: [f32; 2], scale: f32) {
        let (min_z, max_z) = self.zoom_bounds();
        let zoom = zoom.clamp(min_z, max_z);
        if self.layout.is_empty() {
            return;
        }
        self.stop_scroll_motion();
        let w = Point::new(self.scroll[0] + anchor[0], self.scroll[1] + anchor[1]);
        let (page, pt) = self.layout.to_page(w);
        self.layout = Layout::arranged_rotated(self.layout.sizes.clone(), zoom, viewport, scale, self.layout.arrange, self.layout.rotation);
        let nw = self.layout.to_view(page, pt);
        self.scroll = [nw.x - anchor[0], nw.y - anchor[1]];
        self.apply_scroll(viewport, scale);
    }

    /// The page most of the view's upper part shows (the first of its row); in the grid, the
    /// current page while it's on screen.
    pub fn current_page(&self, viewport: [f32; 2]) -> usize {
        let l = &self.layout;
        if l.is_empty() {
            return 0;
        }
        if let Some(c) = self.current.filter(|c| *c < l.len() && l.arrange.grid() && l.range(self.scroll[1], self.scroll[1] + viewport[1]).contains(c)) {
            return c;
        }
        let top_row = l.row_of(l.page_at(self.scroll[1]));
        let row_h = (l.row_bottoms[top_row.start] - l.row_tops[top_row.start]).max(0.0);
        let probe = self.scroll[1] + (viewport[1] * 0.3).min(row_h * 0.5);
        l.row_of(l.page_at(probe)).start
    }

    pub fn go_to(&mut self, page: usize, top: Option<f32>, viewport: [f32; 2], scale: f32) {
        if page >= self.layout.len() {
            return;
        }
        // A jump lands where it goes: a notch glide or touchpad coast doesn't carry on.
        self.stop_scroll_motion();
        let l = &self.layout;
        if l.arrange.grid() {
            self.current = Some(page);
            let (t, b) = (l.row_tops[page] - GAP, l.row_bottoms[page] + GAP);
            self.scroll[1] = self.scroll[1].min(t).max(b - viewport[1]);
        } else if let Some(y) = top {
            if l.rotation.is_zero() {
                self.scroll[1] = l.tops[page] + y * l.zoom - 24.0;
            } else {
                let raw = l.sizes.get(page).copied().unwrap_or_default();
                let vr = l.rect_to_view(page, Rect::new(0.0, y, raw.w, y));
                self.scroll[1] = if l.rotation == Rotation::Cw180 { vr.y1 - viewport[1] + 24.0 } else { vr.y0 - 24.0 };
                match l.rotation {
                    Rotation::Cw90 => self.scroll[0] = vr.x1 - viewport[0] + 24.0,
                    Rotation::Cw270 => self.scroll[0] = vr.x0 - 24.0,
                    Rotation::Cw180 => {
                        if l.width <= viewport[0] {
                            self.centre_across(viewport);
                        }
                    }
                    Rotation::Cw0 => {}
                }
            }
        } else {
            self.scroll[1] = l.tops[page] - GAP;
        }
        self.apply_scroll(viewport, scale);
    }

    /// Map a viewport-local point `(x, y)` to `(page_index, page_space_point)`.
    pub fn hit_page(&self, x: f32, y: f32) -> Option<(usize, Point)> {
        if self.layout.is_empty() {
            return None;
        }
        Some(self.layout.to_page(Point::new(self.scroll[0] + x, self.scroll[1] + y)))
    }

    /// The link at viewport-local `(x, y)` in `doc`, if any.
    pub fn link_at(&mut self, doc: &Document, x: f32, y: f32) -> Option<reader_core::PageLink> {
        if self.layout.is_empty() || self.pinch != 1.0 {
            return None;
        }
        let (page, pt) = self.layout.to_page(Point::new(self.scroll[0] + x, self.scroll[1] + y));
        self.nav.link_at_point(doc, page, [pt.x as f64, pt.y as f64])
    }

    fn drawn(&self, l: &Layout, (off, f): ([f32; 2], f32), i: usize, had_flips: bool, now: Instant) -> (reader_core::Rect, [f32; 2], f32) {
        let r = l.page_rect(i);
        let (mut d, mut s, mut vd, mut vs) = ([0.0, 0.0], 1.0, [0.0, 0.0], 0.0);
        if let (Some(fl), Some(at)) = (had_flips.then(|| self.flip_raw(i)).flatten(), self.flip_at) {
            let t = now.saturating_duration_since(at).as_secs_f32();
            let (x, y) = (fl.spring.sample(fl.from.0[0], fl.speed.0[0], fl.to.0[0], t), fl.spring.sample(fl.from.0[1], fl.speed.0[1], fl.to.0[1], t));
            (d, vd) = ([x.0, y.0], [x.1, y.1]);
            (s, vs) = fl.spring.sample(fl.from.1, fl.speed.1, fl.to.1, t);
        }
        let (x, y) = (off[0] + f * (r.x0 + d[0]), off[1] + f * (r.y0 - self.origin_y + d[1]));
        (reader_core::Rect::from_xywh(x, y, r.width() * f * s, r.height() * f * s), [f * vd[0], f * vd[1]], r.width() * f * vs)
    }

    /// Lay the pages out as `a` at `zoom`, keeping the content point drawn at `anchor` (view
    /// points) where it is, or at `scroll`, or with `page`'s top at the view's when given.
    #[allow(clippy::too_many_arguments)]
    pub fn rearrange(&mut self, a: Arrange, zoom: f32, anchor: [f32; 2], page: Option<usize>, scroll: Option<[f32; 2]>, centre: bool, viewport: [f32; 2], scale: f32) {
        if self.layout.is_empty() {
            return;
        }
        let now = Instant::now();
        let had_flips = self.flips_live();
        let vh = viewport[1] / self.pinch.min(1.0);
        let was = self.layout.range(self.scroll[1] - 1.0, self.scroll[1] + vh + 1.0);
        let camera = (self.offset.get(), self.pinch);
        let (off, f) = camera;
        let w = Point::new((anchor[0] - off[0]) / f, (anchor[1] - off[1]) / f + self.origin_y);
        let (at, pt) = self.layout.to_page(w);
        let (min_z, max_z) = self.zoom_bounds();
        let rotation = self.layout.rotation;
        let next = Layout::arranged_rotated(self.layout.sizes.clone(), zoom.clamp(min_z, max_z), viewport, scale, a, rotation);
        let before = std::mem::replace(&mut self.layout, next);
        let nw = self.layout.to_view(at, pt);
        self.scroll = scroll.unwrap_or([nw.x - anchor[0], nw.y - anchor[1]]);
        if centre && scroll.is_none() {
            self.centre_across(viewport);
        }
        self.stop_scroll_motion();
        self.pinch_at = None;
        self.over = [0.0, 0.0];
        self.gesture = Gesture::Idle;
        if !a.grid() {
            self.current = None;
        }
        match page {
            Some(p) => self.go_to(p, None, viewport, scale),
            None => self.apply_scroll(viewport, scale),
        }
        let vis = self.layout.range(self.scroll[1], self.scroll[1] + viewport[1]);
        let span = if was.start <= vis.end && vis.start <= was.end { was.start.min(vis.start)..was.end.max(vis.end) } else { vis.clone() };
        let flips: Vec<Flip> = span
            .clone()
            .map(|i| {
                let r = self.layout.page_rect(i);
                let place = [r.x0 - self.scroll[0], r.y0 - self.scroll[1]];
                let (o, v, vw) = self.drawn(&before, camera, i, had_flips, now);
                let s = if r.width() > 0.0 { o.width() / r.width() } else { 1.0 };
                let leaving = !vis.contains(&i);
                let ((start, s0), (end, s1)) = match (was.contains(&i), leaving) {
                    (false, _) => ((just_off([o.x0, o.y0], [r.width(), r.height()], viewport), 1.0), (place, 1.0)),
                    (true, true) => (([o.x0, o.y0], s), (just_off(place, [o.width(), o.height()], viewport), s)),
                    (true, false) => (([o.x0, o.y0], s), (place, 1.0)),
                };
                let from = ([start[0] - place[0], start[1] - place[1]], s0);
                let to = ([end[0] - place[0], end[1] - place[1]], s1);
                let speed = if was.contains(&i) && r.width() > 0.0 { (v, vw / r.width()) } else { ([0.0, 0.0], 0.0) };
                let passing = leaving || !was.contains(&i);
                Flip { offset: Live::new(from.0), scale: Live::new(from.1), opacity: Live::new(1.0), spring: if leaving { EXIT } else { MOVE }, passing, leaving, from, to, speed, marks: Default::default(), released: Default::default() }
            })
            .collect();
        self.viewport = viewport;
        self.flips = flips;
        self.flip_first = span.start;
        self.flip_arm = 2;
        self.flip_at = None;
        self.flip_for = Some(self.flip_key());
    }

    fn flip_key(&self) -> FlipKey {
        FlipKey {
            scroll: [self.scroll[0].to_bits(), self.scroll[1].to_bits()],
            zoom: self.layout.zoom.to_bits(),
            size: [self.layout.width.to_bits(), self.layout.height.to_bits()],
            arrange: self.layout.arrange,
            rotation: self.layout.rotation,
            pages: self.layout.len(),
            viewport: [self.viewport[0].to_bits(), self.viewport[1].to_bits()],
        }
    }

    fn flips_live(&self) -> bool {
        !self.flips.is_empty() && self.flip_for == Some(self.flip_key())
    }

    fn flip_raw(&self, i: usize) -> Option<&Flip> {
        i.checked_sub(self.flip_first).and_then(|k| self.flips.get(k))
    }

    /// One poll after the view bound the flips: they go to rest. True while there's more to do.
    pub fn release_flips(&mut self) -> bool {
        if !self.flips_live() {
            if !self.flips.is_empty() {
                self.flips.clear();
                self.flip_for = None;
                self.flip_arm = 0;
                self.flip_at = None;
            }
            return false;
        }
        match self.flip_arm {
            0 => false,
            1 => {
                self.flip_arm = 0;
                self.flip_at = Some(Instant::now());
                for fl in &self.flips {
                    fl.offset.set_with_velocity(fl.to.0, fl.speed.0);
                    fl.scale.set_with_velocity(fl.to.1, fl.speed.1);
                    fl.opacity.set(1.0);
                    fl.released.store(true, std::sync::atomic::Ordering::Relaxed);
                    for m in fl.marks.lock().unwrap_or_else(|e| e.into_inner()).iter() {
                        m.live.set_with_velocity(m.to, m.speed);
                    }
                }
                false
            }
            _ => {
                self.flip_arm -= 1;
                true
            }
        }
    }

    /// The flip binding page `i`, while it still belongs to the current view.
    pub fn flip(&self, i: usize) -> Option<&Flip> {
        self.flips_live().then(|| self.flip_raw(i)).flatten()
    }

    /// The pages to draw over `vis`: with those still moving off it, while they're beside it.
    pub fn with_flips(&self, vis: std::ops::Range<usize>) -> std::ops::Range<usize> {
        if !self.flips_live() {
            return vis;
        }
        let end = self.flip_first + self.flips.len();
        if end < vis.start || vis.end < self.flip_first {
            return vis;
        }
        vis.start.min(self.flip_first)..vis.end.max(end)
    }
}

fn just_off(at: [f32; 2], size: [f32; 2], viewport: [f32; 2]) -> [f32; 2] {
    [at[0].clamp(-size[0] - GAP, viewport[0] + GAP), at[1].clamp(-size[1] - GAP, viewport[1] + GAP)]
}

#[cfg(test)]
mod tests {
    use super::*;

    const VP: [f32; 2] = [960.0, 760.0];
    const FRAME: f64 = 1.0 / 60.0;

    /// Ten 600 × 800 pages in a column, at the top.
    fn column() -> View {
        let mut v = View::new();
        v.layout = Layout::arranged(std::sync::Arc::new(vec![Size::new(600.0, 800.0); 10]), 1.0, VP, 1.0, Arrange::default());
        (v.placed, v.viewport) = (true, VP);
        v
    }

    /// Frames from `t` until the glide lands: the scroll down after each.
    fn glide(v: &mut View, mut t: f64) -> Vec<f32> {
        let mut ys = Vec::new();
        while v.notching() {
            t += FRAME;
            v.step_notch(t, VP, 1.0);
            ys.push(v.scroll[1]);
            assert!(ys.len() < 60, "the glide never landed: {ys:?}");
        }
        ys
    }

    /// A notch moves a quarter of the way on its own frame, then glides on, every frame further
    /// and never past it, landing exactly there within its 0.24 s.
    #[test]
    fn a_notch_starts_on_its_frame_and_lands_exactly_without_overshoot() {
        let mut v = column();
        v.notch([0.0, 100.0], VP, 1.0, 10.0, true);
        assert_eq!(v.scroll[1], 25.0);
        let ys = glide(&mut v, 10.0);
        assert!(ys.windows(2).all(|w| w[0] <= w[1]) && ys.iter().all(|y| *y <= 100.0), "{ys:?}");
        assert_eq!(v.scroll[1], 100.0);
        assert!(ys.len() as f64 <= (NOTCH_GLIDE / FRAME).ceil(), "{} frames", ys.len());
    }

    /// Under Reduce Motion a notch lands at once, where it goes: on from a glide on its way.
    #[test]
    fn under_reduce_motion_a_notch_lands_at_once() {
        let mut v = column();
        v.notch([0.0, 100.0], VP, 1.0, 0.0, false);
        assert!(!v.notching());
        assert_eq!(v.scroll[1], 100.0);
        v.notch([0.0, 100.0], VP, 1.0, 1.0, true);
        v.notch([0.0, 100.0], VP, 1.0, 1.0 + FRAME, false);
        assert!(!v.notching());
        assert_eq!(v.scroll[1], 300.0);
    }

    /// Notches in a row add up without a stall or a step back; one the other way turns back from
    /// where the view is.
    #[test]
    fn notches_in_a_row_add_up_and_a_turn_goes_back_from_where_it_is() {
        let mut v = column();
        v.notch([0.0, 100.0], VP, 1.0, 0.0, true);
        v.step_notch(FRAME, VP, 1.0);
        let mid = v.scroll[1];
        v.notch([0.0, 100.0], VP, 1.0, 2.0 * FRAME, true);
        assert!(v.scroll[1] > mid, "the second notch stalled at {}", v.scroll[1]);
        let ys = glide(&mut v, 2.0 * FRAME);
        assert!(ys.windows(2).all(|w| w[0] <= w[1]), "{ys:?}");
        assert_eq!(v.scroll[1], 200.0);
        v.notch([0.0, 100.0], VP, 1.0, 1.0, true);
        v.step_notch(1.0 + FRAME, VP, 1.0);
        let at = v.scroll[1];
        v.notch([0.0, -100.0], VP, 1.0, 1.0 + 2.0 * FRAME, true);
        assert!(v.scroll[1] < at, "the turn didn't start back: {} from {at}", v.scroll[1]);
        glide(&mut v, 1.0 + 2.0 * FRAME);
        assert_eq!(v.scroll[1], at - 100.0);
    }

    /// A jump, a trackpad, a zoom or a scroll by other means ends a glide where they put the view:
    /// it never carries on from there.
    #[test]
    fn a_jump_a_trackpad_a_zoom_or_a_drag_ends_a_glide_where_it_is() {
        type End = fn(&mut View);
        let ends: [(&str, End); 5] = [
            ("go to", |v| v.go_to(5, None, VP, 1.0)),
            ("trackpad", |v| v.wheel(&WheelEvent::new(0.0, -10.0).precise(true), [0.0, 10.0], VP, 1.0)),
            ("zoom", |v| v.zoom_to(1.5, [0.0, 0.0], VP, 1.0)),
            ("drag", |v| {
                v.scroll[1] = 3000.0;
                v.apply_scroll(VP, 1.0);
            }),
            ("press", View::stop_notch),
        ];
        for (what, end) in ends {
            let mut v = column();
            v.notch([0.0, 100.0], VP, 1.0, 0.0, true);
            end(&mut v);
            let (at, zoom) = (v.scroll, v.zoom());
            v.step_notch(FRAME, VP, 1.0);
            v.step_notch(1.0, VP, 1.0);
            assert!(!v.notching() && v.scroll == at && v.zoom() == zoom, "{what}: {:?} became {:?}", at, v.scroll);
        }
    }

    /// Only a notched mouse wheel glides: never a precision touchpad, a trackpad's momentum or a
    /// touch pan.
    #[test]
    fn only_a_notched_wheel_glides() {
        let e = WheelEvent::new(0.0, -100.0);
        assert!(View::glides(&e.notch(true)));
        for other in [e, e.notch(true).precise(true), e.notch(true).momentum(true), e.notch(true).touch(true), e.precise(true)] {
            assert!(!View::glides(&other), "{other:?}");
        }
    }

    /// #707: sub-pixel touchpad deltas (below 0.5 / scale) accumulate smoothly on every native
    /// scale rather than being discarded by device-pixel snapping, and clamping at an end clears
    /// stale remainder so reversing responds immediately.
    #[test]
    fn subpixel_touchpad_deltas_accumulate_across_scales() {
        for (scale, step, count) in [(1.0_f32, 0.35_f32, 40), (1.5, 0.2, 40), (2.0, 0.15, 40)] {
            let mut v = column();
            v.layout = Layout::arranged(std::sync::Arc::new(vec![Size::new(600.0, 800.0); 10]), 1.0, VP, scale, Arrange::default());
            for i in 0..count {
                let phase = if i == 0 { GesturePhase::Began } else { GesturePhase::Moved };
                let e = WheelEvent::new(0.0, -step).precise(true).phase(phase).time(Some(i as f64 * FRAME));
                v.wheel_at(&e, [0.0, step], VP, scale, i as f64 * FRAME, false);
            }
            let expected = step * count as f32;
            assert!(
                (v.scroll[1] - expected).abs() <= 0.5 / scale + 1e-4,
                "scale {scale}: expected ~{expected}, got {}",
                v.scroll[1]
            );
            // Pushing past top (0.0) clears remainder so moving down again doesn't lag.
            let e_up = WheelEvent::new(0.0, 50.0).precise(true).phase(GesturePhase::Moved);
            v.wheel_at(&e_up, [0.0, -50.0], VP, scale, 1.0, false);
            assert_eq!(v.scroll[1], 0.0);
            assert_eq!(v.wheel_fraction[1], 0.0);
        }

        // Far edge where max rounds up to the next device pixel (e.g. A4 height or 1.5x scale):
        // sub-pixel reverse scrolling must leave the edge cleanly instead of stalling.
        for (scale, height, step) in [(1.0_f32, 1100.6_f32, 0.35_f32), (1.5, 1100.4, 0.2)] {
            let mut v = column();
            let vp = [960.0, 600.0];
            v.layout.height = height;
            v.scroll[1] = height - vp[1];
            v.apply_scroll(vp, scale);
            let at_bottom = v.scroll[1];
            for i in 0..20 {
                let phase = if i == 0 { GesturePhase::Began } else { GesturePhase::Moved };
                let e = WheelEvent::new(0.0, step).precise(true).phase(phase).time(Some(i as f64 * FRAME));
                v.wheel_at(&e, [0.0, -step], vp, scale, i as f64 * FRAME, false);
            }
            let expected = (height - vp[1]) - step * 20.0;
            assert!(
                v.scroll[1] < at_bottom && (v.scroll[1] - expected).abs() <= 0.5 / scale + 1e-4,
                "scale {scale} max {}: stalled or drifted from {at_bottom} (got {}, want ~{expected})",
                height - vp[1],
                v.scroll[1]
            );
        }

        // Elastic (macOS) sub-pixel reverse scrolling at a rounded-up far edge must neither
        // invent phantom positive `over` nor double-count the snap offset, and bottom rubber-band
        // stretch/unwind must remain exact.
        for (scale, height, step, count) in [(1.0_f32, 1100.6_f32, 0.35_f32, 20), (1.0, 1100.6, 0.05, 20), (1.5, 1100.4, 0.2, 20)] {
            let mut v = column();
            let vp = [960.0, 600.0];
            v.layout.height = height;
            v.scroll[1] = height - vp[1];
            v.apply_scroll(vp, scale);
            let at_bottom = v.scroll[1];
            for _ in 0..count {
                v.pan_fractional([0.0, -step], true, vp, scale);
                assert_eq!(v.over[1], 0.0, "elastic reverse step invented phantom over at scale {scale}");
            }
            let expected = (height - vp[1]) - step * count as f32;
            assert!(
                v.scroll[1] < at_bottom && (v.scroll[1] - expected).abs() <= 0.5 / scale + 1e-4,
                "elastic scale {scale} step {step}: got {}, want ~{expected}",
                v.scroll[1]
            );
        }
        let mut v = column();
        let vp = [960.0, 600.0];
        v.layout.height = 1100.6;
        v.scroll[1] = 1100.6 - vp[1];
        v.apply_scroll(vp, 1.0);
        assert_eq!(v.scroll[1], 501.0);
        v.pan_fractional([0.0, 20.0], true, vp, 1.0);
        assert!((v.over[1] - 20.0).abs() < 1e-4, "expected exact +20.0 bottom over, got {}", v.over[1]);
        v.pan_fractional([0.0, -25.0], true, vp, 1.0);
        assert_eq!(v.over[1], 0.0);
        let want = (1100.6 - vp[1]) - 5.0;
        assert!((v.scroll[1] + v.wheel_fraction[1] - want).abs() < 1e-3, "got scroll={} frac={} want={want}", v.scroll[1], v.wheel_fraction[1]);

        // Elastic stretch & unwind at rounded-down far edges (snap(max) < max): sub-pixel pulls
        // must accumulate smoothly into `over` without stalling or dropping `max - snap(max)`.
        let mut v = column();
        v.layout.height = 1100.4;
        v.scroll[1] = 1100.4 - vp[1];
        v.apply_scroll(vp, 1.0);
        assert_eq!(v.scroll[1], 500.0);
        for _ in 0..40 {
            v.pan_fractional([0.0, 0.35], true, vp, 1.0);
        }
        let want_over = 40.0 * 0.35 - (1100.4 - vp[1] - 500.0);
        assert!((v.over[1] - want_over).abs() < 1e-2, "rounded-down elastic stretch: got {}, want ~{want_over}", v.over[1]);
        v.pan_fractional([0.0, -(want_over + 0.4)], true, vp, 1.0);
        assert_eq!(v.over[1], 0.0);
        assert!((v.scroll[1] + v.wheel_fraction[1] - 500.0).abs() < 1e-2);

        // Non-elastic `View::pan` (bar drag / compare) passing `max - scroll` at a rounded-up
        // far edge must remain pinned without 1 px oscillation.
        let mut v = column();
        v.layout.height = 1100.625;
        v.scroll[1] = 1100.625 - vp[1];
        v.apply_scroll(vp, 1.0);
        assert_eq!(v.scroll[1], 501.0);
        v.pan([0.0, (1100.625 - vp[1]) - v.scroll[1]], false, vp, 1.0);
        assert_eq!(v.scroll[1], 501.0);

        // Unwinding macOS elastic rubber-band overscroll at the top must never leak unwound `over`
        // distance into `wheel_fraction`.
        let mut v = column();
        v.pan_fractional([0.0, -20.0], true, VP, 1.0);
        assert_eq!(v.scroll[1], 0.0);
        assert_eq!(v.over[1], -20.0);
        v.pan_fractional([0.0, 25.0], true, VP, 1.0);
        assert_eq!(v.over[1], 0.0);
        assert_eq!(v.scroll[1], 5.0);
        assert_eq!(v.wheel_fraction[1], 0.0);
        v.pan_fractional([0.0, 1.0], true, VP, 1.0);
        assert_eq!(v.scroll[1], 6.0);
    }

    /// #707: a phased touchpad flick with synthesized coasting fits release velocity, decelerates
    /// monotonically along Rune's exponential decay curve without stalling in its sub-pixel tail,
    /// and lands cleanly (and clamps at document ends without overshoot).
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn touchpad_coast_tracks_velocity_decays_exponentially_and_lands() {
        let mut v = column();
        let events = [(0.0, GesturePhase::Began, 24.0_f32), (FRAME, GesturePhase::Moved, 24.0), (2.0 * FRAME, GesturePhase::Moved, 24.0), (3.0 * FRAME, GesturePhase::Ended, 0.0)];
        for (t, phase, dy) in events {
            let e = WheelEvent::new(0.0, -dy).precise(true).phase(phase).time(Some(t));
            v.wheel_at(&e, [0.0, dy], VP, 1.0, t, true);
        }
        assert!(v.coasting(), "phased flick must start coasting");
        let start_y = v.scroll[1];
        assert_eq!(start_y, 72.0);
        let expected_v0 = 24.0 / FRAME; // 1440 pt/s
        let expected_dist = expected_v0 / SCROLL_DECAY;
        let mut t = 3.0 * FRAME;
        let mut ys = vec![start_y];
        let mut frames = 0;
        while v.coasting() {
            t += FRAME;
            v.step_coast(t, VP, 1.0, true);
            ys.push(v.scroll[1]);
            frames += 1;
            assert!(frames < 400, "coast never landed after {frames} frames: last={}", v.scroll[1]);
        }
        assert!(frames > 20, "expected smooth multi-frame decay tail, got {frames} frames");
        assert!(ys.windows(2).all(|w| w[0] <= w[1]), "coast stepped backwards: {ys:?}");
        let traveled = f64::from(v.scroll[1] - start_y);
        assert!(
            (traveled - expected_dist).abs() < 3.0,
            "expected coast distance ~{expected_dist:.1} pt, got {traveled:.1} pt"
        );
        assert_eq!(v.gesture, Gesture::Idle);
    }

    /// #707: resting fingers >= FLING_HOLD before lifting, cancelled gestures, unphased deltas,
    /// and OS-supplied momentum events (macOS/Windows) must never trigger synthetic coasting, and
    /// brief finger-lift micro-pullbacks must not reverse coast direction.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn touchpad_hold_cancel_native_momentum_and_pullback_rules() {
        // 1. Resting >= FLING_HOLD before lift -> stops dead.
        let mut v = column();
        for (t, phase, dy) in [(0.0, GesturePhase::Began, 25.0), (FRAME, GesturePhase::Moved, 25.0), (FRAME + FLING_HOLD + 0.01, GesturePhase::Ended, 0.0)] {
            let e = WheelEvent::new(0.0, -dy).precise(true).phase(phase).time(Some(t));
            v.wheel_at(&e, [0.0, dy], VP, 1.0, t, true);
        }
        assert!(!v.coasting(), "holding before lift must not coast");

        // 2. Cancelled Ended -> no coast.
        let mut v = column();
        for (t, phase, dy, cancelled) in [(0.0, GesturePhase::Began, 25.0, false), (FRAME, GesturePhase::Moved, 25.0, false), (2.0 * FRAME, GesturePhase::Ended, 0.0, true)] {
            let e = WheelEvent::new(0.0, -dy).precise(true).phase(phase).cancelled(cancelled).time(Some(t));
            v.wheel_at(&e, [0.0, dy], VP, 1.0, t, true);
        }
        assert!(!v.coasting(), "cancelled gesture must not coast");

        // 3. OS-supplied e.momentum == true -> never synthesizes a second coast.
        let mut v = column();
        for (t, phase, dy, mom) in [(0.0, GesturePhase::Began, 25.0, false), (FRAME, GesturePhase::Moved, 25.0, false), (2.0 * FRAME, GesturePhase::Moved, 20.0, true), (3.0 * FRAME, GesturePhase::Ended, 0.0, true)] {
            let e = WheelEvent::new(0.0, -dy).precise(true).phase(phase).momentum(mom).time(Some(t));
            v.wheel_at(&e, [0.0, dy], VP, 1.0, t, true);
        }
        assert!(!v.coasting(), "native OS momentum must never double-coast");

        // 4. Unphased Moved -> no synthetic coast.
        let mut v = column();
        for i in 0..4 {
            let t = i as f64 * FRAME;
            let e = WheelEvent::new(0.0, -25.0).precise(true).time(Some(t));
            v.wheel_at(&e, [0.0, 25.0], VP, 1.0, t, true);
        }
        assert!(!v.coasting(), "unphased wheel stream must not coast");

        // 5. Brief finger-lift micro-pullback (< REVERSAL_HYSTERESIS) keeps forward coast direction.
        let mut v = column();
        let seq = [(0.0, GesturePhase::Began, 30.0), (FRAME, GesturePhase::Moved, 30.0), (2.0 * FRAME, GesturePhase::Moved, 30.0), (2.0 * FRAME + 0.004, GesturePhase::Moved, -2.0), (3.0 * FRAME, GesturePhase::Ended, 0.0)];
        for (t, phase, dy) in seq {
            let e = WheelEvent::new(0.0, -dy).precise(true).phase(phase).time(Some(t));
            v.wheel_at(&e, [0.0, dy], VP, 1.0, t, true);
        }
        assert!(v.coasting());
        let at_lift = v.scroll[1];
        v.step_coast(4.0 * FRAME, VP, 1.0, true);
        assert!(v.scroll[1] > at_lift, "micro-pullback reversed coast: {} <= {at_lift}", v.scroll[1]);
    }

    /// #707: a touchpad coast stops immediately on new touch (Began), press, jump, zoom, notched
    /// wheel, or Reduce Motion.
    #[test]
    #[cfg(not(target_arch = "wasm32"))]
    fn touchpad_coast_cancels_on_touch_press_jump_zoom_notch_and_reduce_motion() {
        let start_coast = || {
            let mut v = column();
            for (t, phase, dy) in [(0.0, GesturePhase::Began, 30.0), (FRAME, GesturePhase::Moved, 30.0), (2.0 * FRAME, GesturePhase::Ended, 0.0)] {
                let e = WheelEvent::new(0.0, -dy).precise(true).phase(phase).time(Some(t));
                v.wheel_at(&e, [0.0, dy], VP, 1.0, t, true);
            }
            assert!(v.coasting());
            v
        };
        type Cancel = fn(&mut View);
        let cancels: [(&str, Cancel); 5] = [
            ("touch began", |v| v.wheel_at(&WheelEvent::new(0.0, 0.0).precise(true).phase(GesturePhase::Began).time(Some(3.0 * FRAME)), [0.0, 0.0], VP, 1.0, 3.0 * FRAME, true)),
            ("press", View::stop_scroll_motion),
            ("jump", |v| v.go_to(5, None, VP, 1.0)),
            ("zoom", |v| v.zoom_to(1.5, [0.0, 0.0], VP, 1.0)),
            ("notch", |v| v.notch([0.0, 100.0], VP, 1.0, 3.0 * FRAME, false)),
        ];
        for (what, cancel) in cancels {
            let mut v = start_coast();
            cancel(&mut v);
            let at = v.scroll;
            assert!(!v.coasting(), "{what} left coast active");
            assert!(!v.step_coast(4.0 * FRAME, VP, 1.0, true), "{what} stepped coast after cancel");
            assert_eq!(v.scroll, at, "{what} moved scroll after cancel");
        }
        // Reduce Motion mid-coast stops immediately on the next step.
        let mut v = start_coast();
        let at = v.scroll;
        assert!(!v.step_coast(3.0 * FRAME, VP, 1.0, false));
        assert!(!v.coasting());
        assert_eq!(v.scroll, at);
    }

    fn build_pdf(objects: &[String]) -> Vec<u8> {
        let mut out = String::from("%PDF-1.7\n");
        let mut offsets = Vec::new();
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out += &format!("{} 0 obj\n{body}\nendobj\n", i + 1);
        }
        let xref = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1);
        for offset in offsets {
            out += &format!("{offset:010} 00000 n \n");
        }
        out += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1);
        out.into_bytes()
    }

    /// A one-page PDF with a text block and one URI link, permanently rotated by `rotate`.
    fn rotated_pdf(rotate: u16) -> Vec<u8> {
        let body = "BT /F1 12 Tf 1 0 0 1 72 692 Tm (Alpha bravo charlie) Tj 0 -18 Td (Delta echo foxtrot) Tj ET\n";
        build_pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
            format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate {rotate} /Annots [5 0 R] /Contents 4 0 R /Resources << /Font << /F1 6 0 R >> >> >>"),
            format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()),
            "<< /Type /Annot /Subtype /Link /Rect [100 200 260 280] /A << /S /URI /URI (https://example.org/rot) >> /Border [0 0 0] >>".into(),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        ])
    }

    fn view_with(sizes: Vec<Size>, fit: Fit, arrange: Arrange, rotation: Rotation, viewport: [f32; 2], scale: f32) -> View {
        let sizes = std::sync::Arc::new(sizes);
        let mut v = View::new();
        v.fit = fit;
        let zoom = fit_zoom_of_scaled_rotated(&sizes, 0, arrange, rotation, fit, viewport, 1.0).unwrap_or(1.0);
        v.layout = Layout::arranged_rotated(sizes, zoom, viewport, scale, arrange, rotation);
        v.scroll = [(v.layout.width - viewport[0]).max(0.0) * 0.5, 0.0];
        (v.placed, v.viewport) = (true, viewport);
        v.apply_scroll(viewport, scale);
        v
    }

    fn assert_close(a: f32, b: f32, tol: f32, what: &str) {
        assert!((a - b).abs() <= tol, "{what}: {a} != {b} (tol {tol})");
    }

    #[test]
    fn set_rotation_recomputes_fits_and_preserves_custom_zoom() {
        let vp = [960.0, 760.0];
        let sizes = vec![Size::new(600.0, 800.0)];
        for fit in [Fit::Width, Fit::Page] {
            let mut v = view_with(sizes.clone(), fit, Arrange::default(), Rotation::Cw0, vp, 1.0);
            for rotation in Rotation::ALL {
                v.set_rotation(rotation, vp, 1.0);
                assert_eq!(v.rotation(), rotation);
                assert_eq!(v.layout.rotation, rotation);
                let expected = fit_zoom_of_scaled_rotated(&v.layout.sizes, 0, v.layout.arrange, rotation, fit, vp, 1.0).unwrap();
                assert_close(v.zoom(), expected, 1.0 / 256.0 + 1e-4, "fit zoom after rotation");
                let disp = v.layout.display_size(0);
                let page = v.layout.page_rect(0);
                assert_close(page.width(), disp.w * v.zoom(), 1e-3, "page width");
                assert_close(page.height(), disp.h * v.zoom(), 1e-3, "page height");
                if fit == Fit::Width {
                    let maxy = (v.layout.height - vp[1]).max(0.0);
                    let expected = (v.layout.tops[0] - GAP).clamp(0.0, maxy);
                    assert_close(v.scroll[1], expected, 1.0, "top of page kept at rotation");
                    let top = page.y0 - v.scroll[1];
                    assert!(top >= 0.0 && top <= vp[1], "{rotation:?} page top {top} not in viewport {}", vp[1]);
                }
            }
        }
        // A custom zoom is kept across every rotation.
        let mut v = View::new();
        v.fit = Fit::None;
        v.layout = Layout::arranged(std::sync::Arc::new(sizes.clone()), 2.0, vp, 1.0, Arrange::default());
        (v.placed, v.viewport) = (true, vp);
        v.apply_scroll(vp, 1.0);
        let before = v.zoom();
        for rotation in [Rotation::Cw90, Rotation::Cw180, Rotation::Cw270, Rotation::Cw0] {
            v.set_rotation(rotation, vp, 1.0);
            assert_eq!(v.rotation(), rotation);
            assert_close(v.zoom(), before, 1e-4, "custom zoom");
            assert_eq!(v.fit, Fit::None);
        }
    }

    #[test]
    fn set_rotation_keeps_the_viewport_center_page_point_fixed_when_zoomed_in() {
        let vp = [960.0, 760.0];
        let sizes = std::sync::Arc::new(vec![Size::new(600.0, 800.0)]);
        let mut v = View::new();
        v.fit = Fit::None;
        v.layout = Layout::arranged(sizes, 2.0, vp, 1.0, Arrange::default());
        (v.placed, v.viewport) = (true, vp);
        let anchor = [vp[0] * 0.5, vp[1] * 0.5];
        // Put a point well inside the page at the viewport center, with scroll room on every axis.
        let center = Point::new(v.layout.lefts[0] + 300.0 * v.zoom(), v.layout.tops[0] + 400.0 * v.zoom());
        v.scroll = [center.x - anchor[0], center.y - anchor[1]];
        v.apply_scroll(vp, 1.0);
        for rotation in [Rotation::Cw90, Rotation::Cw180, Rotation::Cw270, Rotation::Cw0] {
            let before = v.layout.to_page(Point::new(v.scroll[0] + anchor[0], v.scroll[1] + anchor[1]));
            v.set_rotation(rotation, vp, 1.0);
            let after = v.layout.to_page(Point::new(v.scroll[0] + anchor[0], v.scroll[1] + anchor[1]));
            assert_eq!(after.0, before.0, "{rotation:?} center page changed");
            let tol = 1.0 / v.zoom() + 1e-3;
            assert_close(after.1.x, before.1.x, tol, "center page x");
            assert_close(after.1.y, before.1.y, tol, "center page y");
        }
    }

    #[test]
    fn set_rotation_two_up_spread_fits_and_hit_page_round_trips() {
        let vp = [1400.0, 900.0];
        let sizes = vec![Size::new(600.0, 800.0), Size::new(800.0, 600.0)];
        let arrange = Arrange { per_row: 2, cover: false, r2l: false };
        let mut v = view_with(sizes.clone(), Fit::Page, arrange, Rotation::Cw0, vp, 1.0);
        for rotation in Rotation::ALL {
            v.set_rotation(rotation, vp, 1.0);
            assert_eq!(v.layout.rotation, rotation);
            let m = row_size_rotated(&sizes, arrange, 0, rotation);
            let cols = 2.0;
            let zw = (vp[0] - (cols + 1.0) * GAP) / (cols * m.w);
            let zh = (vp[1] - 2.0 * GAP) / m.h;
            let expected = zw.min(zh).clamp(MIN_ZOOM, MAX_ZOOM);
            assert_close(v.zoom(), expected, 1.0 / 256.0 + 1e-4, "spread fit");
            for (i, raw) in sizes.iter().enumerate() {
                assert_eq!(v.layout.display_size(i), rotation.size(*raw));
                assert_close(v.layout.page_rect(i).width(), rotation.size(*raw).w * v.zoom(), 1e-3, "spread page width");
            }
            assert!(v.layout.lefts[0] < v.layout.lefts[1], "spread keeps left-to-right order");
            for (page, raw) in sizes.iter().enumerate() {
                let core = Point::new(raw.w * 0.37, raw.h * 0.63);
                let content = v.layout.to_view(page, core);
                let (hit_page, hit) = v.hit_page(content.x - v.scroll[0], content.y - v.scroll[1]).unwrap();
                assert_eq!(hit_page, page, "{rotation:?} hit page");
                let tol = 1.0 / v.zoom() + 0.1;
                assert_close(hit.x, core.x, tol, "hit page point x");
                assert_close(hit.y, core.y, tol, "hit page point y");
            }
        }
    }

    #[test]
    fn fit_page_rotation_keeps_the_current_page() {
        let vp = [960.0, 760.0];
        let sizes = vec![Size::new(600.0, 800.0); 10];
        let mut v = view_with(sizes, Fit::Page, Arrange::default(), Rotation::Cw0, vp, 1.0);
        v.go_to(6, None, vp, 1.0);
        let before = v.current_page(vp);
        assert_eq!(before, 6);
        for rotation in [Rotation::Cw90, Rotation::Cw180, Rotation::Cw270, Rotation::Cw0] {
            v.set_rotation(rotation, vp, 1.0);
            assert_eq!(v.current_page(vp), 6, "{rotation:?} current page");
        }
    }

    #[test]
    fn pdf_rotate_and_view_rotation_compose_for_text_highlights_and_links() {
        let vp = [1400.0, 1400.0];
        for pdf_rotate in [0u16, 90, 180, 270] {
            let doc = Document::from_bytes(rotated_pdf(pdf_rotate), None).unwrap();
            let raw = doc.page_size(0).unwrap();
            let pdf_shape = Rotation::from_degrees(i32::from(pdf_rotate)).size(Size::new(612.0, 792.0));
            assert_close(raw.w, pdf_shape.w, 0.01, "pdf rotate width");
            assert_close(raw.h, pdf_shape.h, 0.01, "pdf rotate height");
            let text = doc.text_page(0).unwrap();
            assert!(text.chars.len() >= 20, "/Rotate {pdf_rotate}: text extracted");
            let links = doc.links(0);
            assert_eq!(links.len(), 1, "/Rotate {pdf_rotate}: one link");
            let target = links[0].target.clone();
            let link_rect = reader_core::Rect::new(links[0].rect[0], links[0].rect[1], links[0].rect[2], links[0].rect[3]);
            for view_rot in Rotation::ALL {
                let mut v = view_with(doc.page_sizes(), Fit::Page, Arrange::default(), view_rot, vp, 1.0);
                assert_eq!(v.layout.display_size(0), view_rot.size(raw), "/Rotate {pdf_rotate} + {view_rot:?} display size");

                // Text hit-testing at the first character's center round-trips through the composed view.
                let char_center = text.chars[0].quad.bbox().center();
                let content = v.layout.to_view(0, char_center);
                let (lx, ly) = (content.x - v.scroll[0], content.y - v.scroll[1]);
                assert!(lx >= 0.0 && lx <= vp[0] && ly >= 0.0 && ly <= vp[1], "char visible");
                let (page, hit) = v.hit_page(lx, ly).unwrap();
                assert_eq!(page, 0);
                assert_close(hit.x, char_center.x, 0.75, "char hit x");
                assert_close(hit.y, char_center.y, 0.75, "char hit y");

                // Selection/search rectangles map to the same display-local pixels as the text itself.
                let page_rect = v.layout.page_rect(0);
                for rect in text.range_rects(0..text.chars.len().min(8)) {
                    let local = v.layout.rect_to_local(0, rect);
                    let core_center = v.layout.to_view(0, rect.center());
                    assert_close(local.center().x, core_center.x - page_rect.x0, 0.1, "rect_to_local x");
                    assert_close(local.center().y, core_center.y - page_rect.y0, 0.1, "rect_to_local y");
                    let display = view_rot.rect_to_display(rect, raw);
                    assert_close(local.x0, display.x0 * v.zoom(), 0.1, "rect_to_local x0");
                    assert_close(local.y0, display.y0 * v.zoom(), 0.1, "rect_to_local y0");
                    assert_close(local.width(), display.width() * v.zoom(), 0.1, "rect_to_local width");
                    assert_close(local.height(), display.height() * v.zoom(), 0.1, "rect_to_local height");
                }

                // Link hit-testing maps the same core page point through pdf and view rotations.
                let link_center = link_rect.center();
                let lc = v.layout.to_view(0, link_center);
                let hit = v.link_at(&doc, lc.x - v.scroll[0], lc.y - v.scroll[1]).expect("link hit");
                assert_eq!(hit.target, target, "/Rotate {pdf_rotate} + {view_rot:?} link target");
            }
        }
    }
}
