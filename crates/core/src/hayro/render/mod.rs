// Vendored from hayro 0.9.0 (https://github.com/LaurenzV/hayro, crate `hayro`), Copyright Laurenz
// Stampfl, Apache-2.0 OR MIT. Changes: the renderer draws through `canvas::Canvas` (a vello_cpu
// context or a display-list recorder), checks a `Guard` (cancellation and a drawing budget) on
// every device call, and refuses to rasterise full-target soft masks while recording (hayro draws a soft mask at the
// size of the whole target: a page at 8x would be gigabytes). Fidelity
// fixes: a small stencil mask painted with a pattern is filled as the outline
// of its set pixels (image.rs, `set_pixels`); a dash pattern finer than a tenth of a pixel is
// drawn at its mean ink coverage (path.rs); a stroke with more than 100,000 dashes
// along it is dashed only where it crosses the target (path.rs, `visible_dashes`).
#![allow(dead_code, unused_imports, clippy::all)]

pub(crate) mod canvas;
pub(crate) mod record;

use canvas::Canvas;
use fearless_simd::Level;
use glyph_cache::GlyphCache;
use hayro_interpret::Device;
use hayro_interpret::FillRule;
use hayro_interpret::InterpreterCache;
use hayro_interpret::InterpreterSettings;
use hayro_interpret::font::{GlyphRun, HintingCache};
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::{max_decoded_len, with_max_decoded_len};
use hayro_interpret::hayro_syntax::page::Page;
use hayro_interpret::util::{RectExt, TransformExt};
use hayro_interpret::{BlendMode, Context, DrawMode, DrawProps, ImageDrawProps, SoftMask};
use hayro_interpret::{ClipPath, interpret_page};
use kurbo::{Affine, BezPath, Rect};
use pic_scale::Scaler;
use rustc_hash::FxHashMap;
use std::cell::RefCell;
use std::ops::RangeInclusive;
use std::rc::Rc;


use vello_cpu::color::palette::css::{TRANSPARENT, WHITE};
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::peniko::{Compose, Fill, Mix};
use vello_cpu::{Mask, Pixmap, RenderContext, peniko};

mod batch;
mod clip;
mod form;
mod glyph;
mod glyph_cache;
pub use glyph_cache::set_glyph_budget;
mod image;
pub use image::set_decoded_image_budget;
mod mask;
mod night;
mod paint;
mod path;
mod reduce;
mod tiling;

#[derive(Default)]
pub(crate) struct OutlineCache {
    pub(crate) map: FxHashMap<(u128, u32), Option<std::sync::Arc<BezPath>>>,
    pub(crate) bytes: usize,
}

pub(crate) struct GlobalState {
    level: Level,
    forms: RefCell<form::Cache>,
    outline_cache: Rc<RefCell<OutlineCache>>,
    glyph_cache: Rc<RefCell<GlyphCache>>,
    decoded_images: Rc<RefCell<image::DecodedImages>>,
    hinting_cache: HintingCache,
    scaler: Scaler,
    force_image_interpolation: bool,
    aliasing_threshold: Option<u8>,
    hinting: bool,
    glyph_caching: bool,
    pub(crate) guard: Guard,
}

/// Stops drawing once a render is cancelled or has drawn past its budget (path segments,
/// glyphs and image pixels, in rough units). A stop unwinds out of the interpreter.
/// Cheap to clone: clones share one count, so the caller keeps a handle that survives the unwind.
#[derive(Clone)]
pub(crate) struct Guard(std::rc::Rc<GuardInner>);

pub(crate) struct GuardInner {
    cancel: Option<crate::render::CancelToken>,
    budget: u64,
    max_calls: u64,
    used: std::cell::Cell<u64>,
    scene: std::cell::Cell<u64>,
    pub(crate) calls: std::cell::Cell<u64>,
    samples: std::cell::Cell<u64>,
    pub(crate) exceeded: std::cell::Cell<bool>,
    pub(crate) cancelled: std::cell::Cell<bool>,
}

impl std::ops::Deref for Guard {
    type Target = GuardInner;
    fn deref(&self) -> &GuardInner {
        &self.0
    }
}

impl Guard {
    pub(crate) fn new(cancel: Option<crate::render::CancelToken>, budget: u64, max_calls: u64) -> Self {
        Self(std::rc::Rc::new(GuardInner { cancel, budget, max_calls, used: Default::default(), scene: Default::default(), calls: Default::default(), samples: Default::default(), exceeded: Default::default(), cancelled: Default::default() }))
    }

    /// Long single draws can run for many scanlines between device calls.
    fn check_cancelled(&self) {
        if self.cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            self.cancelled.set(true);
            std::panic::resume_unwind(Box::new(StopRender));
        }
    }

    /// Charge one drawing call of `units` work. When the render was cancelled or ran past
    /// its budget, interpretation stops: the rest of the content stream isn't even read. It
    /// unwinds with [`StopRender`] (no panic hook runs), which the raster code catches.
    fn charge(&self, units: u64) -> bool {
        self.account(units, 1);
        false
    }

    /// Only the tile's own pixels go away after compositing. Reinterpreting
    /// content, even offscreen, must share one work and call budget across
    /// the entire retry, not a fresh allowance per tile.
    pub(super) fn next_tile(&self) {
        self.used.set(self.used.get() - self.scene.replace(0));
    }

    fn charge_scene(&self, units: u64) {
        self.account(units, 0);
        self.scene.set(self.scene.get() + units);
    }

    fn stop(&self) -> ! {
        self.exceeded.set(true);
        std::panic::resume_unwind(Box::new(StopRender))
    }

    // Streamed pixels and transient edges, like image samples, don't leave a
    // command or a path in the scene. Carry fractions across draws and still
    // check cancellation even when no sample reaches the target.
    fn stream(&self, samples: usize) {
        self.stream_u64(samples as u64);
    }

    pub(super) fn stream_u64(&self, samples: u64) {
        let total = self.samples.get().saturating_add(samples);
        self.samples.set(total % 256);
        if total >= 256 {
            self.account(total / 256, 0);
        } else {
            self.check_cancelled();
        }
    }

    fn account(&self, units: u64, commands: u64) {
        self.check_cancelled();
        let used = self.used.get() + units;
        let calls = self.calls.get() + commands;
        self.used.set(used);
        self.calls.set(calls);
        if used > self.budget || calls > self.max_calls {
            self.exceeded.set(true);
        }
        if self.exceeded.get() || self.cancelled.get() {
            std::panic::resume_unwind(Box::new(StopRender));
        }
    }


    pub(crate) fn used(&self) -> (u64, u64) {
        (self.used.get(), self.calls.get())
    }

    fn calls_left(&self) -> u64 {
        self.max_calls.saturating_sub(self.calls.get())
    }

    /// The units left of the budget.
    fn left(&self) -> u64 {
        self.budget.saturating_sub(self.used.get())
    }
}

/// Drop the glyphs placed for lists replayed at other scales (an idle thread's).
pub(crate) fn trim_replayed_glyphs() {
    glyph_cache::trim_replayed();
}

/// Drop every thread's glyphs placed for lists replayed at other scales (memory pressure).
pub(crate) fn trim_all_replayed_glyphs() {
    glyph_cache::trim_all_replayed();
}

/// The unwind payload that ends an interpretation early.
pub(crate) struct StopRender;

impl GlobalState {
    pub(crate) fn new(cache: &RenderCache<'_>, settings: &RenderSettings, guard: Guard) -> Self {
        Self {
            guard,
            level: Level::new(),
            forms: RefCell::default(),
            outline_cache: cache.outline_cache.clone(),
            glyph_cache: cache.glyph_cache.clone(),
            decoded_images: cache.decoded_images.clone(),
            hinting_cache: cache.hinting_cache.clone(),
            scaler: Scaler::new(image::RESAMPLING_FUNCTION),
            force_image_interpolation: settings.force_image_interpolation,
            aliasing_threshold: settings.aliasing_threshold,
            hinting: settings.hinting,
            glyph_caching: settings.glyph_caching,
        }
    }
}

pub(crate) struct Renderer<'a> {
    theme: crate::PageTheme,
    page_area: f64,
    page_extent: (f64, f64),
    // Depth from the outermost highlight group, including any nested normal groups.
    highlight_depth: usize,
    in_glyph_run: bool,
    global: &'a GlobalState,
    pub(crate) ctx: &'a mut dyn Canvas,
    pub(crate) inside_pattern: bool,
    clip_bounds: Vec<Rect>,
    /// Parallel to `clip_bounds`: whether that clip was pushed as a backdrop-seeded layer.
    clip_is_layer: Vec<bool>,
    clip_layer_depth: usize,
    // Queued commands own the pixels. These indices must not extend their lifetime.
    masks: FxHashMap<(u128, u128), vello_cpu::WeakMask>,
    tiles: FxHashMap<tiling::Key, std::sync::Weak<Pixmap>>,
    form_space: bool,
    pub(crate) in_type3_glyph: bool,
    /// The transparency groups open, innermost last.
    groups: Vec<Group>,
    /// Knockout shapes being drawn (`Device::push_knockout_shape`): everything opaque, in the
    /// layer that clears the group under it.
    shape: usize,
    /// The groups open when the glyph run being drawn began (`None` outside one).
    run_groups: Option<usize>,
    batch: Option<Box<RefCell<batch::Batch>>>,
    /// Whether strokes of sub-pixel dashes are drawn as runs here (`path::StrokeRun`): on the
    /// page's own renderer, which finishes its last run.
    runs: bool,
    run: Option<Box<path::StrokeRun>>,
    /// The paper, while nothing is drawn over it yet: the page's opaque backdrop.
    paper: Option<[u8; 4]>,
}

/// An open transparency group: whether it drew into a layer of its own (a non-isolated group
/// composited normally draws straight onto its backdrop), and whether it's a knockout group.
#[derive(Clone, Copy)]
struct Group {
    layer: bool,
    knockout: bool,
}

impl<'r> Renderer<'r> {
    pub(crate) fn new(ctx: &'r mut dyn Canvas, global: &'r GlobalState) -> Self {
        Self {
            global,
            theme: crate::PageTheme::Original,
            page_area: f64::INFINITY,
            page_extent: (f64::INFINITY, f64::INFINITY),
            highlight_depth: 0,
            in_glyph_run: false,
            ctx,
            inside_pattern: false,
            clip_bounds: Vec::new(),
            clip_is_layer: Vec::new(),
            clip_layer_depth: 0,
            masks: FxHashMap::default(),
            tiles: FxHashMap::default(),
            form_space: false,
            in_type3_glyph: false,
            groups: Vec::new(),
            shape: 0,
            run_groups: None,
            batch: None,
            runs: false,
            run: None,
            paper: None,
        }
    }

    /// Before anything but a stroke a run takes: the run first, and the page is no longer bare.
    fn touch(&mut self) {
        self.finish_strokes();
        self.paper = None;
    }

    /// Record a new uniform opaque backdrop when an axis-aligned solid fill covers the
    /// entire active visible bounds, so a subsequent subpixel-dashed `StrokeRun` can
    /// composite in float and round once instead of double-rounding through premul RGBA8.
    fn note_opaque_cover(&mut self, rect: Rect, props: &DrawProps<'_>, mode: &DrawMode) {
        if !matches!(mode, DrawMode::Fill(_))
            || self.shape != 0
            || !self.groups.is_empty()
            || self.in_glyph_run
            || self.in_type3_glyph
            || self.inside_pattern
            || self.theme != crate::PageTheme::Original
            || self.ctx.recording()
            || props.blend_mode != BlendMode::Normal
            || props.soft_mask.is_some()
        {
            return;
        }
        let hayro_interpret::Paint::Color(c) = &props.paint else { return };
        let [a, b, cc, d, ..] = props.transform.as_coeffs();
        if !((b == 0.0 && cc == 0.0) || (a == 0.0 && d == 0.0)) {
            return;
        }
        let rgba = c.to_rgba().to_rgba8();
        if rgba[3] != 255 {
            return;
        }
        let mapped = props.transform.transform_rect_bbox(rect);
        if mapped.inflate(1.0 / 512.0, 1.0 / 512.0).contains_rect(self.visible_bounds()) {
            self.paper = Some(rgba);
        }
    }

    /// Draw `draw` as an element of the knockout group it's in, if it is: its shape first
    /// clears what the group's earlier elements left under it.
    fn knock_out(&mut self, draw: impl Fn(&mut Self)) {
        if self.knocks_out() {
            self.push_knockout_shape();
            draw(self);
            self.pop_knockout_shape();
        }
        draw(self);
    }

    fn knocks_out(&self) -> bool {
        // A Type 3 glyph's drawings are its run's, which knocked out as a whole; a group of
        // their own knocks out within itself.
        self.shape == 0
            && self.groups.len() > self.run_groups.unwrap_or(0)
            && self.groups.last().is_some_and(|g| g.knockout)
    }

    fn push_knockout_shape(&mut self) {
        self.ctx.push_layer(None, Some(peniko::BlendMode::new(Mix::Normal, Compose::DestOut)), None, None, None);
        self.shape += 1;
    }

    fn pop_knockout_shape(&mut self) {
        self.shape -= 1;
        self.ctx.pop_layer();
    }

    fn is_highlight(&self) -> bool {
        self.highlight_depth != 0 || self.ctx.blend_mode().mix == Mix::Screen
    }

    fn misses_target(&self, bbox: Rect) -> bool {
        if !bbox.is_finite() {
            return false;
        }
        let target = Rect::new(0.0, 0.0, self.ctx.width() as f64, self.ctx.height() as f64);
        if self.clip_bounds.is_empty() {
            return !bbox.overlaps(target);
        }
        let vis = self.visible_bounds();
        if vis.is_zero_area() {
            return true;
        }
        !bbox.overlaps(vis.inflate(1.0, 1.0).intersect(target))
    }

    fn child_context(&self, width: u16, height: u16) -> RenderContext {
        let mut ctx =
            RenderContext::new_with(width, height, derive_settings(self.ctx.render_settings()));
        ctx.set_aliasing_threshold(self.global.aliasing_threshold);
        ctx
    }

    fn apply_draw_props(&mut self, props: &DrawProps<'_>) {
        self.ctx.set_transform(props.transform);
        if self.shape != 0 {
            self.ctx.reset_mask();
            self.ctx.set_blend_mode(peniko::BlendMode::default());
            return;
        }
        self.apply_soft_mask(props.soft_mask.as_ref());
        self.ctx
            .set_blend_mode(convert_blend_mode(props.blend_mode, self.theme));
    }

    fn apply_image_props(&mut self, props: &ImageDrawProps<'_>) {
        self.ctx.set_transform(props.transform);
        if self.shape != 0 {
            self.ctx.reset_mask();
            self.ctx.set_blend_mode(peniko::BlendMode::default());
            return;
        }
        self.apply_soft_mask(props.soft_mask.as_ref());
        self.ctx
            .set_blend_mode(convert_blend_mode(props.blend_mode, self.theme));
    }
}

impl<'a, 'r> Device<'a> for Renderer<'r> {
    fn skip_offscreen(&mut self, device_bbox: Rect) -> bool {
        let misses = if let Some(batch) = &self.batch {
            batch.borrow().misses(device_bbox)
        } else {
            self.misses_target(device_bbox)
        };
        if misses {
            self.global.guard.charge(16);
            true
        } else {
            false
        }
    }

    fn draw_isolated(&mut self, form: &hayro_interpret::IsolatedForm<'_, 'a>) -> bool {
        self.touch();
        if self.can_delegate_batch() {
            let mut drew = false;
            self.run_in_batch(|sub| drew = sub.isolated(form));
            return drew;
        }
        self.finish_batch();
        self.isolated(form)
    }

    fn draw_image(&mut self, image: hayro_interpret::Image<'a, '_>, props: ImageDrawProps<'a>) {
        // A strip doesn't decode the images in the other strips, and an off-tile image must not
        // flush or clone an active `Batch`. Still count every placement for the drawing budget.
        let local = Rect::new(0., 0., image.width() as f64, image.height() as f64);
        let bounds = props.transform.transform_rect_bbox(local);
        let misses = if let Some(batch) = &self.batch {
            batch.borrow().misses(bounds)
        } else {
            self.misses_target(bounds)
        };
        if misses {
            self.global.guard.charge(64);
            return;
        }
        self.touch();
        if self.can_delegate_batch() {
            if self.can_delegate_direct(props.blend_mode, props.soft_mask.is_some()) {
                self.run_in_batch_direct(|sub| Device::draw_image(sub, image, props));
            } else {
                self.run_in_batch(|sub| Device::draw_image(sub, image, props));
            }
            return;
        }
        self.finish_batch();
        // An image costs its pixels, 256 a unit, at most the decode limit's. Only a full
        // charge permits streaming a larger source into a reduced image. One past what's left of the
        // budget stopped the page there, blank after it (125 images declaring 900 M pixels each:
        // the third); it gets half of what's left instead, its decodes limited to that, so it's
        // drawn less sharp and the rest of the page is drawn. Only while that half is worth a
        // decode (16 KB past the 64 every image costs): a page of small images past the budget
        // stops as it did (73047 inline 16 x 16 stencils: drawn on, each decoded under a
        // limit of a few bytes was a canvas-sized mask, 8 GB in 14 s), and a page gets halves
        // for at most 16 images.
        const SMALLEST_SHARE: u64 = 64 + 64;
        let pixels = u64::from(image.width()) * u64::from(image.height());
        let units = 64 + pixels.min(max_decoded_len() as u64) / 256;
        let left = self.global.guard.left();
        let share = left / 2;
        let full = units <= left || share < SMALLEST_SHARE;
        let decode = if full { units } else { share } - 64;
        let guard = &self.global.guard;
        guard.charge(64);
        // A placement spanning many tiles can incur a full decode in each.
        // Only release the decode charge for tile-sized placements.
        if bounds.width() <= f64::from(crate::TILE) && bounds.height() <= f64::from(crate::TILE) {
            guard.charge_scene(decode);
        } else {
            guard.account(decode, 0);
        }
        if full {
            Self::draw_pdf_image(self, image, props, true);
        } else {
            let bytes = usize::try_from((share - 64).saturating_mul(256)).unwrap_or(usize::MAX);
            with_max_decoded_len(bytes, || Self::draw_pdf_image(self, image, props, false));
        }
    }

    fn push_clip_path(&mut self, clip_path: &ClipPath) {
        self.finish_strokes();
        if let Some(batch) = &mut self.batch {
            batch.get_mut().push(clip_path, &self.global.guard);
        } else {
            Self::push_clip_path(self, clip_path);
        }
    }

    fn push_clip_rect(&mut self, rect: &Rect) {
        self.finish_strokes();
        if let Some(batch) = &mut self.batch {
            batch.get_mut().push_rect(*rect, &self.global.guard);
        } else {
            Self::push_clip_rect(self, rect);
        }
    }

    fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend_mode: BlendMode,
    ) {
        self.touch();
        self.finish_batch();
        Self::push_transparency_group(self, opacity, mask, blend_mode);
    }

    fn push_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'a>>,
        blend_mode: BlendMode,
        isolated: bool,
        knockout: bool,
    ) {
        self.touch();
        self.finish_batch();
        Self::push_group(self, opacity, mask, blend_mode, isolated, knockout);
    }

    fn knocks_out(&self) -> bool {
        Self::knocks_out(self)
    }

    fn push_knockout_shape(&mut self) {
        self.touch();
        self.finish_batch();
        Self::push_knockout_shape(self);
    }

    fn pop_knockout_shape(&mut self) {
        self.touch();
        Self::pop_knockout_shape(self);
    }

    fn pop_clip(&mut self) {
        self.finish_strokes();
        if let Some(batch) = &mut self.batch {
            batch.get_mut().pop();
        } else {
            Self::pop_clip(self);
        }
    }

    fn pop_transparency_group(&mut self) {
        self.touch();
        Self::pop_transparency_group(self);
    }

    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        if let Some(batch) = &self.batch {
            if batch.borrow_mut().path(path, &props, draw_mode, self) {
                return;
            }
            if path.elements().len() as u64 <= self.global.guard.max_calls && self.can_delegate_batch() {
                if self.can_delegate_direct(props.blend_mode, props.soft_mask.is_some()) {
                    self.run_in_batch_direct(|sub| Device::draw_path(sub, path, props, draw_mode));
                } else {
                    self.run_in_batch(|sub| Device::draw_path(sub, path, props, draw_mode));
                }
                return;
            }
            self.finish_batch();
        }
        self.charge_path(path, &props, draw_mode);
        if self.join_strokes(path, &props, draw_mode) {
            return;
        }
        self.touch();
        self.knock_out(|r| Self::draw_path(r, path, props.clone(), draw_mode));
        if let Some(rect) = batch::rect_shape(path) {
            self.note_opaque_cover(rect, &props, draw_mode);
        }
    }

    fn draw_path_owned(&mut self, path: BezPath, props: DrawProps<'a>, draw_mode: &DrawMode) {
        let path = if let Some(batch) = &self.batch {
            let result = batch.borrow_mut().path_owned(path, &props, draw_mode, self);
            match result {
                Ok(()) => return,
                Err(path) => {
                    if path.elements().len() as u64 <= self.global.guard.max_calls && self.can_delegate_batch() {
                        if self.can_delegate_direct(props.blend_mode, props.soft_mask.is_some()) {
                            self.run_in_batch_direct(|sub| Device::draw_path_owned(sub, path, props, draw_mode));
                        } else {
                            self.run_in_batch(|sub| Device::draw_path_owned(sub, path, props, draw_mode));
                        }
                        return;
                    }
                    self.finish_batch();
                    path
                }
            }
        } else {
            path
        };
        self.charge_path(&path, &props, draw_mode);
        if self.join_strokes(&path, &props, draw_mode) {
            return;
        }
        self.touch();
        if self.knocks_out() {
            // Knockout draws the path twice (shape then paint), so keep it borrowed.
            self.knock_out(|r| Self::draw_path(r, &path, props.clone(), draw_mode));
        } else if let DrawMode::Fill(f) = draw_mode {
            let cover = batch::rect_shape(&path);
            let props_for_cover = cover.is_some().then(|| props.clone());
            Self::fill_path_owned(self, path, props, *f);
            if let (Some(rect), Some(p)) = (cover, props_for_cover) {
                self.note_opaque_cover(rect, &p, draw_mode);
            }
        } else {
            Self::draw_path(self, &path, props, draw_mode);
        }
    }

    fn draw_rect(&mut self, rect: &Rect, props: DrawProps<'a>, draw_mode: &DrawMode) {
        self.touch();
        if let Some(batch) = &self.batch {
            if batch.borrow_mut().rect(*rect, &props, draw_mode, self.global) {
                return;
            }
            if self.can_delegate_batch() {
                if self.can_delegate_direct(props.blend_mode, props.soft_mask.is_some()) {
                    self.run_in_batch_direct(|sub| Device::draw_rect(sub, rect, props, draw_mode));
                } else {
                    self.run_in_batch(|sub| Device::draw_rect(sub, rect, props, draw_mode));
                }
                return;
            }
            self.finish_batch();
        }
        if self.global.guard.charge(5) {
            return;
        }
        self.knock_out(|r| Self::draw_rect(r, rect, props.clone(), draw_mode));
        self.note_opaque_cover(*rect, &props, draw_mode);
    }

    fn draw_glyph_run(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        self.touch();
        if let Some(batch) = &self.batch {
            if batch.borrow_mut().glyphs(glyph_run, &props, draw_mode, self) {
                return;
            }
            if self.can_delegate_batch() {
                let plain = matches!(draw_mode, DrawMode::Fill(_))
                    && self.can_delegate_direct(props.blend_mode, props.soft_mask.is_some())
                    && glyph_run.glyphs().iter().all(|g| matches!(&**g, hayro_interpret::font::Glyph::Outline(_)));
                if plain {
                    self.run_in_batch_direct(|sub| Device::draw_glyph_run(sub, glyph_run, props, draw_mode));
                } else {
                    self.run_in_batch(|sub| Device::draw_glyph_run(sub, glyph_run, props, draw_mode));
                }
                return;
            }
            self.finish_batch();
        }
        if self.global.guard.charge(8 * glyph_run.glyphs().len() as u64) {
            return;
        }
        let draw = |r: &mut Self| {
            // Type 3 glyphs can draw ordinary paths and even nested glyph runs.
            let previous = std::mem::replace(&mut r.in_glyph_run, true);
            let groups = r.run_groups.replace(r.groups.len());
            Self::draw_glyph_run(r, glyph_run, props.clone(), draw_mode);
            r.run_groups = groups;
            r.in_glyph_run = previous;
        };
        if matches!(draw_mode, DrawMode::Invisible) {
            draw(self);
        } else {
            self.knock_out(draw);
        }
    }
}

/// A cache used by the renderer.
///
/// Ideally, such a cache should be constructed once per PDF and then reused across
/// multiple render invocations on the same document.
// TODO: Allow clearing the cache.
#[derive(Default)]
pub struct RenderCache<'a> {
    pub(crate) interpreter_cache: InterpreterCache<'a>,
    pub(crate) outline_cache: Rc<RefCell<OutlineCache>>,
    pub(crate) glyph_cache: Rc<RefCell<GlyphCache>>,
    /// Raster images drawn more than once across renders of this document (`image::DecodedImages`).
    pub(crate) decoded_images: Rc<RefCell<image::DecodedImages>>,
    pub(crate) hinting_cache: HintingCache,
    /// Glyphs' inked areas by their outline's key (`hayro::text`, styled): drawing the outline of
    /// each letter on each page to measure it was a quarter to a half of reading pages for an export.
    pub(crate) glyph_areas: RefCell<FxHashMap<u128, f64>>,
    /// The pages this thread drew last, detached (`raster::page`).
    pub(crate) pages: RefCell<Vec<(usize, Rc<Page<'a>>)>>,
}

impl<'a> RenderCache<'a> {
    /// Create a new render cache.
    pub fn new() -> Self {
        Self {
            interpreter_cache: InterpreterCache::new(),
            outline_cache: Rc::new(RefCell::new(OutlineCache::default())),
            glyph_cache: Rc::new(RefCell::new(GlyphCache::default())),
            decoded_images: Rc::new(RefCell::new(image::DecodedImages::default())),
            hinting_cache: HintingCache::new(),
            glyph_areas: RefCell::default(),
            pages: RefCell::default(),
        }
    }
}

/// Settings for rendering a page.
#[derive(Clone, Copy)]
pub struct RenderSettings {
    pub theme: crate::PageTheme,
    pub paper: [u8; 4],
    /// Whether all images should forcibly be rendered with bilinear interpolation.
    pub force_image_interpolation: bool,
    /// The aliasing threshold for fills and strokes.
    ///
    /// `None` (the default) enables anti-aliasing; `Some(threshold)` paints pixels
    /// whose coverage exceeds the threshold.
    pub aliasing_threshold: Option<u8>,
    /// Whether text should be hinted.
    pub hinting: bool,
    /// Whether rasterized glyphs should be cached and reused.
    pub glyph_caching: bool,
    /// Worker threads for the sequential page pass when the context itself has none (a
    /// single-threaded `RenderContext`); 0 uses the context's own thread count.
    pub seq_threads: u16,
}

impl Default for RenderSettings {
    fn default() -> Self {
        Self {
            theme: crate::PageTheme::Original,
            paper: [0; 4],
            force_image_interpolation: false,
            aliasing_threshold: None,
            hinting: true,
            glyph_caching: true,
            seq_threads: 0,
        }
    }
}

/// Which sequential page pass [`render_into`] may attempt.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum SequentialMode {
    /// Try the sequential pass, falling back to interpreting the page if it declines.
    Auto,
    /// Only try the sequential pass; `render_into` returns whether it drew the page.
    Only,
    /// Do not try the sequential pass.
    Skip,
}

/// Whether `page` meets the sequential pass's cheap page-level preconditions, so the
/// caller can avoid building a threaded `RenderContext` for a page it will stream.
/// `clip_crop_box` depends on the transform and is checked again before drawing.
pub(crate) fn can_stream(
    page: &Page<'_>,
    w: u16,
    h: u16,
    budget: u64,
    settings: &InterpreterSettings,
    render_settings: &RenderSettings,
) -> bool {
    render_settings.paper[3] == 255
        && render_settings.theme == crate::PageTheme::Original
        && settings.render_content.contains(hayro_interpret::RenderContent::PAGE)
        && sequential::eligible(page, render_settings.paper)
        && {
            let area = usize::from(w) * usize::from(h);
            sequential::can_stream(page, (budget as usize).max(area.saturating_mul(4)))
        }
}

/// Interpret `page` and draw it into `ctx` with `transform` (page user space to target pixels).
/// Returns whether the sequential pass drew the page.
pub(crate) fn render_into<'a>(
    page: &Page<'a>,
    cache: &RenderCache<'a>,
    interpreter_settings: &InterpreterSettings,
    render_settings: &RenderSettings,
    ctx: &mut dyn Canvas,
    transform: Affine,
    guard: Guard,
    sequential_mode: SequentialMode,
) -> bool {
    let seq_threads = if render_settings.seq_threads != 0 {
        render_settings.seq_threads
    } else {
        ctx.render_settings().num_threads
    };
    let mut reuse;
    let ctx: &mut dyn Canvas = if ctx.recording() {
        ctx
    } else {
        reuse = Reuse::new(ctx, guard.clone());
        &mut reuse
    };
    let target = Rect::new(0.0, 0.0, ctx.width() as f64, ctx.height() as f64);
    let mut state = Context::new(
        transform,
        target,
        &cache.interpreter_cache,
        page.xref(),
        interpreter_settings.clone(),
    );
    ctx.take_current_state();
    ctx.reset_mask();
    ctx.reset_filter_effect();
    ctx.set_aliasing_threshold(render_settings.aliasing_threshold);

    let global = GlobalState::new(cache, render_settings, guard);
    global.forms.borrow_mut().remaining = u64::from(ctx.width()) * u64::from(ctx.height());
    {
        let mut device = Renderer::new(ctx, &global);
        let crop_box = page.intersected_crop_box().to_kurbo();
        let [a, b, c, d, _, _] = transform.as_coeffs();
        let axis_aligned = (b == 0.0 && c == 0.0) || (a == 0.0 && d == 0.0);
        let mapped_crop_box = transform.transform_rect_bbox(crop_box);
        device.theme = render_settings.theme;
        device.page_extent = (mapped_crop_box.width(), mapped_crop_box.height());
        device.page_area = mapped_crop_box.width() * mapped_crop_box.height();
        let clip_crop_box = !axis_aligned || !mapped_crop_box.inflate(1.0 / 256.0, 1.0 / 256.0).contains_rect(target);

        if clip_crop_box {
            device.ctx.set_transform(transform);
            device.ctx.push_clip_rect(&crop_box);
            device.clip_bounds.push(mapped_crop_box.intersect(target));
            device.clip_is_layer.push(false);
        }

        // For a normal, opaque page the source-over backdrop is paper from
        // the first operation. Don't bake it into a group, mask or replay.
        let can_try_sequential = !clip_crop_box
            && !device.ctx.recording()
            && device.theme == crate::PageTheme::Original
            && interpreter_settings.render_content.contains(hayro_interpret::RenderContent::PAGE);
        if can_try_sequential
            && sequential_mode != SequentialMode::Skip
            && sequential::draw(&mut device, page, interpreter_settings, cache, transform, render_settings.paper, seq_threads)
        {
            return true;
        }
        if sequential_mode == SequentialMode::Only {
            if clip_crop_box {
                device.pop_clip();
            }
            return false;
        }
        if can_try_sequential {
            device.batch = batch::Batch::for_page(page, device.ctx, &global.guard, render_settings.paper);
            if device.batch.is_none() && render_settings.paper[3] == 255 {
                device.paper = Some(render_settings.paper);
            }
        }
        device.runs = !device.ctx.recording();
        // A budget stop still returns what was drawn before it.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| interpret_page(page, &mut state, &mut device)));
        if let Err(payload) = result {
            if payload.is::<StopRender>() && !global.guard.cancelled.get() {
                device.finish_batch();
                device.finish_strokes();
            }
            std::panic::resume_unwind(payload);
        }
        device.finish_batch();
        device.finish_strokes();

        if clip_crop_box {
            device.pop_clip();
        }
    }
    false
}

/// A canvas that expands a recurring stroke once. vello_common strokes a path by expanding it
/// in path space, within a tolerance set by the transform's scale alone (`flatten::stroke`),
/// and filling that outline nonzero: the same outline filled under each transform draws the
/// same pixels. A form placed many times, moved and rotated, otherwise expands its strokes
/// again at every placement (a page of 3,125 placements of a 300-curve rosette: 1.6 s, three
/// quarters of it expanding the same outline).
struct Reuse<'c> {
    inner: &'c mut dyn Canvas,
    /// The outlines kept are geometry kept for the page: they come out of its drawing budget.
    guard: Guard,
    /// Strokes drawn once, by hash: most never recur, and keep no copy.
    seen: rustc_hash::FxHashSet<u64>,
    outlines: FxHashMap<u64, (Vec<u64>, std::sync::Arc<BezPath>)>,
    /// Recurring strokes being expanded off the drawing thread, which strokes them as usual
    /// meanwhile.
    expanding: rustc_hash::FxHashSet<u64>,
    expander: Option<Expander>,
    /// Path elements handed to the rasteriser since its workers last caught up.
    queued: usize,
}

/// Path elements a page hands the rasteriser before waiting for its workers to catch up. Its
/// queue is unbounded: three pages placing a rosette 3,125 times, read faster than the workers
/// rasterise them, peaked at 610 MiB with 8 threads and 1.5 GB with one; 445 MiB with this
/// bound (and 515 with twice it, 410 with half, which took 10% longer).
const QUEUED_ELEMENTS: usize = 1 << 18;

/// A thread expanding strokes in turn. Dropping it ends the thread after the stroke it's on, if
/// any (at most one stroke's expansion, which the drawing thread would have done itself);
/// nothing waits for it, so a cancelled page returns at once.
struct Expander {
    jobs: std::sync::mpsc::Sender<(u64, Vec<u64>, BezPath, kurbo::Stroke, f64, bool)>,
    done: std::sync::mpsc::Receiver<(u64, Vec<u64>, std::sync::Arc<BezPath>)>,
    closed: std::sync::Arc<std::sync::atomic::AtomicBool>,
}

impl Drop for Expander {
    fn drop(&mut self) {
        self.closed.store(true, std::sync::atomic::Ordering::Relaxed);
    }
}

impl Expander {
    #[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
    fn spawn() -> Option<Self> {
        let (jobs, inbox) = std::sync::mpsc::channel::<(u64, Vec<u64>, BezPath, kurbo::Stroke, f64, bool)>();
        let (outbox, done) = std::sync::mpsc::channel();
        let closed = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let open = closed.clone();
        std::thread::Builder::new()
            .spawn(move || {
                for (hash, key, path, stroke, tolerance, force_union) in inbox {
                    if open.load(std::sync::atomic::Ordering::Relaxed) {
                        break;
                    }
                    let outline = vello_common::flatten::stroke_outline_with(
                        path.elements(),
                        &stroke,
                        tolerance,
                        force_union,
                    );
                    if outbox.send((hash, key, std::sync::Arc::new(outline))).is_err() {
                        break;
                    }
                }
            })
            .ok()?;
        Some(Self { jobs, done, closed })
    }

    #[cfg(not(all(feature = "threads", not(target_arch = "wasm32"))))]
    fn spawn() -> Option<Self> {
        None
    }
}

impl<'c> Reuse<'c> {
    fn new(inner: &'c mut dyn Canvas, guard: Guard) -> Self {
        Self {
            inner,
            guard,
            seen: Default::default(),
            outlines: Default::default(),
            expanding: Default::default(),
            expander: None,
            queued: 0,
        }
    }

    fn queue(&mut self, elements: usize) {
        self.queued += elements;
        if self.queued >= QUEUED_ELEMENTS {
            self.queued = 0;
            self.inner.flush();
        }
    }

