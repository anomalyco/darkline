//! The 3D viewport a page shows: its model, camera and the decode behind it.
//!
//! Nothing here touches the GPU: the compositor (src/compositor.rs) draws what this holds, and
//! every mutation bumps [`Viewport3D::rev`], which is all it takes to make it render again.
//! Nothing is decoded until a viewport is activated, and a page without `/Subtype /3D` pays no
//! more than the `/Annots` scan its models are asked for.
//!
//! The steps a person sees are [`activate`]'s: the viewport is `Loading` (the page's poster is
//! still what shows) while `engine` decodes on a worker, and [`poll`] (from `App::poll`) turns
//! it into `Ready` or `Failed` and wakes the window. A GoTo3DView link that lands before the
//! model is decoded queues its view in `pending_view`, applied the instant it is.
//!
//! The interface (`view`) draws the badge on a model's box at rest, the viewport in its place
//! or filling the window, its toolbar and popovers, and sends gestures and keys here; the
//! compositor and navigation call the rest.

use crate::app::App;
use crate::tab::Tab;
use reader_core::pdf3d::{ActivationWhen, Model3DInfo};
use reader_render_3d::reader_3d::{GoTo3DViewTarget, LightingScheme, RenderMode, Viewer3D};
use rune::Tx;
use rune::time::Instant;
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

/// The 3D types the interface drives (render modes, lighting schemes, views), re-exported so
/// the viewport's UI needs one import.
pub use reader_render_3d::reader_3d;

mod engine;
pub mod view;

/// The 3D effect slot's tag: the page renderer uses `0x7000_0000` (src/gpu.rs).
pub const MARK_3D: u32 = 0x3D00_0000;

/// Radians a point of orbit drag turns: 0.4° a point, a full turn in 900.
const ORBIT_PER_POINT: f64 = 0.007;

/// An arrow key's orbit, in points of drag: 15°.
const KEY_ORBIT: f32 = 37.5;

/// A + or − key's dolly.
const KEY_ZOOM: f32 = 1.25;

/// The poster stays this long while the model decodes before its progress shows (DESIGN.md: keep
/// the current view up to 150 ms, never a flash of placeholders).
const HOLD: Duration = Duration::from_millis(150);

/// A model marked to open with its page waits this long after its document opened (DESIGN.md:
/// the first second stays still).
const STILL: Duration = Duration::from_secs(1);

/// The settings file's switch (Settings ▸ General): models marked to open with their page
/// (`/3DA /A /PO` or `/PV`) do. Off by default: a model costs a decode and a GPU target only
/// once someone asks for it.
const AUTO: &str = "open-3d-automatically";

/// Which annotation of which page of which document a viewport shows. The document id is what
/// makes a stale slot harmless: it can never name another document's scene.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AnnotKey {
    /// The document's id (`Document::id`).
    pub doc: u64,
    /// 0-based page index.
    pub page: usize,
    /// Place in the page's `/Annots` (`Model3DInfo::annot_index`).
    pub annot: usize,
}

impl AnnotKey {
    /// The four floats an effect slot carries (`El::effect_data`): the 64-bit document id and
    /// the page and annotation as bits. The page renderer's slot packs its document id as an
    /// `f32` and is exact only below 2^24; this one cannot lose an id.
    pub fn payload(self) -> [f32; 4] {
        [
            f32::from_bits(self.doc as u32),
            f32::from_bits((self.doc >> 32) as u32),
            f32::from_bits(self.page as u32),
            f32::from_bits(self.annot as u32),
        ]
    }

    /// The key a slot's payload names.
    pub fn from_payload(data: [f32; 4]) -> Self {
        Self {
            doc: u64::from(data[0].to_bits()) | (u64::from(data[1].to_bits()) << 32),
            page: data[2].to_bits() as usize,
            annot: data[3].to_bits() as usize,
        }
    }

