//! Page layouts: pages per row, 1 (a column), 2 (a spread) or 4, 8 and 16 (a grid), with the
//! spread's Cover Page Alone and Right to Left. Auto (the default) lets the zoom choose the
//! count; the reader can lock one (1, 2, 4, 8 or 16) instead. Moving between them is a zoom: ⌘−
//! and pinching in past fit page step down through them, ⌘+ and pinching out come back. The
//! layout math is `Layout::arranged`; the move between two is `Tab::rearrange`.

use reader_i18n::t;
use crate::app::App;
use crate::layout::Arrange;
use crate::tab::{Fit, Place};
use rune::time::Instant;
use rune::{El, Icon, Tx, col, el, row, text};
use rune_kit::{Checkbox, ControlSize, IconButton, IconButtonVariant, Kit, Placement, Popover, SegmentedControl};

/// One page, two side by side, four small ones: the toolbar button's icon follows the count.
pub static SINGLE: Icon = Icon { name: "page-single", view: 16.0, body: r#"<rect x="4.5" y="2.5" width="7" height="11" rx="1" fill="none" stroke="currentColor"/>"# };
pub static TWO: Icon = Icon { name: "page-two", view: 16.0, body: r#"<rect x="1.5" y="3.5" width="6" height="9" rx="1" fill="none" stroke="currentColor"/><rect x="8.5" y="3.5" width="6" height="9" rx="1" fill="none" stroke="currentColor"/>"# };
pub static GRID: Icon = Icon {
    name: "page-grid",
    view: 16.0,
    body: r#"<rect x="2.5" y="1.5" width="4.5" height="6" rx="0.75" fill="none" stroke="currentColor"/><rect x="9" y="1.5" width="4.5" height="6" rx="0.75" fill="none" stroke="currentColor"/><rect x="2.5" y="8.5" width="4.5" height="6" rx="0.75" fill="none" stroke="currentColor"/><rect x="9" y="8.5" width="4.5" height="6" rx="0.75" fill="none" stroke="currentColor"/>"#,
};
/// Page by page: one page, with the next under it.
pub static PAGED: Icon = Icon { name: "page-paged", view: 16.0, body: r#"<rect x="3.5" y="1.5" width="9" height="10" rx="1" fill="none" stroke="currentColor"/><path d="M3.5 14.5H12.5" fill="none" stroke="currentColor"/>"# };
/// Page 1 on its own on the right, as a book's cover.
pub static COVER: Icon = Icon { name: "page-cover", view: 16.0, body: r#"<rect x="8.5" y="3.5" width="6" height="9" rx="1" fill="none" stroke="currentColor"/><path d="M1.5 3.5H7.5M1.5 12.5H7.5" fill="none" stroke="currentColor" stroke-dasharray="1.5 1.5"/>"# };
/// Two pages read from the right.
pub static R2L: Icon = Icon { name: "page-r2l", view: 16.0, body: r#"<rect x="1.5" y="6.5" width="6" height="8" rx="1" fill="none" stroke="currentColor"/><rect x="8.5" y="6.5" width="6" height="8" rx="1" fill="none" stroke="currentColor"/><path d="M12.5 3H3.5M5.5 1L3.5 3L5.5 5" fill="none" stroke="currentColor" stroke-linejoin="round"/>"# };

/// Page by page, as a slideshow: one page fitted in the view, the rest hidden, and a scroll turns
/// to the next or the one before it instead of moving the pages.
#[derive(Clone, Copy, Debug, Default)]
pub struct Paged {
    /// The page shown, while it's in view (the scroll can't reach the last page's top when it's
    /// shorter than the view); otherwise the view's current page is.
    page: Option<usize>,
    /// A trackpad's scroll so far towards a turn (infinite once it turned), and when it came.
    wheel: f32,
    wheel_at: Option<Instant>,
}

pub fn paged(s: &App) -> bool {
    s.tab().is_some_and(|t| t.paged.is_some())
}

/// The page page by page shows, if it's on.
pub fn paged_page(tab: &crate::tab::Tab, viewport: [f32; 2]) -> Option<usize> {
    let p = tab.paged?;
    let v = &tab.view;
    Some(p.page.filter(|&i| v.layout.range(v.scroll[1], v.scroll[1] + viewport[1]).contains(&i)).unwrap_or_else(|| v.current_page(viewport)))
}

/// The toolbar's button: page by page on (one page per row, locked, fitted) or off (as it was).
pub fn toggle_paged(s: &mut App) {
    let viewport = s.viewport;
    let Some(tab) = s.tab_mut().filter(|t| !t.view.layout.is_empty()) else { return };
    let page = tab.view.current_page(viewport);
    if tab.paged.take().is_some() {
        s.mark_dirty();
        return;
    }
    tab.paged = Some(Paged::default());
    (tab.view.zoomed_from, tab.view.per_row_locked) = (None, true);
    show(s, page);
}

/// Page by page: the next page or the one before it.
pub fn turn(s: &mut App, next: bool) {
    let Some(tab) = s.tab() else { return };
    let (Some(now), n) = (paged_page(tab, s.viewport), tab.view.layout.len()) else { return };
    show(s, if next { (now + 1).min(n.saturating_sub(1)) } else { now.saturating_sub(1) });
}

/// `page` alone, fitted: pages of other sizes (a cover, a fold-out) each fill the view.
fn show(s: &mut App, page: usize) {
    to(s, 1, 0.0, Fit::Page, None, Some(page), None);
    if let Some(t) = s.tab_mut() {
        // A turn is a cut, as a slide's: no pages gliding to the new fit.
        t.view.flips.clear();
        // Nor a wheel's glide or a touchpad's coast from before the button carrying on under it.
        t.view.stop_scroll_motion();
        if let Some(p) = &mut t.paged {
            p.page = Some(page);
        }
    }
}

/// Page by page, a scroll (`d`, content points, down positive) turns the page: a mouse wheel's
/// notch one page, a trackpad's swipe one once it has gone 40 points, then no more until it
/// rests for 250 ms (its momentum would run through several). False when it's off.
pub fn paged_wheel(s: &mut App, precise: bool, d: f32) -> bool {
    let Some(p) = s.tab_mut().and_then(|t| t.paged.as_mut()) else { return false };
    let now = Instant::now();
    if p.wheel_at.is_none_or(|at| now.saturating_duration_since(at).as_millis() > 250) {
        p.wheel = 0.0;
    }
    p.wheel += d;
    p.wheel_at = Some(now);
    if d == 0.0 || (precise && !(p.wheel.is_finite() && p.wheel.abs() >= 40.0)) {
        return true;
    }
    p.wheel = f32::INFINITY;
    turn(s, d > 0.0);
    true
}

/// The active tab's pages per row (1 without a document).
pub fn per_row(s: &App) -> u8 {
    s.tab().map_or(1, |t| t.view.layout.arrange.per_row)
}

pub fn grid(s: &App) -> bool {
    s.tab().is_some_and(|t| t.view.layout.arrange.grid())
}

/// Whether the page grid is what the reader currently sees (false while Reading mode covers it).
pub fn grid_shown(s: &App) -> bool {
    grid(s) && !crate::reading::active(s)
}

/// Auto: pages per row follow the zoom (the default), rather than a count the reader locked.
pub fn auto(s: &App) -> bool {
    s.tab().is_none_or(|t| !t.view.per_row_locked)
}

/// The count `n` comes nearest to, from `n` at `scale` of its size: in halvings and doublings,
/// as Photos' grid.
fn nearest(n: u8, scale: f32) -> u8 {
    (n as f32 / scale.max(1e-3)).log2().round().clamp(0.0, 4.0).exp2() as u8
}

/// The menu, keys and toolbar: `n` per row, locked from now on, keeping the current page where
/// it is on screen. One per row comes back to the zoom the grid left (or fits the width), two
/// fits the spread. Locking the count already shown moves nothing.
pub fn set(s: &mut App, n: u8) {
    let Some(tab) = s.tab_mut() else { return };
    tab.paged = None;
    if tab.view.layout.is_empty() || (tab.view.layout.arrange.per_row == n && tab.view.per_row_locked) {
        return;
    }
    tab.view.zoomed_from = None;
    if tab.view.layout.arrange.per_row == n {
        // The count in view, locked: no jump and no flicker.
        tab.view.per_row_locked = true;
        s.mark_dirty();
    } else {
        let (zoom, fit) = match (n, tab.view.back) {
            (1, Some((b, z, f, _))) if b.per_row == 1 => (z, f),
            (1, _) => (0.0, Fit::Width),
            _ => (0.0, Fit::Page),
        };
        to(s, n, zoom, fit, None, None, Some(true));
    }
    // Split and synced: the other pane too.
    crate::split::also(s, |s| set(s, n));
}

/// Auto again: a locked count starts following the zoom, keeping what's in view when it was
/// zoomed in past fit page (the count the pinch would land on) rather than snapping back to it.
pub fn set_auto(s: &mut App) {
    let viewport = s.viewport;
    let Some(tab) = s.tab_mut() else { return };
    tab.paged = None;
    if tab.view.layout.is_empty() || !tab.view.per_row_locked {
        return;
    }
    let (n, z) = (tab.view.layout.arrange.per_row, tab.view.zoom());
    let target = if n <= 2 {
        tab.view
            .fit_zoom_in(tab.view.layout.arrange, Fit::Page, viewport)
            .filter(|&fit| z < fit * 0.85)
            .map(|fit| nearest(n, z / fit))
            .filter(|&t| t > n)
    } else {
        None
    };
    tab.view.zoomed_from = None;
    if let Some(target) = target {
        to(s, target, 0.0, Fit::Page, None, None, Some(false));
    } else {
        // The count stays; only the lock lifts, so nothing moves.
        tab.view.per_row_locked = false;
        s.mark_dirty();
    }
    crate::split::also(s, set_auto);
}

/// The Page grid command and toolbar button: into a 4-up grid, or back to the layout, zoom, fit,
/// lock and scroll position from before the grid.
pub fn toggle_grid(s: &mut App) {
    if s.tab().is_none_or(|t| t.view.layout.is_empty()) {
        return;
    }
    // From Reading mode (shortcut, menu or palette), leave it and show the grid at the reading
    // position instead of toggling an underlying grid closed.
    if crate::reading::active(s) {
        crate::reading::leave(s);
        set(s, per_row(s).max(4));
        return;
    }
    if grid(s) {
        return_from_grid(s);
    } else {
        set(s, 4);
    }
}

/// Out of the grid back to the view state saved on entry (or a fitted single column when none was
/// saved, such as a restored grid). A synced split exits the other pane too without flipping a
/// non-grid pane into the grid.
fn return_from_grid(s: &mut App) {
    let (viewport, scale) = (s.viewport, s.scale);
    let Some(tab) = s.tab_mut() else { return };
    if !tab.view.layout.arrange.grid() || tab.view.layout.is_empty() {
        return;
    }
    let (b, zoom, fit, locked) = tab
        .view
        .back
        .take()
        .filter(|(b, ..)| !b.grid())
        .unwrap_or((Arrange::default(), 0.0, Fit::Width, false));
    let saved_scroll = tab.view.back_scroll.take();
    tab.view.zoomed_from = None;
    let a = tab.arrangement(b.per_row);
    if let Some((scroll, vp)) = saved_scroll
        && a == b
        && vp == viewport
        && zoom > 0.0
    {
        tab.view.per_row_locked = locked;
        tab.view.rearrange(a, zoom, [viewport[0] * 0.5, viewport[1] * 0.5], None, Some(scroll), false, viewport, scale);
        tab.view.fit = fit;
        crate::tiles::sync(s);
        s.mark_dirty();
        if let Some(w) = &s.waker {
            w();
        }
    } else {
        to(s, b.per_row, zoom, fit, None, None, Some(locked));
    }
    crate::split::also(s, return_from_grid);
}

/// Out of the grid (a set zoom or a fit): one page per row, keeping Auto untouched.
/// A grid the reader locked comes back to the lock the layout before it had.
pub fn leave_grid(s: &mut App) {
    let Some(tab) = s.tab_mut() else { return };
    if !tab.view.layout.arrange.grid() || tab.view.layout.is_empty() {
        return;
    }
    let (zoom, fit, back_locked) = match tab.view.back {
        Some((b, z, f, locked)) if b.per_row == 1 => (z, f, locked),
        _ => (0.0, Fit::Width, false),
    };
    let next_locked = if tab.view.per_row_locked { Some(back_locked) } else { None };
    tab.view.zoomed_from = None;
    to(s, 1, zoom, fit, None, None, next_locked);
    crate::split::also(s, leave_grid);
}

/// `n` per row at `zoom` (or, for a fit, the zoom it gives), keeping the content point at
/// `anchor` (view points; the current page's when unset) where it is, or showing `page` from
/// its top.
fn to(s: &mut App, n: u8, zoom: f32, fit: Fit, anchor: Option<[f32; 2]>, page: Option<usize>, lock: Option<bool>) {
    let (viewport, scale) = (s.viewport, s.scale);
    let text_scale = crate::app::sanitize_text_scale(s.text_scale);
    let Some(tab) = s.tab_mut() else { return };
    if tab.view.layout.is_empty() {
        return;
    }
    let from = tab.view.layout.arrange;
    let a = tab.arrangement(n);
    let current = tab.view.current_page(viewport);
    let anchor = anchor.unwrap_or_else(|| {
        // The view's middle, or the nearest point of the current page to it.
        let r = tab.view.layout.page_rect(current);
        let (x0, y0) = (r.x0 - tab.view.scroll[0], r.y0 - tab.view.scroll[1]);
        [(viewport[0] * 0.5).clamp(x0, x0 + r.width()), (viewport[1] * 0.5).clamp(y0, y0 + r.height())]
    });
    if a.grid() && !from.grid() {
        tab.view.back = Some((from, tab.view.layout.zoom, tab.view.fit, tab.view.per_row_locked));
        tab.view.back_scroll = Some((tab.view.scroll, viewport));
    } else if !a.grid() && from.grid() {
        tab.view.back_scroll = None;
    }
    if let Some(locked) = lock {
        tab.view.per_row_locked = locked;
    }
    let zoom = crate::tab::fit_zoom_of_scaled(&tab.view.layout.sizes, page.unwrap_or(current), a, fit, viewport, text_scale).unwrap_or(zoom);
    // A fit, or a page opened from the grid, shows whole across, whatever wider page there is.
    let centre = !a.grid() && (fit != Fit::None || page.is_some());
    tab.view.rearrange(a, zoom, anchor, page, None, centre, viewport, scale);
    tab.view.fit = if a.grid() { Fit::None } else { fit };
    if a.grid() && tab.view.current.is_none() {
        tab.view.current = Some(page.unwrap_or(current));
    }
    crate::tiles::sync(s);
    s.mark_dirty();
    if let Some(w) = &s.waker {
        w();
    }
}

/// Cover Page Alone and Right to Left: the reader's choice from now on, over the file's.
pub fn toggle_cover(s: &mut App) {
    toggle(s, |t| &mut t.view.cover, |a| a.cover);
}

pub fn toggle_r2l(s: &mut App) {
    toggle(s, |t| &mut t.view.r2l, |a| a.r2l);
}

fn toggle(s: &mut App, choice: fn(&mut crate::tab::Tab) -> &mut Option<bool>, now: fn(Arrange) -> bool) {
    let Some(tab) = s.tab_mut() else { return };
    let n = tab.view.layout.arrange.per_row;
    // As it stands now, the file's say included, before the reader turns it over.
    let on = now(tab.arrangement(n.max(2)));
    *choice(tab) = Some(!on);
    if n > 1 {
        let (zoom, fit) = (tab.view.layout.zoom, tab.view.fit);
        to(s, n, zoom, fit, None, None, None);
    } else {
        s.mark_dirty();
    }
    crate::split::also(s, |s| toggle(s, choice, now));
}

/// ⌘− and ⌘+ through the layouts; false where they zoom as before (a column above fit page, a
/// spread zoomed in past its fit).
pub fn zoom_step(s: &mut App, up: bool) -> bool {
    let viewport = s.viewport;
    let Some(tab) = s.tab() else { return false };
    let (n, z) = (tab.view.layout.arrange.per_row, tab.view.zoom());
    // A locked grid keeps its count and its zoom; a locked column or spread zooms as one.
    if tab.view.per_row_locked {
        return n >= 4;
    }
    let fits = |a: Arrange| tab.view.fit_zoom_in(a, Fit::Page, viewport).unwrap_or(z);
    let single = fits(Arrange::default());
    match n {
        1 if !up && z <= single * 1.01 => to(s, 2, 0.0, Fit::Page, None, None, None),
        1 => return false,
        2 if z > fits(Arrange { per_row: 2, ..Arrange::default() }) * 1.01 => return false,
        2 if up => {
            back_or_to(s, 1, None);
            // A portrait page's height can limit both fits, so the column's fit page is no
            // bigger than the spread's: dropping the second page alone would leave the zoom
            // where it was. Let the free step above zoom the column now in view.
            if s.tab().is_some_and(|t| t.view.zoom() <= z * 1.01) {
                return false;
            }
        }
        2 => to(s, 4, 0.0, Fit::Page, None, None, None),
        16 if !up => {}
        _ if up => back_or_to(s, n / 2, None),
        _ => to(s, n * 2, 0.0, Fit::Page, None, None, None),
    }
    true
}

/// The smallest zoom ⌘− takes the column or spread to before the next layout: its fit page.
/// None when the reader locked the count (so ⌘− zooms freely below fit page and stops at the
/// bottom of the ladder).
pub fn floor(s: &App) -> Option<f32> {
    s.tab().filter(|t| !t.view.per_row_locked).and_then(|t| t.view.fit_zoom_in(t.view.layout.arrange, Fit::Page, s.viewport))
}

/// A pinch ended about `anchor`: past fit page it lands on the nearest count (in halvings and
/// doublings, as Photos' grid), and a pinch in the grid or a fitted spread springs back to its
/// count when it isn't far enough. False where it zooms as before.
pub fn land_pinch(s: &mut App, anchor: [f32; 2]) -> bool {
    let viewport = s.viewport;
    let Some(tab) = s.tab() else { return false };
    let (n, f) = (tab.view.layout.arrange.per_row, tab.view.pinch);
    // A locked grid springs back to its count; a locked column or spread zooms freely.
    if tab.view.per_row_locked {
        if n >= 4 {
            to(s, n, 0.0, Fit::Page, Some(anchor), None, None);
            return true;
        }
        return false;
    }
    let z = tab.view.zoom() * f;
    let fits = |a: Arrange| tab.view.fit_zoom_in(a, Fit::Page, viewport).unwrap_or(z);
    let spread = fits(Arrange { per_row: 2, ..Arrange::default() });
    let target = match n {
        1 => {
            let single = fits(Arrange::default());
            if z >= single * 0.85 {
                return false;
            }
            nearest(1, z / single)
        }
        2 if tab.view.zoom() > spread * 1.01 && z >= spread * 0.85 => return false,
        2 => nearest(2, z / spread),
        _ => nearest(n, f),
    };
    if f > 1.0 {
        back_or_to(s, target, Some(anchor));
    } else {
        to(s, target, 0.0, Fit::Page, Some(anchor), None, None);
    }
    true
}

/// A zoom step in or out, from `before`: a zoom out keeps where the first of its run began
/// (while each step starts where the last left the view), and so does a zoom in still short of
/// that layout; anything else forgets it.
pub fn zoomed(s: &mut App, before: Place, out: bool) {
    let Some(tab) = s.tab_mut() else { return };
    // A locked count has no step between layouts to come back to.
    if tab.view.per_row_locked {
        tab.view.zoomed_from = None;
        return;
    }
    let now = tab.view.place();
    let from = tab.view.zoomed_from.filter(|(_, left)| *left == before).map(|(from, _)| from);
    tab.view.zoomed_from = match from {
        Some(from) if out || now.arrange.per_row > from.arrange.per_row => Some((from, now)),
        _ if out => Some((before, now)),
        _ => None,
    };
}

/// Zooming in to `n` per row: back where the zoom out began when that's `n` and nothing moved
/// the view since, else as `to` lays it out.
fn back_or_to(s: &mut App, n: u8, anchor: Option<[f32; 2]>) {
    let (viewport, scale) = (s.viewport, s.scale);
    let Some(tab) = s.tab_mut() else { return };
    let now = tab.view.place();
    let Some((from, _)) = tab.view.zoomed_from.filter(|(from, left)| from.arrange.per_row == n && *left == now) else {
        return to(s, n, 0.0, Fit::Page, anchor, None, None);
    };
    if !from.arrange.grid() {
        tab.view.back_scroll = None;
    }
    tab.view.rearrange(from.arrange, from.zoom, [viewport[0] * 0.5, viewport[1] * 0.5], None, Some(from.scroll), false, viewport, scale);
    (tab.view.fit, tab.view.current) = (from.fit, from.current);
    crate::tiles::sync(s);
    s.mark_dirty();
    if let Some(w) = &s.waker {
        w();
    }
}

/// A double click or Return on a grid page: the layout before the grid, at that page (a jump,
/// so Back comes back to the grid).
pub fn open(s: &mut App, page: usize) {
    crate::nav::jump(s, |s| open_now(s, page));
}

fn open_now(s: &mut App, page: usize) {
    let Some(tab) = s.tab_mut() else { return };
    if page >= tab.view.layout.len() {
        return;
    }
    let (b, zoom, fit, locked) = tab.view.back.take().unwrap_or((Arrange::default(), 0.0, Fit::Width, false));
    let r = tab.view.layout.page_rect(page);
    let anchor = [r.x0 - tab.view.scroll[0] + r.width() * 0.5, r.y0 - tab.view.scroll[1] + r.height() * 0.5];
    tab.view.zoomed_from = None;
    to(s, b.per_row, zoom, fit, Some(anchor), Some(page), Some(locked));
}

/// The grid's arrows: the current page a cell across (`dx`, mirrored right to left) or a row
/// down (`dy`).
pub fn step(s: &mut App, dx: isize, dy: isize) {
    let viewport = s.viewport;
    let Some(tab) = s.tab() else { return };
    let a = tab.view.layout.arrange;
    if !a.grid() {
        return;
    }
    let (c, len) = (tab.view.current_page(viewport), tab.view.layout.len());
    if len == 0 {
        return;
    }
    let by = if a.r2l { -dx } else { dx } + dy * a.per_row as isize;
    let to = (c as isize + by).clamp(0, len as isize - 1) as usize;
    s.go_to_page(to, None);
}

/// The grid's Return: the current page opened.
pub fn open_current(s: &mut App) {
    let viewport = s.viewport;
    if let Some(c) = s.tab().filter(|t| t.view.layout.arrange.grid()).map(|t| t.view.current_page(viewport)) {
        open(s, c);
    }
}

/// The toolbar's Page Layout button, left of the zoom; its popover's content goes in the
/// window's layer (`layers`).
fn popover(s: &App, k: &Kit) -> Popover {
    let icon = match per_row(s) {
        1 => &SINGLE,
        2 => &TWO,
        _ => &GRID,
    };
    let trigger = IconButton::new(icon)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .help(t::page_layout())
        .expanded(s.layout_open)
        .on_press(|s: &mut App| s.layout_open = !s.layout_open)
        .build(k)
        .key("page-layout")
        .preserve_focus_on_press(true);
    Popover::new("page-layouts").label(t::page_layout()).trigger(trigger).open(s.layout_open).placement(Placement::BottomEnd).gutter(crate::own_menu::GUTTER).on_close(|s: &mut App| s.layout_open = false)
}

pub fn button(s: &App, k: &Kit) -> El {
    popover(s, k).build(k, &mut Vec::new())
}

/// Page by page's button, beside Page Layout.
pub fn paged_button(s: &App, k: &Kit) -> El {
    IconButton::new(&PAGED)
        .variant(IconButtonVariant::GhostMuted)
        .control_size(ControlSize::Large)
        .help(t::page_by_page())
        .pressed(paged(s))
        .on_press(toggle_paged)
        .build(k)
        .key("page-by-page")
        .preserve_focus_on_press(true)
}

pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let Some(tab) = s.tab().filter(|t| t.doc.is_some()) else { return };
    if !s.layout_open {
        return;
    }
    let a = tab.view.layout.arrange;
    // Auto stays picked whatever count the zoom shows; a locked count picks its own.
    let at = if auto(s) { 0 } else { 1 + Arrange::COUNTS.iter().position(|c| *c == a.per_row).unwrap_or(0) };
    // The options as they stand: the layout's, or outside it the reader's choice (the file's
    // say is read only once a layout needs it).
    let h = tab.hints.unwrap_or((false, false));
    let (cover, r2l) = if a.per_row > 1 { (a.cover, a.r2l) } else { (tab.view.cover.unwrap_or(h.0), tab.view.r2l.unwrap_or(h.1)) };
    // Both work in a spread and in the grid; one page per row has no pairs and no row to read.
    let single = a.per_row == 1;
    let labels = [t::pages_per_row_auto(), "1", "2", "4", "8", "16"];
    // As wide as the words need, from 220 points (German's "Automatisch" beside five counts).
    let w = (0..=12).map(|n| 220.0 + 16.0 * n as f32).find(|&w| SegmentedControl::new(&labels, None).width(Some(w)).labels_fit(k)).unwrap_or(412.0);
    let pick = SegmentedControl::new(&labels, Some(at)).width(Some(w)).label(t::pages_per_row()).on_pick(|s: &mut App, i, _tx: &mut Tx| match i {
        0 => set_auto(s),
        _ => set(s, Arrange::COUNTS[i - 1]),
    });
    let body = col()
        .gap(8.0)
        .child(text(t::pages_per_row()).font(k.ty.small).color(k.c.text_muted))
        .child(pick.build(k))
        // A little more room above the options; none under the counts when there are none.
        .children((!single).then(|| el().h(2.0)))
        .children((!single).then(|| Checkbox::new(cover).label(t::cover_page_alone()).on_toggle(toggle_cover).build(k).key("layout-cover")))
        .children((!single).then(|| Checkbox::new(r2l).label(t::right_to_left()).on_toggle(toggle_r2l).build(k).key("layout-r2l")))
        // A press no control takes (a heading) stays in the popover: the scrim
        // under it would close it. Still a group, not a button.
        .on_press(|_: &mut App| {})
        .role("group");
    let _ = popover(s, k).padding(12.0).child(row().child(body)).build(k, layer);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::{Arrange, Layout};
    use crate::tab::Fit;
    use reader_core::Size;

    const VP: [f32; 2] = [960.0, 760.0];

    /// An app with one tab laid out `per_row` across, its count locked.
    fn locked(per_row: u8) -> App {
        let mut app = crate::app::init_headless();
        (app.viewport, app.canvas, app.scale) = (VP, VP, 1.0);
        let sizes = std::sync::Arc::new(vec![Size::new(600.0, 800.0); 8]);
        let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("test.pdf"));
        tab.hints = Some((false, false));
        tab.view.per_row_locked = true;
        tab.view.fit = Fit::Page;
        tab.view.layout = Layout::arranged(sizes, 1.0, VP, 1.0, Arrange { per_row, ..Arrange::default() });
        (tab.view.placed, tab.view.viewport) = (true, VP);
        (app.tabs, app.active) = (vec![tab], 0);
        app
    }

    /// ⌘− from a locked 1 or 2 goes under fit page to the bottom of the ladder (0.25) and stays
    /// there: the count stays locked and the zoom never jumps back up to fit page. Auto takes
    /// over again when asked.
    #[test]
    fn a_locked_count_zooms_out_past_the_ladder_and_never_jumps_back_up() {
        for n in [1u8, 2] {
            let mut app = locked(n);
            app.fit(Fit::Page);
            let mut last = app.tab().unwrap().view.zoom();
            assert!(last > 0.5, "{n} per row fits at {last}");
            for _ in 0..12 {
                app.zoom_step(false);
                let view = &app.tab().unwrap().view;
                assert!(view.zoom() <= last, "{n} per row zoomed up from {last} to {}", view.zoom());
                assert!(view.zoom() >= 0.24, "{n} per row went under the bottom: {}", view.zoom());
                assert!((view.layout.arrange.per_row, view.per_row_locked) == (n, true), "{n} per row became {} locked {}", view.layout.arrange.per_row, view.per_row_locked);
                last = view.zoom();
            }
            assert!(last <= 0.26, "{n} per row stopped at {last}");
        }
        // Auto again: the lock lifts without moving, and the next ⌘− steps down a layout (1 → 2).
        let mut app = locked(1);
        app.fit(Fit::Page);
        let fit = app.tab().unwrap().view.zoom();
        set_auto(&mut app);
        assert!(auto(&app) && app.tab().unwrap().view.zoom() == fit, "Auto moved the view");
        app.zoom_step(false);
        assert_eq!(app.tab().unwrap().view.layout.arrange.per_row, 2);
    }

    /// ⌘+ from a fitted spread still zooms when the column's fit page is the spread's own: the
    /// page's height, not its width, fills the view at either count, so dropping the second page
    /// alone would leave the zoom where it was.
    #[test]
    fn zooming_in_from_a_fitted_spread_zooms_the_column() {
        let mut app = locked(2);
        (app.viewport, app.canvas) = ([1164.0, 760.0], [1164.0, 760.0]);
        app.tabs[0].view.viewport = app.viewport;
        app.tabs[0].view.per_row_locked = false;
        app.fit(Fit::Page);
        let before = app.tab().unwrap().view.zoom();
        app.zoom_step(true);
        let view = &app.tab().unwrap().view;
        assert_eq!(view.layout.arrange.per_row, 1, "the spread became {} per row", view.layout.arrange.per_row);
        assert!(view.zoom() > before, "the column zoomed from {before} to {}", view.zoom());
    }

    fn snapshot(app: &App) -> (Arrange, f32, Fit, bool, [f32; 2]) {
        let v = &app.tab().unwrap().view;
        (v.layout.arrange, v.layout.zoom, v.fit, v.per_row_locked, v.scroll)
    }

    /// #830: toggling Page grid off returns to the exact layout (Single, TwoUp, Cover), lock
    /// (Auto or locked), zoom, fit and scroll position saved on entry.
    #[test]
    fn toggle_grid_restores_previous_single_two_up_and_cover_view() {
        // Single (Auto, Fit::Width, scrolled down).
        let mut app = locked(1);
        app.tabs[0].view.per_row_locked = false;
        app.fit(Fit::Width);
        app.tabs[0].view.pan([0.0, 640.0], false, VP, 1.0);
        let before = snapshot(&app);
        assert_eq!((before.0.per_row, before.2, before.3), (1, Fit::Width, false));
        assert!(before.4[1] > 0.0);
        toggle_grid(&mut app);
        assert!(grid(&app) && per_row(&app) == 4 && app.tab().unwrap().view.per_row_locked);
        app.tabs[0].view.pan([0.0, 120.0], false, VP, 1.0);
        toggle_grid(&mut app);
        assert_eq!(snapshot(&app), before);
        assert_eq!(app.tab().unwrap().view.current, None);

        // Single (locked, custom zoom, scrolled both horizontally and vertically).
        let mut app = locked(1);
        app.set_zoom(2.0, None);
        app.tabs[0].view.pan([80.0, 1450.0], false, VP, 1.0);
        let before = snapshot(&app);
        assert_eq!((before.0.per_row, before.2, before.3), (1, Fit::None, true));
        assert!(before.4[0] > 0.0 && before.4[1] > 0.0);
        toggle_grid(&mut app);
        assert!(grid(&app));
        toggle_grid(&mut app);
        assert_eq!(snapshot(&app), before);

        // TwoUp (cover off) -> 4-up -> 8-up -> toggle off -> exact TwoUp.
        let mut app = locked(2);
        app.fit(Fit::Page);
        app.tabs[0].view.pan([0.0, 520.0], false, VP, 1.0);
        let before = snapshot(&app);
        assert_eq!(before.0, Arrange { per_row: 2, cover: false, r2l: false });
        assert!(before.4[1] > 0.0);
        toggle_grid(&mut app);
        assert_eq!(per_row(&app), 4);
        set(&mut app, 8);
        assert_eq!(per_row(&app), 8);
        toggle_grid(&mut app);
        assert_eq!(snapshot(&app), before);

        // Cover (TwoUp with cover page alone) -> grid -> toggle off -> exact Cover.
        let mut app = locked(2);
        toggle_cover(&mut app);
        app.fit(Fit::Page);
        app.tabs[0].view.pan([0.0, 480.0], false, VP, 1.0);
        let before = snapshot(&app);
        assert_eq!(before.0, Arrange { per_row: 2, cover: true, r2l: false });
        assert!(before.4[1] > 0.0);
        toggle_grid(&mut app);
        assert!(grid(&app));
        toggle_grid(&mut app);
        assert_eq!(snapshot(&app), before);

        // Viewport resize while in grid still restores Cover and refits instead of reusing stale scroll.
        toggle_grid(&mut app);
        app.viewport = [1280.0, 900.0];
        app.tabs[0].view.viewport = app.viewport;
        toggle_grid(&mut app);
        let after = snapshot(&app);
        assert_eq!((after.0, after.2, after.3), (Arrange { per_row: 2, cover: true, r2l: false }, Fit::Page, true));
        assert!((after.1 - before.1).abs() > 1e-3, "expected refit to the resized viewport");

        // A grid with no saved previous view falls back to a fitted single column in Auto.
        let mut app = locked(4);
        assert!(app.tab().unwrap().view.back.is_none());
        toggle_grid(&mut app);
        let after = snapshot(&app);
        assert_eq!((after.0, after.2, after.3), (Arrange::default(), Fit::Width, false));
    }

    /// #830: in split view each pane remembers its own previous layout and scroll position with
    /// no cross-pane clobbering, and a synced exit never flips a non-grid pane into the grid.
    #[test]
    fn toggle_grid_keeps_split_panes_independent() {
        let mut app = locked(1);
        app.sync_two = false;
        let mut second = crate::tab::Tab::new(2, std::path::PathBuf::from("other.pdf"));
        second.hints = Some((false, false));
        second.view.layout = app.tabs[0].view.layout.clone();
        (second.view.placed, second.view.viewport) = (true, VP);
        app.tabs.push(second);
        crate::split::open_with(&mut app, 2);
        crate::split::arrange(&mut app);
        assert!(!crate::split::synced(&app));

        // Pane 0: Single, Auto, custom zoom and scroll.
        crate::split::focus(&mut app, 0);
        let vp0 = app.viewport;
        app.tab_mut().unwrap().view.per_row_locked = false;
        app.set_zoom(1.5, None);
        app.tab_mut().unwrap().view.pan([0.0, 420.0], false, vp0, 1.0);
        let pane0_before = snapshot(&app);

        // Pane 1: TwoUp with Cover, locked, Fit::Page and its own scroll.
        crate::split::focus(&mut app, 1);
        let vp1 = app.viewport;
        set(&mut app, 2);
        toggle_cover(&mut app);
        app.fit(Fit::Page);
        app.tab_mut().unwrap().view.pan([0.0, 310.0], false, vp1, 1.0);
        let pane1_before = snapshot(&app);
        assert_eq!(pane1_before.0, Arrange { per_row: 2, cover: true, r2l: false });

        // Enter grid on pane 0 only.
        crate::split::focus(&mut app, 0);
        toggle_grid(&mut app);
        assert!(grid(&app));
        assert_eq!(crate::split::other_view(&app).unwrap().1.layout.arrange, pane1_before.0);

        // Enter grid on pane 1 too, then toggle pane 1 off while pane 0 stays in grid.
        crate::split::focus(&mut app, 1);
        assert!(!grid(&app));
        toggle_grid(&mut app);
        assert!(grid(&app));
        toggle_grid(&mut app);
        assert_eq!(snapshot(&app), pane1_before);
        assert!(crate::split::other_view(&app).unwrap().1.layout.arrange.grid());

        // Toggle pane 0 off: restores pane 0's Single state without touching pane 1.
        crate::split::focus(&mut app, 0);
        assert!(grid(&app));
        toggle_grid(&mut app);
        assert_eq!(snapshot(&app), pane0_before);
        assert_eq!(crate::split::other_view(&app).unwrap().1.layout.arrange, pane1_before.0);

        // Synced split with only pane 0 in grid: toggling pane 0 off leaves pane 1 out of grid.
        toggle_grid(&mut app);
        assert!(grid(&app));
        crate::split::toggle_sync(&mut app);
        assert!(crate::split::synced(&app));
        toggle_grid(&mut app);
        assert_eq!(app.tab().unwrap().view.layout.arrange, pane0_before.0);
        assert_eq!(crate::split::other_view(&app).unwrap().1.layout.arrange, pane1_before.0);
    }
}
