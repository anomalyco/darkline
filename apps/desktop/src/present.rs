//! Presenting: the tab's document one page at a time, full screen, with its `/Trans` transitions,
//! `/Dur` automatic advance and HUD (the core's clock-free machine, `reader_core::presentation`).
//! This module is the host: it keeps the session's state, renders the pages it needs on the
//! background worker (a tightly bounded cache around the page on screen), folds the machine's
//! effects onto Rune's window, and wakes exactly when something is due. It draws nothing:
//! `present_view.rs` reads [`snapshot`] and draws it.

use crate::app::App;
use crate::layout::Rotation;
use reader_core::presentation::{PresentationConfig, PresentationEffect, PresentationEvent, PresentationPhase};
use reader_core::transition::{NonFullScreenPageMode, PageMode, PageTransition, RectF, TransitionFrame, TransitionPlan};
use reader_core::{CancelToken, Document, LinkTarget, PageLink, Point, Presentation};
use rune::{Pixels, Tx};
use std::cell::Cell;
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};

/// Safety ceiling on one cached presentation frame's pixel count: 8K (7680x4320) on native so
/// 4K/5K/6K/8K displays render at full native physical pixels with zero downscaling, and 16M on
/// 32-bit wasm32 (still covering 4K and 5K).
#[cfg(not(target_arch = "wasm32"))]
const MAX_FRAME_PIXELS: f32 = 33_177_600.0;
#[cfg(target_arch = "wasm32")]
const MAX_FRAME_PIXELS: f32 = 16_777_216.0;

/// Maximum pixel extent on either axis, matching Rune's `ImageAtlas` `MAX_SIDE` (8192) so
/// ultra-wide stages never produce an unplaceable bitmap that renders black.
const MAX_FRAME_SIDE: f32 = 8192.0;

/// Maximum raster scale (device pixels per PDF point), matching `reader_core`'s rasterizer limit
/// so small-point slide formats (e.g. 16:9 Beamer 453x255 pt) stay native-sharp on 4K/5K screens.
const MAX_RENDER_SCALE: f32 = 64.0;

/// One completed background page render sent back to the UI thread. `bitmap` is `None` when
/// rendering failed or was cancelled so `in_flight` is still cleared for the matching generation.
type RenderDone = (usize, u64, bool, Option<reader_core::Bitmap>);

/// A page rendered for the presentation, its RGBA8 bytes kept both as a GPU image and on the CPU
/// (the reveal masks of Dissolve, Glitter and the diagonal Wipe copy cells between frames).
pub struct PageFrame {
    pub page: usize,
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
    pub rgba: Vec<u8>,
    /// True when rendered uncapped at native physical device pixels for the session's stage and
    /// scale, so the view can place it at exact 1:1 device pixels without bilinear resampling.
    pub exact: bool,
}

/// A transition playing: the plan sampled each frame, and the mask's own canvas for the styles
/// that reveal the new page through one.
pub struct ActiveTransition {
    pub from: usize,
    pub to: usize,
    pub plan: TransitionPlan,
    pub started_ms: u64,
    pub duration_ms: u64,
    pub mask_rgba: Vec<u8>,
    pub mask_pixels: Option<Pixels>,
    pub mask_size: [u32; 2],
    /// The progress the CPU mask was last painted to (`apply_delta_rgba` copies only what
    /// changed).
    pub mask_prev_t: f32,
    /// The progress the GPU mask holds: the CPU buffer and the texture are swapped each frame
    /// (`Pixels::replace`), so neither is ever copied whole.
    mask_gpu_t: f32,
}

/// One presentation of one document in one tab: everything the session needs, including the
/// channel the background pages come back on (a thread of the app's, or a Rune task in the
/// browser: `crate::background::spawn`).
pub struct Session {
    theme: reader_core::PageTheme,
    pub tab_id: u64,
    pub doc_id: u64,
    pub doc: Document,
    pub machine: Presentation,
    /// The tab's page when presentation began, and what its window looked like (side bar) so
    /// leaving puts it back.
    pub saved_page: usize,
    pub saved_was_fullscreen: bool,
    pub saved_sidebar: Option<bool>,
    pub saved_reading: bool,
    /// The window was asked to go full screen for the presentation, and full screen has since
    /// been seen: leaving it (the system's Esc) ends the presentation too.
    pub entered_fullscreen: bool,
    pub fullscreen_seen: bool,
    /// The stage in points, and device pixels per point.
    pub stage: [f32; 2],
    pub scale: f32,
    /// The page view's display rotation when the show began or last changed.
    pub rotation: Rotation,
    /// Rendered pages, keyed by page: at most the page on screen and its neighbours, and a
    /// transition's two ends (see `prune`).
    pub frames: HashMap<usize, PageFrame>,
    pub in_flight: HashSet<usize>,
    /// The document's layer generation the frames were drawn for: a layer change redraws them.
    layer_generation: u64,
    /// Monotonic generation bumped only when cached frames are invalidated (stage/scale/layers),
    /// so sub-pixel layout jitter never drops an in-flight render.
    render_gen: u64,
    tx: Sender<RenderDone>,
    rx: Receiver<RenderDone>,
    pub cancel: CancelToken,
    pub transition: Option<ActiveTransition>,
    pub now_ms: u64,
    pub wake_at_ms: Option<u64>,
    /// The timers the machine asked for after `wake_at_ms` (its HUD's hide and a page's hold can
    /// both be pending): a poll at a due time drops all of those and reads the machine once, so
    /// rescheduling a later deadline never loses one.
    wake_more: Vec<u64>,
    pub hover_link: Option<LinkTarget>,
}

/// Everything presentation keeps between frames. `Default` when nothing is being presented.
#[derive(Default)]
pub struct PresentState {
    /// The one presentation open, if any.
    active: Option<Session>,
    /// Documents whose full-screen notice was put away (by `Document::id`): for this run only.
    pub dismissed_fullscreen_notice: HashSet<u64>,
    /// The stage last laid out and its pixel scale, while presenting or not (a layout callback
    /// reports them): from these, a presentation starts full-size.
    stage: [f32; 2],
    scale: f32,
    reduced_motion: bool,
    /// Window full-screen state observed on every view pass (including when not presenting).
    full_screen: Cell<bool>,
    /// True after `exit` requested leaving full screen until the host confirms `false`,
    /// preventing stale async compositor frames (e.g. Wayland `xdg_toplevel::configure`) from
    /// flipping `full_screen` back to `true` before a rapid re-entry.
    leaving_full_screen: Cell<bool>,
}

/// Observe the window's current full-screen state on every frame (whether presenting or not) so
/// entering presentation always knows whether the window was already full screen beforehand.
pub fn observe_full_screen(s: &App, is_full_screen: bool) {
    if s.present.leaving_full_screen.get() {
        if !is_full_screen {
            s.present.leaving_full_screen.set(false);
            s.present.full_screen.set(false);
        }
        return;
    }
    s.present.full_screen.set(is_full_screen);
}

