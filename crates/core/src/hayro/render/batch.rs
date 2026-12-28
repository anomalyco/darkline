//! Stream normal opaque paint into one premultiplied source. Keep Vello's
//! winding, clip intersection and antialiasing, without retaining a command
//! (or a copy of the current clip) for each primitive.
use super::{GlobalState, Guard, Renderer, canvas::Canvas, convert_fill_rule, glyph_cache};
use crate::hayro::raster::{ClipRun, ClipStep, ExactFill, NestedClip, paint_exact};
use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::hayro_syntax::{object::Name, page::Page};
use hayro_interpret::{BlendMode, ClipPath, DrawMode, DrawProps, Paint};
use kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};
use std::borrow::Cow;
use std::cell::RefCell;
use std::sync::Arc;
use vello_common::clip::{ClipRef, ClipShape, PathDataRef};
use vello_common::geometry::RectU16;
use vello_common::strip_generator::{StripGenerator, StripStorage};
use vello_common::util::strip_bbox;
use vello_cpu::peniko::{Fill, ImageQuality, ImageSampler};
use vello_cpu::{Image, ImageSource, Pixmap, RasterizerSettings, RenderSettings, TargetInit};

type Color = [u8; 4];

enum Clip {
    Path(Arc<ClipPath>),
    Rect(Rect),
}

impl Clip {
    fn step(&self) -> ClipStep {
        match self {
            Clip::Path(p) => ClipStep::Path(p.clone()),
            Clip::Rect(r) => ClipStep::Rect(*r),
        }
    }
}

/// Fills of the whole clip region while the clip narrows, kept exact by [`NestedClip`].
struct Run {
    clip: ClipRun,
    /// Clips and fills not applied yet, and their path elements.
    queue: Vec<ClipStep>,
    elements: usize,
}

pub(super) struct Batch {
    target: Rect,
    settings: RenderSettings,
    pixels: Pixmap,
    generator: StripGenerator,
    scratch: StripStorage,
    // Keep the source paths, not all the intermediate coverage buffers.
    // This also lets a non-batchable operation resume on the regular canvas.
    clips: Vec<Clip>,
    mask: StripStorage,
    shape: ClipShape,
    bounds: Rect,
    dirty: bool,
    empty_at: Option<usize>,
    guard: Guard,
    /// An opaque fill of the whole clip region not painted yet, with the clip depth and bounds
    /// it filled: clips pushed since are in `clips`, not in the strip mask. Another such fill
    /// after them starts a [`Run`] with both; anything else paints it as it would have been.
    deferred: Option<(Color, usize, Rect)>,
    run: Option<Run>,
    /// Number of single operations delegated to a temporary backdrop-seeded context.
    /// After enough delegations, leaving the batch avoids repeated full-target copies.
    delegations: u32,
}

const MAX_BATCH_DELEGATE_CLIPS: usize = 16;
const MAX_BATCH_DELEGATIONS: u32 = 32;

