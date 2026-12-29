//! Editing what a page draws, where it stands (the Edit tool, `Tool::Text`): a click picks the
//! paragraph, line, picture or table cell under it, a drag moves it, and a second click (or
//! Return) goes inside. This module decides what a press takes, keeps what's picked, and draws
//! what they share: the outline under the pointer, the picked frame, the picture of what's moving
//! and the error under it. Typing in text is `text_edit`'s, images are `picture`'s and a table's
//! cells `table_edit`'s.
//!
//! What's dragged is drawn from two renders of its part of the page (`Lift`): the page without
//! it, and it alone. They're made on a worker when it's pressed, once, so each frame of the drag
//! only places them; and they stay over the page after the release until its new pixels land, so it
//! never shows at its old place, twice, or not at all.

use super::markup::{self, Tool};
use super::picture::{self, Pick};
use super::sign::{beyond, dragged, moved};
use super::text_edit::{self, Drawn, TextPick};
use super::table_edit;
use crate::app::App;
use reader_core::{CancelToken, PageTheme, PixelRect, Rect, RenderRequest};
use reader_i18n::t;
use reader_ops::edit::table::PageTable;
use reader_ops::edit::text::{self as engine, Grow, TextTarget};
use reader_ops::edit::{LiftTarget, Op, OpResult};
use rune::{Color, Cursor, Drag, El, Phase, Tx, el};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use std::cell::RefCell;
use std::rc::Rc;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

/// The band around picked text that moves it while a click inside types, in view points.
const BAND: f32 = 6.0;
/// How far picked text's frame stands off it: clear of its handles.
const CLEAR: f32 = 4.0;
/// A picked paragraph's width handles: their size, and how far from one a press still takes it.
const HANDLE: f32 = 7.0;
const REACH: f32 = 8.0;
/// Text shorter than this on screen has no width handles: they'd cover it.
const HANDLES_FROM: f32 = 24.0;
/// The most pixels along a lifted part's longer side: a poster at a high zoom stays bounded.
const LIFT_MOST: f32 = 2048.0;
/// How long the arrow keys rest before what they moved becomes one edit.
const REST: f64 = 0.4;

/// Something of the page's own that's picked (a picture is `picture::State`'s).
#[derive(Clone, Debug)]
pub enum Element {
    Text(TextPick),
    Cell { table: Arc<PageTable>, row: usize, col: usize },
}

/// What's picked, on which page of which tab, in the document it was found in.
#[derive(Clone, Debug)]
pub struct Picked {
    pub tab: u64,
    pub doc: u64,
    pub page: usize,
    pub what: Element,
}

/// Which kind of thing is picked (`picked_kind`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Text,
    Image,
    Cell,
}

/// What a press would take.
enum Hit {
    Added(Pick),
    Cell(Arc<PageTable>, usize, usize),
    Text(TextPick),
    Image(Pick),
    /// A picture that is the page's ground (a scan): picked by a click, moved only once picked.
    Ground(Pick),
}

/// What the pointer is over with the tool on.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Over {
    /// A picked paragraph's width handle.
    Width,
    /// A picked picture's handle (`sign::grips`).
    Grip(usize),
    /// What a drag moves: an annotation, the band around picked text, a picked picture.
    Movable,
    /// Picked text or a picked cell: a click types.
    Inside,
    /// Text or a picture a click picks: outlined.
    Pickable([f64; 4]),
    Cell([f64; 4]),
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Act {
    Move,
    Left,
    Right,
}

/// Picked text being dragged, or its width.
struct Grab {
    page: usize,
    act: Act,
    from: [f64; 2],
    start: [f64; 4],
    rect: [f64; 4],
    /// The pointer has gone a drag's distance.
    going: bool,
    /// It was picked before this press: a click goes inside.
    again: bool,
}

/// What the arrow keys moved, not yet an edit.
struct Nudge {
    tab: u64,
    page: usize,
    what: Moving,
    from: [f64; 4],
    by: [f64; 2],
    room: [f64; 4],
    /// When the last key came (the runtime's clock), once a poll has seen it.
    at: Option<f64>,
}

enum Moving {
    Text(TextTarget),
    Image(Pick),
}

/// What a lift is drawn for.
#[derive(Clone, Debug, PartialEq)]
pub(super) struct LiftKey {
    doc: u64,
    page: usize,
    what: LiftTarget,
    px: u32,
    theme: PageTheme,
}

/// A lift's two pictures and the part of the page they cover (page space, so a zoom before the
/// page is drawn anew still places them).
pub(super) struct LiftPixels {
    under: rune::Pixels,
    ink: rune::Pixels,
    area: [f64; 4],
}

/// As the worker makes it: sizes and bytes, and the area.
struct RawLift {
    size: [u32; 2],
    under: Vec<u8>,
    ink: Vec<u8>,
    area: [f64; 4],
}

type Lifted = Arc<Mutex<Option<(LiftKey, Option<RawLift>)>>>;

/// What an edit just did, over the page until its new pixels are on screen.
struct Linger {
    tab: u64,
    page: usize,
    /// The document the edit made (another edit, or an undo, ends it).
    doc: u64,
    lift: Option<Rc<LiftPixels>>,
    /// The lift it waits for, when the drag was over before it was drawn.
    key: Option<LiftKey>,
    ink: Ink,
}

enum Ink {
    Gone,
    Placed { from: [f64; 4], to: [f64; 4] },
    Drawn(Rc<Drawn>),
    Cell(Box<table_edit::Face>),
}

/// A paragraph's width being dragged: it worked out once, and as it's set now.
struct Reflow {
    editing: engine::Editing,
    text: String,
    x: [f64; 2],
    size: f64,
    start: [f64; 4],
    lines: Vec<[f64; 4]>,
    page: usize,
    drawn: Option<Rc<Drawn>>,
    overflow: bool,
    /// It didn't fit below, and letting go asked what to do: the size that would fit it, if one does.
    ask: Option<Option<(f64, f64)>>,
}

/// What of a tab's document is in view: the tab, the document, the scroll and the zoom (as bits).
type View = (u64, u64, [u32; 2], u32);

/// An edit that couldn't be made, said under what it was about.
#[derive(Clone, Debug)]
pub struct Failed {
    pub tab: u64,
    pub page: usize,
    pub at: [f64; 4],
    pub words: String,
}

#[derive(Default)]
pub struct State {
    pub picked: Option<Picked>,
    pub error: Option<Failed>,
    pub(super) cells: table_edit::State,
    over: Option<(u64, usize, Over)>,
    /// Where the pointer is on which tab's pages (view points), and what was in view as `over` was
    /// last told: pages scrolled or zoomed under a still pointer put something else there.
    pointer: Option<(u64, f32, f32)>,
    view: Option<View>,
    grab: Option<Grab>,
    nudge: Option<Nudge>,
    reflow: Option<Reflow>,
    lift: Option<(LiftKey, Option<Rc<LiftPixels>>)>,
    lifted: Lifted,
    linger: RefCell<Option<Linger>>,
    /// Work on a worker not yet back (`busy`).
    pending: Arc<AtomicUsize>,
    /// A field to give the keys once it's on screen.
    pub(super) focus: Option<&'static str>,
}

impl State {
    /// A cell's field holds an input method's composition.
    pub(crate) fn composing(&self) -> bool {
        self.cells.text.is_composing()
    }
}

// ---- Shared helpers ----

/// The colour of what's drawn on the page: the accent that holds on its paper (the window's own
/// falls to 1.97:1 on white paper under a dark window), grey while the window isn't active.
pub(super) fn accent(s: &App) -> Color {
    let c = &crate::chrome::kit(s.dark_pages()).c;
    if s.window_focused { c.border_focus } else { c.icon_muted }
}

/// Counts a piece of work off the UI thread until it's done, however it ends.
struct Busy(Arc<AtomicUsize>);

impl Drop for Busy {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
        crate::boot::wake();
    }
}

/// `work` off the UI thread; at once in a headless run, whose next frame shows it done (but with
/// `--settle`, which waits for it: `App::settled`).
pub(super) fn off(s: &App, name: &str, work: impl FnOnce() + Send + 'static) {
    if s.headless && !s.settle {
        return work();
    }
    let n = s.edit.el.pending.clone();
    n.fetch_add(1, Ordering::AcqRel);
    let busy = Busy(n);
    crate::background::spawn(name, move || {
        reader_core::memtag::set(reader_core::memtag::Tag::Edit);
        work();
        drop(busy);
    })
    .expect("spawn an edit's work");
}

/// A page's elements or a lift are still being worked out (`App::settled`).
pub fn busy(s: &App) -> bool {
    s.edit.el.pending.load(Ordering::Acquire) > 0
}

pub(super) fn active(s: &App) -> bool {
    s.edit.mk.tool == Tool::Text
}

fn zoom(s: &App) -> f32 {
    s.tab().map_or(1.0, |t| t.view.layout.zoom)
}

/// The shown document's id.
pub(super) fn doc_id(s: &App) -> Option<u64> {
    s.tab()?.doc.as_ref().map(|d| d.id())
}

fn page_area(s: &App, page: usize) -> [f64; 4] {
    s.tab().and_then(|t| t.view.layout.sizes.get(page)).map_or([0.0; 4], |p| [0.0, 0.0, p.w as f64, p.h as f64])
}

fn inside(r: &[f64; 4], pt: [f64; 2], by: f64) -> bool {
    pt[0] >= r[0] - by && pt[0] <= r[2] + by && pt[1] >= r[1] - by && pt[1] <= r[3] + by
}

fn shifted(r: [f64; 4], by: [f64; 2]) -> [f64; 4] {
    [r[0] + by[0], r[1] + by[1], r[2] + by[0], r[3] + by[1]]
}

/// Where a drag from `from` stands with the pointer at `pt`: along one axis only with Shift.
pub(super) fn along(from: [f64; 2], pt: [f64; 2], shift: bool) -> [f64; 2] {
    match shift {
        true if (pt[0] - from[0]).abs() >= (pt[1] - from[1]).abs() => [pt[0], from[1]],
        true => [from[0], pt[1]],
        false => pt,
    }
}

// ---- What's picked ----

/// What's picked, when it's on the tab and the document shown.
pub fn current(s: &App) -> Option<&Picked> {
    let p = s.edit.el.picked.as_ref()?;
    (active(s) && s.tab()?.id == p.tab && doc_id(s)? == p.doc).then_some(p)
}