/// Whether a presentation is open (the keys' Presentation layer, and what the view draws).
pub fn is_active(s: &App) -> bool {
    tab_id(s).is_some()
}

pub fn tab_id(s: &App) -> Option<u64> {
    s.present.active.as_ref().map(|sess| sess.tab_id)
}

fn clock_ms(tx: &rune::Tx) -> u64 {
    (tx.clock() * 1000.0).max(0.0) as u64
}

/// The rectangle page `page` fills on `stage`: its whole size, turned by `rotation`,
/// aspect-fit and centred, as a presentation shows it.
pub fn page_rect_rotated(doc: &Document, page: usize, stage: [f32; 2], rotation: Rotation) -> RectF {
    let (w, h) = (stage[0].max(1.0), stage[1].max(1.0));
    let size = rotation.size(doc.page_size(page).unwrap_or_default());
    if !(size.w > 0.0 && size.h > 0.0) {
        return RectF::new(0.0, 0.0, w, h);
    }
    let k = (w / size.w).min(h / size.h);
    let (pw, ph) = (size.w * k, size.h * k);
    RectF::new((w - pw) * 0.5, (h - ph) * 0.5, pw, ph)
}

/// The rectangle page `page` fills on `stage`, upright.
pub fn page_rect(doc: &Document, page: usize, stage: [f32; 2]) -> RectF {
    page_rect_rotated(doc, page, stage, Rotation::Cw0)
}

/// A stage point mapped to page space on `page` through `rotation` (None off the page's
/// rectangle).
fn page_point(doc: &Document, page: usize, stage: [f32; 2], rotation: Rotation, x: f32, y: f32) -> Option<[f32; 2]> {
    let r = page_rect_rotated(doc, page, stage, rotation);
    if r.is_empty() {
        return None;
    }
    let size = doc.page_size(page).ok()?;
    if !(size.w > 0.0 && size.h > 0.0) {
        return None;
    }
    let display = rotation.size(size);
    let dx = (x - r.x) / r.w * display.w;
    let dy = (y - r.y) / r.h * display.h;
    if !(dx >= 0.0 && dy >= 0.0 && dx <= display.w && dy <= display.h) {
        return None;
    }
    let p = rotation.to_page(Point::new(dx, dy), size);
    Some([p.x, p.y])
}

/// The link on `page` under page point `pt`, if any.
fn link_at(doc: &Document, page: usize, pt: [f32; 2]) -> Option<PageLink> {
    doc.links(page).iter().find(|l| pt[0] >= l.rect[0] && pt[0] <= l.rect[2] && pt[1] >= l.rect[1] && pt[1] <= l.rect[3]).cloned()
}

/// The pages a session keeps: the page on screen, the ones either side (the machine pre-renders
/// the next), and an in-flight transition's pair. Everything else is let go at once.
fn keep_page(current: usize, from: Option<usize>, to: Option<usize>, page: usize) -> bool {
    page == current || page + 1 == current || page == current + 1 || Some(page) == from || Some(page) == to
}

fn window_of(sess: &Session) -> (usize, Option<usize>, Option<usize>) {
    let (from, to) = match &sess.transition {
        Some(t) => (Some(t.from), Some(t.to)),
        None => (None, None),
    };
    (sess.machine.current_page(), from, to)
}

/// Enter presentation on the active tab, from its page. Nothing is read from the document beyond
/// its pages' `/Trans` and `/Dur` dictionaries (once, here): a document that is never presented
/// pays nothing.
pub fn enter(s: &mut App, tx: &mut Tx) {
    if is_active(s) {
        return;
    }
    let saved_reading = crate::reading::active(s);
    // The presentation shows the pages: out of reading mode first, so the page it starts on is
    // the one reading had reached.
    crate::reading::leave(s);
    let (tab_id, doc, page, rotation, saved_sidebar, saved_was_fullscreen, stage, scale, now_ms) = {
        let Some(tab) = s.tab() else { return };
        let Some(doc) = tab.doc.clone() else { return };
        let count = doc.page_count();
        if count == 0 {
            return;
        }
        // The pages start at the view's size (full screen reports its own next frame).
        let stage = if s.viewport[0] > 0.0 { s.viewport } else { s.present.stage };
        let scale = if s.scale > 0.0 { s.scale } else { s.present.scale.max(1.0) };
        (tab.id, doc, tab.view.current_page(s.viewport).min(count - 1), tab.view.rotation(), s.sidebar, s.present.full_screen.get(), stage, scale, clock_ms(tx))
    };
    // Close any document overlays that draw above the presentation layer (3D modal, fullscreen
    // media) and drop focus from any hidden document control or text field.
    crate::scene3d::deactivate(s);
    crate::media::hidden(&mut s.media, doc.id());
    tx.blur();
    let count = doc.page_count();
    // Read here and nowhere else: a document opened and read pays none of this.
    let pages: Vec<_> = (0..count).map(|p| doc.page_presentation(p)).collect();
    let info = doc.info();
    let reduced = s.present.reduced_motion;
    let machine = Presentation::new(
        PresentationConfig { page_count: count, reduced_motion: reduced, loop_at_end: false, ..Default::default() },
        pages,
        info.non_full_screen_page_mode,
    );
    let (send, rx) = channel();
    let layer_generation = doc.layer_generation();
    // Freeze the full resolved theme (Sepia, Sage, Custom, inverted night) for the show.
    let theme = s.page_theme();
    s.present.active = Some(Session {
        theme,
        tab_id,
        doc_id: doc.id(),
        doc,
        machine,
        saved_page: page,
        saved_was_fullscreen,
        saved_sidebar: Some(saved_sidebar),
        saved_reading,
        entered_fullscreen: false,
        fullscreen_seen: false,
        stage,
        scale,
        rotation,
        frames: HashMap::new(),
        in_flight: HashSet::new(),
        layer_generation,
        render_gen: 0,
        tx: send,
        rx,
        cancel: CancelToken::new(),
        transition: None,
        now_ms,
        wake_at_ms: None,
        wake_more: Vec::new(),
        hover_link: None,
    });
    step_event(s, tx, PresentationEvent::Enter { page });
    pre_render(s, page);
    pre_render(s, page.saturating_sub(1));
    pre_render(s, page + 1);
    s.mark_dirty();
}