impl Renderer<'_> {
    /// Whether an operation unsupported by `Batch` can be executed in place on a
    /// temporary backdrop-seeded `Renderer` while keeping the batch alive for later
    /// streamed fills and nested-clip runs.
    pub(super) fn can_delegate_batch(&self) -> bool {
        let Some(batch) = &self.batch else { return false };
        let b = batch.borrow();
        b.delegations < MAX_BATCH_DELEGATIONS && b.clips.len() <= MAX_BATCH_DELEGATE_CLIPS
    }

    /// Whether a delegated draw composites normally over the batch's existing pixels,
    /// so it can render straight into them (`run_in_batch_direct`) instead of over a
    /// copy of the whole target. Non-normal blends and soft masks need the copy as
    /// their backdrop; `Normal` stays `Normal` under every theme (including `Night`),
    /// and a knockout shape (`shape != 0`) is drawn inside a layer on the outer
    /// context, so none of those may be direct.
    pub(super) fn can_delegate_direct(&self, blend_mode: BlendMode, masked: bool) -> bool {
        blend_mode == BlendMode::Normal && !masked && self.shape == 0
    }

    /// Execute `draw` against the active batch's pixels (with its current clip stack
    /// replayed), writing the result back into the batch. Caller must check
    /// `can_delegate_batch` first.
    pub(super) fn run_in_batch(&self, draw: impl FnOnce(&mut Renderer<'_>)) {
        let Some(batch_cell) = &self.batch else { return };
        let mut batch = batch_cell.borrow_mut();
        batch.settle();
        let guard = &self.global.guard;
        batch.restore(guard);
        if batch.bounds.is_zero_area() {
            return;
        }
        batch.delegations += 1;
        let (w, h) = (batch.pixels.width(), batch.pixels.height());
        let target = batch.target;
        let mut ctx = vello_cpu::RenderContext::new_with(w, h, super::derive_settings(&batch.settings));
        ctx.set_aliasing_threshold(self.global.aliasing_threshold);
        ctx.set_transform(Affine::IDENTITY);
        ctx.set_paint_transform(Affine::IDENTITY);
        ctx.set_paint(Image {
            image: ImageSource::Pixmap(Arc::new(batch.pixels.clone())),
            sampler: ImageSampler {
                quality: ImageQuality::Low,
                ..Default::default()
            },
        });
        ctx.fill_rect(&target);
        {
            let mut sub = Renderer::new(&mut ctx, self.global);
            sub.theme = self.theme;
            sub.page_area = self.page_area;
            sub.page_extent = self.page_extent;
            for clip in &batch.clips {
                match clip {
                    Clip::Path(p) => sub.push_clip_path(p),
                    Clip::Rect(r) => sub.push_clip_rect(r),
                }
            }
            draw(&mut sub);
            sub.finish_strokes();
            for _ in &batch.clips {
                sub.pop_clip();
            }
        }
        ctx.flush();
        ctx.render(&mut batch.pixels, &mut vello_cpu::Resources::default());
        batch.pixels.set_may_have_transparency(false);
        guard.account((u64::from(w) * u64::from(h)) / 256, 0);
    }

    /// `run_in_batch` for an operation made only of normal-blend, unmasked draws. It
    /// renders straight over the batch's existing pixels with `SrcOver` instead of
    /// copying the whole target into the context as a backdrop and rasterising it
    /// again: that cost two full-page passes per delegated image or glyph run.
    /// `SrcOver` unpacks only the tiles the operation touches and keeps the rest.
    /// Replayed `Clip::Path` layers are backdrop-seeded (`PushBackdropBuf`): with no
    /// non-default blend reaching the root, `root_is_blend_target` stays false, so
    /// they copy exactly the pixels `SrcOver` just unpacked as their backdrop.
    pub(super) fn run_in_batch_direct(&self, draw: impl FnOnce(&mut Renderer<'_>)) {
        let Some(batch_cell) = &self.batch else { return };
        let mut batch = batch_cell.borrow_mut();
        batch.settle();
        let guard = &self.global.guard;
        batch.restore(guard);
        if batch.bounds.is_zero_area() {
            return;
        }
        batch.delegations += 1;
        let (w, h) = (batch.pixels.width(), batch.pixels.height());
        let mut ctx = vello_cpu::RenderContext::new_with(w, h, super::derive_settings(&batch.settings));
        ctx.set_aliasing_threshold(self.global.aliasing_threshold);
        ctx.set_transform(Affine::IDENTITY);
        ctx.set_paint_transform(Affine::IDENTITY);
        {
            let mut sub = Renderer::new(&mut ctx, self.global);
            sub.theme = self.theme;
            sub.page_area = self.page_area;
            sub.page_extent = self.page_extent;
            for clip in &batch.clips {
                match clip {
                    Clip::Path(p) => sub.push_clip_path(p),
                    Clip::Rect(r) => sub.push_clip_rect(r),
                }
            }
            draw(&mut sub);
            sub.finish_strokes();
            for _ in &batch.clips {
                sub.pop_clip();
            }
        }
        ctx.flush();
        ctx.render_with(
            &mut batch.pixels,
            &mut vello_cpu::Resources::default(),
            RasterizerSettings { target_init: TargetInit::SrcOver, ..Default::default() },
        );
        batch.pixels.set_may_have_transparency(false);
        guard.account((u64::from(w) * u64::from(h)) / 256, 0);
    }

    pub(super) fn finish_batch(&mut self) {
        if let Some(batch) = self.batch.take() {
            self.submit_batch(batch.into_inner());
        }
    }

    fn submit_batch(&mut self, mut batch: Batch) {
        batch.settle();
        let Batch { pixels, clips, target, .. } = batch;
        self.ctx.set_transform(Affine::IDENTITY);
        self.ctx.set_paint_transform(Affine::IDENTITY);
        self.ctx.set_paint(Image {
            image: ImageSource::Pixmap(Arc::new(pixels)),
            sampler: ImageSampler {
                quality: ImageQuality::Low,
                ..Default::default()
            },
        });
        self.ctx.fill_rect(&target);
        if self.global.guard.exceeded.get() {
            return;
        }
        for clip in clips {
            match clip {
                Clip::Path(p) => self.push_clip_path(&p),
                Clip::Rect(r) => self.push_clip_rect(&r),
            }
        }
    }
}

fn solid(props: &DrawProps<'_>) -> Option<Color> {
    if props.soft_mask.is_some() || props.blend_mode != BlendMode::Normal {
        return None;
    }
    let Paint::Color(c) = &props.paint else { return None };
    let rgba = c.to_rgba().to_rgba8();
    (rgba[3] == 255).then_some(rgba)
}

impl Batch {
    pub(super) fn for_page(page: &Page<'_>, ctx: &dyn Canvas, guard: &Guard, paper: Color) -> Option<Box<RefCell<Self>>> {
        if paper[3] != 255 || page.raw().contains_key(b"Annots") {
            return None;
        }
        // Stay on the command path for ordinary streams. A stream shorter
        // than one byte per budget unit isn't worth another full-size target.
        let bytes = page.page_stream()?.len() as u64;
        if bytes < guard.budget {
            return None;
        }

        // At any size: a whole page drawn from commands instead keeps a copy of the clip's
        // coverage for each fill under it, more the larger the page (a dense page at 3.75x: 5.3 GB,
        // and past 2 GiB of it vello's coverage index overflowed), where its tiles stream. The
        // stream costs one more target of pixels.
        let (w, h) = (ctx.width(), ctx.height());
        let area = u64::from(w) * u64::from(h);
        guard.charge(64);
        guard.charge_scene(area / 256);
        let target = Rect::new(0., 0., w.into(), h.into());
        let mut pixels = Pixmap::new(w, h);
        pixels.data_as_u8_slice_mut().as_chunks_mut::<4>().0.fill(paper);
        pixels.set_may_have_transparency(false);
        Some(Box::new(RefCell::new(Self {
            target,
            settings: *ctx.render_settings(),
            pixels,
            generator: StripGenerator::new(w, h, ctx.render_settings().level),
            scratch: StripStorage::default(),
            clips: Vec::new(),
            mask: StripStorage::default(),
            shape: ClipShape::AxisAlignedRect(target),
            bounds: target,
            dirty: false,
            empty_at: None,
            guard: guard.clone(),
            deferred: None,
            run: None,
            delegations: 0,
        })))
    }

    pub(super) fn push(&mut self, path: &ClipPath, guard: &Guard) {
        guard.account(path.path.elements().len() as u64 + 1, 0);
        self.restore(guard);
        let clip = Clip::Path(Arc::new(path.clone()));
        if self.run.is_some() || self.deferred.is_some() {
            self.queue(clip);
            return;
        }
        self.intersect(&clip, self.clips.len(), guard);
        self.clips.push(clip);
    }

    pub(super) fn push_rect(&mut self, rect: Rect, guard: &Guard) {
        // Match `canvas::push_pixel_clip` so tiles that stay in `Batch` (e.g. after an off-tile
        // group is skipped) clip to the exact same whole device pixels as the regular canvas.
        let rect = crate::display::pixel_clip(Affine::IDENTITY, rect).unwrap_or(rect);
        guard.account(5, 0);
        self.restore(guard);
        if self.run.is_some() || self.deferred.is_some() {
            self.queue(Clip::Rect(rect));
            return;
        }
        self.intersect(&Clip::Rect(rect), self.clips.len(), guard);
        self.clips.push(Clip::Rect(rect));
    }

    pub(super) fn pop(&mut self) {
        self.settle();
        self.clips.pop();
        // Q usually pops many clips at once. Regenerate a surviving prefix
        // only if a subsequent operation actually needs it.
        if self.empty_at.is_none_or(|depth| self.clips.len() < depth) {
            self.empty_at = None;
            self.dirty = true;
        }
    }

    fn restore(&mut self, guard: &Guard) {
        if self.dirty {
            self.dirty = false;
            self.bounds = self.target;
            self.shape = ClipShape::AxisAlignedRect(self.target);
            self.mask.clear();
            let clips = std::mem::take(&mut self.clips);
            for (i, clip) in clips.iter().enumerate() {
                guard.account(
                    match clip {
                        Clip::Path(p) => p.path.elements().len() as u64 + 1,
                        Clip::Rect(_) => 5,
                    },
                    0,
                );
                self.intersect(clip, i, guard);
                if self.empty_at.is_some() {
                    break;
                }
            }
            self.clips = clips;
        }
    }

    fn intersect(&mut self, clip: &Clip, prior_count: usize, guard: &Guard) {
        if self.empty_at.is_some() {
            return;
        }
        let bounds = match clip {
            Clip::Path(p) => p.path.bounding_box(),
            Clip::Rect(r) => r.abs(),
        };
        self.bounds = self.bounds.intersect(bounds);
        if self.bounds.is_zero_area() {
            self.empty_at = Some(prior_count + 1);
            self.mask.clear();
            return;
        }
        self.scratch.clear();
        let prior = (prior_count != 0).then(|| ClipRef {
            path: data(&self.mask),
            shape: self.shape,
        });
        self.shape = match clip {
            Clip::Rect(r) => self.generator.generate_filled_rect_fast(r, &mut self.scratch, prior),
            Clip::Path(p) => {
                self.generator.generate_filled_path(
                    p.path.iter(),
                    convert_fill_rule(p.fill),
                    Affine::IDENTITY,
                    None,
                    &mut self.scratch,
                    prior.map(|c| c.path),
                );
                ClipShape::Path
            }
        };
        std::mem::swap(&mut self.scratch, &mut self.mask);
        if self.mask.strips.is_empty() {
            self.empty_at = Some(prior_count + 1);
            self.bounds = Rect::ZERO;
        }
        guard.stream(self.mask.alphas.len());
    }

    /// Conservative off-tile test without forcing a deferred clip-mask rebuild.
    pub(super) fn misses(&self, device_bbox: Rect) -> bool {
        if !device_bbox.is_finite() {
            return false;
        }
        if !device_bbox.overlaps(self.target) {
            return true;
        }
        !self.dirty && (self.bounds.is_zero_area() || !device_bbox.overlaps(self.bounds.inflate(1.0, 1.0)))
    }

    pub(super) fn rect(&mut self, rect: Rect, props: &DrawProps<'_>, mode: &DrawMode, global: &GlobalState) -> bool {
        let DrawMode::Fill(_) = mode else { return false };
        let mapped = props.transform.transform_rect_bbox(rect.abs());
        if self.misses(mapped) {
            global.guard.account(5, 0);
            return true;
        }
        let Some(color) = solid(props) else { return false };
        let [a, b, c, d, ..] = props.transform.as_coeffs();
        if !(b == 0. && c == 0. || a == 0. && d == 0.) {
            return false;
        }
        self.scratch.clear();
        let rect = mapped;
        self.restore(&global.guard);
        global.guard.account(5, 0);
        if self.bounds.is_zero_area() || !rect.overlaps(self.bounds) {
            return true;
        }
        // Compare against the exact clip bounds with a sub-half-LSB tolerance so a
        // full-region fill does not split the active clip run on rounding noise and
        // double-composite partial-coverage boundary pixels when replaying clips.
        if !self.clips.is_empty() && rect.inflate(1.0 / 512.0, 1.0 / 512.0).contains_rect(self.bounds) {
            self.cover(color);
        } else {
            self.settle();
            self.restore(&global.guard);
            let clip = (!self.clips.is_empty()).then(|| ClipRef {
                path: data(&self.mask),
                shape: self.shape,
            });
            self.generator.generate_filled_rect_fast(&rect, &mut self.scratch, clip);
            paint(&mut self.pixels, &self.scratch, color);
        }
        true
    }

    pub(super) fn path(&mut self, path: &BezPath, props: &DrawProps<'_>, mode: &DrawMode, r: &Renderer<'_>) -> bool {
        self.path_inner(Cow::Borrowed(path), props, mode, r).is_ok()
    }

    pub(super) fn path_owned(&mut self, path: BezPath, props: &DrawProps<'_>, mode: &DrawMode, r: &Renderer<'_>) -> Result<(), BezPath> {
        self.path_inner(Cow::Owned(path), props, mode, r).map_err(|path| path.into_owned())
    }

    fn path_inner<'p>(
        &mut self,
        path: Cow<'p, BezPath>,
        props: &DrawProps<'_>,
        mode: &DrawMode,
        r: &Renderer<'_>,
    ) -> Result<(), Cow<'p, BezPath>> {
        let guard = &r.global.guard;
        if self.run.is_some() || self.deferred.is_some() {
            if let (DrawMode::Fill(_), Some(rect)) = (mode, rect_shape(&path)) {
                return self.rect(rect, props, mode, r.global).then_some(()).ok_or(path);
            }
            self.settle();
        }
        let t = props.transform;
        guard.stream(path.elements().len() * size_of::<PathEl>() / size_of::<Color>() + 1);
        // Cull off-tile fills and strokes before checking `solid(props)`, rebuilding a dirty clip
        // mask, or delegating to `run_in_batch` (which clones the full target pixmap).
        match mode {
            DrawMode::Fill(_) => {
                let bbox = t.transform_rect_bbox(path.control_box());
                if self.misses(bbox) {
                    return Ok(());
                }
            }
            DrawMode::Stroke(s) | DrawMode::FillAndStroke(_, s) => {
                let stroke = r.stroke_spec(s, false).stroke(&t);
                let extent = stroke_extent(&stroke);
                let bbox = t.transform_rect_bbox(path.control_box().inflate(extent, extent));
                if self.misses(bbox) {
                    return Ok(());
                }
            }
            DrawMode::Invisible => return Ok(()),
        }
        self.restore(guard);
        if self.bounds.is_zero_area() {
            return Ok(());
        }
        let Some(color) = solid(props) else { return Err(path) };
        self.scratch.clear();
        let large = path.elements().len() as u64 > guard.max_calls;
        match mode {
            DrawMode::Fill(rule) => {
                if let Some(rect) = rect_shape(&path) {
                    return self.rect(rect, props, mode, r.global).then_some(()).ok_or(path);
                }
                let bbox = t.transform_rect_bbox(path.control_box());
                if !bbox.overlaps(self.bounds) {
                    return Ok(());
                }
                let fill = convert_fill_rule(*rule);
                if large {
                    if !self.clips.is_empty() {
                        return Err(path);
                    }
                    guard.charge(path.elements().len() as u64);
                    self.fill_bands(path, t, fill, color, guard);
                    return Ok(());
                }
                let clip = (!self.clips.is_empty()).then(|| data(&self.mask));
                // A fill spanning many tiles can expand to many more edges
                // than it has path elements. Keep the segment budget there.
                if bbox.width() > f64::from(vello_common::tile::Tile::WIDTH) || bbox.height() > f64::from(vello_common::tile::Tile::HEIGHT) {
                    guard.account(path.elements().len() as u64, 0);
                }
                guard.stream(bbox.intersect(self.bounds).expand().area() as usize);
                self.generator.generate_filled_path(path.iter(), fill, t, None, &mut self.scratch, clip);
            }
            DrawMode::Stroke(s) => {
                match super::sequential::stroke_geometry(&path) {
                    super::sequential::StrokeGeometry::Empty => return Ok(()),
                    super::sequential::StrokeGeometry::Degenerate(points) => {
                        if s.line_cap != kurbo::Cap::Round {
                            return Ok(());
                        }
                        if points.len() == 1
                            && let Some(radius) = super::sequential::analytic_stroke_radius(t, s)
                            && let ClipShape::AxisAlignedRect(rect) = self.shape
                        {
                            self.dot(t * points[0], rect, radius, color);
                            return Ok(());
                        }
                        return Err(path);
                    }
                    super::sequential::StrokeGeometry::Mixed => return Err(path),
                    super::sequential::StrokeGeometry::Regular => {}
                }
                let stroke = r.stroke_spec(s, false).stroke(&t);
                let extent = stroke_extent(&stroke);
                let bounds = t.transform_rect_bbox(path.control_box().inflate(extent, extent));
                if !bounds.overlaps(self.bounds) {
                    return Ok(());
                }
                // An axis-aligned clip covering the whole target (e.g. a page frame around a
                // zoomed-in tile) does not clip any pixel inside the target.
                let unclipped = self.clips.is_empty()
                    || matches!(self.shape, ClipShape::AxisAlignedRect(cr) if cr.contains_rect(self.target) || cr.contains_rect(bounds));
                if !unclipped {
                    return Err(path);
                }
                if large && s.dash_array.is_empty() {
                    self.stroke_bands(&path, t, &stroke, color, guard);
                    return Ok(());
                }
                // Keep mean subpixel coverage and phase-aware visible dashes on the normal path.
                if !s.dash_array.is_empty() && (stroke.dash_pattern.is_empty() || super::path::many_dashes(&path, &stroke)) {
                    return Err(path);
                }
                guard.account(super::path::stroke_units(&path, s, bounds, self.target, size_of_val(path.elements()) / 4) + 1, 0);
                self.generator.generate_stroked_path(path.iter(), &stroke, t, None, &mut self.scratch, None);
            }
            _ => return Err(path),
        }
        paint(&mut self.pixels, &self.scratch, color);
        Ok(())
    }

    pub(super) fn glyphs(&mut self, run: &GlyphRun<'_, '_>, props: &DrawProps<'_>, mode: &DrawMode, r: &Renderer<'_>) -> bool {
        if matches!(mode, DrawMode::Invisible) {
            return true;
        }
        if !self.dirty && self.bounds.is_zero_area() {
            r.global.guard.stream(run.glyphs().len() * 8);
            return true;
        }
        let outlines_only = run.glyphs().iter().all(|g| matches!(&**g, Glyph::Outline(_)));
        let unclipped = self.clips.is_empty()
            || (!self.dirty
                && self.run.is_none()
                && self.deferred.is_none()
                && matches!(self.shape, ClipShape::AxisAlignedRect(cr) if cr.contains_rect(self.target)));
        if !unclipped || !matches!(mode, DrawMode::Fill(_)) || !r.hint(run) || !outlines_only {
            // Avoid cloning the full batch pixmap in `run_in_batch` for off-tile outline runs.
            if outlines_only && matches!(mode, DrawMode::Fill(_)) {
                let hint = r.hint(run);
                let all_miss = run.glyphs().iter().all(|glyph| {
                    let Glyph::Outline(outline) = &**glyph else { return false };
                    let id = outline.identifier().cache_key();
                    let (path, t, _) = r.fill_outline(outline, id, props.transform * glyph.transform(), hint);
                    self.misses(t.transform_rect_bbox(path.control_box()).inflate(1.0, 1.0))
                });
                if all_miss {
                    r.global.guard.stream(run.glyphs().len() * 8);
                    return true;
                }
            }
            return false;
        }
        let Some(color) = solid(props) else { return false };
        let guard = &r.global.guard;
        self.restore(guard);
        guard.stream(run.glyphs().len() * 8);
        let mut cache = r.global.glyph_cache.borrow_mut();
        // As on replay, many scale/offset combinations can share a single
        // page. A changing matrix must not leave millions of cache entries.
        let limit = glyph_cache::glyph_budget().min(glyph_cache::REPLAYED_BYTES);
        let w = usize::from(self.pixels.width());
        let h = usize::from(self.pixels.height());
        for glyph in run.glyphs() {
            let Glyph::Outline(outline) = &**glyph else { unreachable!() };
            let id = outline.identifier().cache_key();
            let (path, t, hinted) = r.fill_outline(outline, id, props.transform * glyph.transform(), true);
            // Skip rasterization only if the entire transformed outline
            // misses, allowing a pixel for subpixel placement and rounding.
            // An origin alone can be outside for a visible glyph.
            if !self.target.contains(t * Point::ORIGIN)
                && !t.transform_rect_bbox(path.control_box()).inflate(1., 1.).overlaps(self.target)
            {
                continue;
            }
            match glyph_cache::place(&mut cache, id, hinted, &path, t, limit) {
                Some(None) => {}
                Some(Some((g, x, y))) => {
                    guard.stream(g.bytes() / 4);
                    let rect = g.rect(x, y);
                    if !rect.overlaps(self.target) {
                        continue;
                    }
                    let image = g.pixmap();
                    let pixels = self.pixels.data_as_u8_slice_mut().as_chunks_mut::<4>().0;
                    for (row, line) in image.data_as_u8_slice().chunks_exact(usize::from(image.width()) * 4).enumerate() {
                        let y = (rect.y0 as i64 + row as i64) as usize;
                        if y >= h {
                            continue;
                        }
                        for (col, src) in line.chunks_exact(4).enumerate() {
                            let x = (rect.x0 as i64 + col as i64) as usize;
                            if x < w && src[3] != 0 {
                                over(&mut pixels[y * w + x], color, src[3]);
                            }
                        }
                    }
                }
                None => {
                    if !t.transform_rect_bbox(path.control_box()).overlaps(self.target) {
                        continue;
                    }
                    guard.charge(8);
                    self.scratch.clear();
                    self.generator
                        .generate_filled_path(path.iter(), Fill::NonZero, t, None, &mut self.scratch, None);
                    paint(&mut self.pixels, &self.scratch, color);
                }
            }
        }
        true
    }

    // A round cap's disk of the exact device stroke radius, integrated at its
    // subpixel position rather than snapped to a square.
    fn dot(&mut self, p: Point, clip: Rect, radius: f64, color: Color) {
        let Some((x, y, alpha)) = super::sequential::dot_alpha(p, clip, radius) else {
            return;
        };
        let w = usize::from(self.pixels.width());
        let h = usize::from(self.pixels.height());
        let pixels = self.pixels.data_as_u8_slice_mut().as_chunks_mut::<4>().0;
        for (j, a) in alpha.into_iter().enumerate() {
            if a == 0 {
                continue;
            }
            let px = x + (j & 1) as i32;
            let py = y + (j >> 1) as i32;
            if px >= 0 && py >= 0 && (px as usize) < w && (py as usize) < h {
                over(&mut pixels[py as usize * w + px as usize], color, a);
            }
        }
    }
}