fn picked_text(s: &App) -> Option<(usize, &TextPick)> {
    let p = current(s)?;
    match &p.what {
        Element::Text(t) => Some((p.page, t)),
        Element::Cell { .. } => None,
    }
}

/// Where page `page`'s picked text is.
pub(super) fn picked_rect(s: &App, page: usize) -> Option<[f64; 4]> {
    picked_text(s).filter(|p| p.0 == page).map(|p| p.1.rect)
}

/// Which kind of thing the Edit tool has picked, a picture included.
pub fn picked_kind(s: &App) -> Option<Kind> {
    match current(s).map(|p| &p.what) {
        Some(Element::Text(_)) => Some(Kind::Text),
        Some(Element::Cell { .. }) => Some(Kind::Cell),
        None => (active(s) && picture::current(s).is_some()).then_some(Kind::Image),
    }
}

/// Text or a cell is picked and at rest (typing has the keys to itself).
pub fn picked(s: &App) -> bool {
    current(s).is_some() && !typing(s)
}

/// A table's cell is picked and not being typed in.
pub fn cell_picked(s: &App) -> bool {
    picked(s) && picked_kind(s) == Some(Kind::Cell)
}

/// A paragraph, a line or a cell is being typed in.
pub fn typing(s: &App) -> bool {
    s.edit.te.open.is_some() || table_edit::typing(s)
}

/// The table's pill shows.
pub fn table_pill_visible(s: &App) -> bool {
    table_edit::pill_shows(s)
}

/// The error under what an edit was about, if one is said now.
pub fn current_error(s: &App) -> Option<&str> {
    let e = s.edit.el.error.as_ref()?;
    (s.tab()?.id == e.tab).then_some(e.words.as_str())
}

/// Text is picked, or a cell (Return goes inside).
pub fn enters(s: &App) -> bool {
    picked(s)
}

pub fn nudgeable(s: &App) -> bool {
    picked(s) && picked_text(s).is_some_and(|(_, t)| t.stuck.is_none()) || !typing(s) && picture::movable(s)
}

/// Picked text or a picture is held, being moved or resized.
pub fn grabbing(s: &App) -> bool {
    s.edit.el.grab.is_some() || picture::grabbing(s)
}

/// The page a drag began on: it stays that page's wherever the pointer goes.
pub(super) fn grabbed_page(s: &App) -> Option<usize> {
    s.edit.el.grab.as_ref().map(|g| g.page).or_else(|| picture::grabbed_page(s))
}

/// `what` of page `page` picked, alone.
pub(super) fn select(s: &mut App, page: usize, what: Element) {
    let Some((tab, doc)) = s.tab().map(|t| t.id).zip(doc_id(s)) else { return };
    s.edit.pi.picked = None;
    s.edit.mk.picked = None;
    s.edit.el.reflow = None;
    if let Element::Text(p) = &what
        && p.stuck.is_none()
    {
        let (target, rect) = (LiftTarget::Text(p.target.clone()), p.rect);
        ask_lift(s, page, target, rect);
    }
    s.edit.el.picked = Some(Picked { tab, doc, page, what });
}

/// Nothing picked: what the arrows moved is kept, what's typed too.
pub(super) fn deselect(s: &mut App) {
    settle(s);
    s.edit.el.picked = None;
    s.edit.el.reflow = None;
    s.edit.el.error = None;
}

/// The tool put down or taken up: nothing picked, held or pointed at.
pub(super) fn reset(s: &mut App) {
    commit(s);
    deselect(s);
    table_edit::discard(s);
    (s.edit.el.over, s.edit.el.grab) = (None, None);
}

/// The document of tab `tab_id` read again from disk: what was picked or typed on it goes.
pub(super) fn discard_tab(s: &mut App, tab_id: u64) {
    let e = &mut s.edit.el;
    if e.nudge.as_ref().is_some_and(|n| n.tab == tab_id) {
        e.nudge = None;
    }
    if e.picked.as_ref().is_some_and(|p| p.tab == tab_id) {
        (e.picked, e.grab, e.reflow) = (None, None, None);
    }
    if e.error.as_ref().is_some_and(|f| f.tab == tab_id) {
        e.error = None;
    }
    table_edit::discard_tab(s, tab_id);
}

/// What's typed in a cell and what the arrows moved made edits. False when a cell's text can't be
/// kept (it stays open, saying why).
pub(super) fn commit(s: &mut App) -> bool {
    settle(s);
    table_edit::commit(s)
}

/// Whether something here isn't an edit yet.
#[cfg(any(test, feature = "updates"))]
pub(super) fn has_uncommitted(s: &App) -> bool {
    s.edit.el.nudge.is_some() || table_edit::has_uncommitted(s)
}

#[cfg(any(test, feature = "fs"))]
pub(super) fn has_uncommitted_in(s: &App, tab_id: u64) -> bool {
    s.edit.el.nudge.as_ref().is_some_and(|n| n.tab == tab_id) || table_edit::has_uncommitted_in(s, tab_id)
}

/// The place of a tab behind (`tab`: only that one) with typing in it that couldn't be kept: closing
/// goes there first.
pub(super) fn held_in(s: &App, tab: Option<u64>) -> Option<usize> {
    table_edit::held_in(s, tab)
}

/// The edit about `at` on page `page` failed: `words` made of why, under it. The sidebar, where
/// edits' errors go, doesn't say it again.
pub(super) fn fail(s: &mut App, page: usize, at: [f64; 4], words: impl FnOnce(String) -> String) {
    let Some(tab) = s.tab().map(|t| t.id) else { return };
    let why = s.edit.error.take().unwrap_or_default();
    s.edit.el.error = Some(Failed { tab, page, at, words: words(why) });
}

// ---- What a press takes ----

/// What's under `pt` of page `page`, in the order a press takes it. `alt` takes a line, in a
/// paragraph or a table too; `now` works the page's tables out if they aren't known yet.
fn hit(s: &App, page: usize, pt: [f64; 2], alt: bool, now: bool) -> Option<Hit> {
    let pictures = picture::under(s, page, pt);
    if let Some(p) = pictures.iter().find(|p| matches!(p.pick, Pick::Added(_))) {
        return Some(Hit::Added(p.pick.clone()));
    }
    if !alt && let Some((table, row, col)) = table_edit::at(s, page, pt, now) {
        return Some(Hit::Cell(table, row, col));
    }
    // Words drawn over a picture are in front of it: a page that is one picture with its words on
    // top could not be edited at all.
    if let Some(p) = text_edit::pick_at(s, page, pt, alt, now) {
        return Some(Hit::Text(p));
    }
    if let Some(p) = pictures.iter().find(|p| !p.ground) {
        return Some(Hit::Image(p.pick.clone()));
    }
    pictures.into_iter().next().map(|p| Hit::Ground(p.pick))
}

/// The width handle of picked text under `pt`.
fn width_at(s: &App, page: usize, pt: [f64; 2]) -> Option<Act> {
    let (p, t) = picked_text(s).filter(|_| !typing(s))?;
    let z = zoom(s);
    if p != page || !handles(t, z) {
        return None;
    }
    let near = |x: f64| ((pt[0] - x) * z as f64).hypot((pt[1] - (t.rect[1] + t.rect[3]) / 2.0) * z as f64) <= REACH as f64;
    if near(t.rect[2] + (CLEAR / z) as f64) {
        Some(Act::Right)
    } else {
        near(t.rect[0] - (CLEAR / z) as f64).then_some(Act::Left)
    }
}

/// Whether text `t` at zoom `z` has width handles: a paragraph that sets anew, tall enough.
fn handles(t: &TextPick, z: f32) -> bool {
    t.flows && (t.rect[3] - t.rect[1]) as f32 * z >= HANDLES_FROM
}

/// An annotation there that a press picks and moves: not a mark on text, whose words are the
/// page's to edit.
fn annotation(s: &App, page: usize, pt: [f64; 2]) -> bool {
    markup::hit(s, page, pt).is_some_and(|a| !a.text_mark())
}

/// Whether a press with the tool at `pt` is an annotation's: the tool is put down for it. What's
/// picked keeps its handles over one.
pub(super) fn yields(s: &App, page: usize, pt: [f64; 2]) -> bool {
    active(s) && width_at(s, page, pt).is_none() && picture::grip_at(s, page, pt).is_none() && annotation(s, page, pt)
}

/// The Edit tool's pointer on the pages.
pub(super) fn on_drag(s: &mut App, page: usize, pt: [f64; 2], d: &Drag, alt: bool, shift: bool) {
    match d.phase {
        Phase::Down => press(s, page, pt, alt),
        _ if picture::grabbing(s) => {
            picture::drag(s, page, pt, d, shift);
        }
        Phase::Move => drag(s, pt, shift),
        Phase::Up => release(s, pt, alt, d.cancelled()),
    }
}

fn press(s: &mut App, page: usize, pt: [f64; 2], alt: bool) {
    s.edit.el.error = None;
    s.edit.el.grab = None;
    s.edit.te.note = None;
    settle(s);
    // Where text being typed in stood: a press on the band around it takes hold of it.
    let band = text_edit::open_area(s).filter(|(p, r)| *p == page && inside(r, pt, BAND as f64 / zoom(s) as f64)).map(|a| a.1);
    // What's typed is kept first; what can't be stays open, with its reason.
    if !text_edit::commit(s) || !table_edit::commit(s) {
        return;
    }
    text_edit::pressed(s);
    let z = zoom(s);
    if let Some(act) = width_at(s, page, pt) {
        let Some(rect) = picked_text(s).map(|(_, t)| t.rect) else { return };
        s.edit.el.grab = Some(Grab { page, act, from: pt, start: rect, rect, going: false, again: false });
        return;
    }
    if let Some(grip) = picture::grip_at(s, page, pt) {
        s.edit.el.picked = None;
        picture::grab(s, page, pt, Some(grip));
        return;
    }
    // On what's picked already (its band too): a click goes inside, a drag moves it.
    if !alt
        && let Some((p, t)) = picked_text(s)
        && p == page
        && inside(&t.rect, pt, BAND as f64 / z as f64)
    {
        let (rect, again) = (t.rect, inside(&t.rect, pt, 1.0));
        s.edit.el.grab = Some(Grab { page, act: Act::Move, from: pt, start: rect, rect, going: false, again });
        return;
    }
    if let Some(r) = band
        && let Some(t) = text_edit::pick_near(s, page, r)
    {
        let rect = t.rect;
        select(s, page, Element::Text(t));
        s.edit.el.grab = Some(Grab { page, act: Act::Move, from: pt, start: rect, rect, going: false, again: false });
        return;
    }
    let was = picture::current(s).filter(|p| p.0 == page).map(|p| p.1.clone());
    match hit(s, page, pt, alt, true) {
        Some(Hit::Added(p) | Hit::Image(p)) => {
            s.edit.el.picked = None;
            picture::pick(s, page, p);
            picture::grab(s, page, pt, None);
        }
        Some(Hit::Ground(p)) => {
            s.edit.el.picked = None;
            let held = was.as_ref() == Some(&p);
            picture::pick(s, page, p);
            if held {
                picture::grab(s, page, pt, None);
            }
        }
        Some(Hit::Cell(table, row, col)) => {
            let again = table_edit::is_picked(s, page, &table, row, col);
            let rect = table_edit::cell(&table, row, col).map_or(table.geom.rect, |c| c.rect);
            select(s, page, Element::Cell { table, row, col });
            s.edit.el.grab = Some(Grab { page, act: Act::Move, from: pt, start: rect, rect, going: false, again });
        }
        Some(Hit::Text(t)) => {
            let rect = t.rect;
            select(s, page, Element::Text(t));
            s.edit.el.grab = Some(Grab { page, act: Act::Move, from: pt, start: rect, rect, going: false, again: false });
        }
        None => {
            s.edit.el.picked = None;
            s.edit.pi.picked = None;
        }
    }
}