/// Leave presentation: the tab's own view goes to the page on screen, its side bar and page mode
/// come back as the document asked, and the cached bitmaps go.
pub fn exit(s: &mut App, tx: &mut Tx) {
    let Some(mut sess) = s.present.active.take() else { return };
    let count = sess.doc.page_count();
    let fx = sess.machine.step(PresentationEvent::Exit, sess.now_ms);
    let mut restore = None;
    for f in fx {
        if let PresentationEffect::ExitFullScreen { restore_page_mode } = f {
            restore = restore_page_mode;
        }
    }
    if !sess.saved_was_fullscreen && sess.entered_fullscreen {
        let leave = s.present.full_screen.get() || !sess.fullscreen_seen;
        if leave {
            tx.set_full_screen(false);
        }
        s.present.full_screen.set(false);
        s.present.leaving_full_screen.set(leave);
    }
    let page = sess.machine.current_page().min(count.saturating_sub(1));
    // Renders still on their way stop now; what they were drawing goes with the session.
    sess.cancel.cancel();
    // Only a document that asked to open full screen puts back the panels it names.
    let from_fullscreen = sess.doc.info().page_mode == Some(PageMode::FullScreen);
    let saved_sidebar = sess.saved_sidebar;
    let resume_reading = sess.saved_reading;
    if let Some(i) = s.tabs.iter().position(|t| t.id == sess.tab_id) {
        s.active = i;
        let (prefs, app_dark) = (s.page_prefs, s.app_dark());
        let changed = s.tabs[i].apply_page_theme_prefs(prefs, app_dark);
        s.go_to_page(page, None);
        if changed {
            crate::tiles::jumped(s);
            crate::menu::sync(s);
        }
        if let Some(t) = s.tabs.get_mut(i) {
            t.reading.resume = resume_reading;
        }
    }
    if from_fullscreen {
        match restore.unwrap_or_default() {
            NonFullScreenPageMode::UseOutlines => crate::edit::show_panel_transient(s, crate::edit::Panel::Outline),
            NonFullScreenPageMode::UseThumbs => crate::edit::show_panel_transient(s, crate::edit::Panel::Pages),
            NonFullScreenPageMode::UseOC => crate::edit::show_panel_transient(s, crate::edit::Panel::Layers),
            NonFullScreenPageMode::UseNone => {
                s.sidebar = false;
                crate::tiles::sync(s);
            }
        }
    } else if let Some(sidebar) = saved_sidebar {
        s.sidebar = sidebar;
    }
    sess.frames.clear();
    s.mark_dirty();
}

/// The active view's rotation changed while presenting: draw the pages turned from now on and
/// render the cached window again at the rotated fit.
pub fn rotation_changed(s: &mut App) {
    let Some(mut sess) = s.present.active.take() else { return };
    let rotation = s.tabs.iter().find(|t| t.id == sess.tab_id).map_or(sess.rotation, |t| t.view.rotation());
    if rotation == sess.rotation {
        s.present.active = Some(sess);
        return;
    }
    sess.rotation = rotation;
    sess.render_gen = sess.render_gen.wrapping_add(1);
    sess.cancel.cancel();
    sess.cancel = CancelToken::new();
    sess.frames.clear();
    sess.in_flight.clear();
    sess.transition = None;
    s.present.active = Some(sess);
    let page = s.present.active.as_ref().map_or(0, |x| x.machine.current_page());
    pre_render(s, page);
    pre_render(s, page.saturating_sub(1));
    pre_render(s, page + 1);
    s.mark_dirty();
}

/// Step the machine with one event at the session's current clock.
pub fn step_event(s: &mut App, tx: &mut Tx, ev: PresentationEvent) {
    // Leaving is the host's: the tab, the window and the cache go with it.
    if ev == PresentationEvent::Exit {
        return exit(s, tx);
    }
    let now = clock_ms(tx);
    let Some(mut sess) = s.present.active.take() else { return };
    sess.now_ms = sess.now_ms.max(now);
    let effects = sess.machine.step(ev, sess.now_ms);
    s.present.active = Some(sess);
    apply(s, tx, effects);
}

/// The machine's effects, on the window and the cache.
fn apply(s: &mut App, tx: &mut Tx, effects: Vec<PresentationEffect>) {
    for f in effects {
        match f {
            PresentationEffect::EnterFullScreen => {
                let already = s.present.active.as_ref().is_some_and(|sess| sess.saved_was_fullscreen);
                if !already {
                    if let Some(sess) = s.present.active.as_mut() {
                        sess.entered_fullscreen = true;
                    }
                    tx.set_full_screen(true);
                }
            }
            // The session's own saved state decides where full screen goes back to (`exit`).
            PresentationEffect::ExitFullScreen { .. } => {}
            PresentationEffect::PreRender { page } => pre_render(s, page),
            PresentationEffect::StartTransition { from, to, transition } => begin_transition(s, from, to, transition),
            PresentationEffect::SnapToPage { page } | PresentationEffect::FinishTransition { page } => {
                if let Some(sess) = s.present.active.as_mut() {
                    sess.transition = None;
                }
                pre_render(s, page);
            }
            PresentationEffect::HudVisible(_) => {}
            PresentationEffect::WakeAt { ms } => {
                if let Some(sess) = s.present.active.as_mut() {
                    add_wake(sess, ms);
                }
            }
            PresentationEffect::ExternalNamed(action) => external(s, tx, action),
        }
    }
}

/// Print, Back and Forward: the tab's own history and the system's print dialog, never a page.
fn external(s: &mut App, tx: &mut Tx, action: reader_core::NamedAction) {
    match action {
        reader_core::NamedAction::GoBack => crate::nav::back(s),
        reader_core::NamedAction::GoForward => crate::nav::forward(s),
        reader_core::NamedAction::Print if crate::commands::built("print") => crate::print::open(s, tx),
        _ => {}
    }
}

/// Start rendering `page` on the background worker, at the stage's pixel size, unless it is
/// cached or already on its way.
fn pre_render(s: &mut App, page: usize) {
    let Some(sess) = s.present.active.as_mut() else { return };
    if page >= sess.doc.page_count() || sess.frames.contains_key(&page) {
        return;
    }
    let (w, h) = (sess.stage[0], sess.stage[1]);
    if w < 2.0 || h < 2.0 {
        return;
    }
    if !sess.in_flight.insert(page) {
        return;
    }
    let doc = sess.doc.clone();
    let send = sess.tx.clone();
    let cancel = sess.cancel.clone();
    let render_gen = sess.render_gen;
    let theme = sess.theme;
    let size = doc.page_size(page).unwrap_or_default();
    if !(size.w > 0.0 && size.h > 0.0) {
        sess.in_flight.remove(&page);
        return;
    }
    // Target the stage's exact physical pixel box so the slide renders at native display DPI
    // and can be drawn 1:1 without bilinear resampling. The fit is of the turned display size,
    // while the render request stays in core page space and is turned when drawn.
    let rotation = sess.rotation;
    let sw_px = (sess.stage[0] * sess.scale).round().max(1.0);
    let sh_px = (sess.stage[1] * sess.scale).round().max(1.0);
    let display = rotation.size(size);
    let fit_scale = (sw_px / display.w).min(sh_px / display.h);
    let capped = (MAX_FRAME_PIXELS / (size.w * size.h))
        .sqrt()
        .min(MAX_FRAME_SIDE / size.w)
        .min(MAX_FRAME_SIDE / size.h);
    let scale = fit_scale.min(capped.max(0.1)).clamp(0.1, MAX_RENDER_SCALE);
    let exact = (scale - fit_scale).abs() <= 1e-4;
    // Whole pixels only: a page's size at `scale` is rarely whole, and a render rounds it up, its
    // last column or row only partly page and the rest paper white, which the black stage showed
    // as a light seam along the slide's edge. A part of a pixel less of the page is never seen.
    let whole = |v: f32| (v + 1e-3).floor().max(1.0) as u32;
    let max_side = MAX_FRAME_SIDE as u32;
    let (max_rw, max_rh) = if rotation.swaps_axes() { (sh_px as u32, sw_px as u32) } else { (sw_px as u32, sh_px as u32) };
    let rw = whole(size.w * scale).min(max_rw).min(max_side);
    let rh = whole(size.h * scale).min(max_rh).min(max_side);
    let region = reader_core::PixelRect::new(0, 0, rw, rh);
    let _ = crate::background::spawn("present-page", move || {
        reader_core::memtag::set(reader_core::memtag::Tag::Render);
        let req = reader_core::RenderRequest { theme, ..reader_core::RenderRequest::page(page, scale).region(region) };
        let bitmap = doc.render(&req, &cancel).ok();
        let _ = send.send((page, render_gen, exact, bitmap));
        crate::ocr::wake();
    });
}