impl Batch {
    /// An opaque fill of the whole clip region (its bounds inside the fill). Held back while
    /// clips may narrow the region: a second such fill there would be painted over the first by
    /// coverage along the edges they share, with their clips' coverages multiplied. On a
    /// [`NestedClip`] run both are exact.
    fn cover(&mut self, color: Color) {
        let depth = self.clips.len();
        if let Some(run) = &mut self.run {
            run.queue.push(ClipStep::Cover(color));
            return;
        }
        match self.deferred {
            // The same region again: this one hides it.
            Some((_, d, bounds)) if d == depth => self.deferred = Some((color, depth, bounds)),
            Some((first, d, bounds)) => {
                self.deferred = None;
                // From the whole of the first one's bounds, the clips again with the fills
                // between them.
                let b = bounds.expand().intersect(self.target);
                self.guard.stream(b.area() as usize * NestedClip::BYTES_PER_PIXEL / 4);
                let at = (b.x0 as usize, b.y0 as usize, b.x1 as usize, b.y1 as usize);
                let clip = ClipRun::new(at, workers(self.settings), self.guard.cancel.clone());
                let mut queue: Vec<ClipStep> = self.clips[..d].iter().map(Clip::step).collect();
                queue.push(ClipStep::Cover(first));
                queue.extend(self.clips[d..].iter().map(Clip::step));
                queue.push(ClipStep::Cover(color));
                let elements = queue.iter().map(ClipStep::elements).sum();
                self.run = Some(Run { clip, queue, elements });
                if elements >= ClipRun::BATCH {
                    self.apply_run();
                }
            }
            None => self.deferred = Some((color, depth, self.bounds)),
        }
    }

