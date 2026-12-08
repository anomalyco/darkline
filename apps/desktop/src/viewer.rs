//! The page view: pages laid out in a continuous scroll, drawn from previews and sharp tiles,
//! with selection and search highlights, and the scroll, pinch and selection gestures.

use reader_i18n::t;
use crate::app::App;
use crate::tab::{Tab, View};
use crate::tiles::Shown;
use reader_core::{Document, Granularity, Point, Rect, Selection, TextPos, TileKey, TileKind};
use rune::{Color, Cursor, Drag, El, GesturePhase, MagnifyEvent, Phase, PointerButton, PointerEvent, Spring, WheelEvent, el};
use rune::time::Instant;
use rune_kit::Kit;
use std::sync::OnceLock;
use std::time::Duration;

/// The ground the pages sit on: a light grey under white paper in light, the frame's own dark
/// around it in dark.
fn canvas(k: &Kit, dark: bool) -> Color {
    if dark { k.c.bg_base } else { k.c.layer_02 }
}

/// Highlights paint on the paper, which is white in both appearances, so they take the theme's
/// light colours whatever the mode: hits in amber, the current hit in ember, the selection in
/// the accent (`selection`).
struct Ink {
    hit: Color,
    current: Color,
    /// A page the engine couldn't draw says so.
    failed: Color,
}

fn ink() -> &'static Ink {
    static INK: OnceLock<Ink> = OnceLock::new();
    INK.get_or_init(|| Ink {
        hit: rune_theme_opencode::scale("amber", false, 9).alpha(0.40),
        current: rune_theme_opencode::ember(false, 9).alpha(0.45),
        failed: crate::chrome::kit(false).c.text_muted,
    })
}

/// The selection on paper: the light accent at 28%, read each time (the theme colour's, when it
/// drives meaning, can change).
fn selection() -> Color {
    crate::chrome::kit(false).c.bg_accent.alpha(0.28)
}

fn place(e: El, r: Rect) -> El {
    e.absolute(r.x0, r.y0).size(r.width(), r.height())
}

/// One bitmap placed on its page at the current zoom.
fn bitmap(key: &TileKey, s: &Shown, zoom: f32) -> El {
    let k = zoom / key.scale();
    let name = match key.kind {
        TileKind::Tile { col, row } => format!("t{}-{col}-{row}", key.scale_q),
        TileKind::Preview => "preview".into(),
    };
    show(el().key(name).absolute(s.x as f32 * k, s.y as f32 * k).size(s.w as f32 * k, s.h as f32 * k), s)
}

fn show(e: El, s: &Shown) -> El {
    match &s.px {
        Some(px) => e.pixels(px),
        None => e.fill(s.solid),
    }
}

/// Page `i` of `tab` as view `v` shows it; `focused`: the pane that takes markup and crop.
fn page(app: &App, tab: &Tab, v: &View, i: usize, k: &Kit, focused: bool) -> El {
    let l = &v.layout;
    let r = l.page_rect(i);
    let z = l.zoom;
    let grid = l.arrange.grid();
    let mut e = k.elevate(el().key(format!("page-{i}")).absolute(r.x0, r.y0 - v.origin_y).size(r.width(), r.height()).fill(Color::WHITE), &k.elevation.raised);
    // Moving to a new layout: from where it was drawn, on the render thread.
    if let Some(f) = v.flip(i) {
        e = e.origin(0.0, 0.0).live_offset(f.offset.smooth(f.spring)).live_scale(f.scale.smooth(f.spring)).live_opacity(f.opacity.smooth(f.spring));
    }
    let Some(doc) = &tab.doc else { return e };
    let id = doc.id();
    // This layout's preview, or while the page moves to it the one it had (stretched).
    let pk = crate::tiles::preview_key(l, id, i);
    let moving = v.flip(i).is_some();
    let preview = app.tiles.get(&pk).or_else(|| if moving { app.tiles.iter().find(|(k, _)| k.doc == id && k.page as usize == i && k.kind == TileKind::Preview).map(|(_, s)| s) } else { None });
    if let Some(s) = preview {
        e = e.child(show(el().absolute(0.0, 0.0).size(r.width(), r.height()), s));
    } else if app.renderer.failed(&pk) {
        e = e.child(el().key("failed").absolute(0.0, 0.0).size(r.width(), r.height()).center().child(rune::text(t::page_failed()).font(k.ty.ui).color(ink().failed)));
    }
    // A page leaving the view goes on its preview: no tiles or GPU scene for its way off.
    if v.flip(i).is_some_and(|f| f.leaving) {
        return e;
    }
    // Older-zoom tiles first, current ones over them (the grid has none).
    let current_q = TileKey::quantize(z * app.scale);
    let mut tiles: Vec<(&TileKey, &Shown)> =
        if grid { Vec::new() } else { app.tiles.iter().filter(|(k, _)| k.doc == id && k.page as usize == i && matches!(k.kind, TileKind::Tile { .. })).collect() };
    tiles.sort_by_key(|(k, _)| (k.scale_q == current_q, match k.kind {
        TileKind::Tile { col, row } => (row, col),
        TileKind::Preview => (0, 0),
    }));
    for (k, s) in tiles {
        e = e.child(bitmap(k, s, z));
    }
    // The GPU draws the page here once its scene is ready (over the preview); not in the grid.
    if !grid
        && let Some(g) = &app.gpu
        && g.has(id, i)
    {
        e = e.child(crate::gpu::effect(id, i).key("gpu").absolute(0.0, 0.0).size(r.width(), r.height()));
    }
    // Search hits, then the selection.
    for (n, h) in tab.search.hits_on(i).iter().enumerate() {
        let color = if tab.search.current == Some((i, n)) { ink().current } else { ink().hit };
        for r in &h.rects {
            e = e.child(place(el(), scale_rect(r, z).inflate(1.0, 1.0)).fill(color).radius(2.0));
        }
    }
    if let Some(sel) = &v.selection
        && let Some(tp) = doc.text_page(i).ok()
        && let Some(range) = sel.page_range(i, tp.chars.len())
    {
        for r in tp.range_rects(range) {
            e = e.child(place(el(), scale_rect(&r, z)).fill(selection()));
        }
    }
    if grid {
        e = grid_marks(tab, v, i, r, k, e);
    }
    // Comparing: what changed (compare.rs).
    e = crate::compare::marks(app, tab, i, z, (r.width(), r.height()), k, e);
    // A pointed-at comment's words; its marker is drawn over the page (`notes::layer`).
    if !grid {
        e = crate::edit::notes::outlines(app, doc, i, z, k, e);
    }
    if !focused {
        return e;
    }
    let e = crate::edit::markup::overlay(app, i, z, k, e);
    let e = crate::edit::crop::overlay(app, i, z, k, e);
    if grid { e } else { handles(app, v, doc, i, z, e) }
}

