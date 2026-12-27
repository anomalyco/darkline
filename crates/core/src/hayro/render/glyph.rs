use super::record::{GlyphAt, GlyphOp};
use super::{Renderer, convert_fill_rule};
use hayro_interpret::font::{Glyph, GlyphRun, OutlineGlyph};
use hayro_interpret::hayro_cmap::WritingMode;
use hayro_interpret::{DrawMode, DrawProps, FillRule, Paint, StrokeProps};
use kurbo::{Affine, BezPath, Rect, Shape};
use std::sync::{Arc, Weak};

const MIN_HINTING_PPEM: f64 = 4.0;
pub(crate) const MAX_HINTING_PPEM: f64 = 32.0;

impl Renderer<'_> {
    fn fill_glyph<'a>(
        &mut self,
        glyph: &Glyph<'a>,
        props: DrawProps<'a>,
        transform: Affine,
        hint: bool,
    ) {
        match glyph {
            Glyph::Outline(glyph) => {
                let id = glyph.identifier().cache_key();
                let (outline, transform, _) =
                    self.fill_outline(glyph, id, props.transform * transform, hint);
                // A glyph that can be hinted, drawn as a path: a list keeps its scale.
                if hint && self.ctx.recording() {
                    self.ctx.scale_bound();
                }
                let props = DrawProps { transform, ..props };

                self.fill_path(outline.as_ref(), props, FillRule::NonZero);
            }
            Glyph::Type3(glyph) => {
                self.in_type3_glyph = true;
                glyph.interpret(self, props.transform, transform, &props.paint);
                self.in_type3_glyph = false;
            }
        }
    }

    fn stroke_glyph<'a>(
        &mut self,
        glyph: &Glyph<'a>,
        props: DrawProps<'a>,
        transform: Affine,
        stroke_props: &StrokeProps,
    ) {
        match glyph {
            Glyph::Outline(glyph) => {
                let outline = self.cached_outline(glyph, glyph.identifier().cache_key());
                self.stroke_path(
                    &(transform * outline.as_ref().clone()),
                    props,
                    stroke_props,
                    true,
                );
            }
            Glyph::Type3(glyph) => {
                glyph.interpret(self, props.transform, transform, &props.paint);
            }
        }
    }

    // TODO: Also hint stroked and clipping text, which can be off from hinted fills.
    // TODO: Don't hint text that is filled with a pattern.
    pub(super) fn hint(&self, glyph_run: &GlyphRun<'_, '_>) -> bool {
        self.global.hinting && glyph_run.writing_mode() == WritingMode::Horizontal
    }

    pub(super) fn fill_outline(
        &self,
        glyph: &OutlineGlyph,
        id: u128,
        transform: Affine,
        hint: bool,
    ) -> (Arc<BezPath>, Affine, bool) {
        let [a, b, c, d, e, f] = transform.as_coeffs();
        let ppem = d.abs() * 1000.0;

        if hint && b == 0.0 && (MIN_HINTING_PPEM..=MAX_HINTING_PPEM).contains(&ppem) {
            let ppem = ppem as f32;

            if let Some(hinted) = self.cached_hinted_outline(glyph, id, ppem) {
                return (hinted, Affine::new([a, b, c, d, e, f.round()]), true);
            }
        }

        (self.cached_outline(glyph, id), transform, false)
    }

    fn cached_hinted_outline(
        &self,
        glyph: &OutlineGlyph,
        id: u128,
        ppem: f32,
    ) -> Option<Arc<BezPath>> {
        self.cached_path(id, ppem, || {
            glyph.hinted_outline(ppem, &self.global.hinting_cache)
        })
    }

    fn cached_outline(&self, glyph: &OutlineGlyph, id: u128) -> Arc<BezPath> {
        self.cached_path(id, 0.0, || Some(glyph.outline()))
            .unwrap_or_default()
    }

    // Unhinted outlines are stored with a size of 0.
    fn cached_path(
        &self,
        id: u128,
        ppem: f32,
        path: impl FnOnce() -> Option<BezPath>,
    ) -> Option<Arc<BezPath>> {
        let key = (id, ppem.to_bits());

        if let Some(path) = self.global.outline_cache.borrow().map.get(&key) {
            return path.clone();
        }

        let path = path().map(Arc::new);
        let cost = path.as_ref().map_or(0, |p| p.elements().len() * size_of::<kurbo::PathEl>() + 32) + 48;
        let limit = super::glyph_cache::glyph_budget().min(16 << 20);
        let mut cache = self.global.outline_cache.borrow_mut();
        if cache.bytes.saturating_add(cost) > limit {
            *cache = super::OutlineCache::default();
        }
        if cost <= limit {
            cache.bytes += cost;
            cache.map.insert(key, path.clone());
        }
        path
    }

    fn transformed_fill_outlines(
        &self,
        glyph_run: &GlyphRun<'_, '_>,
        transform: Affine,
    ) -> Vec<BezPath> {
        let inverse = transform.inverse();

        glyph_run
            .glyphs()
            .iter()
            .filter_map(|glyph| {
                let Glyph::Outline(outline) = &**glyph else {
                    return None;
                };

                let (path, glyph_transform, _) = self.fill_outline(
                    outline,
                    outline.identifier().cache_key(),
                    transform * glyph.transform(),
                    self.hint(glyph_run),
                );
                Some(inverse * glyph_transform * path.as_ref().clone())
            })
            .collect()
    }

    fn transformed_outlines(&self, glyph_run: &GlyphRun<'_, '_>) -> Vec<BezPath> {
        glyph_run
            .glyphs()
            .iter()
            .filter_map(|glyph| {
                let Glyph::Outline(outline) = &**glyph else {
                    return None;
                };

                let outline = self.cached_outline(outline, outline.identifier().cache_key());
                Some(glyph.transform() * outline.as_ref().clone())
            })
            .collect()
    }

    fn outline_bbox(outlines: &[BezPath]) -> Rect {
        outlines
            .iter()
            .filter(|outline| !outline.elements().is_empty())
            .map(Shape::bounding_box)
            .reduce(|bbox, glyph_bbox| bbox.union(glyph_bbox))
            .unwrap_or(Rect::ZERO)
    }

    fn begin_stroke_run(
        &mut self,
        props: &DrawProps<'_>,
        stroke_props: &StrokeProps,
        bbox: Rect,
    ) -> Option<BezPath> {
        self.apply_draw_props(props);
        let coverage = self.set_stroke_properties(stroke_props, true);

        let clip_path = self.set_paint(&props.paint, || bbox, Some(coverage));
        if let Some(clip_path) = clip_path.as_ref() {
            self.push_clip_path_inner(clip_path, FillRule::NonZero);
        }

        clip_path
    }

    fn finish_run(&mut self, clip_path: Option<BezPath>) {
        if clip_path.is_some() {
            self.ctx.pop_clip();
        }
    }

    fn fill_outline_run(&mut self, glyph_run: &GlyphRun<'_, '_>, props: &DrawProps<'_>) {
        self.ctx.set_fill_rule(convert_fill_rule(FillRule::NonZero));
        self.apply_draw_props(props);
        match &props.paint {
            Paint::Color(color) => {
                self.ctx.set_paint_transform(Affine::IDENTITY);
                let color = self.solid_color(color.to_rgba().to_rgba8());
                let hint = self.hint(glyph_run);
                let use_cache = self.global.glyph_caching
                    && self.global.aliasing_threshold.is_none()
                    && glyph_run.writing_mode() == WritingMode::Horizontal;
                for glyph in glyph_run.glyphs() {
                    let Glyph::Outline(outline) = &**glyph else {
                        continue;
                    };

                    let id = outline.cache_key();
                    let full = props.transform * glyph.transform();
                    // Check the glyph bitmap cache before fetching/cloning the
                    // `Arc<BezPath>` outline on the non-recording fast path.
                    if use_cache && !self.ctx.recording() {
                        let [a, b, c, d, e, f] = full.as_coeffs();
                        let try_hint = hint && b == 0.0 && (MIN_HINTING_PPEM..=MAX_HINTING_PPEM).contains(&(d.abs() * 1000.0));
                        let probe_tf = if try_hint { Affine::new([a, b, c, d, e, f.round()]) } else { full };
                        let hit = super::glyph_cache::lookup(&self.global.glyph_cache.borrow(), id, try_hint, probe_tf);
                        if let Some(placed) = hit {
                            if let Some((cached, x, y)) = placed
                                && !self.misses_target(cached.rect(x, y))
                            {
                                super::glyph_cache::draw_placed_identity_paint(self.ctx, &cached, x, y, color);
                            }
                            continue;
                        }
                    }
                    let (path, transform, hinted) = self.fill_outline(outline, id, full, hint);
                    if !self.ctx.recording()
                        && self.misses_target(transform.transform_rect_bbox(path.control_box()).inflate(1.0, 1.0))
                    {
                        continue;
                    }

                    if use_cache && self.ctx.recording() {
                        // Kept with its unhinted outline too, to be drawn at larger scales
                        // (`DisplayList::serves`).
                        let placed = super::glyph_cache::place(&mut self.global.glyph_cache.borrow_mut(), id, hinted, &path, transform, super::glyph_cache::glyph_budget());
                        let at = match placed {
                            Some(Some((g, x, y))) => GlyphAt::Bitmap(g, x, y),
                            Some(None) => continue,
                            None => GlyphAt::Path(path.clone(), transform),
                        };
                        let [_, b, _, d, ..] = full.as_coeffs();
                        let ppem = (hint && b == 0.0).then_some(d.abs() * 1000.0);
                        let outline = if hinted { self.cached_outline(outline, id) } else { path };
                        self.ctx.record_glyph(GlyphOp { at, id, outline, transform: full, color }, ppem);
                        continue;
                    }
                    // A glyph that can be hinted, drawn as a path: a list keeps its scale.
                    if hint && self.ctx.recording() {
                        self.ctx.scale_bound();
                    }
                    if !use_cache || !self.fill_cached_glyph(id, hinted, &path, transform, color) {
                        self.ctx.set_paint(color);
                        self.ctx.set_transform(transform);
                        self.ctx.fill_path(path.as_ref());
                    }
                }
            }
            Paint::Pattern(_) => {
                // Glyphs that can be hinted, drawn as paths: a list keeps its scale.
                if self.hint(glyph_run) && self.ctx.recording() {
                    self.ctx.scale_bound();
                }
                let outlines = self.transformed_fill_outlines(glyph_run, props.transform);
                let clip_path = self.set_paint(&props.paint, || Self::outline_bbox(&outlines), None);
                if let Some(clip_path) = clip_path.as_ref() {
                    self.push_clip_path_inner(clip_path, FillRule::NonZero);
                }
                for outline in &outlines {
                    self.ctx.fill_path(outline);
                }
                self.finish_run(clip_path);
            }
        }
    }

    fn stroke_outline_run(
        &mut self,
        glyph_run: &GlyphRun<'_, '_>,
        props: &DrawProps<'_>,
        stroke_props: &StrokeProps,
    ) {
        match &props.paint {
            Paint::Color(_) => {
                let clip_path = self.begin_stroke_run(props, stroke_props, Rect::ZERO);
                for glyph in glyph_run.glyphs() {
                    let Glyph::Outline(outline) = &**glyph else {
                        continue;
                    };

                    let outline = self.cached_outline(outline, outline.identifier().cache_key());
                    if !self.ctx.recording() {
                        let stroke = self.ctx.stroke();
                        let extent = stroke.width * 0.5 * stroke.miter_limit.max(std::f64::consts::SQRT_2);
                        let local = glyph.transform().transform_rect_bbox(outline.control_box()).inflate(extent, extent);
                        if self.misses_target(props.transform.transform_rect_bbox(local)) {
                            continue;
                        }
                    }
                    let outline = glyph.transform() * outline.as_ref().clone();
                    self.ctx.stroke_path(&outline);
                }
                self.finish_run(clip_path);
            }
            Paint::Pattern(_) => {
                let outlines = self.transformed_outlines(glyph_run);
                let clip_path =
                    self.begin_stroke_run(props, stroke_props, Self::outline_bbox(&outlines));
                for outline in &outlines {
                    self.ctx.stroke_path(outline);
                }
                self.finish_run(clip_path);
            }
        }
    }

    fn draw_glyphs_individually<'a>(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        let hint = self.hint(glyph_run);
        for glyph in glyph_run.glyphs() {
            let transform = glyph.transform();
            match draw_mode {
                DrawMode::Fill(_) => {
                    Self::fill_glyph(self, glyph, props.clone(), transform, hint);
                }
                DrawMode::Stroke(stroke) => {
                    Self::stroke_glyph(self, glyph, props.clone(), transform, stroke);
                }
                DrawMode::FillAndStroke(_, stroke) => {
                    Self::fill_glyph(self, glyph, props.clone(), transform, hint);
                    Self::stroke_glyph(self, glyph, props.clone(), transform, stroke);
                }
                DrawMode::Invisible => {}
            }
        }
    }

    pub(super) fn draw_glyph_run<'a>(
        &mut self,
        glyph_run: &GlyphRun<'_, 'a>,
        props: DrawProps<'a>,
        draw_mode: &DrawMode,
    ) {
        let outlines_only = glyph_run
            .glyphs()
            .iter()
            .all(|glyph| matches!(&**glyph, Glyph::Outline(_)));

        if !outlines_only {
            self.draw_glyphs_individually(glyph_run, props, draw_mode);

            return;
        }

        match draw_mode {
            DrawMode::Fill(_) => self.fill_outline_run(glyph_run, &props),
            DrawMode::Stroke(stroke) => self.stroke_outline_run(glyph_run, &props, stroke),
            DrawMode::FillAndStroke(_, stroke) => {
                self.fill_outline_run(glyph_run, &props);
                self.stroke_outline_run(glyph_run, &props, stroke);
            }
            DrawMode::Invisible => {}
        }
    }
}