    /// Paint a fill held back, or composite a run: as everything else needs the pixels and the
    /// strip mask.
    fn settle(&mut self) {
        if self.run.is_some() {
            self.end_run();
        }
        let Some((color, depth, _)) = self.deferred.take() else { return };
        // The mask is still the one it was held back with.
        paint(&mut self.pixels, &self.mask, color);
        let guard = self.guard.clone();
        for i in depth..self.clips.len() {
            let clip = match &self.clips[i] {
                Clip::Path(p) => Clip::Path(p.clone()),
                Clip::Rect(r) => Clip::Rect(*r),
            };
            self.intersect(&clip, i, &guard);
        }
    }

    fn queue(&mut self, clip: Clip) {
        let bounds = match &clip {
            Clip::Path(p) => p.path.bounding_box(),
            Clip::Rect(r) => r.abs(),
        };
        self.bounds = self.bounds.intersect(bounds);
        let step = clip.step();
        self.clips.push(clip);
        let Some(run) = &mut self.run else { return };
        run.elements += step.elements();
        run.queue.push(step);
        if run.elements >= ClipRun::BATCH {
            self.apply_run();
        }
    }

    fn apply_run(&mut self) {
        let Some(run) = &mut self.run else { return };
        run.clip.apply(std::mem::take(&mut run.queue));
        run.elements = 0;
    }