/// Build the plan for a transition and its mask canvas, from the pages' placements on the stage.
fn begin_transition(s: &mut App, from: usize, to: usize, transition: PageTransition) {
    let Some(mut sess) = s.present.active.take() else { return };
    let old = page_rect_rotated(&sess.doc, from, sess.stage, sess.rotation);
    let new = page_rect_rotated(&sess.doc, to, sess.stage, sess.rotation);
    // The style is already the one Reduce Motion allows (the machine applied it).
    let plan = TransitionPlan::new(transition, false, from, to, sess.stage, old, new);
    let duration_ms = plan.duration_ms();
    let (mask_rgba, mask_pixels, mask_size) = match plan.mask() {
        Some(_) => match sess.frames.get(&to).map(|f| [f.width, f.height]) {
            Some([w, h]) if w > 0 && h > 0 => {
                let bytes = vec![0u8; w as usize * h as usize * 4];
                let px = Pixels::from_rgba(w, h, vec![0u8; bytes.len()]);
                (bytes, Some(px), [w, h])
            }
            // The new page is still on its way: the mask is built when its frame arrives.
            _ => (Vec::new(), None, [0, 0]),
        },
        None => (Vec::new(), None, [0, 0]),
    };
    sess.transition = Some(ActiveTransition {
        from,
        to,
        plan,
        started_ms: sess.now_ms,
        duration_ms,
        mask_rgba,
        mask_pixels,
        mask_size,
        mask_prev_t: 0.0,
        mask_gpu_t: 0.0,
    });
    s.present.active = Some(sess);
    pre_render(s, from);
    pre_render(s, to);
}

/// Paint the reveal mask up to the transition's progress, copying only the cells that changed.
fn update_mask(s: &mut App) {
    let Some(sess) = s.present.active.as_mut() else { return };
    let Session { transition, frames, now_ms, .. } = sess;
    let Some(t) = transition.as_mut() else { return };
    if t.plan.mask().is_none() {
        return;
    }
    let Some(new) = frames.get(&t.to) else { return };
    let need = new.width as usize * new.height as usize * 4;
    if need == 0 {
        return;
    }
    if t.mask_pixels.is_none() || t.mask_rgba.len() != need {
        t.mask_rgba = vec![0u8; need];
        t.mask_size = [new.width, new.height];
        t.mask_prev_t = 0.0;
        t.mask_gpu_t = 0.0;
        t.mask_pixels = Some(Pixels::from_rgba(new.width, new.height, vec![0u8; need]));
    }
    let progress = if t.duration_ms == 0 {
        1.0
    } else {
        ((now_ms.saturating_sub(t.started_ms)) as f32 / t.duration_ms as f32).clamp(0.0, 1.0)
    };
    if progress <= t.mask_gpu_t {
        return;
    }
    let Some(px) = t.mask_pixels.as_ref() else { return };
    if let Some(mask) = t.plan.mask() {
        mask.apply_delta_rgba(&mut t.mask_rgba, &new.rgba, new.width, new.height, t.mask_prev_t, progress);
    }
    // The painted buffer becomes the texture and the texture's own bytes come back as the next
    // spare: a swap, never a copy of a whole page per frame.
    let painted = std::mem::take(&mut t.mask_rgba);
    t.mask_rgba = px.replace(new.width, new.height, painted);
    t.mask_prev_t = t.mask_gpu_t;
    t.mask_gpu_t = progress;
    if t.mask_rgba.len() != need {
        t.mask_rgba = vec![0u8; need];
        t.mask_prev_t = 0.0;
    }
}

/// Let go of every page outside the window the session keeps.
fn prune(s: &mut App) {
    let Some(sess) = s.present.active.as_mut() else { return };
    let (current, from, to) = window_of(sess);
    let keep = |p: &usize| keep_page(current, from, to, *p);
    let evicted: Vec<usize> = sess.frames.keys().copied().filter(|p| !keep(p)).collect();
    sess.frames.retain(|p, _| keep(p));
    sess.in_flight.retain(keep);
    for page in evicted {
        sess.machine.evict_ready(page);
    }
}

/// Keep a deadline the machine asked for, the earliest in `wake_at_ms` and the rest beside it.
fn add_wake(sess: &mut Session, ms: u64) {
    match sess.wake_at_ms {
        None => sess.wake_at_ms = Some(ms),
        Some(at) if at == ms => {}
        Some(at) if at > ms => {
            sess.wake_more.push(at);
            sess.wake_at_ms = Some(ms);
        }
        Some(_) => sess.wake_more.push(ms),
    }
}

