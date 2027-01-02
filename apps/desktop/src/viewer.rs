//! The page view: pages laid out in a continuous scroll, drawn from previews and sharp tiles,
//! with selection and search highlights, and the scroll, pinch and selection gestures.

use reader_i18n::t;
use crate::app::App;
use crate::tab::{BAR_REVEAL, BAR_STRIP, Tab, View};
use reader_core::{Granularity, PageTheme, Point, Rect, Selection, contrast_ratio};
use reader_rune_view::PdfViewTheme;
use reader_rune_view::render::{PageLayer, PageLens, page_el_with_lens, scroll_bars_el};
use rune::{Color, Cursor, Drag, El, GesturePhase, MagnifyEvent, Phase, PointerButton, PointerEvent, WheelEvent, el};
use rune_kit::Kit;
use std::sync::OnceLock;

mod lens;

/// The ground around the pages follows the window appearance.
fn canvas(k: &Kit, dark: bool, theme: PageTheme) -> Color {
    if dark && !theme.is_dark() { k.c.bg_base } else { k.c.layer_02 }
}

/// A Rune colour (linear sRGB) as 8-bit sRGB, for contrast against an sRGB paper colour.
fn srgb_u8(c: Color) -> [u8; 3] {
    let ch = |v: f32| (rune::color::srgb_encode(v.clamp(0.0, 1.0)) * 255.0).round().clamp(0.0, 255.0) as u8;
    [ch(c.r), ch(c.g), ch(c.b)]
}

/// A hairline when a tinted or custom page's paper nearly matches the canvas, so its edge never
/// vanishes.
fn page_border(k: &Kit, theme: PageTheme, canvas_bg: Color) -> Option<Color> {
    if theme.is_original() {
        return None;
    }
    let paper = theme.paper();
    let paper = [paper[0], paper[1], paper[2]];
    (contrast_ratio(paper, srgb_u8(canvas_bg)) < 1.18).then_some(k.c.border_muted)
}

/// Search highlights on paper: hits in amber, the current hit in ember.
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

/// Build the `reader-rune-view` theme matching the desktop kit and active theme colour.
fn view_theme(k: &Kit, dark: bool, page_theme: PageTheme) -> PdfViewTheme {
    let i = ink();
    let canvas_bg = canvas(k, dark, page_theme);
    PdfViewTheme {
        canvas_bg,
        empty_bg: k.c.bg_base,
        paper_bg: Color::WHITE,
        page_border: page_border(k, page_theme, canvas_bg),
        page_shadow: None,
        selection: crate::chrome::kit(page_theme.is_dark()).c.bg_accent.alpha(0.28),
        search_hit: i.hit,
        search_current: i.current,
        scrollbar: k.c.text_faint.alpha(0.8),
        scrollbar_hot: k.c.text_muted,
        scrollbar_border: k.c.bg_base.alpha(0.5),
        muted_text: i.failed,
        primary_text: k.c.text_base,
        focus_ring: k.c.border_focus,
        accent: k.c.bg_accent,
        ui_font: Some(k.ty.ui),
        page_failed_label: t::page_failed().to_string(),
    }
}

/// Page `i` of `tab` as view `v` shows it; `focused`: the pane that takes markup and crop.
#[allow(clippy::too_many_arguments)]
fn page(app: &App, tab: &Tab, v: &View, i: usize, k: &Kit, theme: &PdfViewTheme, focused: bool, side: Option<usize>, a11y: bool) -> El {
    let l = &v.layout;
    let r = l.page_rect(i);
    let z = l.zoom;
    let grid = l.arrange.grid();
    let ctx = PageLayer {
        doc: tab.doc.as_ref(),
        view: v,
        page: i,
        scale: app.scale,
        tiles: &app.tiles,
        renderer: &app.renderer,
        gpu: if focused { app.gpu.as_ref() } else { crate::tiles::other_gpu(app) },
        search: &tab.search,
        theme,
    };
    // The CPU fallback only shades pages whose GPU scene is not ready; when the scene is
    // ready the present pass applies the lens, and when the lens is off nothing is done.
    let mode = lens::active();
    let gpu_ready = mode != 0
        && !grid
        && !v.flip(i).is_some_and(|f| f.leaving)
        && tab
            .doc
            .as_ref()
            .is_some_and(|doc| ctx.gpu.is_some_and(|g| g.has_themed(doc.id(), i, v.page_theme)));
    let cpu_lens = (mode != 0 && !gpu_ready).then_some(lens::Lens { side });
    let lens_ref: Option<&dyn PageLens> = cpu_lens.as_ref().map(|lens| lens as &dyn PageLens);
    page_el_with_lens(
        &ctx,
        lens_ref,
        |root| k.elevate(root, &k.elevation.raised),
        |e| {
            // A playing video's picture over its poster, and a card where the PDF has none: page
            // content, so the page's flips and pinch carry them (only the focused pane draws them).
            if focused
                && !grid
                && let Some(doc) = &tab.doc
            {
                crate::media::page_content(app, doc, i, z, (r.width(), r.height()), e)
            } else {
                e
            }
        },
        |mut e| {
            if grid {
                e = grid_marks(app, tab, v, i, r, k, e);
            }
            // Comparing: what changed (compare.rs).
            e = crate::compare::marks(app, tab, i, z, (r.width(), r.height()), k, e);
            // A pointed-at comment's words; its marker is drawn over the page (`notes::layer`).
            if !grid
                && let Some(doc) = &tab.doc
            {
                e = crate::edit::notes::outlines(app, doc, i, z, k, e);
            }
            if !focused {
                return e;
            }
            // 3D models: each one's badge at rest, the open one in its place.
            if !grid {
                let top = v.scroll[1] - r.y0;
                e = crate::scene3d::view::page(tab, i, z, r.width(), [top, top + app.viewport[1] / v.pinch.min(1.0)], k, e);
            }
            let e = crate::edit::markup::overlay(app, i, z, k, e);
            let e = crate::edit::measure::overlay(app, i, z, k, e);
            let e = if grid { e } else { crate::edit::find_fields::overlay(app, i, z, crate::chrome::kit(app.dark_pages()), e) };
            let e = crate::synctex::overlay(app, i, z, k, e);
            let e = crate::edit::crop::overlay(app, i, z, k, e);
            let e = crate::snapshot::overlay(app, i, z, k, e);
            let e = crate::plugins::overlay::page(app, v, i, k, e);
            if !a11y {
                return e;
            }
            let Some(doc) = tab.doc.as_ref() else { return e };
            let label = page_region_label(doc, i);
            e.child(reader_rune_view::a11y::page_overlay::<App>(
                doc,
                i,
                z,
                r.width(),
                r.height(),
                label,
                |s: &mut App, key, action, tx| follow_semantic_link(s, tx, key, action),
            ))
        },
    )
}

/// The localized region name for a page's semantic overlay: the document's page label (or
/// 1-based number) in the interface's "Page X of N" message.
fn page_region_label(doc: &reader_core::Document, page: usize) -> String {
    let page_text = doc
        .page_label(page)
        .filter(|s| !s.trim().is_empty())
        .unwrap_or_else(|| (page + 1).to_string());
    t::mobile_page_of_count(page_text, doc.page_count())
}

/// An assistive click on a link overlay node: follow the link at `PageSemantics::links[index]`.
fn follow_semantic_link(s: &mut App, tx: &mut rune::Tx, key: &str, action: rune::a11y::Action) -> bool {
    if action != rune::a11y::Action::Click {
        return false;
    }
    let Some((page, index)) = reader_rune_view::a11y::parse_link_key(key) else { return false };
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return false };
    let Ok(semantics) = doc.page_semantics(page) else { return false };
    let Some(link) = semantics.links.get(index) else { return false };
    crate::nav::follow_link(s, tx, page, link)
}

/// A grid page's number under it, and its highlight: every selected page gets an accent ring and
/// subtle tint (turning grey when the window isn't active), the page holding the current search hit
/// gets the accent ring, and the current page gets the focus ring when not selected. Drawn inside
/// the page element so it paints above the page bitmap and rides layout moves.
fn grid_marks(app: &App, tab: &Tab, v: &View, i: usize, r: Rect, k: &Kit, e: El) -> El {
    let c = &k.c;
    let current = v.vis.current == i;
    let selected = tab.edit.selected.contains(&i);
    let hit = tab.search.current.is_some_and(|(p, _)| p == i);
    let label = rune::row().absolute(-6.0, r.height() + 3.0).w(r.width() + 12.0).justify_center().child(
        rune::text((i + 1).to_string()).font(k.ty.small.features(crate::chrome::TNUM)).color(if current || selected { c.text_base } else { c.text_muted }),
    );
    let mut e = e.child(label);
    if selected {
        let accent = if app.window_focused { c.border_focus } else { c.icon_muted };
        let tint = accent.alpha(if k.dark { 0.16 } else { 0.12 });
        e = e.child(
            el().key(format!("sel-{i}"))
                .absolute(-4.0, -4.0)
                .size(r.width() + 8.0, r.height() + 8.0)
                .radius(4.0)
                .fill(tint)
                .border(2.0, if hit { c.bg_accent } else { accent })
                .motion(rune::Spring::NONE)
                .transition(rune::Transition::none()),
        );
    } else if hit || current {
        e = e.child(
            el().key(format!("ring-{i}"))
                .absolute(-4.0, -4.0)
                .size(r.width() + 8.0, r.height() + 8.0)
                .radius(4.0)
                .border(2.0, if hit { c.bg_accent } else { c.border_focus })
                .motion(rune::Spring::NONE)
                .transition(rune::Transition::none()),
        );
    }
    e
}



/// Where a view point lands: page and page-space point.
fn hit(tab: &Tab, x: f32, y: f32) -> (usize, Point) {
    tab.view.layout.to_page(Point::new(tab.view.scroll[0] + x, tab.view.scroll[1] + y))
}

/// `Drag::data` tag on `pages`'s `.on_drag` marking a gesture claimed by single-finger scroll/catch,
/// so a subsequent `Move`/`Up` arriving after `App::finger` was cleared mid-drag (blur, tab switch,
/// pinch) is cleanly ignored without suppressing `edge_scroll` for tool/annotation touch drags.
const FINGER_DRAG: f32 = 1.0;

fn on_drag(s: &mut App, side: Option<usize>, raw_clicks: u32, finger_tap: bool, d: &mut Drag, tx: &mut rune::Tx) {
    // Finding form fields, the pages take clicks for its blanks alone.
    if crate::edit::find_fields::active(s) {
        return;
    }
    // A press on the pages outside the model open in its place: back to reading.
    if d.phase == Phase::Down {
        crate::scene3d::press_outside(s);
    }
    let mods = tx.mods();
    s.edit.sp.free = mods.shift;
    if crate::edit::tool_palette::placing(s) {
        if d.phase == Phase::Up && d.clicks <= 1 {
            let at = s.tab().filter(|t| !t.view.layout.is_empty()).map(|tab| hit(tab, d.x, d.y));
            if let Some((p, pt)) = at {
                crate::edit::tool_palette::on_click(s, p, [pt.x as f64, pt.y as f64]);
            }
        }
        return;
    }
    if crate::snapshot::on_drag(s, d) || crate::edit::crop::on_drag(s, d) || crate::edit::measure::on_drag(s, d, mods.shift) || crate::edit::markup::on_drag(s, d, mods.alt, mods.shift) {
        return;
    }
    let Some(tab) = s.tab() else { return };
    let Some(doc) = tab.doc.clone() else { return };
    if tab.view.layout.is_empty() || tab.view.pinch != 1.0 {
        return;
    }
    let tab_id = tab.id;
    let (p, pt) = hit(tab, d.x, d.y);
    let grid = tab.view.layout.arrange.grid();
    let finger = d.touch() && d.clicks <= 1 && !s.edit.mk.tool.marks();
    // Never fall through to selection or tap handling on a cancelled touch or on a non-Down
    // touch event whose finger scroll state was already cleared (focus loss, tab switch, pinch).
    if finger && (d.cancelled() || (d.phase != Phase::Down && !finger_tap)) {
        return;
    }
    // Cmd+Shift+Click (macOS) / Ctrl+Shift+Click (Linux/Windows): SyncTeX inverse search.
    if !grid && d.phase == Phase::Down && d.clicks <= 1 && mods.cmd && mods.shift && crate::synctex::inverse_click(s, p, pt.x, pt.y) {
        return;
    }
    // A press on the pages lets go of the pages selected in the sidebar (and their strip).
    if !grid
        && d.phase == Phase::Down
        && let Some(t) = s.tab_mut()
    {
        t.edit.selected.clear();
    }
    // In the grid a press picks the page, as in the thumbnails, and a double click opens it;
    // a drag still selects text. A finger may be about to scroll: its tap picks, as it lifts.
    if grid && d.phase == if finger { Phase::Up } else { Phase::Down } {
        if d.clicks == 2 {
            crate::arrange::open(s, p);
            return;
        }
        crate::nav::jump(s, |s| crate::edit::pages::pick(s, p, mods));
    }
    // A finger scrolls the pages where a mouse's drag selects their text (`finger_drag` has the
    // rest of the press, but for a tap's lift). A text mark that's on marks what it's dragged over,
    // and a double tap selects, as the mouse's do.
    if finger && d.phase != Phase::Up {
        if d.phase == Phase::Down {
            let focus = focused_split_side(s);
            s.finger = Some(Finger { tab: tab_id, side, focus, at: [d.x, d.y], scrolled: false, caught: false, clicks: raw_clicks });
            d.data = FINGER_DRAG;
        }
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
            // A finger's tap began no selection; what was selected lets go, as on a mouse's press.
            if finger {
                tab.view.selection = None;
            }
            let click = tab.view.selection.is_none_or(|sel| sel.is_empty());
            if tab.view.selection.is_some_and(|sel| sel.is_empty()) {
                tab.view.selection = None;
            }
            // A click opens the 3D model there, else plays a video or sound, else picks
            // the annotation there (a highlight is pressed through to the text, so dragging
            // on it selects), else follows a link.
            if click && d.clicks <= 1 && crate::plugins::overlay::click(s, tx, p, pt) {
                return;
            }
            if click && d.clicks <= 1 && crate::scene3d::click(s, p, [pt.x, pt.y]) {
                tx.focus_when_shown(crate::scene3d::view::VIEW, false);
                return;
            }
            if click && d.clicks <= 1 && (crate::media::click(s, p, [pt.x, pt.y]) || crate::edit::markup::click(s, p, [pt.x as f64, pt.y as f64]) || crate::nav::follow(s, tx, d.x, d.y)) {
                return;
            }
            crate::plugins::selection(s, &tp);
            offer_primary(s, tx);
        }
    }
    crate::edit::markup::after_select(s, d.phase);
}

/// A finger on the pages that scrolls them: its tab, pane side, focused split side after press,
/// last pane point, whether it has scrolled (its lift is then no tap), whether touchdown caught
/// a coasting view (so lifting without dragging settles the catch instead of clicking), and the
/// raw Rune click count of its press.
#[derive(Clone, Copy, Debug)]
pub struct Finger {
    tab: u64,
    side: Option<usize>,
    focus: Option<usize>,
    at: [f32; 2],
    scrolled: bool,
    caught: bool,
    clicks: u32,
}

impl Finger {
    pub(crate) fn clicks(self) -> u32 {
        self.clicks
    }
}

/// Outcome of handing a primary pointer drag event to the touch scroll state machine.
#[derive(Clone, Copy, PartialEq, Eq)]
enum FingerDrag {
    /// Not an active finger scroll/catch event; proceed to normal drag handling.
    None,
    /// Consumed by finger scroll, catch-tap, cancel, or stale tab/pane mismatch.
    Handled,
    /// Unscrolled, uncaught finger lifted cleanly on the same tab and pane: run tap in `on_drag`.
    Tap,
}

fn focused_split_side(s: &App) -> Option<usize> {
    crate::split::shown(s).then(|| s.split.as_ref().map(|sp| sp.focus)).flatten()
}

/// Whether `s`'s currently focused tab and split pane still match the gesture's `(tab, side, focus)`
/// and the pane receiving `event_side`.
fn pane_matches(s: &App, tab: u64, side: Option<usize>, focus: Option<usize>, event_side: Option<usize>) -> bool {
    side == event_side && s.tab().map(|t| t.id) == Some(tab) && focused_split_side(s) == focus
}

/// The rest of a finger's press that scrolls (`App::finger`, set by `on_drag` where no tool took the
/// press): the pages follow it and coast on when it lifts moving. The page canvas has its own camera,
/// so Rune's touch scrolling, which is for its scroll views, doesn't reach it.
fn finger_drag(s: &mut App, side: Option<usize>, raw_clicks: u32, d: &Drag, tx: &mut rune::Tx) -> FingerDrag {
    let Some(f) = s.finger.filter(|_| d.phase != Phase::Down && d.touch()) else {
        return FingerDrag::None;
    };
    if !pane_matches(s, f.tab, f.side, f.focus, side) || s.tab().is_none_or(|t| t.view.pinch != 1.0) {
        s.finger = None;
        s.finger_click_offset = s.finger_click_offset.max(raw_clicks.max(f.clicks));
        return FingerDrag::Handled;
    }
    // Cancelled: a second finger came down to pinch, or a hold took over (`finger_hold`).
    // Rune's `CancelPointer` does not clear `press_clicks`, so exclude this cancelled press from
    // the next touch click run (a fresh `d.clicks == 1` press clears the offset automatically).
    if d.cancelled() {
        s.finger = None;
        s.finger_click_offset = s.finger_click_offset.max(raw_clicks.max(f.clicks));
        return FingerDrag::Handled;
    }
    if d.phase == Phase::Up {
        s.finger = None;
        if !f.scrolled {
            // Catching a coasting view without dragging settles the catch: never click a link,
            // clear selection, or pick a grid page on lift, and exclude it from the next click run.
            if f.caught {
                s.finger_click_offset = s.finger_click_offset.max(raw_clicks.max(f.clicks));
                return FingerDrag::Handled;
            }
            return FingerDrag::Tap;
        }
    } else {
        s.finger = Some(Finger { at: [d.x, d.y], scrolled: true, ..f });
    }
    let moved = s.finger_pan(f.at[0] - d.x, f.at[1] - d.y);
    if d.phase == Phase::Up {
        if s.finger_fling([-d.velocity[0], -d.velocity[1]], tx.clock()) {
            tx.wake_after(std::time::Duration::ZERO);
        }
    } else if !moved {
        tx.live_only();
    }
    FingerDrag::Handled
}

/// A finger held still on the pages: on text, with no tool on, it selects the word there, dragging on
/// extends it by words, and the selection's menu opens as it lifts. Anywhere else it's a right-click.
fn finger_hold(s: &mut App, side: Option<usize>, d: &mut Drag, tx: &mut rune::Tx) {
    /// `Drag::data` of a hold that selects.
    const SELECTS: f32 = 1.0;
    match d.phase {
        Phase::Down => {
            s.finger = None;
            s.finger_hold = None;
            s.finger_click_offset = 0;
            let before = (s.active, s.split.as_ref().map(|sp| sp.focus));
            let dismissed = crate::link_preview::dismiss(s);
            crate::split::pressed(s, side);
            if let Some(tab_id) = hold_selects(s, d) {
                d.data = SELECTS;
                s.finger_hold = Some((tab_id, side, focused_split_side(s)));
            } else {
                let changed = dismissed || (s.active, s.split.as_ref().map(|sp| sp.focus)) != before;
                context_press_focused(s, [d.x, d.y], d.window, changed, tx);
            }
        }
        _ if d.data != SELECTS || d.cancelled() => {
            if d.phase == Phase::Up || d.cancelled() {
                s.finger_hold = None;
            }
        }
        Phase::Move => {
            let Some((hold_tab, hold_side, hold_focus)) = s.finger_hold else { return };
            if !pane_matches(s, hold_tab, hold_side, hold_focus, side) {
                s.finger_hold = None;
                return;
            }
            edge_scroll(s, d, tx);
            let Some(tab) = s.tab_mut().filter(|t| t.id == hold_tab && !t.start && t.error.is_none() && !t.view.layout.is_empty()) else {
                s.finger_hold = None;
                return;
            };
            let (p, pt) = hit(tab, d.x, d.y);
            let Some(tp) = tab.doc.as_ref().and_then(|doc| doc.text_page(p).ok()) else { return };
            if let Some(sel) = &mut tab.view.selection {
                sel.extend(&tp, tp.caret_at(pt));
            }
        }
        Phase::Up => {
            let Some((hold_tab, hold_side, hold_focus)) = s.finger_hold.take() else { return };
            if !pane_matches(s, hold_tab, hold_side, hold_focus, side) || !crate::export::has_selection(s) {
                return;
            }
            let page = s
                .tab()
                .filter(|t| t.id == hold_tab && !t.start && t.error.is_none() && !t.view.layout.is_empty())
                .and_then(|t| t.doc.as_ref()?.text_page(hit(t, d.x, d.y).0).ok());
            let Some(tp) = page else { return };
            crate::plugins::selection(s, &tp);
            offer_primary(s, tx);
            crate::chrome::page_menu_at(s, (d.x, d.y), d.window[0], d.window[1], tx);
        }
    }
}