    /// Composite a [`NestedClip`] run into the pixels. The strip mask lacks the clips it took.
    fn end_run(&mut self) {
        self.apply_run();
        let Some(run) = self.run.take() else { return };
        let w = usize::from(self.pixels.width());
        let crossings = run.clip.finish(self.pixels.data_as_u8_slice_mut().as_chunks_mut::<4>().0, w);
        // Charged as the strip rasteriser's work is, an edge a pixel row.
        self.guard.stream(crossings as usize / 8);
        self.dirty = true;
        self.empty_at = None;
    }
}

/// The rectangle a path of four sides parallel to the axes outlines (filling closes the last).
pub(super) fn rect_shape(path: &BezPath) -> Option<Rect> {
    let (a, b, c, d) = match path.elements() {
        [PathEl::MoveTo(a), PathEl::LineTo(b), PathEl::LineTo(c), PathEl::LineTo(d)]
        | [PathEl::MoveTo(a), PathEl::LineTo(b), PathEl::LineTo(c), PathEl::LineTo(d), PathEl::ClosePath] => (a, b, c, d),
        _ => return None,
    };
    if (a.x == b.x && b.y == c.y && c.x == d.x && d.y == a.y) || (a.y == b.y && b.x == c.x && c.y == d.y && d.x == a.x) {
        return Some(Rect::from_points(*a, *c));
    }
    None
}

