//! The page view: pages laid out in a continuous scroll, drawn from previews and sharp tiles,
//! with selection and search highlights, and the scroll, pinch and selection gestures.

use reader_i18n::t;
use crate::app::App;
use crate::tab::{Tab, View};
use crate::tiles::Shown;
use reader_core::{Granularity, Point, Rect, Selection, TileKey, TileKind};
use rune::{Color, Cursor, Drag, El, GesturePhase, MagnifyEvent, Phase, PointerButton, PointerEvent, Spring, WheelEvent, el};
use rune_kit::Kit;
use std::sync::OnceLock;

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
    // The layer generation is part of the name: a toggle's new tiles are drawn over the old
    // ones for the moment both exist.
    let name = match key.kind {
        TileKind::Tile { col, row } => format!("t{}-{col}-{row}-{}", key.scale_q, key.layers),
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
fn page(app: &App, tab: &Tab, v: &View, i: usize, k: &Kit, focused: bool, held: Option<&crate::layout::Layout>) -> El {
    let l = held.unwrap_or(&v.layout);
    let r = l.page_rect(i);
    let z = l.zoom;
    let grid = l.arrange.grid();
    let mut e = k.elevate(el().key(format!("page-{i}")).absolute(r.x0, r.y0 - v.origin_y).size(r.width(), r.height()).fill(Color::WHITE), &k.elevation.raised);
    // Moving to a new layout: from where it was drawn, on the render thread.
    let flip = if held.is_some() { None } else { v.flip(i) };
    if let Some(f) = flip {
        e = e.origin(0.0, 0.0).live_offset(f.offset.smooth(f.spring)).live_scale(f.scale.smooth(f.spring)).live_opacity(f.opacity.smooth(f.spring));
    }
    let Some(doc) = &tab.doc else { return e };
    let id = doc.id();
    let generation = doc.layer_generation();
    // This layout's preview at the layers now, or the one the page had: another layout's while
    // it moves to this one (stretched), or the generation before a layer change until the new
    // one lands (a toggle never flashes a placeholder).
    let pk = crate::tiles::preview_key(l, id, i, generation);
    let preview = app.tiles.get(&pk).or_else(|| {
        app.tiles
            .iter()
            .filter(|(k, _)| k.doc == id && k.page as usize == i && k.kind == TileKind::Preview)
            .max_by_key(|(k, _)| (k.layers, k.scale_q))
            .map(|(_, s)| s)
    });
    if let Some(s) = preview {
        e = e.child(show(el().absolute(0.0, 0.0).size(r.width(), r.height()), s));
    } else if app.renderer.failed(&pk) {
        e = e.child(el().key("failed").absolute(0.0, 0.0).size(r.width(), r.height()).center().child(rune::text(t::page_failed()).font(k.ty.ui).color(ink().failed)));
    }
    // A page leaving the view goes on its preview: no tiles or GPU scene for its way off.
    if flip.is_some_and(|f| f.leaving) {
        return e;
    }
    // Older layers' tiles first, then older zooms', the current ones over them (the grid has
    // none). A layer change's new tiles paint over the old generation's as they land.
    let current_q = TileKey::quantize(z * app.scale);
    let mut tiles: Vec<(&TileKey, &Shown)> =
        if grid { Vec::new() } else { app.tiles.iter().filter(|(k, _)| k.doc == id && k.page as usize == i && matches!(k.kind, TileKind::Tile { .. })).collect() };
    tiles.sort_by_key(|(k, _)| (k.layers == generation, k.scale_q == current_q, match k.kind {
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
    // A playing video's picture over its poster, and a card where the PDF has none: page
    // content, so the page's flips and pinch carry them (only the focused pane draws them; a
    // player's frames can show in one place at a time).
    if focused && !grid {
        e = crate::media::page_content(app, doc, i, z, (r.width(), r.height()), e);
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
    // 3D models: each one's badge at rest, the open one in its place (nothing on a page without).
    if !grid {
        let top = v.scroll[1] - r.y0;
        e = crate::scene3d::view::page(tab, i, z, r.width(), [top, top + app.viewport[1] / v.pinch.min(1.0)], k, e);
    }
    let e = crate::edit::markup::overlay(app, i, z, k, e);
    crate::edit::crop::overlay(app, i, z, k, e)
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
    // A press on the pages outside the model open in its place: back to reading.
    if d.phase == Phase::Down {
        crate::scene3d::press_outside(s);
    }
    let mods = tx.mods();
    s.edit.sp.free = mods.shift;
    if crate::edit::crop::on_drag(s, d) || crate::edit::markup::on_drag(s, d, mods.alt) {
        return;
    }
    let Some(tab) = s.tab() else { return };
    let Some(doc) = tab.doc.clone() else { return };
    if tab.view.layout.is_empty() || tab.view.pinch != 1.0 {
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
            let click = tab.view.selection.is_none_or(|sel| sel.is_empty());
            if tab.view.selection.is_some_and(|sel| sel.is_empty()) {
                tab.view.selection = None;
            }
            // A click opens the 3D model there, else plays a video or sound, else picks
            // the annotation there (a highlight is pressed through to the text, so dragging
            // on it selects), else follows a link.
            if click && d.clicks <= 1 && crate::scene3d::click(s, p, [pt.x, pt.y]) {
                tx.focus_when_shown(crate::scene3d::view::VIEW, false);
                return;
            }
            if click && d.clicks <= 1 && (crate::media::click(s, p, [pt.x, pt.y]) || crate::edit::markup::click(s, p, [pt.x as f64, pt.y as f64]) || crate::nav::follow(s, tx, d.x, d.y)) {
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
    if let Some(h) = &app.handoff {
        let shown = app.tabs.iter().find(|t| Some(t.id) == h.from).map(|t| (t, &t.view));
        return pages(app, k, dark, None, shown, false).dir(rune::Direction::Ltr);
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
    // The browser's text recognition asking, working or failed: its pill alone says so.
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
    // A sound playing: its capsule in the lane, the pills above it so none overlaps another;
    // the floating panel in the pages' corner above them all.
    let capsule = crate::media::capsule(app, k, foot);
    let foot = foot + crate::media::capsule_room(app);
    let panel = crate::media::panel(app, k, foot);
    // Under them, actions that failed, each in an error pill that stays until it's closed
    // (DESIGN.md: errors), then a scan's notice.
    let below: Vec<El> = [crate::print::notice(app, k), crate::edit::replace::error_pill(app, k), crate::repair::error_pill(app, k), crate::edit::crop::error_pill(app, k), crate::media::error_pill(app, k), crate::chrome::gotor_pill(app, k), crate::scan::notice(app, k), crate::js::pill(app, k), web_ocr.and_then(|p| crate::ocr_view::pill(p, k))].into_iter().flatten().collect();
    over.extend(crate::chrome::pills(&notes, below, foot, k));
    over.extend(capsule);
    over.extend(panel);
    // A notice about the document under the top bar, as the phones' banner: repaired, else its
    // scripts not running, else its asking to open full screen (one at a time: the next shows
    // once the one before is closed).
    over.extend(crate::repair::notice(app, k).or_else(|| crate::js::notice(app, k)).or_else(|| crate::chrome::fullscreen_notice(app, k)));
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
        });
    if side.is_none() && let Some(h) = &app.handoff {
        // A wheel can retarget a scroll, but clicks must not hit-test the new page
        // against the previous one's pixels.
        let Some((tab, v)) = shown else {
            return body.child(crate::start::view(app, k, None).inert());
        };
        let [x, y] = h.scroll;
        let l = h.layout.as_deref().unwrap_or(&v.layout);
        let visible = l.range(y, y + app.viewport[1]);
        world = world.absolute(-x, v.origin_y - y).size(l.width, (l.height - v.origin_y).max(1.0));
        return body.child(world.children(visible.map(|i| page(app, tab, v, i, k, false, Some(l)))).inert());
    }
    body = body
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
            crate::chrome::page_menu_at(s, p.window_x, p.window_y, tx)
        })
        .on_pointer_move_local(move |s: &mut App, p: PointerEvent, tx: &mut rune::Tx| crate::split::route(s, side, |s| crate::nav::hover(s, p, tx)));
    let Some((tab, v)) = shown else {
        return body.child(crate::start::view(app, k, None));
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
        _ if crate::media::hovering(app) && app.space.is_none() && crate::edit::markup::cursor(app).is_none() => Cursor::Pointer,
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
    let mut media = Vec::new();
    for i in pages.clone().filter(passing).chain(pages.filter(|i| !passing(i))) {
        world = world.child(page(app, tab, v, i, k, focused, None));
        // Notes, as markers of one size in every frame, whatever the zoom (the pages leave
        // them out): over the page, not in it, so its scale doesn't stretch them. Media's
        // controls the same, over every page (nothing for a page without media).
        if !l.arrange.grid()
            && !v.flip(i).is_some_and(|f| f.leaving)
            && let Some(doc) = &tab.doc
        {
            world = world.children(crate::edit::notes::layer(app, v, doc, i, k, focused));
            crate::media::layer(app, v, doc, i, focused, &mut media);
        }
    }
    if !media.is_empty() {
        world = world.child(el().key("media").absolute(0.0, 0.0).size(l.width, (l.height - v.origin_y).max(1.0)).children(media));
    }
    body = body.child(world);
    body
}