/// A finger's text selection: a handle at each end of it to drag, and while one is dragged,
/// how it was taken.
#[derive(Clone, Copy, Default)]
pub struct Handles {
    held: Option<Held>,
}

/// A handle under a finger: where its end of the selection was when it was taken (the middle
/// of its line's edge, in the layout), and where the finger was in the window and the pages'
/// scroll then. The end follows the finger from there, so it stays on the line over the knob.
#[derive(Clone, Copy)]
struct Held {
    end: [f32; 2],
    finger: [f32; 2],
    scroll: [f32; 2],
}

/// A handle's knob across, and the room round it a finger can land in.
const KNOB: f32 = 12.0;
const HANDLE_ROOM: f32 = 44.0;

/// The selection's lines on page `i`, in view points from the page's corner.
fn selected_lines(sel: &Selection, doc: &Document, i: usize, z: f32) -> Vec<Rect> {
    let Ok(tp) = doc.text_page(i) else { return Vec::new() };
    let Some(range) = sel.page_range(i, tp.chars.len()) else { return Vec::new() };
    tp.range_rects(range).iter().filter(|r| r.width() > 0.5).map(|r| scale_rect(r, z)).collect()
}

/// A finger's selection on page `i`: its handles, where it starts and where it ends, and what
/// its menu opens beside (`own_menu::At::Beside`): its lines on the page it ends on, down to
/// under the knobs. A mouse's selection has none of it.
fn handles(app: &App, v: &View, doc: &Document, i: usize, z: f32, mut e: El) -> El {
    let Some(sel) = v.selection.filter(|sel| app.handles.is_some() && !sel.is_empty()) else { return e };
    let lines = selected_lines(&sel, doc, i, z);
    let (Some(first), Some(last)) = (lines.first(), lines.last()) else { return e };
    let (a, b) = sel.range();
    if i == b.page {
        let all = lines.iter().fold(Rect::EMPTY, |all, r| Rect::new(all.x0.min(r.x0), all.y0.min(r.y0), all.x1.max(r.x1), all.y1.max(r.y1)));
        e = e.child(el().key(crate::own_menu::BESIDE).absolute(all.x0, all.y0).size(all.width(), all.height() + KNOB + 4.0).a11y_hidden());
        e = e.child(handle(true, last.x1, last.y0, last.y1));
    }
    if i == a.page {
        e = e.child(handle(false, first.x0, first.y0, first.y1));
    }
    e
}

/// A handle at `x`, the edge of a line from `top` to `bottom`: a stem along the edge and a
/// knob under it, in the selection's colour. A finger drags it from where it lands.
fn handle(end: bool, x: f32, top: f32, bottom: f32) -> El {
    let ink = crate::chrome::kit(false).c.bg_accent;
    let (left, up) = (x - HANDLE_ROOM / 2.0, bottom + KNOB / 2.0 - HANDLE_ROOM / 2.0);
    el().key(if end { "select-end" } else { "select-start" })
        .absolute(left, up)
        .size(HANDLE_ROOM, HANDLE_ROOM)
        .a11y_hidden()
        .child(el().absolute(x - 1.0 - left, top - up).size(2.0, bottom - top).fill(ink))
        .child(el().absolute(x - KNOB / 2.0 - left, bottom - up).size(KNOB, KNOB).radius(KNOB / 2.0).fill(ink))
        .on_drag(move |s: &mut App, d: &mut Drag, _: &mut rune::Tx| drag_handle(s, d, end))
        .touch_drags_at_once()
}

/// `sel` as a handle holds it: its end (`end`, else its start) free to move by characters,
/// the other staying where it is.
fn held_by(sel: &Selection, end: bool) -> Selection {
    let (a, b) = sel.range();
    let (kept, moved) = if end { (a, b) } else { (b, a) };
    Selection { anchor_start: kept, anchor_end: kept, focus: moved, granularity: Granularity::Char }
}