fn data(storage: &StripStorage) -> PathDataRef<'_> {
    PathDataRef {
        strips: &storage.strips,
        alphas: &storage.alphas,
        bbox: strip_bbox(&storage.strips).unwrap_or(RectU16::ZERO),
    }
}

// Same u8 solid source-over and division as Vello's lowp pipeline.
#[inline]
fn over(dst: &mut Color, src: Color, a: u8) {
    let a = u16::from(a);
    for c in 0..4 {
        let t = u16::from(src[c]) * a + u16::from(dst[c]) * (255 - a) + 128;
        dst[c] = ((t + (t >> 8)) >> 8) as u8;
    }
}

fn paint(pixels: &mut Pixmap, strips: &StripStorage, color: Color) {
    let w = usize::from(pixels.width());
    paint_rows(pixels.data_as_u8_slice_mut().as_chunks_mut::<4>().0, w, strips, color);
}

fn paint_rows(pixels: &mut [Color], w: usize, strips: &StripStorage, color: Color) {
    let h = pixels.len() / w;
    for pair in strips.strips.windows(2) {
        let (s, next) = (pair[0], pair[1]);
        let (x, y) = (usize::from(s.x), usize::from(s.y));
        if x >= w || y >= h {
            continue;
        }
        let end = (x + usize::from(s.width_to(&next))).min(w);
        let alphas = &strips.alphas[s.alpha_idx() as usize..];
        for row in 0..4.min(h - y) {
            let line = &mut pixels[(y + row) * w..(y + row + 1) * w];
            for (col, dst) in line[x..end].iter_mut().enumerate() {
                let a = alphas[4 * col + row];
                if a == 255 {
                    *dst = color;
                } else if a != 0 {
                    over(dst, color, a);
                }
            }
            if next.fill_gap() && next.y == s.y {
                line[end..usize::from(next.x).min(w)].fill(color);
            }
        }
    }
}