/// What the presentation's worker sent, the machine's timers, and the effects they cause. True
/// when the view changed (a frame arrived, a timer fired, a transition is playing).
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    if s.present.active.is_none() {
        return false;
    }
    // Its tab left, or its document was replaced (an edit, a reload): the presentation ends.
    let gone = s.present.active.as_ref().is_some_and(|x| match s.tabs.iter().find(|t| t.id == x.tab_id) {
        Some(tab) => tab.doc.as_ref().is_none_or(|d| d.id() != x.doc_id),
        None => true,
    });
    if gone {
        exit(s, tx);
        return true;
    }
    let now = clock_ms(tx);
    let mut ready = Vec::new();
    let mut changed = false;
    let (due, transitioning, relaid) = {
        let Some(sess) = s.present.active.as_mut() else { return false };
        sess.now_ms = sess.now_ms.max(now);
        // A layer change redraws every cached page, as the page view's tiles are.
        let generation = sess.doc.layer_generation();
        let relaid = generation != sess.layer_generation;
        if relaid {
            sess.layer_generation = generation;
            sess.render_gen = sess.render_gen.wrapping_add(1);
            sess.cancel.cancel();
            sess.cancel = CancelToken::new();
            sess.frames.clear();
            sess.in_flight.clear();
        }
        let want_gen = sess.render_gen;
        while let Ok((page, rid, exact, bitmap)) = sess.rx.try_recv() {
            if rid != want_gen {
                continue;
            }
            sess.in_flight.remove(&page);
            let Some(bitmap) = bitmap else { continue };
            changed = true;
            let (current, from, to) = window_of(sess);
            if !keep_page(current, from, to, page) {
                continue;
            }
            let (w, h) = (bitmap.width, bitmap.height);
            let rgba = bitmap.data;
            if w == 0 || h == 0 || rgba.len() != w as usize * h as usize * 4 {
                continue;
            }
            let pixels = Pixels::from_rgba(w, h, rgba.clone());
            sess.frames.insert(page, PageFrame { page, width: w, height: h, pixels, rgba, exact });
            ready.push(page);
        }
        // A due timer reads the machine once, which fires every timer due now; deadlines still
        // ahead are kept, the earliest first.
        sess.wake_more.retain(|at| *at > sess.now_ms);
        let due = sess.wake_at_ms.is_some_and(|at| sess.now_ms >= at);
        if due {
            let next = sess.wake_more.iter().copied().min();
            if let Some(next) = next {
                sess.wake_more.retain(|at| *at != next);
            }
            sess.wake_at_ms = next;
        }
        (due, matches!(sess.machine.phase(), PresentationPhase::Transitioning { .. }), relaid)
    };
    if relaid {
        let page = s.present.active.as_ref().map_or(0, |x| x.machine.current_page());
        pre_render(s, page);
        pre_render(s, page.saturating_sub(1));
        pre_render(s, page + 1);
        changed = true;
    }
    for page in ready {
        step_event(s, tx, PresentationEvent::PageReady { page });
        changed = true;
    }
    let playing = s.present.active.as_ref().is_some_and(|x| matches!(x.machine.phase(), PresentationPhase::Transitioning { .. }));
    if due || transitioning || playing {
        step_event(s, tx, PresentationEvent::Tick);
        changed = true;
    }
    update_mask(s);
    prune(s);
    let Some(sess) = s.present.active.as_ref() else { return changed };
    if matches!(sess.machine.phase(), PresentationPhase::Transitioning { .. }) {
        // A transition is drawn frame by frame; the mask copies only the cells that revealed.
        tx.wake_after(std::time::Duration::from_millis(8));
        changed = true;
    } else if sess.machine.has_auto_advance() && !sess.machine.is_paused() && sess.machine.hud_visible() {
        // The HUD's progress line moves with every frame of the hold.
        tx.wake_after(std::time::Duration::from_millis(33));
        changed = true;
    } else if let Some(at) = sess.wake_at_ms {
        if at > sess.now_ms {
            tx.wake_at(at as f64 / 1000.0);
        } else {
            tx.wake_after(std::time::Duration::from_millis(1));
        }
    }
    changed
}

/// The window's stage (its size in points and pixel scale), Reduce Motion and full-screen state,
/// as the view sees them each frame. A presentation follows the size (its cached pages are the
/// old size, so they are let go and rendered again) and ends if the system left full screen.
pub fn sync_stage(s: &mut App, tx: &mut Tx, stage: [f32; 2], scale: f32, reduced_motion: bool, is_full_screen: bool) {
    let stage = [stage[0].max(0.0), stage[1].max(0.0)];
    let scale = if scale.is_finite() && scale > 0.1 { scale } else { 1.0 };
    s.present.stage = stage;
    s.present.scale = scale;
    let motion_changed = s.present.reduced_motion != reduced_motion;
    s.present.reduced_motion = reduced_motion;
    let Some(mut sess) = s.present.active.take() else { return };
    observe_full_screen(s, is_full_screen);
    let old_px = [(sess.stage[0] * sess.scale).round(), (sess.stage[1] * sess.scale).round()];
    let new_px = [(stage[0] * scale).round(), (stage[1] * scale).round()];
    let moved = (new_px[0] - old_px[0]).abs() >= 1.0
        || (new_px[1] - old_px[1]).abs() >= 1.0
        || (scale - sess.scale).abs() > 1e-3;
    if moved {
        sess.stage = stage;
        sess.scale = scale;
    }
    if is_full_screen && !s.present.leaving_full_screen.get() {
        sess.fullscreen_seen = true;
    }
    let left_fullscreen = (sess.entered_fullscreen || sess.saved_was_fullscreen) && sess.fullscreen_seen && !is_full_screen;
    let page = sess.machine.current_page();
    s.present.active = Some(sess);
    if motion_changed {
        step_event(s, tx, PresentationEvent::SetReducedMotion(reduced_motion));
    }
    if left_fullscreen {
        exit(s, tx);
        return;
    }
    if moved {
        let page = s.present.active.as_ref().map_or(page, |x| x.machine.current_page());
        if let Some(sess) = s.present.active.as_mut() {
            sess.render_gen = sess.render_gen.wrapping_add(1);
            sess.cancel.cancel();
            sess.cancel = CancelToken::new();
            sess.frames.clear();
            sess.in_flight.clear();
        }
        pre_render(s, page);
        pre_render(s, page.saturating_sub(1));
        pre_render(s, page + 1);
    }
}

/// A click at stage point `(x, y)`: a link there is followed (its first target and its `/Next`
/// chain), anything else turns to the next page.
pub fn click_at(s: &mut App, tx: &mut Tx, x: f32, y: f32) {
    let hit = {
        let Some(sess) = s.present.active.as_ref() else { return };
        let page = sess.machine.current_page();
        page_point(&sess.doc, page, sess.stage, sess.rotation, x, y).and_then(|pt| link_at(&sess.doc, page, pt)).map(|link| (page, link))
    };
    // A link is the click's: never also a page turn, even when nothing came of it.
    if let Some((page, link)) = hit {
        crate::nav::follow_link(s, tx, page, &link);
        return;
    }
    step_event(s, tx, PresentationEvent::Next);
}

/// The pointer at stage point `(x, y)`: the link under it (for the pill and the hand), and the
/// HUD shown (the machine's own timing hides it again).
pub fn hover_at(s: &mut App, tx: &mut Tx, x: f32, y: f32) {
    let hit = {
        let Some(sess) = s.present.active.as_ref() else { return };
        let page = sess.machine.current_page();
        page_point(&sess.doc, page, sess.stage, sess.rotation, x, y).and_then(|pt| link_at(&sess.doc, page, pt)).map(|l| l.target)
    };
    if let Some(sess) = s.present.active.as_mut() {
        sess.hover_link = hit;
    }
    step_event(s, tx, PresentationEvent::PointerMoved);
}

/// The link the pointer is over, while presenting (the pill's address).
pub fn hover_link(s: &App) -> Option<&LinkTarget> {
    s.present.active.as_ref()?.hover_link.as_ref()
}