/// The held end goes to `to`, short of the end that stays: a handle never empties its selection.
fn move_end(sel: &mut Selection, to: TextPos) {
    if to != sel.anchor_start {
        sel.focus = to;
    }
}

/// A handle dragged: its end of the selection follows the finger, over lines and pages, the
/// other end staying (past it, the two change places). The selection's menu is away while it
/// is dragged, and back when it's let go.
fn drag_handle(s: &mut App, d: &Drag, end: bool) {
    let finger = d.window_point();
    let Some(tab) = s.tab() else { return };
    let (Some(doc), Some(sel)) = (tab.doc.clone(), tab.view.selection) else { return };
    let (l, scroll) = (&tab.view.layout, tab.view.scroll);
    match d.phase {
        Phase::Down => {
            let held = held_by(&sel, end);
            let page = held.focus.page;
            if page >= l.len() {
                return;
            }
            let lines = selected_lines(&sel, &doc, page, l.zoom);
            let Some(r) = (if end { lines.last() } else { lines.first() }) else { return };
            let at = l.page_rect(page);
            let at = [at.x0 + if end { r.x1 } else { r.x0 }, at.y0 + (r.y0 + r.y1) / 2.0];
            s.handles = Some(Handles { held: Some(Held { end: at, finger, scroll }) });
            if let Some(tab) = s.tab_mut() {
                tab.view.selection = Some(held);
            }
            crate::own_menu::close_beside(s);
        }
        Phase::Move => {
            let Some(h) = s.handles.and_then(|h| h.held) else { return };
            let (p, pt) = l.to_page(Point::new(h.end[0] + finger[0] - h.finger[0] + scroll[0] - h.scroll[0], h.end[1] + finger[1] - h.finger[1] + scroll[1] - h.scroll[1]));
            let Ok(tp) = doc.text_page(p) else { return };
            let to = TextPos::new(p, tp.caret_at(pt));
            if let Some(sel) = s.tab_mut().and_then(|t| t.view.selection.as_mut()) {
                move_end(sel, to);
            }
        }
        Phase::Up => {
            s.handles = Some(Handles::default());
            crate::chrome::selection_menu_beside(s);
        }
    }
}

/// A grid page's number under it, and its ring: the page holding the current search hit in the
/// accent, the current page in the focus colour (the thumbnails' look).
fn grid_marks(tab: &Tab, v: &View, i: usize, r: Rect, k: &Kit, e: El) -> El {
    let c = &k.c;
    let current = v.vis.current == i;
    let hit = tab.search.current.is_some_and(|(p, _)| p == i);
    let label = rune::row().absolute(-6.0, r.height() + 3.0).w(r.width() + 12.0).justify_center().child(
        rune::text((i + 1).to_string()).font(k.ty.small.features(crate::chrome::TNUM)).color(if current { c.text_base } else { c.text_muted }),
    );
    let mut e = e.child(label);
    if hit || current {
        e = e.child(el().absolute(-4.0, -4.0).size(r.width() + 8.0, r.height() + 8.0).radius(4.0).border(2.0, if hit { c.bg_accent } else { c.border_focus }));
    }
    e
}

/// Pages selected in the grid (shared with the thumbnails), behind them.
fn grid_selection(tab: &Tab, v: &View, i: usize, k: &Kit) -> Option<El> {
    if !tab.edit.selected.contains(&i) {
        return None;
    }
    let r = v.layout.page_rect(i);
    Some(el().key(format!("sel-{i}")).absolute(r.x0 - 8.0, r.y0 - v.origin_y - 8.0).size(r.width() + 16.0, r.height() + crate::layout::LABEL + 12.0).radius(6.0).fill(k.c.pressed))
}

fn scale_rect(r: &Rect, z: f32) -> Rect {
    Rect::new(r.x0 * z, r.y0 * z, r.x1 * z, r.y1 * z)
}

/// Where a view point lands: page and page-space point.
fn hit(tab: &Tab, x: f32, y: f32) -> (usize, Point) {
    tab.view.layout.to_page(Point::new(tab.view.scroll[0] + x, tab.view.scroll[1] + y))
}