    /// The slot's `El::effect` tag. Only a tag: which viewport it is lives in the payload, so a
    /// collision past 64 pages or 64 annotations of one tab cannot draw the wrong scene.
    pub fn mark(self, tab_id: u64) -> u32 {
        MARK_3D | (((tab_id as u32) & 0x0F) << 12) | (((self.page as u32) & 0x3F) << 6) | ((self.annot as u32) & 0x3F)
    }
}

/// A viewport's model: decoding, then a viewer to drive or the reason it failed.
pub enum LoadState {
    /// `engine` is decoding it.
    Loading,
    /// Decoded and ready to draw.
    Ready(Box<Viewer3D>),
    /// The stream didn't decode. The poster stays; nothing retries by itself.
    Failed(String),
}

/// A 3D popover the toolbar opens (`Views`, `Mode`, …). The interface (Step 2) draws them; the
/// viewport only remembers which one is open.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Popover3D {
    /// The `/VA` views.
    Views,
    /// `/RM` render modes.
    Mode,
    /// `/LS` lighting schemes.
    Lighting,
    /// The node tree, with each node's eye.
    Parts,
    /// `/SA` cross sections.
    Section,
}

/// The one 3D viewport a tab shows, and everything the interface needs to drive it.
pub struct Viewport3D {
    /// The annotation it shows.
    pub key: AnnotKey,
    /// Its dictionaries: `/Rect`, `/VA`, `/3DA`, units, the poster.
    pub info: Model3DInfo,
    /// Decoding, a viewer, or why not.
    pub state: LoadState,
    /// Bumped on every camera, view, mode, lighting, node, section or size change: the
    /// compositor renders again exactly when it differs from what it last drew.
    pub rev: u64,
    /// The fullscreen modal is open.
    pub expanded: bool,
    /// The cross section's axis (0, 1, 2 for x, y, z), when one is on.
    pub active_axis: Option<u8>,
    /// Where along that axis, 0..1 of the scene's bounds.
    pub section_pos: f32,
    /// The popover open over the viewport, if any.
    pub open_popover: Option<Popover3D>,
    /// A GoTo3DView link that arrived while the model was decoding, applied when it is ready.
    pub pending_view: Option<GoTo3DViewTarget>,
    /// When it was activated: the poster holds `HOLD` before progress shows.
    since: Instant,
    /// The decode outlasted `HOLD`: its progress shows over the poster.
    pub slow: bool,
    /// The drag in progress: the travel already applied and whether it pans.
    grab: Option<([f32; 2], bool)>,
}

/// A tab's 3D: its one viewport and the per-page memo of what the document has.
#[derive(Default)]
pub struct TabScene3D {
    /// The viewport showing now, at most one a tab.
    pub active: Option<Viewport3D>,
    /// Page models, read once a page. Behind a lock so the view, which only reads the tab, can
    /// fill it: uncontended, it is one atomic and a hash lookup a page on screen.
    models: Mutex<ModelCache>,
    /// Annotations that already auto-opened in this tab session: `/3D` auto-activation is
    /// once, not every time the page scrolls back.
    pub auto_seen: HashSet<(u64, usize, usize)>,
    /// The decode in flight.
    pending: Option<engine::Pending>,
}

/// The pages' models of one document. Empty until a page is asked about.
#[derive(Default)]
struct ModelCache {
    /// The document the pages belong to; another document clears them.
    doc: Option<u64>,
    pages: HashMap<usize, Arc<[Model3DInfo]>>,
}

impl TabScene3D {
    fn cache(&self) -> MutexGuard<'_, ModelCache> {
        self.models.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Whether nothing is decoding and no viewport waits for a model: a `--settle` run's
    /// `App::settled` waits for it.
    pub fn is_idle(&self) -> bool {
        self.pending.is_none() && self.active.as_ref().is_none_or(|v| !matches!(v.state, LoadState::Loading))
    }

    /// Cancel a decode in flight and forget the viewport.
    fn deactivate(&mut self) {
        if let Some(p) = self.pending.take() {
            p.cancel();
        }
        self.active = None;
    }

