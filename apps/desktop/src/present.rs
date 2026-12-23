//! Presenting: the tab's document one page at a time, full screen, with its `/Trans` transitions,
//! `/Dur` automatic advance and HUD (the core's clock-free machine, `reader_core::presentation`).
//! This module is the host: it keeps the session's state, renders the pages it needs on the
//! background worker (a tightly bounded cache around the page on screen), folds the machine's
//! effects onto Rune's window, and wakes exactly when something is due. It draws nothing:
//! `present_view.rs` reads [`snapshot`] and draws it.

use crate::app::App;
use reader_core::presentation::{PresentationConfig, PresentationEffect, PresentationEvent, PresentationPhase};
use reader_core::transition::{NonFullScreenPageMode, PageMode, PageTransition, RectF, TransitionFrame, TransitionPlan};
use reader_core::{CancelToken, Document, LinkTarget, PageLink, Presentation};
use rune::{Pixels, Tx};
use std::collections::{HashMap, HashSet};
use std::sync::mpsc::{Receiver, Sender, channel};

/// The pixels one cached page frame may have: a full-screen page at 2x on a 4K display is under
/// this, and five frames stay a bounded few hundred MB at worst.
const MAX_FRAME_PIXELS: f32 = 6_000_000.0;

/// What a rendered presentation frame was built for: stale completions from a prior stage size,
/// display scale or layer generation are ignored rather than landing over the current state.
#[derive(Clone, Copy, PartialEq, Eq)]
struct RenderId {
    stage: [u32; 2],
    scale: u32,
    layers: u64,
}

impl Session {
    fn render_id(&self) -> RenderId {
        RenderId {
            stage: [self.stage[0].to_bits(), self.stage[1].to_bits()],
            scale: self.scale.to_bits(),
            layers: self.layer_generation,
        }
    }
}