fn on_drag(s: &mut App, d: &mut Drag, tx: &mut rune::Tx) {
    // A press on the pages puts away the menu beside a finger's selection (its tap lets the
    // selection go, below; its scroll keeps it), and a mouse's press takes the handles.
    if d.phase == Phase::Down {
        crate::own_menu::close_beside(s);
        if !d.touch() {
            s.handles = None;
        }
    }
    let mods = tx.mods();
    s.edit.sp.free = mods.shift;
    if crate::edit::crop::on_drag(s, d) || crate::edit::markup::on_drag(s, d, mods.alt) {
        return;
    }
    let Some(tab) = s.tab() else { return };
    let Some(doc) = tab.doc.clone() else { return };
    if tab.view.layout.len() == 0 || tab.view.pinch != 1.0 {
        return;
    }
    let (p, pt) = hit(tab, d.x, d.y);
    let grid = tab.view.layout.arrange.grid();
    // A press on the pages lets go of the pages selected in the sidebar (and their strip).
    if !grid
        && d.phase == Phase::Down
        && let Some(t) = s.tab_mut()
    {
        t.edit.selected.clear();
    }
    // In the grid a press picks the page, as in the thumbnails, and a double click opens it;
    // a drag still selects text.
    if grid && d.phase == Phase::Down {
        if d.clicks == 2 {
            crate::arrange::open(s, p);
            return;
        }
        crate::nav::jump(s, |s| crate::edit::pages::pick(s, p, mods));
    }
    // A finger scrolls the pages where a mouse's drag selects their text. With a text mark on
    // (Highlight, Underline, Strike-through) it marks what it is dragged over, as the mouse does.
    let scrolls = d.touch() && !s.edit.mk.tool.marks();
    if scrolls && finger(s, d, tx) {
        return;
    }
    let Ok(tp) = doc.text_page(p) else { return };
    let caret = tp.caret_at(pt);
    if s.trace {
        eprintln!("trace: drag {:?} clicks {} at {:.1},{:.1} -> page {p} ({:.1},{:.1}) caret {caret}", d.phase, d.clicks, d.x, d.y, pt.x, pt.y);
    }
    let Some(tab) = s.tab_mut() else { return };
    match d.phase {
        Phase::Down => {
            let g = match d.clicks {
                0 | 1 => Granularity::Char,
                2 => Granularity::Word,
                _ => Granularity::Line,
            };
            // A double or triple click takes the word or line of the character under it; a
            // single press starts an empty selection at the caret that a drag grows.
            let at = if g == Granularity::Char { Some(caret) } else { tp.char_near(pt) };
            tab.view.selection = at.map(|i| Selection::start(&tp, i, g));
        }
        Phase::Move => {
            if let Some(sel) = &mut tab.view.selection {
                sel.extend(&tp, caret);
            }
        }
        Phase::Up => {
            // A finger's tap, which began no selection of its own: what was selected lets go, as
            // on a mouse's press.
            if scrolls {
                tab.view.selection = None;
            }
            let click = tab.view.selection.is_none_or(|sel| sel.is_empty());
            if tab.view.selection.is_some_and(|sel| sel.is_empty()) {
                tab.view.selection = None;
            }
            // A click picks the annotation there (a highlight is pressed through to the text, so
            // dragging on it selects), else follows a link.
            if click && d.clicks <= 1 && (crate::edit::markup::click(s, p, [pt.x as f64, pt.y as f64]) || crate::nav::follow(s, d.x, d.y)) {
                return;
            }
            offer_primary(s, tx);
        }
    }
    crate::edit::markup::after_select(s, d.phase);
}

/// The text a drag, double or triple click selected goes on Linux's primary selection, for a
/// middle click in another app to paste, as Rune puts its own text there (Read mode, fields).
/// It's read only when something asks for it: a whole-book selection reads every page.
fn offer_primary(s: &App, tx: &mut rune::Tx) {
    let Some(tab) = s.tab() else { return };
    let (Some(doc), Some(sel)) = (tab.doc.clone(), tab.view.selection) else { return };
    if sel.is_empty() {
        return;
    }
    tx.offer_primary_selection(move |_: &App| doc.selection_text(&sel).unwrap_or_default());
}

/// The pages' speed falls to this share of itself every millisecond once a finger lets go of
/// them: UIScrollView's normal deceleration, so a flick carries about as far as people expect.
const COAST: f32 = 0.998;
/// Under this speed, in points a second, a coast is over.
const COAST_END: f32 = 30.0;
/// A finger that rested this long before it lifted put the pages down: no coast.
const REST: Duration = Duration::from_millis(100);

/// A finger scrolling the pages, and the coast it leaves them on: the pages follow it both ways
/// at once, and when it lifts while moving they go on at its speed and slow to a stop
/// (`app::settle` steps it). The browser can't scroll them for us (the page is one canvas), and
/// Rune's own touch scrolling is for its scroll views, which the pages aren't.
#[derive(Clone, Copy, Debug)]
pub struct Finger {
    /// Where it is, in the pane's points; None once it has lifted.
    at: Option<[f32; 2]>,
    /// When it last moved, or the coast last stepped.
    then: Instant,
    /// Its speed in points a second, smoothed over its moves; then the coast's.
    speed: [f32; 2],
    /// It has moved the pages: lifting it ends a scroll, not a tap.
    scrolled: bool,
}

impl Finger {
    pub fn down(at: [f32; 2], now: Instant) -> Self {
        Self { at: Some(at), then: now, speed: [0.0; 2], scrolled: false }
    }

    /// It moved to `to`: how far the pages scroll with it.
    pub fn moved(&mut self, to: [f32; 2], now: Instant) -> [f32; 2] {
        let Some(from) = self.at else { return [0.0; 2] };
        let by = [from[0] - to[0], from[1] - to[1]];
        let dt = now.saturating_duration_since(self.then).as_secs_f32();
        if dt > 0.0 {
            // Moves arrive unevenly: half this one's speed, half what it had.
            self.speed = [0.5 * (self.speed[0] + by[0] / dt), 0.5 * (self.speed[1] + by[1] / dt)];
        }
        (self.at, self.then, self.scrolled) = (Some(to), now, true);
        by
    }

    /// It lifted. True when the pages coast on.
    pub fn lifted(&mut self, now: Instant) -> bool {
        if !self.scrolled || now.saturating_duration_since(self.then) > REST {
            self.speed = [0.0; 2];
        }
        (self.at, self.then) = (None, now);
        self.coasting()
    }

    fn coasting(&self) -> bool {
        self.at.is_none() && self.speed[0].hypot(self.speed[1]) >= COAST_END
    }