fn drag(s: &mut App, pt: [f64; 2], shift: bool) {
    let z = zoom(s);
    let Some(g) = s.edit.el.grab.as_mut() else { return };
    g.going |= beyond(g.from, pt, z);
    if !g.going {
        return;
    }
    let (page, act, from, start) = (g.page, g.act, g.from, g.start);
    // A cell stays in its table.
    let Some((_, t)) = picked_text(s) else { return };
    let min = (t.size * 2.0).max(12.0);
    if let Some(why) = t.stuck.clone().filter(|_| act == Act::Move) {
        s.edit.el.grab = None;
        return fail(s, page, start, |_| t::edit_couldnt_move_text(why));
    }
    let area = page_area(s, page);
    let rect = match act {
        Act::Move => dragged(start, None, from, along(from, pt, shift), area),
        // The edge goes with the pointer from where it was taken; the other stays.
        Act::Left => [(start[0] + pt[0] - from[0]).clamp(area[0], (start[2] - min).max(area[0])), start[1], start[2], start[3]],
        Act::Right => [start[0], start[1], (start[2] + pt[0] - from[0]).clamp((start[0] + min).min(area[2]), area[2]), start[3]],
    };
    if act != Act::Move {
        reflow(s, page, [rect[0], rect[2]]);
    }
    if let Some(g) = s.edit.el.grab.as_mut() {
        g.rect = rect;
    }
}

fn release(s: &mut App, pt: [f64; 2], alt: bool, cancelled: bool) {
    let z = zoom(s);
    let Some(g) = s.edit.el.grab.take() else { return };
    if cancelled {
        s.edit.el.reflow = None;
        return;
    }
    if !g.going {
        if g.again {
            enter(s, Some(pt), alt);
        }
        return;
    }
    match g.act {
        Act::Move if picked_text(s).is_some() && moved(g.rect, g.start, z) => move_text(s, g.page, g.start, [g.rect[0] - g.start[0], g.rect[1] - g.start[1]]),
        Act::Move => {}
        Act::Left | Act::Right => finish_reflow(s),
    }
}

/// Inside what's picked, to type: at `pt`, or at its end.
pub(super) fn enter(s: &mut App, pt: Option<[f64; 2]>, alt: bool) {
    settle(s);
    let Some(p) = current(s).cloned() else { return };
    match p.what {
        Element::Text(t) => {
            let line = alt || matches!(t.target, TextTarget::Run(_));
            let last = t.lines.last().copied().unwrap_or(t.rect);
            let at = pt.unwrap_or([last[2], (last[1] + last[3]) / 2.0]);
            s.edit.el.picked = None;
            text_edit::press(s, p.page, at, line);
            // What can't be typed in stays picked, to be moved or deleted.
            if s.edit.te.open.is_none() {
                s.edit.el.picked = Some(Picked { what: Element::Text(t), ..p });
            }
        }
        Element::Cell { .. } => table_edit::open(s, pt, false),
    }
}

/// Text being typed in is closed as `rect` on page `page`: it's picked, as before it was opened.
pub(super) fn back_to(s: &mut App, page: usize, rect: [f64; 4]) {
    if active(s)
        && let Some(t) = text_edit::pick_near(s, page, rect)
    {
        select(s, page, Element::Text(t));
    }
}

/// ⌘Return: what's typed kept, and what it was typed in picked.
pub fn finish(s: &mut App) {
    if table_edit::typing(s) {
        table_edit::commit(s);
        return;
    }
    let area = text_edit::open_area(s);
    if text_edit::commit(s)
        && let Some((page, r)) = area
    {
        back_to(s, page, r);
    }
}

// ---- Moving, setting anew, deleting ----

fn move_text(s: &mut App, page: usize, from: [f64; 4], delta: [f64; 2]) {
    let Some((_, t)) = picked_text(s) else { return };
    let t = t.clone();
    let before = before(s, page, &LiftTarget::Text(t.target.clone()));
    match super::apply(s, Op::MoveText { page, target: t.target.clone(), delta }) {
        Some(OpResult::Placed { rect, lines, .. }) => {
            linger(s, page, before, Ink::Placed { from, to: shifted(from, delta) });
            placed(s, page, t, rect, lines);
        }
        Some(_) => {}
        None => fail(s, page, from, t::edit_couldnt_move_text),
    }
}

/// Text `t`, moved or set anew, picked where it is now.
fn placed(s: &mut App, page: usize, t: TextPick, rect: [f64; 4], lines: Vec<[f64; 4]>) {
    let target = match t.target {
        TextTarget::Run(i) => TextTarget::Run(i),
        TextTarget::Block(_) => TextTarget::Block(lines.clone()),
    };
    select(s, page, Element::Text(TextPick { target, rect, lines, ..t }));
}

/// The picked paragraph set `x` wide, as it would be, for the frame.
fn reflow(s: &mut App, page: usize, x: [f64; 2]) {
    let (z, ds) = (zoom(s), s.scale);
    let Some((_, t)) = picked_text(s) else { return };
    let (lines, size, start) = (t.lines.clone(), t.size, t.rect);
    if s.edit.el.reflow.is_none() {
        let Some(ed) = s.tab().and_then(|t| t.edit.editor.as_ref()) else { return };
        let Ok(editing) = engine::Editing::block(&ed.doc, page, &lines, (z * ds) as f64) else { return };
        let text = editing.text();
        s.edit.el.reflow = Some(Reflow { editing, text, x, size, start, lines, page, drawn: None, overflow: false, ask: None });
    }
    let theme = s.tab().map(|t| t.view.page_theme).unwrap_or_default();
    let Some(r) = s.edit.el.reflow.as_mut() else { return };
    // Too narrow for its text: it stays as it last could be set.
    if r.editing.set_width(x).is_err() {
        return;
    }
    let Ok(p) = r.editing.preview(&r.text, engine::Search::Indexed) else { return };
    (r.x, r.overflow) = (x, p.overflow);
    r.drawn = Some(Rc::new(text_edit::paint(p, start, z, ds, theme)));
}

/// Letting go of a width: set so, or, too long for the room below it, asked about.
fn finish_reflow(s: &mut App) {
    let Some(r) = s.edit.el.reflow.as_mut() else { return };
    if r.overflow {
        r.ask = Some(r.editing.fit(&r.text, engine::Search::Full).ok().flatten().filter(|f| f.0 < 1.0));
        return;
    }
    set_width(s, Grow::Push);
}

fn set_width(s: &mut App, grow: Grow) {
    let Some(mut r) = s.edit.el.reflow.take() else { return };
    let Some((_, t)) = picked_text(s) else { return };
    let t = t.clone();
    let before = before(s, r.page, &LiftTarget::Text(t.target.clone()));
    let (z, ds) = (zoom(s), s.scale);
    let theme = s.tab().map(|t| t.view.page_theme).unwrap_or_default();
    // Set smaller, it's drawn as that sets it.
    if let Grow::Fit(f) = grow
        && let Ok(p) = r.editing.preview_fit(&r.text, f, engine::Search::Indexed)
    {
        r.drawn = Some(Rc::new(text_edit::paint(p, r.start, z, ds, theme)));
    }
    match super::apply(s, Op::ReflowText { page: r.page, lines: r.lines, x: r.x, grow }) {
        Some(OpResult::Placed { rect, lines, setting }) => {
            if let Some(d) = r.drawn {
                linger(s, r.page, before, Ink::Drawn(d));
            }
            if grow == Grow::Overlap {
                text_edit::overlaps(s, r.page, rect);
            }
            if let Some(close) = setting.close_up {
                text_edit::offer(s, r.page, [rect[0], rect[3]], close);
            }
            let size = if let Grow::Fit(f) = grow { r.size * f } else { r.size };
            placed(s, r.page, TextPick { size, ..t }, rect, lines);
        }
        Some(_) => {}
        None => fail(s, r.page, r.start, t::edit_couldnt_move_text),
    }
}

fn fit(s: &mut App) {
    if let Some(Some((f, _))) = s.edit.el.reflow.as_ref().and_then(|r| r.ask) {
        set_width(s, Grow::Fit(f));
    }
}

fn overlap(s: &mut App) {
    set_width(s, Grow::Overlap);
}

fn as_it_was(s: &mut App) {
    s.edit.el.reflow = None;
}

/// ⌫ on picked text or a cell: the text goes; a cell is emptied, its row and table stay.
pub(super) fn delete(s: &mut App) -> bool {
    settle(s);
    let Some(p) = current(s).cloned() else { return false };
    s.edit.el.error = None;
    match p.what {
        Element::Cell { .. } => table_edit::clear(s),
        Element::Text(t) => {
            let before = before(s, p.page, &LiftTarget::Text(t.target.clone()));
            match super::apply(s, Op::DeleteText { page: p.page, target: t.target }) {
                Some(r) => {
                    linger(s, p.page, before, Ink::Gone);
                    s.edit.el.picked = None;
                    if let OpResult::Text(set) = r
                        && let Some(close) = set.close_up
                    {
                        text_edit::offer(s, p.page, [t.rect[0], t.rect[1]], close);
                    }
                }
                None => fail(s, p.page, t.rect, t::edit_couldnt_delete),
            }
        }
    }
    true
}