/// Whether the active tab's document asked for `/PageMode /FullScreen` and its notice has not
/// been dismissed yet (and we aren't already presenting).
pub fn should_show_fullscreen_notice(s: &App) -> bool {
    if is_active(s) {
        return false;
    }
    let Some(doc) = s.tab().and_then(|t| t.doc.as_ref()) else { return false };
    if s.present.dismissed_fullscreen_notice.contains(&doc.id()) {
        return false;
    }
    doc.info().page_mode == Some(PageMode::FullScreen)
}

/// Put the full-screen notice away for the active tab's document (this run only).
pub fn dismiss_fullscreen_notice(s: &mut App) {
    if let Some(id) = s.tab().and_then(|t| t.doc.as_ref()).map(|d| d.id()) {
        s.present.dismissed_fullscreen_notice.insert(id);
    }
}

/// What `present_view.rs` draws: the machine's state, the transition's frame and layers, and the
/// images they use.
pub struct Snapshot<'a> {
    pub page: usize,
    pub page_count: usize,
    pub hud_visible: bool,
    pub is_paused: bool,
    pub has_auto_advance: bool,
    pub auto_advance_progress: Option<f32>,
    pub transition: Option<TransitionFrame>,
    /// The transition's old and new pages, and the page on screen.
    pub old: Option<&'a Pixels>,
    pub new: Option<&'a Pixels>,
    pub current: Option<&'a Pixels>,
    /// True when `current` was rendered uncapped for `stage`/`scale` and can be drawn 1:1.
    pub current_exact: bool,
    /// Stage size in points and pixel scale the session's frames were rendered for.
    pub stage: [f32; 2],
    pub scale: f32,
    /// The page view's display rotation the frames are drawn turned by.
    pub rotation: Rotation,
    /// The reveal mask (Dissolve, Glitter, diagonal Wipe), already painted to this frame.
    pub mask: Option<&'a Pixels>,
    pub mask_size: [u32; 2],
    pub hover_link: Option<&'a LinkTarget>,
}