    /// The coast's step to `now`: how far the pages scroll, or None when they are at rest (or
    /// the finger is still down).
    pub fn coast(&mut self, now: Instant) -> Option<[f32; 2]> {
        if !self.coasting() {
            return None;
        }
        // A frame that came late (a hidden tab) doesn't throw the pages.
        let dt = now.saturating_duration_since(self.then).as_secs_f32().min(0.1);
        self.then = now;
        let by = [self.speed[0] * dt, self.speed[1] * dt];
        let slower = COAST.powf(dt * 1000.0);
        self.speed = [self.speed[0] * slower, self.speed[1] * slower];
        Some(by)
    }
}

/// A finger on the pages (`Finger`). True when the phase was the scroll's; false for the lift of
/// a tap, which is a click and the caller's: it picks what is there or follows a link.
fn finger(s: &mut App, d: &Drag, tx: &mut rune::Tx) -> bool {
    let now = Instant::now();
    match d.phase {
        // Down, it stops pages that were coasting. It may be a tap yet.
        Phase::Down => s.finger = Some(Finger::down([d.x, d.y], now)),
        Phase::Move => {
            let Some(f) = &mut s.finger else { return true };
            let by = f.moved([d.x, d.y], now);
            if !s.pan(by[0], by[1]) {
                tx.live_only();
            }
        }
        Phase::Up => {
            let Some(mut f) = s.finger.take() else { return true };
            // Taken away (a long press, a second finger for a pinch): neither a tap nor a coast.
            if d.cancelled() {
                return true;
            }
            if !f.scrolled {
                return false;
            }
            if f.lifted(now) {
                s.finger = Some(f);
                tx.wake_after(Duration::from_millis(1));
            }
        }
    }
    true
}

/// A finger held on a word selects it (a long press, which Rune gives as a secondary press), so
/// the menu that opens there is its selection's: Copy, Highlight and the rest. The selection
/// has handles to drag (`handles`). False when there was no word under it.
fn hold_selects(s: &mut App, x: f32, y: f32) -> bool {
    let Some(tab) = s.tab_mut() else { return false };
    let Some(doc) = tab.doc.clone() else { return false };
    if tab.view.layout.len() == 0 || tab.view.layout.arrange.grid() {
        return false;
    }
    let (p, pt) = hit(tab, x, y);
    let Ok(tp) = doc.text_page(p) else { return false };
    let Some(i) = tp.char_near(pt) else { return false };
    tab.view.selection = Some(Selection::start(&tp, i, Granularity::Word));
    s.handles = Some(Handles::default());
    true
}

/// Hold Space and drag, or drag with the middle button: the pages follow the hand, as in
/// PDF editors and design tools. A markup drawing tool keeps Space-drag for drawing.
fn pan_drag(s: &mut App, d: &Drag, button: PointerButton, tx: &mut rune::Tx) -> bool {
    if d.phase == Phase::Down {
        let space = s.space.is_some() && crate::edit::markup::cursor(s).is_none() && !s.edit.cr.on;
        if button != PointerButton::Middle && !space {
            return false;
        }
        if let Some(used) = &mut s.space {
            *used = true;
        }
        s.panning = Some([d.x, d.y]);
        return true;
    }
    let Some(from) = s.panning else { return false };
    let moved = s.pan(from[0] - d.x, from[1] - d.y);
    if d.phase == Phase::Up {
        s.panning = None;
    } else {
        s.panning = Some([d.x, d.y]);
        if !moved {
            tx.live_only();
        }
    }
    true
}

/// The overlay scroll bars: thumbs only, dark with a light edge like the system's so they read
/// over any page, placed through live values (`Tab::place_bars`), so
/// scrolling moves them without a rebuild. Shown while scrolling or, under the system's
/// "always", whenever the content overflows.
fn scroll_bars(tab: &Tab, v: &View, k: &Kit) -> Option<El> {
    tab.doc.as_ref()?;
    let always = !rune::system_scroll_bars().is_overlay(rune::system_scroller_overlay());
    let thumb = |i: usize| {
        let e = el().key(if i == 0 { "bar-y" } else { "bar-x" }).absolute(0.0, 0.0).live_rect(&v.bars[i]).radius(3.0).fill(k.c.text_faint.alpha(0.8)).border(1.0, k.c.bg_base.alpha(0.5));
        // Approved exception to DESIGN.md's "nothing fades in": overlay scroll bars fade in and
        // out as the system's own do.
        if always { e } else { e.live_opacity(v.bars_shown.smooth(Spring::new(0.2, 0.0))) }
    };
    Some(el().key("bars").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).child(thumb(0)).child(thumb(1)))
}

/// The pages, with the find bar and the status pill floating over them; split, two panes
/// (split.rs).
pub fn viewer(app: &App, k: &Kit, dark: bool) -> El {
    if crate::split::shown(app) {
        return crate::split::view(app, k, dark);
    }
    pane(app, k, dark, None)
}