    /// The outline vello_common would fill for `path` under the current stroke and transform,
    /// once the same stroke recurs; none for a first stroke or a dashed one.
    fn outline(&mut self, path: &BezPath) -> Option<std::sync::Arc<BezPath>> {
        use std::hash::Hasher;
        let stroke = self.inner.stroke();
        if !stroke.dash_pattern.is_empty() {
            return None;
        }
        let (tolerance, force_union) = vello_common::flatten::stroke_expansion_params(
            path.elements(),
            stroke,
            *self.inner.transform(),
        );
        let style = [
            stroke.width.to_bits(),
            stroke.miter_limit.to_bits(),
            tolerance.to_bits(),
            stroke.join as u64
                | (stroke.start_cap as u64) << 8
                | (stroke.end_cap as u64) << 16
                | u64::from(force_union) << 24,
        ];
        // The stroke and every element, bit for bit.
        let words = |f: &mut dyn FnMut(u64)| {
            style.iter().for_each(|w| f(*w));
            for el in path.elements() {
                let (tag, points): (u64, &[kurbo::Point]) = match el {
                    kurbo::PathEl::MoveTo(p) => (0, std::slice::from_ref(p)),
                    kurbo::PathEl::LineTo(p) => (1, std::slice::from_ref(p)),
                    kurbo::PathEl::QuadTo(p, q) => (2, &[*p, *q][..]),
                    kurbo::PathEl::CurveTo(p, q, r) => (3, &[*p, *q, *r][..]),
                    kurbo::PathEl::ClosePath => (4, &[][..]),
                };
                f(tag);
                for p in points {
                    f(p.x.to_bits());
                    f(p.y.to_bits());
                }
            }
        };
        let mut hasher = rustc_hash::FxHasher::default();
        words(&mut |w| hasher.write_u64(w));
        let hash = hasher.finish();
        if let Some(expander) = &self.expander {
            for (hash, key, outline) in expander.done.try_iter() {
                self.expanding.remove(&hash);
                self.outlines.insert(hash, (key, outline));
            }
        }
        if let Some((stored, outline)) = self.outlines.get(&hash) {
            let mut at = 0;
            let mut same = true;
            words(&mut |w| {
                same &= stored.get(at) == Some(&w);
                at += 1;
            });
            return (same && at == stored.len()).then(|| outline.clone());
        }
        if self.seen.insert(hash) || self.expanding.contains(&hash) {
            return None;
        }
        let mut key = Vec::new();
        words(&mut |w| key.push(w));
        // The path is kept (as the key) and so is its outline: charge both, as a draw charges a
        // path's elements, while what's left of the budget allows it.
        let units = 2 * path.elements().len() as u64 + 1;
        if units > self.guard.left() {
            return None;
        }
        self.guard.account(units, 0);
        if self.expander.is_none() {
            self.expander = Expander::spawn();
        }
        if let Some(expander) = &self.expander
            && expander
                .jobs
                .send((hash, key.clone(), path.clone(), stroke.clone(), tolerance, force_union))
                .is_ok()
        {
            self.expanding.insert(hash);
            return None;
        }
        let outline = std::sync::Arc::new(vello_common::flatten::stroke_outline_with(
            path.elements(),
            stroke,
            tolerance,
            force_union,
        ));
        self.outlines.insert(hash, (key, outline.clone()));
        Some(outline)
    }
}

impl Canvas for Reuse<'_> {
    fn width(&self) -> u16 { self.inner.width() }
    fn height(&self) -> u16 { self.inner.height() }
    fn set_transform(&mut self, t: Affine) { self.inner.set_transform(t) }
    fn transform(&self) -> &Affine { self.inner.transform() }
    fn set_fill_rule(&mut self, f: Fill) { self.inner.set_fill_rule(f) }
    fn fill_rule(&self) -> &Fill { self.inner.fill_rule() }
    fn set_paint_dyn(&mut self, p: vello_cpu::PaintType) { self.inner.set_paint_dyn(p) }
    fn set_paint_transform(&mut self, t: Affine) { self.inner.set_paint_transform(t) }
    fn set_stroke(&mut self, s: kurbo::Stroke) { self.inner.set_stroke(s) }
    fn stroke(&self) -> &kurbo::Stroke { self.inner.stroke() }
    fn set_blend_mode(&mut self, b: peniko::BlendMode) { self.inner.set_blend_mode(b) }
    fn blend_mode(&self) -> peniko::BlendMode { self.inner.blend_mode() }
    fn set_tint(&mut self, t: Option<vello_cpu::Tint>) { self.inner.set_tint(t) }
    fn set_aliasing_threshold(&mut self, a: Option<u8>) { self.inner.set_aliasing_threshold(a) }
    fn fill_path(&mut self, p: &BezPath) {
        self.inner.fill_path(p);
        self.queue(p.elements().len());
    }
    fn stroke_path(&mut self, p: &BezPath) {
        match self.outline(p) {
            Some(outline) => {
                let rule = *self.inner.fill_rule();
                self.inner.set_fill_rule(Fill::NonZero);
                self.inner.fill_path(&outline);
                self.inner.set_fill_rule(rule);
                self.queue(outline.elements().len());
            }
            None => {
                self.inner.stroke_path(p);
                self.queue(p.elements().len());
            }
        }
    }
    fn fill_rect(&mut self, r: &Rect) {
        self.inner.fill_rect(r);
        // A rectangle's task takes about what a path element's does.
        self.queue(1);
    }
    fn push_clip_path(&mut self, p: &BezPath) { self.inner.push_clip_path(p) }
    fn push_clip_rect(&mut self, r: &Rect) { self.inner.push_clip_rect(r) }
    fn pop_clip(&mut self) { self.inner.pop_clip() }
    fn push_layer(&mut self, clip: Option<&BezPath>, blend: Option<peniko::BlendMode>, opacity: Option<f32>, mask: Option<Mask>, filter: Option<vello_cpu::filter_effects::Filter>) {
        self.inner.push_layer(clip, blend, opacity, mask, filter)
    }
    fn push_backdrop_layer(&mut self, opacity: Option<f32>, mask: Option<Mask>) {
        self.inner.push_backdrop_layer(opacity, mask)
    }
    fn push_backdrop_clip_layer(&mut self, clip: &BezPath) -> bool {
        self.inner.push_backdrop_clip_layer(clip)
    }
    fn pop_layer(&mut self) { self.inner.pop_layer() }
    fn set_mask(&mut self, m: Mask) { self.inner.set_mask(m) }
    fn reset_mask(&mut self) { self.inner.reset_mask() }
    fn reset_filter_effect(&mut self) { self.inner.reset_filter_effect() }
    fn take_current_state(&mut self) { self.inner.take_current_state() }
    fn render_settings(&self) -> &vello_cpu::RenderSettings { self.inner.render_settings() }
    fn flush(&mut self) { self.inner.flush() }
    fn render_to(&mut self, pix: &mut Pixmap, res: &mut vello_cpu::Resources) { self.inner.render_to(pix, res) }
    fn recording(&self) -> bool { self.inner.recording() }
    fn unsupported(&mut self, what: &'static str) { self.inner.unsupported(what) }
    fn can_fit(&self, bytes: usize) -> bool { self.inner.can_fit(bytes) }
    fn cannot_hold(&mut self, bytes: usize) -> bool { self.inner.cannot_hold(bytes) }
    fn scale_bound(&mut self) { self.inner.scale_bound() }
    fn record_glyph(&mut self, g: record::GlyphOp, ppem: Option<f64>) { self.inner.record_glyph(g, ppem) }
    fn set_stroke_spec(&mut self, s: &path::StrokeSpec) { self.inner.set_stroke_spec(s) }
    fn set_gradient_transform(&mut self, inverse: Affine, gradient: Affine) { self.inner.set_gradient_transform(inverse, gradient) }
    fn fill_segment(&mut self, ends: [kurbo::Point; 2], outline: &BezPath) {
        self.inner.fill_segment(ends, outline);
        self.queue(outline.elements().len());
    }
}

pub(crate) fn derive_settings(settings: &vello_cpu::RenderSettings) -> vello_cpu::RenderSettings {
    vello_cpu::RenderSettings {
        num_threads: 0,
        ..*settings
    }
}

fn convert_fill_rule(fill_rule: FillRule) -> Fill {
    match fill_rule {
        FillRule::NonZero => Fill::NonZero,
        FillRule::EvenOdd => Fill::EvenOdd,
    }
}

fn convert_blend_mode(blend_mode: BlendMode, theme: crate::PageTheme) -> peniko::BlendMode {
    let mix = match blend_mode {
        BlendMode::Normal => Mix::Normal,
        BlendMode::Multiply => Mix::Multiply,
        BlendMode::Screen => Mix::Screen,
        BlendMode::Overlay => Mix::Overlay,
        BlendMode::Darken => Mix::Darken,
        BlendMode::Lighten => Mix::Lighten,
        BlendMode::ColorDodge => Mix::ColorDodge,
        BlendMode::ColorBurn => Mix::ColorBurn,
        BlendMode::HardLight => Mix::HardLight,
        BlendMode::SoftLight => Mix::SoftLight,
        BlendMode::Difference => Mix::Difference,
        BlendMode::Exclusion => Mix::Exclusion,
        BlendMode::Hue => Mix::Hue,
        BlendMode::Saturation => Mix::Saturation,
        BlendMode::Color => Mix::Color,
        BlendMode::Luminosity => Mix::Luminosity,
    };

    // Multiply highlights can only darken the paper. Use the dual blend on light ink.
    let mix = if theme == crate::PageTheme::Night {
        match mix {
            Mix::Multiply => Mix::Screen,
            Mix::Screen => Mix::Multiply,
            Mix::Darken => Mix::Lighten,
            Mix::Lighten => Mix::Darken,
            other => other,
        }
    } else {
        mix
    };
    peniko::BlendMode::new(mix, Compose::SrcOver)
}

// Very large file-backed streams need an immediate target before we know
// the decoded length. Keep the pass private until the last stream validates:
// a bad filter or an unsupported paint can still use the normal pipeline.
mod sequential {
    use super::*;
    use hayro_interpret::{
        ContentStream, Paint, StreamDevice, StrokeProps,
        color::FillBytesResult,
        font::OutlineGlyph,
        hayro_syntax::{
            content::{self, TypedIter, stream::Contents},
            object::Name,
        },
        util::Float64Ext,
    };
    use kurbo::{PathEl, Point, Shape};
    use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use vello_common::strip_generator::{GenerationMode, StripGenerator, StripStorage};
    use vello_cpu::{
        Image, ImageSource,
        peniko::{ImageQuality, ImageSampler},
    };
    type Color = [u8; 4];

    pub(super) fn eligible(page: &Page<'_>, paper: Color) -> bool {
        paper[3] == 255 && !page.raw().contains_key(b"Annots")
    }

    pub(super) fn can_stream(page: &Page<'_>, threshold: usize) -> bool {
        Contents::for_page(page, threshold).is_some()
    }

