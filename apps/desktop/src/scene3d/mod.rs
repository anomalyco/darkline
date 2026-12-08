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
//! The gestures, the popovers and [`effect_el`] are the viewport's interface, drawn by the next
//! change; the compositor and navigation call the rest.

// The interface's half is called from the viewport's UI, which this change doesn't build yet.
#![allow(dead_code)]

use crate::app::App;
use crate::tab::Tab;
use reader_core::pdf3d::Model3DInfo;
use reader_render_3d::reader_3d::{GoTo3DViewTarget, LightingScheme, RenderMode, Viewer3D};
use std::collections::{HashMap, HashSet};
use std::ops::Range;
use std::sync::Arc;

/// The 3D types the interface drives (render modes, lighting schemes, views), re-exported so
/// the viewport's UI needs one import.
pub use reader_render_3d::reader_3d;

mod engine;

/// The 3D effect slot's tag: the page renderer uses `0x7000_0000` (src/gpu.rs).
pub const MARK_3D: u32 = 0x3D00_0000;

/// Radians a point of orbit drag turns: 0.4° a point, a full turn in 900.
const ORBIT_PER_POINT: f64 = 0.007;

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
    /// It opened by itself (`/3DA /A /PO` or `/PV`): it auto-opens at most once a tab session.
    pub auto_opened: bool,
    /// A GoTo3DView link that arrived while the model was decoding, applied when it is ready.
    pub pending_view: Option<GoTo3DViewTarget>,
}

/// A tab's 3D: its one viewport and the per-page memo of what the document has.
#[derive(Default)]
pub struct TabScene3D {
    /// The viewport showing now, at most one a tab.
    pub active: Option<Viewport3D>,
    /// Page models by `(document, page)`, read once. Empty until a page is asked about.
    models_cache: HashMap<(u64, usize), Arc<[Model3DInfo]>>,
    /// The document `models_cache` belongs to; another document clears it.
    cache_doc: Option<u64>,
    /// Annotations that already auto-opened in this tab session: `/3D` auto-activation is
    /// once, not every time the page scrolls back.
    pub auto_seen: HashSet<(u64, usize, usize)>,
    /// The decode in flight.
    pending: Option<engine::Pending>,
}

impl TabScene3D {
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
        self.models_cache.clear();
        self.cache_doc = None;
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
pub fn models_on_page(tab: &mut Tab, page: usize) -> Arc<[Model3DInfo]> {
    let Some(doc) = &tab.doc else { return Arc::new([]) };
    let id = doc.id();
    let scene = &mut tab.scene3d;
    if scene.cache_doc != Some(id) {
        scene.models_cache.clear();
        scene.cache_doc = Some(id);
    }
    if let Some(models) = scene.models_cache.get(&(id, page)) {
        return models.clone();
    }
    let models: Arc<[Model3DInfo]> = if page < doc.page_count() { doc.models_3d(page).into() } else { Arc::new([]) };
    scene.models_cache.insert((id, page), models.clone());
    models
}

/// The place in `/Annots` of the 3D annotation a GoTo3DView action names on `page`: the one
/// there when `annot` is a 3D place, else the model at that position among the page's 3D ones,
/// else the page's first. `None` when the page has no 3D.
pub fn resolve(tab: &mut Tab, page: usize, annot: Option<u32>) -> Option<usize> {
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
        auto_opened: false,
        pending_view: None,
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