/// A bitmap to paint: a phase index when a strong stamp phase holds it (no refcount traffic),
/// or an owned reference otherwise.
pub(super) enum Bitmap {
    Phase(usize),
    Owned(Arc<super::glyph_cache::CachedGlyph>),
}

enum Phase {
    Blank,
    Strong(Arc<super::glyph_cache::CachedGlyph>),
    Weak(Weak<super::glyph_cache::CachedGlyph>),
}

// Horizontal outline text repeats a small alphabet at one scale. Cache the
// four possible bitmap phases next to the glyph, including a proven blank
// result. A tiny outline can still cover a pixel: only skip it when the
// actual glyph rasterizer produced zero alpha at the selected phase.
pub(super) struct Stamp {
    id: u128,
    linear: [f64; 4],
    bounds: Rect,
    path: Arc<BezPath>,
    hinted: bool,
    phases: [Option<Phase>; 4],
}

impl Stamp {
    pub(super) fn prepare(
        renderer: &Renderer<'_>,
        glyph: &OutlineGlyph,
        id: u128,
        transform: Affine,
        slot: &mut Option<Self>,
        stamp_bytes: &mut usize,
    ) {
        let [a, b, c, d, ..] = transform.as_coeffs();
        let linear = [a, b, c, d];
        if slot.as_ref().is_some_and(|s| s.id == id && s.linear == linear) {
            return;
        }
        if let Some(old) = slot.as_ref() {
            *stamp_bytes = stamp_bytes.saturating_sub(old.strong_bytes());
        }
        let (path, _, hinted) = renderer.fill_outline(glyph, id, transform, true);
        let bounds = Affine::new([a, b, c, d, 0., 0.])
            .transform_rect_bbox(path.control_box())
            .inflate(1., 1.);
        *slot = Some(Self {
            id,
            linear,
            bounds,
            path,
            hinted,
            phases: Default::default(),
        });
    }

