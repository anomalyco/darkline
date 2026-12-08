//! Page layouts: pages per row, 1 (a column), 2 (a spread) or 4, 8 and 16 (a grid), with the
//! spread's Cover Page Alone and Right to Left. Moving between them is a zoom: ⌘− and pinching in
//! past fit page step down through them, ⌘+ and pinching out come back. The
//! layout math is `Layout::arranged`; the move between two is `Tab::rearrange`.

use reader_i18n::t;
use crate::app::App;
use crate::layout::Arrange;
use crate::tab::{Fit, Place};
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
/// Page 1 on its own on the right, as a book's cover.
pub static COVER: Icon = Icon { name: "page-cover", view: 16.0, body: r#"<rect x="8.5" y="3.5" width="6" height="9" rx="1" fill="none" stroke="currentColor"/><path d="M1.5 3.5H7.5M1.5 12.5H7.5" fill="none" stroke="currentColor" stroke-dasharray="1.5 1.5"/>"# };
/// Two pages read from the right.
pub static R2L: Icon = Icon { name: "page-r2l", view: 16.0, body: r#"<rect x="1.5" y="6.5" width="6" height="8" rx="1" fill="none" stroke="currentColor"/><rect x="8.5" y="6.5" width="6" height="8" rx="1" fill="none" stroke="currentColor"/><path d="M12.5 3H3.5M5.5 1L3.5 3L5.5 5" fill="none" stroke="currentColor" stroke-linejoin="round"/>"# };

const LABELS: [&str; 5] = ["1", "2", "4", "8", "16"];

/// The active tab's pages per row (1 without a document).
pub fn per_row(s: &App) -> u8 {
    s.tab().map_or(1, |t| t.view.layout.arrange.per_row)
}

pub fn grid(s: &App) -> bool {
    s.tab().is_some_and(|t| t.view.layout.arrange.grid())
}

/// The menu, keys and toolbar: `n` per row, keeping the current page where it is on screen.
/// One per row comes back to the zoom the grid left (or fits the width), two fits the spread.
pub fn set(s: &mut App, n: u8) {
    let Some(tab) = s.tab_mut() else { return };
    if tab.view.layout.arrange.per_row == n || tab.view.layout.is_empty() {
        return;
    }
    let (zoom, fit) = match (n, tab.view.back) {
        (1, Some((b, z, f))) if b.per_row == 1 => (z, f),
        (1, _) => (0.0, Fit::Width),
        _ => (0.0, Fit::Page),
    };
    to(s, n, zoom, fit, None, None);
    // Split and synced: the other pane too.
    crate::split::also(s, |s| set(s, n));
}

/// `n` per row at `zoom` (or, for a fit, the zoom it gives), keeping the content point at
/// `anchor` (view points; the current page's when unset) where it is, or showing `page` from
/// its top.
fn to(s: &mut App, n: u8, zoom: f32, fit: Fit, anchor: Option<[f32; 2]>, page: Option<usize>) {
    let (viewport, scale) = (s.viewport, s.scale);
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
        tab.view.back = Some((from, tab.view.layout.zoom, tab.view.fit));
    }
    let zoom = crate::tab::fit_zoom_of(&tab.view.layout.sizes, page.unwrap_or(current), a, fit, viewport).unwrap_or(zoom);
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
        to(s, n, zoom, fit, None, None);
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
    let fits = |a: Arrange| tab.view.fit_zoom_in(a, Fit::Page, viewport).unwrap_or(z);
    let single = fits(Arrange::default());
    match n {
        1 if !up && z <= single * 1.01 => to(s, 2, 0.0, Fit::Page, None, None),
        1 => return false,
        2 if z > fits(Arrange { per_row: 2, ..Arrange::default() }) * 1.01 => return false,
        2 if up => back_or_to(s, 1, None),
        2 => to(s, 4, 0.0, Fit::Page, None, None),
        16 if !up => {}
        _ if up => back_or_to(s, n / 2, None),
        _ => to(s, n * 2, 0.0, Fit::Page, None, None),
    }
    true
}

/// The smallest zoom ⌘− takes the column or spread to before the next layout: its fit page.
pub fn floor(s: &App) -> f32 {
    s.tab().and_then(|t| t.view.fit_zoom_in(t.view.layout.arrange, Fit::Page, s.viewport)).unwrap_or(0.0)
}

/// A pinch ended about `anchor`: past fit page it lands on the nearest count (in halvings and
/// doublings, as Photos' grid), and a pinch in the grid or a fitted spread springs back to its
/// count when it isn't far enough. False where it zooms as before.
pub fn land_pinch(s: &mut App, anchor: [f32; 2]) -> bool {
    let viewport = s.viewport;
    let Some(tab) = s.tab() else { return false };
    let (n, f) = (tab.view.layout.arrange.per_row, tab.view.pinch);
    let z = tab.view.zoom() * f;
    let fits = |a: Arrange| tab.view.fit_zoom_in(a, Fit::Page, viewport).unwrap_or(z);
    let spread = fits(Arrange { per_row: 2, ..Arrange::default() });
    // The count the pinched size comes nearest to, from `n` at `scale` of its size.
    let nearest = |n: u8, scale: f32| -> u8 { (n as f32 / scale.max(1e-3)).log2().round().clamp(0.0, 4.0).exp2() as u8 };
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
        to(s, target, 0.0, Fit::Page, Some(anchor), None);
    }
    true
}