    pub(super) fn draw<'a>(
        r: &mut Renderer<'_>,
        page: &Page<'a>,
        settings: &InterpreterSettings,
        cache: &RenderCache<'a>,
        transform: Affine,
        paper: Color,
        seq_threads: u16,
    ) -> bool {
        let (w, h) = (r.ctx.width(), r.ctx.height());
        let guard = &r.global.guard;
        let area = usize::from(w) * usize::from(h);
        let Some(input) = Contents::for_page(page, (guard.budget as usize).max(area.saturating_mul(4))) else {
            return false;
        };
        if !eligible(page, paper) {
            return false;
        }
        let res = page.resources();
        let threads = usize::from(seq_threads);
        let target = Rect::new(0., 0., w.into(), h.into());
        let mut context = Context::new(transform, target, &cache.interpreter_cache, page.xref(), settings.clone());
        let mut stream = ContentStream::default();
        let canvas = Canvas::new(usize::from(w), usize::from(h), paper);
        let level = r.ctx.render_settings().level;
        let mut surface = Surface {
            r,
            canvas,
            target,
            clip: None,
            clip_stack: Vec::new(),
            clip_bytes: 0,
            clip_snapshots: 0,
            fallback: None,
            fallback_flushes: 0,
            copy_units: 0,
            group_depth: 0,
            generator: StripGenerator::new(w, h, level),
            strips: StripStorage::default(),
            stamps: std::iter::repeat_with(|| None).take(256).collect(),
            stamp_bytes: 0,
            blank: content::BlankText::install(),
            mask: Vec::new(),
            pool: WorkerPool::new(if cfg!(feature = "threads") {
                threads
                    .saturating_sub(1)
                    .max(1)
                    .min(std::thread::available_parallelism().map_or(1, usize::from))
            } else {
                1
            }),
            bins: ScratchBins::default(),
            scratch_path: Vec::new(),
            chunks: Vec::new(),
            coverage: Vec::new(),
            fills: Fills::default(),
            batch_fills: cfg!(feature = "threads") && threads > 1,
            painted: Default::default(),
            split: false,
            valid: true,
            short_pixels: Vec::new(),
        };
        let (used, calls) = guard.used();
        let samples = guard.samples.get();
        let scene = guard.scene.get();
        let exceeded = guard.exceeded.get();
        guard.charge(64);
        guard.charge_scene(area as u64 / 256);
        let parallel = threads > 1;
        // As on the regular batch path, a budget stop submits the prefix
        // already painted. Cancellation still unwinds without submitting.
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            pipeline(input, parallel, || guard.check_cancelled(), |block, filled| {
                guard.check_cancelled();
                surface.split = cfg!(feature = "threads") && filled >= 256 * 1024;
                stream.push_owned(block, PREFIX, filled, res, &mut context, &mut surface)
            }) && stream.push(&[], res, &mut context, &mut surface)
        }));
        if result.as_ref().is_err_and(|e| !e.is::<StopRender>() || guard.cancelled.get()) {
            std::panic::resume_unwind(result.unwrap_err());
        }
        // If a budget stop only happened because of the sequential pass's own
        // fallback/clip-snapshot copies, decline cleanly so the batch/command path
        // renders the page without spurious truncation.
        let copy_stopped = result.is_err()
            && surface.copy_units > 0
            && guard.used.get().saturating_sub(surface.copy_units) <= guard.budget
            && guard.calls.get() <= guard.max_calls;
        if matches!(result, Ok(false)) || !surface.valid || copy_stopped {
            guard.used.set(used);
            guard.calls.set(calls);
            guard.samples.set(samples);
            guard.scene.set(scene);
            guard.exceeded.set(exceeded);
            return false;
        }
        surface.finish_all();
        if !surface.valid {
            guard.used.set(used);
            guard.calls.set(calls);
            guard.samples.set(samples);
            guard.scene.set(scene);
            guard.exceeded.set(exceeded);
            return false;
        }
        let pixels = surface.canvas.into_pixmap();
        drop(surface.blank);
        r.ctx.set_transform(Affine::IDENTITY);
        r.ctx.set_paint_transform(Affine::IDENTITY);
        r.ctx.set_paint(Image {
            image: ImageSource::Pixmap(Arc::new(pixels)),
            sampler: ImageSampler {
                quality: ImageQuality::Low,
                ..Default::default()
            },
        });
        r.ctx.fill_rect(&target);
        if let Err(e) = result {
            std::panic::resume_unwind(e);
        }
        true
    }

    const PREFIX: usize = 4096;
    const BUFFER: usize = PREFIX + content::stream::BLOCK_SIZE;

    fn alloc_block() -> Vec<u8> {
        vec![0u8; BUFFER]
    }

    fn pipeline(
        input: Contents,
        parallel: bool,
        mut check_cancel: impl FnMut(),
        mut consume: impl FnMut(Vec<u8>, usize) -> (bool, Vec<u8>),
    ) -> bool {
        let (recycle_tx, recycle_rx) = std::sync::mpsc::sync_channel::<Vec<u8>>(6);
        #[cfg(feature = "threads")]
        if parallel {
            return std::thread::scope(|scope| {
                let (tx, rx) = std::sync::mpsc::sync_channel::<(Vec<u8>, usize)>(3);
                let producer = scope.spawn(move || {
                    input.read_blocks(
                        true,
                        PREFIX,
                        || recycle_rx.try_recv().unwrap_or_else(|_| alloc_block()),
                        |buf, filled| tx.send((buf, filled)).is_ok(),
                    )
                });
                let mut keep = true;
                loop {
                    let Ok((buf, filled)) = rx.recv() else {
                        break;
                    };
                    if filled == 0 {
                        check_cancel();
                        if buf.capacity() >= BUFFER {
                            let _ = recycle_tx.try_send(buf);
                        }
                        continue;
                    }
                    let (cont, buf) = consume(buf, filled);
                    if buf.capacity() >= BUFFER {
                        let _ = recycle_tx.try_send(buf);
                    }
                    if !cont {
                        keep = false;
                        break;
                    }
                }
                drop(rx);
                let decoded = producer.join().unwrap_or(false);
                keep && decoded
            });
        }
        let _ = &mut check_cancel;
        input.read_blocks(
            parallel,
            PREFIX,
            || recycle_rx.try_recv().unwrap_or_else(|_| alloc_block()),
            |buf, filled| {
                if filled == 0 {
                    check_cancel();
                    if buf.capacity() >= BUFFER {
                        let _ = recycle_tx.try_send(buf);
                    }
                    return true;
                }
                let (cont, buf) = consume(buf, filled);
                if buf.capacity() >= BUFFER {
                    let _ = recycle_tx.try_send(buf);
                }
                cont
            },
        )
    }

    /// Total memory budget for saved backdrop-seeded clip layers in the sequential pass.
    /// Deeper nested clip stacks (e.g. tens of thousands of un-restored clips) decline
    /// cleanly so the batch renderer's exact subpixel `NestedClip` handles them in O(1) memory.
    const MAX_CLIP_SNAPSHOT_BYTES: usize = 64 * 1024 * 1024;
    /// Maximum fallback round-trips and full-canvas clip snapshots before declining
    /// the sequential pass so pages that alternate heavily (e.g. thousands of clipped
    /// images or alpha/text switches) run on the batch/command path without O(N) copies.
    const MAX_SEQ_FALLBACK_FLUSHES: u32 = 32;
    const MAX_SEQ_CLIP_SNAPSHOTS: u32 = 32;

    enum ClipEntry {
        Rect(Rect),
        /// Backdrop-seeded arbitrary clip layer: drawing inside the clip runs directly into
        /// `canvas` at full speed, and `pop_clip` blends `lerp(backdrop, canvas, mask)`
        /// so overlapping primitives do not double-composite antialiased clip edges.
        Mask {
            prev_clip: Rect,
            fill: FillRule,
            path: BezPath,
            mask: Vec<u8>,
            backdrop: Vec<[u16; 3]>,
        },
    }

    /// Lazy backdrop-seeded `RenderContext` for operations the sequential fast path does
    /// not rasterize natively (images, patterns/shadings, non-Normal blends, soft masks,
    /// transparency groups, and general glyph runs). Kept open across consecutive fallback
    /// operations and flushed back to `canvas` only when the fast path or an outer clip
    /// transition needs the pixels.
    struct Fallback {
        ctx: RenderContext,
        clipped: Option<Rect>,
        /// Ordered stack of open layers (`true`) and clips (`false`) on `ctx`,
        /// maintained through `canvas::Tracked` so `flush_fallback` always closes
        /// them in exact LIFO order even after a `StopRender` unwind.
        open: Vec<bool>,
        groups: Vec<Group>,
        shape: usize,
        clip_bounds: Vec<Rect>,
        clip_is_layer: Vec<bool>,
        clip_layer_depth: usize,
    }

    struct Surface<'s, 'r> {
        r: &'s Renderer<'r>,
        canvas: Canvas,
        target: Rect,
        clip: Option<Rect>,
        clip_stack: Vec<ClipEntry>,
        clip_bytes: usize,
        clip_snapshots: u32,
        fallback: Option<Box<Fallback>>,
        fallback_flushes: u32,
        /// Guard units charged solely for this pass's own canvas copies.
        copy_units: u64,
        group_depth: usize,
        generator: StripGenerator,
        strips: StripStorage,
        stamps: Vec<Option<glyph::Stamp>>,
        /// Bytes of glyph bitmaps held strongly by the stamps, bounded by the stamp cap.
        stamp_bytes: usize,
        /// Characters of the runs read that leave no ink, for the reader to skip.
        blank: content::Installed,
        mask: Vec<u8>,
        pool: WorkerPool,
        bins: ScratchBins,
        scratch_path: Vec<PathEl>,
        /// Recycled chunk boundaries for parallel byte batches.
        chunks: Vec<std::ops::Range<usize>>,
        /// Stroke coverage still being drawn on the workers.
        coverage: Vec<std::sync::mpsc::Receiver<FillChunkBuf>>,
        /// Opaque fills not yet sent to a worker, and those in flight, in page order.
        fills: Fills,
        batch_fills: bool,
        painted: std::collections::VecDeque<std::sync::mpsc::Receiver<Painted>>,
        split: bool,
        valid: bool,
        short_pixels: Vec<(u32, u8)>,
    }

    fn solid(props: &DrawProps<'_>) -> Option<Color> {
        let Paint::Color(c) = &props.paint else {
            return None;
        };
        let color = c.to_rgba().to_rgba8();
        (color[3] == 255 && props.blend_mode == BlendMode::Normal && props.soft_mask.is_none()).then_some(color)
    }

    pub(super) fn over(dst: &mut Color, color: Color, a: u8) {
        let a = u16::from(a);
        for c in 0..3 {
            let t = u16::from(color[c]) * a + u16::from(dst[c]) * (255 - a) + 128;
            dst[c] = ((t + (t >> 8)) >> 8) as u8;
        }
    }

    /// Fills batched for a worker: their elements end to end, and each one's end, rule,
    /// transform and colour.
    #[derive(Default)]
    struct Fills {
        elements: Vec<PathEl>,
        items: Vec<(usize, Fill, Affine, Color)>,
    }

    #[derive(Clone, Copy)]
    struct FillPx {
        idx: u32,
        color: [u8; 4],
    }

    /// 16x16 subpixel coverage bitmask for one pixel (4 rows of 16 bits per `u64`).
    type SubMask = [u64; 4];

    /// A worker's fills drawn: pixels compacted from single-tile fills up to `px_end`,
    /// then either strips `from..to` (`is_mask == false`) or 16x16 subpixel union masks
    /// `from..to` (`is_mask == true`) painted with `color`.
    #[derive(Clone, Copy)]
    struct FillRange {
        px_end: u32,
        from: usize,
        to: usize,
        color: Color,
        is_mask: bool,
    }

    /// A worker's batch of fills drawn: each one's strips (a range of the storage's, with
    /// their sentinel) and colour.
    type Painted = (FillChunkBuf, Fills);

    /// Per-chunk output buffers, recycled together through one lock.
    #[derive(Default)]
    struct FillChunkBuf {
        strips: StripStorage,
        ranges: Vec<FillRange>,
        pixels: Vec<FillPx>,
        masks: Vec<(u32, SubMask)>,
    }

    /// One painted pixel of a short stroke, a 16x16 subpixel union mask, or the
    /// strips of a longer one, kept in emission order.
    #[derive(Clone, Copy)]
    enum ShortOp {
        Pixels(u32, u32),
        Masks(u32, u32),
        Strips(u32, u32),
    }

    #[derive(Default)]
    struct ShortChunkBuf {
        strips: StripStorage,
        pixels: Vec<(u32, u8)>,
        masks: Vec<(u32, SubMask)>,
        ops: Vec<ShortOp>,
    }

    /// Recycled per-chunk output buffers. Chunks are painted and returned while workers
    /// generate later ones, so only a few small buffers (one per chunk in flight) are ever
    /// alive; keeping the cap small bounds footprint if a large path passes through.
    #[derive(Clone)]
    struct ScratchBins {
        fill_chunks: Arc<std::sync::Mutex<Vec<FillChunkBuf>>>,
        short_chunks: Arc<std::sync::Mutex<Vec<ShortChunkBuf>>>,
        placements: Arc<std::sync::Mutex<Vec<Vec<(u8, u8, i32, i32)>>>>,
    }

    impl Default for ScratchBins {
        fn default() -> Self {
            Self {
                fill_chunks: Arc::new(std::sync::Mutex::new(Vec::new())),
                short_chunks: Arc::new(std::sync::Mutex::new(Vec::new())),
                placements: Arc::new(std::sync::Mutex::new(Vec::new())),
            }
        }
    }

    impl ScratchBins {
        const CHUNKS_CAP: usize = 64;
        const PLACEMENTS_CAP: usize = 64;
        const STRIPS_MAX_BYTES: usize = 512 * 1024;
        const FILL_PIXELS_MAX_CAP: usize = 64 * 1024;
        const FILL_MASKS_MAX_CAP: usize = 16 * 1024;
        const PLACEMENTS_MAX_CAP: usize = 64 * 1024;

        fn take_fill_chunk(&self) -> FillChunkBuf {
            let mut guard = self.fill_chunks.lock().unwrap_or_else(|p| p.into_inner());
            guard.pop().unwrap_or_default()
        }

        fn put_fill_chunk(&self, mut chunk: FillChunkBuf) {
            let strip_bytes = chunk.strips.strips.capacity()
                * std::mem::size_of::<vello_common::strip::Strip>()
                + chunk.strips.alphas.capacity();
            if strip_bytes > Self::STRIPS_MAX_BYTES {
                chunk.strips = StripStorage::default();
            } else {
                chunk.strips.clear();
            }
            chunk.ranges.clear();
            if chunk.pixels.capacity() > Self::FILL_PIXELS_MAX_CAP {
                chunk.pixels = Vec::new();
            } else {
                chunk.pixels.clear();
            }
            if chunk.masks.capacity() > Self::FILL_MASKS_MAX_CAP {
                chunk.masks = Vec::new();
            } else {
                chunk.masks.clear();
            }
            let mut guard = self.fill_chunks.lock().unwrap_or_else(|p| p.into_inner());
            if guard.len() < Self::CHUNKS_CAP {
                guard.push(chunk);
            }
        }

        fn take_short_chunk(&self) -> ShortChunkBuf {
            let mut guard = self.short_chunks.lock().unwrap_or_else(|p| p.into_inner());
            guard.pop().unwrap_or_default()
        }

        fn put_short_chunk(&self, mut chunk: ShortChunkBuf) {
            let strip_bytes = chunk.strips.strips.capacity()
                * std::mem::size_of::<vello_common::strip::Strip>()
                + chunk.strips.alphas.capacity();
            if strip_bytes > Self::STRIPS_MAX_BYTES {
                chunk.strips = StripStorage::default();
            } else {
                chunk.strips.clear();
            }
            if chunk.pixels.capacity() > Self::FILL_PIXELS_MAX_CAP {
                chunk.pixels = Vec::new();
            } else {
                chunk.pixels.clear();
            }
            if chunk.masks.capacity() > Self::FILL_MASKS_MAX_CAP {
                chunk.masks = Vec::new();
            } else {
                chunk.masks.clear();
            }
            if chunk.ops.capacity() > Self::FILL_PIXELS_MAX_CAP {
                chunk.ops = Vec::new();
            } else {
                chunk.ops.clear();
            }
            let mut guard = self.short_chunks.lock().unwrap_or_else(|p| p.into_inner());
            if guard.len() < Self::CHUNKS_CAP {
                guard.push(chunk);
            }
        }

        fn take_placements(&self) -> Vec<(u8, u8, i32, i32)> {
            let mut guard = self.placements.lock().unwrap_or_else(|p| p.into_inner());
            guard.pop().unwrap_or_default()
        }

        fn put_placements(&self, mut placements: Vec<(u8, u8, i32, i32)>) {
            if placements.capacity() > Self::PLACEMENTS_MAX_CAP {
                return;
            }
            placements.clear();
            let mut guard = self.placements.lock().unwrap_or_else(|p| p.into_inner());
            if guard.len() < Self::PLACEMENTS_CAP {
                guard.push(placements);
            }
        }

        /// Drop cached buffers larger than a small chunk needs, so one large path does
        /// not keep its peak footprint for the rest of the page.
        fn trim(&self) {
            const STRIPS_KEEP_BYTES: usize = 128 * 1024;
            const RANGES_KEEP_CAP: usize = 4096;
            const FILL_PIXELS_KEEP_CAP: usize = 8 * 1024;
            const FILL_MASKS_KEEP_CAP: usize = 2 * 1024;
            const PLACEMENTS_KEEP_CAP: usize = 16 * 1024;
            self.fill_chunks
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|chunk| {
                    chunk.strips.strips.capacity()
                        * std::mem::size_of::<vello_common::strip::Strip>()
                        + chunk.strips.alphas.capacity()
                        <= STRIPS_KEEP_BYTES
                        && chunk.ranges.capacity() <= RANGES_KEEP_CAP
                        && chunk.pixels.capacity() <= FILL_PIXELS_KEEP_CAP
                        && chunk.masks.capacity() <= FILL_MASKS_KEEP_CAP
                });
            self.short_chunks
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|chunk| {
                    chunk.strips.strips.capacity()
                        * std::mem::size_of::<vello_common::strip::Strip>()
                        + chunk.strips.alphas.capacity()
                        <= STRIPS_KEEP_BYTES
                        && chunk.pixels.capacity() <= FILL_PIXELS_KEEP_CAP
                        && chunk.masks.capacity() <= FILL_MASKS_KEEP_CAP
                        && chunk.ops.capacity() <= FILL_PIXELS_KEEP_CAP
                });
            self.placements
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .retain(|p| p.capacity() <= PLACEMENTS_KEEP_CAP);
        }
    }

    // A run of small opaque fills (a million buildings under a pixel each) costs the
    // drawing thread more to rasterise than to read. Lanes rasterise batches of them while
    // the content is read on; their coverage is painted in page order, before anything
    // else touches the pixels.
    const FILL_BATCH: usize = 1 << 13;

    fn is_blank_marked(
        blank_runs: &[(u32, [u64; 4], [u64; 4])],
        size_bits: u32,
        linear: [u64; 4],
        b: u8,
    ) -> bool {
        blank_runs.iter().any(|&(sb, lin, marks)| {
            sb == size_bits
                && lin == linear
                && (marks[usize::from(b >> 6)] & (1u64 << (b & 63))) != 0
        })
    }

    /// Maximum canvas size eligible for the sparse 16x16 subpixel union table
    /// (keeps the block directory at most 32 KiB: 4M / 256 * 2 bytes).
    const MAX_SUBPIXEL_UNION_PIXELS: usize = 4 * 1024 * 1024;
    const SUB_BLOCK_SHIFT: usize = 8;
    const SUB_BLOCK_LEN: usize = 1 << SUB_BLOCK_SHIFT;
    /// Hard cap on the sparse 16x16 subpixel union pool: 4096 * 256 * 32 B = 32 MiB.
    /// Reaching the cap flushes and reuses the pool, so a run spanning more than
    /// 4096 blocks splits its union at the flush boundary (deterministically).
    const MAX_SUB_BLOCKS: usize = 4096;
    /// Minimum radius (in device pixels) for the 16x16 subpixel union mask.
    /// Strictly above the 16x16 cell half-diagonal sqrt(2)/32 (~0.0442 px), so
    /// no disk can fall between samples and vanish; smaller marks keep exact
    /// analytic coverage.
    const MIN_SUBPIXEL_RADIUS: f64 = 0.0625;
    /// Minimum side/length (in device pixels) for a tiny axis-aligned rect or
    /// butt-capped segment in the 16x16 subpixel union mask (two 1/16 px cells).
    const MIN_SUBPIXEL_SIDE: f64 = 0.125;

    /// Eight fractional bits per channel for sequential compositing. Many tiny
    /// same-colour source-over draws converge to the source colour instead of
    /// stalling on 8-bit rounding.
    struct Canvas {
        w: usize,
        h: usize,
        data: Vec<[u16; 3]>,
        // Lazy sparse 16x16 subpixel coverage bitmask for consecutive same-color
        // opaque subpixel marks. Under ISO 32000-1 §8.1, overlapping opaque
        // marks of one color cover their geometric union rather than 1 - (1 - a)^n.
        sub_blocks: Vec<u16>,
        sub_pool: Vec<SubMask>,
        sub_active_blocks: Vec<u32>,
        sub_used_blocks: u16,
        sub_dirty: Vec<u32>,
        sub_color: Color,
    }

    impl Canvas {
        fn new(w: usize, h: usize, paper: Color) -> Self {
            let p = [
                u16::from(paper[0]) << 8,
                u16::from(paper[1]) << 8,
                u16::from(paper[2]) << 8,
            ];
            Self {
                w,
                h,
                data: vec![p; w * h],
                sub_blocks: Vec::new(),
                sub_pool: Vec::new(),
                sub_active_blocks: Vec::new(),
                sub_used_blocks: 0,
                sub_dirty: Vec::new(),
                sub_color: [0; 4],
            }
        }

        #[inline(always)]
        fn can_subpixel(&self) -> bool {
            self.data.len() <= MAX_SUBPIXEL_UNION_PIXELS
        }

        #[inline(always)]
        fn or_subpixel(&mut self, idx: usize, color: Color, mask: SubMask) {
            if mask == [0; 4] || idx >= self.data.len() {
                return;
            }
            if !self.sub_dirty.is_empty() && self.sub_color != color {
                self.flush_subpixel();
            }
            if self.sub_blocks.is_empty() {
                self.sub_blocks.resize(self.data.len().div_ceil(SUB_BLOCK_LEN), u16::MAX);
            }
            let bi = idx >> SUB_BLOCK_SHIFT;
            let mut slot_block = self.sub_blocks[bi];
            if slot_block == u16::MAX {
                if usize::from(self.sub_used_blocks) == MAX_SUB_BLOCKS {
                    self.flush_subpixel();
                }
                slot_block = self.sub_used_blocks;
                self.sub_used_blocks += 1;
                self.sub_blocks[bi] = slot_block;
                self.sub_active_blocks.push(bi as u32);
                let need = usize::from(self.sub_used_blocks) * SUB_BLOCK_LEN;
                if self.sub_pool.len() < need {
                    self.sub_pool.resize(need, [0; 4]);
                }
            }
            self.sub_color = color;
            let slot = &mut self.sub_pool[usize::from(slot_block) * SUB_BLOCK_LEN + (idx & (SUB_BLOCK_LEN - 1))];
            if *slot == [0; 4] {
                self.sub_dirty.push(idx as u32);
            }
            or_mask(slot, mask);
        }

        fn flush_subpixel(&mut self) {
            if self.sub_dirty.is_empty() {
                return;
            }
            let color = self.sub_color;
            for idx in self.sub_dirty.drain(..) {
                let idx = idx as usize;
                let slot_block = self.sub_blocks[idx >> SUB_BLOCK_SHIFT];
                let slot = &mut self.sub_pool[usize::from(slot_block) * SUB_BLOCK_LEN + (idx & (SUB_BLOCK_LEN - 1))];
                let m = std::mem::replace(slot, [0; 4]);
                let ones = m[0].count_ones() + m[1].count_ones() + m[2].count_ones() + m[3].count_ones();
                if ones != 0 {
                    let a = ((ones * 255 + 128) >> 8) as u8;
                    Self::blend_raw(&mut self.data[idx], color, a);
                }
            }
            for bi in self.sub_active_blocks.drain(..) {
                self.sub_blocks[bi as usize] = u16::MAX;
            }
            self.sub_used_blocks = 0;
        }

        #[inline(always)]
        fn blend_raw(dst: &mut [u16; 3], color: Color, a: u8) {
            if a == 255 {
                dst[0] = u16::from(color[0]) << 8;
                dst[1] = u16::from(color[1]) << 8;
                dst[2] = u16::from(color[2]) << 8;
                return;
            }
            let a32 = u32::from(a);
            let inv = 255 - a32;
            for c in 0..3 {
                let src = u32::from(color[c]) << 8;
                dst[c] = ((u32::from(dst[c]) * inv + src * a32 + 127) / 255) as u16;
            }
        }

        #[inline(always)]
        fn set_index(&mut self, idx: usize, color: Color) {
            if !self.sub_dirty.is_empty() {
                self.flush_subpixel();
            }
            self.data[idx] = [
                u16::from(color[0]) << 8,
                u16::from(color[1]) << 8,
                u16::from(color[2]) << 8,
            ];
        }

        #[inline(always)]
        fn blend_index(&mut self, idx: usize, color: Color, a: u8) {
            if a == 0 {
                return;
            }
            if !self.sub_dirty.is_empty() {
                self.flush_subpixel();
            }
            Self::blend_raw(&mut self.data[idx], color, a);
        }

        #[inline(always)]
        fn blend(&mut self, x: usize, y: usize, color: Color, a: u8) {
            if x < self.w && y < self.h {
                let idx = y * self.w + x;
                self.blend_index(idx, color, a);
            }
        }

        fn to_pixmap(&mut self) -> Pixmap {
            self.flush_subpixel();
            let mut pix = Pixmap::new(self.w as u16, self.h as u16);
            let out = pix.data_as_u8_slice_mut().as_chunks_mut::<4>().0;
            for (dst, src) in out.iter_mut().zip(&self.data) {
                dst[0] = ((u32::from(src[0]) + 128) >> 8) as u8;
                dst[1] = ((u32::from(src[1]) + 128) >> 8) as u8;
                dst[2] = ((u32::from(src[2]) + 128) >> 8) as u8;
                dst[3] = 255;
            }
            pix.set_may_have_transparency(false);
            pix
        }

        fn load_pixmap(&mut self, pix: &Pixmap, region: Option<Rect>) {
            self.flush_subpixel();
            let src = pix.data_as_u8_slice().as_chunks::<4>().0;
            let (x0, y0, x1, y1) = match region {
                Some(r) => (
                    (r.x0.floor().max(0.0) as usize).min(self.w),
                    (r.y0.floor().max(0.0) as usize).min(self.h),
                    (r.x1.ceil().max(0.0) as usize).min(self.w),
                    (r.y1.ceil().max(0.0) as usize).min(self.h),
                ),
                None => (0, 0, self.w, self.h),
            };
            for y in y0..y1 {
                let row = y * self.w;
                for x in x0..x1 {
                    let p = src[row + x];
                    self.data[row + x] = [
                        u16::from(p[0]) << 8,
                        u16::from(p[1]) << 8,
                        u16::from(p[2]) << 8,
                    ];
                }
            }
        }

        fn into_pixmap(mut self) -> Pixmap {
            self.to_pixmap()
        }
    }

    #[inline(always)]
    fn clip_integral(clip: Rect) -> bool {
        clip.x0.fract() == 0.0
            && clip.y0.fract() == 0.0
            && clip.x1.fract() == 0.0
            && clip.y1.fract() == 0.0
    }

    #[inline(always)]
    fn clip_pixel_weight(x: usize, y: usize, clip: Rect) -> f32 {
        let wx = (clip.x1.min((x + 1) as f64) - clip.x0.max(x as f64)).clamp(0.0, 1.0);
        let wy = (clip.y1.min((y + 1) as f64) - clip.y0.max(y as f64)).clamp(0.0, 1.0);
        (wx * wy) as f32
    }

    #[inline]
    fn paint_fill_pixels(canvas: &mut Canvas, fill_pixels: &[FillPx], clip: Rect) {
        if clip.x1 <= clip.x0 || clip.y1 <= clip.y0 {
            return;
        }
        let w = canvas.w;
        let integral = clip_integral(clip);
        let cx0 = clip.x0.floor().max(0.0) as usize;
        let cx1 = clip.x1.ceil().min(w as f64) as usize;
        let cy0 = clip.y0.floor().max(0.0) as usize;
        let cy1 = clip.y1.ceil().min(canvas.h as f64) as usize;
        if integral && cx0 == 0 && cy0 == 0 && cx1 == w && cy1 == canvas.h {
            let len = canvas.data.len();
            for &FillPx { idx, color } in fill_pixels {
                let idx = idx as usize;
                if idx < len {
                    canvas.blend_index(idx, color, color[3]);
                }
            }
            return;
        }
        for &FillPx { idx, color } in fill_pixels {
            let idx = idx as usize;
            if idx >= canvas.data.len() {
                continue;
            }
            let x = idx % w;
            let y = idx / w;
            if x < cx0 || x >= cx1 || y < cy0 || y >= cy1 {
                continue;
            }
            let a = color[3];
            if a == 0 {
                continue;
            }
            let a = if integral {
                a
            } else {
                let a = (f32::from(a) * clip_pixel_weight(x, y, clip) + 0.5) as u8;
                if a == 0 {
                    continue;
                }
                a
            };
            canvas.blend_index(idx, color, a);
        }
    }

    fn paint_strips_pixels(canvas: &mut Canvas, strips: &[vello_common::strip::Strip], alphas: &[u8], color: Color, clip: Rect) {
        let w = canvas.w;
        let h = canvas.h;
        if clip.x1 <= clip.x0 || clip.y1 <= clip.y0 {
            return;
        }
        let integral = clip_integral(clip);
        let cx0 = clip.x0.floor().max(0.0) as usize;
        let cx1 = clip.x1.ceil().min(w as f64) as usize;
        let cy0 = clip.y0.floor().max(0.0) as usize;
        let cy1 = clip.y1.ceil().min(h as f64) as usize;
        for pair in strips.windows(2) {
            let (s, next) = (pair[0], pair[1]);
            let (x, y) = (usize::from(s.x), usize::from(s.y));
            if x >= w || y >= h {
                continue;
            }
            let end = (x + usize::from(s.width_to(&next))).min(w);
            let rows = 4.min(h - y);
            let right = if next.fill_gap() && next.y == s.y {
                usize::from(next.x).min(w)
            } else {
                end
            };
            let r0 = cy0.max(y);
            let r1 = cy1.min(y + rows);
            if r0 >= r1 {
                continue;
            }
            let solid_end = right.min(end);
            let alpha_base = s.alpha_idx() as usize;
            if integral {
                let col_lo = cx0.max(x);
                let col_hi = cx1.min(solid_end);
                if col_lo < col_hi {
                    for col in col_lo..col_hi {
                        let ca = &alphas[alpha_base + (col - x) * 4..][..4];
                        for row in r0..r1 {
                            let a = ca[row - y];
                            if a != 0 {
                                canvas.blend_index(row * w + col, color, a);
                            }
                        }
                    }
                }
                if right > end {
                    let gap_lo = cx0.max(end);
                    let gap_hi = cx1.min(right);
                    if gap_lo < gap_hi {
                        for row in r0..r1 {
                            let start = row * w;
                            for col in gap_lo..gap_hi {
                                canvas.set_index(start + col, color);
                            }
                        }
                    }
                }
            } else {
                let alpha_lo = cx0.max(x);
                let alpha_hi = cx1.min(solid_end);
                if alpha_lo < alpha_hi {
                    for col in alpha_lo..alpha_hi {
                        let wx = (clip.x1.min((col + 1) as f64) - clip.x0.max(col as f64)).clamp(0.0, 1.0);
                        if wx <= 0.0 {
                            continue;
                        }
                        let ca = &alphas[alpha_base + (col - x) * 4..][..4];
                        for row in r0..r1 {
                            let a = ca[row - y];
                            if a == 0 {
                                continue;
                            }
                            let wy = (clip.y1.min((row + 1) as f64) - clip.y0.max(row as f64)).clamp(0.0, 1.0);
                            let a = (f32::from(a) * wx as f32 * wy as f32 + 0.5) as u8;
                            if a != 0 {
                                canvas.blend_index(row * w + col, color, a);
                            }
                        }
                    }
                }
                if right > end {
                    let gap_lo = cx0.max(end);
                    let gap_hi = cx1.min(right);
                    if gap_lo < gap_hi {
                        for row in r0..r1 {
                            let wy = (clip.y1.min((row + 1) as f64) - clip.y0.max(row as f64)).clamp(0.0, 1.0);
                            for col in gap_lo..gap_hi {
                                let wx = (clip.x1.min((col + 1) as f64) - clip.x0.max(col as f64)).clamp(0.0, 1.0);
                                let a = (255.0 * wx * wy + 0.5) as u8;
                                if a != 0 {
                                    canvas.blend_index(row * w + col, color, a);
                                }
                            }
                        }
                    }
                }
            }
        }
    }

    fn paint_strips_mask(mask: &mut [u8], w: usize, h: usize, strips: &[vello_common::strip::Strip], alphas: &[u8], clip: Rect) {
        if clip.x1 <= clip.x0 || clip.y1 <= clip.y0 {
            return;
        }
        let integral = clip_integral(clip);
        let cx0 = clip.x0.floor().max(0.0) as usize;
        let cx1 = clip.x1.ceil().min(w as f64) as usize;
        let cy0 = clip.y0.floor().max(0.0) as usize;
        let cy1 = clip.y1.ceil().min(h as f64) as usize;
        for pair in strips.windows(2) {
            let (s, next) = (pair[0], pair[1]);
            let (x, y) = (usize::from(s.x), usize::from(s.y));
            if x >= w || y >= h {
                continue;
            }
            let end = (x + usize::from(s.width_to(&next))).min(w);
            let rows = 4.min(h - y);
            let right = if next.fill_gap() && next.y == s.y {
                usize::from(next.x).min(w)
            } else {
                end
            };
            let r0 = cy0.max(y);
            let r1 = cy1.min(y + rows);
            if r0 >= r1 {
                continue;
            }
            let col_lo = cx0.max(x);
            let col_hi = cx1.min(right);
            if col_lo >= col_hi {
                continue;
            }
            let alpha_base = s.alpha_idx() as usize;
            for row in r0..r1 {
                let start = row * w;
                for col in col_lo..col_hi {
                    let a = if col >= end {
                        255
                    } else {
                        alphas[alpha_base + 4 * (col - x) + row - y]
                    };
                    let a = if integral {
                        a
                    } else {
                        (f32::from(a) * clip_pixel_weight(col, row, clip) + 0.5) as u8
                    };
                    if a != 0 {
                        let i = start + col;
                        mask[i] = mask[i].saturating_add(a);
                    }
                }
            }
        }
    }

    impl Surface<'_, '_> {
        /// Send the batched fills to the pool, painting any batches already drawn.
        fn effective_clip(&self) -> Rect {
            self.clip.unwrap_or(self.target)
        }

        /// Send the batched fills to the pool, painting any batches already drawn.
        fn submit_fills(&mut self) {
            // One batch a worker: a worker's generator is as large as its largest path.
            while self.painted.len() >= self.pool.len()
                && let Some(job) = self.painted.pop_front()
            {
                if let Ok(done) = job.recv() {
                    self.paint(done);
                }
            }
            let (w, h) = (self.canvas.w as u16, self.canvas.h as u16);
            let level = self.r.ctx.render_settings().level;
            let fills = std::mem::take(&mut self.fills);
            let bins = self.bins.clone();
            self.painted.push_back(self.pool.submit(move |scratch| {
                scratch.prepare(ScratchConfig { width: w, height: h, level });
                let mut chunk = bins.take_fill_chunk();
                let ScratchView { generator, strips, .. } = scratch.view();
                *strips = std::mem::take(&mut chunk.strips);
                strips.clear();
                strips.set_generation_mode(GenerationMode::Append);
                let mut ranges = std::mem::take(&mut chunk.ranges);
                ranges.clear();
                let mut start = 0;
                for &(end, rule, t, color) in &fills.items {
                    let from = strips.strips.len();
                    generator.generate_filled_path(fills.elements[start..end].iter().copied(), rule, t, None, strips, None);
                    ranges.push(FillRange {
                        px_end: 0,
                        from,
                        to: strips.strips.len(),
                        color,
                        is_mask: false,
                    });
                    start = end;
                }
                strips.set_generation_mode(GenerationMode::Replace);
                chunk.strips = std::mem::take(strips);
                chunk.ranges = ranges;
                (chunk, fills)
            }));
            while self.painted.len() > 1 {
                match self.painted[0].try_recv() {
                    Ok(done) => {
                        self.painted.pop_front();
                        self.paint(done);
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.painted.pop_front();
                    }
                }
            }
        }

        fn paint(&mut self, (chunk, mut fills): Painted) {
            let clip = self.effective_clip();
            for &r in &chunk.ranges {
                paint_strips_pixels(&mut self.canvas, &chunk.strips.strips[r.from..r.to], &chunk.strips.alphas, r.color, clip);
            }
            self.bins.put_fill_chunk(chunk);
            if self.fills.items.is_empty() {
                fills.elements.clear();
                fills.items.clear();
                self.fills = fills;
            }
        }

        /// Paint every batched fill: anything else drawing on the pixels comes after them.
        fn settle(&mut self) {
            if !self.fills.items.is_empty() {
                self.submit_fills();
            }
            while let Some(job) = self.painted.pop_front() {
                if let Ok(done) = job.recv() {
                    self.paint(done);
                }
            }
        }

        /// Add finished lane coverage to the stroke mask, or wait for all of it. Coverage is
        /// added saturating, which for coverages (never negative) is the same in any order.
        fn gather(&mut self, wait: bool) {
            let clip = self.effective_clip();
            while let Some(front) = self.coverage.first() {
                let done = if wait {
                    front.recv().ok()
                } else {
                    match front.try_recv() {
                        Ok(done) => Some(done),
                        Err(std::sync::mpsc::TryRecvError::Disconnected) => None,
                        Err(std::sync::mpsc::TryRecvError::Empty) => break,
                    }
                };
                self.coverage.remove(0);
                let Some(chunk) = done else { continue };
                if self.mask.is_empty() {
                    self.settle();
                    paint_strips_pixels(&mut self.canvas, &chunk.strips.strips, &chunk.strips.alphas, [0; 4], clip);
                } else {
                    let (w, h) = (self.canvas.w, self.canvas.h);
                    paint_strips_mask(&mut self.mask, w, h, &chunk.strips.strips, &chunk.strips.alphas, clip);
                }
                self.bins.put_fill_chunk(chunk);
            }
        }

        fn apply(&mut self, color: Color) {
            let clip = self.effective_clip();
            if self.mask.is_empty() {
                self.settle();
                paint_strips_pixels(&mut self.canvas, &self.strips.strips, &self.strips.alphas, color, clip);
            } else {
                let (w, h) = (self.canvas.w, self.canvas.h);
                paint_strips_mask(&mut self.mask, w, h, &self.strips.strips, &self.strips.alphas, clip);
            }
        }

        fn path(&mut self, path: &BezPath, props: &DrawProps<'_>, mode: &DrawMode) -> bool {
            let guard = &self.r.global.guard;
            // A single contour cannot be broken at an arbitrary point. The
            // band renderer handles large continuous paths and fill winding.
            if path.elements().len() as u64 > guard.max_calls {
                return false;
            }
            guard.stream(size_of_val(path.elements()) / 4 + 1);
            let t = props.transform;
            let Some(color) = solid(props) else {
                return false;
            };
            let clip = self.effective_clip();
            if clip.x1 <= clip.x0 || clip.y1 <= clip.y0 {
                return true;
            }
            self.strips.clear();
            match mode {
                DrawMode::Fill(rule) => {
                    let b = t.transform_rect_bbox(path.control_box());
                    if !b.overlaps(clip) {
                        return true;
                    }
                    if b.width() > 4. || b.height() > 4. {
                        guard.account(path.elements().len() as u64, 0);
                    }
                    guard.stream(clipped_area(b, self.target) as usize);
                    let coeffs = t.as_coeffs();
                    if self.canvas.can_subpixel()
                        && coeffs[1] == 0.0
                        && coeffs[2] == 0.0
                        && is_subpixel_rect(b)
                        && is_axis_rect_poly(path.elements())
                    {
                        self.settle();
                        let (w, h) = (self.canvas.w, self.canvas.h);
                        rect_subpixel_masks(b, clip, w, h, |idx, m| {
                            self.canvas.or_subpixel(idx as usize, color, m);
                        });
                        return true;
                    }
                    if self.batch_fills {
                        self.fills.elements.extend_from_slice(path.elements());
                        self.fills.items.push((self.fills.elements.len(), convert_fill_rule(*rule), t, color));
                        if self.fills.elements.len() >= FILL_BATCH {
                            self.submit_fills();
                        }
                        return true;
                    }
                    self.generator
                        .generate_filled_path(path.iter(), convert_fill_rule(*rule), t, None, &mut self.strips, None);
                }
                DrawMode::Stroke(s) => {
                    match stroke_geometry(path) {
                        StrokeGeometry::Empty => return true,
                        StrokeGeometry::Degenerate(points) => {
                            if s.line_cap != kurbo::Cap::Round {
                                return true;
                            }
                            if points.len() == 1 && self.mask.is_empty() {
                                let Some(r) = round_radius(t, s) else {
                                    return false;
                                };
                                if r >= MIN_SUBPIXEL_RADIUS && self.canvas.can_subpixel() {
                                    self.settle();
                                    let (w, h) = (self.canvas.w, self.canvas.h);
                                    dot_subpixel_masks(t * points[0], clip, r, w, h, |idx, m| {
                                        self.canvas.or_subpixel(idx as usize, color, m);
                                    });
                                } else if let Some(dot) = Dot::new(t * points[0], clip, r) {
                                    self.settle();
                                    dot.paint(&mut self.canvas, color);
                                }
                                return true;
                            }
                            return false;
                        }
                        StrokeGeometry::Mixed => return false,
                        StrokeGeometry::Regular => {}
                    }
                    if s.dash_array.is_empty()
                        && let [PathEl::MoveTo(a), PathEl::LineTo(b)] = path.elements()
                        && let Some(r) = analytic_stroke_radius(t, s)
                    {
                        let pa = t * *a;
                        let pb = t * *b;
                        let len = (pb.x - pa.x).hypot(pb.y - pa.y);
                        if len.is_finite() && len > 0.0 && len + 2.0 * r <= 1.0 + 1e-12 {
                            self.gather(true);
                            self.settle();
                            if r >= MIN_SUBPIXEL_RADIUS
                                && (s.line_cap != kurbo::Cap::Butt || len >= MIN_SUBPIXEL_SIDE)
                                && self.canvas.can_subpixel()
                            {
                                let dims = (self.canvas.w, self.canvas.h);
                                tiny_segment_masks(pa, pb, r, s.line_cap, clip, dims, |idx, m| {
                                    self.canvas.or_subpixel(idx as usize, color, m);
                                });
                            } else {
                                let mut px = std::mem::take(&mut self.short_pixels);
                                px.clear();
                                tiny_segment_pixels(pa, pb, r, s.line_cap, clip, self.canvas.w, self.canvas.h, &mut px);
                                for &(idx, alpha) in &px {
                                    if alpha != 0 {
                                        self.canvas.blend_index(idx as usize, color, alpha);
                                    }
                                }
                                self.short_pixels = px;
                            }
                            return true;
                        }
                    }
                    let stroke = self.r.stroke_spec(s, false).stroke(&t);
                    let extent = stroke.width * 0.5 * stroke.miter_limit.max(2.);
                    let bounds = t.transform_rect_bbox(path.control_box().inflate(extent, extent));
                    if !bounds.overlaps(clip) {
                        return true;
                    }
                    if !s.dash_array.is_empty() && (stroke.dash_pattern.is_empty() || super::path::many_dashes(path, &stroke)) {
                        return false;
                    }
                    if self.mask.is_empty() {
                        guard.account(super::path::stroke_units(path, s, bounds, self.target, size_of_val(path.elements()) / 4) + 1, 0);
                    }
                    if !generate_stroked_bevel(
                        &mut self.generator,
                        path.elements(),
                        &stroke,
                        t,
                        &mut self.strips,
                    ) {
                        self.generator.generate_stroked_path(
                            path.iter(),
                            &stroke,
                            t,
                            None,
                            &mut self.strips,
                            None,
                        );
                    }
                }
                _ => return false,
            }
            self.apply(color);
            true
        }
    }
    pub(super) enum StrokeGeometry {
        Empty,
        Degenerate(Vec<Point>),
        Mixed,
        Regular,
    }

    fn subpath_all_at_start(sub: &[PathEl]) -> bool {
        let Some(PathEl::MoveTo(start)) = sub.first().copied() else {
            return false;
        };
        let mut has_draw = false;
        for el in sub.iter().skip(1) {
            match *el {
                PathEl::MoveTo(_) => return false,
                PathEl::ClosePath => has_draw = true,
                PathEl::LineTo(p) => {
                    has_draw = true;
                    if p != start {
                        return false;
                    }
                }
                PathEl::QuadTo(c, p) => {
                    has_draw = true;
                    if c != start || p != start {
                        return false;
                    }
                }
                PathEl::CurveTo(c1, c2, p) => {
                    has_draw = true;
                    if c1 != start || c2 != start || p != start {
                        return false;
                    }
                }
            }
        }
        has_draw
    }

    pub(super) fn stroke_geometry(path: &BezPath) -> StrokeGeometry {
        let elements = path.elements();
        if elements.is_empty() {
            return StrokeGeometry::Empty;
        }
        let mut degenerate = Vec::new();
        let mut regular = false;
        let mut i = 0;
        while i < elements.len() {
            if !matches!(elements[i], PathEl::MoveTo(_)) {
                regular = true;
                i += 1;
                continue;
            }
            let mut end = i + 1;
            while end < elements.len() && !matches!(elements[end], PathEl::MoveTo(_)) {
                end += 1;
            }
            let sub = &elements[i..end];
            if subpath_all_at_start(sub) {
                if let Some(PathEl::MoveTo(p)) = sub.first() {
                    degenerate.push(*p);
                }
            } else if sub.len() > 1 {
                regular = true;
            }
            i = end;
        }
        match (regular, degenerate.is_empty()) {
            (true, true) => StrokeGeometry::Regular,
            (true, false) => StrokeGeometry::Mixed,
            (false, true) => StrokeGeometry::Empty,
            (false, false) => StrokeGeometry::Degenerate(degenerate),
        }
    }

    fn similarity_scale(t: Affine) -> Option<f64> {
        let [a, b, c, d, ..] = t.as_coeffs();
        if !(a.is_finite() && b.is_finite() && c.is_finite() && d.is_finite()) {
            return None;
        }
        let sx = a.hypot(b);
        let sy = c.hypot(d);
        if !(sx.is_finite() && sy.is_finite()) || sx == 0.0 || sy == 0.0 {
            return None;
        }
        let scale = sx.max(sy);
        if (sx - sy).abs() > 1e-9 * scale {
            return None;
        }
        let dot = a * c + b * d;
        if dot.abs() > 1e-9 * sx * sy {
            return None;
        }
        Some(sx)
    }

    pub(super) fn analytic_stroke_radius(t: Affine, s: &StrokeProps) -> Option<f64> {
        let scale = similarity_scale(t)?;
        let w = s.line_width;
        if !w.is_finite() {
            return None;
        }
        let r = if w > 0.0 { 0.5 * f64::from(w) * scale } else { 0.5 };
        (r.is_finite() && r > 0.0 && r <= 0.5).then_some(r)
    }

    fn round_radius(t: Affine, s: &StrokeProps) -> Option<f64> {
        analytic_stroke_radius(t, s)
    }

    const MAX_POLY: usize = 12;

    fn poly_area(poly: &[Point]) -> f64 {
        if poly.len() < 3 {
            return 0.0;
        }
        let mut sum = 0.0;
        let mut prev = poly[poly.len() - 1];
        for &cur in poly {
            sum += prev.x * cur.y - prev.y * cur.x;
            prev = cur;
        }
        0.5 * sum
    }

    fn clip_poly_halfplane(src: &[Point], nx: f64, ny: f64, c: f64, out: &mut [Point; MAX_POLY]) -> usize {
        if src.is_empty() {
            return 0;
        }
        let mut n = 0usize;
        let mut prev = src[src.len() - 1];
        let mut fp = nx * prev.x + ny * prev.y - c;
        for &cur in src {
            let fc = nx * cur.x + ny * cur.y - c;
            let in_prev = fp <= 0.0;
            let in_cur = fc <= 0.0;
            if in_prev != in_cur {
                let denom = fp - fc;
                let t = if denom != 0.0 { fp / denom } else { 0.0 };
                if n < MAX_POLY {
                    out[n] = Point::new(prev.x + (cur.x - prev.x) * t, prev.y + (cur.y - prev.y) * t);
                    n += 1;
                }
            }
            if in_cur && n < MAX_POLY {
                out[n] = cur;
                n += 1;
            }
            prev = cur;
            fp = fc;
        }
        n
    }

    fn clip_polygon_rect(poly: &[Point], clip: Rect) -> ([Point; MAX_POLY], usize) {
        let mut a = [Point::ZERO; MAX_POLY];
        let mut b = [Point::ZERO; MAX_POLY];
        let n0 = poly.len().min(MAX_POLY);
        a[..n0].copy_from_slice(&poly[..n0]);
        let mut n = n0;
        for (nx, ny, c) in [
            (1.0, 0.0, clip.x1),
            (-1.0, 0.0, -clip.x0),
            (0.0, 1.0, clip.y1),
            (0.0, -1.0, -clip.y0),
        ] {
            if n == 0 {
                break;
            }
            let m = clip_poly_halfplane(&a[..n], nx, ny, c, &mut b);
            n = m;
            if n > 0 {
                a[..n].copy_from_slice(&b[..n]);
            }
        }
        (a, n)
    }

    fn disk_triangle_area(a: Point, b: Point, r: f64) -> f64 {
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let dd = dx * dx + dy * dy;
        if dd == 0.0 {
            return 0.0;
        }
        let bq = 2.0 * (a.x * dx + a.y * dy);
        let cq = a.x * a.x + a.y * a.y - r * r;
        let disc = bq * bq - 4.0 * dd * cq;
        let mut ts = [0.0f64; 2];
        let mut nt = 0usize;
        if disc > 0.0 {
            let root = disc.sqrt();
            let inv = 1.0 / (2.0 * dd);
            let t1 = (-bq - root) * inv;
            let t2 = (-bq + root) * inv;
            if t1 > 0.0 && t1 < 1.0 {
                ts[nt] = t1;
                nt += 1;
            }
            if t2 > 0.0 && t2 < 1.0 && nt < 2 {
                ts[nt] = t2;
                nt += 1;
            }
            if nt == 2 && ts[0] > ts[1] {
                ts.swap(0, 1);
            }
        }
        let r2 = r * r;
        let mut area = 0.0;
        let mut t0 = 0.0;
        for i in 0..=nt {
            let t1 = if i < nt { ts[i] } else { 1.0 };
            let p0 = Point::new(a.x + dx * t0, a.y + dy * t0);
            let p1 = Point::new(a.x + dx * t1, a.y + dy * t1);
            let tm = 0.5 * (t0 + t1);
            let mx = a.x + dx * tm;
            let my = a.y + dy * tm;
            if mx * mx + my * my <= r2 {
                area += 0.5 * (p0.x * p1.y - p0.y * p1.x);
            } else {
                area += 0.5 * r2 * (p0.x * p1.y - p0.y * p1.x).atan2(p0.x * p1.x + p0.y * p1.y);
            }
            t0 = t1;
        }
        area
    }

    fn disk_polygon_area(poly: &[Point], center: Point, r: f64) -> f64 {
        if poly.len() < 3 {
            return 0.0;
        }
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        for &p in poly {
            min_x = min_x.min(p.x);
            min_y = min_y.min(p.y);
            max_x = max_x.max(p.x);
            max_y = max_y.max(p.y);
        }
        if max_x < center.x - r
            || min_x > center.x + r
            || max_y < center.y - r
            || min_y > center.y + r
        {
            return 0.0;
        }
        let r2 = r * r;
        let mut all_in = true;
        for &p in poly {
            let px = p.x - center.x;
            let py = p.y - center.y;
            if px * px + py * py > r2 {
                all_in = false;
                break;
            }
        }
        if all_in {
            return poly_area(poly).abs();
        }
        let mut sum = 0.0;
        let mut prev = poly[poly.len() - 1];
        for &cur in poly {
            let a = Point::new(prev.x - center.x, prev.y - center.y);
            let b = Point::new(cur.x - center.x, cur.y - center.y);
            sum += disk_triangle_area(a, b, r);
            prev = cur;
        }
        sum.abs()
    }

    fn capsule_pixel_area(a: Point, b: Point, r: f64, u: Point, n: Point, rect: Rect) -> f64 {
        let rx = n.x * r;
        let ry = n.y * r;
        let quad = [
            Point::new(a.x - rx, a.y - ry),
            Point::new(a.x + rx, a.y + ry),
            Point::new(b.x + rx, b.y + ry),
            Point::new(b.x - rx, b.y - ry),
        ];
        let mut area = 0.0;
        let (clipped, cn) = clip_polygon_rect(&quad, rect);
        if cn >= 3 {
            area += poly_area(&clipped[..cn]).abs();
        }
        let rect_poly = [
            Point::new(rect.x0, rect.y0),
            Point::new(rect.x1, rect.y0),
            Point::new(rect.x1, rect.y1),
            Point::new(rect.x0, rect.y1),
        ];
        let mut half = [Point::ZERO; MAX_POLY];
        let ca = u.x * a.x + u.y * a.y;
        let na = clip_poly_halfplane(&rect_poly, u.x, u.y, ca, &mut half);
        if na >= 3 {
            area += disk_polygon_area(&half[..na], a, r);
        }
        let cb = u.x * b.x + u.y * b.y;
        let nb = clip_poly_halfplane(&rect_poly, -u.x, -u.y, -cb, &mut half);
        if nb >= 3 {
            area += disk_polygon_area(&half[..nb], b, r);
        }
        area.max(0.0)
    }

    #[allow(clippy::too_many_arguments)]
    fn tiny_segment_pixels(
        a: Point,
        b: Point,
        r: f64,
        cap: kurbo::Cap,
        clip: Rect,
        w: usize,
        h: usize,
        out: &mut Vec<(u32, u8)>,
    ) {
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len = dx.hypot(dy);
        if !len.is_finite()
            || !a.x.is_finite()
            || !a.y.is_finite()
            || !b.x.is_finite()
            || !b.y.is_finite()
        {
            return;
        }
        let (ux, uy, nx, ny) = if len > 0.0 {
            let ux = dx / len;
            let uy = dy / len;
            (ux, uy, -uy, ux)
        } else {
            (1.0, 0.0, 0.0, 1.0)
        };
        let n = Point::new(nx, ny);
        let nu = Point::new(nx * r, ny * r);
        let quad = match cap {
            kurbo::Cap::Round => None,
            kurbo::Cap::Butt => Some([
                Point::new(a.x - nu.x, a.y - nu.y),
                Point::new(b.x - nu.x, b.y - nu.y),
                Point::new(b.x + nu.x, b.y + nu.y),
                Point::new(a.x + nu.x, a.y + nu.y),
            ]),
            kurbo::Cap::Square => {
                let uu = Point::new(ux * r, uy * r);
                let a0 = Point::new(a.x - uu.x, a.y - uu.y);
                let b0 = Point::new(b.x + uu.x, b.y + uu.y);
                Some([
                    Point::new(a0.x - nu.x, a0.y - nu.y),
                    Point::new(b0.x - nu.x, b0.y - nu.y),
                    Point::new(b0.x + nu.x, b0.y + nu.y),
                    Point::new(a0.x + nu.x, a0.y + nu.y),
                ])
            }
        };
        let bbox = if let Some(q) = &quad {
            Rect::new(
                q.iter().map(|p| p.x).fold(f64::INFINITY, f64::min),
                q.iter().map(|p| p.y).fold(f64::INFINITY, f64::min),
                q.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max),
                q.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max),
            )
        } else {
            Rect::new(
                a.x.min(b.x) - r,
                a.y.min(b.y) - r,
                a.x.max(b.x) + r,
                a.y.max(b.y) + r,
            )
        };
        if !(bbox.x0.is_finite() && bbox.y0.is_finite() && bbox.x1.is_finite() && bbox.y1.is_finite()) {
            return;
        }
        let ix0 = bbox.x0.floor() as i64;
        let ix1 = bbox.x1.ceil() as i64 - 1;
        let iy0 = bbox.y0.floor() as i64;
        let iy1 = bbox.y1.ceil() as i64 - 1;
        if ix1 < ix0 || iy1 < iy0 {
            return;
        }
        if ix0 == ix1 && iy0 == iy1 {
            if ix0 < 0 || iy0 < 0 || ix0 >= w as i64 || iy0 >= h as i64 {
                return;
            }
            let weight = clip_pixel_weight(ix0 as usize, iy0 as usize, clip);
            if weight <= 0.0 {
                return;
            }
            let area = match cap {
                kurbo::Cap::Round => std::f64::consts::PI * r * r + 2.0 * r * len,
                kurbo::Cap::Butt => 2.0 * r * len,
                kurbo::Cap::Square => 2.0 * r * (len + 2.0 * r),
            };
            let alpha = ((area.clamp(0.0, 1.0) * f64::from(weight) * 255.0) + 0.5) as u8;
            if alpha != 0 {
                out.push(((iy0 as usize * w + ix0 as usize) as u32, alpha));
            }
            return;
        }
        let u = Point::new(ux, uy);
        for iy in iy0..=iy1 {
            if iy < 0 || iy >= h as i64 {
                continue;
            }
            for ix in ix0..=ix1 {
                if ix < 0 || ix >= w as i64 {
                    continue;
                }
                let weight = clip_pixel_weight(ix as usize, iy as usize, clip);
                if weight <= 0.0 {
                    continue;
                }
                let rect = Rect::new(ix as f64, iy as f64, ix as f64 + 1.0, iy as f64 + 1.0);
                let area = match (cap, &quad) {
                    (kurbo::Cap::Round, _) => capsule_pixel_area(a, b, r, u, n, rect),
                    (_, Some(q)) => {
                        let (clipped, cn) = clip_polygon_rect(q, rect);
                        if cn >= 3 {
                            poly_area(&clipped[..cn]).abs()
                        } else {
                            0.0
                        }
                    }
                    _ => 0.0,
                };
                let alpha = ((area.clamp(0.0, 1.0) * f64::from(weight) * 255.0) + 0.5) as u8;
                if alpha != 0 {
                    out.push(((iy as usize * w + ix as usize) as u32, alpha));
                }
            }
        }
    }

    /// Coverage of a round dot of device radius r clipped to an axis-aligned
    /// rectangle, as a pixel origin and four alphas in pixel order.
    pub(super) fn dot_alpha(p: Point, clip: Rect, r: f64) -> Option<(i32, i32, [u8; 4])> {
        if !(r.is_finite() && r > 0.0 && r <= 0.5) {
            return None;
        }
        if !p.x.is_finite() || !p.y.is_finite() {
            return None;
        }
        if p.x + r <= clip.x0
            || p.x - r >= clip.x1
            || p.y + r <= clip.y0
            || p.y - r >= clip.y1
        {
            return None;
        }
        let (x, y) = ((p.x - 0.5).floor(), (p.y - 0.5).floor());
        let (dx, dy) = (x + 1. - p.x, y + 1. - p.y);
        let (a, b) = (dx.abs(), dy.abs());
        let r2 = r * r;
        let pi_r2 = std::f64::consts::PI * r2;
        let cap = |d: f64| -> f64 {
            if d >= r {
                return 0.0;
            }
            let q = (d / r).clamp(-1.0, 1.0);
            r2 * q.acos() - d * (r2 - d * d).max(0.0).sqrt()
        };
        let ca = cap(a);
        let cb = cap(b);
        let corner = if a * a + b * b >= r2 {
            0.0
        } else {
            0.5 * (ca + cb) + a * b - 0.25 * pi_r2
        };
        let flip = usize::from(dx < 0.) + 2 * usize::from(dy < 0.);
        let mut alpha = [0u8; 4];
        let inside = clip.contains_rect(Rect::new(x, y, x + 2., y + 2.));
        for (i, area) in [
            pi_r2 - ca - cb + corner,
            ca - corner,
            cb - corner,
            corner,
        ]
        .into_iter()
        .enumerate()
        {
            if area <= 0.0 {
                continue;
            }
            let j = i ^ flip;
            let coverage = if inside {
                area
            } else {
                let px = x + (j & 1) as f64;
                let py = y + (j >> 1) as f64;
                let w = ((px + 1.).min(clip.x1) - px.max(clip.x0)).clamp(0., 1.);
                let h = ((py + 1.).min(clip.y1) - py.max(clip.y0)).clamp(0., 1.);
                w * h * area
            };
            alpha[j] = (coverage.clamp(0.0, 1.0) * 255.0 + 0.5) as u8;
        }
        if alpha.iter().all(|&a| a == 0) {
            return None;
        }
        Some((x as i32, y as i32, alpha))
    }

    // The four coverages of a round cap, stored in pixel order so that
    // workers can integrate in parallel but composition stays in PDF order.
    struct Dot {
        x: i32,
        y: i32,
        alpha: [u8; 4],
    }
    impl Dot {
        fn new(p: Point, clip: Rect, r: f64) -> Option<Self> {
            let (x, y, alpha) = dot_alpha(p, clip, r)?;
            Some(Self { x, y, alpha })
        }
        #[inline]
        fn paint(self, canvas: &mut Canvas, color: Color) {
            for (j, a) in self.alpha.into_iter().enumerate() {
                if a == 0 {
                    continue;
                }
                let x = self.x + (j & 1) as i32;
                let y = self.y + (j >> 1) as i32;
                if x >= 0 && y >= 0 {
                    canvas.blend(x as usize, y as usize, color, a);
                }
            }
        }
    }

    #[inline(always)]
    fn or_mask(dst: &mut SubMask, src: SubMask) {
        dst[0] |= src[0];
        dst[1] |= src[1];
        dst[2] |= src[2];
        dst[3] |= src[3];
    }

    #[inline(always)]
    fn push_sub_mask(out: &mut Vec<(u32, SubMask)>, start: usize, idx: u32, mask: SubMask) {
        if mask == [0; 4] {
            return;
        }
        let len = out.len();
        if len > start && out[len - 1].0 == idx {
            or_mask(&mut out[len - 1].1, mask);
        } else if len - start >= 2
            && out[len - 2].0 == idx
            // Only fold past out[len - 1] when it shares the same block so it
            // cannot trigger a MAX_SUB_BLOCKS flush between the two writes and
            // diverge from the unmerged single-worker path.
            && (out[len - 1].0 >> SUB_BLOCK_SHIFT) == (idx >> SUB_BLOCK_SHIFT)
        {
            or_mask(&mut out[len - 2].1, mask);
        } else {
            out.push((idx, mask));
        }
    }

    #[inline(always)]
    fn is_subpixel_rect(b: Rect) -> bool {
        let bw = b.width();
        let bh = b.height();
        (MIN_SUBPIXEL_SIDE..=1.0).contains(&bw) && (MIN_SUBPIXEL_SIDE..=1.0).contains(&bh)
    }

    #[inline]
    fn is_axis_rect_points(points: [Point; 5]) -> bool {
        let mut previous_axis = None;
        for edge in points.windows(2) {
            let same_x = edge[0].x == edge[1].x;
            let same_y = edge[0].y == edge[1].y;
            if same_x == same_y || previous_axis == Some(same_x) {
                return false;
            }
            previous_axis = Some(same_x);
        }
        true
    }

    #[inline]
    fn is_axis_rect_poly(poly: &[PathEl]) -> bool {
        // Fill operators implicitly close an open subpath (ISO 32000-1 §8.5.3.3.1).
        let points = match poly {
            [
                PathEl::MoveTo(p0),
                PathEl::LineTo(p1),
                PathEl::LineTo(p2),
                PathEl::LineTo(p3),
            ]
            | [
                PathEl::MoveTo(p0),
                PathEl::LineTo(p1),
                PathEl::LineTo(p2),
                PathEl::LineTo(p3),
                PathEl::ClosePath,
            ] => [*p0, *p1, *p2, *p3, *p0],
            [
                PathEl::MoveTo(p0),
                PathEl::LineTo(p1),
                PathEl::LineTo(p2),
                PathEl::LineTo(p3),
                PathEl::LineTo(p4),
            ] if p0.x == p4.x && p0.y == p4.y => [*p0, *p1, *p2, *p3, *p4],
            _ => return false,
        };
        is_axis_rect_points(points)
    }

    #[inline]
    fn rect_subpixel_masks(
        rect: Rect,
        clip: Rect,
        w: usize,
        h: usize,
        mut emit: impl FnMut(u32, SubMask),
    ) {
        let x0 = rect.x0.max(clip.x0).max(0.0);
        let y0 = rect.y0.max(clip.y0).max(0.0);
        let x1 = rect.x1.min(clip.x1).min(w as f64);
        let y1 = rect.y1.min(clip.y1).min(h as f64);
        if !(x1 > x0 && y1 > y0) {
            return;
        }
        let px0 = x0.floor() as usize;
        let py0 = y0.floor() as usize;
        let px1 = (x1.ceil() as usize).min(w);
        let py1 = (y1.ceil() as usize).min(h);
        for py in py0..py1 {
            let fy = py as f64;
            let j0 = ((y0 - fy) * 16.0 - 0.5).ceil().clamp(0.0, 16.0) as u32;
            let j1 = ((y1 - fy) * 16.0 - 0.5).ceil().clamp(0.0, 16.0) as u32;
            if j1 <= j0 {
                continue;
            }
            for px in px0..px1 {
                let fx = px as f64;
                let i0 = ((x0 - fx) * 16.0 - 0.5).ceil().clamp(0.0, 16.0) as u32;
                let i1 = ((x1 - fx) * 16.0 - 0.5).ceil().clamp(0.0, 16.0) as u32;
                if i1 <= i0 {
                    continue;
                }
                let row_bits = ((1u64 << (i1 - i0)) - 1) << i0;
                let mut mask = [0u64; 4];
                for j in j0..j1 {
                    mask[(j >> 2) as usize] |= row_bits << ((j & 3) * 16);
                }
                emit((py * w + px) as u32, mask);
            }
        }
    }

    #[inline]
    fn dot_subpixel_masks(
        p: Point,
        clip: Rect,
        r: f64,
        w: usize,
        h: usize,
        mut emit: impl FnMut(u32, SubMask),
    ) {
        if !p.x.is_finite() || !p.y.is_finite() {
            return;
        }
        let x0 = (p.x - r).max(clip.x0).max(0.0);
        let y0 = (p.y - r).max(clip.y0).max(0.0);
        let x1 = (p.x + r).min(clip.x1).min(w as f64);
        let y1 = (p.y + r).min(clip.y1).min(h as f64);
        if !(x1 > x0 && y1 > y0) {
            return;
        }
        let r2 = r * r;
        let px0 = x0.floor() as usize;
        let py0 = y0.floor() as usize;
        let px1 = (x1.ceil() as usize).min(w);
        let py1 = (y1.ceil() as usize).min(h);
        for py in py0..py1 {
            let fy = py as f64;
            let j0 = ((y0 - fy) * 16.0 - 0.5).ceil().clamp(0.0, 16.0) as u32;
            let j1 = ((y1 - fy) * 16.0 + 0.5).floor().clamp(0.0, 16.0) as u32;
            if j1 <= j0 {
                continue;
            }
            for px in px0..px1 {
                let fx = px as f64;
                let i0 = ((x0 - fx) * 16.0 - 0.5).ceil().clamp(0.0, 16.0) as u32;
                let i1 = ((x1 - fx) * 16.0 + 0.5).floor().clamp(0.0, 16.0) as u32;
                if i1 <= i0 {
                    continue;
                }
                let mut mask = [0u64; 4];
                for j in j0..j1 {
                    let dy = fy + (f64::from(j) + 0.5) * 0.0625 - p.y;
                    let rem = r2 - dy * dy;
                    if rem < 0.0 {
                        continue;
                    }
                    let word = &mut mask[(j >> 2) as usize];
                    let row_shift = (j & 3) * 16;
                    for i in i0..i1 {
                        let dx = fx + (f64::from(i) + 0.5) * 0.0625 - p.x;
                        if dx * dx <= rem {
                            *word |= 1u64 << (row_shift + i);
                        }
                    }
                }
                if mask != [0; 4] {
                    emit((py * w + px) as u32, mask);
                }
            }
        }
    }

    #[inline]
    fn tiny_segment_masks(
        a: Point,
        b: Point,
        r: f64,
        cap: kurbo::Cap,
        clip: Rect,
        (w, h): (usize, usize),
        mut emit: impl FnMut(u32, SubMask),
    ) {
        if !a.x.is_finite() || !a.y.is_finite() || !b.x.is_finite() || !b.y.is_finite() {
            return;
        }
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len2 = dx * dx + dy * dy;
        if !len2.is_finite() {
            return;
        }
        if len2 == 0.0 {
            if cap == kurbo::Cap::Round {
                dot_subpixel_masks(a, clip, r, w, h, emit);
            }
            return;
        }
        let pad = if cap == kurbo::Cap::Square {
            r * std::f64::consts::SQRT_2
        } else {
            r
        };
        let x0 = (a.x.min(b.x) - pad).max(clip.x0).max(0.0);
        let y0 = (a.y.min(b.y) - pad).max(clip.y0).max(0.0);
        let x1 = (a.x.max(b.x) + pad).min(clip.x1).min(w as f64);
        let y1 = (a.y.max(b.y) + pad).min(clip.y1).min(h as f64);
        if !(x1 > x0 && y1 > y0) {
            return;
        }
        let px0 = x0.floor() as usize;
        let py0 = y0.floor() as usize;
        let px1 = (x1.ceil() as usize).min(w);
        let py1 = (y1.ceil() as usize).min(h);
        if cap == kurbo::Cap::Round {
            let r2 = r * r;
            let inv_len2 = 1.0 / len2;
            for py in py0..py1 {
                let fy = py as f64;
                let j0 = ((y0 - fy) * 16.0 - 0.5).ceil().clamp(0.0, 16.0) as u32;
                let j1 = ((y1 - fy) * 16.0 + 0.5).floor().clamp(0.0, 16.0) as u32;
                if j1 <= j0 {
                    continue;
                }
                for px in px0..px1 {
                    let fx = px as f64;
                    let i0 = ((x0 - fx) * 16.0 - 0.5).ceil().clamp(0.0, 16.0) as u32;
                    let i1 = ((x1 - fx) * 16.0 + 0.5).floor().clamp(0.0, 16.0) as u32;
                    if i1 <= i0 {
                        continue;
                    }
                    let mut mask = [0u64; 4];
                    for j in j0..j1 {
                        let sy = fy + (f64::from(j) + 0.5) * 0.0625 - a.y;
                        let word = &mut mask[(j >> 2) as usize];
                        let row_shift = (j & 3) * 16;
                        for i in i0..i1 {
                            let sx = fx + (f64::from(i) + 0.5) * 0.0625 - a.x;
                            let t = ((sx * dx + sy * dy) * inv_len2).clamp(0.0, 1.0);
                            let ex = sx - t * dx;
                            let ey = sy - t * dy;
                            if ex * ex + ey * ey <= r2 {
                                *word |= 1u64 << (row_shift + i);
                            }
                        }
                    }
                    if mask != [0; 4] {
                        emit((py * w + px) as u32, mask);
                    }
                }
            }
        } else {
            let len = len2.sqrt();
            let (ux, uy) = (dx / len, dy / len);
            let (lo, hi) = if cap == kurbo::Cap::Square {
                (-r, len + r)
            } else {
                (0.0, len)
            };
            for py in py0..py1 {
                let fy = py as f64;
                let j0 = ((y0 - fy) * 16.0 - 0.5).ceil().clamp(0.0, 16.0) as u32;
                let j1 = ((y1 - fy) * 16.0 + 0.5).floor().clamp(0.0, 16.0) as u32;
                if j1 <= j0 {
                    continue;
                }
                for px in px0..px1 {
                    let fx = px as f64;
                    let i0 = ((x0 - fx) * 16.0 - 0.5).ceil().clamp(0.0, 16.0) as u32;
                    let i1 = ((x1 - fx) * 16.0 + 0.5).floor().clamp(0.0, 16.0) as u32;
                    if i1 <= i0 {
                        continue;
                    }
                    let mut mask = [0u64; 4];
                    for j in j0..j1 {
                        let sy = fy + (f64::from(j) + 0.5) * 0.0625 - a.y;
                        let word = &mut mask[(j >> 2) as usize];
                        let row_shift = (j & 3) * 16;
                        for i in i0..i1 {
                            let sx = fx + (f64::from(i) + 0.5) * 0.0625 - a.x;
                            let along = sx * ux + sy * uy;
                            let across = -sx * uy + sy * ux;
                            // Half-open on both axes so grid-aligned edges are not double-counted.
                            if along >= lo && along < hi && across >= -r && across < r {
                                *word |= 1u64 << (row_shift + i);
                            }
                        }
                    }
                    if mask != [0; 4] {
                        emit((py * w + px) as u32, mask);
                    }
                }
            }
        }
    }

    #[derive(Clone, Copy)]
    struct ScratchConfig {
        width: u16,
        height: u16,
        level: vello_common::fearless_simd::Level,
    }

    /// Per-worker reusable buffers. The generator keeps its stroke/line/tile scratch
    /// across calls, so only one set exists per worker (never a second set in Surface).
    struct WorkerScratch {
        generator: Option<StripGenerator>,
        strips: StripStorage,
        path: Vec<PathEl>,
    }

    impl Default for WorkerScratch {
        fn default() -> Self {
            Self { generator: None, strips: StripStorage::default(), path: Vec::new() }
        }
    }

    impl WorkerScratch {
        fn prepare(&mut self, config: ScratchConfig) {
            let fits = self
                .generator
                .as_ref()
                .is_some_and(|g| g.width() == config.width && g.height() == config.height);
            if !fits {
                self.generator = Some(StripGenerator::new(config.width, config.height, config.level));
            }
        }

        fn view(&mut self) -> ScratchView<'_> {
            ScratchView {
                generator: self.generator.as_mut().expect("worker scratch is prepared"),
                strips: &mut self.strips,
                path: &mut self.path,
            }
        }
    }

    struct ScratchView<'a> {
        generator: &'a mut StripGenerator,
        strips: &'a mut StripStorage,
        path: &'a mut Vec<PathEl>,
    }

    type PanicPayload = Box<dyn std::any::Any + Send + 'static>;
    type Task = Box<dyn FnOnce(&mut WorkerScratch) + Send>;

    struct PoolState {
        tasks: std::collections::VecDeque<Task>,
        batch: Option<Arc<dyn Batch>>,
        batch_gen: u64,
        trim_gen: u64,
        shutdown: bool,
    }

    struct PoolShared {
        state: Mutex<PoolState>,
        work_cv: Condvar,
        done_cv: Condvar,
        in_flight: AtomicUsize,
    }

    trait Batch: Send + Sync {
        fn num_chunks(&self) -> usize;
        fn cancelled(&self) -> bool;
        fn cancel(&self);
        fn claim(&self) -> usize;
        fn execute(&self, idx: usize, scratch: &mut WorkerScratch);
    }

    struct BatchJob<F, R> {
        config: ScratchConfig,
        run: F,
        num_chunks: usize,
        slots: Mutex<Vec<Option<Result<R, PanicPayload>>>>,
        // Lock-free completion bits for the first 256 chunks (zero heap alloc).
        ready_bits: [AtomicU64; 4],
        want: AtomicUsize,
        completed: AtomicUsize,
        next: AtomicUsize,
        cancel: AtomicBool,
        panic: Mutex<Option<PanicPayload>>,
        ready_cv: Condvar,
    }

    impl<F, R> BatchJob<F, R>
    where
        F: Fn(usize, &mut ScratchView<'_>) -> R,
    {
        fn store(&self, idx: usize, res: Result<R, PanicPayload>) {
            let failed = res.is_err();
            let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
            slots[idx] = Some(res);
            if idx < 256 {
                self.ready_bits[idx >> 6].fetch_or(1u64 << (idx & 63), Ordering::Release);
            }
            self.completed.fetch_add(1, Ordering::Release);
            // Read the waiter's index under the same lock wait_take sets it under,
            // so a completion cannot miss its wakeup.
            let notify = self.want.load(Ordering::Relaxed) == idx;
            drop(slots);
            if failed {
                self.ready_cv.notify_all();
            } else if notify {
                self.ready_cv.notify_one();
            }
        }

        fn try_take(&self, idx: usize) -> Option<Result<R, PanicPayload>> {
            if idx < 256 {
                if (self.ready_bits[idx >> 6].load(Ordering::Acquire) & (1u64 << (idx & 63))) == 0 {
                    return None;
                }
            } else if self.completed.load(Ordering::Acquire) == 0 {
                return None;
            }
            self.slots.lock().unwrap_or_else(|p| p.into_inner())[idx].take()
        }

        fn wait_take(&self, idx: usize) -> Option<Result<R, PanicPayload>> {
            // Chunks finish in tens of microseconds; pause briefly before paying
            // a futex sleep/wake.
            if idx < 256 {
                let mask = 1u64 << (idx & 63);
                for _ in 0..64 {
                    if (self.ready_bits[idx >> 6].load(Ordering::Acquire) & mask) != 0
                        || self.cancel.load(Ordering::Acquire)
                    {
                        break;
                    }
                    std::hint::spin_loop();
                }
            }
            let mut slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
            if let Some(res) = slots[idx].take() {
                return Some(res);
            }
            if self.cancel.load(Ordering::Acquire) {
                return None;
            }
            self.want.store(idx, Ordering::Relaxed);
            loop {
                if let Some(res) = slots[idx].take() {
                    self.want.store(usize::MAX, Ordering::Relaxed);
                    return Some(res);
                }
                if self.cancel.load(Ordering::Acquire) {
                    self.want.store(usize::MAX, Ordering::Relaxed);
                    return None;
                }
                slots = self.ready_cv.wait(slots).unwrap_or_else(|p| p.into_inner());
            }
        }

        fn take_panic(&self) -> Option<PanicPayload> {
            self.panic.lock().unwrap_or_else(|p| p.into_inner()).take()
        }
    }

    impl<F, R> Batch for BatchJob<F, R>
    where
        F: Fn(usize, &mut ScratchView<'_>) -> R + Send + Sync,
        R: Send,
    {
        fn num_chunks(&self) -> usize {
            self.num_chunks
        }
        fn cancelled(&self) -> bool {
            self.cancel.load(Ordering::Relaxed)
        }
        fn cancel(&self) {
            self.cancel.store(true, Ordering::Relaxed);
        }
        fn claim(&self) -> usize {
            self.next.fetch_add(1, Ordering::Relaxed)
        }
        fn execute(&self, idx: usize, scratch: &mut WorkerScratch) {
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                scratch.prepare(self.config);
                (self.run)(idx, &mut scratch.view())
            }));
            match res {
                Ok(res) => self.store(idx, Ok(res)),
                Err(payload) => {
                    {
                        let mut panic = self.panic.lock().unwrap_or_else(|p| p.into_inner());
                        if panic.is_none() {
                            *panic = Some(payload);
                        }
                    }
                    let _slots = self.slots.lock().unwrap_or_else(|p| p.into_inner());
                    self.cancel.store(true, Ordering::Release);
                    self.ready_cv.notify_all();
                }
            }
        }
    }

    struct BatchLeave<'a> {
        shared: &'a PoolShared,
        batch: Option<Arc<dyn Batch>>,
    }

    impl Drop for BatchLeave<'_> {
        fn drop(&mut self) {
            // Release the batch (and any buffer Arc its closure holds) before signalling,
            // so the caller's block buffer is uniquely owned as soon as run_batch returns.
            drop(self.batch.take());
            if self.shared.in_flight.fetch_sub(1, Ordering::AcqRel) == 1 {
                let _state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
                self.shared.done_cv.notify_all();
            }
        }
    }

    struct ActiveBatch<'a> {
        shared: &'a PoolShared,
        batch: Arc<dyn Batch>,
    }

    impl Drop for ActiveBatch<'_> {
        fn drop(&mut self) {
            self.batch.cancel();
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            state.batch = None;
            // Workers leave the batch in microseconds once cancelled; spin first.
            for _ in 0..64 {
                if self.shared.in_flight.load(Ordering::Acquire) == 0 {
                    return;
                }
                std::hint::spin_loop();
            }
            while self.shared.in_flight.load(Ordering::Acquire) != 0 {
                state = self.shared.done_cv.wait(state).unwrap_or_else(|p| p.into_inner());
            }
        }
    }

    struct WorkerThreads {
        started: bool,
        handles: Vec<std::thread::JoinHandle<()>>,
    }

    /// One dynamic work-stealing pool per page, spawned lazily. It runs both one-shot
    /// tasks (fills, stroke chunks, dots) and lock-free parallel byte batches whose chunks
    /// the main thread also claims and commits in order as they finish.
    struct WorkerPool {
        shared: Arc<PoolShared>,
        threads: Mutex<WorkerThreads>,
        num_workers: usize,
    }

    impl WorkerPool {
        fn new(num_workers: usize) -> Self {
            Self {
                shared: Arc::new(PoolShared {
                    state: Mutex::new(PoolState {
                        tasks: std::collections::VecDeque::new(),
                        batch: None,
                        batch_gen: 0,
                        trim_gen: 0,
                        shutdown: false,
                    }),
                    work_cv: Condvar::new(),
                    done_cv: Condvar::new(),
                    in_flight: AtomicUsize::new(0),
                }),
                threads: Mutex::new(WorkerThreads { started: false, handles: Vec::new() }),
                num_workers: num_workers.max(1),
            }
        }

        fn len(&self) -> usize {
            self.num_workers
        }

        fn start(&self) -> bool {
            if !cfg!(feature = "threads") {
                return false;
            }
            let mut threads = self.threads.lock().unwrap_or_else(|p| p.into_inner());
            if !threads.started {
                threads.started = true;
                #[cfg(feature = "threads")]
                for _ in 0..self.num_workers {
                    let shared = Arc::clone(&self.shared);
                    if let Ok(handle) = std::thread::Builder::new().spawn(move || worker_loop(shared)) {
                        threads.handles.push(handle);
                    }
                }
            }
            !threads.handles.is_empty()
        }

        fn submit<T: Send + 'static>(
            &self,
            work: impl FnOnce(&mut WorkerScratch) -> T + Send + 'static,
        ) -> std::sync::mpsc::Receiver<T> {
            let (tx, rx) = std::sync::mpsc::channel();
            if !cfg!(feature = "threads") || !self.start() {
                let mut scratch = WorkerScratch::default();
                let res = work(&mut scratch);
                let _ = tx.send(res);
                return rx;
            }
            let task: Task = Box::new(move |scratch| {
                let _ = tx.send(work(scratch));
            });
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            state.tasks.push_back(task);
            self.shared.work_cv.notify_one();
            drop(state);
            rx
        }

        fn trim_scratch(&self) {
            if !cfg!(feature = "threads") {
                return;
            }
            let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
            state.trim_gen = state.trim_gen.wrapping_add(1);
            self.shared.work_cv.notify_all();
        }

        fn run_batch<R, F, C>(
            &self,
            config: ScratchConfig,
            num_chunks: usize,
            run_chunk: F,
            main: &mut ScratchView<'_>,
            mut commit_chunk: C,
        ) -> bool
        where
            F: Fn(usize, &mut ScratchView<'_>) -> R + Send + Sync + 'static,
            R: Send + 'static,
            C: FnMut(usize, R) -> bool,
        {
            if num_chunks <= 1 || !cfg!(feature = "threads") || !self.start() {
                for idx in 0..num_chunks {
                    let res = run_chunk(idx, main);
                    if !commit_chunk(idx, res) {
                        return false;
                    }
                }
                return true;
            }
            let mut slots: Vec<Option<Result<R, PanicPayload>>> = Vec::with_capacity(num_chunks);
            slots.resize_with(num_chunks, || None);
            let job = Arc::new(BatchJob {
                config,
                run: run_chunk,
                num_chunks,
                slots: Mutex::new(slots),
                ready_bits: std::array::from_fn(|_| AtomicU64::new(0)),
                want: AtomicUsize::new(usize::MAX),
                completed: AtomicUsize::new(0),
                next: AtomicUsize::new(0),
                cancel: AtomicBool::new(false),
                panic: Mutex::new(None),
                ready_cv: Condvar::new(),
            });
            let dyn_batch: Arc<dyn Batch> = job.clone();
            {
                let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
                state.batch = Some(dyn_batch.clone());
                state.batch_gen = state.batch_gen.wrapping_add(1);
                self.shared.work_cv.notify_all();
            }
            let _active = ActiveBatch { shared: &self.shared, batch: dyn_batch };
            let mut next_commit = 0usize;
            while next_commit < num_chunks {
                if let Some(res) = job.try_take(next_commit) {
                    match res {
                        Ok(res) => {
                            if !commit_chunk(next_commit, res) {
                                job.cancel.store(true, Ordering::Relaxed);
                                return false;
                            }
                        }
                        Err(payload) => std::panic::resume_unwind(payload),
                    }
                    next_commit += 1;
                    continue;
                }
                if job.cancel.load(Ordering::Relaxed) {
                    if let Some(payload) = job.take_panic() {
                        std::panic::resume_unwind(payload);
                    }
                    return false;
                }
                let idx = job.next.fetch_add(1, Ordering::Relaxed);
                if idx < num_chunks {
                    let res = (job.run)(idx, main);
                    if idx == next_commit {
                        if !commit_chunk(idx, res) {
                            job.cancel.store(true, Ordering::Relaxed);
                            return false;
                        }
                        next_commit += 1;
                    } else {
                        job.store(idx, Ok(res));
                    }
                    continue;
                }
                match job.wait_take(next_commit) {
                    Some(Ok(res)) => {
                        if !commit_chunk(next_commit, res) {
                            job.cancel.store(true, Ordering::Relaxed);
                            return false;
                        }
                    }
                    Some(Err(payload)) => std::panic::resume_unwind(payload),
                    None => {
                        if let Some(payload) = job.take_panic() {
                            std::panic::resume_unwind(payload);
                        }
                        return false;
                    }
                }
                next_commit += 1;
            }
            true
        }
    }

    impl Drop for WorkerPool {
        fn drop(&mut self) {
            {
                let mut state = self.shared.state.lock().unwrap_or_else(|p| p.into_inner());
                state.shutdown = true;
                self.shared.work_cv.notify_all();
            }
            #[cfg(feature = "threads")]
            {
                let mut threads = self.threads.lock().unwrap_or_else(|p| p.into_inner());
                for handle in threads.handles.drain(..) {
                    let _ = handle.join();
                }
            }
        }
    }

    fn worker_loop(shared: Arc<PoolShared>) {
        enum Next {
            Task(Task),
            Batch(Arc<dyn Batch>),
            Trim,
            Shutdown,
        }
        let mut scratch = WorkerScratch::default();
        let mut seen_batch = 0u64;
        let mut seen_trim = 0u64;
        loop {
            let next = {
                let mut state = shared.state.lock().unwrap_or_else(|p| p.into_inner());
                loop {
                    if state.trim_gen != seen_trim {
                        seen_trim = state.trim_gen;
                        break Next::Trim;
                    }
                    if state.shutdown {
                        break Next::Shutdown;
                    }
                    if state.batch_gen != seen_batch {
                        seen_batch = state.batch_gen;
                        if let Some(batch) = state.batch.clone() {
                            shared.in_flight.fetch_add(1, Ordering::AcqRel);
                            break Next::Batch(batch);
                        }
                    }
                    if let Some(task) = state.tasks.pop_front() {
                        break Next::Task(task);
                    }
                    state = shared.work_cv.wait(state).unwrap_or_else(|p| p.into_inner());
                }
            };
            match next {
                Next::Shutdown => return,
                Next::Trim => {
                    scratch = WorkerScratch::default();
                }
                Next::Task(task) => {
                    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| task(&mut scratch)));
                }
                Next::Batch(batch) => {
                    let leave = BatchLeave { shared: &shared, batch: Some(batch) };
                    if let Some(batch) = leave.batch.as_deref() {
                        while !batch.cancelled() {
                            let idx = batch.claim();
                            if idx >= batch.num_chunks() {
                                break;
                            }
                            batch.execute(idx, &mut scratch);
                        }
                    }
                    drop(leave);
                }
            }
        }
    }

    struct ShortSegmentResult {
        consumed: usize,
        chunk_len: usize,
        count: usize,
        last_start: Point,
        last_end: Point,
        stream_samples: u64,
        account_units: u64,
        buf: ShortChunkBuf,
    }

    struct ShortJob {
        bytes: Arc<Vec<u8>>,
        t: Affine,
        stroke: kurbo::Stroke,
        cap: kurbo::Cap,
        analytic_r: Option<f64>,
        clip: Rect,
        w: usize,
        h: usize,
        budget: u64,
        samples_carry: u64,
        cancel: Option<crate::render::CancelToken>,
        bins: ScratchBins,
    }

    impl ShortJob {
        fn run(self, scratch: &mut ScratchView<'_>) -> ShortSegmentResult {
            let ShortJob {
                bytes,
                t,
                stroke,
                cap,
                analytic_r,
                clip,
                w,
                h,
                budget,
                samples_carry,
                cancel,
                bins,
            } = self;
            let generator = &mut *scratch.generator;
            let strips = &mut *scratch.strips;
            let mut chunk = bins.take_short_chunk();
            *strips = std::mem::take(&mut chunk.strips);
            strips.clear();
            strips.set_generation_mode(GenerationMode::Append);
            let mut pixels = std::mem::take(&mut chunk.pixels);
            pixels.clear();
            let mut masks = std::mem::take(&mut chunk.masks);
            masks.clear();
            let mut ops = std::mem::take(&mut chunk.ops);
            ops.clear();
            let use_subpixel = w.saturating_mul(h) <= MAX_SUBPIXEL_UNION_PIXELS;
            let mut stream_samples = 0u64;
            let mut account_units = 0u64;
            let clip_empty = clip.x1 <= clip.x0 || clip.y1 <= clip.y0;
            let extent = stroke.width
                * 0.5
                * if stroke.join == kurbo::Join::Miter {
                    stroke.miter_limit.max(2.)
                } else {
                    2.
                };
            let mut iter = TypedIter::new(bytes.as_slice());
            let (count, last) = iter.stroke_segments(|x0, y0, x1, y1| {
                if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                    return false;
                }
                let a = Point::new(x0, y0);
                let b = Point::new(x1, y1);
                let pa = t * a;
                let pb = t * b;
                let tiny = analytic_r.and_then(|r| {
                    let len = (pb.x - pa.x).hypot(pb.y - pa.y);
                    (len.is_finite() && len + 2.0 * r <= 1.0 + 1e-12).then_some(r)
                });
                let bbox = if clip_empty {
                    Rect::ZERO
                } else if let Some(r) = tiny {
                    Rect::new(
                        pa.x.min(pb.x) - r,
                        pa.y.min(pb.y) - r,
                        pa.x.max(pb.x) + r,
                        pa.y.max(pb.y) + r,
                    )
                } else {
                    Rect::new(
                        pa.x.min(pb.x) - extent,
                        pa.y.min(pb.y) - extent,
                        pa.x.max(pb.x) + extent,
                        pa.y.max(pb.y) + extent,
                    )
                };
                let clipped = if clip_empty || !bbox.overlaps(clip) {
                    0
                } else {
                    clipped_area(bbox, Rect::new(0., 0., w as f64, h as f64)) as u64
                };
                let samples = (2 * size_of::<PathEl>() / 4 + 1) as u64 + clipped;
                let units = if !clip_empty && (bbox.width() > 4. || bbox.height() > 4.) {
                    2
                } else {
                    0
                };
                if account_units
                    .saturating_add(units)
                    .saturating_add((samples_carry + stream_samples + samples) / 256)
                    > budget
                    || strips.alphas.len() >= 16 * 1024 * 1024
                {
                    return false;
                }
                stream_samples += samples;
                account_units += units;
                if clip_empty {
                    return true;
                }
                if let Some(r) = tiny {
                    if use_subpixel
                        && r >= MIN_SUBPIXEL_RADIUS
                        && (cap != kurbo::Cap::Butt
                            || (pb.x - pa.x).hypot(pb.y - pa.y) >= MIN_SUBPIXEL_SIDE)
                    {
                        let from = masks.len();
                        let merge_start = match ops.last() {
                            Some(ShortOp::Masks(op_from, _)) => *op_from as usize,
                            _ => from,
                        };
                        tiny_segment_masks(pa, pb, r, cap, clip, (w, h), |idx, m| {
                            push_sub_mask(&mut masks, merge_start, idx, m);
                        });
                        let to = masks.len();
                        if to > from {
                            if let Some(ShortOp::Masks(_, end)) = ops.last_mut() {
                                *end = to as u32;
                            } else {
                                ops.push(ShortOp::Masks(from as u32, to as u32));
                            }
                        }
                    } else {
                        let from = pixels.len();
                        tiny_segment_pixels(pa, pb, r, cap, clip, w, h, &mut pixels);
                        let to = pixels.len();
                        if to > from {
                            ops.push(ShortOp::Pixels(from as u32, to as u32));
                        }
                    }
                } else {
                    let from = strips.strips.len();
                    generator.generate_stroked_path(
                        [PathEl::MoveTo(a), PathEl::LineTo(b)],
                        &stroke,
                        t,
                        None,
                        strips,
                        None,
                    );
                    let to = strips.strips.len();
                    if to > from {
                        ops.push(ShortOp::Strips(from as u32, to as u32));
                    }
                }
                true
            });
            let consumed = iter.offset();
            strips.set_generation_mode(GenerationMode::Replace);
            chunk.strips = std::mem::take(strips);
            chunk.pixels = pixels;
            chunk.masks = masks;
            chunk.ops = ops;
            let (last_start, last_end) = last
                .map(|(s, e)| (Point::new(s.0, s.1), Point::new(e.0, e.1)))
                .unwrap_or((Point::ZERO, Point::ZERO));
            ShortSegmentResult {
                consumed,
                chunk_len: bytes.len(),
                count,
                last_start,
                last_end,
                stream_samples,
                account_units,
                buf: chunk,
            }
        }
    }

    fn paint_short_ops(canvas: &mut Canvas, buf: &ShortChunkBuf, color: Color, clip: Rect) {
        for &op in &buf.ops {
            match op {
                ShortOp::Pixels(from, to) => {
                    for &(idx, a) in &buf.pixels[from as usize..to as usize] {
                        if a != 0 {
                            canvas.blend_index(idx as usize, color, a);
                        }
                    }
                }
                ShortOp::Masks(from, to) => {
                    for &(idx, m) in &buf.masks[from as usize..to as usize] {
                        canvas.or_subpixel(idx as usize, color, m);
                    }
                }
                ShortOp::Strips(from, to) => {
                    paint_strips_pixels(
                        canvas,
                        &buf.strips.strips[from as usize..to as usize],
                        &buf.strips.alphas,
                        color,
                        clip,
                    );
                }
            }
        }
    }

    fn blit_glyph(
        canvas: &mut Canvas,
        r: &Renderer<'_>,
        g: &super::glyph_cache::CachedGlyph,
        x: i32,
        y: i32,
        color: Color,
    ) {
        r.global.guard.stream(g.bytes() / 4);
        let rect = g.rect(x, y);
        let image = g.pixmap();
        let iw = usize::from(image.width());
        let ih = usize::from(image.height());
        if iw == 0 || ih == 0 {
            return;
        }
        let data = image.data_as_u8_slice();
        let x0 = rect.x0 as i64;
        let y0 = rect.y0 as i64;
        for row in 0..ih {
            let py = y0 + row as i64;
            if py < 0 || py >= canvas.h as i64 {
                continue;
            }
            let line = &data[row * iw * 4..(row + 1) * iw * 4];
            for col in 0..iw {
                let px = x0 + col as i64;
                if px < 0 || px >= canvas.w as i64 {
                    continue;
                }
                let a = line[col * 4 + 3];
                if a != 0 {
                    canvas.blend(px as usize, py as usize, color, a);
                }
            }
        }
    }

    fn dots(
        ops: &mut TypedIter<'_>,
        canvas: &mut Canvas,
        pool: &WorkerPool,
        workers: usize,
        t: Affine,
        clip: Rect,
        color: Color,
        radius: Option<f64>,
    ) -> usize {
        if let Some(r) = radius
            && r >= MIN_SUBPIXEL_RADIUS
            && canvas.can_subpixel()
        {
            let (w, h) = (canvas.w, canvas.h);
            if workers < 2 || !cfg!(feature = "threads") {
                return ops.points(|x, y| {
                    dot_subpixel_masks(t * Point::new(x, y), clip, r, w, h, |idx, m| {
                        canvas.or_subpixel(idx as usize, color, m);
                    });
                });
            }
            let mut jobs = Vec::with_capacity(workers);
            for part in ops.point_parts(workers) {
                let bytes = part.to_vec();
                jobs.push(pool.submit(move |_| {
                    let mut stamps = Vec::new();
                    let mut iter = TypedIter::new(&bytes);
                    let n = iter.points(|x, y| {
                        dot_subpixel_masks(t * Point::new(x, y), clip, r, w, h, |idx, m| {
                            push_sub_mask(&mut stamps, 0, idx, m);
                        });
                    });
                    (iter.offset(), bytes.len(), n, stamps)
                }));
            }
            let mut count = 0;
            let mut contiguous = true;
            for job in jobs {
                let (used, len, n, stamps) = job.recv().unwrap();
                if !contiguous {
                    continue;
                }
                count += n;
                for (idx, m) in stamps {
                    canvas.or_subpixel(idx as usize, color, m);
                }
                ops.advance(used);
                contiguous = used + 1 == len;
            }
            return count;
        }
        let project = move |x, y| radius.and_then(|r| Dot::new(t * Point::new(x, y), clip, r));
        if workers < 2 || !cfg!(feature = "threads") {
            return ops.points(|x, y| {
                if let Some(dot) = project(x, y) {
                    dot.paint(canvas, color);
                }
            });
        }
        let mut jobs = Vec::with_capacity(workers);
        for part in ops.point_parts(workers) {
            let bytes = part.to_vec();
            jobs.push(pool.submit(move |_| {
                let mut stamps = Vec::new();
                let mut iter = TypedIter::new(&bytes);
                let n = iter.points(|x, y| {
                    if let Some(dot) = project(x, y) {
                        stamps.push(dot);
                    }
                });
                (iter.offset(), bytes.len(), n, stamps)
            }));
        }
        let mut count = 0;
        let mut contiguous = true;
        for job in jobs {
            // Drain even a rejected suffix before the next block can reuse
            // those workers. Only the validated prefix can affect pixels.
            let (used, len, n, stamps) = job.recv().unwrap();
            if !contiguous {
                continue;
            }
            count += n;
            for stamp in stamps {
                stamp.paint(canvas, color);
            }
            ops.advance(used);
            contiguous = used + 1 == len;
        }
        count
    }
    const PDF_SPACE: [bool; 256] = {
        let mut table = [false; 256];
        table[0] = true;
        table[9] = true;
        table[10] = true;
        table[12] = true;
        table[13] = true;
        table[32] = true;
        table
    };

    #[inline(always)]
    fn is_pdf_space(b: u8) -> bool {
        b == b' ' || b == b'\n' || (b < b' ' && PDF_SPACE[b as usize])
    }

    /// User-space tolerance whose device-space deviation stays at most 1e-9 px.
    #[inline(always)]
    fn device_tolerance(t: Affine) -> f64 {
        let [sx, sb, sc, sy, _, _] = t.as_coeffs();
        let x_scale = (sx * sx + sb * sb).sqrt();
        let y_scale = (sc * sc + sy * sy).sqrt();
        1e-9 / x_scale.max(y_scale).max(1.0)
    }

    #[inline(always)]
    fn near_coord(a: f64, b: f64, tol: f64) -> bool {
        a == b || (a - b).abs() <= tol
    }

    #[inline(always)]
    fn is_straight_cubic(p0: Point, p1: Point, p2: Point, p3: Point, tol: f64) -> bool {
        if (p1 == p0 && p2 == p3) || (p1 == p3 && p2 == p0) {
            return p0 != p3;
        }
        let dx = p3.x - p0.x;
        let dy = p3.y - p0.y;
        let len2 = dx * dx + dy * dy;
        if len2 == 0.0 {
            return false;
        }
        let d1x = p1.x - p0.x;
        let d1y = p1.y - p0.y;
        let d2x = p2.x - p0.x;
        let d2y = p2.y - p0.y;
        let c1 = d1x * dy - d1y * dx;
        let c2 = d2x * dy - d2y * dx;
        // Tolerance is 1e-9 device pixels, scaled by the CTM into user space, so
        // it absorbs 1-ULP decimal rounding and collapses geometrically straight
        // cubics (including endpoint-coincident and collinear 1/3-2/3 control
        // points) to a line without drifting under large CTM scaling.
        let tol2 = (tol * tol) * len2;
        if c1 * c1 > tol2 || c2 * c2 > tol2 {
            return false;
        }
        let dot1 = d1x * dx + d1y * dy;
        let dot2 = d2x * dx + d2y * dy;
        dot1 >= -tol * len2
            && dot1 <= (1.0 + tol) * len2
            && dot2 >= -tol * len2
            && dot2 <= (1.0 + tol) * len2
    }

    #[inline(always)]
    fn is_axis_collinear(prev: Point, mid: Point, next: Point, tol: f64) -> bool {
        (near_coord(prev.y, mid.y, tol)
            && near_coord(mid.y, next.y, tol)
            && (mid.x - prev.x) * (next.x - mid.x) > 0.0)
            || (near_coord(prev.x, mid.x, tol)
                && near_coord(mid.x, next.x, tol)
                && (mid.y - prev.y) * (next.y - mid.y) > 0.0)
    }

    #[inline(always)]
    fn is_axis_aligned_rect(p0: Point, p1: Point, p2: Point, p3: Point, tol: f64) -> bool {
        let pts = [p0, p1, p2, p3];
        let mut previous_axis = None;
        for i in 0..4 {
            let a = pts[i];
            let b = pts[(i + 1) & 3];
            let same_x = near_coord(a.x, b.x, tol);
            let same_y = near_coord(a.y, b.y, tol);
            if same_x == same_y || previous_axis == Some(same_x) {
                return false;
            }
            previous_axis = Some(same_x);
        }
        true
    }

    #[inline(always)]
    fn skip_space_at(bytes: &[u8], pos: &mut usize) -> Option<u8> {
        let len = bytes.len();
        let mut i = *pos;
        while i < len {
            let b = bytes[i];
            if b > b' ' || !PDF_SPACE[usize::from(b)] {
                *pos = i;
                return Some(b);
            }
            i += 1;
        }
        *pos = i;
        None
    }

    #[inline(always)]
    fn skip_trivia_at(bytes: &[u8], pos: &mut usize) -> Option<u8> {
        let len = bytes.len();
        let mut i = *pos;
        while i < len {
            let b = bytes[i];
            if b > b' ' || !PDF_SPACE[usize::from(b)] {
                if b != b'%' {
                    *pos = i;
                    return Some(b);
                }
                break;
            }
            i += 1;
        }
        if i < len && bytes[i] == b'%' {
            loop {
                i += 1;
                while i < len && bytes[i] != b'\n' && bytes[i] != b'\r' {
                    i += 1;
                }
                while i < len && PDF_SPACE[usize::from(bytes[i])] {
                    i += 1;
                }
                if i >= len || bytes[i] != b'%' {
                    break;
                }
            }
        }
        *pos = i;
        if i < len { Some(bytes[i]) } else { None }
    }

    const INV_POWERS_OF_10: [f64; 19] = [
        1.0, 1e-1, 1e-2, 1e-3, 1e-4, 1e-5, 1e-6, 1e-7, 1e-8, 1e-9, 1e-10, 1e-11, 1e-12, 1e-13,
        1e-14, 1e-15, 1e-16, 1e-17, 1e-18,
    ];

    /// Accumulate ASCII digits four at a time; the byte masks reject any byte outside
    /// `'0'..='9'` without carries between lanes.
    #[inline(always)]
    fn parse_decimal_digits(bytes: &[u8], i: &mut usize, mut mantissa: u64) -> u64 {
        let len = bytes.len();
        // Single 4-digit SWAR step handles the common 4-7 digit PDF coordinate
        // without paying a second failing 4-byte probe on the trailing 0-3 digits.
        let mut p = *i;
        if p + 4 <= len {
            let v = u32::from_le_bytes([bytes[p], bytes[p + 1], bytes[p + 2], bytes[p + 3]]);
            if ((v.wrapping_add(0x4646_4646) | v.wrapping_sub(0x3030_3030)) & 0x8080_8080) == 0 {
                let d = v - 0x3030_3030;
                let pairs = d.wrapping_mul(10).wrapping_add(d >> 8) & 0x00ff_00ff;
                let value = (pairs & 0xff) * 100 + (pairs >> 16);
                mantissa = mantissa.wrapping_mul(10_000).wrapping_add(u64::from(value));
                p += 4;
            }
        }
        while p < len {
            let d = bytes[p].wrapping_sub(b'0');
            if d >= 10 {
                break;
            }
            mantissa = mantissa.wrapping_mul(10).wrapping_add(u64::from(d));
            p += 1;
        }
        *i = p;
        mantissa
    }

    #[inline(always)]
    fn parse_number_at(bytes: &[u8], pos: &mut usize) -> Option<f64> {
        let len = bytes.len();
        let mut i = *pos;
        if i >= len {
            return None;
        }
        let mut b = bytes[i];
        let mut neg = false;
        if b.wrapping_sub(b'0') >= 10 {
            if b <= b' ' && PDF_SPACE[usize::from(b)] {
                loop {
                    i += 1;
                    if i >= len {
                        return None;
                    }
                    b = bytes[i];
                    if b > b' ' || !PDF_SPACE[usize::from(b)] {
                        break;
                    }
                }
            }
            if b == b'-' {
                neg = true;
                i += 1;
            } else if b == b'+' {
                i += 1;
            }
        }
        let start = i;
        let mut mantissa = parse_decimal_digits(bytes, &mut i, 0);
        let whole = i - start;
        let mut places = 0usize;
        let mut decimal = false;
        if i < len && bytes[i] == b'.' {
            decimal = true;
            i += 1;
            let dot = i;
            mantissa = parse_decimal_digits(bytes, &mut i, mantissa);
            places = i - dot;
        }
        let digits = whole + places;
        if digits == 0 || digits > 18 || i >= len {
            return None;
        }
        let term = bytes[i];
        if term != b' ' && term != b'\n' && !PDF_SPACE[usize::from(term)] {
            return None;
        }
        *pos = i + 1;
        let v = mantissa as f64 * INV_POWERS_OF_10[places];
        Some(if neg && (decimal || mantissa != 0) { -v } else { v })
    }

    #[inline(always)]
    fn parse_point_at(bytes: &[u8], pos: &mut usize) -> Option<Point> {
        let x = parse_number_at(bytes, pos)?;
        let y = parse_number_at(bytes, pos)?;
        Some(Point::new(x, y))
    }

    #[inline(always)]
    fn f32_to_u8(val: f32) -> u8 {
        (val.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
    }

    fn rgb_to_rgba8(c: [f32; 3]) -> Color {
        [f32_to_u8(c[0]), f32_to_u8(c[1]), f32_to_u8(c[2]), 255]
    }

    fn gray_to_rgba8(v: f32) -> Color {
        let g = f32_to_u8(v);
        [g, g, g, 255]
    }

    /// Pixels a bounding box covers in `target`, expanded to whole pixels; skips the clip
    /// and max/min work when it lies inside the target.
    #[inline(always)]
    fn clipped_area(b: Rect, target: Rect) -> f64 {
        if b.x0 >= 0. && b.y0 >= 0. && b.x1 <= target.x1 && b.y1 <= target.y1 && b.x0 < b.x1 && b.y0 < b.y1 {
            (b.x1.ceil() - b.x0.floor()) * (b.y1.ceil() - b.y0.floor())
        } else {
            b.intersect(target).expand().area()
        }
    }

    /// Split a block into fixed ~target-byte chunks at safe operator boundaries, so workers
    /// steal small pieces (no E-core straggler per block) and keep small scratch buffers.
    /// Reuses the caller's vector so steady-state blocks allocate nothing.
    fn split_range_into(
        range: std::ops::Range<usize>,
        target_chunk: usize,
        out: &mut Vec<std::ops::Range<usize>>,
        scan: impl Fn(usize, usize, usize) -> Option<usize>,
    ) {
        out.clear();
        let min_chunk = (target_chunk / 2).max(8 * 1024);
        let (start, end) = (range.start, range.end);
        if end.saturating_sub(start) < 2 * min_chunk {
            out.push(start..end);
            return;
        }
        out.reserve(end.saturating_sub(start).div_ceil(target_chunk));
        let mut head = start;
        while end - head >= 2 * min_chunk {
            let pos = (head + target_chunk).min(end - min_chunk).max(head + min_chunk);
            if pos >= end {
                break;
            }
            let limit = (pos + 8192).min(end);
            let Some(split) = scan(pos, limit, end) else {
                break;
            };
            if split <= head || split >= end || split - head < min_chunk || end - split < min_chunk {
                break;
            }
            out.push(head..split);
            head = split;
        }
        if head < end {
            out.push(head..end);
        }
    }

    fn rect_from_poly(poly: &[PathEl], fast_bbox: Rect) -> Option<Rect> {
        let points = match poly {
            [
                PathEl::MoveTo(first),
                PathEl::LineTo(second),
                PathEl::LineTo(third),
                PathEl::LineTo(fourth),
                PathEl::ClosePath,
            ] => [*first, *second, *third, *fourth, *first],
            [
                PathEl::MoveTo(first),
                PathEl::LineTo(second),
                PathEl::LineTo(third),
                PathEl::LineTo(fourth),
                PathEl::LineTo(last),
            ] if first.x == last.x && first.y == last.y => {
                [*first, *second, *third, *fourth, *last]
            }
            _ => return None,
        };
        let mut previous_axis = None;
        for edge in points.windows(2) {
            let same_x = edge[0].x == edge[1].x;
            let same_y = edge[0].y == edge[1].y;
            if same_x == same_y || previous_axis == Some(same_x) {
                return None;
            }
            previous_axis = Some(same_x);
        }
        Some(fast_bbox)
    }

    struct StrokeChunkResult {
        consumed: usize,
        chunk_len: usize,
        els: usize,
        cost: u64,
        invalid: bool,
        sub_start: Point,
        last_pt: Point,
        buf: FillChunkBuf,
    }

    struct BlankTextResult {
        consumed: usize,
        chunk_len: usize,
        last_size: f32,
        last_matrix: [f64; 6],
    }

    #[derive(Clone, Copy)]
    struct GlyphSnap {
        fit: Affine,
        width: f32,
        linear: [f64; 4],
        bounds: Rect,
        phases: [u8; 4],
    }

    struct VisibleTextResult {
        consumed: usize,
        chunk_len: usize,
        glyph_count: usize,
        placements: Vec<(u8, u8, i32, i32)>,
        last_size: f32,
        last_line_matrix: Affine,
        last_text_matrix: Affine,
    }

    #[inline(always)]
    fn push_horiz(
        line_buf: &mut Vec<vello_common::flatten::Line>,
        a: vello_common::flatten::Point,
        b: vello_common::flatten::Point,
    ) {
        let (lo, hi) = if a.x <= b.x { (a.x, b.x) } else { (b.x, a.x) };
        // Only skip a horizontal edge when it crosses neither an interior 4px tile column
        // nor another tile row. Rotated edges are not horizontal in device space and must
        // still be emitted.
        if a.y != b.y || lo < 0.0 || ((hi as u32) >> 2) > ((lo as u32) >> 2) + 1 {
            line_buf.push(vello_common::flatten::Line::new(a, b));
        }
    }

    /// Closed axis-aligned rectangle corners in user space, collapsing collinear midpoints.
    fn bevel_rect_corners(sub: &[PathEl], tol: f64) -> Option<[Point; 4]> {
        let corners = match sub {
            [PathEl::MoveTo(p0), PathEl::LineTo(p1), PathEl::LineTo(p2), PathEl::LineTo(p3), PathEl::ClosePath] => {
                [*p0, *p1, *p2, *p3]
            }
            [PathEl::MoveTo(p0), PathEl::LineTo(p1), PathEl::LineTo(p2), PathEl::LineTo(p3), PathEl::LineTo(p4), PathEl::ClosePath]
                if p4 == p0 =>
            {
                [*p0, *p1, *p2, *p3]
            }
            _ => {
                let mut pts = [Point::ZERO; 16];
                let mut n = 0usize;
                let mut closed = false;
                for &el in sub {
                    if closed {
                        return None;
                    }
                    match el {
                        PathEl::MoveTo(p) if n == 0 => {
                            pts[0] = p;
                            n = 1;
                        }
                        PathEl::LineTo(p) if n > 0 && n < pts.len() => {
                            pts[n] = p;
                            n += 1;
                        }
                        PathEl::ClosePath if n > 0 => {
                            closed = true;
                        }
                        _ => return None,
                    }
                }
                if !closed || n < 3 {
                    return None;
                }
                if n > 1 && pts[n - 1] == pts[0] {
                    n -= 1;
                }
                while n > 4 {
                    let mut changed = false;
                    let mut i = 0usize;
                    while i < n && n > 4 {
                        let prev = pts[(i + n - 1) % n];
                        let mid = pts[i];
                        let next = pts[(i + 1) % n];
                        if mid == prev || mid == next || is_axis_collinear(prev, mid, next, tol) {
                            pts.copy_within(i + 1..n, i);
                            n -= 1;
                            changed = true;
                        } else {
                            i += 1;
                        }
                    }
                    if !changed {
                        break;
                    }
                }
                if n != 4 {
                    return None;
                }
                [pts[0], pts[1], pts[2], pts[3]]
            }
        };
        if !is_axis_aligned_rect(corners[0], corners[1], corners[2], corners[3], tol) {
            return None;
        }
        Some(corners)
    }

    fn bevel_rect_lines(
        els: &[PathEl],
        width: f64,
        t: Affine,
        line_buf: &mut Vec<vello_common::flatten::Line>,
    ) -> bool {
        if !t.is_finite() || !(width.is_finite() && width > 0.0) {
            return false;
        }
        let half = 0.5 * width;
        let tol = device_tolerance(t);
        let [sx, sb, sc, sy, tx, ty] = t.as_coeffs();
        let xf = |x: f64, y: f64| {
            let px = x * sx + y * sc + tx;
            let py = x * sb + y * sy + ty;
            vello_common::flatten::Point::new(px as f32, py as f32)
        };
        line_buf.clear();
        let mut i = 0usize;
        while i < els.len() {
            if !matches!(els[i], PathEl::MoveTo(_)) {
                line_buf.clear();
                return false;
            }
            let mut end = i + 1;
            while end < els.len() && !matches!(els[end], PathEl::MoveTo(_)) {
                end += 1;
            }
            let Some([p0, p1, p2, p3]) = bevel_rect_corners(&els[i..end], tol) else {
                line_buf.clear();
                return false;
            };
            let x0 = p0.x.min(p1.x).min(p2.x).min(p3.x);
            let x1 = p0.x.max(p1.x).max(p2.x).max(p3.x);
            let y0 = p0.y.min(p1.y).min(p2.y).min(p3.y);
            let y1 = p0.y.max(p1.y).max(p2.y).max(p3.y);
            let dx = x1 - x0;
            let dy = y1 - y0;
            if !(dx > 0.0 && dy > 0.0) || 2.0 * half >= dx || 2.0 * half >= dy {
                line_buf.clear();
                return false;
            }
            // Bevel join: the outer contour cuts each corner, while the hole is the inset
            // rectangle.
            let t0 = xf(x0, y0 - half);
            let t1 = xf(x1, y0 - half);
            let t2 = xf(x1 + half, y0);
            let t3 = xf(x1 + half, y1);
            let t4 = xf(x1, y1 + half);
            let t5 = xf(x0, y1 + half);
            let t6 = xf(x0 - half, y1);
            let t7 = xf(x0 - half, y0);
            push_horiz(line_buf, t0, t1);
            line_buf.push(vello_common::flatten::Line::new(t1, t2));
            line_buf.push(vello_common::flatten::Line::new(t2, t3));
            line_buf.push(vello_common::flatten::Line::new(t3, t4));
            push_horiz(line_buf, t4, t5);
            line_buf.push(vello_common::flatten::Line::new(t5, t6));
            line_buf.push(vello_common::flatten::Line::new(t6, t7));
            line_buf.push(vello_common::flatten::Line::new(t7, t0));
            let a0 = xf(x0 + half, y0 + half);
            let a1 = xf(x0 + half, y1 - half);
            let a2 = xf(x1 - half, y1 - half);
            let a3 = xf(x1 - half, y0 + half);
            line_buf.push(vello_common::flatten::Line::new(a0, a1));
            push_horiz(line_buf, a1, a2);
            line_buf.push(vello_common::flatten::Line::new(a2, a3));
            push_horiz(line_buf, a3, a0);
            i = end;
        }
        if line_buf.is_empty() {
            return false;
        }
        true
    }

    fn append_single_tile_strip(strips: &mut StripStorage, single: Option<(u16, u16, [u8; 16])>) {
        if let Some((tx, ty, tile_alphas)) = single {
            let alpha_start = strips.alphas.len() as u32;
            strips.alphas.extend_from_slice(&tile_alphas);
            let y = ty * vello_common::tile::Tile::HEIGHT;
            strips.strips.push(vello_common::strip::Strip::new(
                tx * vello_common::tile::Tile::WIDTH,
                y,
                alpha_start,
                false,
            ));
            strips.strips.push(vello_common::strip::Strip::sentinel(
                y,
                strips.alphas.len() as u32,
            ));
        }
    }

    const THIN_COV_SLOTS: usize = 8192;
    const THIN_COV_MASK: usize = THIN_COV_SLOTS - 1;

    /// Small L1-resident open-addressing pixel-coverage accumulator reused per
    /// worker thread, avoiding per-chunk allocation and sorting.
    struct ThinCovTable {
        keys: Box<[u32; THIN_COV_SLOTS]>,
        vals: Box<[f32; THIN_COV_SLOTS]>,
        touched: Vec<u16>,
        overflow: Vec<(u32, f32)>,
    }

    impl Default for ThinCovTable {
        fn default() -> Self {
            Self {
                keys: vec![u32::MAX; THIN_COV_SLOTS].into_boxed_slice().try_into().unwrap(),
                vals: vec![0.0; THIN_COV_SLOTS].into_boxed_slice().try_into().unwrap(),
                touched: Vec::with_capacity(1024),
                overflow: Vec::new(),
            }
        }
    }

    impl ThinCovTable {
        #[inline(always)]
        fn add(&mut self, idx: u32, a: f32) {
            if a <= 0.0 {
                return;
            }
            if self.touched.len() < THIN_COV_SLOTS / 2 {
                let mut slot = (idx.wrapping_mul(0x9e37_79b1) >> 19) as usize & THIN_COV_MASK;
                loop {
                    let k = self.keys[slot];
                    if k == idx {
                        self.vals[slot] += a;
                        return;
                    }
                    if k == u32::MAX {
                        self.keys[slot] = idx;
                        self.vals[slot] = a;
                        self.touched.push(slot as u16);
                        return;
                    }
                    slot = (slot + 1) & THIN_COV_MASK;
                }
            }
            self.overflow.push((idx, a));
        }

        fn reset(&mut self) {
            for &s in &self.touched {
                self.keys[usize::from(s)] = u32::MAX;
            }
            self.touched.clear();
            self.overflow.clear();
        }

        fn drain_into(&mut self, out: &mut Vec<FillPx>) {
            if self.overflow.is_empty() {
                for &s in &self.touched {
                    let si = usize::from(s);
                    let idx = self.keys[si];
                    let sum = self.vals[si];
                    self.keys[si] = u32::MAX;
                    let au = (sum.min(1.0) * 255.0 + 0.5) as u8;
                    if au != 0 {
                        out.push(FillPx { idx, color: [0, 0, 0, au] });
                    }
                }
                self.touched.clear();
                return;
            }
            for &s in &self.touched {
                let si = usize::from(s);
                self.overflow.push((self.keys[si], self.vals[si]));
                self.keys[si] = u32::MAX;
            }
            self.touched.clear();
            self.overflow.sort_unstable_by_key(|&(idx, _)| idx);
            let mut cur_idx = self.overflow[0].0;
            let mut sum = self.overflow[0].1;
            for &(idx, a) in &self.overflow[1..] {
                if idx == cur_idx {
                    sum += a;
                } else {
                    let au = (sum.min(1.0) * 255.0 + 0.5) as u8;
                    if au != 0 {
                        out.push(FillPx { idx: cur_idx, color: [0, 0, 0, au] });
                    }
                    cur_idx = idx;
                    sum = a;
                }
            }
            let au = (sum.min(1.0) * 255.0 + 0.5) as u8;
            if au != 0 {
                out.push(FillPx { idx: cur_idx, color: [0, 0, 0, au] });
            }
            self.overflow.clear();
        }
    }

    /// Accumulate one directed edge `(x0, y0) -> (x1, y1)` inside `[0, 2] x [0, 2]`
    /// into exact per-pixel signed area (Green's theorem) for a 2x2 pixel block.
    #[inline(always)]
    fn accum_edge_2x2(a: &mut [[f32; 2]; 2], x0: f32, y0: f32, x1: f32, y1: f32) {
        #[inline(always)]
        fn row_seg(row: &mut [f32; 2], xa: f32, ya: f32, xb: f32, yb: f32) {
            let dy = yb - ya;
            if dy == 0.0 {
                return;
            }
            if xa <= 1.0 && xb <= 1.0 {
                row[0] += dy * (1.0 - 0.5 * (xa + xb));
                row[1] += dy;
            } else if xa >= 1.0 && xb >= 1.0 {
                row[1] += dy * (2.0 - 0.5 * (xa + xb));
            } else {
                let t = (1.0 - xa) / (xb - xa);
                let dy0 = t * dy;
                let dy1 = dy - dy0;
                if xa < 1.0 {
                    row[0] += dy0 * (0.5 * (1.0 - xa));
                    row[1] += dy0 + dy1 * (1.5 - 0.5 * xb);
                } else {
                    row[1] += dy0 * (1.5 - 0.5 * xa) + dy1;
                    row[0] += dy1 * (0.5 * (1.0 - xb));
                }
            }
        }
        if y0 <= 1.0 && y1 <= 1.0 {
            row_seg(&mut a[0], x0, y0, x1, y1);
        } else if y0 >= 1.0 && y1 >= 1.0 {
            row_seg(&mut a[1], x0, y0, x1, y1);
        } else {
            let t = (1.0 - y0) / (y1 - y0);
            let xm = x0 + t * (x1 - x0);
            if y0 < 1.0 {
                row_seg(&mut a[0], x0, y0, xm, 1.0);
                row_seg(&mut a[1], xm, 1.0, x1, y1);
            } else {
                row_seg(&mut a[1], x0, y0, xm, 1.0);
                row_seg(&mut a[0], xm, 1.0, x1, y1);
            }
        }
    }

    /// Exact analytic coverage for bevel-stroked axis-aligned user-space rectangles.
    /// Rings whose full outer bevel contour fits inside a 1x1 or 2x2 pixel block are
    /// integrated directly (exact closed-form area for 1x1, exact 12-edge Green's
    /// theorem for 2x2, preserving the +-w/2 spread across pixel boundaries) into
    /// `out_px`; larger or edge-straddling rings emit their 12 edges into `generator`
    /// and rasterize into `strips`.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn generate_stroked_bevel_hybrid(
        generator: &mut StripGenerator,
        els: &[PathEl],
        stroke: &kurbo::Stroke,
        t: Affine,
        w: usize,
        h: usize,
        strips: &mut StripStorage,
        out_px: &mut Vec<FillPx>,
    ) -> bool {
        if stroke.join != kurbo::Join::Bevel
            || !stroke.dash_pattern.is_empty()
            || !(stroke.width.is_finite() && stroke.width > 0.0)
            || !t.is_finite()
            || w == 0
            || h == 0
        {
            return false;
        }
        let [sx, sb, sc, sy, tx, ty] = t.as_coeffs();
        let det = (sx * sy - sb * sc).abs();
        if !det.is_finite() {
            return false;
        }
        let width = stroke.width;
        let half = 0.5 * width;
        let hxx = (half * sx) as f32;
        let hxy = (half * sb) as f32;
        let hyx = (half * sc) as f32;
        let hyy = (half * sy) as f32;
        let pad_x = hxx.abs().max(hyx.abs());
        let pad_y = hxy.abs().max(hyy.abs());
        let tol = device_tolerance(t);
        let xf = |x: f64, y: f64| {
            vello_common::flatten::Point::new(
                (x * sx + y * sc + tx) as f32,
                (x * sb + y * sy + ty) as f32,
            )
        };
        thread_local! {
            static TABLE: std::cell::RefCell<ThinCovTable> = std::cell::RefCell::new(ThinCovTable::default());
        }
        let has_lines = TABLE.with(|cell| {
            let mut acc = cell.borrow_mut();
            let line_buf = generator.line_buf_mut();
            line_buf.clear();
            let mut i = 0usize;
            while i < els.len() {
                if !matches!(els[i], PathEl::MoveTo(_)) {
                    acc.reset();
                    line_buf.clear();
                    return None;
                }
                let mut end = i + 1;
                while end < els.len() && !matches!(els[end], PathEl::MoveTo(_)) {
                    end += 1;
                }
                let Some([p0, p1, p2, p3]) = bevel_rect_corners(&els[i..end], tol) else {
                    acc.reset();
                    line_buf.clear();
                    return None;
                };
                let x0 = p0.x.min(p1.x).min(p2.x).min(p3.x);
                let x1 = p0.x.max(p1.x).max(p2.x).max(p3.x);
                let y0 = p0.y.min(p1.y).min(p2.y).min(p3.y);
                let y1 = p0.y.max(p1.y).max(p2.y).max(p3.y);
                let dx = x1 - x0;
                let dy = y1 - y0;
                if !(dx > 0.0 && dy > 0.0) || 2.0 * half >= dx || 2.0 * half >= dy {
                    acc.reset();
                    line_buf.clear();
                    return None;
                }
                let q0x = (x0 * sx + y0 * sc + tx) as f32;
                let q0y = (x0 * sb + y0 * sy + ty) as f32;
                let uxx = (dx * sx) as f32;
                let uxy = (dx * sb) as f32;
                let uyx = (dy * sc) as f32;
                let uyy = (dy * sy) as f32;
                let q1x = q0x + uxx;
                let q1y = q0y + uxy;
                let q2x = q1x + uyx;
                let q2y = q1y + uyy;
                let q3x = q0x + uyx;
                let q3y = q0y + uyy;
                let min_x = q0x.min(q1x).min(q2x).min(q3x) - pad_x;
                let max_x = q0x.max(q1x).max(q2x).max(q3x) + pad_x;
                let min_y = q0y.min(q1y).min(q2y).min(q3y) - pad_y;
                let max_y = q0y.max(q1y).max(q2y).max(q3y) + pad_y;
                if min_x >= 0.0 && min_y >= 0.0 && det > 0.0 {
                    let ox = min_x.floor();
                    let oy = min_y.floor();
                    let ix = ox as usize;
                    let iy = oy as usize;
                    if max_x <= ox + 1.0 && max_y <= oy + 1.0 && ix < w && iy < h {
                        let area = ((2.0 * (dx + dy) - 0.5 * width) * width * det) as f32;
                        acc.add((iy * w + ix) as u32, area);
                        i = end;
                        continue;
                    }
                    if max_x <= ox + 2.0
                        && max_y <= oy + 2.0
                        && w >= 2
                        && h >= 2
                        && ix < w - 1
                        && iy < h - 1
                    {
                        // Outer bevel octagon (CCW in user space) and inner hole (CW),
                        // shifted by (ox, oy) into [0, 2] x [0, 2].
                        let r0x = q0x - ox;
                        let r0y = q0y - oy;
                        let r1x = q1x - ox;
                        let r1y = q1y - oy;
                        let r2x = q2x - ox;
                        let r2y = q2y - oy;
                        let r3x = q3x - ox;
                        let r3y = q3y - oy;
                        let t0 = (r0x - hyx, r0y - hyy);
                        let t1 = (r1x - hyx, r1y - hyy);
                        let t2 = (r1x + hxx, r1y + hxy);
                        let t3 = (r2x + hxx, r2y + hxy);
                        let t4 = (r2x + hyx, r2y + hyy);
                        let t5 = (r3x + hyx, r3y + hyy);
                        let t6 = (r3x - hxx, r3y - hxy);
                        let t7 = (r0x - hxx, r0y - hxy);
                        let a0 = (r0x + hxx + hyx, r0y + hxy + hyy);
                        let a1 = (r3x + hxx - hyx, r3y + hxy - hyy);
                        let a2 = (r2x - hxx - hyx, r2y - hxy - hyy);
                        let a3 = (r1x - hxx + hyx, r1y - hxy + hyy);
                        let mut a = [[0.0f32; 2]; 2];
                        accum_edge_2x2(&mut a, t0.0, t0.1, t1.0, t1.1);
                        accum_edge_2x2(&mut a, t1.0, t1.1, t2.0, t2.1);
                        accum_edge_2x2(&mut a, t2.0, t2.1, t3.0, t3.1);
                        accum_edge_2x2(&mut a, t3.0, t3.1, t4.0, t4.1);
                        accum_edge_2x2(&mut a, t4.0, t4.1, t5.0, t5.1);
                        accum_edge_2x2(&mut a, t5.0, t5.1, t6.0, t6.1);
                        accum_edge_2x2(&mut a, t6.0, t6.1, t7.0, t7.1);
                        accum_edge_2x2(&mut a, t7.0, t7.1, t0.0, t0.1);
                        accum_edge_2x2(&mut a, a0.0, a0.1, a1.0, a1.1);
                        accum_edge_2x2(&mut a, a1.0, a1.1, a2.0, a2.1);
                        accum_edge_2x2(&mut a, a2.0, a2.1, a3.0, a3.1);
                        accum_edge_2x2(&mut a, a3.0, a3.1, a0.0, a0.1);
                        let base = iy * w + ix;
                        acc.add(base as u32, a[0][0].abs());
                        acc.add((base + 1) as u32, a[0][1].abs());
                        acc.add((base + w) as u32, a[1][0].abs());
                        acc.add((base + w + 1) as u32, a[1][1].abs());
                        i = end;
                        continue;
                    }
                }
                let t0 = xf(x0, y0 - half);
                let t1 = xf(x1, y0 - half);
                let t2 = xf(x1 + half, y0);
                let t3 = xf(x1 + half, y1);
                let t4 = xf(x1, y1 + half);
                let t5 = xf(x0, y1 + half);
                let t6 = xf(x0 - half, y1);
                let t7 = xf(x0 - half, y0);
                push_horiz(line_buf, t0, t1);
                line_buf.push(vello_common::flatten::Line::new(t1, t2));
                line_buf.push(vello_common::flatten::Line::new(t2, t3));
                line_buf.push(vello_common::flatten::Line::new(t3, t4));
                push_horiz(line_buf, t4, t5);
                line_buf.push(vello_common::flatten::Line::new(t5, t6));
                line_buf.push(vello_common::flatten::Line::new(t6, t7));
                line_buf.push(vello_common::flatten::Line::new(t7, t0));
                let a0 = xf(x0 + half, y0 + half);
                let a1 = xf(x0 + half, y1 - half);
                let a2 = xf(x1 - half, y1 - half);
                let a3 = xf(x1 - half, y0 + half);
                line_buf.push(vello_common::flatten::Line::new(a0, a1));
                push_horiz(line_buf, a1, a2);
                line_buf.push(vello_common::flatten::Line::new(a2, a3));
                push_horiz(line_buf, a3, a0);
                i = end;
            }
            acc.drain_into(out_px);
            Some(!line_buf.is_empty())
        });
        let Some(has_lines) = has_lines else {
            return false;
        };
        if has_lines {
            let single = generator.generate_filled_from_lines(Fill::NonZero, None, strips, None);
            append_single_tile_strip(strips, single);
        }
        true
    }

    /// Exact analytic signed-area coverage for a closed line-only path whose device
    /// bounding box fits inside a 1x1 or 2x2 pixel block (even across 4x4 tile edges).
    #[inline(always)]
    #[allow(clippy::too_many_arguments)]
    fn tiny_poly_alpha(
        lines: &[vello_common::flatten::Line],
        min_x: f32,
        min_y: f32,
        max_x: f32,
        max_y: f32,
        w: usize,
        h: usize,
        rule: Fill,
    ) -> Option<(usize, usize, [u8; 4])> {
        if lines.is_empty() || !(min_x >= 0.0 && min_y >= 0.0) {
            return None;
        }
        let ox = min_x.floor();
        let oy = min_y.floor();
        let ix = ox as usize;
        let iy = oy as usize;
        let to_u8 = |a: f32| -> u8 {
            let c = match rule {
                Fill::NonZero => a.abs().min(1.0),
                Fill::EvenOdd => (a - 2.0 * (a * 0.5).round()).abs().min(1.0),
            };
            (c * 255.0 + 0.5) as u8
        };
        if max_x <= ox + 1.0 && max_y <= oy + 1.0 {
            if ix >= w || iy >= h {
                return None;
            }
            let mut area = 0.0f32;
            for l in lines {
                let x0 = l.p0.x - ox;
                let x1 = l.p1.x - ox;
                area += (l.p1.y - l.p0.y) * (x0 + x1);
            }
            return Some((ix, iy, [to_u8(0.5 * area), 0, 0, 0]));
        }
        if max_x <= ox + 2.0 && max_y <= oy + 2.0 && w >= 2 && h >= 2 && ix < w - 1 && iy < h - 1 {
            let mut a = [[0.0f32; 2]; 2];
            for l in lines {
                accum_edge_2x2(&mut a, l.p0.x - ox, l.p0.y - oy, l.p1.x - ox, l.p1.y - oy);
            }
            return Some((ix, iy, [to_u8(a[0][0]), to_u8(a[0][1]), to_u8(a[1][0]), to_u8(a[1][1])]));
        }
        None
    }

    fn generate_stroked_bevel(
        generator: &mut StripGenerator,
        els: &[PathEl],
        stroke: &kurbo::Stroke,
        t: Affine,
        strips: &mut StripStorage,
    ) -> bool {
        if stroke.join != kurbo::Join::Bevel
            || !stroke.dash_pattern.is_empty()
            || !(stroke.width.is_finite() && stroke.width > 0.0)
            || !t.is_finite()
        {
            return false;
        }
        let ok = {
            let line_buf = generator.line_buf_mut();
            bevel_rect_lines(els, stroke.width, t, line_buf)
        };
        if !ok {
            return false;
        }
        let single = generator.generate_filled_from_lines(Fill::NonZero, None, strips, None);
        append_single_tile_strip(strips, single);
        true
    }

    struct StrokeJob {
        buf: Arc<Vec<u8>>,
        range: std::ops::Range<usize>,
        peek: bool,
        stroke: kurbo::Stroke,
        line_cap: kurbo::Cap,
        t: Affine,
        target: Rect,
        canvas: Rect,
        extent: f64,
        budget: u64,
    }

    impl StrokeJob {
        fn run(self, scratch: &mut ScratchView<'_>, bins: &ScratchBins) -> StrokeChunkResult {
            let StrokeJob {
                buf,
                range,
                peek,
                stroke,
                line_cap,
                t,
                target,
                canvas,
                extent,
                budget,
            } = self;
            let chunk_start = range.start;
            let chunk_end = range.end;
            let data_end = chunk_end + usize::from(peek && chunk_end < buf.len());
            let chunk_len = chunk_end - chunk_start;
            let tol = device_tolerance(t);
            let generator = &mut *scratch.generator;
            let strips = &mut *scratch.strips;
            let visible_els = &mut *scratch.path;
            let mut chunk = bins.take_fill_chunk();
            chunk.pixels.clear();
            *strips = std::mem::take(&mut chunk.strips);
            strips.clear();
            strips.set_generation_mode(GenerationMode::Replace);
            visible_els.clear();
            let src: &[u8] = &buf[..data_end];
            let mut cur = chunk_start;
            let mut committed = chunk_start;
            let mut committed_els = 0usize;
            let mut committed_cost = 0u64;
            let mut committed_vis_len = 0usize;
            let mut committed_sub_start = Point::ZERO;
            let mut committed_last = Point::ZERO;
            let mut total_els = 0usize;
            let mut cost = 0u64;
            let mut invalid = false;
            loop {
                let mut p = cur;
                let Some(first) = skip_trivia_at(src, &mut p) else {
                    break;
                };
                if !matches!(first, b'.' | b'+' | b'-' | b'0'..=b'9') {
                    break;
                }
                let sub_start_idx = visible_els.len();
                let sub_start: Point;
                let mut last: Point;
                let mut has_curve = false;
                let mut min_x = f64::INFINITY;
                let mut min_y = f64::INFINITY;
                let mut max_x = f64::NEG_INFINITY;
                let mut max_y = f64::NEG_INFINITY;
                let mut q = p;
                let Some(a) = parse_point_at(src, &mut q) else {
                    break;
                };
                let op = skip_space_at(src, &mut q);
                let mut closed = false;
                if op == Some(b'm') && src.get(q + 1).is_some_and(|&b| is_pdf_space(b)) {
                    q += 2;
                    sub_start = a;
                    last = a;
                    visible_els.push(PathEl::MoveTo(a));
                    min_x = min_x.min(a.x);
                    min_y = min_y.min(a.y);
                    max_x = max_x.max(a.x);
                    max_y = max_y.max(a.y);
                    loop {
                        let mut r = q;
                        let Some(opb) = skip_space_at(src, &mut r) else {
                            break;
                        };
                        if opb == b'h' && src.get(r + 1).is_some_and(|&b| is_pdf_space(b)) {
                            r += 1;
                            if visible_els.last() != Some(&PathEl::ClosePath) {
                                let mut sub_len = visible_els.len() - sub_start_idx;
                                // Drop a redundant midpoint at the end of the side before h.
                                if sub_len >= 3
                                    && matches!(
                                        (
                                            visible_els[visible_els.len() - 2],
                                            visible_els[visible_els.len() - 1],
                                        ),
                                        (
                                            PathEl::MoveTo(prev) | PathEl::LineTo(prev),
                                            PathEl::LineTo(mid),
                                        ) if is_axis_collinear(prev, mid, sub_start, tol)
                                    )
                                {
                                    visible_els.pop();
                                    sub_len -= 1;
                                }
                                // Drop an explicit closing edge back to the start point; h closes it.
                                if sub_len >= 3
                                    && matches!(
                                        visible_els.last(),
                                        Some(&PathEl::LineTo(end_pt)) if end_pt == sub_start
                                    )
                                {
                                    visible_els.pop();
                                    sub_len -= 1;
                                    if sub_len >= 3
                                        && matches!(
                                            (
                                                visible_els[visible_els.len() - 2],
                                                visible_els[visible_els.len() - 1],
                                            ),
                                            (
                                                PathEl::MoveTo(prev) | PathEl::LineTo(prev),
                                                PathEl::LineTo(mid),
                                            ) if is_axis_collinear(prev, mid, sub_start, tol)
                                        )
                                    {
                                        visible_els.pop();
                                        sub_len -= 1;
                                    }
                                }
                                // Drop the start point when it is a midpoint of its first/last side.
                                if !has_curve && sub_len >= 4
                                    && let PathEl::LineTo(p1) = visible_els[sub_start_idx + 1]
                                    && let Some(&PathEl::LineTo(p_last)) = visible_els.last()
                                    && is_axis_collinear(p_last, sub_start, p1, tol)
                                {
                                    visible_els.remove(sub_start_idx);
                                    visible_els[sub_start_idx] = PathEl::MoveTo(p1);
                                }
                                visible_els.push(PathEl::ClosePath);
                                last = sub_start;
                            }
                            q = r;
                            closed = true;
                            break;
                        }
                        let mut r2 = r;
                        let Some(a2) = parse_point_at(src, &mut r2) else {
                            break;
                        };
                        let mut op2 = skip_space_at(src, &mut r2);
                        if op2 == Some(b'l') && src.get(r2 + 1).is_some_and(|&b| is_pdf_space(b)) {
                            r2 += 2;
                            let pt = a2;
                            let n_vis = visible_els.len();
                            let collapse = if n_vis >= sub_start_idx + 2 {
                                match (&visible_els[n_vis - 2], &visible_els[n_vis - 1]) {
                                    (PathEl::MoveTo(prev) | PathEl::LineTo(prev), PathEl::LineTo(mid)) => {
                                        is_axis_collinear(*prev, *mid, pt, tol)
                                    }
                                    _ => false,
                                }
                            } else {
                                false
                            };
                            if collapse {
                                *visible_els.last_mut().unwrap() = PathEl::LineTo(pt);
                            } else {
                                visible_els.push(PathEl::LineTo(pt));
                            }
                            min_x = min_x.min(pt.x);
                            min_y = min_y.min(pt.y);
                            max_x = max_x.max(pt.x);
                            max_y = max_y.max(pt.y);
                            last = a2;
                            q = r2;
                            continue;
                        }
                        if op2.is_some_and(|b| b.is_ascii_alphabetic()) {
                            break;
                        }
                        let Some(b2) = parse_point_at(src, &mut r2) else {
                            break;
                        };
                        op2 = skip_space_at(src, &mut r2);
                        if matches!(op2, Some(b'v' | b'y'))
                            && src.get(r2 + 1).is_some_and(|&b| is_pdf_space(b))
                        {
                            r2 += 1;
                            let (p1, p2, p3) = if op2 == Some(b'v') {
                                (last, a2, b2)
                            } else {
                                (a2, b2, b2)
                            };
                            if is_straight_cubic(last, p1, p2, p3, tol) {
                                let n_vis = visible_els.len();
                                let collapse = if n_vis >= sub_start_idx + 2 {
                                    match (&visible_els[n_vis - 2], &visible_els[n_vis - 1]) {
                                        (PathEl::MoveTo(prev) | PathEl::LineTo(prev), PathEl::LineTo(mid)) => {
                                            is_axis_collinear(*prev, *mid, p3, tol)
                                        }
                                        _ => false,
                                    }
                                } else {
                                    false
                                };
                                if collapse {
                                    *visible_els.last_mut().unwrap() = PathEl::LineTo(p3);
                                } else {
                                    visible_els.push(PathEl::LineTo(p3));
                                }
                                min_x = min_x.min(p3.x);
                                min_y = min_y.min(p3.y);
                                max_x = max_x.max(p3.x);
                                max_y = max_y.max(p3.y);
                                last = p3;
                                q = r2;
                                continue;
                            }
                            visible_els.push(PathEl::CurveTo(p1, p2, p3));
                            has_curve = true;
                            last = b2;
                            q = r2;
                            continue;
                        }
                        let Some(c2) = parse_point_at(src, &mut r2) else {
                            break;
                        };
                        if skip_space_at(src, &mut r2) != Some(b'c')
                            || !src.get(r2 + 1).is_some_and(|&b| is_pdf_space(b))
                        {
                            break;
                        }
                        r2 += 1;
                        if is_straight_cubic(last, a2, b2, c2, tol) {
                            let n_vis = visible_els.len();
                            let collapse = if n_vis >= sub_start_idx + 2 {
                                match (&visible_els[n_vis - 2], &visible_els[n_vis - 1]) {
                                    (PathEl::MoveTo(prev) | PathEl::LineTo(prev), PathEl::LineTo(mid)) => {
                                        is_axis_collinear(*prev, *mid, c2, tol)
                                    }
                                    _ => false,
                                }
                            } else {
                                false
                            };
                            if collapse {
                                *visible_els.last_mut().unwrap() = PathEl::LineTo(c2);
                            } else {
                                visible_els.push(PathEl::LineTo(c2));
                            }
                            min_x = min_x.min(c2.x);
                            min_y = min_y.min(c2.y);
                            max_x = max_x.max(c2.x);
                            max_y = max_y.max(c2.y);
                            last = c2;
                            q = r2;
                            continue;
                        }
                        visible_els.push(PathEl::CurveTo(a2, b2, c2));
                        has_curve = true;
                        last = c2;
                        q = r2;
                    }
                    if !closed {
                        visible_els.truncate(sub_start_idx);
                        break;
                    }
                } else if op == Some(b'l') && src.get(q + 1).is_some_and(|&b| is_pdf_space(b)) {
                    if committed_els == 0 {
                        break;
                    }
                    invalid = true;
                    break;
                } else if op.is_some_and(|b| b.is_ascii_alphabetic()) || op.is_none() {
                    break;
                } else {
                    let mut r = q;
                    let Some(b) = parse_point_at(src, &mut r) else {
                        break;
                    };
                    let op2 = skip_space_at(src, &mut r);
                    if op2 == Some(b'r')
                        && src.get(r + 1) == Some(&b'e')
                        && src.get(r + 2).is_some_and(|&b| is_pdf_space(b))
                    {
                        r += 2;
                        let rect = Rect::new(a.x, a.y, a.x + b.x, a.y + b.y);
                        for el in rect.path_elements(0.1) {
                            match el {
                                PathEl::MoveTo(pt) | PathEl::LineTo(pt) => {
                                    min_x = min_x.min(pt.x);
                                    min_y = min_y.min(pt.y);
                                    max_x = max_x.max(pt.x);
                                    max_y = max_y.max(pt.y);
                                }
                                _ => {}
                            }
                            visible_els.push(el);
                        }
                        sub_start = a;
                        last = a;
                        closed = true;
                        q = r;
                    } else if matches!(op2, Some(b'v' | b'y'))
                        && src.get(r + 1).is_some_and(|&b| is_pdf_space(b))
                    {
                        if committed_els > 0 {
                            invalid = true;
                        }
                        break;
                    } else if op2.is_some_and(|b| b.is_ascii_alphabetic()) || op2.is_none() {
                        break;
                    } else {
                        let mut r2 = r;
                        if parse_point_at(src, &mut r2).is_some()
                            && skip_space_at(src, &mut r2) == Some(b'c')
                            && src.get(r2 + 1).is_some_and(|&b| is_pdf_space(b))
                        {
                            if committed_els > 0 {
                                invalid = true;
                            }
                            break;
                        }
                        break;
                    }
                }
                if !closed || visible_els.len() == sub_start_idx {
                    visible_els.truncate(committed_vis_len);
                    break;
                }
                if subpath_all_at_start(&visible_els[sub_start_idx..]) {
                    if line_cap == kurbo::Cap::Round {
                        invalid = true;
                        visible_els.truncate(committed_vis_len);
                        break;
                    }
                    let sub_len = visible_els.len() - sub_start_idx;
                    visible_els.truncate(sub_start_idx);
                    total_els += sub_len;
                    cur = q;
                    committed = q;
                    committed_els = total_els;
                    committed_cost = cost;
                    committed_vis_len = visible_els.len();
                    committed_sub_start = sub_start;
                    committed_last = last;
                    continue;
                }
                let sub_len = visible_els.len() - sub_start_idx;
                let sub_bbox = if has_curve {
                    let sub: &[PathEl] = &visible_els[sub_start_idx..];
                    kurbo::Shape::bounding_box(&sub)
                } else if min_x > max_x {
                    Rect::ZERO
                } else {
                    Rect::new(min_x, min_y, max_x, max_y)
                };
                let b = t.transform_rect_bbox(sub_bbox.inflate(extent, extent));
                if !b.overlaps(target) {
                    visible_els.truncate(sub_start_idx);
                } else if !b.is_finite() {
                    invalid = true;
                    visible_els.truncate(committed_vis_len);
                    break;
                } else {
                    let area = clipped_area(b, canvas) as u64;
                    cost = cost.saturating_add(area.saturating_mul(sub_len as u64));
                    if cost > budget {
                        invalid = true;
                        visible_els.truncate(committed_vis_len);
                        break;
                    }
                }
                total_els += sub_len;
                cur = q;
                committed = q;
                committed_els = total_els;
                committed_cost = cost;
                committed_vis_len = visible_els.len();
                committed_sub_start = sub_start;
                committed_last = last;
            }
            visible_els.truncate(committed_vis_len);
            if !invalid && !visible_els.is_empty() {
                strips.clear();
                let (cw, ch) = (canvas.width() as usize, canvas.height() as usize);
                if !generate_stroked_bevel_hybrid(
                    generator,
                    visible_els.as_slice(),
                    &stroke,
                    t,
                    cw,
                    ch,
                    strips,
                    &mut chunk.pixels,
                ) {
                    strips.clear();
                    generator.generate_stroked_path(
                        visible_els.iter().copied(),
                        &stroke,
                        t,
                        None,
                        strips,
                        None,
                    );
                }
            }
            chunk.strips = std::mem::take(strips);
            StrokeChunkResult {
                consumed: committed - chunk_start,
                chunk_len,
                els: committed_els,
                cost: committed_cost,
                invalid,
                sub_start: committed_sub_start,
                last_pt: committed_last,
                buf: chunk,
            }
        }
    }

    #[derive(Clone, Copy)]
    struct FillState {
        cs: u8,
        raw_comp: [f32; 3],
        rgba: Color,
        color_changed: bool,
        cs_set_in_chunk: bool,
        color_set_before_first_fill: bool,
        needed_cs_before_set: bool,
    }

    enum ColorOp {
        Cs(u8),
        Rgb { c: [f32; 3], sc: bool },
        Gray { v: f32, sc: bool },
    }

    fn parse_cs_op_at(bytes: &[u8], pos: &mut usize, name: &[u8]) -> Option<()> {
        let mut p = *pos;
        skip_trivia_at(bytes, &mut p)?;
        if !bytes[p..].starts_with(name) {
            return None;
        }
        let mut r = p + name.len();
        if r >= bytes.len() || !PDF_SPACE[usize::from(bytes[r])] {
            return None;
        }
        while r < bytes.len() && PDF_SPACE[usize::from(bytes[r])] {
            r += 1;
        }
        if bytes.len() - r >= 3
            && bytes[r] == b'c'
            && bytes[r + 1] == b's'
            && PDF_SPACE[usize::from(bytes[r + 2])]
        {
            *pos = r + 2;
            Some(())
        } else {
            None
        }
    }

    #[inline(always)]
    fn sc_op_len_at(bytes: &[u8], op: usize) -> Option<usize> {
        if bytes.get(op) != Some(&b's') || bytes.get(op + 1) != Some(&b'c') {
            return None;
        }
        let scn = bytes.get(op + 2) == Some(&b'n');
        let after = if scn { 3 } else { 2 };
        bytes
            .get(op + after)
            .is_some_and(|&b| PDF_SPACE[usize::from(b)])
            .then_some(after)
    }

    #[inline(always)]
    fn apply_color_op(item: &mut FillState, any_fill: bool, op: ColorOp) {
        match op {
            ColorOp::Cs(k) => {
                item.cs = k;
                item.cs_set_in_chunk = true;
                item.raw_comp = [0.0; 3];
                item.rgba = [0, 0, 0, 255];
                item.color_changed = true;
                if !any_fill {
                    item.color_set_before_first_fill = true;
                }
            }
            ColorOp::Rgb { c, sc } => {
                if !sc {
                    item.cs = 3;
                    item.cs_set_in_chunk = true;
                }
                item.raw_comp = c;
                item.rgba = rgb_to_rgba8(c);
                item.color_changed = true;
                if !any_fill {
                    if !sc {
                        item.color_set_before_first_fill = true;
                    } else if item.cs_set_in_chunk {
                        item.color_set_before_first_fill = true;
                    } else {
                        item.needed_cs_before_set = true;
                    }
                }
            }
            ColorOp::Gray { v, sc } => {
                if !sc {
                    item.cs = 1;
                    item.cs_set_in_chunk = true;
                }
                item.raw_comp = [v, 0.0, 0.0];
                item.rgba = gray_to_rgba8(v);
                item.color_changed = true;
                if !any_fill {
                    if !sc {
                        item.color_set_before_first_fill = true;
                    } else if item.cs_set_in_chunk {
                        item.color_set_before_first_fill = true;
                    } else {
                        item.needed_cs_before_set = true;
                    }
                }
            }
        }
    }

    struct FillChunkResult {
        consumed: usize,
        chunk_len: usize,
        color_changed: bool,
        end_cs: u8,
        end_comp: [f32; 3],
        end_rgba: Color,
        stream_samples: u64,
        account_units: u64,
        buf: FillChunkBuf,
        needed_cs_before_set: bool,
        color_set_before_first_fill: bool,
    }

    fn rect_from_head(head: &[(u8, Point); 5], fast_bbox: Rect) -> Option<Rect> {
        let points = match head {
            [(0, first), (1, second), (1, third), (1, fourth), (2, _)] => {
                [*first, *second, *third, *fourth, *first]
            }
            [(0, first), (1, second), (1, third), (1, fourth), (1, last)]
                if first.x == last.x && first.y == last.y =>
            {
                [*first, *second, *third, *fourth, *last]
            }
            _ => return None,
        };
        let mut previous_axis = None;
        for edge in points.windows(2) {
            let same_x = edge[0].x == edge[1].x;
            let same_y = edge[0].y == edge[1].y;
            if same_x == same_y || previous_axis == Some(same_x) {
                return None;
            }
            previous_axis = Some(same_x);
        }
        Some(fast_bbox)
    }

    struct FillPathAcc<'a> {
        line_buf: &'a mut Vec<vello_common::flatten::Line>,
        t: Affine,
        el_count: usize,
        head: [(u8, Point); 5],
        sub_start: vello_common::flatten::Point,
        prev: vello_common::flatten::Point,
        in_sub: bool,
        is_nan: bool,
        last_is_close: bool,
        track_head: bool,
        has_non_horiz: bool,
        min_x: f64,
        min_y: f64,
        max_x: f64,
        max_y: f64,
        dev_min_x: f64,
        dev_min_y: f64,
        dev_max_x: f64,
        dev_max_y: f64,
    }

    impl<'a> FillPathAcc<'a> {
        fn new(line_buf: &'a mut Vec<vello_common::flatten::Line>, t: Affine, track_head: bool) -> Self {
            Self {
                line_buf,
                t,
                el_count: 0,
                head: [(0, Point::ZERO); 5],
                sub_start: vello_common::flatten::Point::ZERO,
                prev: vello_common::flatten::Point::ZERO,
                in_sub: false,
                is_nan: false,
                last_is_close: false,
                track_head,
                has_non_horiz: false,
                min_x: f64::INFINITY,
                min_y: f64::INFINITY,
                max_x: f64::NEG_INFINITY,
                max_y: f64::NEG_INFINITY,
                dev_min_x: f64::INFINITY,
                dev_min_y: f64::INFINITY,
                dev_max_x: f64::NEG_INFINITY,
                dev_max_y: f64::NEG_INFINITY,
            }
        }

        #[inline(always)]
        fn map(&self, pt: Point) -> (Point, vello_common::flatten::Point) {
            let q = self.t * pt;
            let p = vello_common::flatten::Point::new(q.x as f32, q.y as f32);
            (q, p)
        }

        #[inline(always)]
        fn include(&mut self, pt: Point, dev: Point) {
            self.min_x = self.min_x.min(pt.x);
            self.min_y = self.min_y.min(pt.y);
            self.max_x = self.max_x.max(pt.x);
            self.max_y = self.max_y.max(pt.y);
            self.dev_min_x = self.dev_min_x.min(dev.x);
            self.dev_min_y = self.dev_min_y.min(dev.y);
            self.dev_max_x = self.dev_max_x.max(dev.x);
            self.dev_max_y = self.dev_max_y.max(dev.y);
        }

        #[inline(always)]
        fn push_line(&mut self, a: vello_common::flatten::Point, b: vello_common::flatten::Point) {
            if a.y != b.y {
                self.has_non_horiz = true;
            }
            self.line_buf.push(vello_common::flatten::Line::new(a, b));
        }

        #[inline(always)]
        fn move_to(&mut self, a: Point) {
            let idx = self.el_count;
            if self.track_head && idx < 5 {
                self.head[idx] = (0, a);
            }
            if self.in_sub && self.prev != self.sub_start {
                self.push_line(self.prev, self.sub_start);
            }
            let (q, p) = self.map(a);
            self.is_nan |= p.x.is_nan() || p.y.is_nan();
            self.sub_start = p;
            self.prev = p;
            self.in_sub = true;
            self.el_count += 1;
            self.last_is_close = false;
            self.include(a, q);
        }

        #[inline(always)]
        fn line_to(&mut self, pt: Point) {
            let idx = self.el_count;
            if self.track_head && idx < 5 {
                self.head[idx] = (1, pt);
            }
            let (q, p) = self.map(pt);
            self.is_nan |= p.x.is_nan() || p.y.is_nan();
            self.push_line(self.prev, p);
            self.prev = p;
            self.el_count += 1;
            self.last_is_close = false;
            self.include(pt, q);
        }

        #[inline(always)]
        fn close_path(&mut self) {
            let idx = self.el_count;
            if self.track_head && idx < 5 {
                self.head[idx] = (2, Point::ZERO);
            }
            if self.in_sub && self.prev != self.sub_start {
                self.push_line(self.prev, self.sub_start);
                self.prev = self.sub_start;
            }
            self.el_count += 1;
            self.last_is_close = true;
        }

        #[inline(always)]
        fn rect(&mut self, rect: Rect) {
            self.move_to(Point::new(rect.x0, rect.y0));
            self.line_to(Point::new(rect.x1, rect.y0));
            self.line_to(Point::new(rect.x1, rect.y1));
            self.line_to(Point::new(rect.x0, rect.y1));
            self.close_path();
        }

        fn finish_lines(&mut self) {
            if self.in_sub && self.prev != self.sub_start {
                self.push_line(self.prev, self.sub_start);
            }
            if self.is_nan {
                self.line_buf.clear();
            }
        }

        fn rebuild_rect_lines(&mut self, rect: Rect) {
            self.line_buf.clear();
            self.has_non_horiz = false;
            let [sx, _, _, sy, _, _] = self.t.as_coeffs();
            let (x0, x1) = if sx >= 0.0 {
                (rect.x0 as f32, rect.x1 as f32)
            } else {
                (rect.x1 as f32, rect.x0 as f32)
            };
            let (y0, y1) = if sy >= 0.0 {
                (rect.y0 as f32, rect.y1 as f32)
            } else {
                (rect.y1 as f32, rect.y0 as f32)
            };
            let p0 = vello_common::flatten::Point::new(x0, y0);
            let p1 = vello_common::flatten::Point::new(x1, y0);
            let p2 = vello_common::flatten::Point::new(x1, y1);
            let p3 = vello_common::flatten::Point::new(x0, y1);
            let is_nan = p0.x.is_nan()
                || p0.y.is_nan()
                || p1.x.is_nan()
                || p1.y.is_nan()
                || p2.x.is_nan()
                || p2.y.is_nan()
                || p3.x.is_nan()
                || p3.y.is_nan();
            if is_nan {
                return;
            }
            self.push_line(p0, p1);
            self.push_line(p1, p2);
            self.push_line(p2, p3);
            if p3 != p0 {
                self.push_line(p3, p0);
            }
        }

        fn bbox_px(&self) -> Rect {
            if self.dev_min_x > self.dev_max_x {
                Rect::ZERO
            } else {
                Rect::new(self.dev_min_x, self.dev_min_y, self.dev_max_x, self.dev_max_y)
            }
        }

        fn single_tile(&self, w: usize, h: usize) -> Option<(u16, u16)> {
            if self.line_buf.is_empty() || self.line_buf.len() > 32 || !self.has_non_horiz {
                return None;
            }
            let min_x = self.dev_min_x as f32;
            let min_y = self.dev_min_y as f32;
            let max_x = self.dev_max_x as f32;
            let max_y = self.dev_max_y as f32;
            let wf = w as f32;
            let hf = h as f32;
            if !(min_x >= 0.0
                && min_x < wf
                && min_y >= 0.0
                && min_y < hf
                && max_x < wf
                && max_y < hf)
            {
                return None;
            }
            let tx = (min_x as u16) / vello_common::tile::Tile::WIDTH;
            let ty = (min_y as u16) / vello_common::tile::Tile::HEIGHT;
            let x_hi = (u32::from(tx + 1) * u32::from(vello_common::tile::Tile::WIDTH))
                .min(w as u32) as f32;
            let y_hi = (u32::from(ty + 1) * u32::from(vello_common::tile::Tile::HEIGHT))
                .min(h as u32) as f32;
            if max_x >= x_hi || max_y >= y_hi {
                return None;
            }
            Some((tx, ty))
        }
    }

    fn build_lines_from_poly(
        t: Affine,
        poly: &[PathEl],
        line_buf: &mut Vec<vello_common::flatten::Line>,
    ) {
        line_buf.clear();
        let mut sub_start = vello_common::flatten::Point::ZERO;
        let mut prev = vello_common::flatten::Point::ZERO;
        let mut in_sub = false;
        let mut is_nan = false;
        for &el in poly.iter() {
            match el {
                PathEl::MoveTo(pt) => {
                    if in_sub && prev != sub_start {
                        line_buf.push(vello_common::flatten::Line::new(prev, sub_start));
                    }
                    let tp = t * pt;
                    let p = vello_common::flatten::Point::new(tp.x as f32, tp.y as f32);
                    is_nan |= p.x.is_nan() || p.y.is_nan();
                    sub_start = p;
                    prev = p;
                    in_sub = true;
                }
                PathEl::LineTo(pt) => {
                    let tp = t * pt;
                    let p = vello_common::flatten::Point::new(tp.x as f32, tp.y as f32);
                    is_nan |= p.x.is_nan() || p.y.is_nan();
                    line_buf.push(vello_common::flatten::Line::new(prev, p));
                    prev = p;
                }
                PathEl::ClosePath => {
                    if in_sub && prev != sub_start {
                        line_buf.push(vello_common::flatten::Line::new(prev, sub_start));
                        prev = sub_start;
                    }
                }
                _ => {}
            }
        }
        if in_sub && prev != sub_start {
            line_buf.push(vello_common::flatten::Line::new(prev, sub_start));
        }
        if is_nan {
            line_buf.clear();
        }
    }

    struct CurvedFillItem {
        cur: usize,
        item: Option<FillState>,
        rule: Fill,
        has_curve: bool,
        el_count: usize,
        fast_bbox: Rect,
    }

    #[cold]
    #[inline(never)]
    fn parse_curved_fill_item(
        src: &[u8],
        start_pos: usize,
        state: FillState,
        any_fill: bool,
        t: Affine,
        poly: &mut Vec<PathEl>,
        line_buf: &mut Vec<vello_common::flatten::Line>,
    ) -> Option<CurvedFillItem> {
        let tol = device_tolerance(t);
        let mut cur = start_pos;
        let mut item: Option<FillState> = None;
        let mut started = false;
        let mut has_curve = false;
        let mut last = Point::ZERO;
        let mut start = Point::ZERO;
        let mut rule = None;
        poly.clear();
        let mut el_count = 0usize;
        let mut last_is_close = false;
        let mut min_x = f64::INFINITY;
        let mut min_y = f64::INFINITY;
        let mut max_x = f64::NEG_INFINITY;
        let mut max_y = f64::NEG_INFINITY;
        let mut include = |pt: Point| {
            min_x = min_x.min(pt.x);
            min_y = min_y.min(pt.y);
            max_x = max_x.max(pt.x);
            max_y = max_y.max(pt.y);
        };
        loop {
            let Some(op) = skip_trivia_at(src, &mut cur) else {
                break;
            };
            match op {
                b'/' if !started => {
                    if parse_cs_op_at(src, &mut cur, b"/DeviceRGB").is_some() {
                        apply_color_op(item.get_or_insert(state), any_fill, ColorOp::Cs(3));
                        continue;
                    }
                    if parse_cs_op_at(src, &mut cur, b"/DeviceGray").is_some() {
                        apply_color_op(item.get_or_insert(state), any_fill, ColorOp::Cs(1));
                        continue;
                    }
                    break;
                }
                b'f' | b'F' if started => {
                    if op == b'f'
                        && src.get(cur + 1) == Some(&b'*')
                        && src.get(cur + 2).is_some_and(|&b| is_pdf_space(b))
                    {
                        rule = Some(Fill::EvenOdd);
                        cur += 2;
                    } else if src.get(cur + 1).is_some_and(|&b| is_pdf_space(b)) {
                        rule = Some(Fill::NonZero);
                        cur += 1;
                    } else {
                        break;
                    }
                    break;
                }
                b'h' if started => {
                    if !src.get(cur + 1).is_some_and(|&b| is_pdf_space(b)) {
                        break;
                    }
                    if !last_is_close {
                        poly.push(PathEl::ClosePath);
                        el_count += 1;
                        last_is_close = true;
                        last = start;
                    }
                    cur += 1;
                }
                b'.' | b'+' | b'-' | b'0'..=b'9' => {
                    let mut r = cur;
                    let mut nums = [0.0f64; 6];
                    let mut n = 0usize;
                    while n < 6 {
                        let Some(v) = parse_number_at(src, &mut r) else {
                            break;
                        };
                        nums[n] = v;
                        n += 1;
                        let Some(next) = skip_space_at(src, &mut r) else {
                            break;
                        };
                        if !matches!(next, b'.' | b'+' | b'-' | b'0'..=b'9') {
                            break;
                        }
                    }
                    let Some(op_byte) = skip_space_at(src, &mut r) else {
                        break;
                    };
                    match (n, op_byte) {
                        (2, b'l') if started => {
                            if !src.get(r + 1).is_some_and(|&b| is_pdf_space(b)) {
                                break;
                            }
                            r += 1;
                            let a = Point::new(nums[0], nums[1]);
                            poly.push(PathEl::LineTo(a));
                            include(a);
                            el_count += 1;
                            last_is_close = false;
                            last = a;
                            cur = r;
                        }
                        (2, b'm') => {
                            if !src.get(r + 1).is_some_and(|&b| is_pdf_space(b)) {
                                break;
                            }
                            r += 1;
                            let a = Point::new(nums[0], nums[1]);
                            poly.push(PathEl::MoveTo(a));
                            include(a);
                            el_count += 1;
                            last_is_close = false;
                            start = a;
                            last = a;
                            started = true;
                            cur = r;
                        }
                        (3, b'r') if !started => {
                            if src.get(r + 1) != Some(&b'g')
                                || !src.get(r + 2).is_some_and(|&b| is_pdf_space(b))
                            {
                                break;
                            }
                            r += 2;
                            apply_color_op(
                                item.get_or_insert(state),
                                any_fill,
                                ColorOp::Rgb {
                                    c: [nums[0] as f32, nums[1] as f32, nums[2] as f32],
                                    sc: false,
                                },
                            );
                            cur = r;
                        }
                        (3, b's') if !started => {
                            let cs = item.as_ref().map_or(state.cs, |it| it.cs);
                            if cs != 3 {
                                break;
                            }
                            let Some(after) = sc_op_len_at(src, r) else {
                                break;
                            };
                            r += after;
                            apply_color_op(
                                item.get_or_insert(state),
                                any_fill,
                                ColorOp::Rgb {
                                    c: [nums[0] as f32, nums[1] as f32, nums[2] as f32],
                                    sc: true,
                                },
                            );
                            cur = r;
                        }
                        (1, b'g') if !started => {
                            if !src.get(r + 1).is_some_and(|&b| is_pdf_space(b)) {
                                break;
                            }
                            r += 1;
                            apply_color_op(
                                item.get_or_insert(state),
                                any_fill,
                                ColorOp::Gray {
                                    v: nums[0] as f32,
                                    sc: false,
                                },
                            );
                            cur = r;
                        }
                        (1, b's') if !started => {
                            let cs = item.as_ref().map_or(state.cs, |it| it.cs);
                            if cs != 1 {
                                break;
                            }
                            let Some(after) = sc_op_len_at(src, r) else {
                                break;
                            };
                            r += after;
                            apply_color_op(
                                item.get_or_insert(state),
                                any_fill,
                                ColorOp::Gray {
                                    v: nums[0] as f32,
                                    sc: true,
                                },
                            );
                            cur = r;
                        }
                        (4, b'v' | b'y') if started => {
                            if !src.get(r + 1).is_some_and(|&b| is_pdf_space(b)) {
                                break;
                            }
                            r += 1;
                            let a = Point::new(nums[0], nums[1]);
                            let b = Point::new(nums[2], nums[3]);
                            let (p1, p2, p3) = if op_byte == b'v' {
                                (last, a, b)
                            } else {
                                (a, b, b)
                            };
                            if is_straight_cubic(last, p1, p2, p3, tol) {
                                poly.push(PathEl::LineTo(p3));
                                include(p3);
                                el_count += 1;
                                last_is_close = false;
                                last = p3;
                            } else {
                                has_curve = true;
                                poly.push(PathEl::CurveTo(p1, p2, p3));
                                include(p1);
                                include(p2);
                                include(p3);
                                el_count += 1;
                                last_is_close = false;
                                last = b;
                            }
                            cur = r;
                        }
                        (6, b'c') if started => {
                            if !src.get(r + 1).is_some_and(|&b| is_pdf_space(b)) {
                                break;
                            }
                            r += 1;
                            let a = Point::new(nums[0], nums[1]);
                            let b = Point::new(nums[2], nums[3]);
                            let c = Point::new(nums[4], nums[5]);
                            if is_straight_cubic(last, a, b, c, tol) {
                                poly.push(PathEl::LineTo(c));
                                include(c);
                                el_count += 1;
                                last_is_close = false;
                                last = c;
                            } else {
                                has_curve = true;
                                poly.push(PathEl::CurveTo(a, b, c));
                                include(a);
                                include(b);
                                include(c);
                                el_count += 1;
                                last_is_close = false;
                                last = c;
                            }
                            cur = r;
                        }
                        (4, b'r') => {
                            if src.get(r + 1) != Some(&b'e')
                                || !src.get(r + 2).is_some_and(|&b| is_pdf_space(b))
                            {
                                break;
                            }
                            r += 2;
                            let a = Point::new(nums[0], nums[1]);
                            let rect = Rect::new(a.x, a.y, a.x + nums[2], a.y + nums[3]);
                            let c0 = Point::new(rect.x0, rect.y0);
                            let c1 = Point::new(rect.x1, rect.y0);
                            let c2 = Point::new(rect.x1, rect.y1);
                            let c3 = Point::new(rect.x0, rect.y1);
                            poly.push(PathEl::MoveTo(c0));
                            include(c0);
                            poly.push(PathEl::LineTo(c1));
                            include(c1);
                            poly.push(PathEl::LineTo(c2));
                            include(c2);
                            poly.push(PathEl::LineTo(c3));
                            include(c3);
                            poly.push(PathEl::ClosePath);
                            el_count += 5;
                            last_is_close = true;
                            start = a;
                            last = a;
                            started = true;
                            cur = r;
                        }
                        _ => break,
                    }
                }
                _ => break,
            }
        }
        let Some(rule) = rule else {
            return None;
        };
        if !started || el_count == 0 {
            return None;
        }
        let fast_bbox = if min_x > max_x {
            Rect::ZERO
        } else {
            Rect::new(min_x, min_y, max_x, max_y)
        };
        if el_count == 5 && !has_curve {
            if let Some(rect) = rect_from_poly(poly, fast_bbox) {
                poly.clear();
                poly.extend(rect.path_elements(0.1));
            }
            build_lines_from_poly(t, poly, line_buf);
        } else if !has_curve {
            build_lines_from_poly(t, poly, line_buf);
        }
        Some(CurvedFillItem {
            cur,
            item,
            rule,
            has_curve,
            el_count,
            fast_bbox,
        })
    }

    #[cold]
    #[inline(never)]
    fn compact_or_push_strips(
        strips: &mut StripStorage,
        fill_pixels: &mut Vec<FillPx>,
        ranges: &mut Vec<FillRange>,
        from: usize,
        alpha_from: usize,
        rgba: Color,
        w: usize,
        h: usize,
    ) {
        let count = strips.strips.len();
        // Compact fills covering 1 or 2 strips whose pairs have no gap fill and
        // span at most 8 columns; strips within one fill cover disjoint tiles,
        // so extracting them in order is pixel-identical to painting the range.
        let compact = count > from
            && count <= from + 3
            && (from..count - 1).all(|i| {
                let s = strips.strips[i];
                let next = strips.strips[i + 1];
                if next.fill_gap() && next.y == s.y {
                    return false;
                }
                let x = usize::from(s.x);
                let end = (x + usize::from(s.width_to(&next))).min(w);
                end.saturating_sub(x) <= 8
            });
        if compact {
            let [cr, cg, cb, _] = rgba;
            for pair in strips.strips[from..].windows(2) {
                let s = pair[0];
                let next = pair[1];
                let (x, y) = (usize::from(s.x), usize::from(s.y));
                let end = (x + usize::from(s.width_to(&next))).min(w);
                if x >= w || y >= h || end <= x {
                    continue;
                }
                let col_count = end - x;
                let alpha_start = s.alpha_idx() as usize;
                let alphas = &strips.alphas[alpha_start..alpha_start + col_count * 4];
                let rows = 4.min(h - y);
                for (ci, col_a) in alphas.chunks_exact(4).enumerate() {
                    let a4 = u32::from_ne_bytes([col_a[0], col_a[1], col_a[2], col_a[3]]);
                    if a4 == 0 {
                        continue;
                    }
                    let col = x + ci;
                    for (r, &a) in col_a[..rows].iter().enumerate() {
                        if a != 0 {
                            fill_pixels.push(FillPx {
                                idx: ((y + r) * w + col) as u32,
                                color: [cr, cg, cb, a],
                            });
                        }
                    }
                }
            }
            strips.strips.truncate(from);
            strips.alphas.truncate(alpha_from);
        } else if count > from {
            ranges.push(FillRange {
                px_end: fill_pixels.len() as u32,
                from,
                to: count,
                color: rgba,
                is_mask: false,
            });
        }
    }

    struct FillJob {
        buf: Arc<Vec<u8>>,
        range: std::ops::Range<usize>,
        peek: bool,
        init: FillState,
        level: vello_common::fearless_simd::Level,
        t: Affine,
        target: Rect,
        canvas: Rect,
        x_adv_len: f64,
        y_adv_len: f64,
        max_calls: u64,
        budget: u64,
        samples_carry: u64,
        cancel: Option<crate::render::CancelToken>,
        bins: ScratchBins,
    }

    impl FillJob {
        fn run(self, scratch: &mut ScratchView<'_>) -> FillChunkResult {
            let FillJob {
                buf,
                range,
                peek,
                init,
                level,
                t,
                target,
                canvas,
                x_adv_len,
                y_adv_len,
                max_calls,
                budget,
                samples_carry,
                cancel,
                bins,
            } = self;
            const SCALAR_NEARLY_ZERO: f32 = 1.0 / 256.0;
            let chunk_start = range.start;
            let chunk_end = range.end;
            let data_end = chunk_end + usize::from(peek && chunk_end < buf.len());
            let chunk_len = chunk_end - chunk_start;
            let generator = &mut *scratch.generator;
            let (w, h) = (usize::from(generator.width()), usize::from(generator.height()));
            let strips = &mut *scratch.strips;
            let poly = &mut *scratch.path;
            let mut chunk = bins.take_fill_chunk();
            *strips = std::mem::take(&mut chunk.strips);
            strips.clear();
            strips.set_generation_mode(GenerationMode::Append);
            let mut ranges = std::mem::take(&mut chunk.ranges);
            ranges.clear();
            let mut fill_pixels = std::mem::take(&mut chunk.pixels);
            fill_pixels.clear();
            let mut fill_masks = std::mem::take(&mut chunk.masks);
            fill_masks.clear();
            let use_subpixel = w.saturating_mul(h) <= MAX_SUBPIXEL_UNION_PIXELS;
            let mut state = init;
            let mut any_fill = false;
            let mut committed = chunk_start;
            let mut stream_samples = 0u64;
            let mut committed_stream = 0u64;
            let mut account_units = 0u64;
            let mut fill_count = 0u64;
            let mut committed_account = 0u64;
            let src: &[u8] = &buf[..data_end];
            let [sx, sb, sc, sy, tx, ty] = t.as_coeffs();
            let axis_aligned = sb == 0.0 && sc == 0.0;
            let t_finite = t.is_finite();
            let tol = 1e-9 / x_adv_len.max(y_adv_len).max(1.0);
            let mut cursor = chunk_start;
            'items: loop {
                let mut p = cursor;
                let Some(first) = skip_trivia_at(src, &mut p) else {
                    break;
                };
                if !matches!(first, b'.' | b'+' | b'-' | b'0'..=b'9' | b'/') {
                    break;
                }
                let hot = if t_finite {
                    let mut cur = p;
                    let mut item: Option<FillState> = None;
                    let mut started = false;
                    let mut curved = false;
                    let mut rule = None;
                    let mut last = Point::ZERO;
                    let mut start = Point::ZERO;
                    let mut acc = FillPathAcc::new(generator.line_buf_mut(), t, axis_aligned);
                    acc.line_buf.clear();
                    'parse: loop {
                        let Some(op) = skip_trivia_at(src, &mut cur) else {
                            break;
                        };
                        match op {
                            b'/' if !started => {
                                if parse_cs_op_at(src, &mut cur, b"/DeviceRGB").is_some() {
                                    apply_color_op(item.get_or_insert(state), any_fill, ColorOp::Cs(3));
                                    continue;
                                }
                                if parse_cs_op_at(src, &mut cur, b"/DeviceGray").is_some() {
                                    apply_color_op(item.get_or_insert(state), any_fill, ColorOp::Cs(1));
                                    continue;
                                }
                                break;
                            }
                            b'f' | b'F' if started => {
                                if op == b'f'
                                    && src.get(cur + 1) == Some(&b'*')
                                    && src.get(cur + 2).is_some_and(|&b| is_pdf_space(b))
                                {
                                    rule = Some(Fill::EvenOdd);
                                    cur += 2;
                                } else if src.get(cur + 1).is_some_and(|&b| is_pdf_space(b)) {
                                    rule = Some(Fill::NonZero);
                                    cur += 1;
                                } else {
                                    break;
                                }
                                break;
                            }
                            b'h' if started => {
                                let Some(&after) = src.get(cur + 1) else {
                                    break;
                                };
                                if after != b' ' && after != b'\n' && !is_pdf_space(after) {
                                    break;
                                }
                                if !acc.last_is_close {
                                    acc.close_path();
                                    last = start;
                                }
                                cur += 2;
                            }
                            b'.' | b'+' | b'-' | b'0'..=b'9' => {
                                let mut r = cur;
                                let Some(v0) = parse_number_at(src, &mut r) else {
                                    break;
                                };
                                let Some(next1) = skip_space_at(src, &mut r) else {
                                    break;
                                };
                                let (mut nums, mut n, mut op_byte) =
                                    if matches!(next1, b'.' | b'+' | b'-' | b'0'..=b'9') {
                                        let Some(v1) = parse_number_at(src, &mut r) else {
                                            break;
                                        };
                                        let Some(op1) = skip_space_at(src, &mut r) else {
                                            break;
                                        };
                                        if op1 == b'l' || op1 == b'm' {
                                            if op1 == b'l' && !started {
                                                break;
                                            }
                                            let Some(&after) = src.get(r + 1) else {
                                                break;
                                            };
                                            if after != b' ' && after != b'\n' && !is_pdf_space(after) {
                                                break;
                                            }
                                            let a = Point::new(v0, v1);
                                            if op1 == b'l' {
                                                acc.line_to(a);
                                                last = a;
                                            } else {
                                                acc.move_to(a);
                                                start = a;
                                                last = a;
                                                started = true;
                                            }
                                            cur = r + 2;
                                            continue;
                                        }
                                        ([v0, v1, 0.0, 0.0, 0.0, 0.0], 2usize, op1)
                                    } else {
                                        ([v0, 0.0, 0.0, 0.0, 0.0, 0.0], 1usize, next1)
                                    };
                                while n < 6 && matches!(op_byte, b'.' | b'+' | b'-' | b'0'..=b'9') {
                                    let Some(v) = parse_number_at(src, &mut r) else {
                                        break;
                                    };
                                    nums[n] = v;
                                    n += 1;
                                    let Some(next) = skip_space_at(src, &mut r) else {
                                        break;
                                    };
                                    op_byte = next;
                                }
                                match (n, op_byte) {
                                    (3, b'r') if !started => {
                                        if src.get(r + 1) != Some(&b'g')
                                            || !src.get(r + 2).is_some_and(|&b| is_pdf_space(b))
                                        {
                                            break;
                                        }
                                        apply_color_op(
                                            item.get_or_insert(state),
                                            any_fill,
                                            ColorOp::Rgb {
                                                c: [
                                                    nums[0] as f32,
                                                    nums[1] as f32,
                                                    nums[2] as f32,
                                                ],
                                                sc: false,
                                            },
                                        );
                                        cur = r + 3;
                                    }
                                    (3, b's') if !started => {
                                        let cs = item.as_ref().map_or(state.cs, |it| it.cs);
                                        if cs != 3 {
                                            break;
                                        }
                                        let Some(after) = sc_op_len_at(src, r) else {
                                            break;
                                        };
                                        r += after;
                                        apply_color_op(
                                            item.get_or_insert(state),
                                            any_fill,
                                            ColorOp::Rgb {
                                                c: [
                                                    nums[0] as f32,
                                                    nums[1] as f32,
                                                    nums[2] as f32,
                                                ],
                                                sc: true,
                                            },
                                        );
                                        cur = r;
                                    }
                                    (1, b'g') if !started => {
                                        if !src.get(r + 1).is_some_and(|&b| is_pdf_space(b)) {
                                            break;
                                        }
                                        r += 1;
                                        apply_color_op(
                                            item.get_or_insert(state),
                                            any_fill,
                                            ColorOp::Gray {
                                                v: nums[0] as f32,
                                                sc: false,
                                            },
                                        );
                                        cur = r;
                                    }
                                    (1, b's') if !started => {
                                        let cs = item.as_ref().map_or(state.cs, |it| it.cs);
                                        if cs != 1 {
                                            break;
                                        }
                                        let Some(after) = sc_op_len_at(src, r) else {
                                            break;
                                        };
                                        r += after;
                                        apply_color_op(
                                            item.get_or_insert(state),
                                            any_fill,
                                            ColorOp::Gray {
                                                v: nums[0] as f32,
                                                sc: true,
                                            },
                                        );
                                        cur = r;
                                    }
                                    (4, b'v' | b'y') if started => {
                                        if !src.get(r + 1).is_some_and(|&b| is_pdf_space(b)) {
                                            break;
                                        }
                                        r += 1;
                                        let a = Point::new(nums[0], nums[1]);
                                        let b = Point::new(nums[2], nums[3]);
                                        let (p1, p2, p3) = if op_byte == b'v' {
                                            (last, a, b)
                                        } else {
                                            (a, b, b)
                                        };
                                        if is_straight_cubic(last, p1, p2, p3, tol) {
                                            acc.line_to(p3);
                                            last = p3;
                                            cur = r + 1;
                                        } else {
                                            curved = true;
                                            break 'parse;
                                        }
                                    }
                                    (6, b'c') if started => {
                                        if !src.get(r + 1).is_some_and(|&b| is_pdf_space(b)) {
                                            break;
                                        }
                                        r += 1;
                                        let a = Point::new(nums[0], nums[1]);
                                        let b = Point::new(nums[2], nums[3]);
                                        let c = Point::new(nums[4], nums[5]);
                                        if is_straight_cubic(last, a, b, c, tol) {
                                            acc.line_to(c);
                                            last = c;
                                            cur = r + 1;
                                        } else {
                                            curved = true;
                                            break 'parse;
                                        }
                                    }
                                    (4, b'r') => {
                                        if src.get(r + 1) != Some(&b'e')
                                            || !src.get(r + 2).is_some_and(|&b| is_pdf_space(b))
                                        {
                                            break;
                                        }
                                        r += 2;
                                        let a = Point::new(nums[0], nums[1]);
                                        let rect = Rect::new(a.x, a.y, a.x + nums[2], a.y + nums[3]);
                                        acc.rect(rect);
                                        start = a;
                                        last = a;
                                        started = true;
                                        cur = r;
                                    }
                                    _ => break,
                                }
                            }
                            _ => break,
                        }
                    }
                    if curved {
                        None
                    } else {
                        acc.finish_lines();
                        let b = acc.bbox_px();
                        let mut is_aa_rect = false;
                        if axis_aligned {
                            if acc.el_count == 5
                                && let Some(rect) = rect_from_head(&acc.head, b)
                            {
                                acc.rebuild_rect_lines(rect);
                                is_aa_rect = true;
                            } else if acc.el_count == 4
                                && let [(0, p0), (1, p1), (1, p2), (1, p3), _] = acc.head
                                && is_axis_rect_points([p0, p1, p2, p3, p0])
                            {
                                is_aa_rect = true;
                            }
                        }
                        let degenerate =
                            ((acc.max_x - acc.min_x) * x_adv_len) as f32 <= SCALAR_NEARLY_ZERO
                                || ((acc.max_y - acc.min_y) * y_adv_len) as f32
                                    <= SCALAR_NEARLY_ZERO;
                        let sub_rect = !degenerate && use_subpixel && is_aa_rect && is_subpixel_rect(b);
                        let tiny = if !degenerate
                            && !sub_rect
                            && acc.has_non_horiz
                            && let Some(rule) = rule
                        {
                            tiny_poly_alpha(
                                &acc.line_buf[..],
                                acc.dev_min_x as f32,
                                acc.dev_min_y as f32,
                                acc.dev_max_x as f32,
                                acc.dev_max_y as f32,
                                w,
                                h,
                                rule,
                            )
                        } else {
                            None
                        };
                        let fast_tile = if degenerate || sub_rect || tiny.is_some() {
                            None
                        } else if let Some(rule) = rule
                            && let Some((tx, ty)) = acc.single_tile(w, h)
                        {
                            Some((
                                tx,
                                ty,
                                vello_common::strip::render_single_tile_alpha(
                                    level,
                                    &acc.line_buf[..],
                                    tx,
                                    ty,
                                    rule,
                                    None,
                                ),
                            ))
                        } else {
                            None
                        };
                        Some((rule, cur, item, started, acc.el_count, b, degenerate, fast_tile, tiny, sub_rect))
                    }
                } else {
                    None
                };
                let (rule, cur, item, has_curve, el_count, b, degenerate, fast_tile, tiny, sub_rect) =
                    if let Some((rule, cur, item, started, el_count, b, degenerate, fast_tile, tiny, sub_rect)) =
                        hot
                    {
                        let Some(rule) = rule else {
                            break 'items;
                        };
                        if !started || el_count == 0 {
                            break 'items;
                        }
                        (rule, cur, item, false, el_count, b, degenerate, fast_tile, tiny, sub_rect)
                    } else {
                        let Some(curved_item) = parse_curved_fill_item(
                            src,
                            p,
                            state,
                            any_fill,
                            t,
                            poly,
                            generator.line_buf_mut(),
                        ) else {
                            break 'items;
                        };
                        let fast_bbox = curved_item.fast_bbox;
                        let b = if axis_aligned {
                            let x0 = fast_bbox.x0 * sx + tx;
                            let x1 = fast_bbox.x1 * sx + tx;
                            let y0 = fast_bbox.y0 * sy + ty;
                            let y1 = fast_bbox.y1 * sy + ty;
                            Rect::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1))
                        } else {
                            t.transform_rect_bbox(fast_bbox)
                        };
                        let degenerate = ((fast_bbox.width() * x_adv_len) as f32).abs()
                            <= SCALAR_NEARLY_ZERO
                            || ((fast_bbox.height() * y_adv_len) as f32).abs()
                                <= SCALAR_NEARLY_ZERO;
                        (
                            curved_item.rule,
                            curved_item.cur,
                            curved_item.item,
                            curved_item.has_curve,
                            curved_item.el_count,
                            b,
                            degenerate,
                            None,
                            None,
                            false,
                        )
                    };
                if el_count as u64 > max_calls {
                    break 'items;
                }
                if degenerate {
                    break 'items;
                }
                if account_units
                    .saturating_add(samples_carry.saturating_add(stream_samples) / 256)
                    > budget
                    || strips.alphas.len() >= 16 * 1024 * 1024
                    || (fill_count & 63 == 0
                        && cancel.as_ref().is_some_and(|c| c.is_cancelled()))
                {
                    break 'items;
                }
                stream_samples = stream_samples
                    .saturating_add(((el_count * size_of::<PathEl>()) / 4 + 1) as u64);
                if b.overlaps(target) {
                    if b.width() > 4. || b.height() > 4. {
                        account_units += el_count as u64;
                    }
                    stream_samples = stream_samples.saturating_add(clipped_area(b, canvas) as u64);
                    let rgba = item.as_ref().map_or(state.rgba, |it| it.rgba);
                    if sub_rect {
                        let px_end = fill_pixels.len() as u32;
                        let can_merge = ranges.last().is_some_and(|r| {
                            r.is_mask && r.px_end == px_end && r.color == rgba
                        });
                        let merge_start = if can_merge {
                            ranges.last().unwrap().from
                        } else {
                            fill_masks.len()
                        };
                        let from = fill_masks.len();
                        rect_subpixel_masks(b, target, w, h, |idx, m| {
                            push_sub_mask(&mut fill_masks, merge_start, idx, m);
                        });
                        let to = fill_masks.len();
                        if to > from {
                            if can_merge {
                                ranges.last_mut().unwrap().to = to;
                            } else {
                                ranges.push(FillRange {
                                    px_end,
                                    from,
                                    to,
                                    color: rgba,
                                    is_mask: true,
                                });
                            }
                        }
                    } else if let Some((ix, iy, a4)) = tiny {
                        let [cr, cg, cb, _] = rgba;
                        let base = iy * w + ix;
                        if a4[0] != 0 {
                            fill_pixels.push(FillPx { idx: base as u32, color: [cr, cg, cb, a4[0]] });
                        }
                        if a4[1] != 0 {
                            fill_pixels.push(FillPx { idx: (base + 1) as u32, color: [cr, cg, cb, a4[1]] });
                        }
                        if a4[2] != 0 {
                            fill_pixels.push(FillPx { idx: (base + w) as u32, color: [cr, cg, cb, a4[2]] });
                        }
                        if a4[3] != 0 {
                            fill_pixels.push(FillPx { idx: (base + w + 1) as u32, color: [cr, cg, cb, a4[3]] });
                        }
                    } else {
                    let from = strips.strips.len();
                    let alpha_from = strips.alphas.len();
                    let single_tile = if fast_tile.is_some() {
                        fast_tile
                    } else if !has_curve {
                        generator.generate_filled_from_lines(rule, None, &mut *strips, None)
                    } else {
                        generator.generate_filled_path_or_tile(
                            poly.iter().copied(),
                            rule,
                            t,
                            None,
                            &mut *strips,
                            None,
                        )
                    };
                    if let Some((tx, ty, tile_alphas)) = single_tile {
                        let x = usize::from(tx) * 4;
                        let y = usize::from(ty) * 4;
                        let end = (x + 4).min(w);
                        if x < w && y < h && end > x {
                            let rows = 4.min(h - y);
                            let row_base = y * w;
                            let [cr, cg, cb, _] = rgba;
                            for (ci, col_a) in tile_alphas[..(end - x) * 4].chunks_exact(4).enumerate() {
                                let a4 = u32::from_ne_bytes([col_a[0], col_a[1], col_a[2], col_a[3]]);
                                if a4 == 0 {
                                    continue;
                                }
                                let col = x + ci;
                                for (r, &a) in col_a[..rows].iter().enumerate() {
                                    if a != 0 {
                                        fill_pixels.push(FillPx {
                                            idx: (row_base + col + r * w) as u32,
                                            color: [cr, cg, cb, a],
                                        });
                                    }
                                }
                            }
                        }
                    } else {
                        compact_or_push_strips(
                            strips,
                            &mut fill_pixels,
                            &mut ranges,
                            from,
                            alpha_from,
                            rgba,
                            w,
                            h,
                        );
                    }
                    }
                }
                cursor = cur;
                committed = cur;
                if let Some(it) = item {
                    state = it;
                }
                any_fill = true;
                committed_stream = stream_samples;
                committed_account = account_units;
                fill_count += 1;
            }
            strips.set_generation_mode(GenerationMode::Replace);
            chunk.strips = std::mem::take(strips);
            chunk.ranges = ranges;
            chunk.pixels = fill_pixels;
            chunk.masks = fill_masks;
            FillChunkResult {
                consumed: committed - chunk_start,
                chunk_len,
                color_changed: state.color_changed,
                end_cs: state.cs,
                end_comp: state.raw_comp,
                end_rgba: state.rgba,
                stream_samples: committed_stream,
                account_units: committed_account,
                buf: chunk,
                needed_cs_before_set: state.needed_cs_before_set,
                color_set_before_first_fill: state.color_set_before_first_fill,
            }
        }
    }

    impl Surface<'_, '_> {
        fn with_fallback<R>(&mut self, f: impl FnOnce(&mut Renderer<'_>) -> R) -> Option<R> {
            if !self.valid {
                return None;
            }
            if self.fallback.is_none() {
                let (w, h) = (self.canvas.w as u16, self.canvas.h as u16);
                let copy_cost = (u64::from(w) * u64::from(h)) / 256;
                if self.fallback_flushes >= MAX_SEQ_FALLBACK_FLUSHES
                    || copy_cost > self.r.global.guard.left()
                {
                    self.valid = false;
                    return None;
                }
                self.gather(true);
                self.settle();
                let mut ctx = self.r.child_context(w, h);
                ctx.set_transform(Affine::IDENTITY);
                ctx.set_paint_transform(Affine::IDENTITY);
                ctx.set_paint(Image {
                    image: ImageSource::Pixmap(Arc::new(self.canvas.to_pixmap())),
                    sampler: ImageSampler {
                        quality: ImageQuality::Low,
                        ..Default::default()
                    },
                });
                ctx.fill_rect(&self.target);
                let mut open = Vec::new();
                let mut clip_bounds = Vec::new();
                let mut clip_is_layer = Vec::new();
                let clipped = self.clip;
                if let Some(clip) = clipped {
                    ctx.push_clip_rect(&clip);
                    open.push(false);
                    clip_bounds.push(clip);
                    clip_is_layer.push(false);
                }
                self.fallback = Some(Box::new(Fallback {
                    ctx,
                    clipped,
                    open,
                    groups: Vec::new(),
                    shape: 0,
                    clip_bounds,
                    clip_is_layer,
                    clip_layer_depth: 0,
                }));
            }
            let fb = self.fallback.as_mut().unwrap();
            let mut tracked = canvas::Tracked::with_open(&mut fb.ctx, std::mem::take(&mut fb.open));
            let res = {
                let mut sub = Renderer::new(&mut tracked, self.r.global);
                sub.theme = self.r.theme;
                sub.page_area = self.r.page_area;
                sub.page_extent = self.r.page_extent;
                sub.groups = std::mem::take(&mut fb.groups);
                sub.shape = fb.shape;
                sub.clip_bounds = std::mem::take(&mut fb.clip_bounds);
                sub.clip_is_layer = std::mem::take(&mut fb.clip_is_layer);
                sub.clip_layer_depth = fb.clip_layer_depth;
                let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                    let out = f(&mut sub);
                    sub.finish_strokes();
                    out
                }));
                fb.groups = sub.groups;
                fb.shape = sub.shape;
                fb.clip_bounds = sub.clip_bounds;
                fb.clip_is_layer = sub.clip_is_layer;
                fb.clip_layer_depth = sub.clip_layer_depth;
                res
            };
            fb.open = tracked.into_open();
            match res {
                Ok(out) => Some(out),
                Err(payload) => std::panic::resume_unwind(payload),
            }
        }

        fn flush_fallback(&mut self) {
            let Some(mut fb) = self.fallback.take() else {
                return;
            };
            let (w, h) = (self.canvas.w as u16, self.canvas.h as u16);
            let copy_cost = (u64::from(w) * u64::from(h)) / 256;
            if !self.r.global.guard.exceeded.get() {
                if copy_cost > self.r.global.guard.left() {
                    self.valid = false;
                    self.group_depth = 0;
                    return;
                }
                self.copy_units = self.copy_units.saturating_add(copy_cost);
                self.r.global.guard.account(copy_cost, 0);
            }
            let mut tracked = canvas::Tracked::with_open(&mut fb.ctx, fb.open);
            tracked.close_all();
            drop(tracked);
            fb.ctx.flush();
            let mut pix = Pixmap::new(w, h);
            fb.ctx.render(&mut pix, &mut vello_cpu::Resources::default());
            self.canvas.load_pixmap(&pix, fb.clipped);
            self.fallback_flushes += 1;
            self.group_depth = 0;
        }

        fn pop_clip_entry(&mut self) -> bool {
            match self.clip_stack.pop() {
                Some(ClipEntry::Rect(prev)) => {
                    self.clip = (prev != self.target).then_some(prev);
                    true
                }
                Some(ClipEntry::Mask { prev_clip, mask, backdrop, .. }) => {
                    self.canvas.flush_subpixel();
                    let bytes = mask.len() + backdrop.len() * size_of::<[u16; 3]>();
                    self.clip_bytes = self.clip_bytes.saturating_sub(bytes);
                    for (dst, (bg, &m)) in self.canvas.data.iter_mut().zip(backdrop.iter().zip(&mask)) {
                        match m {
                            0 => *dst = *bg,
                            255 => {}
                            _ => {
                                let a = u32::from(m);
                                let inv = 255 - a;
                                for c in 0..3 {
                                    dst[c] = ((u32::from(bg[c]) * inv + u32::from(dst[c]) * a + 127) / 255) as u16;
                                }
                            }
                        }
                    }
                    self.clip = (prev_clip != self.target).then_some(prev_clip);
                    true
                }
                None => false,
            }
        }

        fn finish_all(&mut self) {
            self.flush_fallback();
            self.gather(true);
            self.settle();
            while !self.clip_stack.is_empty() {
                self.pop_clip_entry();
            }
        }
    }

    impl<'a> Device<'a> for Surface<'_, '_> {
        fn draw_isolated(&mut self, form: &hayro_interpret::IsolatedForm<'_, 'a>) -> bool {
            if !self.valid || !self.mask.is_empty() {
                self.valid = false;
                return false;
            }
            self.with_fallback(|sub| sub.isolated(form)).unwrap_or(false)
        }
        fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
            if !self.valid {
                return;
            }
            if !self.mask.is_empty() {
                self.valid = match mode {
                    DrawMode::Stroke(s) => self.stroke_chunk(path, props.clone(), s),
                    _ => false,
                };
                if self.valid {
                    self.gather(true);
                    self.settle();
                    self.pool.trim_scratch();
                    self.bins.trim();
                    let color = solid(&props).unwrap();
                    for (idx, a) in self.mask.drain(..).enumerate() {
                        if a != 0 {
                            self.canvas.blend_index(idx, color, a);
                        }
                    }
                }
                return;
            }
            if self.group_depth > 0 {
                self.with_fallback(|sub| Device::draw_path(sub, path, props, mode));
                return;
            }
            if path.elements().len() as u64 > self.r.global.guard.max_calls {
                self.valid = false;
                return;
            }
            // Keep small paths in an already-open fallback context to avoid repeated
            // full-canvas round-trips between consecutive mixed operations.
            if self.fallback.is_some() && path.elements().len() <= 64 {
                self.with_fallback(|sub| Device::draw_path(sub, path, props, mode));
                return;
            }
            self.flush_fallback();
            if !self.path(path, &props, mode) {
                self.with_fallback(|sub| Device::draw_path(sub, path, props, mode));
            }
        }
        fn push_clip_rect(&mut self, rect: &Rect) {
            if !self.valid {
                return;
            }
            if self.group_depth > 0 {
                self.with_fallback(|sub| sub.push_clip_rect(rect));
                return;
            }
            // On whole pixels, as the canvas clips (crate::display::pixel_clip).
            let rect = crate::display::pixel_clip(Affine::IDENTITY, *rect).unwrap_or(rect.abs());
            let prev = self.effective_clip();
            let next = rect.intersect(prev);
            if next != prev {
                self.flush_fallback();
                self.gather(true);
                self.settle();
            }
            if !self.mask.is_empty() {
                self.valid = false;
                return;
            }
            self.clip_stack.push(ClipEntry::Rect(prev));
            self.clip = (next != self.target).then_some(next);
            self.r.global.guard.account(5, 0);
        }
        fn pop_clip(&mut self) {
            if !self.valid {
                return;
            }
            if self.group_depth > 0 {
                self.with_fallback(|sub| sub.pop_clip());
                return;
            }
            let noop_rect = matches!(self.clip_stack.last(), Some(ClipEntry::Rect(prev)) if *prev == self.effective_clip());
            if !noop_rect {
                self.flush_fallback();
                self.gather(true);
                self.settle();
            }
            if !self.mask.is_empty() {
                self.valid = false;
                return;
            }
            if !self.pop_clip_entry() {
                self.valid = false;
            }
        }
        fn push_clip_path(&mut self, clip_path: &ClipPath) {
            if !self.valid {
                return;
            }
            if self.group_depth > 0 {
                self.with_fallback(|sub| sub.push_clip_path(clip_path));
                return;
            }
            self.flush_fallback();
            self.gather(true);
            self.settle();
            if !self.mask.is_empty() {
                self.valid = false;
                return;
            }
            // Intersecting with an identical already-active clip is a no-op (C ∩ C = C);
            // skip snapshotting so re-clipping does not multiply its AA edge coverage.
            let duplicate = self.clip_stack.iter().any(|entry| match entry {
                ClipEntry::Mask { fill, path, .. } => {
                    *fill == clip_path.fill && path.elements() == clip_path.path.elements()
                }
                ClipEntry::Rect(_) => false,
            });
            if duplicate {
                let prev_clip = self.effective_clip();
                self.clip_stack.push(ClipEntry::Rect(prev_clip));
                self.r.global.guard.account(clip_path.path.elements().len() as u64 + 1, 0);
                return;
            }
            let (w, h) = (self.canvas.w, self.canvas.h);
            let pixels = w * h;
            let need = pixels.saturating_mul(1 + size_of::<[u16; 3]>());
            let mask_depth = self
                .clip_stack
                .iter()
                .filter(|e| matches!(e, ClipEntry::Mask { .. }))
                .count();
            let copy_cost = (pixels as u64) / 256;
            if self.clip_snapshots >= MAX_SEQ_CLIP_SNAPSHOTS
                || mask_depth >= 8
                || self.clip_bytes.saturating_add(need) > MAX_CLIP_SNAPSHOT_BYTES
                || copy_cost > self.r.global.guard.left()
            {
                self.valid = false;
                return;
            }
            self.clip_snapshots += 1;
            self.r.global.guard.account(clip_path.path.elements().len() as u64 + 1, 0);
            self.copy_units = self.copy_units.saturating_add(copy_cost);
            self.r.global.guard.stream(pixels);
            self.strips.clear();
            self.generator.generate_filled_path(
                clip_path.path.iter(),
                convert_fill_rule(clip_path.fill),
                Affine::IDENTITY,
                None,
                &mut self.strips,
                None,
            );
            let mut mask = vec![0u8; pixels];
            paint_strips_mask(&mut mask, w, h, &self.strips.strips, &self.strips.alphas, self.target);
            self.canvas.flush_subpixel();
            let backdrop = self.canvas.data.clone();
            let prev_clip = self.effective_clip();
            self.clip_bytes += need;
            self.clip_stack.push(ClipEntry::Mask {
                prev_clip,
                fill: clip_path.fill,
                path: clip_path.path.clone(),
                mask,
                backdrop,
            });
        }
        fn draw_image(&mut self, image: hayro_interpret::Image<'a, '_>, props: ImageDrawProps<'a>) {
            if !self.valid || !self.mask.is_empty() {
                self.valid = false;
                return;
            }
            self.with_fallback(|sub| Device::draw_image(sub, image, props));
        }
        fn push_transparency_group(&mut self, opacity: f32, mask: Option<SoftMask<'a>>, blend_mode: BlendMode) {
            if !self.valid || !self.mask.is_empty() {
                self.valid = false;
                return;
            }
            if self.with_fallback(|sub| sub.push_transparency_group(opacity, mask, blend_mode)).is_some() {
                self.group_depth += 1;
            }
        }
        fn push_group(
            &mut self,
            opacity: f32,
            mask: Option<SoftMask<'a>>,
            blend_mode: BlendMode,
            isolated: bool,
            knockout: bool,
        ) {
            if !self.valid || !self.mask.is_empty() {
                self.valid = false;
                return;
            }
            if self.with_fallback(|sub| sub.push_group(opacity, mask, blend_mode, isolated, knockout)).is_some() {
                self.group_depth += 1;
            }
        }
        fn knocks_out(&self) -> bool {
            self.fallback.as_ref().is_some_and(|fb| {
                fb.shape == 0 && fb.groups.last().is_some_and(|g| g.knockout)
            })
        }
        fn push_knockout_shape(&mut self) {
            if !self.valid || !self.mask.is_empty() {
                self.valid = false;
                return;
            }
            self.with_fallback(|sub| sub.push_knockout_shape());
        }
        fn pop_knockout_shape(&mut self) {
            if !self.valid || !self.mask.is_empty() {
                self.valid = false;
                return;
            }
            self.with_fallback(|sub| sub.pop_knockout_shape());
        }
        fn pop_transparency_group(&mut self) {
            if !self.valid || self.group_depth == 0 {
                self.valid = false;
                return;
            }
            self.with_fallback(|sub| sub.pop_transparency_group());
            self.group_depth -= 1;
        }
        fn draw_glyph_run(&mut self, glyph_run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
            if !self.valid || !self.mask.is_empty() {
                self.valid = false;
                return;
            }
            self.with_fallback(|sub| Device::draw_glyph_run(sub, glyph_run, props, mode));
        }
    }

    impl<'a> StreamDevice<'a> for Surface<'_, '_> {
        fn supported(&self) -> bool {
            self.valid
        }
        fn points(&mut self, ops: &mut TypedIter<'_>, props: DrawProps<'a>, stroke: &StrokeProps) {
            if self.group_depth > 0 {
                return;
            }
            let Some(color) = solid(&props) else {
                return;
            };
            let t = props.transform;
            let clip = self.effective_clip();
            let radius = if stroke.line_cap == kurbo::Cap::Round {
                let Some(r) = round_radius(t, stroke) else {
                    return;
                };
                Some(r)
            } else {
                None
            };
            self.flush_fallback();
            let workers = if self.split {
                self.split = false;
                self.pool.len()
            } else {
                1
            };
            self.gather(true);
            self.settle();
            let count = dots(ops, &mut self.canvas, &self.pool, workers, t, clip, color, radius);
            self.r.global.guard.stream(count * (size_of::<PathEl>() / 2 + 1));
        }
        fn short_strokes(
            &mut self,
            ops: &mut TypedIter<'_>,
            props: DrawProps<'a>,
            s: &StrokeProps,
        ) -> (usize, Point, Point) {
            if !self.valid || self.group_depth > 0 || !s.dash_array.is_empty() || !self.mask.is_empty() {
                return (0, Point::ZERO, Point::ZERO);
            }
            let Some(color) = solid(&props) else {
                return (0, Point::ZERO, Point::ZERO);
            };
            self.flush_fallback();
            let t = props.transform;
            let clip = self.effective_clip();
            if clip.x1 <= clip.x0 || clip.y1 <= clip.y0 {
                return (0, Point::ZERO, Point::ZERO);
            }
            let all = ops.remaining_data();
            if all.is_empty() {
                return (0, Point::ZERO, Point::ZERO);
            }
            let probe_len = all.len().min(4096);
            let mut probe_iter = TypedIter::new(&all[..probe_len]);
            let (probe_count, _) = probe_iter.stroke_segments(|_, _, _, _| true);
            if probe_count == 0 {
                return (0, Point::ZERO, Point::ZERO);
            }
            let probe_consumed = probe_iter.offset();
            let window = if probe_consumed + 256 < probe_len {
                all.len().min(probe_consumed + 256)
            } else {
                all.len().min(64 * 1024)
            };
            let data = &all[..window];
            self.gather(true);
            self.settle();
            let guard = &self.r.global.guard;
            guard.check_cancelled();
            let (w, h) = (self.canvas.w, self.canvas.h);
            let stroke = self.r.stroke_spec(s, false).stroke(&t);
            let analytic_r = analytic_stroke_radius(t, s);
            let mut chunks = std::mem::take(&mut self.chunks);
            split_range_into(0..data.len(), 16 * 1024, &mut chunks, |pos, limit, end| {
                let mut i = pos;
                while i < limit {
                    if data[i] == b'S'
                        && i > 0
                        && is_pdf_space(data[i - 1])
                        && i + 1 < end
                        && is_pdf_space(data[i + 1])
                    {
                        return Some(i + 2);
                    }
                    i += 1;
                }
                None
            });
            if chunks.is_empty() {
                self.chunks = chunks;
                return (0, Point::ZERO, Point::ZERO);
            }
            let starts: Arc<Vec<usize>> = Arc::new(chunks.iter().map(|r| r.start).collect());
            let chunk_bytes: Arc<Vec<Arc<Vec<u8>>>> = Arc::new(
                chunks
                    .iter()
                    .map(|r| Arc::new(data[r.clone()].to_vec()))
                    .collect(),
            );
            let num_chunks = chunks.len();
            let ranges = Arc::new(chunks);
            let level = self.r.ctx.render_settings().level;
            let config = ScratchConfig { width: w as u16, height: h as u16, level };
            let budget = guard.left();
            let samples_carry = guard.samples.get();
            let cancel = guard.cancel.clone();
            let job_al = analytic_r;
            let job_cap = s.line_cap;
            let job_bins = self.bins.clone();
            let run_chunk = move |idx: usize, scratch: &mut ScratchView<'_>| {
                let job = ShortJob {
                    bytes: Arc::clone(&chunk_bytes[idx]),
                    t,
                    stroke: stroke.clone(),
                    cap: job_cap,
                    analytic_r: job_al,
                    clip,
                    w,
                    h,
                    budget,
                    samples_carry,
                    cancel: cancel.clone(),
                    bins: job_bins.clone(),
                };
                job.run(scratch)
            };
            let mut contiguous = true;
            let mut total_count = 0usize;
            let mut last_start = Point::ZERO;
            let mut last_end = Point::ZERO;
            let mut total_consumed = 0usize;
            let Self { pool, canvas, generator, strips, scratch_path, bins, chunks: chunk_buf, .. } = self;
            let mut main = ScratchView { generator, strips, path: scratch_path };
            let mut commit_chunk = |idx: usize, res: ShortSegmentResult| -> bool {
                let ShortSegmentResult {
                    consumed,
                    chunk_len,
                    count,
                    last_start: ls,
                    last_end: le,
                    stream_samples,
                    account_units,
                    buf,
                } = res;
                if !contiguous {
                    bins.put_short_chunk(buf);
                    return false;
                }
                if consumed == 0 {
                    bins.put_short_chunk(buf);
                    contiguous = false;
                    return false;
                }
                guard.check_cancelled();
                guard.stream_u64(stream_samples);
                if account_units > 0 {
                    guard.account(account_units, 0);
                }
                paint_short_ops(canvas, &buf, color, clip);
                total_count += count;
                if count > 0 {
                    last_start = ls;
                    last_end = le;
                }
                total_consumed = starts[idx] + consumed;
                bins.put_short_chunk(buf);
                let full = consumed + 1 >= chunk_len;
                contiguous = full;
                full
            };
            let _ = pool.run_batch(config, num_chunks, run_chunk, &mut main, &mut commit_chunk);
            *chunk_buf = Arc::try_unwrap(ranges).unwrap_or_default();
            if total_consumed > 0 {
                ops.advance(total_consumed);
            }
            (total_count, last_start, last_end)
        }
        fn stroke_chunk(&mut self, path: &BezPath, props: DrawProps<'a>, s: &StrokeProps) -> bool {
            if self.group_depth > 0 || solid(&props).is_none() {
                return false;
            }
            self.flush_fallback();
            let t = props.transform;
            let clip = self.effective_clip();
            if clip.x1 <= clip.x0 || clip.y1 <= clip.y0 {
                return true;
            }
            let stroke = self.r.stroke_spec(s, false).stroke(&t);
            let extent = stroke.width
                * 0.5
                * if stroke.join == kurbo::Join::Miter {
                    stroke.miter_limit.max(2.)
                } else {
                    2.
                };
            let guard = &self.r.global.guard;
            guard.check_cancelled();
            let (w, h) = (self.canvas.w, self.canvas.h);
            let mask_size = if self.mask.is_empty() { w * h } else { 0 };

            // Never hand the stroker a path with unbounded tile expansion.
            // In particular a page-spanning compound fill must reach the
            // ordinary band renderer, not be expanded as a speculative stroke.
            // Accumulate coverage rather than painting subpaths separately:
            // an undashed stroke has nonnegative winding, and overlapping
            // parts of one stroke must not darken antialiased pixels twice.
            let mut visible = Vec::new();
            let mut cost = 0u64;
            for sub in path.subpaths() {
                // Open subpaths can have lone coincident endpoints. Their
                // cap rules differ from the special case of a single point.
                if !matches!(sub.last(), Some(PathEl::ClosePath)) {
                    return false;
                }
                if subpath_all_at_start(sub) {
                    if s.line_cap != kurbo::Cap::Round {
                        continue;
                    }
                    return false;
                }
                let b = t.transform_rect_bbox(sub.bounding_box().inflate(extent, extent));
                if !b.overlaps(clip) {
                    continue;
                }
                if !b.is_finite() {
                    return false;
                }
                let area = clipped_area(b, self.target) as u64;
                cost = cost.saturating_add(area.saturating_mul(sub.len() as u64));
                if cost > guard.budget {
                    return false;
                }
                visible.push(sub);
            }
            // This may still turn out to be a fill, a clip or an unpainted
            // path. Never trip the shared guard on speculative stroke work:
            // let the regular interpreter charge the actual operation.
            let samples = size_of_val(path.elements()) / 4 + 1 + mask_size;
            if (guard.samples.get() + samples as u64) / 256 + cost / 256 > guard.left() {
                return false;
            }
            guard.stream(samples);
            guard.account(cost / 256, 0);
            if mask_size != 0 {
                self.mask.resize(mask_size, 0);
            }
            if visible.is_empty() {
                return true;
            }
            let level = self.r.ctx.render_settings().level;
            let workers = self.pool.len().min(visible.len().div_ceil(256));
            if workers == 1 {
                self.scratch_path.clear();
                for sub in &visible {
                    self.scratch_path.extend_from_slice(sub);
                }
                self.strips.clear();
                if !generate_stroked_bevel(
                    &mut self.generator,
                    &self.scratch_path,
                    &stroke,
                    t,
                    &mut self.strips,
                ) {
                    self.generator.generate_stroked_path(
                        self.scratch_path.iter().copied(),
                        &stroke,
                        t,
                        None,
                        &mut self.strips,
                        None,
                    );
                }
                self.apply([0; 4]);
                return true;
            }
            let stride = visible.len().div_ceil(workers);
            let config = ScratchConfig { width: w as u16, height: h as u16, level };
            let bins = self.bins.clone();
            // One chunk per worker: drain only when every worker is busy, one at a time.
            for subs in visible.chunks(stride) {
                while self.coverage.len() >= self.pool.len() {
                    if let Ok(chunk) = self.coverage.remove(0).recv() {
                        if self.mask.is_empty() {
                            self.settle();
                            paint_strips_pixels(&mut self.canvas, &chunk.strips.strips, &chunk.strips.alphas, [0; 4], clip);
                        } else {
                            paint_strips_mask(&mut self.mask, w, h, &chunk.strips.strips, &chunk.strips.alphas, clip);
                        }
                        self.bins.put_fill_chunk(chunk);
                    }
                }
                let total: usize = subs.iter().map(|s| s.len()).sum();
                let mut path = Vec::with_capacity(total);
                for s in subs {
                    path.extend_from_slice(s);
                }
                let stroke = stroke.clone();
                let bins = bins.clone();
                self.coverage.push(self.pool.submit(move |scratch| {
                    scratch.prepare(config);
                    let ScratchView { generator, .. } = scratch.view();
                    let mut chunk = bins.take_fill_chunk();
                    let strips = &mut chunk.strips;
                    strips.clear();
                    strips.set_generation_mode(GenerationMode::Replace);
                    if !generate_stroked_bevel(generator, &path, &stroke, t, strips) {
                        generator.generate_stroked_path(path, &stroke, t, None, strips, None);
                    }
                    chunk
                }));
            }
            // Keep reading while the workers rasterise: the mask only has to be complete
            // when the stroke paints.
            self.gather(false);
            true
        }
        fn stroke_bytes(
            &mut self,
            buf: &Arc<Vec<u8>>,
            range: std::ops::Range<usize>,
            props: DrawProps<'a>,
            s: &StrokeProps,
        ) -> Option<(usize, Point, Point)> {
            if !cfg!(feature = "threads") || self.pool.len() < 2 {
                return Some((0, Point::ZERO, Point::ZERO));
            }
            if solid(&props).is_none() {
                return Some((0, Point::ZERO, Point::ZERO));
            }
            let t = props.transform;
            let clip = self.effective_clip();
            if clip.x1 <= clip.x0 || clip.y1 <= clip.y0 {
                return Some((0, Point::ZERO, Point::ZERO));
            }
            let stroke = self.r.stroke_spec(s, false).stroke(&t);
            let extent = stroke.width
                * 0.5
                * if stroke.join == kurbo::Join::Miter {
                    stroke.miter_limit.max(2.)
                } else {
                    2.
                };
            let guard = &self.r.global.guard;
            guard.check_cancelled();
            let (w, h) = (self.canvas.w, self.canvas.h);
            self.gather(true);
            self.settle();
            let parent_end = range.end;
            let bytes = buf.as_slice();
            let mut chunks = std::mem::take(&mut self.chunks);
            split_range_into(range, 32 * 1024, &mut chunks, |pos, limit, end| {
                let mut i = pos;
                while i < limit {
                    let b = bytes[i];
                    if b == b'h'
                        && i > 0
                        && is_pdf_space(bytes[i - 1])
                        && i + 1 < end
                        && is_pdf_space(bytes[i + 1])
                    {
                        return Some(i + 1);
                    }
                    if b == b'r'
                        && i > 0
                        && bytes.get(i + 1) == Some(&b'e')
                        && is_pdf_space(bytes[i - 1])
                        && i + 2 < end
                        && is_pdf_space(bytes[i + 2])
                    {
                        return Some(i + 2);
                    }
                    i += 1;
                }
                None
            });
            if chunks.is_empty() {
                self.chunks = chunks;
                return Some((0, Point::ZERO, Point::ZERO));
            }
            let level = self.r.ctx.render_settings().level;
            let budget = guard.budget;
            let config = ScratchConfig { width: w as u16, height: h as u16, level };
            let chunks = Arc::new(chunks);
            let num_chunks = chunks.len();
            let job_buf = Arc::clone(buf);
            let job_stroke = stroke.clone();
            let job_line_cap = s.line_cap;
            let job_bins = self.bins.clone();
            let canvas = self.target;
            let job_chunks = Arc::clone(&chunks);
            let run_chunk = move |idx: usize, scratch: &mut ScratchView<'_>| {
                let range = job_chunks[idx].clone();
                let peek = range.end < parent_end;
                let job = StrokeJob {
                    buf: Arc::clone(&job_buf),
                    range,
                    peek,
                    stroke: job_stroke.clone(),
                    line_cap: job_line_cap,
                    t,
                    target: clip,
                    canvas,
                    extent,
                    budget,
                };
                job.run(scratch, &job_bins)
            };
            let mut contiguous = true;
            let mut failed = false;
            let mut total_consumed = 0usize;
            let mut last_start = Point::ZERO;
            let mut last_pt = Point::ZERO;
            let Self { pool, canvas, mask, generator, strips, scratch_path, bins, chunks: chunk_buf, .. } = self;
            let mut main = ScratchView { generator, strips, path: scratch_path };
            let mut commit_chunk = |_: usize, res: StrokeChunkResult| -> bool {
                let StrokeChunkResult {
                    consumed,
                    chunk_len,
                    els,
                    cost,
                    invalid,
                    sub_start,
                    last_pt: pt,
                    buf,
                } = res;
                if !contiguous {
                    bins.put_fill_chunk(buf);
                    return false;
                }
                if invalid {
                    bins.put_fill_chunk(buf);
                    failed = true;
                    contiguous = false;
                    return false;
                }
                if consumed > 0 {
                    let mask_size = if mask.is_empty() {
                        w * h
                    } else {
                        0
                    };
                    let samples = els * size_of::<PathEl>() / 4 + 1 + mask_size;
                    if (guard.samples.get() + samples as u64) / 256 + cost / 256 > guard.left() {
                        bins.put_fill_chunk(buf);
                        failed = true;
                        contiguous = false;
                        return false;
                    }
                    guard.stream(samples);
                    guard.account(cost / 256, 0);
                    if mask_size != 0 {
                        mask.resize(mask_size, 0);
                    }
                    if !buf.pixels.is_empty() && !mask.is_empty() {
                        if clip_integral(clip)
                            && clip.x0 <= 0.0
                            && clip.y0 <= 0.0
                            && clip.x1 >= w as f64
                            && clip.y1 >= h as f64
                        {
                            for px in &buf.pixels {
                                let i = px.idx as usize;
                                mask[i] = mask[i].saturating_add(px.color[3]);
                            }
                        } else {
                            let integral = clip_integral(clip);
                            let cx0 = clip.x0.floor().max(0.0) as usize;
                            let cx1 = clip.x1.ceil().min(w as f64) as usize;
                            let cy0 = clip.y0.floor().max(0.0) as usize;
                            let cy1 = clip.y1.ceil().min(h as f64) as usize;
                            for px in &buf.pixels {
                                let i = px.idx as usize;
                                let row = i / w;
                                let col = i - row * w;
                                if col >= cx0 && col < cx1 && row >= cy0 && row < cy1 {
                                    let a = if integral {
                                        px.color[3]
                                    } else {
                                        (f32::from(px.color[3]) * clip_pixel_weight(col, row, clip) + 0.5) as u8
                                    };
                                    mask[i] = mask[i].saturating_add(a);
                                }
                            }
                        }
                    }
                    if !buf.strips.strips.is_empty() {
                        if mask.is_empty() {
                            paint_strips_pixels(canvas, &buf.strips.strips, &buf.strips.alphas, [0; 4], clip);
                        } else {
                            paint_strips_mask(mask, w, h, &buf.strips.strips, &buf.strips.alphas, clip);
                        }
                    }
                    total_consumed += consumed;
                    last_start = sub_start;
                    last_pt = pt;
                }
                bins.put_fill_chunk(buf);
                contiguous = consumed == chunk_len;
                contiguous
            };
            let _ = pool.run_batch(config, num_chunks, run_chunk, &mut main, &mut commit_chunk);
            *chunk_buf = Arc::try_unwrap(chunks).unwrap_or_default();
            if failed {
                return None;
            }
            Some((total_consumed, last_start, last_pt))
        }
        fn fill_bytes(
            &mut self,
            buf: &Arc<Vec<u8>>,
            range: std::ops::Range<usize>,
            initial_color: Color,
            initial_cs: u8,
            t: Affine,
            x_adv_len: f64,
            y_adv_len: f64,
        ) -> Option<FillBytesResult> {
            if self.group_depth > 0 || !self.mask.is_empty() {
                return None;
            }
            self.flush_fallback();
            let clip = self.effective_clip();
            if clip.x1 <= clip.x0 || clip.y1 <= clip.y0 {
                return Some(FillBytesResult {
                    consumed: 0,
                    color_changed: false,
                    end_cs: initial_cs,
                    end_components: [0.0; 3],
                    end_rgba: initial_color,
                });
            }
            self.gather(true);
            self.settle();
            let guard = &self.r.global.guard;
            guard.check_cancelled();
            let (w, h) = (self.canvas.w, self.canvas.h);
            let parent_end = range.end;
            let bytes = buf.as_slice();
            let mut chunks = std::mem::take(&mut self.chunks);
            split_range_into(range, 32 * 1024, &mut chunks, |pos, limit, end| {
                let mut i = pos;
                while i < limit {
                    let b = bytes[i];
                    if (b == b'f' || b == b'F') && i > 0 && is_pdf_space(bytes[i - 1]) {
                        if b == b'f'
                            && bytes.get(i + 1) == Some(&b'*')
                            && i + 2 < end
                            && is_pdf_space(bytes[i + 2])
                        {
                            return Some(i + 2);
                        }
                        if i + 1 < end && is_pdf_space(bytes[i + 1]) {
                            return Some(i + 1);
                        }
                    }
                    i += 1;
                }
                None
            });
            if chunks.is_empty() {
                self.chunks = chunks;
                return Some(FillBytesResult {
                    consumed: 0,
                    color_changed: false,
                    end_cs: initial_cs,
                    end_components: [0.0; 3],
                    end_rgba: initial_color,
                });
            }
            let init = FillState {
                cs: initial_cs,
                raw_comp: [0.0; 3],
                rgba: initial_color,
                color_changed: false,
                cs_set_in_chunk: false,
                color_set_before_first_fill: false,
                needed_cs_before_set: false,
            };
            let level = self.r.ctx.render_settings().level;
            let max_calls = guard.max_calls;
            let budget = guard.left();
            let samples_carry = guard.samples.get();
            let cancel = guard.cancel.clone();
            let config = ScratchConfig { width: w as u16, height: h as u16, level };
            let chunks = Arc::new(chunks);
            let num_chunks = chunks.len();
            let job_buf = Arc::clone(buf);
            let job_bins = self.bins.clone();
            let canvas = self.target;
            let job_chunks = Arc::clone(&chunks);
            let run_chunk = move |idx: usize, scratch: &mut ScratchView<'_>| {
                let range = job_chunks[idx].clone();
                let peek = range.end < parent_end;
                let job = FillJob {
                    buf: Arc::clone(&job_buf),
                    range,
                    peek,
                    init,
                    level,
                    t,
                    target: clip,
                    canvas,
                    x_adv_len,
                    y_adv_len,
                    max_calls,
                    budget,
                    samples_carry,
                    cancel: cancel.clone(),
                    bins: job_bins.clone(),
                };
                job.run(scratch)
            };
            let mut contiguous = true;
            let mut out_color_changed = false;
            let mut out_cs = initial_cs;
            let mut out_comp = [0.0f32; 3];
            let mut out_rgba = initial_color;
            let mut prev_rgba = initial_color;
            let mut prev_cs = initial_cs;
            let mut total_consumed = 0usize;
            let Self { pool, canvas, generator, strips, scratch_path, bins, chunks: chunk_buf, .. } = self;
            let mut main = ScratchView { generator, strips, path: scratch_path };
            let mut commit_chunk = |k: usize, res: FillChunkResult| -> bool {
                let FillChunkResult {
                    consumed,
                    chunk_len,
                    color_changed,
                    end_cs,
                    end_comp,
                    end_rgba,
                    stream_samples,
                    account_units,
                    buf,
                    needed_cs_before_set,
                    color_set_before_first_fill,
                } = res;
                if !contiguous {
                    bins.put_fill_chunk(buf);
                    return false;
                }
                if k > 0 && consumed > 0 {
                    let valid = color_set_before_first_fill
                        || (!needed_cs_before_set
                            && prev_rgba == initial_color
                            && prev_cs == initial_cs);
                    if !valid {
                        bins.put_fill_chunk(buf);
                        contiguous = false;
                        return false;
                    }
                }
                if consumed > 0 {
                    guard.check_cancelled();
                    guard.stream_u64(stream_samples);
                    if account_units > 0 {
                        guard.account(account_units, 0);
                    }
                    let mut px_cursor = 0usize;
                    for &r in &buf.ranges {
                        let end = r.px_end as usize;
                        if end > px_cursor {
                            paint_fill_pixels(canvas, &buf.pixels[px_cursor..end], clip);
                            px_cursor = end;
                        }
                        if r.is_mask {
                            for &(idx, m) in &buf.masks[r.from..r.to] {
                                canvas.or_subpixel(idx as usize, r.color, m);
                            }
                        } else {
                            paint_strips_pixels(canvas, &buf.strips.strips[r.from..r.to], &buf.strips.alphas, r.color, clip);
                        }
                    }
                    if px_cursor < buf.pixels.len() {
                        paint_fill_pixels(canvas, &buf.pixels[px_cursor..], clip);
                    }
                    total_consumed += consumed;
                    if color_changed {
                        out_color_changed = true;
                        out_cs = end_cs;
                        out_comp = end_comp;
                        out_rgba = end_rgba;
                        prev_rgba = end_rgba;
                        prev_cs = end_cs;
                    }
                }
                bins.put_fill_chunk(buf);
                contiguous = consumed == chunk_len;
                contiguous
            };
            let _ = pool.run_batch(config, num_chunks, run_chunk, &mut main, &mut commit_chunk);
            *chunk_buf = Arc::try_unwrap(chunks).unwrap_or_default();
            Some(FillBytesResult {
                consumed: total_consumed,
                color_changed: out_color_changed,
                end_cs: out_cs,
                end_components: out_comp,
                end_rgba: out_rgba,
            })
        }
        fn blank_text_bytes(
            &mut self,
            buf: &Arc<Vec<u8>>,
            range: std::ops::Range<usize>,
            font: &[u8],
            runs: &[(u32, [u64; 4], [u64; 4])],
        ) -> Option<(usize, f32, [f64; 6])> {
            if !cfg!(feature = "threads") || self.pool.len() < 2 {
                return None;
            }
            let guard = &self.r.global.guard;
            guard.check_cancelled();
            let parent_end = range.end;
            let bytes = buf.as_slice();
            let probe_end = (range.start + 512).min(parent_end);
            content::skip_blank_positioned_texts_slice(&bytes[range.start..probe_end], font, runs)?;
            let mut chunks = std::mem::take(&mut self.chunks);
            split_range_into(range, 32 * 1024, &mut chunks, |pos, limit, end| {
                let mut i = pos;
                while i < limit {
                    if bytes[i] == b'E'
                        && i > 0
                        && is_pdf_space(bytes[i - 1])
                        && bytes.get(i + 1) == Some(&b'T')
                        && i + 2 < end
                        && is_pdf_space(bytes[i + 2])
                    {
                        return Some(i + 2);
                    }
                    i += 1;
                }
                None
            });
            if chunks.is_empty() {
                self.chunks = chunks;
                return None;
            }
            let (w, h) = (self.canvas.w, self.canvas.h);
            let level = self.r.ctx.render_settings().level;
            let config = ScratchConfig { width: w as u16, height: h as u16, level };
            let chunks = Arc::new(chunks);
            let num_chunks = chunks.len();
            let job_buf = Arc::clone(buf);
            let job_font: Arc<[u8]> = Arc::from(font);
            let job_runs: Arc<[(u32, [u64; 4], [u64; 4])]> = Arc::from(runs);
            let job_chunks = Arc::clone(&chunks);
            let run_chunk = move |idx: usize, _scratch: &mut ScratchView<'_>| {
                let chunk = job_chunks[idx].clone();
                let data_end = chunk.end + usize::from(chunk.end < parent_end);
                let res = content::skip_blank_positioned_texts_slice(
                    &job_buf[chunk.start..data_end],
                    &job_font,
                    &job_runs,
                );
                let (consumed, last_size, last_matrix) = res.unwrap_or((0, 0.0, [0.0; 6]));
                BlankTextResult {
                    consumed,
                    chunk_len: chunk.end - chunk.start,
                    last_size,
                    last_matrix,
                }
            };
            let mut total_consumed = 0usize;
            let mut last_size = 0.0f32;
            let mut last_matrix = [0.0; 6];
            let Self { pool, generator, strips, scratch_path, chunks: chunk_buf, .. } = self;
            let mut main = ScratchView { generator, strips, path: scratch_path };
            let mut commit_chunk = |_: usize, res: BlankTextResult| -> bool {
                let BlankTextResult { consumed, chunk_len, last_size: size, last_matrix: matrix } = res;
                if consumed > 0 {
                    total_consumed += consumed;
                    last_size = size;
                    last_matrix = matrix;
                }
                consumed == chunk_len
            };
            let _ = pool.run_batch(config, num_chunks, run_chunk, &mut main, &mut commit_chunk);
            *chunk_buf = Arc::try_unwrap(chunks).unwrap_or_default();
            (total_consumed > 0).then_some((total_consumed, last_size, last_matrix))
        }
        fn visible_text_bytes(
            &mut self,
            buf: &Arc<Vec<u8>>,
            range: std::ops::Range<usize>,
            font: &[u8],
            letters: &[Option<(u128, Affine, f32)>],
            blank_runs: &[(u32, [u64; 4], [u64; 4])],
            transform: Affine,
            color: [u8; 4],
        ) -> Option<(usize, f32, Affine, Affine)> {
            if !self.valid {
                return None;
            }
            if !cfg!(feature = "threads")
                || self.pool.len() < 2
                || self.group_depth > 0
                || self.clip.is_some()
                || !self.mask.is_empty()
                || !self.r.global.hinting
                || color[3] != 255
                || !transform.is_finite()
            {
                return None;
            }
            self.flush_fallback();
            let regular = |b: u8| {
                !matches!(
                    b,
                    0x00 | b'\t' | b'\n' | 0x0c | b'\r' | b' ' | b'(' | b')' | b'<' | b'>' | b'[' | b']' | b'{' | b'}' | b'/' | b'%'
                )
            };
            if font.contains(&b'#') || !font.iter().all(|&b| regular(b)) {
                return None;
            }
            let guard = &self.r.global.guard;
            guard.check_cancelled();
            let (w, h) = (self.canvas.w, self.canvas.h);
            let parent_end = range.end;
            let bytes = buf.as_slice();
            // Probe the first block directly against `letters`/`stamps` BEFORE
            // snapshotting all 256 glyphs or waking the worker pool.
            let probe_end = (range.start + 512).min(parent_end);
            let Some((_, psize, pmatrix, ptext)) =
                content::parse_positioned_text_slice(&bytes[range.start..probe_end], font)
            else {
                return None;
            };
            if ptext.is_empty() {
                return None;
            }
            {
                let temp = Affine::new([f64::from(psize), 0.0, 0.0, f64::from(psize), 0.0, 0.0]);
                let unit_scale = Affine::scale(1. / f64::from(hayro_interpret::hayro_font::UNITS_PER_EM));
                let mut tm = Affine::new(pmatrix);
                let psize_bits = psize.to_bits();
                let plin_bits = [
                    pmatrix[0].to_bits(),
                    pmatrix[1].to_bits(),
                    pmatrix[2].to_bits(),
                    pmatrix[3].to_bits(),
                ];
                for &b in ptext {
                    let code = usize::from(b);
                    let (lid, fit, width) = letters.get(code).copied().flatten()?;
                    let stamp = self.stamps.get(code)?.as_ref()?;
                    let (sid, linear, bounds, phases) = stamp.snapshot();
                    if sid != lid {
                        return None;
                    }
                    let t = transform * ((tm * temp) * unit_scale * fit);
                    if !t.is_finite() {
                        return None;
                    }
                    let [a, bc, c, d, e, f] = t.as_coeffs();
                    if [a, bc, c, d] != linear {
                        return None;
                    }
                    if !(bounds.x1 + e <= 0.
                        || bounds.y1 + f <= 0.
                        || bounds.x0 + e >= w as f64
                        || bounds.y0 + f >= h as f64)
                    {
                        let phase = ((e * 4.).round() as i64).rem_euclid(4) as usize;
                        match phases[phase] {
                            2 => {}
                            1 if phases != [1, 1, 1, 1]
                                || is_blank_marked(blank_runs, psize_bits, plin_bits, b) => {}
                            _ => return None,
                        }
                    }
                    let dx = (width / hayro_interpret::hayro_font::UNITS_PER_EM * psize) * 1.0_f32;
                    tm *= Affine::translate((f64::from(dx), 0.));
                }
            }
            let snap_arr: [Option<GlyphSnap>; 256] = std::array::from_fn(|code| {
                let (lid, fit, width) = letters.get(code).copied().flatten()?;
                let stamp = self.stamps.get(code)?.as_ref()?;
                let (sid, linear, bounds, phases) = stamp.snapshot();
                if sid != lid {
                    return None;
                }
                Some(GlyphSnap { fit, width, linear, bounds, phases })
            });
            let snaps: Arc<[Option<GlyphSnap>; 256]> = Arc::new(snap_arr);
            self.settle();
            let mut chunks = std::mem::take(&mut self.chunks);
            split_range_into(range, 32 * 1024, &mut chunks, |pos, limit, end| {
                let mut i = pos;
                while i < limit {
                    if bytes[i] == b'E'
                        && i > 0
                        && is_pdf_space(bytes[i - 1])
                        && bytes.get(i + 1) == Some(&b'T')
                        && i + 2 < end
                        && is_pdf_space(bytes[i + 2])
                    {
                        return Some(i + 2);
                    }
                    i += 1;
                }
                None
            });
            if chunks.is_empty() {
                self.chunks = chunks;
                return None;
            }
            let level = self.r.ctx.render_settings().level;
            let config = ScratchConfig { width: w as u16, height: h as u16, level };
            let chunks = Arc::new(chunks);
            let num_chunks = chunks.len();
            let job_buf = Arc::clone(buf);
            let job_font: Arc<[u8]> = Arc::from(font);
            let job_snaps = Arc::clone(&snaps);
            let job_blank_runs: Arc<[(u32, [u64; 4], [u64; 4])]> = Arc::from(blank_runs);
            let job_bins = self.bins.clone();
            let job_chunks = Arc::clone(&chunks);
            let run_chunk = move |idx: usize, _scratch: &mut ScratchView<'_>| {
                let range = job_chunks[idx].clone();
                let data_end = range.end + usize::from(range.end < parent_end);
                let src = &job_buf[range.start..data_end];
                let mut cur = 0usize;
                let mut committed = 0usize;
                let mut glyph_count = 0usize;
                let mut placements = job_bins.take_placements();
                let mut last_size = 0.0f32;
                let mut last_line_matrix = Affine::IDENTITY;
                let mut last_text_matrix = Affine::IDENTITY;
                while let Some((step, size, matrix, text)) = content::parse_positioned_text_slice(&src[cur..], &job_font) {
                    if text.is_empty() {
                        break;
                    }
                    let sz = f64::from(size);
                    let temp = Affine::new([sz, 0.0, 0.0, sz, 0.0, 0.0]);
                    let unit_scale = Affine::scale(1. / f64::from(hayro_interpret::hayro_font::UNITS_PER_EM));
                    let base = (Affine::new(matrix) * temp) * unit_scale;
                    let [b0, b1, b2, b3, _, _] = base.as_coeffs();
                    let mut text_x = matrix[4];
                    let mut text_y = matrix[5];
                    let size_bits = size.to_bits();
                    let lin_bits = [
                        matrix[0].to_bits(),
                        matrix[1].to_bits(),
                        matrix[2].to_bits(),
                        matrix[3].to_bits(),
                    ];
                    let prev_placements = placements.len();
                    let mut ok = true;
                    for &b in text {
                        let Some(sn) = job_snaps[usize::from(b)] else {
                            ok = false;
                            break;
                        };
                        let b_mat = Affine::new([b0, b1, b2, b3, text_x, text_y]);
                        let t = transform * (b_mat * sn.fit);
                        if !t.is_finite() {
                            ok = false;
                            break;
                        }
                        let [a, bc, c, d, e, f] = t.as_coeffs();
                        if [a, bc, c, d] != sn.linear {
                            ok = false;
                            break;
                        }
                        if !(sn.bounds.x1 + e <= 0. || sn.bounds.y1 + f <= 0. || sn.bounds.x0 + e >= w as f64 || sn.bounds.y0 + f >= h as f64) {
                            let steps = (e * 4.).round() as i64;
                            let phase = steps.rem_euclid(4) as usize;
                            match sn.phases[phase] {
                                2 => placements.push((b, phase as u8, steps.div_euclid(4) as i32, f.round() as i32)),
                                1 if sn.phases != [1, 1, 1, 1]
                                    || is_blank_marked(&job_blank_runs, size_bits, lin_bits, b) => {}
                                _ => {
                                    ok = false;
                                    break;
                                }
                            }
                        }
                        let dx = (sn.width / hayro_interpret::hayro_font::UNITS_PER_EM * size) * 1.0_f32;
                        let dx = f64::from(dx);
                        text_x += matrix[0] * dx;
                        text_y += matrix[1] * dx;
                    }
                    if !ok {
                        placements.truncate(prev_placements);
                        break;
                    }
                    cur += step;
                    committed = cur;
                    glyph_count += text.len();
                    last_size = size;
                    last_line_matrix = Affine::new(matrix);
                    last_text_matrix = Affine::new([matrix[0], matrix[1], matrix[2], matrix[3], text_x, text_y]);
                }
                VisibleTextResult {
                    consumed: committed,
                    chunk_len: range.end - range.start,
                    glyph_count,
                    placements,
                    last_size,
                    last_line_matrix,
                    last_text_matrix,
                }
            };
            let mut total_consumed = 0usize;
            let mut last_size = 0.0f32;
            let mut last_line_matrix = Affine::IDENTITY;
            let mut last_text_matrix = Affine::IDENTITY;
            let r = self.r;
            let Self { pool, canvas, generator, strips, scratch_path, stamps, bins, chunks: chunk_buf, .. } = self;
            let mut main = ScratchView { generator, strips, path: scratch_path };
            let mut commit_chunk = |_: usize, res: VisibleTextResult| -> bool {
                let VisibleTextResult {
                    consumed,
                    chunk_len,
                    glyph_count,
                    placements,
                    last_size: size,
                    last_line_matrix: line_matrix,
                    last_text_matrix: text_matrix,
                } = res;
                if consumed > 0 {
                    guard.check_cancelled();
                    guard.stream(glyph_count * 8);
                    for &(code, phase, x, y) in &placements {
                        let g = stamps[usize::from(code)].as_ref().unwrap().phase_glyph(usize::from(phase));
                        blit_glyph(canvas, r, g, x, y, color);
                    }
                    total_consumed += consumed;
                    last_size = size;
                    last_line_matrix = line_matrix;
                    last_text_matrix = text_matrix;
                }
                bins.put_placements(placements);
                consumed == chunk_len
            };
            let _ = pool.run_batch(config, num_chunks, run_chunk, &mut main, &mut commit_chunk);
            *chunk_buf = Arc::try_unwrap(chunks).unwrap_or_default();
            (total_consumed > 0).then_some((
                total_consumed,
                last_size,
                last_line_matrix,
                last_text_matrix,
            ))
        }
        fn glyph(&mut self, glyph: &OutlineGlyph, id: u128, transform: Affine, color: Color) {
            if self.group_depth > 0 || color[3] != 255 || !transform.is_finite() {
                self.valid = false;
                return;
            }
            self.flush_fallback();
            let r = self.r;
            r.global.guard.stream(8);
            let code = glyph.char_code() as usize;
            if code >= self.stamps.len() {
                self.valid = false;
                return;
            }
            glyph::Stamp::prepare(r, glyph, id, transform, &mut self.stamps[code], &mut self.stamp_bytes);
            if self.clip.is_some() || !r.global.hinting {
                r.global.guard.charge(8);
                let stamp = self.stamps[code].as_ref().unwrap();
                let transform = stamp.outline_transform(transform);
                self.strips.clear();
                self.generator
                    .generate_filled_path(stamp.outline().iter(), Fill::NonZero, transform, None, &mut self.strips, None);
                self.apply(color);
                return;
            }
            let size = (self.canvas.w as u16, self.canvas.h as u16);
            let bitmap = self.stamps[code].as_mut().unwrap().bitmap(r, size, transform, &mut self.stamp_bytes);
            match bitmap {
                Some(Some((g, x, y))) => {
                    self.settle();
                    match g {
                        glyph::Bitmap::Owned(g) => {
                            blit_glyph(&mut self.canvas, r, &g, x, y, color);
                        }
                        glyph::Bitmap::Phase(phase) => {
                            let g = self.stamps[code].as_ref().unwrap().phase_glyph(phase);
                            blit_glyph(&mut self.canvas, r, g, x, y, color);
                        }
                    }
                }
                Some(None) => {
                    if self.stamps[code].as_ref().is_some_and(glyph::Stamp::blank) {
                        self.blank.blank().mark(code as u8);
                    }
                }
                None => {
                    r.global.guard.charge(8);
                    let stamp = self.stamps[code].as_ref().unwrap();
                    let transform = stamp.outline_transform(transform);
                    self.strips.clear();
                    self.generator
                        .generate_filled_path(stamp.outline().iter(), Fill::NonZero, transform, None, &mut self.strips, None);
                    self.apply(color);
                }
            }
        }
    }


}