/// The focused pane (`side` in a split; `None`, the only one): its pages, with the find bar
/// and the status pill floating over them.
pub fn pane(app: &App, k: &Kit, dark: bool, side: Option<usize>) -> El {
    let mut over = Vec::new();
    let mut notes: Vec<String> = Vec::new();
    // Comparing, the new pane's change map is its scroll indicator.
    match app.tab().filter(|t| crate::compare::is_new(app, t.id)) {
        Some(t) => {
            over.extend(crate::compare::change_map(app, k, dark, &t.view));
            over.extend(crate::compare::change_card(app, k, &t.view));
        }
        None => over.extend(app.tab().and_then(|t| scroll_bars(t, &t.view, k))),
    }
    over.extend(crate::tools::grid_el(app, k));
    // Where the action happens: the pages selected in the sidebar get their strip; Drawing and
    // redaction their pill.
    over.extend(crate::edit::pages::strip(app, k));
    let drawing = crate::edit::markup::pill(app, k);
    // An agent's pill and the status pills stack over Drawing's or redaction's pill.
    let foot = if drawing.is_some() { 76.0 } else { 12.0 };
    over.extend(drawing);
    over.extend(crate::chrome::find_bar(app, k));
    over.extend(crate::edit::replace::toast(app, k));
    if let Some(tab) = app.tab()
        && let Some(doc) = &tab.doc
    {
        // While a page in view has its text recognised.
        let vis = tab.view.layout.range(tab.view.scroll[1], tab.view.scroll[1] + app.viewport[1]);
        // Until every page in view is recognised (or has nothing to recognise, or failed).
        use crate::ocr::State;
        let states: Vec<Option<State>> = vis.clone().map(|i| app.ocr.state(doc.id(), i)).collect();
        // A queued page counts only once it is known to need OCR (a scan): a text page waits in
        // the queue only to be told apart, and shows nothing.
        let will_run = |i: usize, s: &Option<State>| match s {
            Some(State::Running) => true,
            Some(State::Queued) => doc.ocr_regions_known(i).is_some_and(|r| !r.is_empty()),
            _ => false,
        };
        if vis.clone().zip(&states).any(|(i, s)| will_run(i, s)) {
            notes.push(if app.ocr.preparing() { t::ocr_preparing() } else { t::ocr_running() }.to_string());
        } else if states.contains(&Some(State::Failed)) {
            notes.push(t::ocr_failed().to_string());
        }
    }
    // Stacked, the link under the pointer on top.
    notes.extend(crate::print::pill(app));
    notes.extend(crate::edit::picture::pill(app));
    notes.extend(crate::edit::crop::pill(app));
    notes.extend(crate::edit::sign::hint(app));
    notes.extend(crate::edit::stamping::hint(app));
    notes.extend(crate::edit::text_edit::hint(app));
    notes.extend(crate::nav::pill(app));
    notes.extend(crate::compare::pill(app));
    notes.extend(crate::edit::forms::pill(app));
    notes.extend(crate::scan::pill(app));
    #[cfg(windows)]
    notes.extend(crate::ocr_models::pill());
    // An agent's pill is the lowest, an overlay of its own (it leaves fading: `agents::view::pill`).
    let agent = crate::agents::view::pill(app, k, foot);
    let foot = if agent.is_some() { foot + crate::agents::view::H + 6.0 } else { foot };
    // Under them, actions that failed, each in an error pill that stays until it's closed
    // (DESIGN.md: errors), then a scan's notice.
    let below: Vec<El> = [crate::print::notice(app, k), crate::edit::replace::error_pill(app, k), crate::repair::error_pill(app, k), crate::edit::crop::error_pill(app, k), crate::scan::notice(app, k)].into_iter().flatten().collect();
    over.extend(crate::chrome::pills(&notes, below, foot, k));
    // A notice about the document (repaired) under the top bar, as the phones' banner.
    over.extend(crate::repair::notice(app, k));
    over.extend(agent);
    if side.is_none() {
        over.extend(crate::split::drop_tint(app, k));
    }
    let shown = app.tab().map(|t| (t, &t.view));
    let key = side.map_or_else(|| "canvas".to_string(), |side| format!("pane-body-{side}"));
    // Reading mode: the column where the pages were (the page view stays up while the first
    // window is read, HOLD).
    let content = if app.tab().is_some_and(|t| t.reading.shows()) && side.is_none() { crate::reading::view::column(app, k, dark) } else { pages(app, k, dark, side, shown, true).dir(rune::Direction::Ltr) };
    rune::col().key(key).grow(1.0).w_full().min_h(0.0).child(content).children(over)
}

/// The other pane of a split, on `side`: its pages and scroll bars; a scroll or a pinch there
/// moves it without focusing it, a click focuses it.
pub fn other_pane(app: &App, k: &Kit, dark: bool, side: usize) -> El {
    let shown = crate::split::other_view(app);
    let bars: Vec<El> = match shown {
        Some((t, v)) if crate::compare::is_new(app, t.id) => crate::compare::change_map(app, k, dark, v).into_iter().chain(crate::compare::change_card(app, k, v)).collect(),
        _ => shown.and_then(|(t, v)| scroll_bars(t, v, k)).into_iter().collect(),
    };
    rune::col().key(format!("pane-body-{side}")).grow(1.0).w_full().min_h(0.0).child(pages(app, k, dark, Some(side), shown, false).dir(rune::Direction::Ltr)).children(bars)
}