/// The session's state for the view, or `None` when nothing is being presented.
pub fn snapshot(s: &App) -> Option<Snapshot<'_>> {
    let sess = s.present.active.as_ref()?;
    let page = sess.machine.current_page();
    let transition = sess.transition.as_ref().map(|t| {
        let at = if t.duration_ms == 0 {
            1.0
        } else {
            ((sess.now_ms.saturating_sub(t.started_ms)) as f32 / t.duration_ms as f32).clamp(0.0, 1.0)
        };
        t.plan.sample(at)
    });
    let current_frame = sess.frames.get(&page);
    Some(Snapshot {
        page,
        page_count: sess.doc.page_count(),
        hud_visible: sess.machine.hud_visible(),
        is_paused: sess.machine.is_paused(),
        has_auto_advance: sess.machine.has_auto_advance(),
        auto_advance_progress: sess.machine.auto_advance_progress(sess.now_ms),
        transition,
        old: sess.transition.as_ref().and_then(|t| sess.frames.get(&t.from)).map(|f| &f.pixels),
        new: sess.transition.as_ref().and_then(|t| sess.frames.get(&t.to)).map(|f| &f.pixels),
        current: current_frame.map(|f| &f.pixels),
        current_exact: current_frame.is_some_and(|f| f.exact),
        stage: sess.stage,
        scale: sess.scale,
        rotation: sess.rotation,
        mask: sess.transition.as_ref().and_then(|t| t.mask_pixels.as_ref()),
        mask_size: sess.transition.as_ref().map_or([0, 0], |t| t.mask_size),
        hover_link: sess.hover_link.as_ref(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rune::el::FullScreenRequest;
    use std::time::{Duration, Instant};

    fn make_pdf(width: f32, height: f32) -> Vec<u8> {
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let mut push_obj = |body: &[u8]| {
            offsets.push(pdf.len());
            pdf.extend_from_slice(body);
        };
        push_obj(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        push_obj(b"2 0 obj << /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >> endobj\n");
        push_obj(
            format!(
                "3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Resources << /Font << /F1 6 0 R >> >> /Contents 5 0 R >> endobj\n"
            )
            .as_bytes(),
        );
        push_obj(format!("4 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] >> endobj\n").as_bytes());
        let content = format!("BT /F1 24 Tf 36 {} Td (Clarity Check 12345) Tj ET\n", (height - 60.0).max(12.0));
        push_obj(format!("5 0 obj << /Length {} >>\nstream\n{content}\nendstream\nendobj\n", content.len()).as_bytes());
        push_obj(b"6 0 obj << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >> endobj\n");
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
        pdf
    }

    /// A turned presentation page fills the stage by its turned size, and stage points map back
    /// through the rotation to core page space (off-page points rejected).
    #[test]
    fn rotated_presentation_pages_fit_and_map_points() {
        let doc = Document::from_bytes(make_pdf(960.0, 540.0), None).expect("open pdf");
        let raw = doc.page_size(0).expect("page size");
        let stage = [800.0, 900.0];
        for rotation in Rotation::ALL {
            let disp = rotation.size(raw);
            let r = page_rect_rotated(&doc, 0, stage, rotation);
            let k = (stage[0] / disp.w).min(stage[1] / disp.h);
            assert!((r.w - disp.w * k).abs() < 1e-3 && (r.h - disp.h * k).abs() < 1e-3, "{rotation:?}: {r:?}");
            assert!((r.x + r.w * 0.5 - stage[0] * 0.5).abs() < 1e-3 && (r.y + r.h * 0.5 - stage[1] * 0.5).abs() < 1e-3, "{rotation:?}: not centred");
            let centre = page_point(&doc, 0, stage, rotation, stage[0] * 0.5, stage[1] * 0.5).expect("centre on page");
            assert!((centre[0] - raw.w * 0.5).abs() < 1e-3 && (centre[1] - raw.h * 0.5).abs() < 1e-3, "{rotation:?}: centre {centre:?}");
            let corner = page_point(&doc, 0, stage, rotation, r.x + 1.0, r.y + 1.0).expect("corner on page");
            let want = rotation.to_page(Point::new(1.0 / k, 1.0 / k), raw);
            assert!((corner[0] - want.x).abs() < 1e-3 && (corner[1] - want.y).abs() < 1e-3, "{rotation:?}: corner {corner:?} vs {want:?}");
            assert!(page_point(&doc, 0, stage, rotation, r.x - 1.0, r.y + 1.0).is_none(), "{rotation:?}: off-page point accepted");
        }
    }

    fn open_pdf(rt: &mut rune::Runtime<App>, width: f32, height: f32) {
        rt.update(|s, _| {
            let doc = reader_core::Document::from_bytes(make_pdf(width, height), None).expect("open pdf");
            let sizes = std::sync::Arc::new(doc.page_sizes_quick(&[]).0);
            let k = crate::app::sanitize_text_scale(s.text_scale);
            let mut tab = crate::tab::Tab::new(1, std::path::PathBuf::from("slides.pdf"));
            tab.doc = Some(doc);
            tab.view.layout = crate::layout::Layout::new(sizes, 1.0 / k, s.viewport, s.scale);
            tab.view.ui_scale = k;
            tab.view.placed = true;
            tab.view.viewport = s.viewport;
            s.tabs = vec![tab];
            s.active = 0;
        });
        for _ in 0..3 {
            rt.frame(1.0 / 60.0);
        }
    }

    fn wait_present_frame(rt: &mut rune::Runtime<App>) -> (u32, u32) {
        let deadline = Instant::now() + Duration::from_secs(5);
        while Instant::now() < deadline {
            rt.frame(1.0 / 60.0);
            if let Some(size) = snapshot(&rt.state).and_then(|s| s.current).map(|px| px.size()) {
                // One more frame so present_view draws the landed snap.current.
                rt.frame(1.0 / 60.0);
                return size;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!(
            "presentation frame never landed (in_flight={:?}, stage={:?}, scale={})",
            rt.state.present.active.as_ref().map(|a| &a.in_flight),
            rt.state.present.active.as_ref().map(|a| a.stage),
            rt.state.present.active.as_ref().map_or(0.0, |a| a.scale),
        );
    }

    /// #738: Entering and exiting presentation repeatedly must exit full screen every time,
    /// including when maximized or when the Wayland compositor delivers unfullscreen asynchronously.
    #[test]
    fn repeated_present_cycles_exit_fullscreen_every_time() {
        crate::init_headless_process();
        let mut rt = crate::build_headless_app((1180.0, 860.0)).headless_runtime((1180.0, 860.0), rune::Env::new(false, 1.0));
        rt.frame(1.0 / 60.0);
        open_pdf(&mut rt, 960.0, 540.0);

        // Cycle 1: F5 -> compositor confirms fullscreen -> Esc -> must request Set(false).
        rt.update(enter);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.take_full_screen_request(), Some(FullScreenRequest::Set(true)), "cycle 1 enter");
        rt.set_full_screen(true);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        rt.update(exit);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.take_full_screen_request(), Some(FullScreenRequest::Set(false)), "cycle 1 exit");
        rt.set_full_screen(false);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        // Cycle 2: F5 -> compositor confirms fullscreen -> Esc -> must STILL request Set(false).
        rt.update(enter);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.take_full_screen_request(), Some(FullScreenRequest::Set(true)), "cycle 2 enter");
        rt.set_full_screen(true);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);

        rt.update(exit);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.take_full_screen_request(),
            Some(FullScreenRequest::Set(false)),
            "cycle 2 exit must leave full screen so window title bar and borders return"
        );

        // Cycle 3: Async Wayland configure race: compositor still reports full_screen=true for a frame
        // after cycle 2's Esc, user presses F5 again before configure arrives, then Esc.
        rt.frame(1.0 / 60.0); // still full_screen == true on host
        rt.update(enter);
        rt.frame(1.0 / 60.0);
        let _ = rt.take_full_screen_request();
        rt.update(exit);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.take_full_screen_request(),
            Some(FullScreenRequest::Set(false)),
            "cycle 3 exit after async unfullscreen must still leave full screen"
        );
        rt.set_full_screen(false);
        rt.frame(1.0 / 60.0);

        // Pre-existing manual OS fullscreen is preserved across F5 -> Esc.
        rt.set_full_screen(true);
        rt.frame(1.0 / 60.0);
        rt.update(enter);
        rt.frame(1.0 / 60.0);
        let _ = rt.take_full_screen_request();
        rt.update(exit);
        rt.frame(1.0 / 60.0);
        assert_ne!(
            rt.take_full_screen_request(),
            Some(FullScreenRequest::Set(false)),
            "pre-existing OS full screen must not be forced off on Esc"
        );

        // Once the user manually leaves OS fullscreen, a subsequent F5 -> Esc leaves fullscreen again.
        rt.set_full_screen(false);
        rt.frame(1.0 / 60.0);
        rt.update(enter);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.take_full_screen_request(), Some(FullScreenRequest::Set(true)));
        rt.set_full_screen(true);
        rt.frame(1.0 / 60.0);
        rt.update(exit);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.take_full_screen_request(),
            Some(FullScreenRequest::Set(false)),
            "after manual OS fullscreen exit, F5 -> Esc must leave full screen"
        );
        rt.set_full_screen(false);
        rt.frame(1.0 / 60.0);

        // Exiting via the OS (left_fullscreen) must not leave leaving_full_screen armed and block a
        // later manual OS fullscreen before the next presentation.
        rt.update(enter);
        rt.frame(1.0 / 60.0);
        let _ = rt.take_full_screen_request();
        rt.set_full_screen(true);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        rt.set_full_screen(false);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(!is_active(&rt.state), "OS exiting full screen must end presentation");
        // Now manually enter OS fullscreen (no intermediate false frame): must be observed!
        rt.set_full_screen(true);
        rt.frame(1.0 / 60.0);
        rt.update(enter);
        rt.frame(1.0 / 60.0);
        let _ = rt.take_full_screen_request();
        rt.update(exit);
        rt.frame(1.0 / 60.0);
        assert_ne!(
            rt.take_full_screen_request(),
            Some(FullScreenRequest::Set(false)),
            "manual OS fullscreen after left_fullscreen must be observed and preserved"
        );
        rt.set_full_screen(false);
        rt.frame(1.0 / 60.0);

        // Delayed Wayland configure(states=[]) arriving DURING a rapid re-entry must be absorbed
        // without aborting the new presentation, and exiting must still emit Set(false).
        rt.update(enter);
        rt.frame(1.0 / 60.0);
        let _ = rt.take_full_screen_request();
        rt.set_full_screen(true);
        rt.frame(1.0 / 60.0);
        rt.update(exit);
        let _ = rt.take_full_screen_request();
        // Rapid F5 while host still reports true from cycle 1's in-flight unset_fullscreen.
        rt.update(enter);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.take_full_screen_request(), Some(FullScreenRequest::Set(true)));
        // Cycle 1's delayed configure(false) arrives now: must NOT abort cycle 2!
        rt.set_full_screen(false);
        rt.frame(1.0 / 60.0);
        rt.frame(1.0 / 60.0);
        assert!(is_active(&rt.state), "delayed unfullscreen configure from cycle 1 must not abort cycle 2");
        // Cycle 2's configure(true) arrives, then user presses Esc -> must emit Set(false).
        rt.set_full_screen(true);
        rt.frame(1.0 / 60.0);
        rt.update(exit);
        rt.frame(1.0 / 60.0);
        assert_eq!(rt.take_full_screen_request(), Some(FullScreenRequest::Set(false)));

        // Rapid F5 -> host flips true before view -> Esc -> view -> F5 -> Esc must still arm
        // leaving_full_screen and emit Set(false).
        rt.set_full_screen(false);
        rt.frame(1.0 / 60.0);
        rt.update(enter);
        let _ = rt.take_full_screen_request();
        rt.set_full_screen(true);
        rt.update(exit);
        assert_eq!(rt.take_full_screen_request(), Some(FullScreenRequest::Set(false)));
        rt.frame(1.0 / 60.0); // stale true frame must be ignored by leaving_full_screen
        rt.update(enter);
        rt.frame(1.0 / 60.0);
        let _ = rt.take_full_screen_request();
        rt.update(exit);
        rt.frame(1.0 / 60.0);
        assert_eq!(
            rt.take_full_screen_request(),
            Some(FullScreenRequest::Set(false)),
            "fast F5+Esc before first view must still arm leaving_full_screen"
        );
    }

    /// #737 + Rune MAX_SIDE=8192 guard: an ultra-wide stage (>8192 px) must clamp each axis to
    /// 8192 px (with exact=false) so Rune's ImageAtlas still places and draws the slide.
    #[test]
    fn ultra_wide_stage_clamps_to_atlas_max_side() {
        crate::init_headless_process();
        let mut rt = crate::build_headless_app((5120.0, 1440.0)).headless_runtime((5120.0, 1440.0), rune::Env::new(false, 2.0));
        rt.frame(1.0 / 60.0);
        open_pdf(&mut rt, 800.0, 200.0);
        rt.update(enter);
        rt.set_full_screen(true);
        let (bw, bh) = wait_present_frame(&mut rt);
        assert!(bw <= 8192 && bh <= 8192, "bitmap {bw}x{bh} exceeded Rune MAX_SIDE=8192");
        assert!(!snapshot(&rt.state).expect("snap").current_exact, "side-clamped bitmap must not set exact=true");
        let drawn = rt.instances.iter().any(|inst| inst.params[1] == rune::render::KIND_IMAGE && inst.uv[2] >= 8190.0);
        assert!(drawn, "side-clamped slide must still be placed and drawn by Rune's ImageAtlas");
    }

    /// #737: 4K presentation (including small-pt Beamer slides) must render at full physical
    /// display resolution, not capped to 6M pixels or scale 8.0.
    #[test]
    fn presentation_renders_full_4k_native_pixels() {
        crate::init_headless_process();
        for (label, pw, ph) in [("16:9 960x540", 960.0, 540.0), ("Beamer 16:9 453.54x255.12", 453.543, 255.118)] {
            let mut rt = crate::build_headless_app((1920.0, 1080.0)).headless_runtime((1920.0, 1080.0), rune::Env::new(false, 2.0));
            rt.frame(1.0 / 60.0);
            open_pdf(&mut rt, pw, ph);
            rt.update(enter);
            rt.set_full_screen(true);
            let (bw, bh) = wait_present_frame(&mut rt);
            assert!(
                bw >= 3839 && bh >= 2159,
                "{label} on 3840x2160 4K rendered at only {bw}x{bh} instead of full native 3840x2160"
            );
        }
    }

    /// #737: A sub-0.5pt stage drift while a presentation render is in flight must never drop
    /// completions or strand the page in `in_flight` on the 640px preview.
    #[test]
    fn sub_threshold_stage_drift_does_not_strand_in_flight_render() {
        crate::init_headless_process();
        let mut rt = crate::build_headless_app((1706.6666, 960.0)).headless_runtime((1706.6666, 960.0), rune::Env::new(false, 1.5));
        rt.frame(1.0 / 60.0);
        open_pdf(&mut rt, 595.28, 841.89);
        rt.set_full_screen(true);
        rt.frame(1.0 / 60.0);
        rt.update(enter);
        // Mount present-sync first so subsequent frames do not overwrite the drifted stage back.
        rt.frame(1.0 / 60.0);
        rt.update(|s, tx| {
            // Reset to a fresh render at 1706.6666 and immediately apply a sub-pixel drift
            // (both round to 2560px) while the render is in flight.
            sync_stage(s, tx, [1700.0, 960.0], 1.5, false, true);
            sync_stage(s, tx, [1706.6666, 960.0], 1.5, false, true);
            sync_stage(s, tx, [1706.75, 960.0], 1.5, false, true);
        });
        let (bw, bh) = wait_present_frame(&mut rt);
        assert!(bh >= 1439 && bw >= 1017, "expected full 1440p A4 bitmap, got {bw}x{bh}");
        assert!(
            rt.state.present.active.as_ref().is_some_and(|a| !a.in_flight.contains(&0)),
            "page 0 must not remain stranded in in_flight after sub-pixel stage drift"
        );
    }

    /// #737: Settled presentation page image must be exact 1:1 device-pixel aligned with zero
    /// bilinear resampling across integer and fractional HiDPI scales.
    #[test]
    fn presentation_page_is_unit_aligned_across_scales() {
        crate::init_headless_process();
        type ScaleCase = (&'static str, (f32, f32), f32, f32, f32, f32);
        let cases: &[ScaleCase] = &[
            ("1080p 1x A4", (1920.0, 1080.0), 1.0, 1.0, 595.28, 841.89),
            ("1080p 1.25x Letter", (1536.0, 864.0), 1.25, 1.0, 612.0, 792.0),
            ("1080p 1.35x A4", (1422.2222, 800.0), 1.35, 1.0, 595.28, 841.89),
            ("1080p 1.75x Letter", (1097.1428, 617.1428), 1.75, 1.0, 612.0, 792.0),
            ("1440p 1.5x A4", (1706.6666, 960.0), 1.5, 1.0, 595.28, 841.89),
            ("1366x768 1.25x 16:9", (1092.8, 614.4), 1.25, 1.0, 960.0, 540.0),
            ("1080p 1x text 1.15x Letter", (1920.0, 1080.0), 1.0, 1.15, 612.0, 792.0),
            ("4K 2x 16:9", (1920.0, 1080.0), 2.0, 1.0, 960.0, 540.0),
        ];
        for &(label, win, host_scale, text_scale, pw, ph) in cases {
            let mut rt = crate::build_headless_app(win).headless_runtime(win, rune::Env::new(false, host_scale));
            rt.frame(1.0 / 60.0);
            if (text_scale - 1.0).abs() > 1e-4 {
                rt.set_system_text_scale(text_scale);
                for _ in 0..3 {
                    rt.frame(1.0 / 60.0);
                }
            }
            open_pdf(&mut rt, pw, ph);
            rt.update(enter);
            rt.set_full_screen(true);
            let (bw, bh) = wait_present_frame(&mut rt);
            let img = rt
                .instances
                .iter()
                .find(|inst| {
                    inst.params[1] == rune::render::KIND_IMAGE
                        && (inst.uv[2] - bw as f32).abs() <= 0.5
                        && (inst.uv[3] - bh as f32).abs() <= 0.5
                })
                .unwrap_or_else(|| panic!("{label}: no KIND_IMAGE instance matching bitmap {bw}x{bh}"));
            let dw = (img.uv[2] - img.rect[2]).abs();
            let dh = (img.uv[3] - img.rect[3]).abs();
            assert!(
                dw <= 1.0 / 4096.0 && dh <= 1.0 / 4096.0,
                "{label}: image is NOT 1:1 unit-aligned (rect={:?}, uv={:?}, dw={dw}, dh={dh}) -> forces bilinear blur",
                img.rect,
                img.uv
            );
        }
    }
}