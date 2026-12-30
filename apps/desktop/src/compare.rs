//! Compare: a split of two documents, old on the left and new on the right, with what changed
//! marked on both, a change map over the new pane's right edge, Next and Previous Change, a
//! Changes list in the sidebar, and sync by matched content. The diff is `reader_core::compare`'s,
//! run on a worker from the page in view outward; each region
//! lands once, final.

use crate::app::App;
use crate::tab::{Tab, View};
use reader_core::compare::{self, Alignment, Change, Kind, Subject};
use reader_core::{CancelToken, Rect, Size};
use reader_i18n::t;
use rune::{Color, Cursor, Drag, El, Icon, Live, Phase, Pixels, PointerEvent, Tx, col, el, row, text};
use rune_kit::shell::SidebarRow;
use rune_kit::{Button, ButtonVariant, ControlSize, IconButton, IconButtonVariant, Kit};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::mpsc::{Receiver, channel};
use rune::time::Instant;
use std::time::Duration;

/// The change map: its width and its lanes' (old, then new), in points.
pub const MAP_W: f32 = 20.0;
const LANE: f32 = 8.0;
/// The shortest tick.
const TICK: f32 = 2.0;
/// The follower glides when content sync would move it more than this share of its height in
/// one step (one side has content the other hasn't).
const GLIDE: f32 = 0.6;