/// The wheel over a pane: ⌘ zooms, else it scrolls.
fn wheel(s: &mut App, e: WheelEvent, tx: &mut rune::Tx) -> bool {
    s.finger = None;
    if e.mods.cmd {
                s.pinch(-e.dy / 200.0, [e.x, e.y]);
                tx.wake_after(std::time::Duration::from_millis(60));
                tx.live_only();
                return true;
            }
    // Shift turns a mouse wheel sideways (macOS has already made it dx itself); a tilt or
    // horizontal wheel and a trackpad bring dx. A trackpad's gestures go as `Tab::wheel`
    // has them; a mouse wheel stops at the ends.
    let (dx, dy) = if e.mods.shift && e.dx == 0.0 { (e.dy, 0.0) } else { (e.dx, e.dy) };
    let moved = if e.precise && !e.notch && !e.touch { s.wheel(&e, -dx, -dy) } else { s.pan(-dx, -dy) };
    if !moved {
        tx.live_only();
    }
    true
}

fn magnify(s: &mut App, e: MagnifyEvent, tx: &mut rune::Tx) -> bool {
    s.finger = None;
    s.pinch(e.delta, [e.x, e.y]);
    if e.phase == GesturePhase::Ended && !e.wheel {
        s.commit_pinch();
    } else {
        tx.wake_after(std::time::Duration::from_millis(60));
        tx.live_only();
    }
    true
}