    fn strong_bytes(&self) -> usize {
        self.phases
            .iter()
            .filter_map(|phase| match phase {
                Some(Phase::Strong(g)) => Some(g.bytes()),
                _ => None,
            })
            .sum()
    }

    /// The bitmap to paint for the glyph at `transform` on a target of `size`, and where; none
    /// (inner) when it leaves no ink there, or none at all when it has to be drawn as a path.
    pub(super) fn bitmap(
        &mut self,
        renderer: &Renderer<'_>,
        (w, h): (u16, u16),
        transform: Affine,
        stamp_bytes: &mut usize,
    ) -> Option<Option<(Bitmap, i32, i32)>> {
        let [a, b, c, d, e, f] = transform.as_coeffs();
        if self.bounds.x1 + e <= 0. || self.bounds.y1 + f <= 0. || self.bounds.x0 + e >= f64::from(w) || self.bounds.y0 + f >= f64::from(h)
        {
            return Some(None);
        }
        let steps = (e * 4.).round() as i64;
        let phase = steps.rem_euclid(4) as usize;
        let x = steps.div_euclid(4) as i32;
        let y = f.round() as i32;
        if matches!(&self.phases[phase], Some(Phase::Blank)) {
            return Some(None);
        }
        if matches!(&self.phases[phase], Some(Phase::Strong(_))) {
            return Some(Some((Bitmap::Phase(phase), x, y)));
        }
        let cap = (super::glyph_cache::glyph_budget().min(super::glyph_cache::REPLAYED_BYTES) / 4)
            .min(2 * 1024 * 1024);
        let cached = match &self.phases[phase] {
            Some(Phase::Weak(g)) => g.upgrade(),
            _ => None,
        };
        let g = if let Some(g) = cached {
            let bytes = g.bytes();
            if stamp_bytes.saturating_add(bytes) <= cap {
                *stamp_bytes += bytes;
                self.phases[phase] = Some(Phase::Strong(g));
                return Some(Some((Bitmap::Phase(phase), x, y)));
            }
            return Some(Some((Bitmap::Owned(g), x, y)));
        } else {
            let limit = super::glyph_cache::glyph_budget().min(super::glyph_cache::REPLAYED_BYTES);
            let placed = super::glyph_cache::place(
                &mut renderer.global.glyph_cache.borrow_mut(),
                self.id,
                self.hinted,
                &self.path,
                Affine::new([a, b, c, d, phase as f64 / 4., 0.]),
                limit,
            )?;
            let g = placed
                .map(|p| p.0)
                .filter(|g| g.pixmap().data_as_u8_slice().as_chunks::<4>().0.iter().any(|p| p[3] != 0));
            let Some(g) = g else {
                self.phases[phase] = Some(Phase::Blank);
                return Some(None);
            };
            let bytes = g.bytes();
            if stamp_bytes.saturating_add(bytes) <= cap {
                *stamp_bytes += bytes;
                self.phases[phase] = Some(Phase::Strong(g));
                return Some(Some((Bitmap::Phase(phase), x, y)));
            }
            self.phases[phase] = Some(Phase::Weak(Arc::downgrade(&g)));
            g
        };
        Some(Some((Bitmap::Owned(g), x, y)))
    }