static UP: Icon = Icon { name: "change-up", view: 16.0, body: r#"<path d="M4 10L8 6L12 10" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"# };
static DOWN: Icon = Icon { name: "change-down", view: 16.0, body: r#"<path d="M4 6L8 10L12 6" fill="none" stroke="currentColor" stroke-linecap="round" stroke-linejoin="round"/>"# };

enum Msg {
    Aligned(Alignment),
    Region(Vec<Change>),
    Progress(usize, usize),
    Done,
    Failed(String),
}

pub struct Compare {
    /// The old (left) and new (right) tabs, and the documents compared: an edit makes a new one,
    /// and the comparison runs again.
    pub old: u64,
    pub new: u64,
    docs: (u64, u64),
    cancel: CancelToken,
    rx: Receiver<Msg>,
    started: Instant,
    pub done: bool,
    failed: bool,
    progress: (usize, usize),
    pub changes: Vec<Change>,
    /// `changes` in reading order of the new document (each change's place there).
    pub order: Vec<usize>,
    places: Vec<f32>,
    /// The changes with something on each page: the old side's, the new side's.
    on: [HashMap<usize, Vec<usize>>; 2],
    /// Where Next and Previous are: a place in `order`.
    pub current: Option<usize>,
    map: Option<Map>,
    little: bool,
    /// The follower gliding to its place by content: its side, and the target of its centre in
    /// its document's points (`Map`).
    glide: Option<(usize, f32)>,
    /// The change map's viewport box (live, so scrolling doesn't rebuild the map), and its ticks
    /// drawn once into one bitmap.
    view_box: Live<[f32; 4]>,
    raster: RefCell<Option<(RasterKey, Pixels)>>,
    hover: Option<(f32, Instant)>,
    hover_shown: bool,
    drag: Option<f32>,
    stale: Option<Instant>,
    /// Where the leader's centre was last (its side, in its document's points): a glide hands
    /// back to following 1:1 once it's within two of the leader's steps.
    last_lead: Option<(usize, f32)>,
}

impl Drop for Compare {
    fn drop(&mut self) {
        self.cancel.cancel();
    }
}

#[derive(Clone, Copy, PartialEq)]
struct RasterKey {
    changes: usize,
    current: Option<usize>,
    w: u32,
    h: u32,
    dark: bool,
}

// ---- Content: the documents' pages stacked, and the anchors between them ----

/// Both documents' pages stacked in points (zoom-independent), and the alignment's anchors
/// there: matched lines, and the tops and bottoms of paired pages.
pub struct Map {
    cum: [Vec<f32>; 2],
    at: [Vec<f32>; 2],
}

impl Map {
    pub fn new(sizes: [&[Size]; 2], al: &Alignment) -> Self {
        let cum = sizes.map(|s| {
            let mut v = Vec::with_capacity(s.len() + 1);
            let mut y = 0.0;
            v.push(0.0);
            for p in s {
                y += p.h;
                v.push(y);
            }
            v
        });
        let mut m = Self { cum, at: [Vec::new(), Vec::new()] };
        let mut pairs: Vec<(f32, f32)> = vec![(0.0, 0.0)];
        for p in &al.pages {
            if let (Some(a), Some(b)) = (p.a, p.b) {
                pairs.push((m.g(0, a, 0.0), m.g(1, b, 0.0)));
                pairs.push((m.g(0, a + 1, 0.0), m.g(1, b + 1, 0.0)));
            }
        }
        pairs.extend(al.anchors.iter().map(|x| (m.g(0, x.a.0, x.a.1), m.g(1, x.b.0, x.b.1))));
        pairs.push((m.total(0), m.total(1)));
        pairs.sort_by(|x, y| x.1.total_cmp(&y.1).then(x.0.total_cmp(&y.0)));
        // Anchors go forward on both sides: one that would go back on the old side is dropped.
        let mut last = f32::MIN;
        for (a, b) in pairs {
            if a >= last {
                m.at[0].push(a);
                m.at[1].push(b);
                last = a;
            }
        }
        m
    }

    pub fn total(&self, side: usize) -> f32 {
        *self.cum[side].last().unwrap_or(&0.0)
    }

    /// A page's point (y from its top) as a place in its document.
    pub fn g(&self, side: usize, page: usize, y: f32) -> f32 {
        let c = &self.cum[side];
        if c.len() < 2 {
            return 0.0;
        }
        let p = page.min(c.len() - 1);
        let h = if p + 1 < c.len() { c[p + 1] - c[p] } else { 0.0 };
        c[p] + y.clamp(0.0, h)
    }

    /// A place in a document as its page and the y from that page's top.
    pub fn page_of(&self, side: usize, g: f32) -> (usize, f32) {
        let c = &self.cum[side];
        if c.len() < 2 {
            return (0, 0.0);
        }
        let p = c.partition_point(|t| *t <= g).saturating_sub(1).min(c.len() - 2);
        (p, (g - c[p]).max(0.0))
    }

    /// The place on the other side matching `g` on `side`.
    pub fn across(&self, side: usize, g: f32) -> f32 {
        across(&self.at[side], &self.at[1 - side], g)
    }
}

/// Linearly between the neighbouring anchors (`from` increasing, `to` their partners); 1:1
/// before the first and after the last. Content one side has and the other hasn't is a stretch
/// of anchors close on one side and far apart on the other: the follower holds still while the
/// leader passes its own, and races through the follower's.
pub fn across(from: &[f32], to: &[f32], x: f32) -> f32 {
    let n = from.len();
    if n == 0 {
        return x;
    }
    let i = from.partition_point(|v| *v <= x);
    if i == 0 {
        return to[0] - (from[0] - x);
    }
    if i == n {
        return to[n - 1] + (x - from[n - 1]);
    }
    let (f0, f1, t0, t1) = (from[i - 1], from[i], to[i - 1], to[i]);
    if f1 - f0 <= 1e-3 {
        return t1;
    }
    t0 + (x - f0) / (f1 - f0) * (t1 - t0)
}

/// A view's centre (or any content y) as a place in its document, and back.
fn view_g(m: &Map, side: usize, v: &View, y: f32) -> f32 {
    let l = &v.layout;
    if l.is_empty() {
        return 0.0;
    }
    let p = l.page_at(y).min(l.len() - 1);
    m.g(side, p, (y - l.tops[p]) / l.zoom.max(1e-4))
}

fn g_view(m: &Map, side: usize, v: &View, g: f32) -> f32 {
    let l = &v.layout;
    let (p, y) = m.page_of(side, g);
    let p = p.min(l.len().saturating_sub(1));
    l.tops.get(p).copied().unwrap_or(0.0) + y * l.zoom
}

// ---- The change map's ticks ----

/// What a tick is of: the old side's deletions, the new side's insertions, a move (both), or a
/// region of pixels (hollow).
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum Mark {
    Delete,
    Insert,
    Move,
    Graphic,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Tick {
    /// 0: the old side's lane, 1: the new side's.
    pub lane: u8,
    pub mark: Mark,
    /// Points from the strip's top.
    pub y0: f32,
    pub y1: f32,
}

/// Ticks for spans at places `(lane, mark, g0, g1)` in the new document (`total` points long) on
/// a strip `h` points tall: each at least `TICK` tall, overlapping ones of a lane and mark merged.
pub fn ticks(items: &[(u8, Mark, f32, f32)], total: f32, h: f32) -> Vec<Tick> {
    if total <= 0.0 || h <= 0.0 {
        return Vec::new();
    }
    let k = h / total;
    let mut v: Vec<Tick> = items
        .iter()
        .map(|&(lane, mark, g0, g1)| {
            let y0 = (g0.min(g1) * k).clamp(0.0, (h - TICK).max(0.0));
            Tick { lane, mark, y0, y1: (g0.max(g1) * k).max(y0 + TICK).min(h) }
        })
        .collect();
    v.sort_by(|a, b| (a.lane, a.mark).cmp(&(b.lane, b.mark)).then(a.y0.total_cmp(&b.y0)));
    let mut out: Vec<Tick> = Vec::with_capacity(v.len());
    for t in v {
        match out.last_mut() {
            Some(p) if p.lane == t.lane && p.mark == t.mark && t.y0 <= p.y1 => p.y1 = p.y1.max(t.y1),
            _ => out.push(t),
        }
    }
    out
}

/// Where a change's spans are, as ticks in the new document's places: the old side's mapped
/// across by the alignment.
fn items(m: &Map, c: &Change, out: &mut Vec<(u8, Mark, f32, f32)>) {
    for (side, s) in [(0usize, &c.a), (1, &c.b)] {
        let Some(s) = s else { continue };
        let mark = match (c.kind, c.on) {
            (Kind::Move, _) => Mark::Move,
            (_, Subject::Graphic) => Mark::Graphic,
            _ if side == 0 => Mark::Delete,
            _ => Mark::Insert,
        };
        for sp in &s.spans {
            let (y0, y1) = span_extent(sp);
            let (g0, g1) = (m.g(side, sp.page, y0), m.g(side, sp.page, y1.unwrap_or(f32::MAX)));
            let (g0, g1) = if side == 0 { (m.across(0, g0), m.across(0, g1)) } else { (g0, g1) };
            out.push((side as u8, mark, g0, g1));
        }
    }
}

/// A span's top and bottom on its page (no rectangles: the whole page).
fn span_extent(sp: &compare::Span) -> (f32, Option<f32>) {
    if sp.rects.is_empty() {
        return (0.0, None);
    }
    (sp.rects.iter().map(|r| r.y0).fold(f32::MAX, f32::min), Some(sp.rects.iter().map(|r| r.y1).fold(f32::MIN, f32::max)))
}

// ---- Starting, stopping, the worker ----

/// The split is a comparison now: left is old, right is new. It starts once both documents are
/// open (`poll`).
pub fn begin(s: &mut App) {
    let Some(sp) = &mut s.split else { return };
    if sp.choosing() || sp.same() {
        return;
    }
    sp.compare = true;
    s.compare = None;
    start_if_ready(s);
    crate::edit::show_panel(s, crate::edit::Panel::Changes);
    s.mark_dirty();
}

/// Stop Comparing: back to the plain split.
pub fn stop(s: &mut App) {
    if let Some(sp) = &mut s.split {
        sp.compare = false;
    }
    s.compare = None;
    if s.edit.panel == crate::edit::Panel::Changes {
        s.edit.panel = crate::edit::Panel::Pages;
        crate::edit::sync_panel(s);
    }
    s.mark_dirty();
}

pub fn active(s: &App) -> bool {
    s.compare.is_some()
}

/// The tab is the new side of the comparison (its pane has the change map).
pub fn is_new(s: &App, id: u64) -> bool {
    s.compare.as_ref().is_some_and(|c| c.new == id && c.map.is_some())
}

/// Comparing, with this tab on its old (0) or new (1) side.
fn side_of(c: &Compare, id: u64) -> Option<usize> {
    if id == c.old {
        Some(0)
    } else if id == c.new {
        Some(1)
    } else {
        None
    }
}

fn start_if_ready(s: &mut App) {
    let Some(sp) = s.split.as_ref().filter(|sp| sp.compare && !sp.choosing() && !sp.same()) else { return };
    if s.compare.is_some() || !crate::split::shown(s) {
        return;
    }
    let (Some(old), Some(new)) = (sp.sides[0], sp.sides[1]) else { return };
    let tab = |id: u64| s.tabs.iter().find(|t| t.id == id);
    let (Some(ta), Some(tb)) = (tab(old), tab(new)) else { return };
    let (Some(da), Some(db)) = (ta.doc.clone(), tb.doc.clone()) else { return };
    // Form values are read from the files, only for documents that have fields.
    let (fa, fb) = ((!ta.edit.fields.is_empty()).then(|| ta.path.clone()), (!tb.edit.fields.is_empty()).then(|| tb.path.clone()));
    let (pa, pb) = (ta.path.clone(), tb.path.clone());
    let view = tb.view.vis.current;
    let (cancel, (tx, rx)) = (CancelToken::new(), channel());
    let (c2, waker, trace) = (cancel.clone(), s.waker.clone(), s.trace);
    let docs = (da.id(), db.id());
    let _ = crate::background::spawn("compare", move || {
        let _scope_a = crate::files::acquire_scope(&pa);
        let _scope_b = crate::files::acquire_scope(&pb);
        let wake = || {
            if let Some(w) = &waker {
                w();
            }
        };
        let data = |p: Option<std::path::PathBuf>| {
            p.and_then(|p| crate::files::read(&p).ok())
                .and_then(|b| reader_ops::inspect::Inspector::open(std::sync::Arc::new(reader_ops::Bytes::Owned(b)), None).ok())
                .map(|i| i.compare_data(false))
                .unwrap_or_default()
        };
        let (data_a, data_b) = (data(fa), data(fb));
        let o = compare::Options { view, ..Default::default() };
        let r = compare::compare(&da, &db, &data_a, &data_b, &o, &c2, |e| {
            let m = match e {
                compare::Event::Aligned(a) => Msg::Aligned(a.clone()),
                compare::Event::Region { changes, .. } => Msg::Region(changes.to_vec()),
                compare::Event::Progress { done, total } => Msg::Progress(done, total),
            };
            let _ = tx.send(m);
            wake();
        });
        match r {
            Ok(d) => {
                if trace {
                    let t = &d.timings;
                    eprintln!("trace: compare: {} changes; aligned {:.1} ms, first region {:?} ms, done {:.1} ms", d.changes.len(), t.aligned, t.first_region.map(|v| (v * 10.0).round() / 10.0), t.done);
                }
                let _ = tx.send(Msg::Done);
            }
            Err(e) if !c2.is_cancelled() => {
                let _ = tx.send(Msg::Failed(e.to_string()));
            }
            Err(_) => {}
        }
        wake();
    });
    s.compare = Some(Compare {
        old,
        new,
        docs,
        cancel,
        rx,
        started: Instant::now(),
        done: false,
        failed: false,
        progress: (0, 0),
        changes: Vec::new(),
        order: Vec::new(),
        places: Vec::new(),
        on: [HashMap::new(), HashMap::new()],
        current: None,
        map: None,
        little: false,
        glide: None,
        view_box: Live::new([0.0; 4]),
        raster: RefCell::new(None),
        hover: None,
        hover_shown: false,
        drag: None,
        stale: None,
        last_lead: None,
    });
    // Synced by page until the alignment lands.
    if let Some(sp) = &mut s.split {
        sp.sync = Some(crate::split::Lock::default());
    }
    crate::split::moved(s);
    crate::tiles::sync(s);
}

/// The comparison's results as they land, and its life: it starts once both documents are open,
/// stops with the split, waits (cancelled) while the split is hidden, and runs again after an
/// edit (300 ms of quiet). True when the view changed.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let wanted = s.split.as_ref().is_some_and(|sp| sp.compare && !sp.choosing() && !sp.same());
    if !wanted {
        if s.compare.is_some() {
            s.compare = None;
            return true;
        }
        return false;
    }
    let shown = crate::split::shown(s);
    let docs = doc_ids(s);
    if let Some(c) = &mut s.compare {
        let gone = s.split.as_ref().is_none_or(|sp| sp.sides != [Some(c.old), Some(c.new)]);
        let edited = docs.is_some_and(|d| d != c.docs);
        if edited && c.stale.is_none() {
            c.stale = Some(Instant::now());
        }
        let quiet = c.stale.is_some_and(|t| t.elapsed() >= Duration::from_millis(300));
        if gone || (!shown && !c.done) || quiet {
            s.compare = None;
        } else if c.stale.is_some() {
            tx.wake_after(Duration::from_millis(100));
        }
    }
    if s.compare.is_none() {
        start_if_ready(s);
        return s.compare.is_some();
    }
    let mut changed = false;
    let mut aligned = false;
    let sizes = sizes(s);
    let Some(c) = &mut s.compare else { return false };
    while let Ok(m) = c.rx.try_recv() {
        changed = true;
        match m {
            Msg::Aligned(a) => {
                if let Some([sa, sb]) = &sizes {
                    c.little = a.lines_a.max(a.lines_b) > 20 && (a.lines_matched as f32) < 0.2 * a.lines_a.max(a.lines_b) as f32;
                    c.map = Some(Map::new([sa, sb], &a));
                    aligned = true;
                }
            }
            Msg::Region(cs) => c.add(cs),
            Msg::Progress(d, t) => c.progress = (d, t),
            Msg::Done => c.done = true,
            Msg::Failed(e) => {
                tracing::warn!("compare failed: {e}");
                c.done = true;
                c.failed = true;
            }
        }
    }
    if aligned {
        // Content sync from here: the follower glides to its place.
        c.order_places();
        realign(s);
    }
    changed |= glide(s, tx);
    // The map's hover card shows after 0.3 s.
    if let Some(c) = &mut s.compare
        && let Some((_, at)) = c.hover
    {
        if at.elapsed() < Duration::from_millis(300) {
            tx.wake_after(Duration::from_millis(300) - at.elapsed());
        } else if !c.hover_shown {
            c.hover_shown = true;
            changed = true;
        }
    }
    if !s.compare.as_ref().is_some_and(|c| c.done) {
        tx.wake_after(Duration::from_millis(250));
    }
    changed
}

fn doc_ids(s: &App) -> Option<(u64, u64)> {
    let sp = s.split.as_ref()?;
    let id = |side: usize| sp.sides[side].and_then(|id| s.tabs.iter().find(|t| t.id == id)).and_then(|t| t.doc.as_ref()).map(|d| d.id());
    Some((id(0)?, id(1)?))
}

/// The old and new documents' page sizes.
fn sizes(s: &App) -> Option<[std::sync::Arc<Vec<Size>>; 2]> {
    let sp = s.split.as_ref()?;
    let one = |side: usize| sp.sides[side].and_then(|id| s.tabs.iter().find(|t| t.id == id)).map(|t| t.view.layout.sizes.clone());
    Some([one(0)?, one(1)?])
}

impl Compare {
    fn add(&mut self, cs: Vec<Change>) {
        for c in cs {
            let i = self.changes.len();
            for (side, s) in [(0, &c.a), (1, &c.b)] {
                if let Some(s) = s {
                    for sp in &s.spans {
                        let v = self.on[side].entry(sp.page).or_default();
                        if v.last() != Some(&i) {
                            v.push(i);
                        }
                    }
                }
            }
            self.changes.push(c);
        }
        self.order_places();
    }

    /// Each change's place in the new document, and the reading order by it.
    fn order_places(&mut self) {
        let Some(m) = &self.map else { return };
        self.places = self.changes.iter().map(|c| place(m, c)).collect();
        let current = self.current.and_then(|i| self.order.get(i).copied());
        self.order = (0..self.changes.len()).collect();
        let p = &self.places;
        self.order.sort_by(|a, b| p[*a].total_cmp(&p[*b]).then(a.cmp(b)));
        self.current = current.and_then(|c| self.order.iter().position(|i| *i == c));
    }

    /// The change Next and Previous are at.
    pub fn current_change(&self) -> Option<usize> {
        self.current.and_then(|i| self.order.get(i).copied())
    }
}

/// A change's place in the new document: its first span there, or its old side's mapped across.
fn place(m: &Map, c: &Change) -> f32 {
    if let Some(sp) = c.b.as_ref().and_then(|s| s.spans.first()) {
        return m.g(1, sp.page, span_extent(sp).0);
    }
    if let Some(sp) = c.a.as_ref().and_then(|s| s.spans.first()) {
        return m.across(0, m.g(0, sp.page, span_extent(sp).0));
    }
    m.g(1, c.page, 0.0)
}

// ---- Sync by content ----

/// The focused pane moved: the other goes where its matched content is, at the panes' centre
/// line, gliding when that's far (one side's own content). `None` when content sync isn't on
/// (the split's own sync applies); otherwise whether the other pane's pages in view changed.
pub fn follow(s: &mut App) -> Option<bool> {
    let c = s.compare.as_ref()?;
    let m = c.map.as_ref()?;
    let sp = s.split.as_ref()?;
    if sp.sync.is_none() {
        return Some(false);
    }
    let lead = sp.focus;
    let tab = s.tab()?;
    let g = view_g(m, lead, &tab.view, tab.view.scroll[1] + s.viewport[1] * 0.5);
    let target = m.across(lead, g);
    let fx = crate::split::pos(&tab.view.layout, tab.view.scroll, s.viewport).map(|p| p.fx);
    let (_, v) = crate::split::other_view(s)?;
    let now = view_g(m, 1 - lead, v, v.scroll[1] + v.viewport[1] * 0.5);
    let far = (target - now).abs() * v.layout.zoom > GLIDE * v.viewport[1];
    if s.trace {
        eprintln!("trace: compare follow: pane {lead} at {g:.1} leads, pane {} at {now:.1} to {target:.1}{}", 1 - lead, if far { " (glides)" } else { "" });
    }
    // A glide that has nearly caught up (within two of the leader's steps) hands back to
    // following 1:1.
    let step = s.compare.as_ref().and_then(|c| c.last_lead).filter(|(side, _)| *side == lead).map_or(0.0, |(_, last)| (g - last).abs());
    let gliding = s.compare.as_ref().is_some_and(|c| c.glide.is_some_and(|(side, _)| side == 1 - lead)) && (target - now).abs() > (2.0 * step).max(24.0 / v.layout.zoom.max(1e-4));
    if let Some(c) = &mut s.compare {
        c.last_lead = Some((lead, g));
        // The pane that was gliding leads now: it stops.
        c.glide = c.glide.filter(|(side, _)| *side != lead);
        if !far {
            c.glide = c.glide.filter(|_| gliding);
        }
    }
    if far || gliding {
        if let Some(c) = &mut s.compare {
            c.glide = Some((1 - lead, target));
        }
        wake(s);
        return Some(false);
    }
    Some(put(s, 1 - lead, target, fx))
}

/// The camera of the pane on `side` (0 old, left; 1 new, right).
fn side_view(s: &App, side: usize) -> Option<&View> {
    let sp = s.split.as_ref()?;
    if sp.focus == side { s.tab().map(|t| &t.view) } else { crate::split::other_view(s).map(|(_, v)| v) }
}

fn side_view_mut(s: &mut App, side: usize) -> Option<&mut View> {
    let focus = s.split.as_ref()?.focus;
    if focus == side { s.tab_mut().map(|t| &mut t.view) } else { crate::split::other_view_mut(s) }
}

/// The centre of the pane on `side` to `g` in its document (and across to `fx` of its page).
fn put(s: &mut App, side: usize, g: f32, fx: Option<f32>) -> bool {
    let scale = s.scale;
    let Some(c) = s.compare.as_ref() else { return false };
    let Some(m) = c.map.as_ref() else { return false };
    let target = {
        let Some(v) = side_view(s, side) else { return false };
        let y = g_view(m, side, v, g);
        let (p, _) = m.page_of(side, g);
        let p = p.min(v.layout.len().saturating_sub(1));
        let x = fx.map(|fx| v.layout.lefts.get(p).copied().unwrap_or(0.0) + fx * v.layout.sizes.get(p).map_or(0.0, |s| s.w) * v.layout.zoom - v.viewport[0] * 0.5);
        (y - v.viewport[1] * 0.5, x)
    };
    // The focused pane's size is the app's (`View::viewport` is the other's).
    let focused = s.split.as_ref().is_some_and(|sp| sp.focus == side);
    let app_vp = s.viewport;
    let Some(v) = side_view_mut(s, side) else { return false };
    if v.layout.is_empty() {
        return false;
    }
    let vp = if focused { app_vp } else { v.viewport };
    v.stop_coast();
    v.scroll[1] = target.0;
    if let Some(x) = target.1 {
        v.scroll[0] = x;
    }
    v.over = [0.0, 0.0];
    v.apply_scroll(vp, scale);
    crate::tiles::vis_key(v, vp, scale) != v.vis
}

/// Back to content alignment, gliding (the alignment landed, ⌥ was let go).
pub fn realign(s: &mut App) {
    let Some(c) = s.compare.as_ref() else { return };
    let Some(m) = c.map.as_ref() else { return };
    let Some(sp) = s.split.as_ref().filter(|sp| sp.sync.is_some()) else { return };
    let lead = sp.focus;
    let Some(tab) = s.tab() else { return };
    let g = m.across(lead, view_g(m, lead, &tab.view, tab.view.scroll[1] + s.viewport[1] * 0.5));
    if let Some(v) = side_view_mut(s, 1 - lead) {
        v.stop_coast();
    }
    if let Some(c) = &mut s.compare {
        c.glide = Some((1 - lead, g));
    }
    wake(s);
}

fn wake(s: &App) {
    if let Some(w) = &s.waker {
        w();
    }
}

/// One step of the follower's glide: a third of the way each frame, so it lands in about a
/// quarter of a second, its pages built as it passes them.
fn glide(s: &mut App, tx: &mut Tx) -> bool {
    let Some((side, target)) = s.compare.as_ref().and_then(|c| c.glide) else { return false };
    let focused = s.split.as_ref().is_some_and(|sp| sp.focus == side);
    let vh = |v: &View| if focused { s.viewport[1] } else { v.viewport[1] };
    let Some(now) = s.compare.as_ref().and_then(|c| c.map.as_ref()).and_then(|m| side_view(s, side).map(|v| view_g(m, side, v, v.scroll[1] + vh(v) * 0.5))) else { return false };
    let zoom = side_view(s, side).map_or(1.0, |v| v.layout.zoom);
    let left = target - now;
    let (to, end) = if left.abs() * zoom < 1.0 { (target, true) } else { (now + left * 0.35, false) };
    if s.trace {
        eprintln!("trace: {:>7.1} ms compare glide pane {side} to {to:.1} of {target:.1}", crate::app::process_ms());
    }
    put(s, side, to, None);
    // It can't go further (its pages end there): it stops where it got.
    let got = s.compare.as_ref().and_then(|c| c.map.as_ref()).and_then(|m| side_view(s, side).map(|v| view_g(m, side, v, v.scroll[1] + v.viewport[1] * 0.5)));
    let end = end || got.is_some_and(|g| (g - now).abs() * zoom < 0.5);
    if end {
        if let Some(c) = &mut s.compare {
            c.glide = None;
        }
    } else {
        tx.wake_after(Duration::from_millis(16));
    }
    place_box(s);
    crate::tiles::sync(s);
    true
}

// ---- Next and Previous ----

pub fn next(s: &mut App) {
    step(s, true);
}

pub fn previous(s: &mut App) {
    step(s, false);
}

fn step(s: &mut App, forward: bool) {
    let Some(c) = &mut s.compare else { return };
    let n = c.order.len();
    if n == 0 {
        return;
    }
    let i = match (c.current, forward) {
        (None, true) => 0,
        (None, false) => n - 1,
        (Some(i), true) => (i + 1) % n,
        (Some(i), false) => (i + n - 1) % n,
    };
    go(s, i);
}

/// To the change at `i` in reading order: it comes to the centre of the pane that has it (the
/// new one for changes there), and content sync brings the other.
pub fn go(s: &mut App, i: usize) {
    let Some(c) = &mut s.compare else { return };
    let Some(&ci) = c.order.get(i) else { return };
    c.current = Some(i);
    c.glide = None;
    let ch = &c.changes[ci];
    let (side, sp) = match (ch.b.as_ref().and_then(|s| s.spans.first()), ch.a.as_ref().and_then(|s| s.spans.first())) {
        (Some(sp), _) => (1usize, sp.clone()),
        (None, Some(sp)) => (0, sp.clone()),
        _ => return,
    };
    let (y0, y1) = span_extent(&sp);
    let mid = (y0 + y1.unwrap_or(y0)) * 0.5;
    crate::split::route(s, Some(side_pane(s, side)), |s| {
        let vp = s.viewport;
        let Some(tab) = s.tab() else { return };
        let l = &tab.view.layout;
        let Some(top) = l.tops.get(sp.page) else { return };
        let dy = top + mid * l.zoom - vp[1] * 0.5 - tab.view.scroll[1];
        s.pan(0.0, dy);
    });
    crate::tiles::sync(s);
    place_box(s);
}

/// The pane on the old (0) or new (1) side: they're the split's left and right.
fn side_pane(_s: &App, side: usize) -> usize {
    side
}

// ---- Drawing on the pages ----

/// Paper is white in both appearances: the theme's light scales, as search hits use.
struct Ink {
    del: Color,
    del_line: Color,
    ins: Color,
    ins_line: Color,
    moved: Color,
    moved_line: Color,
    graphic: [Color; 2],
}

fn ink() -> &'static Ink {
    static INK: std::sync::OnceLock<Ink> = std::sync::OnceLock::new();
    INK.get_or_init(|| {
        let s = |n: &str, step: u8| rune_theme_opencode::scale(n, false, step);
        Ink {
            del: s("coral", 9),
            del_line: s("coral", 11),
            ins: s("apple", 9),
            ins_line: s("apple", 11),
            moved: s("lilac", 9),
            moved_line: s("lilac", 11),
            graphic: [s("coral", 10), s("apple", 10)],
        }
    })
}

fn at_rect(e: El, r: Rect, z: f32) -> El {
    e.absolute(r.x0 * z, r.y0 * z).size((r.x1 - r.x0) * z, (r.y1 - r.y0) * z)
}

/// What changed on page `i` of `tab` (a side of the comparison), over the page element `e`.
pub fn marks(app: &App, tab: &Tab, i: usize, z: f32, size: (f32, f32), k: &Kit, mut e: El) -> El {
    let Some(c) = &app.compare else { return e };
    let Some(side) = side_of(c, tab.id) else { return e };
    let Some(list) = c.on[side].get(&i) else { return e };
    let ink = ink();
    let current = c.current_change();
    for &ci in list {
        let ch = &c.changes[ci];
        let Some(sd) = (if side == 0 { &ch.a } else { &ch.b }) else { continue };
        let now = current == Some(ci);
        for sp in sd.spans.iter().filter(|sp| sp.page == i) {
            match ch.on {
                Subject::Page => {
                    // A page only one side has: a rule down its leading edge and a pill at its top.
                    let (color, words) = match ch.kind {
                        Kind::Insert => (ink.ins_line, t::only_in_new()),
                        Kind::Delete => (ink.del_line, t::not_in_new()),
                        Kind::Move => (ink.moved_line, t::page_moved()),
                        Kind::Change => (if side == 0 { ink.del_line } else { ink.ins_line }, t::page_changed()),
                    };
                    e = e.child(el().absolute(0.0, 0.0).size(3.0, size.1).fill(color));
                    e = e.child(
                        row().absolute(10.0, 8.0).px(8.0).h(20.0).center_y().radius(10.0).fill(color).child(text(words).font(k.ty.small_medium).color(Color::WHITE)),
                    );
                    if now {
                        e = e.child(el().absolute(-4.0, -4.0).size(size.0 + 8.0, size.1 + 8.0).radius(4.0).border(2.0, color));
                    }
                }
                Subject::Graphic | Subject::Form | Subject::Annotation => {
                    let color = if ch.kind == Kind::Move { ink.moved_line } else { ink.graphic[side] };
                    for r in &sp.rects {
                        let pad = if ch.on == Subject::Graphic { 4.0 } else { 1.0 };
                        let b = at_rect(el(), *r, z);
                        let b = b.absolute(r.x0 * z - pad, r.y0 * z - pad).size((r.x1 - r.x0) * z + 2.0 * pad, (r.y1 - r.y0) * z + 2.0 * pad);
                        e = e.child(b.radius(3.0).border(if now { 2.5 } else { 1.5 }, color));
                    }
                }
                Subject::Text => {
                    let (fill, line, moved) = match (ch.kind, side) {
                        (Kind::Move, _) => (ink.moved, ink.moved_line, true),
                        (_, 0) => (ink.del, ink.del_line, false),
                        _ => (ink.ins, ink.ins_line, false),
                    };
                    let a = if now { 0.5 } else if moved { 0.25 } else { 0.3 };
                    for r in &sp.rects {
                        let mut b = at_rect(el(), *r, z).fill(fill.alpha(a));
                        if moved {
                            b = b.border(1.0, line).border_dash(3.0, 2.0);
                        }
                        if now {
                            b = b.border(2.0, line).radius(2.0);
                        }
                        e = e.child(b);
                        if !moved {
                            // Deletions struck through, insertions underlined: never colour alone.
                            let (w, h) = ((r.x1 - r.x0) * z, (r.y1 - r.y0) * z);
                            let y = if side == 0 { r.y0 * z + h * 0.5 - 0.5 } else { r.y1 * z - 1.0 };
                            e = e.child(el().absolute(r.x0 * z, y).size(w, 1.0).fill(line));
                        }
                    }
                }
            }
        }
    }
    e
}

// ---- The change map ----

/// The change map over the new pane's right edge: ticks drawn once into a bitmap, the viewport
/// box a live rectangle, click or drag to jump, the wheel scrolls, a card on hover.
pub fn change_map(app: &App, k: &Kit, dark: bool, v: &View) -> Option<El> {
    let c = app.compare.as_ref()?;
    let m = c.map.as_ref()?;
    let c_ = &k.c;
    let h = (v.viewport[1] - 8.0).max(0.0);
    let scale = app.scale.max(1.0);
    let key = RasterKey { changes: c.changes.len(), current: c.current, w: (MAP_W * scale).round() as u32, h: (h * scale).round() as u32, dark };
    let px = {
        let mut r = c.raster.borrow_mut();
        if r.as_ref().is_none_or(|(k2, _)| *k2 != key) {
            *r = Some((key, raster(c, m, key, scale, dark, k)));
        }
        r.as_ref().map(|(_, p)| p.clone())?
    };
    place_box_in(c, m, v, h);
    let strip = el()
        .key("change-map")
        .pin(None, Some(4.0), Some(0.0), Some(4.0))
        .w(MAP_W)
        .fill(c_.text_faint.alpha(0.04))
        .cursor(Cursor::Default)
        .child(el().key("change-ticks").absolute(0.0, 0.0).size(MAP_W, h).pixels(&px))
        .child(el().key("change-box").absolute(0.0, 0.0).live_rect(&c.view_box).fill(c_.text_faint.alpha(if c.drag.is_some() { 0.35 } else { 0.15 })))
        .on_drag(move |s: &mut App, d: &mut Drag, _tx: &mut Tx| map_drag(s, d, h))
        .on_wheel(|s: &mut App, e: rune::WheelEvent, tx: &mut Tx| {
            s.alt_tap = None;
            let (dx, dy) = if e.mods.shift && e.dx == 0.0 { (e.dy, 0.0) } else { (e.dx, e.dy) };
            let moved = crate::split::route(s, Some(1), |s| s.pan(-dx, -dy));
            place_box(s);
            if !moved {
                tx.live_only();
            }
            true
        })
        .on_pointer_move_local(|s: &mut App, p: PointerEvent, tx: &mut Tx| {
            if let Some(c) = &mut s.compare {
                let same = c.hover.is_some_and(|(y, _)| (y - p.y).abs() < 2.0);
                if !same {
                    // A new place: the card goes, and the poll that brings it back after 0.3 s is
                    // asked for (a pass the app wakes for, not a live-only one).
                    let was = c.hover_shown;
                    c.hover = Some((p.y, Instant::now()));
                    c.hover_shown = false;
                    tx.wake_after(Duration::from_millis(300));
                    if was || c.hover.is_some() {
                        return;
                    }
                }
            }
            tx.live_only();
        })
        .on_hover_change(|s: &mut App, over: bool, _tx: &mut Tx| {
            if !over && let Some(c) = &mut s.compare {
                c.hover = None;
            }
        });
    Some(strip)
}

/// The change map's card, 0.3 s after the pointer stopped over it: beside the map, level with
/// the pointer (an overlay of the pane, not a child of the 20 pt strip, so nothing clips it).
pub fn change_card(app: &App, k: &Kit, v: &View) -> Option<El> {
    let c = app.compare.as_ref()?;
    let m = c.map.as_ref()?;
    let (y, at) = c.hover?;
    if at.elapsed() < Duration::from_millis(300) {
        return None;
    }
    let h = (v.viewport[1] - 8.0).max(0.0);
    let top = 4.0 + (y - 20.0).clamp(0.0, (h - 48.0).max(0.0));
    Some(card(app, c, m, y, h, k)?.pin(None, Some(top), Some(MAP_W + 8.0), None))
}

/// The ticks as straight-alpha pixels: page boundaries as hairlines where pages are 4 pt apart,
/// deletions in the old lane, insertions in the new, moves in both, regions of pixels hollow.
fn raster(c: &Compare, m: &Map, key: RasterKey, scale: f32, dark: bool, k: &Kit) -> Pixels {
    let (w, h) = (key.w.max(1), key.h.max(1));
    let mut buf = vec![0u8; (w * h * 4) as usize];
    let theme = rune_theme_opencode::theme(dark);
    let rgba = |col: Color| [(col.r * 255.0) as u8, (col.g * 255.0) as u8, (col.b * 255.0) as u8, (col.a * 255.0) as u8];
    let colors = [theme.color("icon-diff-delete-base"), theme.color("icon-diff-add-base"), theme.color("icon-diff-modified-base")].map(rgba);
    let hair = rgba(k.c.border_muted);
    let total = m.total(1);
    let hpt = h as f32 / scale;
    let mut fill = |x0: u32, x1: u32, y0: u32, y1: u32, c: [u8; 4]| {
        for y in y0.min(h)..y1.min(h) {
            for x in x0.min(w)..x1.min(w) {
                let i = ((y * w + x) * 4) as usize;
                buf[i..i + 4].copy_from_slice(&c);
            }
        }
    };
    // Page boundaries, only where pages are 4 pt apart on the strip or more.
    let cum = &m.cum[1];
    if total > 0.0 && hpt / (cum.len().max(2) - 1) as f32 >= 4.0 {
        for g in &cum[1..cum.len() - 1] {
            let py = (g / total * hpt * scale) as u32;
            fill(0, w, py, py + 1, hair);
        }
    }
    let mut it = Vec::new();
    for ch in &c.changes {
        items(m, ch, &mut it);
    }
    let lane_x = |lane: u8| ((2.0 + lane as f32 * LANE) * scale) as u32;
    for tk in ticks(&it, total, hpt) {
        let (x0, x1) = (lane_x(tk.lane), lane_x(tk.lane) + (LANE * scale) as u32);
        let (y0, y1) = ((tk.y0 * scale) as u32, (tk.y1 * scale).ceil() as u32);
        let col = colors[match tk.mark {
            Mark::Delete => 0,
            Mark::Insert => 1,
            Mark::Move => 2,
            Mark::Graphic => tk.lane as usize,
        }];
        if tk.mark == Mark::Graphic {
            let t = scale.round().max(1.0) as u32;
            fill(x0, x1, y0, (y0 + t).min(y1), col);
            fill(x0, x1, y1.saturating_sub(t).max(y0), y1, col);
            fill(x0, x0 + t, y0, y1, col);
            fill(x1.saturating_sub(t), x1, y0, y1, col);
        } else {
            fill(x0, x1, y0, y1, col);
        }
    }
    // The current change: 2 pt longer and ringed.
    if let Some(ci) = c.current_change() {
        let mut one = Vec::new();
        items(m, &c.changes[ci], &mut one);
        let ring = rgba(k.c.border_focus);
        for tk in ticks(&one, total, hpt) {
            let (x0, x1) = (lane_x(tk.lane).saturating_sub(scale as u32), lane_x(tk.lane) + ((LANE + 1.0) * scale) as u32);
            let (y0, y1) = (((tk.y0 - 1.0).max(0.0) * scale) as u32, ((tk.y1 + 1.0) * scale).ceil() as u32);
            let t = scale.round().max(1.0) as u32 * 2;
            fill(x0, x1, y0, y0 + t, ring);
            fill(x0, x1, y1.saturating_sub(t), y1, ring);
            fill(x0, x0 + t, y0, y1, ring);
            fill(x1.saturating_sub(t), x1, y0, y1, ring);
        }
    }
    let px = Pixels::new();
    px.set(w, h, buf);
    px
}

/// The viewport box: the new pane's visible stretch on the strip.
fn place_box_in(c: &Compare, m: &Map, v: &View, h: f32) {
    let total = m.total(1);
    if total <= 0.0 || v.layout.is_empty() {
        return;
    }
    let y0 = view_g(m, 1, v, v.scroll[1]) / total * h;
    let y1 = view_g(m, 1, v, v.scroll[1] + v.viewport[1]) / total * h;
    c.view_box.set([1.0, y0, MAP_W - 2.0, (y1 - y0).max(4.0)]);
}

/// The box after the new pane moved, without a rebuild.
pub fn place_box(s: &App) {
    let Some(c) = &s.compare else { return };
    let Some(m) = &c.map else { return };
    if let Some(v) = new_view(s) {
        place_box_in(c, m, v, (v.viewport[1] - 8.0).max(0.0));
    }
}

/// The new (right) pane's camera.
fn new_view(s: &App) -> Option<&View> {
    let sp = s.split.as_ref()?;
    if sp.focus == 1 { s.tab().map(|t| &t.view) } else { crate::split::other_view(s).map(|(_, v)| v) }
}

/// A press on the map: inside the box it drags it, elsewhere that point comes to the centre.
fn map_drag(s: &mut App, d: &Drag, h: f32) {
    let Some(total) = s.compare.as_ref().and_then(|c| c.map.as_ref()).map(|m| m.total(1)) else { return };
    if h <= 0.0 || total <= 0.0 {
        return;
    }
    if d.phase == Phase::Down {
        let b = s.compare.as_ref().map_or([0.0; 4], |c| c.view_box.get());
        let inside = d.y >= b[1] && d.y <= b[1] + b[3];
        if let Some(c) = &mut s.compare {
            c.drag = Some(if inside { d.y - (b[1] + b[3] * 0.5) } else { 0.0 });
        }
    }
    let grab = s.compare.as_ref().and_then(|c| c.drag).unwrap_or(0.0);
    let g = ((d.y - grab) / h).clamp(0.0, 1.0) * total;
    crate::split::route(s, Some(1), |s| {
        let vp = s.viewport;
        let Some(c) = &s.compare else { return };
        let Some(m) = &c.map else { return };
        let Some(tab) = s.tab() else { return };
        let dy = g_view(m, 1, &tab.view, g) - vp[1] * 0.5 - tab.view.scroll[1];
        s.pan(0.0, dy);
    });
    if d.phase == Phase::Up
        && let Some(c) = &mut s.compare
    {
        c.drag = None;
    }
    place_box(s);
}

/// The hover card: the page there and its changes, and the first change's words.
fn card(app: &App, c: &Compare, m: &Map, y: f32, h: f32, k: &Kit) -> Option<El> {
    let total = m.total(1);
    let g = y / h * total;
    let (page, _) = m.page_of(1, g);
    // The change nearest the pointer, within 6 pt on the strip.
    let off = |i: usize| (c.places.get(i).copied().unwrap_or(f32::MAX) - g).abs() / total * h;
    let first = c.order.iter().copied().filter(|i| off(*i) <= 6.0).min_by(|a, b| off(*a).total_cmp(&off(*b)))?;
    let _ = page;
    let page = c.changes[first].page;
    let n = c.changes.iter().filter(|ch| ch.page == page).count();
    let cc = &k.c;
    let _ = app;
    Some(
        col()
            .key("change-card")
            .w(220.0)
            .px(8.0)
            .py(8.0)
            .gap(2.0)
            .radius(k.radius.md)
            .fill(cc.bg_base)
            .border(1.0, cc.border_base)
            .child(text(t::change_map_page(page as u64 + 1, n as u64)).font(k.ty.small_medium).color(cc.text_base))
            .child(text(describe(&c.changes[first])).font(k.ty.small).color(cc.text_muted).max_lines(2).truncate()),
    )
}

fn quote(s: &str) -> String {
    let s: String = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() > 40 { s.chars().take(39).chain(['…']).collect() } else { s }
}

/// A change in a few words, without its page: "‘30 days’ → ‘45 days’", "12 words added".
pub fn describe(c: &Change) -> String {
    let words = |s: &Option<compare::Side>| s.as_ref().map_or(String::new(), |s| quote(&s.text));
    let count = |s: &Option<compare::Side>| s.as_ref().map_or(0, |s| s.text.split_whitespace().count()) as u64;
    match (c.on, c.kind) {
        (Subject::Page, Kind::Insert) => t::page_only_in_new().to_string(),
        (Subject::Page, Kind::Delete) => t::page_not_in_new().to_string(),
        (Subject::Page, Kind::Move) => t::page_moved().to_string(),
        (Subject::Page, Kind::Change) => t::page_changed().to_string(),
        (Subject::Graphic, _) => t::drawing_changed().to_string(),
        (Subject::Form, _) => t::field_changed(c.label.clone().unwrap_or_default(), words(&c.a), words(&c.b)),
        (Subject::Annotation, _) => t::comment_changed(c.label.clone().unwrap_or_default()),
        (Subject::Text, Kind::Change) => t::words_replaced(words(&c.a), words(&c.b)),
        (Subject::Text, Kind::Move) => t::words_moved(words(&c.b)),
        (Subject::Text, Kind::Insert) if count(&c.b) > 6 => t::words_added(count(&c.b)),
        (Subject::Text, Kind::Insert) => t::words_added_text(words(&c.b)),
        (Subject::Text, Kind::Delete) if count(&c.a) > 6 => t::words_deleted(count(&c.a)),
        (Subject::Text, Kind::Delete) => t::words_deleted_text(words(&c.a)),
    }
}

// ---- Toolbar, pill, list ----

fn toolbar_count(c: &Compare) -> String {
    let n = c.order.len();
    match (n, c.done, c.current) {
        (0, true, _) => t::no_differences().to_string(),
        (0, false, _) => t::comparing().to_string(),
        (_, _, Some(i)) => t::change_n_of(i as u64 + 1, n as u64),
        (_, _, None) => t::changes_count(n as u64),
    }
}

/// Space claimed beside the sidebar toggle, including each leading gap.
pub fn toolbar_width(s: &App, k: &Kit) -> f32 {
    let Some(c) = &s.compare else { return 0.0 };
    let cw = s.canvas[0];
    let steps = if !c.order.is_empty() && cw >= 240.0 { 2.0 * (crate::tools::icon_side(k) + 2.0) } else { 0.0 };
    let count = if cw >= 330.0 {
        rune::text::measure(&toolbar_count(c), &[], k.ty.ui.features(crate::chrome::TNUM), None).0.ceil() + 6.0
    } else {
        0.0
    };
    steps + count + 12.0
}

/// The toolbar's compare cluster: ▲ ▼ and "3 of 17", "No differences", or "Comparing…".
pub fn toolbar(s: &App, k: &Kit) -> Vec<El> {
    let Some(c) = &s.compare else { return Vec::new() };
    let tool = |glyph: &'static Icon, help: &str, keys: String| IconButton::new(glyph).variant(IconButtonVariant::GhostMuted).control_size(ControlSize::Large).help(help.to_string()).shortcut(keys);
    let n = c.order.len();
    // On a narrow frame (a half-width window or 150% text with the Changes sidebar open) the
    // compare controls drop out of the toolbar before they collide with its trailing end: the
    // Overlay toggle moves into ⋯, the count steps out below 330 pt, and the change steps below
    // 240 pt (both stay in View ▸ Compare and the sidebar's change rows).
    let cw = s.canvas[0];
    let narrow = cw <= 0.0 || cw < 600.0;
    let hide_count = cw <= 0.0 || cw < 330.0;
    let hide_steps = cw <= 0.0 || cw < 240.0;
    // The steps show once there's a change to step to (DESIGN.md: no greyed-out buttons).
    let mut out = Vec::new();
    if n > 0 && !hide_steps {
        out.push(tool(&UP, t::previous_change(), crate::keymap::label("previous-change")).on_press(previous).build(k).key("change-prev").preserve_focus_on_press(true));
        out.push(tool(&DOWN, t::next_change(), crate::keymap::label("next-change")).on_press(next).build(k).key("change-next").preserve_focus_on_press(true));
    }
    if !hide_count {
        out.push(text(toolbar_count(c)).font(k.ty.ui.features(crate::chrome::TNUM)).color(k.c.text_muted).ml(4.0).single_line().key("change-count"));
    }
    if !narrow {
        out.push(
            Button::new(t::overlay_toggle())
                .variant(ButtonVariant::Ghost)
                .control_size(ControlSize::Small)
                .on_press(crate::overlay::toggle_from_compare)
                .build(k)
                .key("compare-overlay")
                .preserve_focus_on_press(true),
        );
    }
    out
}

/// The pill over the pages: progress on big documents, or that they have little in common.
pub fn pill(s: &App) -> Option<String> {
    let c = s.compare.as_ref()?;
    if !c.done && c.started.elapsed() > Duration::from_millis(300) {
        let (d, total) = c.progress;
        let pct = (d * 100).checked_div(total).unwrap_or(0);
        return Some(t::comparing_percent(pct as u64));
    }
    c.little.then(|| t::little_in_common().to_string())
}

/// The sidebar's Changes list: a count per kind, then one row per change in reading order.
pub fn panel(s: &App, k: &Kit, dark: bool) -> El {
    let Some(c) = &s.compare else { return el() };
    let count = |f: &dyn Fn(&Change) -> bool| c.changes.iter().filter(|ch| f(ch)).count() as u64;
    let head = t::changes_kinds(
        count(&|c| c.kind == Kind::Insert),
        count(&|c| c.kind == Kind::Delete),
        count(&|c| c.kind == Kind::Change),
        count(&|c| c.kind == Kind::Move),
    );
    let list = rune_kit::shell::Sidebar::new().label(t::changes()).virtual_rows(
        c.order.len(),
        |_: &App, i| format!("ch{i}").into(),
        move |s: &App, i| {
            let k = crate::chrome::kit(dark);
            let Some(c) = &s.compare else { return el() };
            let Some(&ci) = c.order.get(i) else { return el() };
            let ch = &c.changes[ci];
            let page = match (ch.on, &ch.b, &ch.a) {
                (Subject::Page, None, Some(a)) => a.spans.first().map_or(ch.page, |s| s.page),
                _ => ch.page,
            };
            SidebarRow::new(describe(ch))
                .icon(match ch.kind {
                    Kind::Insert => &rune_theme_opencode::icons::PLUS,
                    Kind::Delete => &rune_theme_opencode::icons::MINUS,
                    _ => &rune_theme_opencode::icons::EDIT_SMALL_2,
                })
                .detail((page + 1).to_string())
                .selected(c.current == Some(i))
                .on_select(move |s: &mut App, _tx: &mut Tx| go(s, i))
                .build(k)
                .key(format!("ch{i}"))
        },
    );
    let note = text(head).font(k.ty.small).color(k.c.text_muted).wrap().w_full().key("changes-head");
    list.header(note).build(k)
}