    /// Drop the viewport, its decode and every cached model: the document an edit shows is
    /// another one (its annotations may have moved).
    pub fn on_doc_change(&mut self) {
        self.deactivate();
        *self.cache() = ModelCache::default();
        self.auto_seen.clear();
    }

    /// The worker's result, into the viewport if it is still the one that asked.
    fn finish(&mut self, key: AnnotKey, result: Result<Box<Viewer3D>, String>) -> bool {
        let Some(vp) = self.active.as_mut() else { return false };
        if vp.key != key {
            return false;
        }
        match result {
            Ok(mut viewer) => {
                // A GoTo3DView link that arrived while it decoded, applied now.
                if let Some(target) = vp.pending_view.take() {
                    viewer.goto_3d_view(&target);
                }
                vp.state = LoadState::Ready(viewer);
            }
            Err(error) => {
                vp.pending_view = None;
                vp.state = LoadState::Failed(error);
            }
        }
        vp.rev = vp.rev.wrapping_add(1);
        true
    }
}

/// The models on page `page` of `tab`'s document, read once per page and kept until the
/// document changes. A page without 3D is remembered as empty.
pub fn models_on_page(tab: &Tab, page: usize) -> Arc<[Model3DInfo]> {
    let Some(doc) = &tab.doc else { return Arc::new([]) };
    let id = doc.id();
    let mut cache = tab.scene3d.cache();
    if cache.doc != Some(id) {
        *cache = ModelCache { doc: Some(id), pages: HashMap::new() };
    }
    if let Some(models) = cache.pages.get(&page) {
        return models.clone();
    }
    let models: Arc<[Model3DInfo]> = if page < doc.page_count() { doc.models_3d(page).into() } else { Arc::new([]) };
    cache.pages.insert(page, models.clone());
    models
}

/// The place in `/Annots` of the 3D annotation a GoTo3DView action names on `page`: the one
/// there when `annot` is a 3D place, else the model at that position among the page's 3D ones,
/// else the page's first. `None` when the page has no 3D.
pub fn resolve(tab: &Tab, page: usize, annot: Option<u32>) -> Option<usize> {
    let models = models_on_page(tab, page);
    match annot {
        Some(annot) => models
            .iter()
            .find(|m| m.annot_index == annot as usize)
            .or_else(|| models.get(annot as usize))
            .or_else(|| models.first())
            .map(|m| m.annot_index),
        None => models.first().map(|m| m.annot_index),
    }
}

/// Show the 3D annotation at `annot` (its place in the page's `/Annots`) on `page`, decoding
/// it on a worker. False when the page has no such model: the poster stays.
pub fn activate(s: &mut App, page: usize, annot: usize) -> bool {
    if !enabled() {
        return false;
    }
    let waker = s.waker.clone();
    let Some(tab) = s.tabs.get_mut(s.active) else { return false };
    let Some(doc) = tab.doc.clone() else { return false };
    let models = models_on_page(tab, page);
    let Some(info) = models
        .iter()
        .find(|m| m.annot_index == annot)
        .or_else(|| models.get(annot))
        .or_else(|| models.first())
        .cloned()
    else {
        return false;
    };
    let key = AnnotKey { doc: doc.id(), page: info.page, annot: info.annot_index };
    let scene = &mut tab.scene3d;
    // Already showing it: a second click on the page is not a second decode.
    if scene.active.as_ref().is_some_and(|v| v.key == key) {
        return true;
    }
    scene.deactivate();
    scene.pending = Some(engine::start(doc, key, waker));
    scene.active = Some(Viewport3D {
        key,
        info,
        state: LoadState::Loading,
        rev: 1,
        expanded: false,
        active_axis: None,
        section_pos: 0.5,
        open_popover: None,
        pending_view: None,
        since: Instant::now(),
        slow: false,
        grab: None,
    });
    true
}