    pub(super) fn phase_glyph(&self, phase: usize) -> &super::glyph_cache::CachedGlyph {
        match &self.phases[phase] {
            Some(Phase::Strong(g)) => g,
            _ => unreachable!(),
        }
    }

    pub(super) fn snapshot(&self) -> (u128, [f64; 4], Rect, [u8; 4]) {
        let phases = self.phases.each_ref().map(|p| match p {
            Some(Phase::Blank) => 1,
            Some(Phase::Strong(_)) => 2,
            _ => 0,
        });
        (self.id, self.linear, self.bounds, phases)
    }

    /// Paint `g` (placed at whole pixels `x`, `y`) in `color`.
    pub(super) fn blit(
        renderer: &Renderer<'_>,
        g: &super::glyph_cache::CachedGlyph,
        x: i32,
        y: i32,
        pixels: &mut vello_cpu::Pixmap,
        color: [u8; 4],
    ) {
        let (w, h) = (usize::from(pixels.width()), usize::from(pixels.height()));
        renderer.global.guard.stream(g.bytes() / 4);
        let rect = g.rect(x, y);
        let image = g.pixmap();
        let pixels = pixels.data_as_u8_slice_mut().as_chunks_mut::<4>().0;
        for (row, line) in image
            .data_as_u8_slice()
            .chunks_exact(usize::from(image.width()) * 4)
            .enumerate()
        {
            let y = (rect.y0 as i64 + row as i64) as usize;
            if y >= h {
                continue;
            }
            for (col, src) in line.as_chunks::<4>().0.iter().enumerate() {
                let x = (rect.x0 as i64 + col as i64) as usize;
                if x < w && src[3] != 0 {
                    super::sequential::over(&mut pixels[y * w + x], color, src[3]);
                }
            }
        }
    }

    /// Whether the glyph is proven to leave no ink at every horizontal phase: anywhere it's
    /// placed at this transform (vertically it's snapped to whole pixels).
    pub(super) fn blank(&self) -> bool {
        self.phases.iter().all(|p| matches!(p, Some(Phase::Blank)))
    }

    // Uncached, horizontally stretched glyphs still use the same snapped
    // baseline as the bitmap and the ordinary hinted-outline path.
    pub(super) fn outline_transform(&self, transform: Affine) -> Affine {
        let mut coeffs = transform.as_coeffs();
        if self.hinted {
            coeffs[5] = coeffs[5].round();
        }
        Affine::new(coeffs)
    }

    pub(super) fn outline(&self) -> &BezPath {
        &self.path
    }
}