// Split the *destination*, never an overlapping fill into independent paints.
// Each band sees all contributors to its winding in their original order.
impl Batch {
    fn fill_bands(&mut self, path: Cow<'_, BezPath>, t: Affine, fill: Fill, color: Color, guard: &Guard) {
        use vello_common::{flatten, strip, tile::Tiles};
        let level = self.settings.level;
        let (w, h) = (self.pixels.width(), self.pixels.height());
        let mut lines = Vec::new();
        flatten::fill(level, path.iter(), t, &mut lines, &mut Default::default(), RectU16::new(0, 0, w, h));
        drop(path);
        let workers = workers(self.settings);
        // The tile buffer, not the line count, dominates memory for long
        // crossing edges. Estimate their grid crossings and reuse storage
        // one strip-aligned band at a time on each worker.
        let visits: u64 = lines
            .iter()
            .map(|l| {
                let dx = (l.p0.x - l.p1.x).abs().min(f32::from(w));
                let dy = (l.p0.y - l.p1.y).abs().min(f32::from(h));
                1 + ((dx + dy) / 4.) as u64
            })
            .sum();
        guard.account(visits.div_ceil(256), 0);
        let cancel = guard.cancel.as_ref();
        // Parts overlapping inside pixels: the coverage of their union, not of their winding
        // numbers' sum (`ExactFill`).
        if ExactFill::overlaps_in_pixels(&lines, ExactFill::bounds(&lines, w, h)) {
            let exact = ExactFill::new(&lines, fill == Fill::EvenOdd, w, h);
            drop(lines);
            let pixels = self.pixels.data_as_u8_slice_mut().as_chunks_mut::<4>().0;
            paint_exact(&exact, pixels, workers, cancel, |row, cover| {
                for (dst, &c) in row.iter_mut().zip(cover) {
                    match (c * 255.0 + 0.5) as u8 {
                        0 => {}
                        255 => *dst = color,
                        a => over(dst, color, a),
                    }
                }
            });
            return;
        }
        let count = visits.div_ceil(guard.budget).max(1) as usize;
        let rows = usize::from(h).div_ceil(count).next_multiple_of(4);
        let chunk = usize::from(h).div_ceil(rows).div_ceil(workers) * rows;
        let lines = &lines;
        distribute(&mut self.pixels, chunk, |i, pixels| {
            let mut tiles = Tiles::new(level, w, rows as u16);
            let mut local = Vec::new();
            let mut strips = StripStorage::default();
            for (j, pixels) in pixels.chunks_mut(rows * usize::from(w)).enumerate() {
                if cancel.is_some_and(|c| c.is_cancelled()) {
                    return;
                }
                let top = (i * chunk + j * rows) as f32;
                let height = (pixels.len() / usize::from(w)) as u16;
                local.clear();
                local.extend(lines.iter().copied().filter_map(|mut l| {
                    if l.p0.y.max(l.p1.y) <= top || l.p0.y.min(l.p1.y) >= top + f32::from(height) {
                        return None;
                    }
                    l.p0.y -= top;
                    l.p1.y -= top;
                    Some(l)
                }));
                tiles.make_tiles_analytic_aa(level, &local, w, height);
                tiles.sort_tiles();
                strips.clear();
                strip::render(level, &tiles, &mut strips.strips, &mut strips.alphas, fill, None, &local);
                paint_rows(pixels, usize::from(w), &strips, color);
            }
        });
    }