/// Stop showing the tab's 3D viewport: the decode in flight is cancelled, the poster shows
/// again, and the next frame's compositor lets go of its GPU buffers and pipelines.
pub fn deactivate(s: &mut App) {
    if let Some(tab) = s.tabs.get_mut(s.active) {
        tab.scene3d.deactivate();
    }
}

/// Turn finished decodes into viewports. Called from `App::poll`; true when one changed, so the
/// frame draws again.
pub fn poll(s: &mut App) -> bool {
    let mut changed = false;
    for tab in &mut s.tabs {
        let Some(p) = tab.scene3d.pending.as_ref() else { continue };
        let Some(result) = p.poll() else { continue };
        let p = tab.scene3d.pending.take().expect("checked above");
        changed |= tab.scene3d.finish(p.key(), result);
    }
    changed
}

/// Change the active viewport's viewer, bumping its revision so the compositor renders it.
/// False when there is no viewport, or its model is still decoding.
fn edit(s: &mut App, f: impl FnOnce(&mut Viewer3D)) -> bool {
    let Some(tab) = s.tabs.get_mut(s.active) else { return false };
    let Some(vp) = tab.scene3d.active.as_mut() else { return false };
    let LoadState::Ready(viewer) = &mut vp.state else { return false };
    f(viewer);
    vp.rev = vp.rev.wrapping_add(1);
    true
}

/// Orbit: a drag of `dx`, `dy` points.
pub fn orbit(s: &mut App, dx_pt: f32, dy_pt: f32) -> bool {
    edit(s, |v| v.orbit(-f64::from(dx_pt) * ORBIT_PER_POINT, f64::from(dy_pt) * ORBIT_PER_POINT))
}

/// Pan the model in its viewport: a drag of `dx`, `dy` points across `w` by `h` points.
pub fn pan(s: &mut App, dx_pt: f32, dy_pt: f32, w: f32, h: f32) -> bool {
    edit(s, |v| {
        v.set_viewport(f64::from(w), f64::from(h));
        v.pan(f64::from(dx_pt), f64::from(dy_pt));
    })
}

/// Dolly: a factor above 1 moves closer.
pub fn zoom(s: &mut App, factor: f32) -> bool {
    edit(s, |v| v.zoom(f64::from(factor)))
}

/// Back to the annotation's resolved `/3DV` view and its authored nodes, with no cross sections.
pub fn reset(s: &mut App) -> bool {
    let Some(tab) = s.tabs.get_mut(s.active) else { return false };
    let Some(vp) = tab.scene3d.active.as_mut() else { return false };
    let LoadState::Ready(viewer) = &mut vp.state else { return false };
    viewer.reset();
    vp.active_axis = None;
    vp.section_pos = 0.5;
    vp.rev = vp.rev.wrapping_add(1);
    true
}

/// The annotation's default view when it names one, else the whole scene framed.
pub fn fit_or_reset(s: &mut App) -> bool {
    let Some(tab) = s.tabs.get_mut(s.active) else { return false };
    let Some(vp) = tab.scene3d.active.as_mut() else { return false };
    let named = vp.info.has_views();
    let LoadState::Ready(viewer) = &mut vp.state else { return false };
    if named {
        viewer.goto_3d_view(&GoTo3DViewTarget::Default);
    } else {
        viewer.frame_all();
    }
    vp.rev = vp.rev.wrapping_add(1);
    true
}

/// Apply a GoTo3DView action: at once when the model is decoded, else the instant it is.
pub fn set_view(s: &mut App, target: GoTo3DViewTarget) -> bool {
    let Some(tab) = s.tabs.get_mut(s.active) else { return false };
    let Some(vp) = tab.scene3d.active.as_mut() else { return false };
    match &mut vp.state {
        LoadState::Ready(viewer) => {
            viewer.goto_3d_view(&target);
            vp.rev = vp.rev.wrapping_add(1);
            true
        }
        LoadState::Loading => {
            vp.pending_view = Some(target);
            false
        }
        LoadState::Failed(_) => false,
    }
}