/// A page rendered for the presentation, its RGBA8 bytes kept both as a GPU image and on the CPU
/// (the reveal masks of Dissolve, Glitter and the diagonal Wipe copy cells between frames).
pub struct PageFrame {
    pub page: usize,
    pub width: u32,
    pub height: u32,
    pub pixels: Pixels,
    pub rgba: Vec<u8>,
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
    /// Rendered pages, keyed by page: at most the page on screen and its neighbours, and a
    /// transition's two ends (see `prune`).
    pub frames: HashMap<usize, PageFrame>,
    pub in_flight: HashSet<usize>,
    /// The document's layer generation the frames were drawn for: a layer change redraws them.
    layer_generation: u64,
    tx: Sender<(usize, RenderId, reader_core::Bitmap)>,
    rx: Receiver<(usize, RenderId, reader_core::Bitmap)>,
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
    full_screen: bool,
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

/// The rectangle page `page` fills on `stage`: its whole size, aspect-fit and centred, as a
/// presentation shows it.
pub fn page_rect(doc: &Document, page: usize, stage: [f32; 2]) -> RectF {
    let (w, h) = (stage[0].max(1.0), stage[1].max(1.0));
    let size = doc.page_size(page).unwrap_or_default();
    if !(size.w > 0.0 && size.h > 0.0) {
        return RectF::new(0.0, 0.0, w, h);
    }
    let k = (w / size.w).min(h / size.h);
    let (pw, ph) = (size.w * k, size.h * k);
    RectF::new((w - pw) * 0.5, (h - ph) * 0.5, pw, ph)
}

/// A stage point mapped to page space on `page` (None off the page's rectangle).
fn page_point(doc: &Document, page: usize, stage: [f32; 2], x: f32, y: f32) -> Option<[f32; 2]> {
    let r = page_rect(doc, page, stage);
    if r.is_empty() {
        return None;
    }
    let size = doc.page_size(page).ok()?;
    if !(size.w > 0.0 && size.h > 0.0) {
        return None;
    }
    let px = (x - r.x) / r.w * size.w;
    let py = (y - r.y) / r.h * size.h;
    (px >= 0.0 && py >= 0.0 && px <= size.w && py <= size.h).then_some([px, py])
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
    let (tab_id, doc, page, saved_sidebar, saved_was_fullscreen, stage, scale, now_ms) = {
        let Some(tab) = s.tab() else { return };
        let Some(doc) = tab.doc.clone() else { return };
        let count = doc.page_count();
        if count == 0 {
            return;
        }
        // The pages start at the view's size (full screen reports its own next frame).
        let stage = if s.viewport[0] > 0.0 { s.viewport } else { s.present.stage };
        let scale = if s.scale > 0.0 { s.scale } else { s.present.scale.max(1.0) };
        (tab.id, doc, tab.view.current_page(s.viewport).min(count - 1), s.sidebar, s.present.full_screen, stage, scale, clock_ms(tx))
    };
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
    s.present.active = Some(Session {
        theme: reader_core::PageTheme::from_dark(s.dark_pages()),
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
        frames: HashMap::new(),
        in_flight: HashSet::new(),
        layer_generation,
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
    tx.set_full_screen(sess.saved_was_fullscreen);
    let page = sess.machine.current_page().min(count.saturating_sub(1));
    // Renders still on their way stop now; what they were drawing goes with the session.
    sess.cancel.cancel();
    // Only a document that asked to open full screen puts back the panels it names.
    let from_fullscreen = sess.doc.info().page_mode == Some(PageMode::FullScreen);
    let saved_sidebar = sess.saved_sidebar;
    let resume_reading = sess.saved_reading;
    if let Some(i) = s.tabs.iter().position(|t| t.id == sess.tab_id) {
        s.active = i;
        let default = s.default_page_theme();
        s.tabs[i].apply_system_page_theme(default);
        s.go_to_page(page, None);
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
                if let Some(sess) = s.present.active.as_mut() {
                    sess.entered_fullscreen = true;
                }
                tx.set_full_screen(true);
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
    let render_id = sess.render_id();
    let theme = sess.theme;
    let size = doc.page_size(page).unwrap_or_default();
    if !(size.w > 0.0 && size.h > 0.0) {
        sess.in_flight.remove(&page);
        return;
    }
    // Pixels for the page as large as it shows on this stage, but never past the frame cap.
    let rect = page_rect(&doc, page, sess.stage);
    let wanted = rect.w * sess.scale;
    let capped = (MAX_FRAME_PIXELS / (size.w * size.h)).sqrt();
    let scale = (wanted / size.w).clamp(0.1, 8.0).min(capped.max(0.1));
    // Whole pixels only: a page's size at `scale` is rarely whole, and a render rounds it up, its
    // last column or row only partly page and the rest paper white, which the black stage showed
    // as a light seam along the slide's edge. A part of a pixel less of the page is never seen.
    let whole = |v: f32| (v + 1e-3).floor().max(1.0) as u32;
    let region = reader_core::PixelRect::new(0, 0, whole(size.w * scale), whole(size.h * scale));
    let _ = crate::background::spawn("present-page", move || {
        reader_core::memtag::set(reader_core::memtag::Tag::Render);
        let req = reader_core::RenderRequest { theme, ..reader_core::RenderRequest::page(page, scale).region(region) };
        // A worker that fails sends nothing: the machine's ready deadline keeps the show going.
        if let Ok(bitmap) = doc.render(&req, &cancel) {
            let _ = send.send((page, render_id, bitmap));
        }
        crate::ocr::wake();
    });
}

/// Build the plan for a transition and its mask canvas, from the pages' placements on the stage.
fn begin_transition(s: &mut App, from: usize, to: usize, transition: PageTransition) {
    let Some(mut sess) = s.present.active.take() else { return };
    let old = page_rect(&sess.doc, from, sess.stage);
    let new = page_rect(&sess.doc, to, sess.stage);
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
            sess.cancel.cancel();
            sess.cancel = CancelToken::new();
            sess.frames.clear();
            sess.in_flight.clear();
        }
        let want_id = sess.render_id();
        while let Ok((page, rid, bitmap)) = sess.rx.try_recv() {
            if rid != want_id {
                continue;
            }
            sess.in_flight.remove(&page);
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
            sess.frames.insert(page, PageFrame { page, width: w, height: h, pixels, rgba });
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
    s.present.full_screen = is_full_screen;
    let motion_changed = s.present.reduced_motion != reduced_motion;
    s.present.reduced_motion = reduced_motion;
    let Some(mut sess) = s.present.active.take() else { return };
    let moved = (stage[0] - sess.stage[0]).abs() > 0.5
        || (stage[1] - sess.stage[1]).abs() > 0.5
        || (scale - sess.scale).abs() > 1e-3;
    sess.stage = stage;
    sess.scale = scale;
    if is_full_screen {
        sess.fullscreen_seen = true;
    }
    let left_fullscreen = sess.entered_fullscreen && sess.fullscreen_seen && !is_full_screen;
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
        page_point(&sess.doc, page, sess.stage, x, y).and_then(|pt| link_at(&sess.doc, page, pt)).map(|link| (page, link))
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
        page_point(&sess.doc, page, sess.stage, x, y).and_then(|pt| link_at(&sess.doc, page, pt)).map(|l| l.target)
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
        current: sess.frames.get(&page).map(|f| &f.pixels),
        mask: sess.transition.as_ref().and_then(|t| t.mask_pixels.as_ref()),
        mask_size: sess.transition.as_ref().map_or([0, 0], |t| t.mask_size),
        hover_link: sess.hover_link.as_ref(),
    })
}