/// The word under a held finger selected, returning its tab id. None where there's no text,
/// or the press is a tool's, a scroll bar's or an annotation's.
fn hold_selects(s: &mut App, d: &Drag) -> Option<u64> {
    /// How far off a character a finger still means it, in view points.
    const NEAR: f32 = 12.0;
    if crate::edit::markup::busy(s) || s.edit.mk.tool.marks() || s.snapshot.on || s.edit.cr.on || crate::edit::measure::active(s) || crate::edit::tool_palette::placing(s) {
        return None;
    }
    let tab = s.tab().filter(|t| !t.start && t.error.is_none())?;
    let doc = tab.doc.clone()?;
    let l = &tab.view.layout;
    if l.is_empty() || l.arrange.grid() || !l.zoom.is_finite() || l.zoom <= 0.0 || tab.view.pinch != 1.0 || (bars_on(s, tab) && bar_at(&tab.view, s.viewport, d.x, d.y, BAR_STRIP).is_some()) {
        return None;
    }
    let near = NEAR / l.zoom;
    let (p, pt) = hit(tab, d.x, d.y);
    if crate::edit::markup::hit(s, p, [pt.x as f64, pt.y as f64]).is_some() {
        return None;
    }
    let tp = doc.text_page(p).ok()?;
    let i = tp.char_near(pt)?;
    let r = tp.chars[i].quad.bbox();
    if pt.x < r.x0 - near || pt.x > r.x1 + near || pt.y < r.y0 - near || pt.y > r.y1 + near {
        return None;
    }
    let sel = Selection::start(&tp, i, Granularity::Word);
    if sel.is_empty() {
        return None;
    }
    let tab = s.tab_mut()?;
    let id = tab.id;
    tab.view.selection = Some(sel);
    Some(id)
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

// ---- Scrolling while dragging ----
//
// The page canvas has its own camera, so Rune's viewport autoscroll doesn't reach it. One curve
// for every scroll a drag makes: a selection, a text mark, a redaction, a drawing, a text box or
// anything moved held near or past the pages' edge, and Windows' middle button held off its
// anchor. Still until the pointer is past where it starts, then GENTLE, rising smoothly to MOST
// as it goes further: half a page of a 792-point page a second at 100%, never pages at a time.
// It steps on held frames, the pointer still, the drag's end following it.

/// The speeds, in view points a second.
const GENTLE: f32 = 60.0;
pub const MOST: f32 = 390.0;
/// How far inside the pages' edge a drag starts them scrolling, and how much further (on past the
/// edge) it reaches MOST, in view points. Further in, the pointer rests.
const EDGE_START: f32 = 16.0;
const EDGE_RAMP: f32 = 64.0;
/// A drag's distance from where it was pressed before the edge scrolls: a press near the edge and
/// a click's jitter don't.
const EDGE_DRAG: f32 = 4.0;

/// The speed for a pointer `depth` view points past where scrolling starts, reaching MOST at
/// `span`: none at or before it, GENTLE just past it, then a smoothstep to MOST.
fn ramp(depth: f32, span: f32) -> f32 {
    if depth.is_nan() || depth <= 0.0 {
        return 0.0;
    }
    let t = (depth / span).min(1.0);
    GENTLE + (MOST - GENTLE) * t * t * (3.0 - 2.0 * t)
}

/// The edge scroll's speed along one axis for a pointer at `p` (view points from the pages'
/// start) of `len`: toward the start negative, toward the end positive, none between.
pub fn edge_speed(p: f32, len: f32) -> f32 {
    let (near, far) = (EDGE_START - p, p - (len - EDGE_START));
    if near > 0.0 { -ramp(near, EDGE_RAMP) } else if far > 0.0 { ramp(far, EDGE_RAMP) } else { 0.0 }
}

/// The pages scrolled `v` (view points a second) for the time since the last held frame, and the
/// next frame asked for while they still move. The drag's scratch keeps when that was (f32: whole
/// and fractional seconds apart, even after days of uptime); none: it starts now. `camera`: the
/// drag only moves the pages (the middle button's), so a frame that doesn't needn't build the
/// view; a drag that also draws or selects does.
fn scroll_held(s: &mut App, d: &mut Drag, tx: &mut rune::Tx, v: [f32; 2], camera: bool) {
    if v == [0.0, 0.0] {
        d.set_data_xy([0.0, 0.0]);
        d.set_data_rect([0.0; 4]);
        if camera {
            tx.live_only();
        }
        return;
    }
    let now = tx.clock();
    let [seconds, fraction] = d.data_xy();
    let dt = if seconds == 0.0 && fraction == 0.0 { 0.0 } else { (now - f64::from(seconds) - f64::from(fraction)).clamp(0.0, 0.05) as f32 };
    d.set_data_xy([now.trunc() as f32, now.fract() as f32]);
    // The view snaps to the device pixel: what a frame's step leaves over goes with the next
    // (`data_rect`), so the pages keep the curve's speed (3.2 points a frame, snapped alone,
    // went 3, under 50 view points a second short), and a step under half a pixel (slow, or a
    // fast display) adds up until it moves them rather than being lost.
    let [cx, cy, ..] = d.data_rect();
    let step = [v[0] * dt + cx, v[1] * dt + cy];
    let before = s.tab().map_or([0.0; 2], |t| t.view.scroll);
    let moved = dt > 0.0 && s.pan(step[0], step[1]);
    let (after, end) = s.tab().map_or(([0.0; 2], [0.0; 2]), |t| {
        let l = &t.view.layout;
        (t.view.scroll, [(l.width - s.viewport[0]).max(0.0), (l.height - s.viewport[1]).max(0.0)])
    });
    // Toward an end the pages have reached (to the device pixel the view snaps to), nothing goes on.
    let px = 1.0 / s.scale.max(0.1);
    let stopped = |a: usize| v[a] == 0.0 || (v[a] < 0.0 && after[a] <= 0.0) || (v[a] > 0.0 && after[a] >= end[a] - px);
    let left = |a: usize| if stopped(a) { 0.0 } else { step[a] - (after[a] - before[a]) };
    d.set_data_rect([left(0), left(1), 0.0, 0.0]);
    if !moved && camera {
        tx.live_only();
    }
    if !(stopped(0) && stopped(1)) {
        tx.drag_repeat_next_frame();
    }
}

/// A primary drag on the pages near or past their edge: the pages scroll toward it (`ramp`),
/// before the drag's own handler hears it, so what it drags reaches the pointer on every frame.
/// Nothing on the press or release, for a drag cancelled, with the window in the background, or a
/// drawing or stamp turned by its handle (which goes by the angle).
fn edge_scroll(s: &mut App, d: &mut Drag, tx: &mut rune::Tx) {
    let on = d.phase == Phase::Move
        && !d.cancelled()
        && s.window_focused
        && d.dx.hypot(d.dy) >= EDGE_DRAG
        && crate::edit::markup::edge_scrolls(s)
        && s.tab().is_some_and(|t| t.doc.is_some() && !t.view.layout.is_empty() && t.view.pinch == 1.0);
    let v = if on { [edge_speed(d.x, s.viewport[0]), edge_speed(d.y, s.viewport[1])] } else { [0.0, 0.0] };
    if d.phase == Phase::Move {
        scroll_held(s, d, tx, v, false);
    }
}

/// Windows' middle button held: the pages scroll toward the pointer, by its distance from where
/// it was pressed, past a still circle, on the edge scroll's curve.
#[cfg(windows)]
fn autoscroll(s: &mut App, d: &mut Drag, tx: &mut rune::Tx) {
    /// The still circle's radius, and how much further the pointer goes to reach MOST.
    const STILL: f32 = 16.0;
    const SPAN: f32 = 160.0;
    if d.phase != Phase::Move {
        d.set_data_xy([0.0, 0.0]);
        tx.set_cursor((d.phase == Phase::Down).then_some(Cursor::AllScroll));
        return;
    }
    let speed = |x: f32| x.signum() * ramp(x.abs() - STILL, SPAN);
    scroll_held(s, d, tx, [speed(d.dx), speed(d.dy)], true);
}

/// Hold Space and drag, or drag with the middle button off Windows: the pages follow the hand, as in
/// PDF editors and design tools. A markup drawing tool keeps Space-drag for drawing.
fn pan_drag(s: &mut App, d: &mut Drag, button: PointerButton, tx: &mut rune::Tx) -> bool {
    #[cfg(windows)]
    if button == PointerButton::Middle {
        autoscroll(s, d, tx);
        return true;
    }
    if d.phase == Phase::Down {
        let space = s.space.is_some() && crate::edit::markup::cursor(s).is_none() && !s.edit.cr.on && !s.snapshot.on;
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
/// scrolling moves them without a rebuild. Shown while scrolling, while the pointer is near
/// their edge or holds one, or, under the system's "always", whenever the content overflows.
/// The pane's own handlers take the pointer for them (`bar_hover`, `bar_drag`), so they never
/// stand between the pages and the wheel.
fn scroll_bars(tab: &Tab, v: &View, k: &Kit, dark: bool) -> Option<El> {
    tab.doc.as_ref()?;
    Some(scroll_bars_el(v, &view_theme(k, dark, v.page_theme)))
}

/// Whether a pane's pages have scroll bars to take the pointer: a document's, but not the new
/// side of a comparison, whose change map is its scroll indicator.
fn bars_on(app: &App, tab: &Tab) -> bool {
    tab.doc.is_some() && !crate::compare::is_new(app, tab.id)
}

fn bar_at(v: &View, viewport: [f32; 2], x: f32, y: f32, reach: f32) -> Option<usize> {
    v.bar_at(viewport, x, y, reach)
}

/// The pointer over a pane, before `nav::hover`: near a scroll bar's edge it brings an overlay
/// bar up; on the bar's strip the thumb widens, the pointer is an arrow, and a press takes the
/// bar rather than the pages (`bar_drag`). True when the move is the bar's.
fn bar_hover(s: &mut App, bit: u8, p: &PointerEvent, tx: &mut rune::Tx) -> bool {
    let viewport = s.viewport;
    if let Some(v) = s.tab_mut().map(|t| &mut t.view) {
        v.bar_in |= bit;
    }
    let Some(tab) = s.tab() else { return false };
    if tab.view.bar_press.is_some() {
        if p.pressing {
            tx.live_only();
            return true;
        }
        // A release was lost (for example across focus change): let go instead of sticking.
        if let Some(v) = s.tab_mut().map(|t| &mut t.view) {
            v.bar_press = None;
        }
    }
    let Some(tab) = s.tab() else { return false };
    // Not while another drag (a selection) passes the edge.
    let on = bars_on(s, tab) && !p.pressing;
    let near = on && bar_at(&tab.view, viewport, p.x, p.y, BAR_REVEAL).is_some();
    let hover = if on { bar_at(&tab.view, viewport, p.x, p.y, BAR_STRIP) } else { None };
    let Some(tab) = s.tab_mut() else { return false };
    let v = &mut tab.view;
    if near != v.bar_near {
        v.bar_near = near;
        v.show_bars();
    }
    if hover == v.bar_hover {
        if hover.is_some() {
            tx.live_only();
        }
        return hover.is_some();
    }
    // The view is built again for the thumb's colour and the cursor.
    v.bar_hover = hover;
    v.place_bars(viewport);
    if hover.is_some() {
        v.nav.over_link = None;
    }
    true
}

/// The pointer entered or left one of the pane's scroll-bar regions (1 pane, 2 right gutter,
/// 4 bottom gutter): leaving one region while entering another in the same frame keeps the bar.
fn bar_region(s: &mut App, bit: u8, inside: bool, tx: &mut rune::Tx) {
    let Some(v) = s.tab_mut().map(|t| &mut t.view) else {
        tx.live_only();
        return;
    };
    if inside {
        v.bar_in |= bit;
        tx.live_only();
        return;
    }
    v.bar_in &= !bit;
    if v.bar_in == 0 {
        bar_leave(s, tx);
    } else {
        tx.live_only();
    }
}

/// The pointer left the pane: a bar it held up fades, its thumb narrows.
fn bar_leave(s: &mut App, tx: &mut rune::Tx) {
    let viewport = s.viewport;
    let Some(v) = s.tab_mut().map(|t| &mut t.view) else { return };
    if v.bar_press.is_some() || (!v.bar_near && v.bar_hover.is_none()) {
        tx.live_only();
        return;
    }
    let hot = v.bar_hover.take().is_some();
    v.bar_near = false;
    v.place_bars(viewport);
    v.show_bars();
    if !hot {
        tx.live_only();
    }
}

/// A press on a scroll bar's strip: on the thumb it drags the thumb, the pages following it 1:1
/// in proportion; on the track the thumb jumps to put its middle under the pointer, and drags
/// on from there. The bar keeps the pointer until the button goes up, wherever it goes
/// meanwhile. True when the drag is the bar's.
fn bar_drag(s: &mut App, d: &Drag, tx: &mut rune::Tx) -> bool {
    let viewport = s.viewport;
    if d.phase == Phase::Down {
        let Some(tab) = s.tab() else { return false };
        if tx.button() != PointerButton::Primary || !bars_on(s, tab) {
            return false;
        }
        let Some((a, t)) = bar_at(&tab.view, viewport, d.x, d.y, BAR_STRIP).and_then(|a| Some((a, tab.view.bar_track(a, viewport)?))) else { return false };
        let along = [d.x, d.y][a] - t.start;
        let grab = if (t.at..=t.at + t.thumb).contains(&along) { along - t.at } else { t.thumb * 0.5 };
        let Some(tab) = s.tab_mut() else { return false };
        let v = &mut tab.view;
        (v.bar_press, v.bar_hover, v.bar_near) = (Some((a, grab)), Some(a), true);
        v.place_bars(viewport);
        v.show_bars();
    }
    let Some(v) = s.tab().map(|t| &t.view) else { return false };
    let Some((a, grab)) = v.bar_press else { return false };
    if d.phase == Phase::Up && d.cancelled {
        if let Some(v) = s.tab_mut().map(|t| &mut t.view) {
            v.clear_bar(viewport);
        }
        return true;
    }
    let mut moved = false;
    if let Some(t) = v.bar_track(a, viewport) {
        let mut by = [0.0; 2];
        by[a] = t.scroll_at([d.x, d.y][a] - grab) - v.scroll[a];
        if by[a] != 0.0 {
            moved = s.pan(by[0], by[1]);
        }
    }
    match d.phase {
        Phase::Up => {
            let Some(v) = s.tab_mut().map(|t| &mut t.view) else { return true };
            v.bar_press = None;
            v.bar_hover = bar_at(v, viewport, d.x, d.y, BAR_STRIP);
            v.bar_near = bar_at(v, viewport, d.x, d.y, BAR_REVEAL).is_some();
            v.place_bars(viewport);
            v.show_bars();
        }
        Phase::Move if !moved => tx.live_only(),
        _ => {}
    }
    true
}

/// Which split pane and pane-local coordinate along `axis` (1 vertical on the right gutter,
/// 0 horizontal on the bottom gutter) owns a point `along` from the canvas's top or left.
fn edge_target(s: &App, axis: usize, along: f32) -> Option<(Option<usize>, f32)> {
    if !crate::split::shown(s) {
        return Some((None, along));
    }
    let sp = s.split.as_ref()?;
    if !crate::split::two(s) {
        let side = if sp.choosing() { 1 } else { sp.focus };
        let off = if axis == 1 { crate::split::HEADER } else { 0.0 };
        return Some((Some(side), along - off));
    }
    let sizes = crate::split::pane_sizes(s.canvas, sp);
    if axis == 1 {
        if sp.stacked {
            let split_at = sizes[0][1] + crate::split::HEADER;
            if along < split_at {
                Some((Some(0), along - crate::split::HEADER))
            } else {
                Some((Some(1), along - (split_at + 1.0) - crate::split::HEADER))
            }
        } else {
            Some((Some(1), along - crate::split::HEADER))
        }
    } else if sp.stacked {
        Some((Some(1), along))
    } else if along < sizes[0][0] {
        Some((Some(0), along))
    } else {
        Some((Some(1), along - (sizes[0][0] + 1.0)))
    }
}

/// Pane-local coordinate along `axis` for a previously captured `side` (used while dragging from
/// the outer gutter so pointer travel past the divider or window edge stays locked to that pane).
fn edge_along_for(s: &App, axis: usize, side: Option<usize>, along: f32) -> f32 {
    if !crate::split::shown(s) {
        return along;
    }
    let Some(sp) = s.split.as_ref() else { return along };
    if !crate::split::two(s) {
        return if axis == 1 { along - crate::split::HEADER } else { along };
    }
    let sizes = crate::split::pane_sizes(s.canvas, sp);
    match (axis, sp.stacked, side) {
        (1, true, Some(1)) => along - (sizes[0][1] + crate::split::HEADER + 1.0) - crate::split::HEADER,
        (1, _, _) => along - crate::split::HEADER,
        (0, false, Some(1)) => along - (sizes[0][0] + 1.0),
        _ => along,
    }
}

/// Whether the pane on `side` shows an overflowing scroll bar on `axis`.
fn side_has_bar(s: &App, side: Option<usize>, axis: usize) -> bool {
    let sp = s.split.as_ref();
    let is_other = matches!((side, sp), (Some(side), Some(sp)) if sp.focus != side && crate::split::other(s).is_some());
    let shown = if is_other { crate::split::other_view(s) } else { s.tab().map(|t| (t, &t.view)) };
    let Some((tab, v)) = shown else { return false };
    if !bars_on(s, tab) {
        return false;
    }
    let vp = if is_other { v.viewport } else { s.viewport };
    v.bar_track(axis, vp).is_some()
}

/// Transparent edge strips covering the outer frame inset beside the right and bottom scroll bars
/// so slamming the pointer to a maximized window's screen edge (Fitts's law, especially on Windows)
/// still reveals, widens, drags and wheel-scrolls the pages instead of falling into a dead gutter.
pub fn edge_bars(s: &App, window: (f32, f32), body_y: f32, notes: bool, sidebar_w: Option<f32>) -> Vec<El> {
    let mut out = Vec::new();
    let Some(tab) = s.tab() else { return out };
    if tab.doc.is_none() || tab.error.is_some() || tab.reading.shows() {
        return out;
    }
    let [cw, ch] = s.canvas;
    if cw <= 0.0 || ch <= 0.0 {
        return out;
    }
    let inset = crate::chrome::INSET;
    let cx = sidebar_w.unwrap_or(inset);
    let cy = (s.canvas_at[1] - body_y).max(0.0);
    let right_w = (window.0 - (cx + cw)).max(inset);
    let below = window.1 - (s.canvas_at[1] + ch);
    let bot_h = if below <= inset + 2.0 { below.max(inset) } else { inset };

    let right_sides: [Option<usize>; 2] = if crate::split::two(s) {
        if s.split.as_ref().is_some_and(|sp| sp.stacked) { [Some(0), Some(1)] } else { [Some(1), None] }
    } else if crate::split::shown(s) {
        let side = s.split.as_ref().map(|sp| if sp.choosing() { 1 } else { sp.focus });
        [side, None]
    } else {
        [None, None]
    };
    let has_right = !notes && (side_has_bar(s, right_sides[0], 1) || (right_sides[1].is_some() && side_has_bar(s, right_sides[1], 1)));
    if has_right {
        let strip_h = ch + bot_h;
        out.push(
            el().key("edge-bar-y")
                .absolute(window.0 - right_w, cy)
                .size(right_w, strip_h)
                .cursor(Cursor::Default)
                .pointer_buttons([PointerButton::Primary])
                .on_pointer_move_local(move |s: &mut App, p: PointerEvent, tx: &mut rune::Tx| {
                    let Some((side, py)) = edge_target(s, 1, p.y) else {
                        tx.live_only();
                        return;
                    };
                    crate::split::route(s, side, |s| {
                        let [vw, vh] = s.viewport;
                        let mut mapped = p;
                        (mapped.x, mapped.y) = (vw, py.clamp(0.0, vh));
                        bar_hover(s, 2, &mapped, tx);
                    });
                })
                .on_hover_change(move |s: &mut App, inside: bool, tx: &mut rune::Tx| {
                    crate::split::route(s, right_sides[0], |s| bar_region(s, 2, inside, tx));
                    if right_sides[1].is_some() {
                        crate::split::route(s, right_sides[1], |s| bar_region(s, 2, inside, tx));
                    }
                })
                .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut rune::Tx| {
                    let side = if d.phase == Phase::Down {
                        let Some((side, _)) = edge_target(s, 1, d.y) else { return };
                        d.data = side.map_or(-1.0, |i| i as f32);
                        if !(side == Some(0) && crate::split::choosing(s)) {
                            crate::split::pressed(s, side);
                        }
                        side
                    } else if d.data < 0.0 {
                        None
                    } else {
                        Some(d.data as usize)
                    };
                    let py = edge_along_for(s, 1, side, d.y);
                    crate::split::route(s, side, |s| {
                        let [vw, vh] = s.viewport;
                        let in_gutter = (0.0..=right_w).contains(&d.x) && (0.0..=strip_h).contains(&d.y);
                        let mapped = Drag {
                            x: if d.phase == Phase::Down || in_gutter { vw } else { vw + d.x },
                            y: if d.phase == Phase::Down { py.clamp(0.0, vh) } else { py },
                            ..*d
                        };
                        bar_drag(s, &mapped, tx);
                    });
                })
                .on_wheel(move |s: &mut App, e: WheelEvent, tx: &mut rune::Tx| {
                    let Some((side, _)) = edge_target(s, 1, e.y) else {
                        tx.live_only();
                        return false;
                    };
                    crate::split::alt(s, e.mods.alt);
                    crate::split::route(s, side, |s| wheel(s, e, tx))
                }),
        );
    }

    let bottom_sides: [Option<usize>; 2] = if crate::split::two(s) {
        if s.split.as_ref().is_some_and(|sp| !sp.stacked) { [Some(0), Some(1)] } else { [Some(1), None] }
    } else if crate::split::shown(s) {
        let side = s.split.as_ref().map(|sp| if sp.choosing() { 1 } else { sp.focus });
        [side, None]
    } else {
        [None, None]
    };
    let has_bottom = side_has_bar(s, bottom_sides[0], 0) || (bottom_sides[1].is_some() && side_has_bar(s, bottom_sides[1], 0));
    if has_bottom {
        out.push(
            el().key("edge-bar-x")
                .absolute(cx, cy + ch)
                .size(cw, bot_h)
                .cursor(Cursor::Default)
                .pointer_buttons([PointerButton::Primary])
                .on_pointer_move_local(move |s: &mut App, p: PointerEvent, tx: &mut rune::Tx| {
                    let Some((side, px)) = edge_target(s, 0, p.x) else {
                        tx.live_only();
                        return;
                    };
                    crate::split::route(s, side, |s| {
                        let [vw, vh] = s.viewport;
                        let mut mapped = p;
                        (mapped.x, mapped.y) = (px.clamp(0.0, vw), vh);
                        bar_hover(s, 4, &mapped, tx);
                    });
                })
                .on_hover_change(move |s: &mut App, inside: bool, tx: &mut rune::Tx| {
                    crate::split::route(s, bottom_sides[0], |s| bar_region(s, 4, inside, tx));
                    if bottom_sides[1].is_some() {
                        crate::split::route(s, bottom_sides[1], |s| bar_region(s, 4, inside, tx));
                    }
                })
                .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut rune::Tx| {
                    let side = if d.phase == Phase::Down {
                        let Some((side, _)) = edge_target(s, 0, d.x) else { return };
                        d.data = side.map_or(-1.0, |i| i as f32);
                        if !(side == Some(0) && crate::split::choosing(s)) {
                            crate::split::pressed(s, side);
                        }
                        side
                    } else if d.data < 0.0 {
                        None
                    } else {
                        Some(d.data as usize)
                    };
                    let px = edge_along_for(s, 0, side, d.x);
                    crate::split::route(s, side, |s| {
                        let [vw, vh] = s.viewport;
                        let in_gutter = (0.0..=cw).contains(&d.x) && (0.0..=bot_h).contains(&d.y);
                        let mapped = Drag {
                            x: if d.phase == Phase::Down { px.clamp(0.0, vw) } else { px },
                            y: if d.phase == Phase::Down || in_gutter { vh } else { vh + d.y },
                            ..*d
                        };
                        bar_drag(s, &mapped, tx);
                    });
                })
                .on_wheel(move |s: &mut App, e: WheelEvent, tx: &mut rune::Tx| {
                    let Some((side, _)) = edge_target(s, 0, e.x) else {
                        tx.live_only();
                        return false;
                    };
                    crate::split::alt(s, e.mods.alt);
                    crate::split::route(s, side, |s| wheel(s, e, tx))
                }),
        );
    }
    out
}
/// The pages, with the find bar and the status pill floating over them; split, two panes
/// (split.rs).
pub fn viewer(app: &App, k: &Kit, dark: bool) -> El {
    lens::sync(app);
    if crate::overlay::active(app) {
        return crate::overlay::view(app, k, dark);
    }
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
        None => over.extend(app.tab().and_then(|t| scroll_bars(t, &t.view, k, dark))),
    }
    #[cfg(target_arch = "wasm32")]
    let bars = over.len();
    over.extend(crate::tools::grid_el(app, k));
    // Where the action happens: the pages selected in the sidebar get their strip; Drawing and
    // redaction their pill.
    over.extend(crate::edit::pages::strip(app, k));
    let drawing = crate::edit::markup::pill(app, k);
    let measuring = if crate::edit::measure::active(app) { crate::edit::measure::pill(app, k) } else { None };
    // An agent's pill and the status pills stack over Drawing's or redaction's pill.
    let finding = crate::edit::find_fields::pill(app, k);
    let foot = if drawing.is_some() || measuring.is_some() || finding.is_some() { 76.0 } else { 12.0 };
    over.extend(drawing);
    over.extend(measuring);
    over.extend(finding);
    over.extend(crate::chrome::find_bar(app, k));
    over.extend(crate::edit::replace::toast(app, k));
    // Text recognition downloading, running a batch, saving or failed: its pill alone says so.
    let web_ocr = crate::ocr::web_prompt(app);
    if web_ocr.is_none()
        && let Some(tab) = app.tab()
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
    notes.extend(crate::export::pill(app));
    notes.extend(crate::edit::picture::pill(app));
    notes.extend(crate::edit::crop::pill(app));
    notes.extend(crate::edit::measure::pill_note(app));
    notes.extend(crate::edit::markups_list::pill_note(app));
    notes.extend(crate::edit::tool_palette::pill_note(app));
    notes.extend(crate::edit::replace_pages::pill_note(app));
    notes.extend(crate::overlay::pill_note(app));
    if crate::edit::placement::show_hint(app) {
        notes.extend(crate::edit::sign::hint(app));
        notes.extend(crate::edit::stamping::hint(app));
    }
    notes.extend(crate::edit::text_edit::hint(app));
    notes.extend(crate::nav::pill(app));
    notes.extend(crate::compare::pill(app));
    notes.extend(crate::edit::forms::pill(app));
    notes.extend(crate::scan::pill(app));
    notes.extend(crate::reading::images::pill(app));
    #[cfg(all(any(windows, target_os = "linux"), feature = "ocr-native"))]
    notes.extend(crate::ocr_models::pill());
    // An agent's pill is the lowest, an overlay of its own (it leaves fading: `agents::view::pill`).
    let agent = crate::agents::view::pill(app, k, foot);
    let foot = if agent.is_some() { foot + crate::agents::view::H + 6.0 } else { foot };
    // A sound playing: its capsule in the lane, the pills above it so none overlaps another;
    // the floating panel in the pages' corner above them all.
    let capsule = crate::media::capsule(app, k, foot);
    let foot = foot + crate::media::capsule_room(app);
    let panel = crate::media::panel(app, k, foot);
    // Under them, actions that failed, each in an error pill that stays until it's closed
    // (DESIGN.md: errors), then a scan's notice.
    let below: Vec<El> = [
        #[cfg(feature = "fs")]
        crate::edit::sign::certificate::error_pill(app, k),
        crate::print::notice(app, k), crate::export::convert_notice(app, k), crate::edit::replace::error_pill(app, k), crate::repair::error_pill(app, k), crate::edit::crop::error_pill(app, k), crate::edit::replace_pages::error_pill(app, k), crate::overlay::error_pill(app, k), crate::edit::markup::error_pill(app, k), crate::edit::measure::error_pill(app, k), crate::edit::markups_list::error_pill(app, k), crate::edit::tool_palette::error_pill(app, k), crate::edit::document::pill(app, k), crate::edit::document::error_pill(app, k), crate::edit::flatten::pill(app, k), crate::image_export::pill(app, k), crate::image_export::error_pill(app, k), crate::edit::split_merge::pill(app, k), crate::edit::split_merge::error_pill(app, k), crate::edit::impose::pill(app, k), crate::edit::impose::error_pill(app, k), crate::edit::watermarks::pill(app, k), crate::edit::watermarks::error_pill(app, k), crate::edit::find_fields::note(app, k), crate::edit::find_fields::error_pill(app, k), crate::edit::stamps::pill(app, k), crate::edit::pdfa::pill(app, k), crate::edit::pdfa::error_pill(app, k), crate::edit::greyscale::pill(app, k), crate::edit::greyscale::error_pill(app, k), crate::edit::crop::done_pill(app, k), crate::snapshot::pill(app, k), crate::snapshot::error_pill(app, k), crate::media::error_pill(app, k), crate::reading::images::error_pill(app, k), crate::chrome::gotor_pill(app, k), crate::synctex::error_pill(app, k), crate::scan::notice(app, k), crate::js::pill(app, k), web_ocr.and_then(|p| crate::ocr_view::pill(p, k)), crate::ocr_view::done_pill(app, k), crate::edit::accessibility::pill(app, k), crate::edit::accessibility::error_pill(app, k)].into_iter().flatten().collect();
    #[cfg(target_arch = "wasm32")]
    let errors = !below.is_empty();
    let pills = crate::chrome::pills(&notes, below, foot, k);
    #[cfg(target_arch = "wasm32")]
    let passive = bars + usize::from(pills.is_some());
    over.extend(pills);
    over.extend(capsule);
    over.extend(crate::snapshot::bar(app, k));
    over.extend(panel);
    // A notice about the document under the top bar, as the phones' banner: repaired, else its
    // scripts not running, else its asking to open full screen, else a read-only format notice
    // (one at a time: the next shows once the one before is closed).
    over.extend(crate::repair::notice(app, k).or_else(|| crate::edit::signed_notice(app, k)).or_else(|| crate::js::notice(app, k)).or_else(|| crate::chrome::fullscreen_notice(app, k)).or_else(|| crate::chrome::readonly_notice(app, k)));
    over.extend(agent);
    over.extend(crate::link_preview::overlay(app, k, side));
    if side.is_none() {
        over.extend(crate::split::drop_tint(app, k));
    }
    #[cfg(target_arch = "wasm32")]
    crate::edit::placement::controls(app, errors || over.len() > passive);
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
    let mut bars: Vec<El> = match shown {
        Some((t, v)) if crate::compare::is_new(app, t.id) => crate::compare::change_map(app, k, dark, v).into_iter().chain(crate::compare::change_card(app, k, v)).collect(),
        _ => shown.and_then(|(t, v)| scroll_bars(t, v, k, dark)).into_iter().collect(),
    };
    bars.extend(crate::link_preview::overlay(app, k, Some(side)));
    rune::col().key(format!("pane-body-{side}")).grow(1.0).w_full().min_h(0.0).child(pages(app, k, dark, Some(side), shown, false).dir(rune::Direction::Ltr)).children(bars)
}