/// Replace the `/RM` render mode.
pub fn set_render_mode(s: &mut App, mode: RenderMode) -> bool {
    edit(s, |v| v.set_render_mode(mode))
}

/// Replace the `/LS` lighting scheme.
pub fn set_lighting(s: &mut App, scheme: LightingScheme) -> bool {
    edit(s, |v| v.set_lighting(scheme))
}

/// Show or hide a node; its children inherit it.
pub fn toggle_node(s: &mut App, node: usize) -> bool {
    edit(s, |v| {
        let visible = v.node_visible(node as u32).unwrap_or(true);
        v.set_node_visible(node as u32, !visible);
    })
}

/// Show every node.
pub fn show_all_nodes(s: &mut App) -> bool {
    edit(s, |v| {
        for node in 0..v.scene().nodes.len() as u32 {
            v.set_node_visible(node, true);
        }
    })
}

/// Show `node` alone, hiding every other.
pub fn isolate_node(s: &mut App, node: usize) -> bool {
    edit(s, |v| {
        for other in 0..v.scene().nodes.len() as u32 {
            v.set_node_visible(other, other as usize == node);
        }
    })
}

/// The `/SA` cross section: no axis removes it; an axis (0, 1, 2) cuts at `pos` (0..1 across
/// the scene's bounds on that axis).
pub fn set_cross_section(s: &mut App, axis: Option<u8>, pos: f32) -> bool {
    let Some(tab) = s.tabs.get_mut(s.active) else { return false };
    let Some(vp) = tab.scene3d.active.as_mut() else { return false };
    vp.active_axis = axis;
    vp.section_pos = pos.clamp(0.0, 1.0);
    let position = vp.section_pos;
    let LoadState::Ready(viewer) = &mut vp.state else { return false };
    let Some(axis) = axis else {
        viewer.set_cross_sections(Vec::new());
        vp.rev = vp.rev.wrapping_add(1);
        return true;
    };
    let bounds = viewer.scene().bounds;
    // A point on the plane, moved along the axis from the low end of the bounds to the high.
    let mut center = bounds.center;
    let normal = match axis {
        0 => {
            center.x = bounds.min.x + (bounds.max.x - bounds.min.x) * f64::from(position);
            reader_3d::Vec3::X
        }
        1 => {
            center.y = bounds.min.y + (bounds.max.y - bounds.min.y) * f64::from(position);
            reader_3d::Vec3::Y
        }
        _ => {
            center.z = bounds.min.z + (bounds.max.z - bounds.min.z) * f64::from(position);
            reader_3d::Vec3::Z
        }
    };
    viewer.set_cross_sections(vec![reader_3d::CrossSection::new(center, normal)]);
    vp.rev = vp.rev.wrapping_add(1);
    true
}

/// Open or close the fullscreen modal. A fullscreen viewport keeps its model when its page
/// scrolls away (`on_page_leave`).
pub fn toggle_expanded(s: &mut App) -> bool {
    let Some(tab) = s.tabs.get_mut(s.active) else { return false };
    let Some(vp) = tab.scene3d.active.as_mut() else { return false };
    vp.expanded = !vp.expanded;
    // Its toolbar moves: a popover open over the old one closes with it.
    vp.open_popover = None;
    vp.rev = vp.rev.wrapping_add(1);
    true
}

/// The effect slot a visible viewport is drawn in: place it with `absolute` and `size` (the
/// annotation's `info.rect`, scaled to the view), then draw it over the page's poster.
pub fn effect_el(tab_id: u64, key: AnnotKey) -> rune::El {
    rune::effect(key.mark(tab_id)).effect_data(key.payload())
}

/// After a scroll: an inline viewport whose page left the view goes away (a fullscreen one
/// stays). The interface calls this with the pages on screen, from its own frame.
pub fn on_page_leave(tab: &mut Tab, visible_pages: Range<usize>) {
    let Some(vp) = tab.scene3d.active.as_ref() else { return };
    if vp.expanded || visible_pages.contains(&vp.key.page) {
        return;
    }
    tab.scene3d.deactivate();
}