/// An arrow key on picked text or a picture: it goes `d` points at once, and becomes one edit
/// with the presses around it once they rest.
pub(super) fn nudge(s: &mut App, d: [f64; 2]) {
    s.edit.el.error = None;
    let Some(tab) = s.tab().map(|t| t.id) else { return };
    let (page, what, from, room, target) = if let Some((page, t)) = picked_text(s) {
        (page, Moving::Text(t.target.clone()), t.rect, page_area(s, page), LiftTarget::Text(t.target.clone()))
    } else if let Some(p) = picture::at_rest(s) {
        (p.page, Moving::Image(p.pick.clone()), p.rect, p.room, p.pick.lift())
    } else {
        return;
    };
    if s.edit.el.nudge.is_none() {
        ask_lift(s, page, target, from);
        s.edit.el.nudge = Some(Nudge { tab, page, what, from, by: [0.0; 2], room, at: None });
    }
    let Some(n) = s.edit.el.nudge.as_mut() else { return };
    let to = dragged(n.from, None, [0.0; 2], [n.by[0] + d[0], n.by[1] + d[1]], n.room);
    n.by = [to[0] - n.from[0], to[1] - n.from[1]];
    n.at = None;
}

/// How far the arrows have moved what's picked on page `page`, not yet an edit.
pub(super) fn nudged(s: &App, page: usize) -> [f64; 2] {
    let here = s.tab().map(|t| t.id);
    s.edit.el.nudge.as_ref().filter(|n| n.page == page && Some(n.tab) == here).map_or([0.0; 2], |n| n.by)
}

/// What the arrows moved made an edit now.
pub(super) fn settle(s: &mut App) {
    let Some(n) = s.edit.el.nudge.take() else { return };
    if n.by == [0.0; 2] {
        return;
    }
    let Some(i) = s.tabs.iter().position(|t| t.id == n.tab) else { return };
    let to = shifted(n.from, n.by);
    // The tab went behind before the keys rested: its edit is made there, unseen.
    let shown = i == s.active;
    match n.what {
        Moving::Text(target) if shown && picked_text(s).is_some_and(|(p, t)| p == n.page && t.target == target) => move_text(s, n.page, n.from, n.by),
        Moving::Text(target) => {
            super::apply_at(s, i, Op::MoveText { page: n.page, target, delta: n.by });
        }
        Moving::Image(pick) if shown => picture::place(s, n.page, pick, n.from, to, false),
        Moving::Image(pick) => {
            super::apply_at(s, i, pick.moved(n.page, to));
        }
    }
}

// ---- The picture of what's moving ----

/// Ask for what drawing `what` of page `page` (at `rect`) apart from its page takes.
pub(super) fn ask_lift(s: &mut App, page: usize, what: LiftTarget, rect: [f64; 4]) {
    let (z, ds) = (zoom(s), s.scale);
    let area = page_area(s, page);
    let Some(tab) = s.tab() else { return };
    let (Some(doc), Some(ed)) = (tab.doc.as_ref(), tab.edit.editor.as_ref()) else { return };
    let theme = tab.view.page_theme;
    let key = LiftKey { doc: doc.id(), page, what: what.clone(), px: (z * ds).to_bits(), theme };
    if s.edit.el.lift.as_ref().is_some_and(|l| l.0 == key) {
        return;
    }
    let (ed, base, out, job, trace) = (ed.doc.clone(), ed.base.clone(), s.edit.el.lifted.clone(), key.clone(), s.trace);
    s.edit.el.lift = Some((key, None));
    off(s, "lift", move || {
        let t0 = rune::time::now();
        let raw = draw_lift(&ed, &base, page, &what, rect, area, z * ds, theme);
        if trace {
            eprintln!("trace: edit: lifted off page {} in {:.1} ms{}", page + 1, t0.elapsed().as_secs_f32() * 1000.0, if raw.is_none() { ": it can't be" } else { "" });
        }
        if let Ok(mut o) = out.lock() {
            *o = Some((job, raw));
        }
    });
    take_lift(s);
}

/// The page without `what` around `rect`, and `what` alone, at `px` pixels per point or as many
/// as `LIFT_MOST` allows.
#[allow(clippy::too_many_arguments)]
fn draw_lift(ed: &reader_ops::pdf::EditDoc, base: &reader_core::Document, page: usize, what: &LiftTarget, rect: [f64; 4], area: [f64; 4], px: f32, theme: PageTheme) -> Option<RawLift> {
    let r = [rect[0].max(area[0]), rect[1].max(area[1]), rect[2].min(area[2]), rect[3].min(area[3])].map(|v| v as f32);
    let (w, h) = (r[2] - r[0], r[3] - r[1]);
    if w <= 0.0 || h <= 0.0 {
        return None;
    }
    let scale = px.min(LIFT_MOST / w.max(h));
    // A little over: glyphs reach past their box, and edges are anti-aliased.
    let over = 3.0;
    let (x0, y0) = (((r[0] * scale).floor() - over).max(0.0) as u32, ((r[1] * scale).floor() - over).max(0.0) as u32);
    let (fw, fh) = RenderRequest::full_pixels(reader_core::Size::new(area[2] as f32, area[3] as f32), scale);
    let (x1, y1) = ((((r[2] * scale).ceil() + over) as u32).min(fw), (((r[3] * scale).ceil() + over) as u32).min(fh));
    let region = PixelRect::new(x0, y0, x1.saturating_sub(x0), y1.saturating_sub(y0));
    let lift = reader_ops::edit::lift(ed, page, what).ok()?;
    let cancel = CancelToken::new();
    let req = RenderRequest { theme, no_zoom: false, ..RenderRequest::page(page, scale).region(region) };
    let under = base.with_overlay(lift.under).ok()?.render(&req, &cancel).ok()?;
    let ink = base.with_overlay(lift.ink).ok()?.render(&RenderRequest { background: [0; 4], annotations: false, ..req }, &cancel).ok()?;
    if under.truncated || ink.truncated || (under.width, under.height) != (ink.width, ink.height) {
        return None;
    }
    let at = |v: u32| v as f64 / scale as f64;
    Some(RawLift { size: [ink.width, ink.height], under: under.data, ink: ink.data, area: [at(x0), at(y0), at(x0 + ink.width), at(y0 + ink.height)] })
}

/// A lift drawn since: kept for what asked for it. True when it was.
fn take_lift(s: &mut App) -> bool {
    let Some((key, raw)) = s.edit.el.lifted.lock().ok().and_then(|mut o| o.take()) else { return false };
    let px = raw.map(|r| {
        let (under, ink) = (rune::Pixels::new(), rune::Pixels::new());
        under.set(r.size[0], r.size[1], r.under);
        ink.set(r.size[0], r.size[1], r.ink);
        Rc::new(LiftPixels { under, ink, area: r.area })
    });
    if let Some(l) = s.edit.el.linger.borrow_mut().as_mut().filter(|l| l.key.as_ref() == Some(&key)) {
        (l.lift, l.key) = (px.clone(), None);
    }
    match s.edit.el.lift.as_mut().filter(|l| l.0 == key) {
        Some(l) => {
            l.1 = px;
            true
        }
        None => false,
    }
}

/// The lift of what's about to change, or what it will be known by when it's drawn.
pub(super) type Before = (Option<Rc<LiftPixels>>, Option<LiftKey>);

pub(super) fn before(s: &App, page: usize, what: &LiftTarget) -> Before {
    match s.edit.el.lift.as_ref().filter(|(k, _)| k.page == page && k.what == *what && Some(k.doc) == doc_id(s)) {
        Some((_, Some(l))) => (Some(l.clone()), None),
        Some((k, None)) => (None, Some(k.clone())),
        None => (None, None),
    }
}

/// The edit just made on page `page` stays drawn as `ink` till the page is.
fn linger(s: &App, page: usize, (lift, key): Before, ink: Ink) {
    let (Some(tab), Some(doc)) = (s.tab().map(|t| t.id), doc_id(s)) else { return };
    *s.edit.el.linger.borrow_mut() = Some(Linger { tab, page, doc, lift, key, ink });
}

/// A picture put from `from` to `to`, or deleted (none), by the edit just made.
pub(super) fn linger_picture(s: &App, page: usize, before: Before, from: [f64; 4], to: Option<[f64; 4]>) {
    linger(s, page, before, to.map_or(Ink::Gone, |to| Ink::Placed { from, to }));
}

pub(super) fn linger_cell(s: &App, page: usize, face: table_edit::Face) {
    linger(s, page, (None, None), Ink::Cell(Box::new(face)));
}

fn image(key: &'static str, px: &rune::Pixels, r: [f64; 4], z: f32) -> El {
    let [x0, y0, x1, y1] = r.map(|v| v as f32 * z);
    el().key(key).absolute(x0, y0).size(x1 - x0, y1 - y0).pixels(px)
}

/// Where the lifted area `a` of something at `from` goes when that goes to `to`.
fn carried(a: [f64; 4], from: [f64; 4], to: [f64; 4]) -> [f64; 4] {
    let k = [0, 1].map(|i| (to[i + 2] - to[i]) / (from[i + 2] - from[i]).max(1e-6));
    [to[0] + (a[0] - from[0]) * k[0], to[1] + (a[1] - from[1]) * k[1], to[0] + (a[2] - from[0]) * k[0], to[1] + (a[3] - from[1]) * k[1]]
}