// A live scroll skips the post-input poll. Move or hide the impression in this frame too.
fn live_scroll(s: &mut App, tx: &mut rune::Tx) {
    if s.in_other.is_some() || !crate::edit::placement::poll(s, tx) {
        tx.live_only();
    }
}

/// The wheel over a pane: ⌘ zooms, else it scrolls.
fn wheel(s: &mut App, e: WheelEvent, tx: &mut rune::Tx) -> bool {
    s.alt_tap = None;
    let dismissed = crate::link_preview::dismiss(s);
    if e.mods.cmd {
                s.clear_finger();
                s.pinch(-e.dy / 200.0, [e.x, e.y]);
                tx.wake_after(std::time::Duration::from_millis(60));
                if !dismissed {
                    live_scroll(s, tx);
                }
                return true;
            }
    // Shift turns a mouse wheel sideways (macOS has already made it dx itself); a tilt or
    // horizontal wheel and a trackpad bring dx. A notched mouse wheel's steps glide there
    // (`View::notch`; under Reduce Motion they land at once); a trackpad's gestures go as
    // `Tab::wheel` has them; a mouse wheel stops at the ends.
    let (dx, dy) = if e.mods.shift && e.dx == 0.0 { (e.dy, 0.0) } else { (e.dx, e.dy) };
    let moved = if View::glides(&e) {
        let moved = s.notch(-dx, -dy, tx.clock());
        if s.tab().is_some_and(|t| t.view.notching()) {
            tx.wake_after(std::time::Duration::ZERO);
        }
        moved
    } else if e.precise && !e.notch && !e.touch {
        let moved = s.wheel(&e, -dx, -dy, tx.clock());
        if s.tab().is_some_and(|t| t.view.coasting()) {
            tx.wake_after(std::time::Duration::ZERO);
        }
        moved
    } else {
        s.pan(-dx, -dy)
    };
    if !moved && !dismissed {
        live_scroll(s, tx);
    }
    true
}

fn magnify(s: &mut App, e: MagnifyEvent, tx: &mut rune::Tx) -> bool {
    s.clear_finger();
    let dismissed = crate::link_preview::dismiss(s);
    s.pinch(e.delta, [e.x, e.y]);
    if e.phase == GesturePhase::Ended && !e.wheel {
        s.commit_pinch();
    } else {
        tx.wake_after(std::time::Duration::from_millis(60));
        if !dismissed {
            live_scroll(s, tx);
        }
    }
    true
}

/// A right-click on the pages of the pane on `side`, at its point `at` (`window` in the window's):
/// the menu of what's there.
fn context_press(s: &mut App, side: Option<usize>, at: [f32; 2], window: [f32; 2], tx: &mut rune::Tx) {
    let before = (s.active, s.split.as_ref().map(|sp| sp.focus));
    let dismissed = crate::link_preview::dismiss(s);
    crate::split::pressed(s, side);
    let changed = dismissed || (s.active, s.split.as_ref().map(|sp| sp.focus)) != before;
    context_press_focused(s, at, window, changed, tx);
}

/// Context-menu dispatch on the already-focused target pane.
fn context_press_focused(s: &mut App, at: [f32; 2], window: [f32; 2], changed: bool, tx: &mut rune::Tx) {
    let ([x, y], [wx, wy]) = (at, window);
    if !s.tab().is_some_and(|t| !t.start && t.error.is_none() && t.doc.is_some() && !t.view.layout.is_empty()) {
        if !changed {
            tx.live_only();
        }
        return;
    }
    if s.tab().is_some_and(|t| bars_on(s, t) && bar_at(&t.view, s.viewport, x, y, BAR_STRIP).is_some()) {
        if !changed {
            tx.live_only();
        }
        return;
    }
    // Finding form fields: the pages take clicks for its blanks alone.
    if crate::edit::find_fields::active(s) {
        if !changed {
            tx.live_only();
        }
        return;
    }
    // On a stamp placed here: its own menu.
    if crate::edit::stamping::context_menu(s, x, y, crate::own_menu::At::Point(wx, wy)) {
        return;
    }
    // On another annotation (a highlight, a shape, a text box): its menu, not the page's.
    if crate::edit::markup::context_menu(s, x, y, crate::own_menu::At::Point(wx, wy)) {
        return;
    }
    // On what the page draws, with the Edit tool on: its own.
    if crate::edit::elements::context_menu(s, x, y, crate::own_menu::At::Point(wx, wy)) {
        return;
    }
    crate::chrome::page_menu_at(s, (x, y), wx, wy, tx)
}