/// The tab's document closed: forget the viewport and every model it had read.
pub fn on_doc_close(tab: &mut Tab) {
    tab.scene3d.on_doc_change();
}

// ---- What the interface asks and does ----

/// The active tab's viewport.
fn viewport(s: &App) -> Option<&Viewport3D> {
    s.tab()?.scene3d.active.as_ref()
}

fn viewport_mut(s: &mut App) -> Option<&mut Viewport3D> {
    s.tabs.get_mut(s.active)?.scene3d.active.as_mut()
}

/// A 3D viewport is open in the active tab (its keys work: `keymap::Layer::Scene3D`).
pub fn active(s: &App) -> bool {
    viewport(s).is_some()
}

/// One of the toolbar's popovers is open (Esc closes it first: `keymap::Layer::Popup`).
pub fn popover_open(s: &App) -> bool {
    viewport(s).is_some_and(|vp| vp.open_popover.is_some())
}

/// Open `which` over the toolbar, or close it when it's the one open.
pub fn toggle_popover(s: &mut App, which: Popover3D) {
    if let Some(vp) = viewport_mut(s) {
        vp.open_popover = if vp.open_popover == Some(which) { None } else { Some(which) };
    }
}

pub fn close_popover(s: &mut App) {
    if let Some(vp) = viewport_mut(s) {
        vp.open_popover = None;
    }
}

/// Settings ▸ General ▸ Active content: 3D models (on by default).
const ENABLED: &str = "models-3d";

pub fn enabled() -> bool {
    crate::config::switch(ENABLED) != Some(false)
}

pub fn set_enabled(s: &mut App, on: bool) {
    crate::config::set(ENABLED, Some(on));
    if !on {
        deactivate_all(s);
    }
    s.mark_dirty();
}

pub fn reread(s: &mut App) {
    if !enabled() {
        deactivate_all(s);
    }
}

fn deactivate_all(s: &mut App) {
    for tab in &mut s.tabs {
        tab.scene3d.deactivate();
    }
}

/// Settings ▸ General ▸ Active content: 3D models.
pub fn setting(_s: &App, k: &rune_kit::Kit) -> rune::El {
    let on = enabled();
    let switch = rune_kit::Switch::new(on)
        .label(reader_i18n::t::settings_3d())
        .hide_label()
        .on_toggle(move |s: &mut App| set_enabled(s, !on))
        .build(crate::chrome::switch_kit(k.dark))
        .key("models-3d-switch");
    crate::settings::setting(k, "models-3d", reader_i18n::t::settings_3d(), Some(reader_i18n::t::settings_3d_about()), Some(switch))
}

/// Whether Settings ▸ General's switch lets models marked to open with their page do so.
pub fn opens_automatically() -> bool {
    enabled() && crate::config::switch(AUTO) == Some(true)
}

pub fn set_opens_automatically(on: bool) {
    crate::config::set(AUTO, on.then_some(true));
}

/// `/Rect` as `[x0, y0, x1, y1]` with x0 ≤ x1 and y0 ≤ y1.
fn ordered(r: [f32; 4]) -> [f32; 4] {
    [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]
}

/// A click on page `page` at page point `at`, before an annotation is picked there: on a model
/// at rest, it opens. True when it did.
pub fn click(s: &mut App, page: usize, at: [f32; 2]) -> bool {
    if !enabled() {
        return false;
    }
    let Some(tab) = s.tab() else { return false };
    let models = models_on_page(tab, page);
    let Some(annot) = models
        .iter()
        .find(|m| {
            let r = ordered(m.rect);
            (r[0]..=r[2]).contains(&at[0]) && (r[1]..=r[3]).contains(&at[1])
        })
        .map(|m| m.annot_index)
    else {
        return false;
    };
    if s.trace {
        eprintln!("trace: 3D: opening the model at {annot} on page {}", page + 1);
    }
    activate(s, page, annot)
}