/// What's moving on page `i`, or just moved, over the page and under the frames.
pub(super) fn under_frames(s: &App, i: usize, z: f32, mut e: El) -> El {
    let settled = {
        let l = s.edit.el.linger.borrow();
        l.as_ref().is_some_and(|l| s.tab().is_none_or(|t| t.id == l.tab) && (doc_id(s) != Some(l.doc) || l.page == i && crate::tiles::page_current(s, i)))
    };
    if settled {
        *s.edit.el.linger.borrow_mut() = None;
    }
    if let Some(l) = s.edit.el.linger.borrow().as_ref().filter(|l| l.page == i && s.tab().is_some_and(|t| t.id == l.tab)) {
        let mut over = el().key("element-linger").absolute(0.0, 0.0);
        if let Some(px) = &l.lift {
            over = over.child(image("element-linger-under", &px.under, px.area, z));
        }
        over = match (&l.ink, &l.lift) {
            (Ink::Placed { from, to }, Some(px)) => over.child(image("element-linger-ink", &px.ink, carried(px.area, *from, *to), z)),
            (Ink::Drawn(d), _) => over.child(d.at("element-linger-ink", z)),
            (Ink::Cell(f), _) => over.child(f.at_rest(s, z)),
            _ => over,
        };
        e = e.child(over);
    }
    // What's held or nudged, where it would go; a width, its text set so.
    let held = s.edit.el.grab.as_ref().filter(|g| g.going && g.page == i && g.act == Act::Move && picked_text(s).is_some()).map(|g| (g.start, g.rect));
    let by = nudged(s, i);
    let held = held.or_else(|| picture::moving(s, i)).or_else(|| s.edit.el.nudge.as_ref().filter(|_| by != [0.0; 2]).map(|n| (n.from, shifted(n.from, by))));
    let set = s.edit.el.reflow.as_ref().filter(|r| r.page == i && picked_text(s).is_some());
    if held.is_none() && set.is_none() {
        return e;
    }
    let px = s.edit.el.lift.as_ref().and_then(|l| l.1.clone()).filter(|_| s.edit.el.lift.as_ref().is_some_and(|l| l.0.page == i && Some(l.0.doc) == doc_id(s)));
    if let Some(px) = &px {
        e = e.child(image("element-lift-under", &px.under, px.area, z));
    }
    match (set.and_then(|r| r.drawn.as_ref()), held, &px) {
        (Some(d), ..) => e.child(d.at("element-lift-ink", z)),
        (None, Some((from, to)), Some(px)) => e.child(image("element-lift-ink", &px.ink, carried(px.area, from, to), z)),
        _ => e,
    }
}

// ---- The pointer ----

/// The pointer at view point (x, y) of the pages with the tool on. True when what it's over changed.
pub fn hover(s: &mut App, x: f32, y: f32) -> bool {
    s.edit.el.pointer = s.tab().map(|t| (t.id, x, y));
    let over = (|| {
        if !active(s) || s.edit.el.reflow.as_ref().is_some_and(|r| r.ask.is_some()) {
            return None;
        }
        let tab = s.tab()?;
        let l = &tab.view.layout;
        // Mid-pinch the pages aren't yet where the layout has them.
        if tab.doc.is_none() || l.is_empty() || l.arrange.grid() || tab.view.pinch != 1.0 {
            return None;
        }
        let (page, p) = l.to_page(reader_core::Point::new(tab.view.scroll[0] + x, tab.view.scroll[1] + y));
        let pt = [p.x as f64, p.y as f64];
        Some((tab.id, page, over_at(s, page, pt)?))
    })();
    std::mem::replace(&mut s.edit.el.over, over) != over
}

/// The pages went elsewhere under the pointer (scrolled, zoomed, edited, another tab): what it's
/// over is told again. True when that changed.
pub fn follow(s: &mut App) -> bool {
    let view = s.tab().and_then(|t| Some((t.id, t.doc.as_ref()?.id(), t.view.scroll.map(f32::to_bits), (t.view.layout.zoom * t.view.pinch).to_bits())));
    if view == s.edit.el.view {
        return false;
    }
    s.edit.el.view = view;
    if !active(s) || grabbing(s) {
        return false;
    }
    match s.edit.el.pointer.filter(|p| view.is_some_and(|v| v.0 == p.0)) {
        Some((_, x, y)) => hover(s, x, y),
        None => s.edit.el.over.take().is_some(),
    }
}

/// The pointer left the pages: it's over nothing. True when it was over something.
pub fn left(s: &mut App) -> bool {
    s.edit.el.pointer = None;
    s.edit.el.over.take().is_some()
}

fn over_at(s: &App, page: usize, pt: [f64; 2]) -> Option<Over> {
    if width_at(s, page, pt).is_some() {
        return Some(Over::Width);
    }
    if let Some(g) = picture::grip_at(s, page, pt) {
        return Some(Over::Grip(g));
    }
    let band = BAND as f64 / zoom(s) as f64;
    if let Some((_, r)) = text_edit::open_area(s).filter(|a| a.0 == page && inside(&a.1, pt, band)) {
        return Some(if inside(&r, pt, 1.0) { Over::Inside } else { Over::Movable });
    }
    if annotation(s, page, pt) {
        return Some(Over::Movable);
    }
    if let Some((_, t)) = picked_text(s).filter(|(p, t)| *p == page && inside(&t.rect, pt, band)) {
        return Some(if inside(&t.rect, pt, 1.0) { Over::Inside } else { Over::Movable });
    }
    let held = |p: &Pick| picture::current(s).is_some_and(|c| c.0 == page && c.1 == *p);
    match hit(s, page, pt, false, false)? {
        Hit::Added(p) | Hit::Image(p) | Hit::Ground(p) if held(&p) => Some(Over::Movable),
        Hit::Added(p) | Hit::Image(p) => picture::rect(s, page, &p).map(Over::Pickable),
        Hit::Ground(_) => None,
        Hit::Text(t) => Some(Over::Pickable(t.rect)),
        Hit::Cell(t, row, col) if table_edit::is_picked(s, page, &t, row, col) => Some(Over::Inside),
        Hit::Cell(t, row, col) => table_edit::cell(&t, row, col).map(|c| Over::Cell(c.rect)),
    }
}

/// The tool's pointer.
pub(super) fn cursor(s: &App) -> Option<Cursor> {
    let swaps = s.tab().is_some_and(|t| t.view.layout.rotation.swaps_axes());
    if let Some(g) = &s.edit.el.grab
        && g.going
        && picked_text(s).is_some()
    {
        return Some(if g.act == Act::Move {
            Cursor::Move
        } else if swaps {
            Cursor::ResizeNs
        } else {
            Cursor::ResizeEw
        });
    }
    if let Some(g) = picture::held(s) {
        return Some(g.map_or(Cursor::Move, |g| grip_cursor(g, swaps)));
    }
    let here = s.tab().map(|t| t.id);
    Some(match s.edit.el.over.filter(|o| Some(o.0) == here).map(|o| o.2) {
        Some(Over::Width) => if swaps { Cursor::ResizeNs } else { Cursor::ResizeEw },
        Some(Over::Grip(g)) => grip_cursor(g, swaps),
        Some(Over::Movable | Over::Pickable(_)) => Cursor::Move,
        Some(Over::Inside) => Cursor::Text,
        Some(Over::Cell(_)) | None => Cursor::Default,
    })
}

fn grip_cursor(g: usize, swaps: bool) -> Cursor {
    match g {
        0 | 3 => if swaps { Cursor::ResizeNesw } else { Cursor::ResizeNwse },
        1 | 2 => if swaps { Cursor::ResizeNwse } else { Cursor::ResizeNesw },
        4 | 6 => if swaps { Cursor::ResizeEw } else { Cursor::ResizeNs },
        _ => if swaps { Cursor::ResizeNs } else { Cursor::ResizeEw },
    }
}

/// The page is a scan with recognised words laid over it unseen, and its picture is what's picked.
pub(super) fn on_scan(s: &App) -> bool {
    picture::at_rest(s).is_some_and(|p| p.ground && text_edit::unseen(s, p.page))
}

// ---- Menus ----

/// A right-click with the tool at view point (`x`, `y`): what's there is picked, and its menu opens
/// at `at`. False where there's nothing of the page's own (or an annotation, or text being typed
/// in: the page's menu).
pub fn context_menu(s: &mut App, x: f32, y: f32, at: crate::own_menu::At) -> bool {
    if !active(s) || s.edit.te.open.is_some() {
        return false;
    }
    let Some(tab) = s.tab() else { return false };
    let l = &tab.view.layout;
    if tab.doc.is_none() || l.is_empty() || l.arrange.grid() {
        return false;
    }
    let (page, p) = l.to_page(reader_core::Point::new(tab.view.scroll[0] + x, tab.view.scroll[1] + y));
    let pt = [p.x as f64, p.y as f64];
    if annotation(s, page, pt) || super::editor(s).is_none() || !commit(s) {
        return false;
    }
    s.edit.el.error = None;
    let keep = picked_text(s).is_some_and(|(q, t)| q == page && inside(&t.rect, pt, 1.0));
    if !keep {
        match hit(s, page, pt, false, true) {
            Some(Hit::Added(p) | Hit::Image(p) | Hit::Ground(p)) => {
                s.edit.el.picked = None;
                picture::pick(s, page, p);
            }
            Some(Hit::Cell(table, row, col)) => select(s, page, Element::Cell { table, row, col }),
            Some(Hit::Text(t)) => select(s, page, Element::Text(t)),
            None => return false,
        }
    }
    open_menu(s, Some((page, pt)), at);
    true
}

/// What's picked, its menu from the keyboard: under it.
pub(super) fn menu_from_keys(s: &mut App) -> bool {
    let place = match current(s) {
        Some(Picked { page, what: Element::Text(t), .. }) => Some((*page, t.rect)),
        Some(Picked { page, what: Element::Cell { table, row, col }, .. }) => table_edit::cell(table, *row, *col).map(|c| (*page, c.rect)),
        None => picture::at_rest(s).filter(|_| active(s)).map(|p| (p.page, p.rect)),
    };
    let Some((page, r)) = place else { return false };
    let Some(tab) = s.tab() else { return false };
    let l = &tab.view.layout;
    let vr = l.rect_to_view(page, Rect::new(r[0] as f32, r[1] as f32, r[2] as f32, r[3] as f32));
    let at = (s.canvas_at[0] + vr.x0 - tab.view.scroll[0], s.canvas_at[1] + vr.y1 - tab.view.scroll[1] + 4.0);
    open_menu(s, None, crate::own_menu::At::Point(at.0, at.1));
    true
}