/// A pane's pages: `shown` is its tab and view, `side` its place in a split (`None`: the only
/// pane), `focused` whether it's the focused one.
fn pages(app: &App, k: &Kit, dark: bool, side: Option<usize>, shown: Option<(&Tab, &View)>, focused: bool) -> El {
    let mut world = el().key("world").absolute(0.0, 0.0).origin(0.0, 0.0);
    let mut body = el()
        .key(side.map_or_else(|| "viewport".to_string(), |side| format!("viewport-{side}")))
        .grow(1.0)
        .w_full()
        .min_h(0.0)
        .clip_soft(0.0)
        .fill(if shown.is_some_and(|(t, _)| t.doc.is_some()) { canvas(k, dark) } else { k.c.bg_base });
    // The only pane sizes the views; a split's panes have theirs from the canvas (split.rs).
    if side.is_none() {
        body = body.on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut rune::Tx| {
            if (r[2] - s.viewport[0]).abs() > 0.5 || (r[3] - s.viewport[1]).abs() > 0.5 {
                if s.viewport[0] == 0.0 {
                    crate::launch::mark("app.viewport");
                    crate::app::mark(s, "viewport laid out");
                }
                s.viewport = [r[2], r[3]];
                s.canvas = s.viewport;
                s.relayout();
            } else {
                tx.live_only();
            }
            s.canvas_at = [r[0], r[1]];
        });
    }
    body = body
        .on_wheel(move |s: &mut App, e: WheelEvent, tx: &mut rune::Tx| {
            crate::split::alt(s, e.mods.alt);
            crate::split::route(s, side, |s| wheel(s, e, tx))
        })
        .on_magnify(move |s: &mut App, e: MagnifyEvent, tx: &mut rune::Tx| crate::split::route(s, side, |s| magnify(s, e, tx)))
        .pointer_buttons([PointerButton::Primary, PointerButton::Middle])
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut rune::Tx| {
            // A press in the other pane focuses it, and still acts there.
            if d.phase == Phase::Down {
                crate::split::pressed(s, side);
            }
            let button = tx.button();
            if !pan_drag(s, d, button, tx) && button == PointerButton::Primary {
                on_drag(s, d, tx);
            }
        })
        .on_secondary_press_local(move |s: &mut App, p: rune::PointerEvent, tx: &mut rune::Tx| {
            crate::split::pressed(s, side);
            // On a stamp placed here: its own menu.
            if crate::edit::stamping::context_menu(s, p.x, p.y, crate::own_menu::At::Point(p.window_x, p.window_y)) {
                return;
            }
            // On another annotation (a highlight, a shape, a text box): its menu, not the page's.
            if crate::edit::markup::context_menu(s, p.x, p.y, crate::own_menu::At::Point(p.window_x, p.window_y)) {
                return;
            }
            // A finger's word: its menu beside it, clear of the finger and the handles.
            if p.touch() && hold_selects(s, p.x, p.y) {
                return crate::chrome::selection_menu_beside(s);
            }
            crate::chrome::page_menu_at(s, p.window_x, p.window_y, tx)
        })
        .on_pointer_move_local(move |s: &mut App, p: PointerEvent, tx: &mut rune::Tx| crate::split::route(s, side, |s| crate::nav::hover(s, p, tx)));
    let Some((tab, v)) = shown else {
        return body.child(crate::chrome::empty(app, k));
    };
    if let Some(err) = &tab.error {
        // A locked file: its password dialog says so, over nothing.
        if crate::edit::document::needs_password(err) {
            return body;
        }
        return body.child(crate::chrome::failed(tab, err, k));
    }
    if tab.doc.is_none() {
        return body;
    }
    let cursor = match () {
        _ if !focused => if v.nav.over_link.is_some() && app.space.is_none() { Cursor::Pointer } else { Cursor::Text },
        _ if app.panning.is_some() => Cursor::Grabbing,
        _ if v.nav.over_link.is_some() && app.space.is_none() && crate::edit::crop::cursor(app).is_none() => Cursor::Pointer,
        _ => crate::edit::crop::cursor(app).or_else(|| crate::edit::markup::cursor(app)).unwrap_or(if app.space.is_some() { Cursor::Grab } else { Cursor::Text }),
    };
    body = body.cursor(cursor);
    let l = &v.layout;
    // The offset lands at once (`Live::snap`) but for a trackpad's pull past the ends, which
    // springs back on the render thread (`Tab::wheel`).
    world = world.size(l.width, (l.height - v.origin_y).max(1.0)).live_offset(v.offset.smooth(crate::tab::RETURN)).live_scale(&v.scale);
    let height = if focused { app.viewport[1] } else { v.viewport[1] };
    let vis = l.range(v.scroll[1] - 1.0, v.scroll[1] + height / v.pinch.min(1.0) + 1.0);
    if l.arrange.grid() {
        world = world.children(vis.clone().filter_map(|i| grid_selection(tab, v, i, k)));
    }
    // Pages coming into the view or leaving it pass under those that stay.
    let pages = v.with_flips(vis);
    let passing = |i: &usize| v.flip(*i).is_some_and(|f| f.passing);
    for i in pages.clone().filter(passing).chain(pages.filter(|i| !passing(i))) {
        world = world.child(page(app, tab, v, i, k, focused));
        // Notes, as markers of one size in every frame, whatever the zoom (the pages leave
        // them out): over the page, not in it, so its scale doesn't stretch them.
        if !l.arrange.grid()
            && !v.flip(i).is_some_and(|f| f.leaving)
            && let Some(doc) = &tab.doc
        {
            world = world.children(crate::edit::notes::layer(app, v, doc, i, k, focused));
        }
    }
    body = body.child(world);
    body
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A finger dragged up the screen at a steady 600 points a second, a move every 16 ms.
    fn flick(rest: Duration) -> (Finger, f32, Instant) {
        let start = Instant::now();
        let mut f = Finger::down([100.0, 500.0], start);
        let mut scrolled = 0.0;
        for i in 1..=10u32 {
            scrolled += f.moved([100.0, 500.0 - 9.6 * i as f32], start + Duration::from_millis(16 * u64::from(i)))[1];
        }
        let lift = start + Duration::from_millis(160) + rest;
        f.lifted(lift);
        (f, scrolled, lift)
    }

    /// The pages follow the finger point for point, and coast on the way it was going when it
    /// lifts, ever slower, to a stop.
    #[test]
    fn a_flick_scrolls_with_the_finger_and_coasts_to_a_stop() {
        let (mut f, scrolled, lift) = flick(Duration::ZERO);
        assert!((scrolled - 96.0).abs() < 0.01, "{scrolled}");
        let (mut coasted, mut last, mut steps) = (0.0, f32::MAX, 0);
        while let Some(by) = f.coast(lift + Duration::from_millis(16 * (steps + 1))) {
            assert_eq!(by[0], 0.0);
            assert!(by[1] > 0.0 && by[1] < last, "step {steps}: {by:?} after {last}");
            (coasted, last, steps) = (coasted + by[1], by[1], steps + 1);
            assert!(steps < 600, "the coast never ends");
        }
        // 600 points a second at UIScrollView's rate carries about 300 points, in under 2 s.
        assert!((200.0..400.0).contains(&coasted), "{coasted}");
        assert!(steps > 30 && steps < 125, "{steps}");
    }

    /// A handle moves its own end of the selection and leaves the other: dragged out it grows
    /// the selection, over lines and pages; dragged in it shrinks it, never to nothing; dragged
    /// past the other end, the two change places.
    #[test]
    fn a_handle_moves_its_end_of_the_selection() {
        let at = TextPos::new;
        // A long press's word: characters 10..14 of page 0, the word its anchor.
        let word = Selection { anchor_start: at(0, 10), anchor_end: at(0, 14), focus: at(0, 14), granularity: Granularity::Word };
        // The end handle, out: along the line, to a later line, on to the next page.
        let mut sel = held_by(&word, true);
        assert_eq!(sel.range(), word.range());
        for to in [at(0, 30), at(0, 200), at(1, 5)] {
            move_end(&mut sel, to);
            assert_eq!(sel.range(), (at(0, 10), to));
        }
        // Back in: it shrinks, by characters (inside the word it began as), and stops short of
        // the start.
        move_end(&mut sel, at(0, 12));
        assert_eq!(sel.range(), (at(0, 10), at(0, 12)));
        move_end(&mut sel, at(0, 10));
        assert_eq!(sel.range(), (at(0, 10), at(0, 12)));
        assert!(!sel.is_empty());
        // Past the start: the selection lies the other way, from there to the start.
        move_end(&mut sel, at(0, 3));
        assert_eq!(sel.range(), (at(0, 3), at(0, 10)));
        // The start handle moves the start, and the end stays.
        let mut sel = held_by(&word, false);
        assert_eq!(sel.range(), word.range());
        move_end(&mut sel, at(0, 2));
        assert_eq!(sel.range(), (at(0, 2), at(0, 14)));
        move_end(&mut sel, at(0, 14));
        assert_eq!(sel.range(), (at(0, 2), at(0, 14)));
        move_end(&mut sel, at(0, 13));
        assert_eq!(sel.range(), (at(0, 13), at(0, 14)));
    }

    /// A finger that stops before it lifts puts the pages down, and a tap moves nothing.
    #[test]
    fn a_rested_finger_and_a_tap_leave_no_coast() {
        let (mut f, _, lift) = flick(Duration::from_millis(250));
        assert_eq!(f.coast(lift + Duration::from_millis(16)), None);
        let now = Instant::now();
        let mut tap = Finger::down([10.0, 10.0], now);
        assert!(!tap.lifted(now + Duration::from_millis(80)));
        assert_eq!(tap.coast(now + Duration::from_millis(96)), None);
    }
}