/// A press on the pages outside the viewport in its place: back to reading. A viewport filling
/// the window takes every press itself.
pub fn press_outside(s: &mut App) {
    if viewport(s).is_some_and(|vp| !vp.expanded) {
        deactivate(s);
    }
}

/// Esc: out of the window first, then out of the model (focus back on its badge). An inline
/// viewport hears it only with focus in it, or nowhere: Esc in the find bar closes the find bar.
pub fn escape(s: &mut App, tx: &mut Tx) -> bool {
    let Some(vp) = viewport(s) else { return false };
    let key = vp.key;
    if vp.expanded {
        toggle_expanded(s);
        tx.focus_when_shown(view::VIEW, true);
        return true;
    }
    if tx.focused().is_some() && !tx.focus_within(view::VIEW) {
        return false;
    }
    deactivate(s);
    tx.focus_when_shown(view::badge_key(key), true);
    true
}

/// The arrow keys: 15° a press.
pub fn key_orbit(s: &mut App, dx: f32, dy: f32) {
    orbit(s, dx * KEY_ORBIT, dy * KEY_ORBIT);
}

/// `+` closer, `−` back.
pub fn key_zoom(s: &mut App, closer: bool) {
    zoom(s, if closer { KEY_ZOOM } else { 1.0 / KEY_ZOOM });
}

/// Each frame (`App::poll`): an inline viewport whose page scrolled away goes; a decode
/// outlasting `HOLD` shows its progress; a model marked to open with its page opens, once, when
/// the switch allows it and the document's first second is over. True when something changed.
pub fn frame(s: &mut App, tx: &mut Tx) -> bool {
    let height = s.viewport[1];
    let Some(tab) = s.tabs.get_mut(s.active) else { return false };
    if tab.doc.is_none() {
        return false;
    }
    let v = &tab.view;
    // Reading mode and the page grid show no models: as good as every page out of view.
    let vis = if tab.reading.shows() || v.layout.arrange.grid() || v.layout.is_empty() { 0..0 } else { v.layout.range(v.scroll[1] - 1.0, v.scroll[1] + height / v.pinch.min(1.0) + 1.0) };
    let mut changed = false;
    if tab.scene3d.active.is_some() {
        on_page_leave(tab, vis.clone());
        changed |= tab.scene3d.active.is_none();
    }
    if let Some(vp) = tab.scene3d.active.as_mut()
        && matches!(vp.state, LoadState::Loading)
        && !vp.slow
    {
        match HOLD.checked_sub(vp.since.elapsed()) {
            Some(left) => tx.wake_after(left),
            None => {
                vp.slow = true;
                changed = true;
            }
        }
    }
    if tab.scene3d.active.is_some() || vis.is_empty() || tab.view.pinch != 1.0 || !opens_automatically() {
        return changed;
    }
    // A model marked to open with its page (`/PO`: the current page; `/PV`: one in view) that
    // hasn't opened by itself yet in this tab.
    let current = tab.view.vis.current;
    let Some(doc) = tab.doc.as_ref().map(|d| d.id()) else { return changed };
    let found = vis.clone().find_map(|page| {
        models_on_page(tab, page).iter().find_map(|m| {
            let wants = match m.activation.activate {
                ActivationWhen::PageOpen => page == current,
                ActivationWhen::PageVisible => true,
                ActivationWhen::Explicit => false,
            };
            (wants && !tab.scene3d.auto_seen.contains(&(doc, page, m.annot_index))).then_some((page, m.annot_index))
        })
    });
    let Some((page, annot)) = found else { return changed };
    if let Some(left) = STILL.checked_sub(tab.opened_at.elapsed()) {
        tx.wake_after(left);
        return changed;
    }
    tab.scene3d.auto_seen.insert((doc, page, annot));
    activate(s, page, annot) | changed
}