/// The picked thing's menu. `press`: where it was asked for, for the pictures under it there.
fn open_menu(s: &mut App, press: Option<(usize, [f64; 2])>, at: crate::own_menu::At) {
    use crate::own_menu::{Item, Rows};
    use rune_theme_opencode::icons as ic;
    // A picture under the words or the table, which a click can't reach.
    let beneath = press.and_then(|(page, pt)| picture::under(s, page, pt).into_iter().next().map(|p| (page, p.pick))).filter(|_| current(s).is_some());
    let select_image = Item::new("select-image", t::edit_select_image()).icon(&ic::PHOTO);
    let gone = |label: &str| Item::new("delete", label.to_string()).icon(&ic::TRASH).shortcut_of("delete-selected").danger();
    let (title, rows) = match current(s).map(|p| p.what.clone()) {
        Some(Element::Cell { table, .. }) => (t::edit_table(), table_edit::menu_rows(&table).group().item_if(beneath.is_some(), select_image)),
        Some(Element::Text(_)) => (
            t::markup_edit_text(),
            Rows::new().item(Item::new("type", t::markup_edit_text()).icon(&text_edit::ICON).shortcut_of("edit-text-box")).item_if(beneath.is_some(), select_image).group().item(gone(t::pages_delete())),
        ),
        None => {
            let Some(p) = picture::at_rest(s) else { return };
            let hit = crate::reading::images::hit_at(s, p.page, press.map_or([((p.rect[0] + p.rect[2]) / 2.0) as f32, ((p.rect[1] + p.rect[3]) / 2.0) as f32], |(_, pt)| pt.map(|v| v as f32)));
            let rows = Rows::new()
                .item_if(hit.is_some(), Item::new("copy-image", t::image_copy()).icon(&ic::COPY).shortcut_of("copy-picked-image"))
                .item_if(hit.is_some(), Item::new("save-image", t::image_save()).icon(&ic::DOWNLOAD))
                .group()
                .item(gone(t::pages_delete()));
            return crate::own_menu::open(s, t::edit_image(), rows.done(), at, move |s, picked, tx| match (picked, &hit) {
                ("copy-image", Some(h)) => {
                    crate::reading::images::copy_page_image(s, h, tx);
                }
                ("save-image", Some(h)) => crate::reading::images::save_page_image(s, h, tx),
                ("delete", _) => markup::delete_selected(s),
                _ => {}
            });
        }
    };
    let rows = match current(s).map(|p| &p.what) {
        Some(Element::Cell { table, .. }) => table_edit::menu_removals(rows.group(), table),
        _ => rows,
    };
    crate::own_menu::open(s, title, rows.done(), at, move |s, picked, _| match picked {
        "type" => enter(s, press.map(|p| p.1), false),
        "delete" => markup::delete_selected(s),
        "select-image" => {
            if let Some((page, p)) = beneath.clone() {
                deselect(s);
                picture::pick(s, page, p);
            }
        }
        id => table_edit::run(s, id),
    });
}

/// Whether the page's menu offers Edit table at `pt` of page `page`.
pub fn table_offered(s: &App, page: usize, pt: [f64; 2]) -> bool {
    table_edit::offered(s, page, pt)
}

/// Edit image, from the page's menu: the tool on, and the topmost picture at `pt` picked.
pub fn edit_image_at(s: &mut App, page: usize, pt: [f64; 2]) {
    if !active(s) {
        markup::set_tool(s, Tool::Text);
    }
    deselect(s);
    if let Some(p) = picture::under(s, page, pt).into_iter().next() {
        picture::pick(s, page, p.pick);
    }
}

/// Edit table, from the page's menu: the tool on, and the cell at `pt` picked.
pub fn edit_table_at(s: &mut App, page: usize, pt: [f64; 2]) {
    if !active(s) {
        markup::set_tool(s, Tool::Text);
    }
    deselect(s);
    if let Some((table, row, col)) = table_edit::at(s, page, pt, true) {
        select(s, page, Element::Cell { table, row, col });
    }
}

// ---- Each frame ----

/// What workers finished, the arrows' rest, and a field waiting for the keys.
pub(super) fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = take_lift(s);
    changed |= table_edit::poll(s);
    if let Some(key) = s.edit.el.focus.take() {
        tx.focus_when_shown(key, false);
    }
    let now = tx.clock();
    let here = s.tab().map(|t| t.id);
    if let Some(n) = s.edit.el.nudge.as_mut() {
        let since = *n.at.get_or_insert(now);
        let left = REST - (now - since);
        if left <= 0.0 || Some(n.tab) != here {
            settle(s);
            changed = true;
        } else {
            tx.wake_after(std::time::Duration::from_secs_f64(left));
        }
    }
    changed
}

/// The outline under the pointer, what's picked with its handles, and what went wrong, on page
/// `i` at zoom `z`.
pub(super) fn overlay(s: &App, i: usize, z: f32, k: &Kit, mut e: El) -> El {
    let tab = s.tab().map(|t| t.id);
    let ink = accent(s);
    if active(s) {
        if let Some((_, _, over)) = s.edit.el.over.filter(|o| o.1 == i && Some(o.0) == tab && s.edit.el.grab.is_none() && picture::held(s).is_none()) {
            let wash = Color { a: 0.08, ..ink };
            e = match over {
                Over::Pickable(r) => e.child(boxed(r, z, 1.0).key("element-hover").radius(2.0).fill(wash).border(1.5, ink)),
                Over::Cell(r) => e.child(boxed(r, z, 0.0).key("element-hover").fill(wash)),
                _ => e,
            };
        }
        if let Some((_, t)) = picked_text(s).filter(|p| p.0 == i && !typing(s)) {
            e = text_frame(s, t, i, z, ink, e);
        }
        e = table_edit::overlay(s, i, z, k, ink, e);
        if let Some(r) = s.edit.el.reflow.as_ref().filter(|r| r.page == i) {
            e = ask_bar(r, z, k, e);
        }
    }
    let error = s.edit.el.error.as_ref().filter(|f| f.page == i && Some(f.tab) == tab && s.edit.te.open.is_none());
    match error {
        Some(f) => {
            let words = crate::chrome::inline_error("element-error-words", f.words.clone(), k).max_w(360.0);
            e.child(text_edit::bar(k, text_edit::Tone::Error).key("element-error").absolute(f.at[0] as f32 * z - CLEAR, f.at[3] as f32 * z + 8.0).child(words))
        }
        None => e,
    }
}

/// An element over page-space `r` at zoom `z`, `out` points larger all round.
pub(super) fn boxed(r: [f64; 4], z: f32, out: f32) -> El {
    let [x0, y0, x1, y1] = r.map(|v| v as f32 * z);
    el().absolute(x0 - out, y0 - out).size(x1 - x0 + 2.0 * out, y1 - y0 + 2.0 * out)
}

fn text_frame(s: &App, t: &TextPick, i: usize, z: f32, ink: Color, mut e: El) -> El {
    let grab = s.edit.el.grab.as_ref().filter(|g| g.going);
    // While its width is dragged the frame is as tall as its text is set.
    let set = s.edit.el.reflow.as_ref().and_then(|r| r.drawn.as_ref().map(|d| [r.x[0], r.start[1], r.x[1], d.foot().max(r.start[1] + 1.0)]));
    let r = set.or(grab.map(|g| g.rect)).unwrap_or_else(|| shifted(t.rect, nudged(s, i)));
    e = e.child(boxed(r, z, CLEAR).key("text-select-frame").radius(2.0).border(1.5, ink));
    if handles(t, z) && grab.is_none_or(|g| g.act != Act::Move) {
        let paper = crate::tiles::solid_color(Some(s.tab().map(|t| t.view.page_theme).unwrap_or_default().paper()));
        let y = (r[1] + r[3]) as f32 / 2.0 * z;
        for (key, x) in [("text-handle-left", r[0] as f32 * z - CLEAR), ("text-handle-right", r[2] as f32 * z + CLEAR)] {
            e = e.child(el().key(key).absolute(x - HANDLE / 2.0, y - HANDLE / 2.0).size(HANDLE, HANDLE).radius(HANDLE / 2.0).fill(paper).border(1.5, ink));
        }
    }
    e
}

/// A paragraph set at a width it doesn't fit below: what to do.
fn ask_bar(r: &Reflow, z: f32, k: &Kit, e: El) -> El {
    let Some(fits) = r.ask else { return e };
    let words = if fits.is_some() { t::text_wont_fit().to_string() } else { format!("{} {}", t::text_wont_fit(), t::text_fit_none()) };
    let foot = r.drawn.as_ref().map_or(r.start[3], |d| d.foot());
    let mut bar = text_edit::bar(k, text_edit::Tone::Error).key("text-reflow-note").absolute(r.x[0] as f32 * z - 2.0, foot as f32 * z + 8.0).child(crate::chrome::inline_error("text-reflow-error", words, k));
    if let Some((_, pt)) = fits {
        bar = bar.child(Button::new(t::text_fit(format!("{pt:.1}"))).control_size(ControlSize::Small).on_press(fit).build(k).key("text-reflow-fit"));
    }
    let quiet = |label: &str, key: &'static str, f: fn(&mut App)| Button::new(label.to_string()).variant(ButtonVariant::Ghost).control_size(ControlSize::Small).on_press(f).build(k).key(key);
    e.child(bar.child(quiet(t::text_overlap(), "text-reflow-overlap", overlap)).child(quiet(t::undo(), "text-reflow-undo", as_it_was)))
}
#[cfg(all(test, feature = "fs"))]
mod tests {
    use super::*;
    use rune::{Key, KeyEvent, Mods, Runtime};

    type Rt = Runtime<App>;

    /// Two pages. The first: a paragraph of three lines, a line of its own, a picture, a 6-point
    /// icon and a ruled table of three columns and three rows, its middle cell empty. The second:
    /// one picture as its ground, with words over it unseen, as recognition leaves them.
    pub(in crate::edit) fn fixture() -> Vec<u8> {
        let mut first = String::from("BT /F1 12 Tf 72 700 Td (The first line of the paragraph runs to about here,) Tj 0 -14 Td (the second goes on for much the same way as it did,) Tj 0 -14 Td (and the third ends it.) Tj ET\n");
        first += "BT /F1 12 Tf 72 620 Td (A line of its own.) Tj ET\n";
        first += "q 200 0 0 100 72 460 cm /Im0 Do Q\nq 6 0 0 6 400 560 cm /Im0 Do Q\n";
        for y in [400, 370, 340, 310] {
            first += &format!("72 {y} m 372 {y} l S\n");
        }
        for x in [72, 172, 272, 372] {
            first += &format!("{x} 310 m {x} 400 l S\n");
        }
        for (row, words) in [["Name", "Colour", "Count"], ["Apple", "", "12"], ["Plum", "Purple", "7"]].iter().enumerate() {
            for (col, w) in words.iter().enumerate().filter(|w| !w.1.is_empty()) {
                first += &format!("BT /F1 11 Tf {} {} Td ({w}) Tj ET\n", 78 + 100 * col, 381 - 30 * row);
            }
        }
        let second = "q 612 0 0 792 0 0 cm /Im0 Do Q\nBT 3 Tr /F1 12 Tf 100 700 Td (Words of the scan) Tj ET\n";
        pdf(&first, second)
    }