/// A zoom step in or out, from `before`: a zoom out keeps where the first of its run began
/// (while each step starts where the last left the view), and so does a zoom in still short of
/// that layout; anything else forgets it.
pub fn zoomed(s: &mut App, before: Place, out: bool) {
    let Some(tab) = s.tab_mut() else { return };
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
        return to(s, n, 0.0, Fit::Page, anchor, None);
    };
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
    let (b, zoom, fit) = tab.view.back.take().unwrap_or((Arrange::default(), 0.0, Fit::Width));
    let r = tab.view.layout.page_rect(page);
    let anchor = [r.x0 - tab.view.scroll[0] + r.width() * 0.5, r.y0 - tab.view.scroll[1] + r.height() * 0.5];
    to(s, b.per_row, zoom, fit, Some(anchor), Some(page));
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
    Popover::new("page-layouts").label(t::page_layout()).trigger(trigger).open(s.layout_open).placement(Placement::BottomEnd).on_close(|s: &mut App| s.layout_open = false)
}

pub fn button(s: &App, k: &Kit) -> El {
    popover(s, k).build(k, &mut Vec::new())
}

pub fn layers(s: &App, k: &Kit, layer: &mut Vec<El>) {
    let Some(tab) = s.tab().filter(|t| t.doc.is_some()) else { return };
    if !s.layout_open {
        return;
    }
    let a = tab.view.layout.arrange;
    let at = Arrange::COUNTS.iter().position(|c| *c == a.per_row).unwrap_or(0);
    // The options as they stand: the layout's, or outside it the reader's choice (the file's
    // say is read only once a layout needs it).
    let h = tab.hints.unwrap_or((false, false));
    let (cover, r2l) = if a.per_row > 1 { (a.cover, a.r2l) } else { (tab.view.cover.unwrap_or(h.0), tab.view.r2l.unwrap_or(h.1)) };
    // Both work in a spread and in the grid; one page per row has no pairs and no row to read.
    let single = a.per_row == 1;
    let pick = SegmentedControl::new(&LABELS, Some(at)).width(Some(220.0)).label(t::pages_per_row()).on_pick(|s: &mut App, i, _tx: &mut Tx| set(s, Arrange::COUNTS[i]));
    let body = col()
        .gap(8.0)
        .child(text(t::pages_per_row()).font(k.ty.small).color(k.c.text_muted))
        .child(pick.build(k))
        .child(el().h(2.0))
        .children((!single).then(|| Checkbox::new(cover).label(t::cover_page_alone()).on_toggle(toggle_cover).build(k).key("layout-cover")))
        .children((!single).then(|| Checkbox::new(r2l).label(t::right_to_left()).on_toggle(toggle_r2l).build(k).key("layout-r2l")))
        // A press no control takes (a heading) stays in the popover: the scrim
        // under it would close it. Still a group, not a button.
        .on_press(|_: &mut App| {})
        .role("group");
    let _ = popover(s, k).padding(12.0).child(row().child(body)).build(k, layer);
}