    fn stroke_bands(&mut self, path: &BezPath, t: Affine, stroke: &kurbo::Stroke, color: Color, guard: &Guard) {
        let level = self.settings.level;
        let (w, h) = (self.pixels.width(), self.pixels.height());
        let workers = workers(self.settings);
        let size = path.elements().len();
        let count = size.div_ceil(guard.max_calls as usize) * workers;
        let rows = usize::from(h).div_ceil(count).next_multiple_of(4);
        let mut bins = vec![Vec::new(); usize::from(h).div_ceil(rows)];
        let mut costs = vec![0u64; bins.len()];
        let extent = stroke_extent(stroke);
        for sub in path.subpaths() {
            let bounds = t.transform_rect_bbox(sub.bounding_box().inflate(extent, extent));
            if !bounds.overlaps(self.target) {
                continue;
            }
            let start = (bounds.y0 as usize / rows).min(bins.len());
            let end = (bounds.y1.ceil() as usize).div_ceil(rows).min(bins.len());
            // Every extra band expands the whole subpath again, even
            // when only a short stretch of it is visible in that band.
            let copies = (end - start) as u64;
            guard.account(copies + copies.saturating_sub(1) * sub.len() as u64, 0);
            for (bin, cost) in bins[start..end].iter_mut().zip(&mut costs[start..end]) {
                *cost += sub.len() as u64;
                bin.push(sub);
            }
        }
        let bands_per_worker = bins.len().div_ceil(workers);
        // One stroke buffer per worker. A single huge subpath spanning
        // many bands must not multiply its expansion without a bound.
        guard.charge(costs.chunks(bands_per_worker).filter_map(|c| c.iter().max()).sum());
        let stride = rows * usize::from(w);
        let cancel = guard.cancel.as_ref();
        distribute(&mut self.pixels, rows * bands_per_worker, |i, pixels| {
            let bins = &bins[i * bands_per_worker..];
            let mut generator = StripGenerator::new(w, rows as u16, level);
            let mut strips = StripStorage::default();
            for (j, (band, subpaths)) in pixels.chunks_mut(stride).zip(bins).enumerate() {
                if cancel.is_some_and(|c| c.is_cancelled()) {
                    return;
                }
                if subpaths.is_empty() {
                    continue;
                }
                let top = (i * bands_per_worker + j) * rows;
                let transform = Affine::translate((0., -(top as f64))) * t;
                let elements = subpaths.iter().flat_map(|p| p.iter().copied());
                strips.clear();
                generator.generate_stroked_path(elements, stroke, transform, None, &mut strips, None);
                paint_rows(band, usize::from(w), &strips, color);
            }
        });
    }
}

fn distribute(pixmap: &mut Pixmap, rows: usize, paint: impl Fn(usize, &mut [Color]) + Sync) {
    let chunk = rows * usize::from(pixmap.width());
    let pixels = pixmap.data_as_u8_slice_mut().as_chunks_mut::<4>().0;
    if pixels.len() <= chunk {
        paint(0, pixels);
        return;
    }
    crate::par::scope(|scope| {
        let paint = &paint;
        for (i, part) in pixels.chunks_mut(chunk).enumerate() {
            scope.spawn(move || paint(i, part));
        }
    });
}

fn stroke_extent(stroke: &kurbo::Stroke) -> f64 {
    let join = if stroke.join == kurbo::Join::Miter { stroke.miter_limit } else { 1. };
    let cap = if stroke.start_cap == kurbo::Cap::Square {
        std::f64::consts::SQRT_2
    } else {
        1.
    };
    stroke.width * 0.5 * join.max(cap)
}

fn workers(settings: RenderSettings) -> usize {
    #[cfg(feature = "threads")]
    {
        usize::from(settings.num_threads.max(1)).min(std::thread::available_parallelism().map_or(1, usize::from))
    }
    #[cfg(not(feature = "threads"))]
    {
        let _ = settings;
        1
    }
}