    /// A PDF of two Letter pages drawing these, with a font (F1) and a picture (Im0) to draw with.
    fn pdf(first: &str, second: &str) -> Vec<u8> {
        let page = |n: usize| format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents {n} 0 R /Resources << /Font << /F1 7 0 R >> /XObject << /Im0 8 0 R >> >> >>");
        let stream = |s: &str| format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len());
        let objs = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
            page(5),
            page(6),
            stream(first),
            stream(second),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_string(),
            "<< /Type /XObject /Subtype /Image /Width 2 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length 13 >>\nstream\n2060A0F0C040>\nendstream".to_string(),
        ];
        let mut out = String::from("%PDF-1.7\n");
        let mut at = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            at.push(out.len());
            out += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
        }
        let x = out.len();
        out += &format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
        at.iter().for_each(|o| out += &format!("{o:010} 00000 n \n"));
        out += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1);
        out.into_bytes()
    }

    struct Bench {
        rt: Rt,
        dir: std::path::PathBuf,
    }

    impl Drop for Bench {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    impl Bench {
        /// The fixture open with the Edit tool on.
        fn new(name: &str) -> Bench {
            Bench::of(name, fixture())
        }

        fn of(name: &str, pdf: Vec<u8>) -> Bench {
            crate::init_headless_process();
            let dir = std::env::temp_dir().join(format!("reader-elements-{name}-{}", std::process::id()));
            std::fs::create_dir_all(&dir).unwrap();
            let path = dir.join("page.pdf");
            std::fs::write(&path, pdf).unwrap();
            let mut rt = crate::build_headless_app((1180.0, 1000.0)).headless_runtime((1180.0, 1000.0), rune::Env::new(false, 1.0));
            rt.update(|s, _| {
                // The page's picture isn't recognised: that takes a debug build half a minute.
                s.bench = true;
                s.tabs.clear();
                s.open_path(path);
                markup::set_tool(s, Tool::Text);
            });
            let mut b = Bench { rt, dir };
            b.settle();
            b
        }

        fn settle(&mut self) {
            self.rt.invalidate();
            (0..3).for_each(|_| self.frame());
        }

        fn frame(&mut self) {
            self.rt.frame(1.0 / 60.0);
        }

        fn window(&self, page: usize, pt: [f64; 2]) -> (f32, f32) {
            let s = &self.rt.state;
            let v = &s.tab().unwrap().view;
            let p = v.layout.to_view(page, reader_core::Point::new(pt[0] as f32, pt[1] as f32));
            (s.canvas_at[0] + p.x - v.scroll[0], s.canvas_at[1] + p.y - v.scroll[1])
        }

        fn drag(&mut self, page: usize, from: [f64; 2], to: [f64; 2]) {
            self.hold(page, from, to);
            let (x, y) = self.window(page, to);
            self.rt.pointer_up(x, y);
            self.frame();
        }

        /// A drag with the button still down.
        fn hold(&mut self, page: usize, from: [f64; 2], to: [f64; 2]) {
            let ((x0, y0), (x1, y1)) = (self.window(page, from), self.window(page, to));
            self.rt.pointer_down(x0, y0);
            self.frame();
            self.rt.pointer_move((x0 + x1) / 2.0, (y0 + y1) / 2.0);
            self.rt.pointer_move(x1, y1);
            self.frame();
        }

        fn click(&mut self, page: usize, at: [f64; 2]) {
            let (x, y) = self.window(page, at);
            self.rt.pointer_down(x, y);
            self.rt.pointer_up(x, y);
            self.frame();
            self.frame();
        }

        fn key(&mut self, key: Key, mods: Mods) {
            self.rt.key(KeyEvent { key, mods });
            self.frame();
            self.frame();
        }

        fn press(&mut self, key: Key) {
            self.key(key, Mods::default());
        }

        /// A press on one of the pill's buttons.
        fn pill(&mut self, key: &str) {
            let (x, y) = self.rt.find(key).unwrap_or_else(|| panic!("{key} isn't shown"));
            self.rt.pointer_down(x, y);
            self.rt.pointer_up(x, y);
            self.settle();
        }

        fn undos(&self) -> usize {
            self.rt.state.tab().unwrap().edit.editor.as_ref().unwrap().doc.history().len()
        }

        fn words(&self, page: usize) -> Vec<engine::Run> {
            engine::runs(&self.rt.state.tab().unwrap().edit.editor.as_ref().unwrap().doc, page).unwrap()
        }

        fn images(&self) -> Vec<[f64; 4]> {
            reader_ops::edit::page_images::list(&self.rt.state.tab().unwrap().edit.editor.as_ref().unwrap().doc, 0).unwrap().iter().map(|p| p.rect).collect()
        }

        fn table(&self) -> (Arc<PageTable>, usize, usize) {
            match current(&self.rt.state).map(|p| &p.what) {
                Some(Element::Cell { table, row, col }) => (table.clone(), *row, *col),
                other => panic!("no cell is picked: {other:?}"),
            }
        }
    }

    const PARA: [f64; 2] = [150.0, 103.0];
    const PICTURE: [f64; 4] = [72.0, 232.0, 272.0, 332.0];

    fn near(a: [f64; 4], b: [f64; 4]) -> bool {
        a.iter().zip(b).all(|(a, b)| (a - b).abs() < 1.0)
    }

    #[test]
    fn text_is_picked_moved_nudged_typed_in_and_deleted() {
        let mut b = Bench::new("text");
        b.click(0, PARA);
        assert_eq!(picked_kind(&b.rt.state), Some(Kind::Text), "a click picks the paragraph");
        assert!(b.rt.find("text-select-frame").is_some() && b.rt.find("text-handle-right").is_some());
        assert_eq!(b.undos(), 0);
        let was = b.words(0)[0].rect;

        // Dragged, its picture goes with it before anything is written.
        b.hold(0, PARA, [PARA[0] + 60.0, PARA[1] + 20.0]);
        assert!(b.rt.find("element-lift-under").is_some() && b.rt.find("element-lift-ink").is_some());
        assert_eq!(b.undos(), 0);
        let (x, y) = b.window(0, [PARA[0] + 60.0, PARA[1] + 20.0]);
        b.rt.pointer_up(x, y);
        b.frame();
        // Until the page is drawn anew it stays drawn where it was put.
        assert_eq!(b.rt.find("element-linger-ink").is_some(), !crate::tiles::page_current(&b.rt.state, 0));
        b.settle();
        let now = b.words(0)[0].rect;
        assert!(near(now, shifted(was, [60.0, 20.0])), "{was:?} went to {now:?}");
        assert_eq!((b.undos(), picked_kind(&b.rt.state)), (1, Some(Kind::Text)), "one edit, and still picked");

        // The arrows: one edit for a run of them, made when they rest or before anything else.
        (0..3).for_each(|_| b.press(Key::Right));
        b.key(Key::Down, Mods { shift: true, ..Mods::default() });
        assert_eq!(b.undos(), 1);
        (0..40).for_each(|_| b.frame());
        assert_eq!(b.undos(), 2);
        assert!(near(b.words(0)[0].rect, shifted(was, [63.0, 30.0])));

        // A click in what's picked types there; Esc goes back to picked, and again to nothing.
        b.click(0, [PARA[0] + 63.0, PARA[1] + 30.0]);
        assert!(b.rt.state.edit.te.open.is_some());
        b.press(Key::Escape);
        assert!(b.rt.state.edit.te.open.is_none());
        assert_eq!(picked_kind(&b.rt.state), Some(Kind::Text));
        b.press(Key::Enter);
        assert!(b.rt.state.edit.te.open.is_some(), "Return goes inside");
        b.press(Key::Escape);
        b.press(Key::Escape);
        assert_eq!(picked_kind(&b.rt.state), None);

        b.click(0, [PARA[0] + 63.0, PARA[1] + 30.0]);
        b.press(Key::Backspace);
        assert!(!b.words(0).iter().any(|r| r.text.contains("first line")), "it's gone");
        assert!(b.words(0).iter().any(|r| r.text.contains("of its own")), "and nothing else is");
        b.rt.update(|s, _| crate::edit::undo(s));
        assert!(b.words(0).iter().any(|r| r.text.contains("first line")));
    }

    #[test]
    fn a_paragraph_is_set_anew_at_the_width_it_is_dragged_to() {
        let mut b = Bench::new("width");
        b.click(0, PARA);
        let r = picked_text(&b.rt.state).unwrap().1.rect;
        let y = (r[1] + r[3]) / 2.0;
        b.hold(0, [r[2] + 1.0, y], [r[2] - 80.0, y]);
        assert!(b.rt.find("element-lift-ink").is_some());
        let (x, py) = b.window(0, [r[2] - 80.0, y]);
        b.rt.pointer_up(x, py);
        b.settle();
        let now = picked_text(&b.rt.state).unwrap().1.clone();
        assert_eq!(b.undos(), 1);
        assert!(now.lines.len() > 3 && now.rect[2] <= r[2] - 78.0, "{now:?}");
    }

    #[test]
    fn a_picture_resizes_by_its_corners_and_sides_and_a_cancelled_drag_leaves_it() {
        let mut b = Bench::new("picture");
        let mid = [(PICTURE[0] + PICTURE[2]) / 2.0, (PICTURE[1] + PICTURE[3]) / 2.0];
        b.click(0, mid);
        assert_eq!(picked_kind(&b.rt.state), Some(Kind::Image));
        assert!((0..8).all(|n| b.rt.find(&format!("sign-handle-{n}")).is_some()));

        b.hold(0, mid, [mid[0] + 90.0, mid[1]]);
        b.press(Key::Escape);
        b.settle();
        assert_eq!(b.undos(), 0, "Esc in a drag puts it back");
        let (x, y) = b.window(0, mid);
        b.rt.pointer_up(x, y);
        b.settle();
        assert!(near(b.images()[0], PICTURE));

        // A corner keeps its shape.
        b.click(0, mid);
        b.drag(0, [PICTURE[2], PICTURE[3]], [PICTURE[2] + 40.0, PICTURE[3] + 20.0]);
        b.settle();
        assert!(near(b.images()[0], [72.0, 232.0, 312.0, 352.0]), "{:?}", b.images());
        // Its right side goes alone.
        b.drag(0, [312.0, 292.0], [352.0, 330.0]);
        b.settle();
        assert!(near(b.images()[0], [72.0, 232.0, 352.0, 352.0]), "{:?}", b.images());
        b.press(Key::Up);
        b.press(Key::Delete);
        assert_eq!(b.images().len(), 1, "removed, what the arrow did made an edit before it");
        assert_eq!(b.undos(), 4);
    }

    /// A picture under 12 points stays its size as its corner is taken hold of (it jumped to 12).
    #[test]
    fn a_small_picture_does_not_jump_as_it_is_resized() {
        let r = [400.0, 226.0, 406.0, 232.0];
        let page = [0.0, 0.0, 612.0, 792.0];
        let near = |a: [f64; 4]| a.iter().zip(r).all(|(a, b)| (a - b).abs() < 1.5);
        assert!(near(super::super::sign::resized(r, 3, [1.0, 1.0], page, false)));
        assert!(near(dragged(r, Some(3), [406.0, 232.0], [407.0, 233.0], page)));
        // With Shift its sides go each their own way, and never past the page.
        assert_eq!(super::super::sign::resized(r, 3, [900.0, 10.0], page, true), [400.0, 226.0, 612.0, 242.0]);
    }

    #[test]
    fn a_table_is_typed_in_and_its_rows_and_columns_changed() {
        let mut b = Bench::new("table");
        assert!(!table_pill_visible(&b.rt.state) && b.rt.find("table-pill").is_none(), "nothing shows till a cell is picked");
        // The empty cell.
        b.click(0, [222.0, 437.0]);
        let (t, row, col) = b.table();
        assert_eq!((t.rows, t.cols, row, col), (3, 3, 1, 1));
        assert!(b.rt.find("table-pill").is_some() && b.rt.find("table-cell-frame").is_some());

        b.press(Key::Enter);
        assert!(b.rt.find("table-cell-edit").is_some());
        for c in "Red".chars() {
            b.press(Key::Text(c.to_string()));
        }
        // Tab keeps it and types on in the next, its text selected.
        b.press(Key::Tab);
        let (t, row, col) = b.table();
        assert_eq!((row, col, b.undos()), (1, 2, 1));
        assert_eq!(table_edit::cell(&t, 1, 1).unwrap().text, "Red");
        assert!(typing(&b.rt.state));
        b.press(Key::Text("9".into()));
        b.press(Key::Escape);
        assert!(!typing(&b.rt.state) && cell_picked(&b.rt.state), "Esc drops what was typed");
        assert_eq!(b.undos(), 1);
        b.key(Key::Tab, Mods { shift: true, ..Mods::default() });
        assert_eq!((b.table().1, b.table().2), (1, 1));
        b.press(Key::Up);
        assert_eq!((b.table().1, b.table().2), (0, 1));
        b.press(Key::Down);

        // ⌫ empties the cell; the row stays.
        b.press(Key::Backspace);
        let (t, ..) = b.table();
        assert_eq!((t.rows, table_edit::cell(&t, 1, 1).unwrap().text.as_str()), (3, ""));

        b.pill("table-add-row-below");
        let (t, row, _) = b.table();
        assert_eq!((t.rows, row), (4, 2), "the new row's cell is picked");
        // An empty row still counts once the page is read again.
        b.press(Key::Escape);
        b.click(0, [222.0, (t.geom.ys[2] + t.geom.ys[3]) / 2.0]);
        assert_eq!((b.table().0.rows, b.table().1), (4, 2));
        for _ in 0..3 {
            b.pill("table-delete-row");
        }
        assert_eq!(b.table().0.rows, 1);
        assert!(b.rt.find("table-delete-row").is_none(), "the last row can't be deleted, so it isn't offered");
        assert!(b.rt.find("table-delete-column").is_some());
        b.pill("table-add-column-right");
        assert_eq!(b.table().0.cols, 4);
        // Undone, what was known of the table since is forgotten.
        let n = b.undos();
        b.rt.update(|s, _| (0..n).for_each(|_| crate::edit::undo(s)));
        b.settle();
        b.click(0, [222.0, 437.0]);
        assert_eq!((b.table().0.rows, b.table().0.cols), (3, 3));
    }

    #[test]
    fn a_scan_is_picked_by_a_click_and_its_unseen_words_are_not() {
        let mut b = Bench::new("scan");
        b.rt.state.go_to_page(1, None);
        b.settle();
        // On the words recognition laid over it: they aren't the page's to edit.
        b.click(1, [130.0, 88.0]);
        assert_eq!(picked_kind(&b.rt.state), Some(Kind::Image));
        assert!(b.rt.state.edit.te.open.is_none() && on_scan(&b.rt.state));
        b.press(Key::Escape);
        // A drag across it moves nothing till it's picked.
        b.drag(1, [200.0, 200.0], [260.0, 260.0]);
        assert_eq!(b.undos(), 0);
    }

    #[test]
    fn an_edit_that_fails_says_so_under_what_it_was_about() {
        let mut b = Bench::new("fails");
        b.click(0, PARA);
        b.rt.update(|s, _| {
            let why = String::from("why");
            s.edit.error = Some(why);
            fail(s, 0, [72.0, 80.0, 300.0, 120.0], t::edit_couldnt_move_text);
        });
        b.frame();
        assert!(b.rt.find("element-error").is_some());
        assert!(b.rt.state.edit.error.is_none(), "the sidebar doesn't say it too");
        assert!(current_error(&b.rt.state).is_some_and(|e| e.contains("why")));
        b.click(0, PARA);
        assert!(current_error(&b.rt.state).is_none(), "the next press clears it");
    }

    /// A table cut to one row is no table to a fresh look: it's remembered, where it is. A row
    /// taken out above it leaves it there (it was looked for a row higher: it couldn't be picked,
    /// and a table that isn't there could).
    #[test]
    fn a_row_deleted_above_leaves_the_table_below_where_it_is() {
        let mut content = String::new();
        for top in [700, 560] {
            for y in [0, 30, 60, 90] {
                content += &format!("72 {0} m 372 {0} l S\n", top - y);
            }
            for x in [72, 172, 272, 372] {
                content += &format!("{x} {} m {x} {top} l S\n", top - 90);
            }
            for (i, w) in ["a", "b", "c", "d", "e", "f", "g", "h", "i"].iter().enumerate() {
                content += &format!("BT /F1 11 Tf {} {} Td ({w}{top}) Tj ET\n", 78 + 100 * (i % 3), top - 19 - 30 * (i / 3));
            }
        }
        let mut b = Bench::of("below", pdf(&content, ""));
        b.click(0, [222.0, 277.0]);
        b.pill("table-delete-row");
        b.pill("table-delete-row");
        assert_eq!(b.table().0.rows, 1);
        let at = b.table().0.geom.rect;
        b.click(0, [222.0, 137.0]);
        b.pill("table-delete-row");
        assert_eq!(b.table().0.rows, 2);
        b.press(Key::Escape);
        b.click(0, [222.0, at[1] - 15.0]);
        assert_eq!(picked_kind(&b.rt.state), None, "nothing is above it");
        b.click(0, [222.0, (at[1] + at[3]) / 2.0]);
        let t = b.table().0;
        assert!(t.rows == 1 && near(t.geom.rect, at), "{at:?} is now {:?}", t.geom.rect);
    }

    /// Text a cell can't be set in isn't lost when its tab goes behind: it's there, with why, when
    /// the tab is shown again, and closing goes to it.
    #[test]
    fn a_cell_that_cannot_be_kept_waits_for_its_tab() {
        let mut b = Bench::new("behind");
        let other = b.dir.join("other.pdf");
        std::fs::write(&other, fixture()).unwrap();
        b.rt.update(|s, _| {
            s.open_path(other);
            s.activate(0);
        });
        b.settle();
        b.click(0, [222.0, 437.0]);
        b.press(Key::Enter);
        // More lines than fit on the page: refused on every OS regardless of installed fonts.
        let tall = "x\n".repeat(80);
        b.rt.update(|s, _| s.edit.el.cells.text.text = tall.clone());
        b.rt.update(|s, _| markup::set_tool(s, Tool::Select));
        assert!(typing(&b.rt.state) && active(&b.rt.state), "the tool stays with what can't be kept");
        b.rt.update(|s, _| s.activate(1));
        b.settle();
        assert!(b.rt.state.edit.error.is_none() && !typing(&b.rt.state));
        b.rt.update(|s, _| assert!(crate::edit::commit_typing(s), "what's done in this tab goes ahead"));
        assert!(crate::edit::ask_before_closing(&mut b.rt.state, 0), "closing it shows it");
        b.settle();
        assert_eq!(b.rt.state.active, 0);
        assert!(typing(&b.rt.state) && b.rt.find("table-cell-edit").is_some());
        assert!(b.rt.find("element-error").is_some() && current_error(&b.rt.state).is_some());
        assert_eq!(b.rt.state.edit.el.cells.text.text, tall);
        b.press(Key::Escape);
        assert!(!crate::edit::ask_before_closing(&mut b.rt.state, 0), "given up, it holds nothing back");
    }

    #[test]
    fn what_the_pointer_is_over_follows_the_pages_under_it() {
        let mut b = Bench::new("follow");
        let (x, y) = b.window(0, [172.0, 240.0]);
        b.rt.pointer_move(x, y);
        b.frame();
        assert!(b.rt.find("element-hover").is_some());
        // The picture scrolls away under a still pointer.
        b.rt.wheel_event(rune::WheelEvent::new(0.0, -240.0).at(x, y));
        (0..40).for_each(|_| b.frame());
        assert!(b.rt.state.tab().unwrap().view.scroll[1] > 100.0);
        let page = reader_core::Point::new(x - b.rt.state.canvas_at[0], y - b.rt.state.canvas_at[1]);
        let v = &b.rt.state.tab().unwrap().view;
        let at = v.layout.to_page(reader_core::Point::new(page.x + v.scroll[0], page.y + v.scroll[1])).1;
        let over = b.rt.state.edit.el.over.map(|o| o.2);
        assert!(!matches!(over, Some(Over::Pickable(r)) if !inside(&r, [at.x as f64, at.y as f64], 1.0)), "{over:?} isn't under {at:?}");
    }
}