/// A pane's pages: `shown` is its tab and view, `side` its place in a split (`None`: the only
/// pane), `focused` whether it's the focused one.
fn pages(app: &App, k: &Kit, dark: bool, side: Option<usize>, shown: Option<(&Tab, &View)>, focused: bool) -> El {
    // The tab is in the world's key. A page moving to a new layout is a live element (`page`),
    // and a page keyed by its index alone is the same element in the next tab's view: switching
    // tabs while one's pages still move handed the newcomer's page the scale they moved from.
    // Its own subtree per tab keeps that (and the notes' markers) with the tab that made it.
    let world_key = shown.map_or_else(|| "world".to_string(), |(t, _)| format!("world-{}", t.id));
    let mut world = el().key(world_key).absolute(0.0, 0.0).origin(0.0, 0.0);
    let mut body = el()
        .key(side.map_or_else(|| "viewport".to_string(), |side| format!("viewport-{side}")))
        .grow(1.0)
        .w_full()
        .min_h(0.0)
        .clip_soft(0.0)
        .a11y_clip()
        .fill(shown.filter(|(t, _)| t.doc.is_some()).map_or(k.c.bg_base, |(_, v)| canvas(k, dark, v.page_theme)));
    // The only pane sizes the views; a split's panes have theirs from the canvas (split.rs).
    if side.is_none() {
        body = body.on_layout_tx(|s: &mut App, r: [f32; 4], tx: &mut rune::Tx| {
            let moved = (r[0] - s.canvas_at[0]).abs() > 0.5 || (r[1] - s.canvas_at[1]).abs() > 0.5;
            s.canvas_at = [r[0], r[1]];
            let resized = (r[2] - s.viewport[0]).abs() > 0.5 || (r[3] - s.viewport[1]).abs() > 0.5;
            if resized {
                if s.viewport[0] == 0.0 {
                    crate::launch::mark("app.viewport");
                    crate::app::mark(s, "viewport laid out");
                }
                s.viewport = [r[2], r[3]];
                s.canvas = s.viewport;
            }
            let scale_synced = s.sync_scale(tx.scale());
            if resized && !scale_synced {
                s.relayout();
            } else if !resized && !scale_synced && !moved {
                tx.live_only();
            }
        });
    }
    // Sampling a style from the page into an open text box must not blur the field on press,
    // otherwise Rune's queued blur commits and closes the box right after `apply_sampled_style`
    // clears `Tool::SampleStyle`.
    if focused && shown.is_some_and(|(t, _)| crate::edit::markup::sampling_open_text_box(app, t.id)) {
        body = body.preserve_focus_on_press(true);
    }
    body = body
        .on_wheel(move |s: &mut App, e: WheelEvent, tx: &mut rune::Tx| {
            crate::split::alt(s, e.mods.alt);
            crate::split::route(s, side, |s| wheel(s, e, tx))
        })
        .on_magnify(move |s: &mut App, e: MagnifyEvent, tx: &mut rune::Tx| {
            s.alt_tap = None;
            crate::split::route(s, side, |s| magnify(s, e, tx))
        })
        .pointer_buttons([PointerButton::Primary, PointerButton::Middle])
        .on_drag(move |s: &mut App, d: &mut Drag, tx: &mut rune::Tx| {
            let raw_clicks = d.clicks;
            // A press in the other pane focuses it, and still acts there.
            let dismissed_chooser = d.phase == Phase::Down && side == Some(0) && crate::split::choosing(s);
            let caught = if d.phase == Phase::Down {
                // Record whether the target pane was coasting before `split::pressed` halts it
                // (including a synced split's follower pane driven by the focused pane's coast),
                // so a catch tap on a coasting page never clicks, edits, or clears selection.
                let target_coasting = match (side, &s.split) {
                    (Some(p), Some(sp)) if sp.focus != p && crate::split::other(s).is_some() => {
                        let synced = sp.sync.is_some() && !sp.adjusting;
                        crate::split::other_view(s).is_some_and(|(_, v)| v.coasting())
                            || (synced && s.tab().is_some_and(|t| t.view.coasting()))
                    }
                    _ => s.tab().is_some_and(|t| t.view.coasting()),
                };
                s.finger = None;
                s.finger_hold = None;
                crate::link_preview::dismiss(s);
                crate::split::pressed(s, side);
                // Preserve `finger_click_offset` only across a continuing touch click run (`clicks > 1`)
                // on the same focused pane; any fresh run, pane switch, or non-touch press resets it.
                if !d.touch() || raw_clicks <= 1 {
                    s.finger_click_offset = 0;
                }
                target_coasting
            } else {
                false
            };
            // Normalize touch click count for all downstream handlers (markup, measure, tool palette,
            // selection) so swallowed catch taps and cancelled presses never inflate `d.clicks`.
            if d.touch() {
                d.clicks = if caught { 1 } else { raw_clicks.saturating_sub(s.finger_click_offset).max(1) };
                if d.cancelled() {
                    s.finger_click_offset = s.finger_click_offset.max(raw_clicks);
                }
            }
            if !dismissed_chooser && bar_drag(s, d, tx) {
                return;
            }
            let button = tx.button();
            if pan_drag(s, d, button, tx) {
                if d.phase != Phase::Move {
                    let inside = d.x >= 0.0 && d.x < s.viewport[0] && d.y >= 0.0 && d.y < s.viewport[1];
                    let at = (d.phase == Phase::Up && !d.cancelled() && inside).then(|| Point::new(d.x, d.y));
                    crate::edit::placement::hover(s, at, tx);
                }
            } else if button == PointerButton::Primary {
                // Touching a coasting page always catches the motion first before any tool,
                // annotation, 3D, or SyncTeX handler can fire on the flying content.
                if d.phase == Phase::Down
                    && caught
                    && d.touch()
                    && !crate::edit::find_fields::active(s)
                    && let Some(tab) = s.tab().filter(|t| !t.start && t.error.is_none() && t.doc.is_some() && !t.view.layout.is_empty() && t.view.pinch == 1.0)
                {
                    let focus = focused_split_side(s);
                    s.finger = Some(Finger { tab: tab.id, side, focus, at: [d.x, d.y], scrolled: false, caught: true, clicks: raw_clicks });
                    d.data = FINGER_DRAG;
                    return;
                }
                match finger_drag(s, side, raw_clicks, d, tx) {
                    FingerDrag::Handled => {}
                    FingerDrag::Tap => {
                        d.clicks = 1;
                        on_drag(s, side, raw_clicks, true, d, tx);
                    }
                    FingerDrag::None => {
                        // A non-Down event of a gesture originally claimed by finger scroll/catch
                        // whose `s.finger` was cleared mid-drag (blur, tab switch, pinch): ignore.
                        if d.phase != Phase::Down && d.data == FINGER_DRAG {
                            return;
                        }
                        edge_scroll(s, d, tx);
                        on_drag(s, side, raw_clicks, false, d, tx);
                    }
                }
            }
        })
        .on_secondary_press_local(move |s: &mut App, p: PointerEvent, tx: &mut rune::Tx| context_press(s, side, [p.x, p.y], [p.window_x, p.window_y], tx))
        .long_press_pointer_kinds([rune::PointerKind::Touch])
        .on_long_press_drag(move |s: &mut App, d: &mut Drag, tx: &mut rune::Tx| finger_hold(s, side, d, tx))
        .on_pointer_move_local(move |s: &mut App, p: PointerEvent, tx: &mut rune::Tx| {
            let shifted = tx.mods().shift;
            let (px, py, pressing) = (p.x, p.y, p.pressing);
            crate::split::route(s, side, |s| {
                let lens_moved = lens::pointer(side, px, py);
                if bar_hover(s, 1, &p, tx) {
                    if crate::link_preview::dismiss(s) {
                        tx.live_only = false;
                    }
                } else {
                    if focused {
                        crate::plugins::overlay::hover(s, &p, tx);
                    }
                    crate::nav::hover(s, p, tx, side);
                }
                if crate::edit::measure::active(s) {
                    let at = s.tab().filter(|t| !t.view.layout.is_empty()).map(|t| hit(t, px, py));
                    if let Some((page, pt)) = at
                        && crate::edit::measure::hover(s, page, [pt.x as f64, pt.y as f64], shifted)
                    {
                        tx.live_only = false;
                    }
                }
                if focused && !pressing {
                    crate::edit::placement::hover(s, Some(Point::new(px, py)), tx);
                }
                if lens_moved {
                    tx.live_only = false;
                }
            })
        })
        .on_hover_change(move |s: &mut App, inside: bool, tx: &mut rune::Tx| {
            crate::split::route(s, side, |s| {
                let dismissed = !inside && crate::link_preview::on_pane_leave(s, side, tx);
                bar_region(s, 1, inside, tx);
                if dismissed {
                    tx.live_only = false;
                }
            });
            if !inside && (crate::edit::elements::left(s) | crate::edit::markup::left(s)) {
                tx.live_only = false;
            }
            if focused && !inside {
                crate::edit::placement::hover(s, None, tx);
            }
        });
    let Some((tab, v)) = shown.filter(|(tab, _)| !tab.start) else {
        return body.child(crate::start::view(app, k, None));
    };
    if let Some(err) = &tab.error {
        // A locked file: its password dialog says so, over nothing (not for format errors, whose
        // own failure card says what happened).
        let format_failure = matches!(
            tab.failure,
            Some(crate::chrome::Failure::Drm | crate::chrome::Failure::FormatDisabled(_) | crate::chrome::Failure::DamagedFormat(_))
        );
        if crate::edit::document::needs_password(err) && !format_failure {
            return body;
        }
        return body.child(crate::chrome::failed(tab, err, k));
    }
    if tab.doc.is_none() {
        return body;
    }
    let snap_cursor = crate::snapshot::cursor(app, 0.0, 0.0);
    let crop_cursor = crate::edit::crop::cursor(app);
    let measure_cursor = crate::edit::measure::cursor(app);
    let cursor = match () {
        _ if v.bar_press.is_some() || v.bar_hover.is_some() => Cursor::Default,
        _ if !focused => if v.nav.over_link.is_some() && app.space.is_none() && !crate::snapshot::active(app) { Cursor::Pointer } else { Cursor::Text },
        _ if app.panning.is_some() => Cursor::Grabbing,
        _ if let Some(c) = crate::edit::placement::cursor(app) => c,
        _ if v.nav.over_link.is_some() && app.space.is_none() && !crate::snapshot::active(app) && snap_cursor.is_none() && crop_cursor.is_none() && measure_cursor.is_none() => Cursor::Pointer,
        _ if crate::media::hovering(app) && app.space.is_none() && snap_cursor.is_none() && measure_cursor.is_none() && crate::edit::markup::cursor(app).is_none() => Cursor::Pointer,
        _ => snap_cursor.or(crop_cursor).or(measure_cursor).or_else(|| crate::edit::markup::cursor(app)).unwrap_or(if app.space.is_some() { Cursor::Grab } else { Cursor::Text }),
    };
    body = body.cursor(cursor);
    let l = &v.layout;
    // The offset lands at once (`Live::snap`) but for a trackpad's pull past the ends, which
    // springs back on the render thread (`Tab::wheel`).
    world = world.size(l.width, (l.height - v.origin_y).max(1.0)).live_offset(v.offset.smooth(crate::tab::RETURN)).live_scale(&v.scale);
    let height = if focused { app.viewport[1] } else { v.viewport[1] };
    let vis = l.range(v.scroll[1] - 1.0, v.scroll[1] + height / v.pinch.min(1.0) + 1.0);
    // Pages coming into the view or leaving it pass under those that stay.
    let pages = v.with_flips(vis);
    let passing = |i: &usize| v.flip(*i).is_some_and(|f| f.passing);
    let a11y_pages = if focused && app.a11y_active.get() && !l.arrange.grid() {
        let active = v.current_page([app.viewport[0], height]);
        reader_rune_view::a11y::limit_pages(pages.clone().filter(|i| !v.flip(*i).is_some_and(|f| f.leaving)), active)
    } else {
        Vec::new()
    };
    let (mut media, mut pill) = (Vec::new(), None);
    let theme = view_theme(k, dark, v.page_theme);
    for i in pages.clone().filter(passing).chain(pages.filter(|i| !passing(i))) {
        let a11y = a11y_pages.contains(&i);
        world = world.child(page(app, tab, v, i, k, &theme, focused, side, a11y));
        // Notes, as markers of one size in every frame, whatever the zoom (the pages leave
        // them out): over the page, not in it, so its scale doesn't stretch them. Media's
        // controls the same, over every page (nothing for a page without media).
        if !l.arrange.grid()
            && !v.flip(i).is_some_and(|f| f.leaving)
            && let Some(doc) = &tab.doc
        {
            world = world.children(crate::edit::notes::layer(app, v, doc, i, k, focused));
            if focused {
                pill = pill.or_else(|| crate::edit::table_edit::pill(app, v, i, k));
            }
            crate::media::layer(app, v, doc, i, focused, &mut media);
        }
    }
    if !media.is_empty() {
        world = world.child(el().key("media").absolute(0.0, 0.0).size(l.width, (l.height - v.origin_y).max(1.0)).children(media));
    }
    // The picked table's pill over every page.
    body = body.child(world.children(pill));
    if focused { body = body.children(crate::edit::placement::resume(app)); }
    body
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::tab::BAR_W_HOT;

    /// A document of `n` letter pages.
    fn pdf(n: usize) -> Vec<u8> {
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut at = Vec::new();
        let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", i + 3)).collect();
        let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string(), format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" "))];
        objs.extend((0..n).map(|_| "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".to_string()));
        for (i, o) in objs.iter().enumerate() {
            at.push(out.len());
            out.extend_from_slice(format!("{} 0 obj {o} endobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", at.len() + 1).as_bytes());
        for off in at {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn app(viewport: [f32; 2]) -> App {
        let doc = reader_core::Document::from_bytes(pdf(20), None).expect("open the 20-page pdf");
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        let mut app = crate::app::init();
        (app.viewport, app.canvas, app.scale) = (viewport, viewport, 1.0);
        let mut tab = Tab::new(1, std::path::PathBuf::from("test.pdf"));
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, viewport, 1.0);
        (tab.view.placed, tab.view.viewport) = (true, viewport);
        tab.view.apply_scroll(viewport, 1.0);
        app.tabs = vec![tab];
        app.active = 0;
        app
    }

    fn view(s: &App) -> &View {
        &s.tab().expect("a tab").view
    }

    #[test]
    fn short_pans_show_newly_visible_tiles() {
        let mut s = app([480.0, 480.0]);
        s.headless = true;
        s.gpu = None;
        crate::tiles::sync(&mut s);

        // Each pan exposes a new tile while the scroll offset stays in the
        // same half-tile cell used for read-ahead.
        let shown = |s: &App, col, row| s.tiles.keys().any(|k| k.page == 0 && k.kind == reader_core::TileKind::Tile { col, row });
        assert!(shown(&s, 0, 0));
        s.pan(80.0, 0.0);
        assert!(shown(&s, 1, 0));
        s.pan(0.0, 80.0);
        assert!(shown(&s, 0, 1) && shown(&s, 1, 1));

        // Sub-0.1 scale shares `meets`'s `.max(0.1)` clamp with `vis_key`.
        let scale = 0.08_f32;
        let viewport = [480.0_f32, 600.0];
        let mut low = app(viewport);
        low.headless = true;
        low.gpu = None;
        low.scale = scale;
        {
            let tab = low.tab_mut().expect("tab");
            let sizes = tab.view.layout.sizes.clone();
            tab.view.layout = crate::layout::Layout::new(sizes, 16.0, viewport, scale);
            tab.view.scroll = [4650.0, 0.0];
            tab.view.apply_scroll(viewport, scale);
        }
        crate::tiles::sync(&mut low);
        assert!(!shown(&low, 1, 0));
        low.pan(30.0, 0.0);
        assert!(shown(&low, 1, 0));
    }

    #[cfg(windows)]
    #[test]
    fn middle_hold_scrolls_toward_the_pointer_until_release() {
        let mut rt = rune::Runtime::new(app([400.0, 400.0]), |s: &App, _: &mut rune::Cx<App>| rune::col().w_full().h_full().child(pane(s, crate::chrome::kit(false), false, None)), (400.0, 400.0), rune::Env::new(false, 1.0));
        let step = |rt: &mut rune::Runtime<App>| rt.frame(1.0 / 60.0);
        rt.frame(0.0);
        rt.button_down(200.0, 200.0, PointerButton::Middle);
        step(&mut rt);
        rt.pointer_move(280.0, 280.0);
        step(&mut rt);
        step(&mut rt);
        let first = view(&rt.state).scroll;
        step(&mut rt);
        let held = view(&rt.state).scroll;
        assert!(first[0] > 0.0 && first[1] > 0.0 && held[0] > first[0] && held[1] > first[1]);
        rt.pointer_move(200.0, 120.0);
        step(&mut rt);
        step(&mut rt);
        assert!(view(&rt.state).scroll[1] < held[1]);
        rt.button_up(200.0, 120.0, PointerButton::Middle);
        step(&mut rt);
        let released = view(&rt.state).scroll;
        step(&mut rt);
        assert_eq!(view(&rt.state).scroll, released);
    }

    /// Launch users found the browser build's scroll bar couldn't be seen with the pointer over
    /// it, nor grabbed and dragged: it was drawn but took no pointer. On its edge it now shows
    /// and widens, its thumb drags the pages 1:1 even with the pointer off the strip, a press on
    /// the track jumps there, and none of it reaches the pages (no text selection).
    #[test]
    fn the_scroll_bar_shows_on_hover_and_drags_the_pages() {
        let mut rt = rune::Runtime::new(app([800.0, 600.0]), |s: &App, _: &mut rune::Cx<App>| rune::col().w_full().h_full().child(pane(s, crate::chrome::kit(false), false, None)), (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let [vw, vh] = rt.state.viewport;
        let max = view(&rt.state).bar_track(1, rt.state.viewport).expect("20 pages overflow").max;
        let step = |rt: &mut rune::Runtime<App>| rt.frame(1.0 / 60.0);

        // Near the edge the bar shows; on its strip it widens and the pointer is an arrow.
        rt.pointer_move(vw / 2.0, vh / 2.0);
        step(&mut rt);
        rt.pointer_move(vw - 18.0, vh / 2.0);
        step(&mut rt);
        assert!(view(&rt.state).bar_near && view(&rt.state).bar_hover.is_none());
        assert_eq!(view(&rt.state).bars_shown.get(), 1.0, "near the edge the overlay bar shows");
        rt.pointer_move(vw - 4.0, vh / 2.0);
        step(&mut rt);
        assert_eq!(view(&rt.state).bar_hover, Some(1));
        assert_eq!(view(&rt.state).bars[0].get()[2], BAR_W_HOT);
        assert_eq!(rt.cursor(), Cursor::Default);

        // The thumb dragged down, the pointer wandering off the strip: the pages follow, to the end.
        let [_, y, _, h] = view(&rt.state).bars[0].get();
        let grab = y + h / 2.0;
        rt.pointer_down(vw - 4.0, grab);
        step(&mut rt);
        rt.pointer_move(vw / 2.0, grab + 100.0);
        step(&mut rt);
        let t = view(&rt.state).bar_track(1, rt.state.viewport).unwrap();
        let s = view(&rt.state).scroll[1];
        assert!((s - 100.0 / (t.len - t.thumb) * max).abs() < 1.0, "{s}: 1:1 with the thumb");
        rt.pointer_move(vw / 2.0, vh + 300.0);
        step(&mut rt);
        assert_eq!(view(&rt.state).scroll[1], max);
        assert_eq!(view(&rt.state).current_page(rt.state.viewport), 19);
        rt.pointer_up(vw / 2.0, vh + 300.0);
        step(&mut rt);
        assert_eq!((view(&rt.state).bar_press, view(&rt.state).bar_hover), (None, None));

        // And back up to the first page.
        rt.pointer_move(vw - 4.0, vh - 20.0);
        step(&mut rt);
        let [_, y, _, h] = view(&rt.state).bars[0].get();
        rt.pointer_down(vw - 4.0, y + h / 2.0);
        step(&mut rt);
        rt.pointer_move(vw - 4.0, -200.0);
        step(&mut rt);
        rt.pointer_up(vw - 4.0, -200.0);
        step(&mut rt);
        assert_eq!(view(&rt.state).scroll[1], 0.0);

        // A press on the track below the thumb jumps to put its middle there.
        rt.pointer_move(vw - 4.0, vh / 2.0);
        step(&mut rt);
        rt.pointer_down(vw - 4.0, vh / 2.0);
        step(&mut rt);
        rt.pointer_up(vw - 4.0, vh / 2.0);
        step(&mut rt);
        let t = view(&rt.state).bar_track(1, rt.state.viewport).unwrap();
        let s = view(&rt.state).scroll[1];
        assert!((s - t.scroll_at(vh / 2.0 - t.thumb / 2.0)).abs() < 1.0 && s > 0.4 * max && s < 0.6 * max, "{s} of {max}");
        assert!(view(&rt.state).selection.is_none(), "the bar's presses never reach the pages");

        // Off the edge the bar lets go.
        rt.pointer_move(vw / 2.0, vh / 2.0);
        step(&mut rt);
        assert!(!view(&rt.state).bar_near && view(&rt.state).bar_hover.is_none());
        assert_eq!(rt.cursor(), Cursor::Text);
    }

    /// On Windows (and at fractional DPI such as 150%), slamming the pointer to the window's
    /// outer right or bottom edge lands in the 8 pt frame inset beside the viewport. Those edge
    /// gutters must still reveal, widen, drag and wheel-scroll the bar without selecting page
    /// text; tiny overflows (< 1 pt) must round-trip cleanly; both overflowing bars must never
    /// overlap at the corner when hot; cancelling a drag (as Win32 WM_CAPTURECHANGED does) must
    /// release the bar cleanly; and the thumbnails sidebar must carry its own kit scroll bar.
    #[test]
    fn edge_gutter_corner_clearance_cancel_and_sidebar_scroll_bar() {
        use crate::tab::BarTrack;

        // Tiny overflow (< 1 pt) and tiny travel (< 1 pt) round-trip cleanly to both ends.
        let mut tiny = app([800.0, 600.0]);
        tiny.tabs[0].view.layout.height = 600.4;
        tiny.tabs[0].view.scroll[1] = 0.4;
        let t = tiny.tabs[0].view.bar_track(1, [800.0, 600.0]).expect("0.4 pt overflow still has a track");
        assert!((t.at - (t.len - t.thumb)).abs() < 1e-4, "thumb reaches track end at max: {t:?}");
        assert!((t.scroll_at(t.start + t.at) - 0.4).abs() < 1e-4, "scroll_at round-trips small max");
        let small_travel = BarTrack { start: 2.0, len: 100.0, at: 0.4, thumb: 99.6, max: 50.0 };
        assert!((small_travel.scroll_at(2.4) - 50.0).abs() < 1e-3, "small travel reaches full max");

        // Full window view at 1.5x fractional DPI (Windows 150% scaling).
        let win = (920.0_f32, 606.0_f32);
        let mut state = app([win.0 - 16.0, win.1 - crate::chrome::TITLEBAR_H - 16.0 - crate::chrome::TOOLBAR_H]);
        state.scale = 1.5;
        let mut rt = rune::Runtime::new(state, crate::view, win, rune::Env::new(false, 1.5));
        let step = |rt: &mut rune::Runtime<App>| rt.frame(1.0 / 60.0);
        rt.frame(0.0);
        step(&mut rt);
        step(&mut rt);

        // Slam pointer to the extreme right edge of the window (inside the 8 pt outer frame inset).
        let edge_x = win.0 - 0.5;
        let mid_y = win.1 * 0.5;
        rt.pointer_move(edge_x, mid_y);
        step(&mut rt);
        assert!(view(&rt.state).bar_near, "right window edge reveals the overlay bar");
        assert_eq!(view(&rt.state).bar_hover, Some(1), "right window edge widens the vertical thumb");
        assert_eq!(rt.cursor(), Cursor::Default);

        // Press and drag at the extreme right window edge all the way past the window bottom -> last page.
        rt.pointer_down(edge_x, mid_y);
        step(&mut rt);
        rt.pointer_move(edge_x, win.1 + 300.0);
        step(&mut rt);
        let max_y = view(&rt.state).bar_track(1, rt.state.viewport).unwrap().max;
        assert!((view(&rt.state).scroll[1] - max_y).abs() < 1.0, "right edge drag reaches end");
        assert_eq!(view(&rt.state).current_page(rt.state.viewport), 19);
        assert!(view(&rt.state).selection.is_none(), "edge drag never starts a text selection");

        // Cancel drag mid-flight (simulating Win32 WM_CAPTURECHANGED): scroll stays, bar releases cleanly.
        rt.pointer_move(edge_x, mid_y);
        step(&mut rt);
        let before_cancel = view(&rt.state).scroll[1];
        rt.cancel_pointer();
        step(&mut rt);
        assert_eq!(view(&rt.state).bar_press, None, "cancel releases bar_press");
        assert_eq!(view(&rt.state).bar_hover, None, "cancel clears bar_hover");
        assert!((view(&rt.state).scroll[1] - before_cancel).abs() < 1.0, "cancel does not jump scroll");

        // Wheel over the extreme right window edge scrolls the pages.
        rt.pointer_move(edge_x, mid_y);
        step(&mut rt);
        let before_wheel = view(&rt.state).scroll[1];
        rt.wheel_event(WheelEvent::new(0.0, -100.0).at(edge_x, mid_y));
        step(&mut rt);
        assert!(view(&rt.state).scroll[1] > before_wheel, "wheel in right gutter scrolls down");

        // Zoom in so both axes overflow: hot vertical & horizontal thumbs stay clear of the corner,
        // and dragging from the extreme bottom window edge scrolls horizontally.
        rt.update(|s, _| s.set_zoom(2.5, None));
        step(&mut rt);
        step(&mut rt);
        let vp = rt.state.viewport;
        let vt = view(&rt.state).bar_track(1, vp).expect("vertical track");
        let ht = view(&rt.state).bar_track(0, vp).expect("horizontal track");
        assert!(vt.start + vt.len <= vp[1] - BAR_W_HOT - 2.0, "vertical track clears hot horizontal thumb");
        assert!(ht.start + ht.len <= vp[0] - BAR_W_HOT - 2.0, "horizontal track clears hot vertical thumb");
        let bot_y = win.1 - 0.5;
        rt.pointer_move(win.0 * 0.5, bot_y);
        step(&mut rt);
        assert_eq!(
            view(&rt.state).bar_hover,
            Some(0),
            "bottom window edge hovers horizontal bar: win={win:?} canvas_at={:?} canvas={:?} vp={:?} body={:?} edge_y={:?} edge_x={:?}",
            rt.state.canvas_at,
            rt.state.canvas,
            rt.state.viewport,
            rt.presented("body"),
            rt.presented("edge-bar-y"),
            rt.presented("edge-bar-x"),
        );
        rt.pointer_down(win.0 * 0.5, bot_y);
        step(&mut rt);
        rt.pointer_move(win.0 + 200.0, bot_y);
        step(&mut rt);
        assert!((view(&rt.state).scroll[0] - ht.max).abs() < 1.0, "bottom edge drag reaches right end");
        rt.pointer_up(win.0 + 200.0, bot_y);
        step(&mut rt);
        assert_eq!(view(&rt.state).bar_press, None);

        // Thumbnails sidebar carries a rune-kit scroll bar (visible under Always mode).
        rt.set_system_scroll_bars(rune::ScrollBars::Always);
        rt.update(|s, _| s.sidebar = true);
        step(&mut rt);
        step(&mut rt);
        assert!(rt.presented("thumbs").is_some(), "thumbnails viewport mounts");
        assert!(rt.presented("scroll-bar").is_some(), "thumbnails sidebar has a kit scroll bar");
    }

    #[cfg(not(feature = "mas"))]
    mod plugin_overlay_tests {
    use super::*;

    fn overlay_app() -> App {
        let mut bytes = b"%PDF-1.4\n".to_vec();
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [6 0 R] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Annot /Subtype /Link /Rect [80 650 280 680] /Dest [5 0 R /Fit] >>",
        ];
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(bytes.len());
            bytes.extend_from_slice(format!("{} 0 obj {object} endobj\n", i + 1).as_bytes());
        }
        let xref = bytes.len();
        bytes.extend_from_slice(b"xref\n0 7\n0000000000 65535 f \n");
        for offset in offsets {
            bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        bytes.extend_from_slice(format!("trailer << /Size 7 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        let doc = reader_core::Document::from_bytes(bytes, None).unwrap();
        assert!(matches!(doc.links(0)[0].target, reader_core::LinkTarget::Page { page: 2, .. }));
        let viewport = [800.0, 600.0];
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        let mut app = crate::app::init_headless();
        (app.viewport, app.canvas, app.scale) = (viewport, viewport, 1.0);
        let mut tab = Tab::new(1, std::path::PathBuf::from("overlay.pdf"));
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, viewport, 1.0);
        (tab.view.placed, tab.view.viewport) = (true, viewport);
        tab.view.apply_scroll(viewport, 1.0);
        app.tabs = vec![tab];
        app.active = 0;
        app
    }

    fn overlay_runtime(app: App) -> rune::Runtime<App> {
        rune::Runtime::new(
            app,
            |s: &App, _: &mut rune::Cx<App>| {
                let k = crate::chrome::kit(false);
                rune::col().w_full().h_full().child(if s.settings.open {
                    crate::plugins::panel(s, k)
                } else {
                    pane(s, k, false, None)
                })
            },
            (800.0, 600.0),
            rune::Env::new(false, 1.0),
        )
    }

    fn overlay_install(rt: &mut rune::Runtime<App>, kind: &str, edits: bool) -> usize {
        let extra = if edits { r#", "document.edit", "ui.surface""# } else { "" };
        let contributes = if edits { "\n[contributes]\npanels = [\"review\"]" } else { "" };
        let manifest = format!(
            "api_version = 1\nid = \"overlay-audit\"\nname = \"Overlay audit\"\nversion = \"1.0.0\"\nentry = \"main.js\"\ncapabilities = [\"page.overlay\"{extra}]{contributes}"
        );
        let rect = if kind == "squiggle" { [80, 120, 200, 8] } else { [80, 112, 200, 30] };
        let overlay = if kind == "squiggle" {
            serde_json::json!({"kind":kind,"rect":rect,"color":0xFFFFFF})
        } else {
            serde_json::json!({"kind":kind,"rect":rect,"text":"Continue","color":0xFFFFFF})
        };
        let proposed = if edits {
            vec![serde_json::json!({"kind":"add_note","rect":[100,300,80,40],"text":"Overlay audit note"})]
        } else {
            Vec::new()
        };
        let source = format!("return {};", serde_json::json!({"effects":{"overlays":[overlay],"edits":proposed}}));
        let package = reader_plugins::Package::new(&manifest, &source, None).unwrap();
        let i = rt.state.plugins.entries.len();
        rt.update(move |s, _| {
            crate::plugins::install(s, Ok(package));
            assert_eq!(s.plugins.entries.len(), i + 1);
            crate::plugins::enable(s, i);
        });
        overlay_wait(rt, i);
        i
    }

    fn overlay_wait(rt: &mut rune::Runtime<App>, i: usize) {
        while rt.state.plugins.entries[i].busy() {
            rt.update(|s, tx| { crate::plugins::poll(s, tx); });
            std::thread::yield_now();
        }
        let entry = &rt.state.plugins.entries[i];
        assert!(entry.enabled && entry.fault.is_none(), "real plugin failed: {:?}", entry.fault);
        assert!(entry.frame.is_some(), "worker returned a frame");
    }

    fn overlay_history(s: &App) -> usize {
        s.tab().unwrap().edit.editor.as_ref().map_or(0, |ed| ed.doc.history().len())
    }

    fn overlay_page_click_does_not_accept(kind: &str) {
        let mut rt = overlay_runtime(overlay_app());
        let i = overlay_install(&mut rt, kind, true);
        rt.frame(0.0);
        assert!(rt.presented("plugin-overlays-0").is_some(), "the actual page draws the proposal");
        assert_eq!(overlay_history(&rt.state), 0);
        let v = view(&rt.state);
        let r = v.layout.page_rect(0);
        let (x, y) = (r.x0 + 120.0 * v.layout.zoom - v.scroll[0], r.y0 + 126.0 * v.layout.zoom - v.scroll[1]);
        rt.pointer_move(x, y);
        rt.frame(0.0);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        eprintln!("{kind}: after page click, history={}, current_page={}, pending_edits={}",
            overlay_history(&rt.state), view(&rt.state).current_page(rt.state.viewport) + 1,
            rt.state.plugins.entries[i].frame.as_ref().unwrap().effects.edits.len());
        assert_eq!(overlay_history(&rt.state), 0, "page content is not consent to plugin edits");
        assert_eq!(view(&rt.state).current_page(rt.state.viewport), 2, "the covered document link is followed");

        // The same real proposal can still be accepted from its host-owned review control.
        rt.update(|s, tx| {
            s.go_to_page(0, None);
            crate::plugins::poll(s, tx);
            s.settings.open = true;
        });
        overlay_wait(&mut rt, i);
        rt.frame(0.0);
        let (r, _) = rt.presented("plugin-effects-overlay-audit-apply").expect("host Apply changes button");
        let (x, y) = (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5);
        rt.pointer_move(x, y);
        rt.frame(0.0);
        rt.pointer_down(x, y);
        rt.frame(0.0);
        rt.pointer_up(x, y);
        rt.frame(0.0);
        assert_eq!(overlay_history(&rt.state), 1, "explicit host acceptance commits once");
        rt.update(|s, _| crate::edit::undo(s));
        assert_eq!(overlay_history(&rt.state), 0, "one undo removes the proposal");
    }

    #[test]
    fn plugin_overlay_card_cannot_accept_edits_from_a_page_click() {
        overlay_page_click_does_not_accept("card");
    }

    #[test]
    fn plugin_overlay_squiggle_cannot_accept_edits_from_a_page_click() {
        overlay_page_click_does_not_accept("squiggle");
    }

    #[test]
    fn plugin_overlay_only_frame_is_revoked_on_page_change() {
        let mut rt = overlay_runtime(overlay_app());
        let i = overlay_install(&mut rt, "card", false);
        rt.frame(0.0);
        assert!(rt.presented("plugin-overlays-0").is_some());
        rt.update(|s, tx| {
            s.go_to_page(2, None);
            crate::plugins::poll(s, tx);
        });
        rt.frame(0.0);
        let stale_drawn = rt.presented("plugin-overlays-2").is_some();
        eprintln!("overlay-only: page={}, old_frame_present={}, overlay_drawn={stale_drawn}",
            view(&rt.state).current_page(rt.state.viewport) + 1, rt.state.plugins.entries[i].frame.is_some());
        assert!(!stale_drawn, "page one's frame must not be drawn on page three");
        assert!(rt.state.plugins.entries[i].frame.is_none(), "the old frame is revoked before reopening");
        overlay_wait(&mut rt, i);
        rt.frame(0.0);
        assert!(rt.presented("plugin-overlays-2").is_some(), "a fresh run may draw on the new page");
        assert_eq!(overlay_history(&rt.state), 0);
    }
    }

    /// The pane alone in a headless runtime, as the scroll bar tests have it.
    fn pane_rt(app: App) -> rune::Runtime<App> {
        let mut rt = rune::Runtime::new(app, |s: &App, _: &mut rune::Cx<App>| rune::col().w_full().h_full().child(pane(s, crate::chrome::kit(false), false, None)), (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.set_trackpad_momentum(View::synth_trackpad_momentum());
        rt.frame(0.0);
        rt
    }

    /// A frame, and the app's settling in it (`app::poll` glides a notch there).
    fn frame(rt: &mut rune::Runtime<App>) {
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| {
            crate::app::settle(s, tx);
        });
    }

    /// A wheel event over the pages, and the frame that takes it.
    fn wheel_at(rt: &mut rune::Runtime<App>, e: WheelEvent) {
        rt.pointer_move(400.0, 300.0);
        rt.wheel_event(e.at(400.0, 300.0));
        rt.frame(1.0 / 60.0);
    }

    fn notch(rt: &mut rune::Runtime<App>, dy: f32) {
        wheel_at(rt, WheelEvent::new(0.0, dy).notch(true));
    }

    /// #491: a notched mouse wheel glides on every platform, not only in the browser: a quarter
    /// of the way on its own frame, then a frame at a time, never past where it goes, landing
    /// exactly there and asking for no more frames.
    #[test]
    fn a_wheel_notch_glides_and_lands_exactly() {
        let mut rt = pane_rt(app([800.0, 600.0]));
        notch(&mut rt, -100.0);
        assert_eq!(view(&rt.state).scroll[1], 25.0);
        let mut ys = Vec::new();
        while view(&rt.state).notching() {
            frame(&mut rt);
            ys.push(view(&rt.state).scroll[1]);
            assert!(ys.len() < 60, "the glide never landed: {ys:?}");
        }
        assert!(ys.len() > 2 && ys.windows(2).all(|w| w[0] <= w[1]) && ys.iter().all(|y| *y <= 100.0), "{ys:?}");
        assert_eq!(view(&rt.state).scroll[1], 100.0);
    }

    /// Reduce Motion: a notch lands at once, with no frame of glide; a precision touchpad's
    /// scroll never glides.
    #[test]
    fn reduced_motion_and_a_trackpad_land_at_once() {
        let mut rt = pane_rt(app([800.0, 600.0]));
        rt.state.reduced_motion.set(true);
        notch(&mut rt, -100.0);
        assert!(!view(&rt.state).notching());
        assert_eq!(view(&rt.state).scroll[1], 100.0);
        rt.state.reduced_motion.set(false);
        wheel_at(&mut rt, WheelEvent::new(0.0, -40.0).precise(true));
        assert!(!view(&rt.state).notching());
        assert_eq!(view(&rt.state).scroll[1], 140.0);
    }

    /// #735: with `smooth-scroll` on (default) a wheel notch glides across frames; with it off,
    /// vertical and horizontal wheel notches snap to their final offset on the first tick with no
    /// remaining glide, and toggling it off mid-glide stops the active glide and syncs Rune.
    #[test]
    fn smooth_scroll_toggle_controls_wheel_glide() {
        crate::config::with_test("version = 1\n", || {
            assert!(crate::app::smooth_scroll());
            let mut rt = pane_rt(app([800.0, 600.0]));
            assert!(rt.wheel_glide());
            notch(&mut rt, -100.0);
            assert_eq!(view(&rt.state).scroll[1], 25.0);
            assert!(view(&rt.state).notching());

            // Toggling off mid-glide stops the active glide and disables Rune's wheel glide.
            rt.update(|s, tx| crate::app::set_smooth_scroll(s, false, tx));
            assert!(!view(&rt.state).notching());
            assert!(!rt.wheel_glide());
            let stopped = view(&rt.state).scroll;
            for _ in 0..5 {
                frame(&mut rt);
            }
            assert_eq!(view(&rt.state).scroll, stopped);

            // Next vertical notch snaps immediately to the full offset with zero remaining glide.
            notch(&mut rt, -100.0);
            assert!(!view(&rt.state).notching());
            assert_eq!(view(&rt.state).scroll[1], stopped[1] + 100.0);
            let after_v = view(&rt.state).scroll;
            for _ in 0..5 {
                frame(&mut rt);
            }
            assert_eq!(view(&rt.state).scroll, after_v);

            // Horizontal notch (when zoomed wider than the viewport) also snaps immediately.
            rt.state.set_zoom(3.0, None);
            rt.frame(0.0);
            let before_x = view(&rt.state).scroll[0];
            assert!(view(&rt.state).layout.width > 800.0 + 100.0);
            wheel_at(&mut rt, WheelEvent::new(-80.0, 0.0).notch(true));
            assert!(!view(&rt.state).notching());
            assert_eq!(view(&rt.state).scroll[0], before_x + 80.0);

            // Turning it back on restores gliding and Rune's wheel glide.
            rt.update(|s, tx| crate::app::set_smooth_scroll(s, true, tx));
            assert!(rt.wheel_glide());
            let before_y = view(&rt.state).scroll[1];
            notch(&mut rt, -100.0);
            assert!(view(&rt.state).notching());
            assert_eq!(view(&rt.state).scroll[1], before_y + 25.0);
        });
    }

    /// A jump to a page or a zoom while a notch glides: the view stays where they put it.
    #[test]
    fn a_jump_or_a_zoom_ends_a_glide() {
        for zoom in [false, true] {
            let mut rt = pane_rt(app([800.0, 600.0]));
            notch(&mut rt, -100.0);
            frame(&mut rt);
            if zoom { rt.state.zoom_step(true) } else { rt.state.go_to_page(9, None) }
            let at = view(&rt.state).scroll;
            for _ in 0..20 {
                frame(&mut rt);
            }
            assert!(!view(&rt.state).notching() && view(&rt.state).scroll == at, "zoom {zoom}: {at:?} became {:?}", view(&rt.state).scroll);
        }
    }

    /// Synced panes: the other follows every frame of a glide, not only where it lands.
    #[test]
    fn the_synced_pane_follows_every_frame_of_a_glide() {
        let mut s = app([800.0, 600.0]);
        let mut second = Tab::new(2, std::path::PathBuf::from("other.pdf"));
        second.doc = s.tabs[0].doc.clone();
        second.view.layout = s.tabs[0].view.layout.clone();
        (second.view.placed, second.view.viewport) = (true, s.viewport);
        s.tabs.push(second);
        crate::split::open_with(&mut s, 2);
        crate::split::arrange(&mut s);
        crate::split::toggle_sync(&mut s);
        assert!(crate::split::synced(&s) && crate::split::two(&s));
        let other = |s: &App| crate::split::other_view(s).map(|(_, v)| v.scroll[1]);
        let mut rt = rune::Runtime::new(s, crate::view, (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let from = view(&rt.state).scroll[1];
        rt.update(|s, tx| {
            s.notch(0.0, 100.0, tx.clock());
        });
        let mut frames = 0;
        while view(&rt.state).notching() {
            frame(&mut rt);
            frames += 1;
            assert_eq!(other(&rt.state), Some(view(&rt.state).scroll[1]), "frame {frames}");
            assert!(frames < 60);
        }
        assert!(frames > 2 && view(&rt.state).scroll[1] == from + 100.0, "{frames} frames from {from} to {}", view(&rt.state).scroll[1]);
    }

    /// The pane with the app's key hooks wired: presses, OS repeats and releases take the real
    /// keymap path, and the view sees the system's Reduce Motion preference.
    fn key_rt(app: App) -> rune::Runtime<App> {
        let mut rt = rune::Runtime::new(
            app,
            |s: &App, cx: &mut rune::Cx<App>| {
                s.reduced_motion.set(cx.is_reduced_motion());
                rune::col()
                    .w_full()
                    .h_full()
                    .on_key_up(crate::keymap::key_up)
                    .on_window_focus(|s: &mut App, focused: bool, tx: &mut rune::Tx| {
                        crate::keymap::alt_focus(s, focused, tx);
                        if !focused {
                            s.stop_key_scroll();
                        }
                    })
                    .child(pane(s, crate::chrome::kit(false), false, None))
            },
            (800.0, 600.0),
            rune::Env::new(false, 1.0),
        );
        rt.set_trackpad_momentum(View::synth_trackpad_momentum());
        rt.on_key = Some(crate::keymap::after);
        rt.hooks.on_key_capture = Some(crate::keymap::dispatch);
        rt.hooks.on_key_up_capture = Some(crate::keymap::key_up_capture);
        rt.hooks.on_mods = Some(|s: &mut App, m: rune::Mods, tx: &mut rune::Tx| {
            crate::keymap::alt_mods(s, m, tx);
        });
        rt.hooks.on_visibility = Some(|s: &mut App, visible: bool, _tx: &mut rune::Tx| {
            if !visible {
                s.stop_key_scroll();
                s.held = None;
                s.space = None;
            }
        });
        rt.frame(0.0);
        rt
    }

    fn key_ev(key: rune::Key, mods: rune::Mods) -> rune::KeyEvent {
        rune::KeyEvent { key, mods }
    }

    fn no_mods() -> rune::Mods {
        rune::Mods::default()
    }

    fn primary_mod() -> rune::Mods {
        if rune::KeyPlatform::current() == rune::KeyPlatform::Mac {
            rune::Mods { cmd: true, ..Default::default() }
        } else {
            rune::Mods { ctrl: true, ..Default::default() }
        }
    }

    fn key_repeat_down(rt: &mut rune::Runtime<App>) {
        let mods = no_mods();
        rt.physical_key_input(
            rune::PhysicalInput::Key {
                key: rune::PhysicalKeyCode::ArrowDown,
                mods,
                pressed: true,
                repeat: true,
                text: None,
                consumed_mods: rune::Mods::default(),
            },
            key_ev(rune::Key::Down, mods),
            None,
        );
    }

    fn synced_split_app() -> App {
        let mut s = app([800.0, 600.0]);
        let mut second = Tab::new(2, std::path::PathBuf::from("other.pdf"));
        second.doc = s.tabs[0].doc.clone();
        second.view.layout = s.tabs[0].view.layout.clone();
        (second.view.placed, second.view.viewport) = (true, s.viewport);
        s.tabs.push(second);
        crate::split::open_with(&mut s, 2);
        crate::split::arrange(&mut s);
        crate::split::toggle_sync(&mut s);
        assert!(crate::split::synced(&s) && crate::split::two(&s));
        s
    }

    /// Arrow taps and holds glide with the keyboard physics: the input frame moves at once, OS
    /// repeats keep a smooth ramp with no jump, a release glides to rest and lands exactly, and
    /// Left/Right and Page Down/Space/Shift+Space glide to their exact targets too.
    #[test]
    fn keyboard_arrow_tap_and_hold_glide_smoothly_and_stop_on_release() {
        crate::config::with_test("version = 1\n", || {
            // A tap moves on the input frame, then glides without backtracking to the line
            // target and lands on it exactly.
            let mut rt = key_rt(app([800.0, 600.0]));
            rt.key(key_ev(rune::Key::Down, no_mods()));
            frame(&mut rt);
            let first = view(&rt.state).scroll[1];
            assert!(first > 0.0 && first < 48.0, "Down moved {first} pt on its input frame");
            assert!(view(&rt.state).key_scrolling() && view(&rt.state).key_scroll_held());
            let _ = rt.key_up(key_ev(rune::Key::Down, no_mods()));
            let mut ys = vec![first];
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                let y = view(&rt.state).scroll[1];
                assert!(y >= *ys.last().unwrap(), "Down tap stepped back: {ys:?} -> {y}");
                assert!(y <= 48.0, "Down tap overshot its target: {y}");
                ys.push(y);
                assert!(ys.len() < 120, "Down tap never landed: {ys:?}");
            }
            assert!(ys.len() > 2, "Down tap did not glide across frames: {ys:?}");
            assert_eq!(view(&rt.state).scroll[1], 48.0);
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held());
            for _ in 0..3 {
                frame(&mut rt);
            }
            assert_eq!(view(&rt.state).scroll[1], 48.0);

            // Holding Down with OS repeats advances every frame, past the tap target, with
            // bounded smooth deltas (no jump on each repeat); letting go glides to rest.
            let mut rt = key_rt(app([800.0, 600.0]));
            rt.key(key_ev(rune::Key::Down, no_mods()));
            frame(&mut rt);
            let mut prev = view(&rt.state).scroll[1];
            let mut deltas = Vec::new();
            for i in 0..20 {
                if i % 2 == 0 {
                    key_repeat_down(&mut rt);
                }
                frame(&mut rt);
                let y = view(&rt.state).scroll[1];
                let d = y - prev;
                assert!(d > 0.0, "held Down stalled on frame {i}: {prev} -> {y}");
                assert!(d <= 20.0, "held Down jumped {d} pt on frame {i}");
                assert!(view(&rt.state).key_scroll_held(), "held Down stopped being held on frame {i}");
                deltas.push(d);
                prev = y;
            }
            assert!(prev > 48.0, "held Down moved only {prev} pt in 20 frames");
            for w in deltas.windows(2).skip(2) {
                assert!(w[1] >= w[0] * 0.6 && w[1] <= w[0] * 1.6 + 1.0, "sawtooth in held deltas: {deltas:?}");
            }
            let before_release = prev;
            let _ = rt.key_up(key_ev(rune::Key::Down, no_mods()));
            let mut moving = Vec::new();
            let mut target = None;
            let mut frames = 0;
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                let y = view(&rt.state).scroll[1];
                assert!(y >= prev - 1e-4, "release stepped back: {prev} -> {y}");
                let to = *target.get_or_insert_with(|| view(&rt.state).key_scroll_to().map_or(y, |t| t[1]));
                assert!(y <= to + 1e-4, "release overshot {to}: {y}");
                assert!(to > before_release, "release target {to} is behind {before_release}");
                if y > prev {
                    moving.push(y - prev);
                }
                prev = y;
                frames += 1;
                assert!(frames < 120, "release never settled");
            }
            assert!(frames > 2, "release did not glide across frames: {moving:?}");
            assert_eq!(view(&rt.state).scroll[1], target.unwrap());
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held());
            let lead = &moving[..moving.len().saturating_sub(1)];
            for w in lead.windows(2) {
                assert!(w[1] <= w[0] + 0.5, "release accelerated: {moving:?}");
            }
            for _ in 0..3 {
                frame(&mut rt);
            }
            assert_eq!(view(&rt.state).scroll[1], target.unwrap());

            // Left and Right glide a line across when the layout is wider than the viewport.
            assert!(!crate::app::arrow_key_navigation());
            let mut rt = key_rt(app([800.0, 600.0]));
            rt.update(|s, _| s.set_zoom(3.0, None));
            frame(&mut rt);
            let vw = rt.state.viewport[0];
            let width = view(&rt.state).layout.width;
            assert!(width > vw + 200.0, "zoomed layout is not wider than the viewport: {width}");
            let max_x = width - vw;
            rt.update(|s, _| {
                let (vp, scale) = (s.viewport, s.scale);
                let v = &mut s.tab_mut().expect("a tab").view;
                v.stop_scroll_motion();
                v.scroll[0] = max_x * 0.5;
                v.apply_scroll(vp, scale);
            });
            frame(&mut rt);
            let x0 = view(&rt.state).scroll[0];
            assert!(x0 > 0.0 && x0 + 96.0 < max_x, "horizontal fixture at {x0} of {max_x}");
            rt.key(key_ev(rune::Key::Right, no_mods()));
            frame(&mut rt);
            let first_x = view(&rt.state).scroll[0];
            assert!(first_x > x0 && first_x < x0 + 48.0, "Right moved {first_x} from {x0}");
            let _ = rt.key_up(key_ev(rune::Key::Right, no_mods()));
            let mut xs = vec![first_x];
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                let x = view(&rt.state).scroll[0];
                assert!(x >= *xs.last().unwrap() && x <= x0 + 48.0, "Right glide: {xs:?} -> {x}");
                xs.push(x);
                assert!(xs.len() < 120, "Right glide never landed: {xs:?}");
            }
            assert!(xs.len() > 2, "Right did not glide across frames: {xs:?}");
            assert_eq!(view(&rt.state).scroll[0], x0 + 48.0);
            rt.key(key_ev(rune::Key::Left, no_mods()));
            frame(&mut rt);
            let first_left = view(&rt.state).scroll[0];
            assert!(first_left < x0 + 48.0 && first_left > x0, "Left moved {first_left} from {}", x0 + 48.0);
            let _ = rt.key_up(key_ev(rune::Key::Left, no_mods()));
            let mut xs = vec![first_left];
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                let x = view(&rt.state).scroll[0];
                assert!(x <= *xs.last().unwrap() && x >= x0, "Left glide: {xs:?} -> {x}");
                xs.push(x);
                assert!(xs.len() < 120, "Left glide never landed: {xs:?}");
            }
            assert!(xs.len() > 2, "Left did not glide across frames: {xs:?}");
            assert_eq!(view(&rt.state).scroll[0], x0);

            // Page Down, Space and Shift+Space glide a screen and land on the exact target.
            let mut rt = key_rt(app([800.0, 600.0]));
            rt.key(key_ev(rune::Key::PageDown, no_mods()));
            frame(&mut rt);
            let first_y = view(&rt.state).scroll[1];
            assert!(first_y > 0.0 && first_y < 560.0, "Page Down moved {first_y} pt on its input frame");
            let mut ys = vec![0.0, first_y];
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                let y = view(&rt.state).scroll[1];
                assert!(y >= *ys.last().unwrap() && y <= 560.0, "Page Down glide: {ys:?} -> {y}");
                ys.push(y);
                assert!(ys.len() < 240, "Page Down never landed: {ys:?}");
            }
            assert!(ys.len() > 4, "Page Down did not glide across frames: {ys:?}");
            assert_eq!(view(&rt.state).scroll[1], 560.0);

            let mut rt = key_rt(app([800.0, 600.0]));
            let space = || key_ev(rune::Key::Text(" ".into()), no_mods());
            rt.key(space());
            frame(&mut rt);
            assert_eq!(view(&rt.state).scroll[1], 0.0, "Space moved before it was released");
            let _ = rt.key_up(space());
            frame(&mut rt);
            let first_y = view(&rt.state).scroll[1];
            assert!(first_y > 0.0 && first_y < 560.0, "Space moved {first_y} pt on its input frame");
            let mut ys = vec![0.0, first_y];
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                let y = view(&rt.state).scroll[1];
                assert!(y >= *ys.last().unwrap() && y <= 560.0, "Space glide: {ys:?} -> {y}");
                ys.push(y);
                assert!(ys.len() < 240, "Space never landed: {ys:?}");
            }
            assert!(ys.len() > 4, "Space did not glide across frames: {ys:?}");
            assert_eq!(view(&rt.state).scroll[1], 560.0);

            rt.key(key_ev(rune::Key::Text(" ".into()), rune::Mods { shift: true, ..Default::default() }));
            frame(&mut rt);
            let first_y = view(&rt.state).scroll[1];
            assert!(first_y < 560.0 && first_y > 0.0, "Shift+Space moved {first_y} pt on its input frame");
            let mut ys = vec![560.0, first_y];
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                let y = view(&rt.state).scroll[1];
                assert!(y <= *ys.last().unwrap() && y >= 0.0, "Shift+Space glide: {ys:?} -> {y}");
                ys.push(y);
                assert!(ys.len() < 240, "Shift+Space never landed: {ys:?}");
            }
            assert!(ys.len() > 4, "Shift+Space did not glide across frames: {ys:?}");
            assert_eq!(view(&rt.state).scroll[1], 0.0);

            // Fit Page: Page Down lands on the next row's top, the same offset the scroll step uses.
            let mut rt = key_rt(app([800.0, 600.0]));
            rt.state.fit(crate::tab::Fit::Page);
            frame(&mut rt);
            let expected = view(&rt.state).layout.row_tops[1] - crate::layout::GAP;
            assert!(expected > 40.0, "fit-page row step is {expected}");
            rt.key(key_ev(rune::Key::PageDown, no_mods()));
            frame(&mut rt);
            let first_y = view(&rt.state).scroll[1];
            assert!(first_y > 0.0 && first_y < expected, "fit-page Page Down moved {first_y} pt on its input frame");
            let mut ys = vec![0.0, first_y];
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                let y = view(&rt.state).scroll[1];
                assert!(y >= *ys.last().unwrap() && y <= expected, "fit-page glide: {ys:?} -> {y}");
                ys.push(y);
                assert!(ys.len() < 240, "fit-page Page Down never landed: {ys:?}");
            }
            assert!(ys.len() > 4, "fit-page Page Down did not glide across frames: {ys:?}");
            assert_eq!(view(&rt.state).scroll[1], expected);
        });
    }

    /// A held keyboard scroll stops with no further motion on blur, overlays, a page press, a
    /// zoom, a tab switch, the opposite arrow, Smooth scrolling off or Reduce Motion; with
    /// Smooth scrolling off or Reduce Motion, Down and Page Down land on the first frame.
    #[test]
    fn keyboard_scroll_stops_on_blur_overlays_and_interrupts() {
        let hold = |rt: &mut rune::Runtime<App>| {
            rt.key(key_ev(rune::Key::Down, no_mods()));
            frame(rt);
            for _ in 0..10 {
                frame(rt);
            }
            assert!(view(&rt.state).key_scrolling() && view(&rt.state).key_scroll_held(), "fixture key scroll is not held");
        };
        let stays = |rt: &mut rune::Runtime<App>| {
            let at = view(&rt.state).scroll;
            for _ in 0..4 {
                frame(rt);
            }
            assert_eq!(view(&rt.state).scroll, at, "keyboard scroll kept moving after the interrupt");
        };

        crate::config::with_test("version = 1\n", || {
            // Window blur.
            let mut rt = key_rt(app([800.0, 600.0]));
            hold(&mut rt);
            rt.window_focus(false);
            frame(&mut rt);
            assert!(!rt.state.window_focused, "blur did not reach the app");
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "blur left key scrolling active");
            stays(&mut rt);

            // Opening Find from the keyboard.
            let mut rt = key_rt(app([800.0, 600.0]));
            hold(&mut rt);
            rt.key(key_ev(rune::Key::Text("f".into()), primary_mod()));
            frame(&mut rt);
            assert!(rt.state.search_open, "the Find shortcut did not open Find");
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "Find left key scrolling active");
            stays(&mut rt);

            // Opening the command palette.
            let mut rt = key_rt(app([800.0, 600.0]));
            hold(&mut rt);
            rt.update(crate::palette::open);
            frame(&mut rt);
            assert!(rt.state.palette.open, "the command palette did not open");
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "the command palette left key scrolling active");
            stays(&mut rt);

            // Opening Settings.
            let mut rt = key_rt(app([800.0, 600.0]));
            hold(&mut rt);
            rt.update(crate::settings::open);
            frame(&mut rt);
            assert!(rt.state.settings.open, "Settings did not open");
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "Settings left key scrolling active");
            stays(&mut rt);

            // A pointer press on the page.
            let mut rt = key_rt(app([800.0, 600.0]));
            hold(&mut rt);
            rt.pointer_move(400.0, 300.0);
            rt.pointer_down(400.0, 300.0);
            frame(&mut rt);
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "a page press left key scrolling active");
            rt.pointer_up(400.0, 300.0);
            stays(&mut rt);

            // Zooming.
            let mut rt = key_rt(app([800.0, 600.0]));
            hold(&mut rt);
            rt.update(|s, _| s.set_zoom(2.0, None));
            frame(&mut rt);
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "zoom left key scrolling active");
            stays(&mut rt);

            // Switching tabs.
            let mut s = app([800.0, 600.0]);
            let mut second = Tab::new(2, std::path::PathBuf::from("other.pdf"));
            second.doc = s.tabs[0].doc.clone();
            second.view.layout = s.tabs[0].view.layout.clone();
            (second.view.placed, second.view.viewport) = (true, s.viewport);
            s.tabs.push(second);
            let mut rt = key_rt(s);
            hold(&mut rt);
            let first = view(&rt.state).scroll;
            rt.update(|s, _| s.activate(1));
            frame(&mut rt);
            assert_eq!(rt.state.active, 1);
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "switching tabs left key scrolling active");
            assert!(!rt.state.tabs[0].view.key_scrolling() && !rt.state.tabs[0].view.key_scroll_held(), "the hidden tab kept key scrolling");
            stays(&mut rt);
            assert_eq!(rt.state.tabs[0].view.scroll, first);

            // The opposite arrow reverses from the current position at once.
            let mut rt = key_rt(app([800.0, 600.0]));
            hold(&mut rt);
            let at = view(&rt.state).scroll[1];
            rt.key(key_ev(rune::Key::Up, no_mods()));
            rt.frame(0.0);
            rt.update(|s, tx| {
                crate::app::settle(s, tx);
            });
            let reversed = view(&rt.state).scroll[1];
            assert!(reversed < at, "Up did not reverse immediately: {reversed} >= {at}");
            assert!(view(&rt.state).key_scroll_held(), "Up did not take over the hold");
            assert!(view(&rt.state).key_scroll_to().unwrap()[1] <= at - 47.0, "Up target did not move back a line from {at}");
            let _ = rt.key_up(key_ev(rune::Key::Up, no_mods()));
            let mut prev = reversed;
            let mut frames = 0;
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                let y = view(&rt.state).scroll[1];
                assert!(y <= prev + 1e-4, "Up reversed back downward: {prev} -> {y}");
                prev = y;
                frames += 1;
                assert!(frames < 120, "reversed hold never settled");
            }
            assert!(!view(&rt.state).key_scrolling());
            assert!(view(&rt.state).scroll[1] < at, "reversed hold did not land behind {at}");

            // Turning Smooth scrolling off mid-hold stops it cleanly.
            let mut rt = key_rt(app([800.0, 600.0]));
            hold(&mut rt);
            rt.update(|s, tx| crate::app::set_smooth_scroll(s, false, tx));
            frame(&mut rt);
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "smooth-scroll off left key scrolling active");
            stays(&mut rt);
            rt.update(|s, tx| crate::app::set_smooth_scroll(s, true, tx));

            // Reduce Motion arriving mid-hold stops it cleanly.
            let mut rt = key_rt(app([800.0, 600.0]));
            hold(&mut rt);
            rt.set_system_reduced_motion(true);
            frame(&mut rt);
            assert!(rt.state.reduced_motion.get(), "the view did not see Reduce Motion");
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "Reduce Motion left key scrolling active");
            stays(&mut rt);
        });

        // With Smooth scrolling off, Down and Page Down land at once, with no glide.
        crate::config::with_test("version = 1\nsmooth-scroll = false\n", || {
            let mut rt = key_rt(app([800.0, 600.0]));
            rt.key(key_ev(rune::Key::Down, no_mods()));
            frame(&mut rt);
            assert_eq!(view(&rt.state).scroll[1], 48.0);
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "Down glided with smooth scroll off");
            let _ = rt.key_up(key_ev(rune::Key::Down, no_mods()));
            frame(&mut rt);
            assert_eq!(view(&rt.state).scroll[1], 48.0);
            rt.key(key_ev(rune::Key::PageDown, no_mods()));
            frame(&mut rt);
            assert_eq!(view(&rt.state).scroll[1], 48.0 + 560.0);
            assert!(!view(&rt.state).key_scrolling(), "Page Down glided with smooth scroll off");
        });

        // Under Reduce Motion, Down and Page Down land at once as well.
        crate::config::with_test("version = 1\n", || {
            let mut rt = key_rt(app([800.0, 600.0]));
            rt.set_system_reduced_motion(true);
            frame(&mut rt);
            assert!(rt.state.reduced_motion.get(), "the view did not see Reduce Motion");
            rt.key(key_ev(rune::Key::Down, no_mods()));
            frame(&mut rt);
            assert_eq!(view(&rt.state).scroll[1], 48.0);
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "Down glided under Reduce Motion");
            let _ = rt.key_up(key_ev(rune::Key::Down, no_mods()));
            frame(&mut rt);
            assert_eq!(view(&rt.state).scroll[1], 48.0);
            rt.key(key_ev(rune::Key::PageDown, no_mods()));
            frame(&mut rt);
            assert_eq!(view(&rt.state).scroll[1], 48.0 + 560.0);
            assert!(!view(&rt.state).key_scrolling(), "Page Down glided under Reduce Motion");
        });
    }

    /// Synced panes follow every frame of a held-then-released arrow scroll and a Page Down glide.
    #[test]
    fn keyboard_scroll_syncs_split_pane_every_frame() {
        crate::config::with_test("version = 1\n", || {
            let other = |s: &App| crate::split::other_view(s).map(|(_, v)| v.scroll[1]);
            let split_rt = || {
                let mut rt = rune::Runtime::new(synced_split_app(), crate::view, (800.0, 600.0), rune::Env::new(false, 1.0));
                rt.on_key = Some(crate::keymap::after);
                rt.hooks.on_key_capture = Some(crate::keymap::dispatch);
                rt.hooks.on_key_up_capture = Some(crate::keymap::key_up_capture);
                rt.frame(0.0);
                rt
            };
            let mut rt = split_rt();
            rt.key(key_ev(rune::Key::Down, no_mods()));
            frame(&mut rt);
            let start = view(&rt.state).scroll[1];
            let mut held_frames = 0;
            for _ in 0..8 {
                frame(&mut rt);
                held_frames += 1;
                assert!(view(&rt.state).key_scroll_held(), "held frame {held_frames} lost the hold");
                assert_eq!(other(&rt.state), Some(view(&rt.state).scroll[1]), "held frame {held_frames}");
                assert!(other(&rt.state).unwrap() > start, "held frame {held_frames} did not move");
            }
            let _ = rt.key_up(key_ev(rune::Key::Down, no_mods()));
            let mut glide_frames = 0;
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                glide_frames += 1;
                assert_eq!(other(&rt.state), Some(view(&rt.state).scroll[1]), "release frame {glide_frames}");
                assert!(glide_frames < 120, "released hold never settled");
            }
            assert!(glide_frames > 2, "released hold did not glide across frames: {glide_frames}");
            assert!(view(&rt.state).scroll[1] > start + 48.0, "held Down moved too little: {} from {start}", view(&rt.state).scroll[1]);

            let mut rt = split_rt();
            let from = view(&rt.state).scroll[1];
            rt.key(key_ev(rune::Key::PageDown, no_mods()));
            frame(&mut rt);
            let mut frames = 0;
            while view(&rt.state).key_scrolling() {
                frame(&mut rt);
                frames += 1;
                assert_eq!(other(&rt.state), Some(view(&rt.state).scroll[1]), "page frame {frames}");
                assert!(frames < 120, "Page Down never settled");
            }
            assert!(frames > 2, "Page Down did not glide across frames: {frames}");
            assert!(view(&rt.state).scroll[1] > from, "Page Down did not move");
        });
    }

    /// A focused text field keeps the arrows: Down and Up never move the page or start key scrolling.
    #[test]
    fn keyboard_scroll_does_not_hijack_focused_inputs() {
        crate::config::with_test("version = 1\n", || {
            let mut rt = key_rt(app([800.0, 600.0]));
            rt.update(|s, _| {
                let _ = s.scroll_by(0.0, 200.0);
            });
            frame(&mut rt);
            let at = view(&rt.state).scroll[1];
            assert!(at > 48.0, "fixture is not scrolled off the top: {at}");
            rt.key(key_ev(rune::Key::Text("f".into()), primary_mod()));
            frame(&mut rt);
            assert!(rt.state.search_open, "the Find shortcut did not open Find");
            rt.key(key_ev(rune::Key::Text("a".into()), no_mods()));
            frame(&mut rt);
            assert_eq!(rt.state.search_edit.text, "a", "the Find field does not have the keys");
            assert_eq!(view(&rt.state).scroll[1], at);
            for (what, key) in [
                ("Down", rune::Key::Down),
                ("Up", rune::Key::Up),
                ("PageDown", rune::Key::PageDown),
                ("PageUp", rune::Key::PageUp),
            ] {
                rt.key(key_ev(key.clone(), no_mods()));
                frame(&mut rt);
                assert_eq!(view(&rt.state).scroll[1], at, "{what} while Find is focused moved the page");
                assert!(!view(&rt.state).key_scrolling(), "{what} while Find is focused started key scrolling");
                let _ = rt.key_up(key_ev(key, no_mods()));
                frame(&mut rt);
                assert!(!view(&rt.state).key_scrolling());
            }
        });
    }

    /// Grid view glides full screens on Page Down, Shift/non-ASCII rebound chords release cleanly,
    /// hide-without-blur stops held scroll immediately, and `go_to_hit` stops in-flight scroll
    /// even when the hit is already inside the viewport.
    #[test]
    fn keyboard_scroll_grid_rebound_visibility_and_search_hit_safety() {
        // 1. Page Grid: Page Down glides the full screen (not truncated to a single lead frame).
        crate::config::with_test("version = 1\n", || {
            let mut s = app([800.0, 600.0]);
            // Give the fixture enough pages that a 4-up grid overflows vertically.
            let pages = std::sync::Arc::new(vec![reader_core::Size::new(612.0, 792.0); 40]);
            let vp = s.viewport;
            s.tab_mut().unwrap().view.layout = crate::layout::Layout::new(pages, 1.0, vp, 1.0);
            crate::arrange::toggle_grid(&mut s);
            assert!(crate::arrange::grid(&s), "fixture did not enter grid view");
            let mut rt = key_rt(s);
            let max_y = (view(&rt.state).layout.height - rt.state.viewport[1]).max(0.0);
            assert!(max_y > 600.0, "grid fixture too short: max_y={max_y}");
            let expected = (rt.state.viewport[1] - 40.0).min(max_y);
            rt.key(key_ev(rune::Key::PageDown, no_mods()));
            frame(&mut rt);
            let mut steps = 0;
            while view(&rt.state).key_scrolling() && steps < 240 {
                frame(&mut rt);
                steps += 1;
            }
            assert!(!view(&rt.state).key_scrolling(), "grid Page Down never settled");
            assert!((view(&rt.state).scroll[1] - expected).abs() <= 1.0, "grid Page Down landed at {}, expected {expected}", view(&rt.state).scroll[1]);
        });

        // 2. Rebound Shift+Down releases when Shift comes up, and rebound non-ASCII key releases
        //    even when Shift changes its case before key-up.
        crate::keymap::with_test_keymap("version = 1\n[shortcuts]\nscroll-down = \"shift+down\"\nscroll-up = \"ö\"\n", || {
            let mut rt = key_rt(app([800.0, 600.0]));
            let shift = rune::Mods { shift: true, ..Default::default() };
            rt.key(key_ev(rune::Key::Down, shift));
            frame(&mut rt);
            assert!(view(&rt.state).key_scroll_held(), "Shift+Down did not start hold");
            // Releasing Shift while Down is still physically down must release the hold.
            rt.update(|s, tx| crate::keymap::alt_mods(s, no_mods(), tx));
            frame(&mut rt);
            assert!(!view(&rt.state).key_scroll_held(), "releasing Shift left Shift+Down stuck held");
            let mut steps = 0;
            while view(&rt.state).key_scrolling() && steps < 180 {
                frame(&mut rt);
                steps += 1;
            }
            assert!(!view(&rt.state).key_scrolling(), "Shift+Down did not settle after Shift up");

            // Non-ASCII rebound key: hold 'ö', release uppercase 'Ö' (no modifiers event).
            rt.update(|s, _| {
                let _ = s.scroll_by(0.0, 300.0);
            });
            frame(&mut rt);
            rt.key(key_ev(rune::Key::Text("ö".into()), no_mods()));
            frame(&mut rt);
            assert!(view(&rt.state).key_scroll_held(), "rebound non-ASCII key did not start hold");
            let _ = rt.key_up(key_ev(rune::Key::Text("Ö".into()), rune::Mods { shift: true, ..Default::default() }));
            frame(&mut rt);
            assert!(!view(&rt.state).key_scroll_held(), "non-ASCII key-up with shifted case left hold stuck");
        });

        // 3. Hide without blur (`set_live_visible(false)`) stops held keyboard scrolling immediately.
        crate::config::with_test("version = 1\n", || {
            let mut rt = key_rt(app([800.0, 600.0]));
            rt.key(key_ev(rune::Key::Down, no_mods()));
            for _ in 0..5 {
                frame(&mut rt);
            }
            assert!(view(&rt.state).key_scroll_held());
            rt.set_live_visible(false);
            frame(&mut rt);
            assert!(!view(&rt.state).key_scrolling() && !view(&rt.state).key_scroll_held(), "hide-without-blur left key scroll active");
        });

        // 4. `go_to_hit` stops an in-flight keyboard scroll even when the match is already visible.
        crate::config::with_test("version = 1\n", || {
            let mut rt = key_rt(app([800.0, 600.0]));
            rt.key(key_ev(rune::Key::PageDown, no_mods()));
            frame(&mut rt);
            assert!(view(&rt.state).key_scrolling());
            rt.update(|s, _| {
                let tab = s.tab_mut().unwrap();
                tab.search.pages.insert(0, 1);
                tab.search.resolved.insert(
                    0,
                    vec![reader_core::SearchHit {
                        page: 0,
                        rects: vec![reader_core::Rect { x0: 10.0, y0: 10.0, x1: 60.0, y1: 30.0 }],
                        start: 0,
                        end: 1,
                    }],
                );
                s.go_to_hit(0, 0);
            });
            assert!(!view(&rt.state).key_scrolling(), "go_to_hit on an in-viewport match left key scroll running");
        });
    }

    /// #707 repro: slow touchpad deltas smaller than half a device pixel must accumulate rather
    /// than stalling at zero and jumping only when a larger delta arrives.
    #[test]
    fn subpixel_touchpad_deltas_accumulate_without_stalling() {
        let mut rt = pane_rt(app([800.0, 600.0]));
        for i in 0..40 {
            let phase = if i == 0 { GesturePhase::Began } else { GesturePhase::Moved };
            wheel_at(&mut rt, WheelEvent::new(0.0, -0.35).precise(true).phase(phase));
        }
        wheel_at(&mut rt, WheelEvent::new(0.0, 0.0).precise(true).phase(GesturePhase::Ended));
        let y = view(&rt.state).scroll[1];
        assert!((y - 14.0).abs() <= 1.0, "expected ~14.0 pt from 40 x 0.35 pt touchpad events, got {y}");
    }

    /// #1290: on a touchscreen one finger selected text and never scrolled. It now scrolls the pages
    /// 1:1 and coasts, leaving what's selected; held on a word it selects from there and opens the
    /// selection's menu. A mouse's drag still selects, and a text mark that's on keeps the finger.
    #[test]
    fn issue_1290_one_finger_scrolls_and_a_hold_selects() {
        use rune::TouchPhase::{Ended, Moved, Started};
        let fresh = || {
            let mut s = readable_preview_app();
            (s.viewport, s.canvas) = ([800.0, 600.0], [800.0, 600.0]);
            // The second page, which has the text, from the middle of the window.
            let v = &mut s.tab_mut().unwrap().view;
            v.scroll = [0.0, v.layout.tops[1] - 300.0];
            v.apply_scroll([800.0, 600.0], 1.0);
            pane_rt(s)
        };
        let from = view(&fresh().state).scroll[1];
        // The middle of a character near the start of the text's first line, and one later in it.
        let words = |s: &App| {
            let t = s.tab().unwrap();
            let tp = t.doc.as_ref().unwrap().text_page(1).unwrap();
            let line = tp.lines[0].chars.clone();
            [line.start + 1, line.end - 2].map(|i| {
                let c = tp.chars[i].quad.bbox();
                let at = t.view.layout.to_view(1, Point::new((c.x0 + c.x1) / 2.0, (c.y0 + c.y1) / 2.0));
                (at.x - t.view.scroll[0], at.y - t.view.scroll[1])
            })
        };
        let text = |s: &App| {
            let t = s.tab().unwrap();
            t.view.selection.and_then(|sel| t.doc.as_ref().unwrap().selection_text(&sel).ok()).unwrap_or_default()
        };
        let drag = |rt: &mut rune::Runtime<App>, x: f32, y: f32, rest: f64| {
            rt.touch(1, Started, x, y, 0.0);
            frame(rt);
            for i in 1..=10 {
                rt.touch(1, Moved, x, y - 10.0 * i as f32, 0.016 * f64::from(i));
                frame(rt);
            }
            rt.touch(1, Ended, x, y - 100.0, 0.16 + rest);
            rt.frame(0.0);
        };

        let mut rt = fresh();
        let [(x, y), (x2, y2)] = words(&rt.state);
        drag(&mut rt, x, y, 0.5);
        assert!((view(&rt.state).scroll[1] - from - 100.0).abs() <= 1.0, "{:?}", view(&rt.state).scroll);
        assert!(view(&rt.state).selection.is_none() && !view(&rt.state).coasting());

        let mut rt = fresh();
        drag(&mut rt, x, y, 0.0);
        assert!(view(&rt.state).coasting());
        let mut frames = 0;
        while view(&rt.state).coasting() {
            frame(&mut rt);
            frames += 1;
            assert!(frames < 600, "the coast never landed");
        }
        assert!(view(&rt.state).scroll[1] > from + 150.0);

        let mut rt = fresh();
        rt.touch(1, Started, x, y, 0.0);
        for _ in 0..40 {
            frame(&mut rt);
        }
        let word = text(&rt.state);
        assert!(!word.is_empty() && !word.contains(' '), "{word:?}");
        rt.touch(1, Moved, x2, y2, 0.8);
        frame(&mut rt);
        rt.touch(1, Ended, x2, y2, 0.9);
        frame(&mut rt);
        let held = text(&rt.state);
        assert!(held.starts_with(&word) && held.len() > word.len(), "{held:?}");
        assert!(rt.state.own_menu.is_some());
        assert_eq!(view(&rt.state).scroll[1], from);

        // Off the text a hold is still the right-click it was, its menu there after the lift.
        let mut rt = fresh();
        rt.touch(1, Started, x, 150.0, 0.0);
        for _ in 0..40 {
            frame(&mut rt);
        }
        assert!(rt.state.own_menu.is_some() && view(&rt.state).selection.is_none());
        rt.touch(1, Ended, x, 150.0, 0.8);
        frame(&mut rt);
        assert!(rt.state.own_menu.is_some());

        let mut rt = fresh();
        rt.pointer_down(x, y);
        frame(&mut rt);
        rt.pointer_move(x2, y2);
        frame(&mut rt);
        rt.pointer_up(x2, y2);
        frame(&mut rt);
        assert!(!text(&rt.state).is_empty());
        assert_eq!(view(&rt.state).scroll[1], from);
        let selected = view(&rt.state).selection;
        drag(&mut rt, x, y, 0.5);
        assert_eq!(view(&rt.state).selection, selected, "a finger's scroll keeps the selection");

        let mut rt = fresh();
        rt.state.edit.mk.tool = crate::edit::markup::Tool::Highlight;
        rt.touch(1, Started, x, y, 0.0);
        frame(&mut rt);
        rt.touch(1, Moved, x2, y2, 0.1);
        frame(&mut rt);
        assert!(!text(&rt.state).is_empty());
        assert_eq!(view(&rt.state).scroll[1], from);
    }

    /// #707: a phased Linux/BSD Wayland touchpad flick (Began -> Moved -> Ended with
    /// momentum == false) coasts smoothly after finger lift and lands cleanly.
    #[test]
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn linux_touchpad_flick_coasts_smoothly_after_finger_lift() {
        let mut rt = pane_rt(app([800.0, 600.0]));
        wheel_at(&mut rt, WheelEvent::new(0.0, -24.0).precise(true).phase(GesturePhase::Began));
        wheel_at(&mut rt, WheelEvent::new(0.0, -28.0).precise(true).phase(GesturePhase::Moved));
        wheel_at(&mut rt, WheelEvent::new(0.0, -30.0).precise(true).phase(GesturePhase::Moved));
        wheel_at(&mut rt, WheelEvent::new(0.0, 0.0).precise(true).phase(GesturePhase::Ended));
        assert!(view(&rt.state).coasting());
        let at_lift = view(&rt.state).scroll[1];
        let mut ys = Vec::new();
        while view(&rt.state).coasting() {
            frame(&mut rt);
            ys.push(view(&rt.state).scroll[1]);
            assert!(ys.len() < 400, "touchpad coast never landed");
        }
        let end = *ys.last().unwrap();
        assert!(ys.len() > 20 && ys.windows(2).all(|w| w[0] <= w[1]), "{ys:?}");
        assert!(end > at_lift + 100.0, "expected smooth post-lift coast beyond {at_lift}, got {end}");
    }

    /// #707: Linux/BSD touchpad coasting respects Reduce Motion and cancels immediately on new
    /// touch (Began), press, jump, or zoom.
    #[test]
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn linux_touchpad_coast_respects_reduce_motion_and_cancels() {
        // Reduce Motion prevents coasting from starting.
        let mut rt = pane_rt(app([800.0, 600.0]));
        rt.state.reduced_motion.set(true);
        wheel_at(&mut rt, WheelEvent::new(0.0, -24.0).precise(true).phase(GesturePhase::Began));
        wheel_at(&mut rt, WheelEvent::new(0.0, -28.0).precise(true).phase(GesturePhase::Moved));
        wheel_at(&mut rt, WheelEvent::new(0.0, 0.0).precise(true).phase(GesturePhase::Ended));
        assert!(!view(&rt.state).coasting());
        let at = view(&rt.state).scroll[1];
        for _ in 0..10 {
            frame(&mut rt);
        }
        assert_eq!(view(&rt.state).scroll[1], at);

        // Cancellation mid-coast: touch Began, press, jump, zoom.
        for kind in ["began", "press", "jump", "zoom"] {
            let mut rt = pane_rt(app([800.0, 600.0]));
            wheel_at(&mut rt, WheelEvent::new(0.0, -30.0).precise(true).phase(GesturePhase::Began));
            wheel_at(&mut rt, WheelEvent::new(0.0, -30.0).precise(true).phase(GesturePhase::Moved));
            wheel_at(&mut rt, WheelEvent::new(0.0, 0.0).precise(true).phase(GesturePhase::Ended));
            assert!(view(&rt.state).coasting(), "{kind}: should start coasting");
            frame(&mut rt);
            match kind {
                "began" => wheel_at(&mut rt, WheelEvent::new(0.0, 0.0).precise(true).phase(GesturePhase::Began)),
                "press" => crate::split::pressed(&mut rt.state, None),
                "jump" => rt.state.go_to_page(9, None),
                "zoom" => rt.state.zoom_step(true),
                _ => unreachable!(),
            }
            let settled = view(&rt.state).scroll;
            assert!(!view(&rt.state).coasting(), "{kind}: coast should have stopped");
            for _ in 0..10 {
                frame(&mut rt);
            }
            assert_eq!(view(&rt.state).scroll, settled, "{kind}: scroll moved after cancel");
        }
    }

    /// #707: synced split panes follow every frame of Linux/BSD touchpad momentum coasting.
    #[test]
    #[cfg(all(unix, not(target_os = "macos"), not(target_os = "ios"), not(target_os = "android")))]
    fn linux_touchpad_coast_syncs_split_pane_every_frame() {
        let mut s = app([800.0, 600.0]);
        let mut second = Tab::new(2, std::path::PathBuf::from("other.pdf"));
        second.doc = s.tabs[0].doc.clone();
        second.view.layout = s.tabs[0].view.layout.clone();
        (second.view.placed, second.view.viewport) = (true, s.viewport);
        s.tabs.push(second);
        crate::split::open_with(&mut s, 2);
        crate::split::arrange(&mut s);
        crate::split::toggle_sync(&mut s);
        assert!(crate::split::synced(&s) && crate::split::two(&s));
        let other = |s: &App| crate::split::other_view(s).map(|(_, v)| v.scroll[1]);
        let mut rt = rune::Runtime::new(s, crate::view, (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        for (dy, phase) in [(-24.0, GesturePhase::Began), (-28.0, GesturePhase::Moved), (-30.0, GesturePhase::Moved), (0.0, GesturePhase::Ended)] {
            rt.update(|s, tx| {
                s.wheel(&WheelEvent::new(0.0, dy).precise(true).phase(phase).time(Some(tx.clock())), 0.0, -dy, tx.clock());
            });
            rt.frame(1.0 / 60.0);
        }
        assert!(view(&rt.state).coasting());
        let mut frames = 0;
        while view(&rt.state).coasting() {
            frame(&mut rt);
            frames += 1;
            assert_eq!(other(&rt.state), Some(view(&rt.state).scroll[1]), "coast frame {frames}");
            assert!(frames < 400);
        }
        assert!(frames > 20, "expected multi-frame synced coast, got {frames}");
    }

    /// Native OS momentum streams (macOS AppKit / Windows DirectManipulation) pass through 1:1
    /// and never trigger a second synthetic coast.
    #[test]
    fn native_momentum_events_never_trigger_double_coast() {
        let mut rt = pane_rt(app([800.0, 600.0]));
        wheel_at(&mut rt, WheelEvent::new(0.0, -24.0).precise(true).phase(GesturePhase::Began));
        wheel_at(&mut rt, WheelEvent::new(0.0, -28.0).precise(true).phase(GesturePhase::Moved));
        wheel_at(&mut rt, WheelEvent::new(0.0, -20.0).precise(true).phase(GesturePhase::Moved).momentum(true));
        wheel_at(&mut rt, WheelEvent::new(0.0, 0.0).precise(true).phase(GesturePhase::Ended).momentum(true));
        assert!(!view(&rt.state).coasting());
        let at = view(&rt.state).scroll[1];
        assert_eq!(at, 72.0);
        for _ in 0..10 {
            frame(&mut rt);
        }
        assert_eq!(view(&rt.state).scroll[1], at);
    }

    /// #793: multi-page selection in grid view renders a visible, non-overlapping selection ring
    /// and tint over every selected page (not only the current page), across grid column counts,
    /// light/dark appearances, and unfocused windows.
    #[test]
    fn grid_multi_page_selection_highlights_every_selected_page() {
        for (dark, per_row) in [(true, 4u8), (false, 4), (true, 8), (false, 16)] {
            let mut s = app([1180.0, 860.0]);
            crate::arrange::set(&mut s, per_row);
            s.tab_mut().unwrap().view.flips.clear();
            let mut rt = rune::Runtime::new(
                s,
                |s: &App, cx: &mut rune::Cx<App>| {
                    let dark = cx.system_dark();
                    rune::col().w_full().h_full().child(pane(s, crate::chrome::kit(dark), dark, None))
                },
                (1180.0, 860.0),
                rune::Env::new(dark, 1.0),
            );
            rt.set_system_reduced_motion(true);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);

            let click_page = |rt: &mut rune::Runtime<App>, p: usize, mods: rune::Mods| {
                let (x, y) = rt.find(&format!("page-{p}")).unwrap_or_else(|| panic!("page-{p} visible in {per_row}-up grid"));
                rt.physical_with_fallback(rune::PhysicalInput::Modifiers(mods), None);
                rt.pointer_down(x, y);
                rt.pointer_up(x, y);
                rt.physical_with_fallback(rune::PhysicalInput::Modifiers(rune::Mods::default()), None);
                rt.frame(1.0 / 60.0);
            };

            // Click page 0, then Shift+click page 3 -> pages 0..=3 selected, current = 3.
            click_page(&mut rt, 0, rune::Mods::default());
            rt.frame(1.0);
            click_page(&mut rt, 3, rune::Mods { shift: true, ..rune::Mods::default() });
            let selected: Vec<usize> = rt.state.tab().unwrap().edit.selected.iter().copied().collect();
            assert_eq!(selected, vec![0, 1, 2, 3], "multi-page selection registered");
            assert_eq!(crate::edit::page_commands::count(&rt.state), 4);

            let elems = rt.elements();
            let mut sel_rects = Vec::new();
            for p in 0..=3 {
                let key = format!("sel-{p}");
                let page_seg = format!("page-{p}");
                let sel = elems
                    .iter()
                    .find(|e| e.key.as_deref() == Some(key.as_str()))
                    .unwrap_or_else(|| panic!("{key} missing in dark={dark} {per_row}-up grid"));
                assert!(
                    sel.path.split('/').any(|seg| seg == page_seg),
                    "{key} must paint inside {page_seg} (above page paper/bitmap), got path {}",
                    sel.path
                );
                let border = sel.border_color.unwrap_or_else(|| panic!("{key} missing visible border color"));
                assert!(border.a > 0.5, "{key} border must be clearly visible, got {:?}", border);
                let fill = sel.fill;
                assert!(fill.a > 0.05, "{key} fill must be visible, got {:?}", fill);
                sel_rects.push(sel.rect);
            }
            for w in sel_rects.windows(2) {
                let right0 = w[0][0] + w[0][2];
                let left1 = w[1][0];
                assert!(right0 <= left1 + 0.5, "adjacent selection highlights overlap: {right0} > {left1} in {per_row}-up");
            }
            assert!(elems.iter().all(|e| e.key.as_deref() != Some("sel-4")), "unselected page 4 must not have sel-4");

            // Cmd+click toggles page 1 off, leaving {0, 2, 3}.
            click_page(&mut rt, 1, rune::Mods { cmd: true, ..rune::Mods::default() });
            let selected: Vec<usize> = rt.state.tab().unwrap().edit.selected.iter().copied().collect();
            assert_eq!(selected, vec![0, 2, 3]);
            let elems = rt.elements();
            if let Some(stale) = elems.iter().find(|e| e.key.as_deref() == Some("sel-1")) {
                panic!("stale sel-1 after Cmd+click deselect: path={} visible={:?} exiting={} opacity={} rect={:?}", stale.path, stale.visible, stale.exiting, stale.opacity, stale.rect);
            }
            for p in [0, 2, 3] {
                assert!(elems.iter().any(|e| e.key.as_deref() == Some(&format!("sel-{p}"))));
            }

            // Unfocused window turns selection grey, and regaining focus restores the active accent.
            let active_border = elems.iter().find(|e| e.key.as_deref() == Some("sel-0")).unwrap().border_color.expect("active border");
            rt.state.window_focused = false;
            rt.invalidate();
            rt.frame(1.0 / 60.0);
            let inactive_border = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sel-0")).unwrap().border_color.expect("inactive border");
            assert!(inactive_border.a > 0.5);
            assert_ne!(inactive_border, active_border, "inactive window selection should turn grey");
        }

        // Verify real window_focus(false -> true) through crate::view repaints sel-0 back to the
        // active accent even when a routed modifier event precedes WindowFocus(true) in the frame.
        let mut s = app([1180.0, 860.0]);
        crate::arrange::set(&mut s, 4);
        s.tab_mut().unwrap().view.flips.clear();
        s.tab_mut().unwrap().edit.selected = [0, 1].into();
        let mut rt = rune::Runtime::new(s, crate::view, (1180.0, 860.0), rune::Env::new(true, 1.0));
        rt.set_system_reduced_motion(true);
        rt.frame(0.0);
        rt.frame(1.0 / 60.0);
        let active = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sel-0")).unwrap().border_color.expect("active");
        rt.window_focus(false);
        rt.frame(1.0 / 60.0);
        let inactive = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sel-0")).unwrap().border_color.expect("inactive");
        assert_ne!(inactive, active, "window_focus(false) turns grid selection grey");
        rt.physical_with_fallback(rune::PhysicalInput::Modifiers(rune::Mods::default()), None);
        rt.window_focus(true);
        rt.frame(1.0 / 60.0);
        let restored = rt.elements().into_iter().find(|e| e.key.as_deref() == Some("sel-0")).unwrap().border_color.expect("restored");
        assert_eq!(restored, active, "window_focus(true) must restore active accent without stalling on live_only");
    }

    fn empty_start_app() -> App {
        let mut s = crate::app::init_headless();
        s.tabs.clear();
        s.active = 0;
        s.next_id = 1;
        (s.viewport, s.canvas, s.scale) = ([800.0, 600.0], [800.0, 600.0], 1.0);
        s.new_start_tab(None);
        assert!(s.tab().is_some_and(|t| t.start && t.doc.is_none() && t.view.layout.is_empty()));
        s
    }

    fn presented_center(rt: &rune::Runtime<App>, key: &str) -> (f32, f32) {
        let (r, _) = rt.presented(key).unwrap_or_else(|| panic!("missing presented element {key}"));
        (r[0] + r[2] * 0.5, r[1] + r[3] * 0.5)
    }

    fn secondary_click(rt: &mut rune::Runtime<App>, x: f32, y: f32) {
        rt.button_down(x, y, PointerButton::Secondary);
        rt.frame(1.0 / 60.0);
        rt.button_up(x, y, PointerButton::Secondary);
        rt.frame(1.0 / 60.0);
    }

    /// #813: right-clicking an empty Start tab used to index the zero-page layout and panic.
    #[test]
    fn issue_813_right_click_empty_start_tab_does_not_panic() {
        let mut rt = rune::Runtime::new(empty_start_app(), crate::view, (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let (x, y) = presented_center(&rt, "canvas");
        secondary_click(&mut rt, x, y);
        assert!(rt.state.own_menu.is_none());

        // A tab still loading its document has no layout either.
        let mut s = empty_start_app();
        s.tabs.push(Tab::new(2, std::path::PathBuf::from("loading.pdf")));
        s.active = 1;
        assert!(s.tab().is_some_and(|t| !t.start && t.doc.is_none() && t.view.layout.is_empty()));
        let mut rt = rune::Runtime::new(s, crate::view, (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let (x, y) = presented_center(&rt, "canvas");
        secondary_click(&mut rt, x, y);
        assert!(rt.state.own_menu.is_none());

        // An error tab with its document still held must not open the page menu either.
        let mut s = crate::app::init_headless();
        s.tabs.clear();
        s.sidebar = false;
        s.split = None;
        (s.viewport, s.canvas, s.scale) = ([800.0, 600.0], [800.0, 600.0], 1.0);
        let doc = reader_core::Document::from_bytes(pdf(20), None).expect("open the 20-page pdf");
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        let mut tab = Tab::new(1, std::path::PathBuf::from("broken.pdf"));
        tab.doc = Some(doc);
        tab.error = Some("broken".to_string());
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, [800.0, 600.0], 1.0);
        (tab.view.placed, tab.view.viewport) = (true, [800.0, 600.0]);
        tab.view.apply_scroll([800.0, 600.0], 1.0);
        s.tabs = vec![tab];
        s.active = 0;
        let mut rt = rune::Runtime::new(s, crate::view, (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let (x, y) = presented_center(&rt, "canvas");
        secondary_click(&mut rt, x, y);
        assert!(rt.state.own_menu.is_none());
    }

    /// #813: in a split, an empty Start pane ignores the page menu while the PDF pane still
    /// opens its usual one.
    #[test]
    fn issue_813_right_click_empty_split_pane_and_pdf_pane() {
        let mut s = crate::app::init_headless();
        s.tabs.clear();
        s.sidebar = false;
        s.split = None;
        (s.viewport, s.canvas, s.scale) = ([800.0, 600.0], [800.0, 600.0], 1.0);
        let doc = reader_core::Document::from_bytes(pdf(20), None).expect("open the 20-page pdf");
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        let mut tab = Tab::new(1, std::path::PathBuf::from("test.pdf"));
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, [800.0, 600.0], 1.0);
        (tab.view.placed, tab.view.viewport) = (true, [800.0, 600.0]);
        tab.view.apply_scroll([800.0, 600.0], 1.0);
        s.tabs = vec![tab];
        s.active = 0;
        s.next_id = 2;
        s.new_start_tab(None);
        s.activate(0);
        let pdf = s.tab().expect("pdf tab").id;
        crate::split::toggle(&mut s);
        let start_i = s.tabs.iter().position(|t| t.start).expect("start tab");
        crate::split::adopt(&mut s, start_i, false);
        let start = s.tabs[start_i].id;
        let sp = s.split.as_ref().expect("split");
        assert_eq!(sp.sides, [Some(pdf), Some(start)]);
        assert_eq!(sp.focus, 0);
        assert!(crate::split::two(&s));
        assert!(crate::split::other_view(&s).is_some_and(|(t, v)| t.start && t.doc.is_none() && v.layout.is_empty()));

        let mut rt = rune::Runtime::new(s, crate::view, (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let (ex, ey) = presented_center(&rt, "pane-body-1");
        secondary_click(&mut rt, ex, ey);
        assert!(rt.state.own_menu.is_none());

        let (px, py) = presented_center(&rt, "pane-body-0");
        secondary_click(&mut rt, px, py);
        let menu = rt.state.own_menu.as_ref().expect("pdf pane opens the page menu");
        assert!(menu.has_item("take-snapshot") && menu.has_item("select-all"));
    }

    /// #813: moving the pointer over an empty Start tab with the Edit tool armed must not panic.
    #[test]
    fn issue_813_pointer_move_empty_tab_with_edit_text_armed_does_not_panic() {
        let mut s = empty_start_app();
        s.edit.mk.tool = crate::edit::markup::Tool::Text;
        let mut rt = rune::Runtime::new(s, crate::view, (800.0, 600.0), rune::Env::new(false, 1.0));
        rt.frame(0.0);
        let (x, y) = presented_center(&rt, "canvas");
        rt.pointer_move(x, y);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.state.edit.mk.tool, crate::edit::markup::Tool::Text);
    }

    fn link_preview_pdf() -> Vec<u8> {
        let mut bytes = b"%PDF-1.4\n".to_vec();
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R /PageLabels << /Nums [0 << /S /r >> 2 << /S /D /P (Ch-) /St 1 >>] >> >>",
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Annots [7 0 R 8 0 R 9 0 R 10 0 R] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Rotate 90 >>",
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>",
            "<< /Type /Annot /Subtype /Link /Rect [80 650 280 680] /Dest [5 0 R /XYZ 0 500 0] >>",
            "<< /Type /Annot /Subtype /Link /Rect [80 560 280 590] /Dest [6 0 R /Fit] >>",
            "<< /Type /Annot /Subtype /Link /Rect [80 470 280 500] /A << /S /URI /URI (https://example.org) >> >>",
            "<< /Type /Annot /Subtype /Link /Rect [80 380 280 410] /Dest [99 /Fit] >>",
        ];
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(bytes.len());
            bytes.extend_from_slice(format!("{} 0 obj {object} endobj\n", i + 1).as_bytes());
        }
        let xref = bytes.len();
        bytes.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for offset in offsets {
            bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        bytes.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
        bytes
    }

    fn link_preview_app() -> App {
        let doc = reader_core::Document::from_bytes(link_preview_pdf(), None).expect("open link preview pdf");
        assert_eq!(doc.page_label(0).as_deref(), Some("i"));
        assert_eq!(doc.page_label(2).as_deref(), Some("Ch-1"));
        assert_eq!(doc.page_size(2).unwrap(), reader_core::Size::new(792.0, 612.0));
        let viewport = [800.0, 600.0];
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        let mut app = crate::app::init_headless();
        (app.viewport, app.canvas, app.scale) = (viewport, viewport, 1.0);
        let mut tab = Tab::new(1, std::path::PathBuf::from("links.pdf"));
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, viewport, 1.0);
        (tab.view.placed, tab.view.viewport) = (true, viewport);
        tab.view.apply_scroll(viewport, 1.0);
        app.tabs = vec![tab];
        app.active = 0;
        app
    }

    fn poll_link_preview(rt: &mut rune::Runtime<App>) {
        rt.update(|s, tx| {
            let now = tx.clock();
            crate::link_preview::poll(s, now, tx);
        });
    }

    fn dwell_link_preview(rt: &mut rune::Runtime<App>) {
        rt.frame(0.0);
        rt.frame(0.35);
        poll_link_preview(rt);
        rt.frame(0.0);
    }

    fn wait_link_preview(rt: &mut rune::Runtime<App>) {
        if rt.state.link_preview.pending() {
            dwell_link_preview(rt);
        }
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        while rt.state.link_preview.busy() {
            assert!(std::time::Instant::now() < deadline, "link preview worker timed out");
            poll_link_preview(rt);
            std::thread::yield_now();
        }
        poll_link_preview(rt);
        rt.frame(0.0);
    }

    #[test]
    fn internal_link_hover_preview_renders_caches_clicks_and_dismisses() {
        let mut rt = pane_rt(link_preview_app());
        let link_center = |rt: &rune::Runtime<App>, pdf_y0: f32, pdf_y1: f32| -> ([f32; 2], [f32; 4]) {
            let v = view(&rt.state);
            let r = v.layout.page_rect(0);
            let z = v.layout.zoom;
            let x0 = r.x0 + 80.0 * z - v.scroll[0];
            let x1 = r.x0 + 280.0 * z - v.scroll[0];
            let y0 = r.y0 + (792.0 - pdf_y1) * z - v.scroll[1];
            let y1 = r.y0 + (792.0 - pdf_y0) * z - v.scroll[1];
            ([(x0 + x1) * 0.5, (y0 + y1) * 0.5], [x0, y0, x1, y1])
        };

        // Brushing over a link and leaving before the 300 ms dwell delay never dispatches or shows.
        let ([lx, ly], lrect) = link_center(&rt, 650.0, 680.0);
        rt.pointer_move(lx, ly);
        rt.frame(0.1);
        poll_link_preview(&mut rt);
        assert_eq!(rt.cursor(), Cursor::Pointer);
        assert!(rt.state.link_preview.pending() && !rt.state.link_preview.busy(), "waits for hover delay");
        assert!(rt.presented("link-preview").is_none());
        rt.pointer_move(10.0, 10.0);
        dwell_link_preview(&mut rt);
        assert!(!rt.state.link_preview.pending() && !rt.state.link_preview.busy());
        assert!(rt.presented("link-preview").is_none());

        // Hover internal link to rotated page 3 (label "Ch-1"): no blank placeholder before ready.
        rt.pointer_move(lx, ly);
        rt.frame(0.0);
        assert!(rt.presented("link-preview").is_none(), "no blank placeholder before dwell and bitmap");

        // Once dwell elapses and async render finishes, the elevated preview card appears inside bounds without covering the link.
        wait_link_preview(&mut rt);
        let (card, _) = rt.presented("link-preview").expect("preview card shown once ready");
        let (img, _) = rt.presented("link-preview-image").expect("preview image mounted");
        let (footer, _) = rt.presented("link-preview-footer").expect("preview footer mounted");
        assert_eq!((img[0] - card[0], img[1] - card[1]), (1.0, 1.0), "image inset inside 1 pt border: card={card:?} img={img:?}");
        assert_eq!((card[2], card[3]), (img[2] + 2.0, img[3] + footer[3] + 2.0), "card wraps 1 pt border on all sides: card={card:?} img={img:?} footer={footer:?}");
        assert_eq!(rt.state.link_preview.caption(), Some(t::mobile_go_to_page_number("Ch-1")));
        assert!(card[0] >= 0.0 && card[1] >= 0.0 && card[0] + card[2] <= 800.0 && card[1] + card[3] <= 600.0, "clamped in pane: {card:?}");
        let overlaps_link = card[0] < lrect[2] && card[0] + card[2] > lrect[0] && card[1] < lrect[3] && card[1] + card[3] > lrect[1];
        assert!(!overlaps_link, "card {card:?} must not cover hovered link {lrect:?}");
        assert_eq!(rt.state.link_preview.cached().0, 1);

        // Leaving the link lets the card go once the pointer had time to reach it.
        rt.pointer_move(10.0, 10.0);
        rt.frame(0.0);
        assert!(rt.presented("link-preview").is_some());
        dwell_link_preview(&mut rt);
        assert!(rt.presented("link-preview").is_none());

        // Re-hovering hits the LRU cache right after the dwell delay with no async render.
        rt.pointer_move(lx, ly);
        dwell_link_preview(&mut rt);
        assert!(!rt.state.link_preview.busy());
        assert!(rt.presented("link-preview").is_some(), "cached preview shows after dwell without re-rendering");

        // Opening overlays/tools dismisses immediately.
        rt.update(|s, tx| {
            s.palette.open = true;
            let now = tx.clock();
            crate::link_preview::poll(s, now, tx);
        });
        rt.frame(0.0);
        assert!(rt.presented("link-preview").is_none());
        rt.update(|s, _| {
            s.palette.open = false;
            s.window_focused = true;
        });

        // Re-hover, then zoom: zoom dismisses immediately.
        rt.pointer_move(lx, ly);
        dwell_link_preview(&mut rt);
        assert!(rt.presented("link-preview").is_some());
        rt.update(|s, _| s.set_zoom(1.25, None));
        rt.frame(0.0);
        assert!(rt.presented("link-preview").is_none(), "zoom dismisses preview");
        rt.update(|s, _| s.set_zoom(1.0, None));
        rt.frame(0.0);

        // Re-hover, then scroll: scroll dismisses and the 250 ms wheel guard suppresses re-trigger.
        rt.pointer_move(lx, ly);
        dwell_link_preview(&mut rt);
        assert!(rt.presented("link-preview").is_some());
        rt.wheel_event(WheelEvent::new(0.0, -40.0).precise(true).at(lx, ly));
        rt.frame(0.0);
        assert!(rt.presented("link-preview").is_none(), "scroll dismisses preview");
        let ([lx2, ly2], _) = link_center(&rt, 650.0, 680.0);
        rt.pointer_move(lx2, ly2);
        dwell_link_preview(&mut rt);
        assert!(rt.presented("link-preview").is_none(), "wheel guard holds off link preview");

        // Clear scroll position & wheel guard, verify URI link keeps pill and shows no preview card.
        rt.update(|s, _| {
            let vp = s.viewport;
            let sc = s.scale;
            let t = s.tab_mut().unwrap();
            t.view.wheel_at = None;
            t.view.scroll = [0.0, 0.0];
            t.view.apply_scroll(vp, sc);
        });
        let ([ux, uy], _) = link_center(&rt, 470.0, 500.0);
        rt.pointer_move(ux, uy);
        dwell_link_preview(&mut rt);
        assert!(!rt.state.link_preview.pending() && !rt.state.link_preview.busy());
        assert!(rt.presented("link-preview").is_none(), "URI links never show page preview");
        assert!(crate::nav::pill(&rt.state).is_some(), "URI pill remains intact");

        // Out-of-bounds page target is safely ignored.
        let ([bx, by], _) = link_center(&rt, 380.0, 410.0);
        rt.pointer_move(bx, by);
        dwell_link_preview(&mut rt);
        assert!(!rt.state.link_preview.pending() && !rt.state.link_preview.busy());
        assert!(rt.presented("link-preview").is_none());

        // Clicking an internal link while its preview is up dismisses preview and follows the link.
        rt.pointer_move(lx, ly);
        dwell_link_preview(&mut rt);
        assert!(rt.presented("link-preview").is_some());
        rt.pointer_down(lx, ly);
        rt.frame(0.0);
        assert!(rt.presented("link-preview").is_none(), "press dismisses preview");
        rt.pointer_up(lx, ly);
        rt.frame(0.0);
        assert_eq!(view(&rt.state).current_page(rt.state.viewport), 2, "link click still navigates");
        assert!(crate::nav::can_back(&rt.state), "navigation history preserved");
    }

    #[test]
    fn internal_link_hover_preview_works_in_split_view_unfocused_pane() {
        let mut s = link_preview_app();
        s.viewport = [960.0, 600.0];
        s.canvas = [960.0, 600.0];
        let mut second = Tab::new(2, std::path::PathBuf::from("links-right.pdf"));
        let doc = reader_core::Document::from_bytes(link_preview_pdf(), None).unwrap();
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        second.doc = Some(doc);
        second.view.layout = crate::layout::Layout::new(sizes, 1.0, [480.0, 600.0], 1.0);
        (second.view.placed, second.view.viewport) = (true, [480.0, 600.0]);
        s.tabs.push(second);
        crate::split::open_with(&mut s, 2);
        crate::split::arrange(&mut s);
        assert!(crate::split::two(&s));

        let mut rt = rune::Runtime::new(
            s,
            |s: &App, _: &mut rune::Cx<App>| rune::col().w_full().h_full().child(viewer(s, crate::chrome::kit(false), false)),
            (960.0, 600.0),
            rune::Env::new(false, 1.0),
        );
        rt.frame(0.0);
        rt.frame(0.0);

        // Hover Link 1 inside the unfocused right pane (side 1).
        let (pane_rect, _) = rt.presented("pane-body-1").expect("right split pane mounted");
        let (_, right_view) = crate::split::other_view(&rt.state).expect("other view");
        let r = right_view.layout.page_rect(0);
        let z = right_view.layout.zoom;
        let px = pane_rect[0] + r.x0 + 180.0 * z - right_view.scroll[0];
        let py = pane_rect[1] + r.y0 + (792.0 - 665.0) * z - right_view.scroll[1];
        rt.pointer_move(px, py);
        rt.frame(0.0);
        wait_link_preview(&mut rt);

        let (card, _) = rt.presented("link-preview").expect("preview card in unfocused split pane");
        assert!(card[0] >= pane_rect[0] && card[0] + card[2] <= pane_rect[0] + pane_rect[2] + 1.0, "card {card:?} stays within right pane {pane_rect:?}");
        assert_eq!(rt.state.link_preview.caption(), Some(t::mobile_go_to_page_number("Ch-1")));

        // Leaving into the left pane lets the right pane's preview go.
        rt.pointer_move(10.0, 40.0);
        dwell_link_preview(&mut rt);
        assert!(rt.presented("link-preview").is_none());
    }

    /// A page of 10 pt text inside its margins, and links to it on another: by corner (`/XYZ`), by
    /// top (`/FitH`), by rectangle (`/FitR`), and to a figure's caption.
    fn readable_preview_app() -> App {
        let line = "The results of estimating equation one with and without controls are displayed here";
        let mut content = String::from("BT /F 10 Tf 14 TL 108 700 Td\n");
        for i in 0..40 {
            match i {
                // A figure's room, then its caption, 210 pt down the text.
                4..15 => content.push_str("T*\n"),
                15 => content.push_str("(Figure 1: What is drawn over this line) Tj T*\nT*\n"),
                _ => content.push_str(&format!("({line}) Tj T*\n")),
            }
        }
        content.push_str("ET");
        let link = |i: usize, dest: &str| format!("<< /Type /Annot /Subtype /Link /Rect [80 {} 280 {}] /Dest [4 0 R {dest}] >>", 700 - 40 * i, 715 - 40 * i);
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 612 792] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /Annots [7 0 R 8 0 R 9 0 R 10 0 R] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Resources << /Font << /F 6 0 R >> >> >>".to_string(),
            format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
            "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
            link(0, "/XYZ 108 400 0"),
            link(1, "/FitH 400"),
            link(2, "/FitR 100 300 300 420"),
            link(3, "/XYZ 108 501 0"),
        ];
        let mut bytes = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(bytes.len());
            bytes.extend_from_slice(format!("{} 0 obj {object} endobj\n", i + 1).as_bytes());
        }
        let xref = bytes.len();
        bytes.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for offset in offsets {
            bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        bytes.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
        let doc = reader_core::Document::from_bytes(bytes, None).expect("open the pdf");
        let mut app = link_preview_app();
        let tab = &mut app.tabs[0];
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, 1.0, [800.0, 600.0], 1.0);
        tab.view.apply_scroll([800.0, 600.0], 1.0);
        app
    }

    /// The middle of link `i` of `readable_preview_app`, in the pane.
    fn readable_link(rt: &rune::Runtime<App>, i: usize) -> [f32; 2] {
        let v = view(&rt.state);
        let r = v.layout.page_rect(0);
        let z = v.layout.zoom;
        [r.x0 + 180.0 * z - v.scroll[0], r.y0 + (792.0 - 707.0 + 40.0 * i as f32) * z - v.scroll[1]]
    }

    fn open_preview(rt: &mut rune::Runtime<App>, i: usize) -> [f32; 4] {
        let [x, y] = readable_link(rt, i);
        rt.pointer_move(x, y);
        dwell_link_preview(rt);
        wait_link_preview(rt);
        rt.presented("link-preview").expect("the card").0
    }

    /// Frames and polls until what the card shows is rendered.
    fn settle_preview(rt: &mut rune::Runtime<App>) {
        let deadline = std::time::Instant::now() + std::time::Duration::from_secs(5);
        dwell_link_preview(rt);
        while rt.state.link_preview.unsettled() {
            assert!(std::time::Instant::now() < deadline, "link preview worker timed out");
            poll_link_preview(rt);
            std::thread::yield_now();
        }
        rt.frame(0.0);
    }

    /// #910: a preview shows the text's column at a size it can be read at, not the whole page's
    /// width, from just above the place the link goes to.
    #[test]
    fn issue_910_a_link_preview_opens_readable_at_its_destination() {
        let mut rt = pane_rt(readable_preview_app());
        for (i, name) in ["XYZ", "FitH"].into_iter().enumerate() {
            let card = open_preview(&mut rt, i);
            let (zoom, at, _) = rt.state.link_preview.seen().unwrap();
            assert!(zoom >= 1.0, "{name}: {zoom}");
            assert!((80.0..=108.0).contains(&at[0]), "{name}: starts at its column, not {at:?}");
            assert!((340.0..392.0).contains(&at[1]), "{name}: starts just over its top, not {at:?}");
            assert!(card[2] >= 400.0 && card[0] >= 0.0 && card[0] + card[2] <= 800.0 && card[1] + card[3] <= 600.0, "{name}: {card:?}");
            rt.pointer_move(10.0, 10.0);
            dwell_link_preview(&mut rt);
        }
        // A rectangle is seen whole.
        let card = open_preview(&mut rt, 2);
        let (zoom, at, _) = rt.state.link_preview.seen().unwrap();
        assert!(zoom >= 1.0 && at[0] <= 100.0 && (at[1] - 372.0).abs() < 1.0, "FitR: {zoom} {at:?}");
        assert!(card[2] / zoom >= 200.0 && (card[3] - 34.0) / zoom >= 119.0, "FitR: {card:?}");
        rt.pointer_move(10.0, 10.0);
        dwell_link_preview(&mut rt);
        // A link to a figure's caption shows the figure over it.
        open_preview(&mut rt, 3);
        let (_, at, _) = rt.state.link_preview.seen().unwrap();
        assert!((130.0..180.0).contains(&at[1]), "the figure over its caption: {at:?}");
    }

    /// #910: the pointer can go into the card, which stays; the wheel there moves and zooms the
    /// page in it and never the pages behind; it goes on Esc, on a click (to the destination) and
    /// once the pointer has left.
    #[test]
    fn issue_910_a_link_preview_is_entered_moved_zoomed_and_left() {
        let mut rt = pane_rt(readable_preview_app());
        let card = open_preview(&mut rt, 0);
        let mid = [card[0] + card[2] * 0.5, card[1] + card[3] * 0.4];
        let behind = |rt: &rune::Runtime<App>| (view(&rt.state).scroll, view(&rt.state).layout.zoom);
        let pages = behind(&rt);

        // Across the gap, over nothing, then onto the card.
        rt.pointer_move(mid[0], card[1] - 3.0);
        rt.frame(0.1);
        poll_link_preview(&mut rt);
        rt.pointer_move(mid[0], mid[1]);
        for _ in 0..3 {
            dwell_link_preview(&mut rt);
        }
        assert!(rt.presented("link-preview").is_some(), "the card stays under the pointer");

        let (zoom, at, _) = rt.state.link_preview.seen().unwrap();
        rt.wheel_event(WheelEvent::new(0.0, -40.0).precise(true).at(mid[0], mid[1]));
        settle_preview(&mut rt);
        let (_, moved, _) = rt.state.link_preview.seen().unwrap();
        assert!((moved[1] - at[1] - 40.0 / zoom).abs() < 0.01, "{at:?} became {moved:?}");
        rt.wheel_event(WheelEvent::new(0.0, -40.0).notch(true).at(mid[0], mid[1]));
        let mut last = moved[1];
        for _ in 0..4 {
            let (_, now, _) = rt.state.link_preview.seen().unwrap();
            assert!(now[1] >= last, "a notch never steps back: {last} to {}", now[1]);
            last = now[1];
            rt.frame(1.0 / 60.0);
            poll_link_preview(&mut rt);
        }
        settle_preview(&mut rt);
        let (_, notched, _) = rt.state.link_preview.seen().unwrap();
        assert!((notched[1] - moved[1] - 40.0 / zoom).abs() < 0.01, "a notch lands: {moved:?} became {notched:?}");

        // Zoomed all the way in and out, its bitmap and what's kept stay bounded.
        for (dy, limit) in [(-100.0, 8.0), (100.0, 1.0)] {
            for _ in 0..12 {
                let mut e = WheelEvent::new(0.0, dy).precise(true).at(mid[0], mid[1]);
                e.mods.cmd = true;
                rt.wheel_event(e);
            }
            settle_preview(&mut rt);
            let (zoom, _, [w, h]) = rt.state.link_preview.seen().unwrap();
            assert!(if dy < 0.0 { zoom == limit } else { zoom < limit }, "{zoom}");
            assert!(w * h <= 3_010_000, "{w} x {h}");
            assert!(rt.state.link_preview.cached().1 <= 24 << 20);
        }
        assert_eq!(behind(&rt), pages, "the pages behind stay as they were");

        // The footer's buttons zoom too.
        let before = rt.state.link_preview.seen().unwrap().0;
        let (b, _) = rt.presented("link-preview-zoom-in").expect("zoom in");
        rt.pointer_move(b[0] + b[2] * 0.5, b[1] + b[3] * 0.5);
        rt.pointer_down(b[0] + b[2] * 0.5, b[1] + b[3] * 0.5);
        rt.pointer_up(b[0] + b[2] * 0.5, b[1] + b[3] * 0.5);
        settle_preview(&mut rt);
        assert!(rt.state.link_preview.seen().unwrap().0 > before);

        // A drag moves the page and isn't a click.
        rt.pointer_move(mid[0], mid[1]);
        rt.pointer_down(mid[0], mid[1]);
        rt.pointer_move(mid[0], mid[1] - 30.0);
        rt.pointer_up(mid[0], mid[1] - 30.0);
        settle_preview(&mut rt);
        assert!(rt.presented("link-preview").is_some());
        assert_eq!(behind(&rt), pages);

        // Straight back onto its link, it stays.
        let [x, y] = readable_link(&rt, 0);
        rt.pointer_move(x, y);
        for _ in 0..2 {
            dwell_link_preview(&mut rt);
        }
        assert!(rt.presented("link-preview").is_some(), "from the card back to its link");
        // On to another link and out of the pane, neither's card is left behind.
        let [x, y] = readable_link(&rt, 1);
        rt.pointer_move(x, y);
        rt.frame(0.0);
        rt.pointer_leave();
        for _ in 0..3 {
            dwell_link_preview(&mut rt);
        }
        assert!(rt.presented("link-preview").is_none(), "no card once the pointer is gone");
        open_preview(&mut rt, 0);

        // Out of the card, it goes.
        rt.pointer_move(10.0, 10.0);
        dwell_link_preview(&mut rt);
        assert!(rt.presented("link-preview").is_none());

        // Esc closes it, and it doesn't come back until the pointer has left the link.
        open_preview(&mut rt, 0);
        rt.update(|s, _| assert!(crate::link_preview::escape(s)));
        rt.frame(0.0);
        assert!(rt.presented("link-preview").is_none());
        let [x, y] = readable_link(&rt, 0);
        rt.pointer_move(x + 5.0, y);
        dwell_link_preview(&mut rt);
        assert!(rt.presented("link-preview").is_none());
        rt.pointer_move(10.0, 10.0);
        rt.frame(0.0);

        // A click goes there.
        let card = open_preview(&mut rt, 0);
        let mid = [card[0] + card[2] * 0.5, card[1] + card[3] * 0.4];
        rt.pointer_move(mid[0], mid[1]);
        rt.frame(0.0);
        rt.pointer_down(mid[0], mid[1]);
        rt.pointer_up(mid[0], mid[1]);
        rt.frame(0.0);
        assert!(rt.presented("link-preview").is_none());
        assert_eq!(view(&rt.state).current_page(rt.state.viewport), 1);
        assert!(crate::nav::can_back(&rt.state));
    }

    /// #1146: a link with reversed vertical `/FitR` coordinates (or targeting a rotated page)
    /// previews and clicks to the exact same normalized top edge instead of scrolling to the
    /// bottom edge of the page and showing the following page.
    #[test]
    fn issue_1146_reversed_and_rotated_fitr_links_land_at_normalized_top() {
        let link = |i: usize, dest: &str| {
            format!("<< /Type /Annot /Subtype /Link /Rect [50 {} 250 {}] /A << /S /GoTo /D {dest} >> >>", 540 - 60 * i, 580 - 60 * i)
        };
        let objects = [
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R 7 0 R] /Count 5 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Annots [8 0 R 9 0 R 10 0 R 11 0 R] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] /Rotate 270 >>".to_string(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 500 640] >>".to_string(),
            // 0: Link A — reversed vertical /FitR covering all of page 2 (exact #1146 case)
            link(0, "[4 0 R /FitR 0 640 500 0]"),
            // 1: Link B — control /FitR covering all of page 2
            link(1, "[4 0 R /FitR 0 0 500 640]"),
            // 2: Link C — normal /FitR on rotated 270 page 4
            link(2, "[6 0 R /FitR 100 200 300 500]"),
            // 3: Link D — reversed /FitR on rotated 270 page 4
            link(3, "[6 0 R /FitR 300 500 100 200]"),
        ];
        let mut bytes = b"%PDF-1.4\n".to_vec();
        let mut offsets = Vec::new();
        for (i, object) in objects.iter().enumerate() {
            offsets.push(bytes.len());
            bytes.extend_from_slice(format!("{} 0 obj {object} endobj\n", i + 1).as_bytes());
        }
        let xref = bytes.len();
        bytes.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for offset in offsets {
            bytes.extend_from_slice(format!("{offset:010} 00000 n \n").as_bytes());
        }
        bytes.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());

        let doc = reader_core::Document::from_bytes(bytes, None).expect("open pdf");
        let mut app = link_preview_app();
        let tab = &mut app.tabs[0];
        let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
        tab.doc = Some(doc);
        // 196% zoom on 800x600 viewport so each 640pt page is 1254pt tall (> viewport height).
        tab.view.layout = crate::layout::Layout::new(sizes, 1.96, [800.0, 600.0], 1.0);
        tab.view.apply_scroll([800.0, 600.0], 1.0);

        let mut rt = pane_rt(app);
        let link_center = |rt: &rune::Runtime<App>, i: usize| -> [f32; 2] {
            let v = view(&rt.state);
            let r = v.layout.page_rect(0);
            let z = v.layout.zoom;
            let page_y = 640.0 - (560.0 - 60.0 * i as f32);
            [r.x0 + 150.0 * z - v.scroll[0], r.y0 + page_y * z - v.scroll[1]]
        };

        // Hover Link A: preview must target top of page 2 (y = 0).
        let [ax, ay] = link_center(&rt, 0);
        rt.pointer_move(ax, ay);
        dwell_link_preview(&mut rt);
        wait_link_preview(&mut rt);
        let (_, preview_at, _) = rt.state.link_preview.seen().expect("preview for Link A");
        assert!(preview_at[1].abs() < 1.0, "Link A preview must start at top of page 2, got {preview_at:?}");

        // Click Link A: must land at top of page 2 (index 1), NOT scroll down to page 3!
        rt.pointer_down(ax, ay);
        rt.pointer_up(ax, ay);
        rt.frame(0.0);
        let page_after_a = view(&rt.state).current_page(rt.state.viewport);
        let scroll_after_a = view(&rt.state).scroll[1];
        let want_p2_top = (view(&rt.state).layout.page_rect(1).y0 - 24.0).max(0.0);
        assert_eq!(page_after_a, 1, "Link A must land on page 2 (index 1), not page 3");
        assert!(
            (scroll_after_a - want_p2_top).abs() < 1.5,
            "Link A scroll {scroll_after_a} != page 2 top {want_p2_top}"
        );

        // Return to page 1 and click control Link B: must land at the exact same scroll position.
        rt.update(|s, _| s.go_to_page(0, None));
        rt.frame(0.0);
        let [bx, by] = link_center(&rt, 1);
        rt.pointer_move(bx, by);
        rt.pointer_down(bx, by);
        rt.pointer_up(bx, by);
        rt.frame(0.0);
        assert_eq!(view(&rt.state).current_page(rt.state.viewport), 1);
        let scroll_after_b = view(&rt.state).scroll[1];
        assert!(
            (scroll_after_a - scroll_after_b).abs() < 0.5,
            "Link A scroll {scroll_after_a} must match control Link B scroll {scroll_after_b}"
        );

        // Return to page 1 and click Link C (normal /FitR on Rotate 270 page 4) vs Link D (reversed /FitR).
        rt.update(|s, _| s.go_to_page(0, None));
        rt.frame(0.0);
        let [cx, cy] = link_center(&rt, 2);
        rt.pointer_move(cx, cy);
        rt.pointer_down(cx, cy);
        rt.pointer_up(cx, cy);
        rt.frame(0.0);
        assert_eq!(view(&rt.state).current_page(rt.state.viewport), 3);
        let scroll_after_c = view(&rt.state).scroll[1];
        let want_p4_top = (view(&rt.state).layout.page_rect(3).y0 + 200.0 * view(&rt.state).layout.zoom - 24.0).max(0.0);
        assert!(
            (scroll_after_c - want_p4_top).abs() < 1.5,
            "Rotate 270 normal /FitR must land at normalized top 200 (scroll {want_p4_top}), got {scroll_after_c}"
        );

        rt.update(|s, _| s.go_to_page(0, None));
        rt.frame(0.0);
        let [dx, dy] = link_center(&rt, 3);
        rt.pointer_move(dx, dy);
        rt.pointer_down(dx, dy);
        rt.pointer_up(dx, dy);
        rt.frame(0.0);
        assert_eq!(view(&rt.state).current_page(rt.state.viewport), 3);
        let scroll_after_d = view(&rt.state).scroll[1];
        assert!(
            (scroll_after_c - scroll_after_d).abs() < 0.5,
            "Rotate 270 reversed /FitR scroll {scroll_after_d} must match normal /FitR scroll {scroll_after_c}"
        );
    }

    mod a11y_overlay_tests {
        use super::*;
        use rune::a11y::{Action, Node, NodeId, Role, TreeUpdate};

        fn obj(s: &str) -> Vec<u8> {
            s.as_bytes().to_vec()
        }

        fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
            let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
            v.extend_from_slice(data);
            v.extend_from_slice(b"\nendstream");
            v
        }

        fn build_pdf(objs: &[Vec<u8>]) -> Vec<u8> {
            let mut out = b"%PDF-1.7\n".to_vec();
            let mut offs = Vec::new();
            for (i, o) in objs.iter().enumerate() {
                offs.push(out.len());
                out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
                out.extend_from_slice(o);
                out.extend_from_slice(b"\nendobj\n");
            }
            let x = out.len();
            out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
            for o in offs {
                out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
            }
            out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
            out
        }

        fn tagged_pdf() -> Vec<u8> {
            let content = "\
/ChapterTitle <</MCID 0>> BDC
BT /F1 14 Tf 30 230 Td (Main Title) Tj ET
EMC
/BodyText <</MCID 1>> BDC
BT /F1 10 Tf 30 200 Td (Hello paragraph) Tj ET
EMC
/Figure <</MCID 2>> BDC
30 130 40 30 re f
EMC
/Lbl <</MCID 3>> BDC
BT /F1 10 Tf 30 120 Td (1.) Tj ET
EMC
/LBody <</MCID 4>> BDC
BT /F1 10 Tf 45 120 Td (First item) Tj ET
EMC
/TH <</MCID 5>> BDC
BT /F1 10 Tf 150 120 Td (Header) Tj ET
EMC
/TD <</MCID 6>> BDC
BT /F1 10 Tf 150 100 Td (Cell) Tj ET
EMC
/Link <</MCID 7>> BDC
BT /F1 10 Tf 30 60 Td (Go to page 2) Tj ET
EMC
";
            let second = "BT /F1 12 Tf 30 200 Td (Second page) Tj ET";
            let objs = vec![
                obj("<< /Type /Catalog /Pages 2 0 R /StructTreeRoot 7 0 R >>"),
                obj("<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>"),
                obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 5 0 R >> >> /Contents 6 0 R /StructParents 0 /Annots [21 0 R] >>"),
                obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 5 0 R >> >> /Contents 22 0 R >>"),
                obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
                stream("", content.as_bytes()),
                obj("<< /Type /StructTreeRoot /K [8 0 R] /ParentTree 23 0 R /RoleMap 24 0 R >>"),
                obj("<< /Type /StructElem /S /Document /P 7 0 R /K [9 0 R 10 0 R 11 0 R 12 0 R 16 0 R 20 0 R] >>"),
                obj("<< /Type /StructElem /S /ChapterTitle /P 8 0 R /Pg 3 0 R /K 0 >>"),
                obj("<< /Type /StructElem /S /BodyText /P 8 0 R /Pg 3 0 R /K 1 >>"),
                obj("<< /Type /StructElem /S /Figure /P 8 0 R /Pg 3 0 R /Alt (A red square) /A << /O /Layout /BBox [30 130 70 160] >> >>"),
                obj("<< /Type /StructElem /S /L /P 8 0 R /K [13 0 R] >>"),
                obj("<< /Type /StructElem /S /LI /P 12 0 R /K [14 0 R 15 0 R] >>"),
                obj("<< /Type /StructElem /S /Lbl /P 13 0 R /Pg 3 0 R /K 3 >>"),
                obj("<< /Type /StructElem /S /LBody /P 13 0 R /Pg 3 0 R /K 4 >>"),
                obj("<< /Type /StructElem /S /Table /P 8 0 R /K [17 0 R] >>"),
                obj("<< /Type /StructElem /S /TR /P 16 0 R /K [18 0 R 19 0 R] >>"),
                obj("<< /Type /StructElem /S /TH /P 17 0 R /Pg 3 0 R /K 5 >>"),
                obj("<< /Type /StructElem /S /TD /P 17 0 R /Pg 3 0 R /K 6 >>"),
                obj("<< /Type /StructElem /S /Link /P 8 0 R /Pg 3 0 R /K [<< /Type /OBJR /Pg 3 0 R /Obj 21 0 R >> 7] >>"),
                obj("<< /Type /Annot /Subtype /Link /Rect [28 52 130 68] /Contents (Go to page 2) /Dest [4 0 R /Fit] /StructParent 1 >>"),
                stream("", second.as_bytes()),
                obj("<< /Nums [0 [9 0 R 10 0 R null 14 0 R 15 0 R 18 0 R 19 0 R 20 0 R] 1 20 0 R] >>"),
                obj("<< /ChapterTitle /H1 /BodyText /P >>"),
            ];
            build_pdf(&objs)
        }

        fn untagged_pdf() -> Vec<u8> {
            let content = "\
BT /F1 10 Tf 20 150 Td (Alpha beta) Tj ET
BT /F1 10 Tf 20 136 Td (gamma delta) Tj ET
BT /F1 10 Tf 20 90 Td (Second paragraph) Tj ET
BT /F1 10 Tf 20 76 Td (continues here) Tj ET
";
            let objs = vec![
                obj("<< /Type /Catalog /Pages 2 0 R >>"),
                obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
                obj("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 240 200] /Resources << /Font << /F1 4 0 R >> >> /Contents 5 0 R /Annots [6 0 R] >>"),
                obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"),
                stream("", content.as_bytes()),
                obj("<< /Type /Annot /Subtype /Link /Rect [18 132 120 148] /Contents (second line link) /A << /S /URI /URI (https://example.org) >> >>"),
            ];
            build_pdf(&objs)
        }

        fn many_pages_pdf(pages: usize) -> Vec<u8> {
            let mut objs = Vec::new();
            let font = pages + 3;
            let kids: String = (0..pages).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ");
            objs.push(obj("<< /Type /Catalog /Pages 2 0 R >>"));
            objs.push(obj(&format!("<< /Type /Pages /Kids [{kids}] /Count {pages} >>")));
            for i in 0..pages {
                let content = font + 1 + i;
                objs.push(obj(&format!(
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Resources << /Font << /F1 {font} 0 R >> >> /Contents {content} 0 R >>"
                )));
            }
            objs.push(obj("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>"));
            for i in 0..pages {
                let text = format!("Page {}", i + 1);
                let body = format!("BT /F1 12 Tf 30 200 Td ({text}) Tj ET");
                objs.push(stream("", body.as_bytes()));
            }
            build_pdf(&objs)
        }

        fn a11y_app(bytes: Vec<u8>, viewport: [f32; 2]) -> App {
            let doc = reader_core::Document::from_bytes(bytes, None).expect("open a11y pdf");
            let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
            let mut app = crate::app::init();
            (app.viewport, app.canvas, app.scale) = (viewport, viewport, 1.0);
            let mut tab = Tab::new(1, std::path::PathBuf::from("a11y.pdf"));
            tab.doc = Some(doc);
            tab.view.layout = crate::layout::Layout::new(sizes, 1.0, viewport, 1.0);
            (tab.view.placed, tab.view.viewport) = (true, viewport);
            tab.view.apply_scroll(viewport, 1.0);
            app.tabs = vec![tab];
            app.active = 0;
            app
        }

        fn a11y_rt(app: App) -> rune::Runtime<App> {
            let window = (app.viewport[0], app.viewport[1]);
            let mut rt = rune::Runtime::new(
                app,
                |s: &App, _: &mut rune::Cx<App>| rune::col().w_full().h_full().child(pane(s, crate::chrome::kit(false), false, None)),
                window,
                rune::Env::new(false, 1.0),
            );
            rt.frame(0.0);
            rt
        }

        fn node_by_key<'a>(tree: &'a TreeUpdate, key: &str) -> &'a Node {
            tree.nodes
                .iter()
                .find(|(_, n)| n.author_id() == Some(key))
                .map(|(_, n)| n)
                .unwrap_or_else(|| panic!("missing a11y node {key}: {:?}", tree.nodes.iter().map(|(_, n)| (n.author_id(), n.role(), n.label())).collect::<Vec<_>>()))
        }

        fn node_by_role_label<'a>(tree: &'a TreeUpdate, role: Role, label: &str) -> &'a Node {
            tree.nodes
                .iter()
                .find(|(_, n)| n.role() == role && n.label() == Some(label))
                .map(|(_, n)| n)
                .unwrap_or_else(|| panic!("missing {role:?} {label:?}: {:?}", tree.nodes.iter().map(|(_, n)| (n.role(), n.label())).collect::<Vec<_>>()))
        }

        fn page_overlay_keys(tree: &TreeUpdate) -> Vec<String> {
            let mut keys: Vec<String> = tree
                .nodes
                .iter()
                .filter_map(|(_, n)| n.author_id())
                .filter(|k| k.starts_with("page-a11y-"))
                .map(str::to_string)
                .collect();
            keys.sort();
            keys
        }

        fn overlay_audit_issues(rt: &rune::Runtime<App>) -> Vec<String> {
            rt.a11y_audit()
                .into_iter()
                .filter(|i| i.key.as_deref().is_some_and(|k| k.starts_with("page-a11y-") || k.starts_with("a11y-")))
                .map(|i| format!("{:?} key={:?} {}", i.rule, i.key, i.detail))
                .collect()
        }

        fn check_bounds(node: &Node, parent: (f64, f64, f64, f64), viewport: [f64; 4], map: &std::collections::HashMap<NodeId, &Node>) {
            let b = node.bounds().unwrap_or_else(|| panic!("no bounds on {:?} {:?}", node.role(), node.label()));
            let rect = (b.x0, b.y0, b.x1, b.y1);
            assert!(rect.2 > rect.0 && rect.3 > rect.1, "empty bounds {rect:?} on {:?}", node.role());
            let t = 1.0;
            assert!(
                rect.0 >= parent.0 - t && rect.1 >= parent.1 - t && rect.2 <= parent.2 + t && rect.3 <= parent.3 + t,
                "bounds {rect:?} outside parent {parent:?} on {:?} {:?}",
                node.role(),
                node.label()
            );
            assert!(
                rect.0 >= viewport[0] - t && rect.1 >= viewport[1] - t && rect.2 <= viewport[2] + t && rect.3 <= viewport[3] + t,
                "bounds {rect:?} outside viewport {viewport:?} on {:?} {:?}",
                node.role(),
                node.label()
            );
            for child in node.children() {
                if let Some(c) = map.get(child) {
                    check_bounds(c, rect, viewport, map);
                }
            }
        }

        fn assert_overlay_bounds(tree: &TreeUpdate, key: &str, page: (f64, f64, f64, f64), viewport: [f64; 4]) {
            let map: std::collections::HashMap<NodeId, &Node> = tree.nodes.iter().map(|(id, n)| (*id, n)).collect();
            let root = node_by_key(tree, key);
            let b = root.bounds().expect("overlay root bounds");
            let t = 1.5;
            assert!(
                (b.x0 - page.0).abs() < t && (b.y0 - page.1).abs() < t && (b.x1 - page.2).abs() < t && (b.y1 - page.3).abs() < t,
                "overlay root bounds {:?} vs page {page:?}",
                (b.x0, b.y0, b.x1, b.y1)
            );
            check_bounds(root, (viewport[0], viewport[1], viewport[2], viewport[3]), viewport, &map);
        }

        fn screen_page_rect(rt: &rune::Runtime<App>, page: usize) -> (f64, f64, f64, f64) {
            let v = view(&rt.state);
            let r = v.layout.page_rect(page);
            let (sx, sy) = (v.scroll[0], v.scroll[1]);
            ((r.x0 - sx) as f64, (r.y0 - sy) as f64, (r.x1 - sx) as f64, (r.y1 - sy) as f64)
        }

        #[test]
        fn overlay_is_gated_on_screen_reader() {
            let mut rt = a11y_rt(a11y_app(tagged_pdf(), [800.0, 600.0]));
            rt.frame(0.0);
            let tree = rt.accessibility_tree();
            assert!(page_overlay_keys(&tree).is_empty(), "overlay must be off by default");
            assert!(tree.nodes.iter().all(|(_, n)| n.label() != Some("Main Title")));

            let mut rt = rune::Runtime::new(
                a11y_app(tagged_pdf(), [800.0, 600.0]),
                crate::view,
                (1180.0, 860.0),
                rune::Env::new(false, 1.0),
            );
            rt.frame(0.0);
            rt.frame(0.0);
            let tree = rt.accessibility_tree();
            assert!(page_overlay_keys(&tree).is_empty(), "no overlay without a screen reader");
            rt.set_system_screen_reader(true);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            let tree = rt.accessibility_tree();
            assert!(page_overlay_keys(&tree).iter().any(|k| k == "page-a11y-0"), "system screen reader enables overlay: {:?}", page_overlay_keys(&tree));
        }

        #[test]
        fn overlay_exposes_tagged_semantics_bounds_and_activates_links() {
            let vp = [800.0, 400.0];
            let doc = reader_core::Document::from_bytes(tagged_pdf(), None).unwrap();
            let sem = doc.page_semantics(0).unwrap();
            assert_eq!(sem.links.len(), 1, "fixture link extracted: {sem:?}");
            assert_eq!(sem.nodes.iter().map(|n| n.role).collect::<Vec<_>>(), vec![
                reader_core::a11y::SemanticRole::Heading { level: 1 },
                reader_core::a11y::SemanticRole::Paragraph,
                reader_core::a11y::SemanticRole::Figure,
                reader_core::a11y::SemanticRole::List,
                reader_core::a11y::SemanticRole::Table,
                reader_core::a11y::SemanticRole::Link,
            ], "fixture roles: {sem:?}");

            let app = a11y_app(tagged_pdf(), vp);
            app.a11y_active.set(true);
            let mut rt = a11y_rt(app);
            rt.frame(0.0);
            let tree = rt.accessibility_tree();
            let heading = node_by_role_label(&tree, Role::Heading, "Main Title");
            // AccessKit/Rune report heading level 0-based (`El::level(1)` -> 0).
            assert_eq!(heading.level(), Some(0));
            node_by_role_label(&tree, Role::Paragraph, "Hello paragraph");
            node_by_role_label(&tree, Role::Figure, "A red square");
            node_by_role_label(&tree, Role::ListItem, "1. First item");
            assert!(tree.nodes.iter().any(|(_, n)| n.role() == Role::List));
            assert!(tree.nodes.iter().any(|(_, n)| n.role() == Role::Table));
            assert!(tree.nodes.iter().any(|(_, n)| n.role() == Role::Row));
            node_by_role_label(&tree, Role::ColumnHeader, "Header");
            node_by_role_label(&tree, Role::Cell, "Cell");
            let link = node_by_role_label(&tree, Role::Link, "Go to page 2");
            assert!(link.supports_action(Action::Click));
            let link_key = link.author_id().expect("link key").to_string();
            assert_eq!(reader_rune_view::a11y::parse_link_key(&link_key), Some((0, 0)));
            assert_eq!(link.description(), Some("2"));
            assert_overlay_bounds(&tree, "page-a11y-0", screen_page_rect(&rt, 0), [0.0, 0.0, vp[0] as f64, vp[1] as f64]);
            let issues = overlay_audit_issues(&rt);
            assert!(issues.is_empty(), "overlay audit issues: {issues:?}");

            assert!(rt.accessibility_action(&link_key, Action::Click, None));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            assert_eq!(view(&rt.state).current_page(rt.state.viewport), 1, "screen-reader link activation navigates");
            let tree = rt.accessibility_tree();
            assert!(page_overlay_keys(&tree).iter().any(|k| k == "page-a11y-1"), "page two overlay: {:?}", page_overlay_keys(&tree));
        }

        #[test]
        fn overlay_exposes_untagged_reading_order_and_clears_audit() {
            let app = a11y_app(untagged_pdf(), [800.0, 600.0]);
            app.a11y_active.set(true);
            let mut rt = a11y_rt(app);
            rt.frame(0.0);
            let tree = rt.accessibility_tree();
            node_by_role_label(&tree, Role::Paragraph, "Alpha beta gamma delta");
            node_by_role_label(&tree, Role::Paragraph, "Second paragraph continues here");
            let link = node_by_role_label(&tree, Role::Link, "gamma delta");
            assert!(link.supports_action(Action::Click));
            assert!(link.description().is_some_and(|d| d.contains("https://example.org")), "link description {:?}", link.description());
            assert_overlay_bounds(&tree, "page-a11y-0", screen_page_rect(&rt, 0), [0.0, 0.0, 800.0, 600.0]);
            let issues = overlay_audit_issues(&rt);
            assert!(issues.is_empty(), "overlay audit issues: {issues:?}");
        }

        #[test]
        fn overlay_pointer_passes_through_and_selects_and_follows() {
            let app = a11y_app(tagged_pdf(), [800.0, 400.0]);
            app.a11y_active.set(true);
            let mut rt = a11y_rt(app);
            rt.frame(0.0);
            let doc = rt.state.tab().unwrap().doc.clone().unwrap();
            let tp = doc.text_page(0).unwrap();
            let line = tp.lines.iter().find(|l| tp.text_range(l.chars.clone()).contains("Hello")).expect("body line");
            let b = line.bbox;
            let (r, z, scroll) = {
                let v = view(&rt.state);
                (v.layout.page_rect(0), v.layout.zoom, v.scroll)
            };
            let to_screen = |x: f32, y: f32| (r.x0 + x * z - scroll[0], r.y0 + y * z - scroll[1]);
            let (sx, sy) = to_screen(b.x0 + 1.0, (b.y0 + b.y1) * 0.5);
            let (ex, ey) = to_screen(b.x1 - 1.0, (b.y0 + b.y1) * 0.5);
            rt.pointer_move(sx, sy);
            rt.frame(0.0);
            rt.pointer_down(sx, sy);
            rt.frame(0.0);
            rt.pointer_move(ex, ey);
            rt.frame(0.0);
            rt.pointer_up(ex, ey);
            rt.frame(0.0);
            assert!(view(&rt.state).selection.is_some_and(|s| !s.is_empty()), "drag over text still selects with overlay active");

            // A fresh runtime so the canvas click is a single click, not a double click after the drag.
            let app = a11y_app(tagged_pdf(), [800.0, 400.0]);
            app.a11y_active.set(true);
            let mut rt = a11y_rt(app);
            rt.frame(0.0);
            let doc = rt.state.tab().unwrap().doc.clone().unwrap();
            let link_rect = doc.links(0)[0].rect;
            let lx = (link_rect[0] + link_rect[2]) * 0.5;
            let ly = (link_rect[1] + link_rect[3]) * 0.5;
            let (r, z, scroll) = {
                let v = view(&rt.state);
                (v.layout.page_rect(0), v.layout.zoom, v.scroll)
            };
            let cx = r.x0 + lx * z - scroll[0];
            let cy = r.y0 + ly * z - scroll[1];
            rt.pointer_move(cx, cy);
            rt.frame(0.0);
            rt.pointer_down(cx, cy);
            rt.frame(0.0);
            rt.pointer_up(cx, cy);
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            assert_eq!(view(&rt.state).current_page(rt.state.viewport), 1, "clicking the link on the canvas still follows it");
        }

        #[test]
        fn overlay_follows_page_switches_and_drops_offscreen_pages() {
            let app = a11y_app(many_pages_pdf(8), [800.0, 600.0]);
            app.a11y_active.set(true);
            let mut rt = a11y_rt(app);
            rt.frame(0.0);
            let tree = rt.accessibility_tree();
            let first = page_overlay_keys(&tree);
            assert!(first.iter().any(|k| k == "page-a11y-0"), "first page overlay: {first:?}");
            assert!(first.len() <= reader_rune_view::a11y::MAX_A11Y_PAGES, "capped overlays: {first:?}");

            rt.update(|s, _| s.go_to_page(7, None));
            rt.frame(0.0);
            rt.frame(1.0 / 60.0);
            rt.frame(1.0 / 60.0);
            let tree = rt.accessibility_tree();
            let last = page_overlay_keys(&tree);
            assert!(last.iter().any(|k| k == "page-a11y-7"), "last page overlay: {last:?}");
            assert!(!last.iter().any(|k| k == "page-a11y-0"), "offscreen page dropped: {last:?}");
            assert!(last.len() <= reader_rune_view::a11y::MAX_A11Y_PAGES, "capped overlays: {last:?}");
        }
    }}
