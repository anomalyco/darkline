//! Integrate cell descriptions in pattern space. The placement of each cell
//! may be any affine map. Paint the result through the original PDF path: its
//! winding, blend mode, mask and backdrop still belong to the caller.
use super::{Affine, Pixmap, Rect, Renderer, TilingPattern};

mod flat;
mod vector;
use crate::hayro::raster::{ExactFill, paint_exact};
use crate::hayro::render::Guard;
use hayro_interpret::font::GlyphRun;
use hayro_interpret::pattern::Pattern;
use hayro_interpret::{
    BlendMode, CacheKey, ClipPath, Device, DrawMode, DrawProps, FillRule, Image, ImageDrawProps, Paint,
    SoftMask,
};
use kurbo::{BezPath, Cap, Join, PathEl, Point, Shape, Vec2};
use rustc_hash::FxHashMap;
use std::sync::Arc;
use vello_common::flatten::Line;

type Color = [f64; 4]; // premultiplied linear combinations of device components

const MEAN_GRID: u16 = 128;
const MAX_MARK_LINES: usize = 16_384;
const MAX_SCRATCH_PIXELS: usize = 4_000_000;
const MAX_STROKE_WIDTH: f64 = 1e6;
const MAX_DASH_ENTRIES: usize = 1024;
const MAX_DASHES: f64 = 100_000.0;

const EXACT_MAX_VERTS: usize = 64;
const EXACT_EPS: f64 = 1e-16;
/// Curve flattening tolerance for exact cells, relative to the shorter cell step
/// (so a 1x1 cell and a 100x100 cell flatten with the same relative accuracy).
const EXACT_FLATTEN_REL: f64 = 1e-3;
/// Maximum allowed device-space chord error (in pixels) when an exact cell's
/// pre-flattened curve boundary crosses a pixel; beyond this, fall back to the
/// device-space rasterizer.
const EXACT_FLATTEN_PX: f64 = 0.25;
const EXACT_MAX_DEPTH: u32 = 80;
/// Maximum inclusion-exclusion steps when compiling an optional exact cell mean;
/// above this the 128x128 rasterized mean and general raster path are cheaper.
const EXACT_COMPILE_MAX_STEPS: u64 = (MEAN_GRID as u64) * (MEAN_GRID as u64) * 4;
/// Maximum pending signed-region tasks on the explicit evaluation stack (~1 KiB each).
const EXACT_MAX_STACK: usize = 1024;
/// Maximum inclusion-exclusion / tile-copy steps allowed per pixel in exact rendering.
const EXACT_PIXEL_MAX_STEPS: u64 = 16_384;
/// Exact-integrator steps per `Guard` budget unit (shared across all rows/threads).
const EXACT_STEPS_PER_UNIT: u64 = 16;

#[derive(Clone, Copy)]
struct Poly {
    points: [Point; EXACT_MAX_VERTS],
    len: usize,
    bounds: Rect,
}

impl Poly {
    fn empty() -> Self {
        Self {
            points: [Point::ZERO; EXACT_MAX_VERTS],
            len: 0,
            bounds: Rect::ZERO,
        }
    }

    fn push(&mut self, p: Point) -> Option<()> {
        if !p.is_finite() {
            return None;
        }
        if self.len > 0 && self.points[self.len - 1].distance_squared(p) <= 1e-24 {
            return Some(());
        }
        if self.len >= EXACT_MAX_VERTS {
            return None;
        }
        self.points[self.len] = p;
        self.len += 1;
        Some(())
    }

    fn recompute_bounds(&mut self) {
        if self.len == 0 {
            self.bounds = Rect::ZERO;
            return;
        }
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for p in &self.points[..self.len] {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        self.bounds = Rect::new(x0, y0, x1, y1);
    }

    fn signed_area2(&self) -> f64 {
        if self.len < 3 {
            return 0.0;
        }
        let mut sum = 0.0;
        for i in 0..self.len {
            let a = self.points[i];
            let b = self.points[(i + 1) % self.len];
            sum += a.x * b.y - b.x * a.y;
        }
        sum
    }

    fn area(&self) -> f64 {
        (self.signed_area2() * 0.5).abs()
    }

    fn from_slice(points: &[Point]) -> Option<Self> {
        if points.len() < 3 || points.len() > EXACT_MAX_VERTS {
            return None;
        }
        let mut poly = Self::empty();
        for &p in points {
            poly.push(p)?;
        }
        if poly.len < 3 {
            return None;
        }
        if poly.signed_area2() < 0.0 {
            poly.points[..poly.len].reverse();
        }
        poly.recompute_bounds();
        if poly.signed_area2() <= 0.0 {
            return None;
        }
        Some(poly)
    }

    fn from_rect(r: Rect) -> Option<Self> {
        Self::from_slice(&[
            Point::new(r.x0, r.y0),
            Point::new(r.x1, r.y0),
            Point::new(r.x1, r.y1),
            Point::new(r.x0, r.y1),
        ])
    }

    fn transform(&self, m: Affine) -> Option<Self> {
        let mut poly = Self::empty();
        for i in 0..self.len {
            poly.push(m * self.points[i])?;
        }
        if poly.len < 3 {
            return None;
        }
        if poly.signed_area2() < 0.0 {
            poly.points[..poly.len].reverse();
        }
        poly.recompute_bounds();
        if poly.signed_area2() <= 0.0 {
            return None;
        }
        Some(poly)
    }

    fn translate(&self, dx: f64, dy: f64) -> Option<Self> {
        self.transform(Affine::translate((dx, dy)))
    }

    fn contains_point(&self, p: Point) -> bool {
        if self.len < 3 {
            return false;
        }
        for i in 0..self.len {
            let a = self.points[i];
            let b = self.points[(i + 1) % self.len];
            let ex = b.x - a.x;
            let ey = b.y - a.y;
            let cross = ex * (p.y - a.y) - ey * (p.x - a.x);
            let tol = 1e-9 * ex.hypot(ey).max(1.0);
            if cross < -tol {
                return false;
            }
        }
        true
    }

    fn contains_poly(&self, inner: &Poly) -> bool {
        if inner.len < 3 {
            return false;
        }
        let tol = 1e-9 * self.bounds.width().max(self.bounds.height()).max(1.0);
        if inner.bounds.x0 < self.bounds.x0 - tol
            || inner.bounds.x1 > self.bounds.x1 + tol
            || inner.bounds.y0 < self.bounds.y0 - tol
            || inner.bounds.y1 > self.bounds.y1 + tol
        {
            return false;
        }
        for i in 0..inner.len {
            if !self.contains_point(inner.points[i]) {
                return false;
            }
        }
        true
    }

    fn contains_poly_margin(&self, inner: &Poly, margin: f64) -> bool {
        if self.len < 3 || inner.len < 3 {
            return false;
        }
        if inner.bounds.x0 < self.bounds.x0 + margin
            || inner.bounds.x1 > self.bounds.x1 - margin
            || inner.bounds.y0 < self.bounds.y0 + margin
            || inner.bounds.y1 > self.bounds.y1 - margin
        {
            return false;
        }
        for i in 0..self.len {
            let a = self.points[i];
            let b = self.points[(i + 1) % self.len];
            let ex = b.x - a.x;
            let ey = b.y - a.y;
            let min_cross = margin * ex.hypot(ey);
            for j in 0..inner.len {
                let p = inner.points[j];
                if ex * (p.y - a.y) - ey * (p.x - a.x) < min_cross {
                    return false;
                }
            }
        }
        true
    }

    /// True when every vertex of `other` lies at least `margin` outside some edge of
    /// this CCW convex polygon (so the two are guaranteed disjoint even after inflating
    /// this polygon by `margin`).
    fn separates_poly_margin(&self, other: &Poly, margin: f64) -> bool {
        if !rects_overlap(other.bounds, self.bounds.inflate(margin, margin)) {
            return true;
        }
        if self.len < 3 || other.len < 3 {
            return true;
        }
        for i in 0..self.len {
            let a = self.points[i];
            let b = self.points[(i + 1) % self.len];
            let ex = b.x - a.x;
            let ey = b.y - a.y;
            let limit = -margin * ex.hypot(ey);
            if (0..other.len).all(|j| {
                let p = other.points[j];
                ex * (p.y - a.y) - ey * (p.x - a.x) <= limit
            }) {
                return true;
            }
        }
        false
    }

    fn contains_view(&self, view: &View) -> bool {
        if self.len < 3 {
            return false;
        }
        let tol = 1e-9 * self.bounds.width().max(self.bounds.height()).max(1.0);
        if view.bounds.x0 < self.bounds.x0 - tol
            || view.bounds.x1 > self.bounds.x1 + tol
            || view.bounds.y0 < self.bounds.y0 - tol
            || view.bounds.y1 > self.bounds.y1 + tol
        {
            return false;
        }
        view.corners.iter().all(|&p| self.contains_point(p))
    }
}

// A viewport footprint in pattern space. Kept as four raw corners rather than a
// Poly so a very small viewport never collapses through vertex deduplication.
#[derive(Clone, Copy)]
struct View {
    corners: [Point; 4],
    bounds: Rect,
}

impl View {
    fn from_corners(mut corners: [Point; 4]) -> Option<Self> {
        if corners.iter().any(|p| !p.is_finite()) {
            return None;
        }
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for &p in &corners {
            x0 = x0.min(p.x);
            y0 = y0.min(p.y);
            x1 = x1.max(p.x);
            y1 = y1.max(p.y);
        }
        let mut area2 = 0.0;
        for i in 0..4 {
            let a = corners[i];
            let b = corners[(i + 1) % 4];
            area2 += a.x * b.y - b.x * a.y;
        }
        if !area2.is_finite() {
            return None;
        }
        if area2 < 0.0 {
            corners.swap(1, 3);
        }
        Some(Self {
            corners,
            bounds: Rect::new(x0, y0, x1, y1),
        })
    }

    fn transform(&self, m: Affine) -> Option<Self> {
        Self::from_corners([
            m * self.corners[0],
            m * self.corners[1],
            m * self.corners[2],
            m * self.corners[3],
        ])
    }

    fn translate(&self, dx: f64, dy: f64) -> Option<Self> {
        self.transform(Affine::translate((dx, dy)))
    }
}

fn cross_line(a: Point, b: Point, p: Point) -> f64 {
    (b.x - a.x) * (p.y - a.y) - (b.y - a.y) * (p.x - a.x)
}

fn clip_convex(subject: &Poly, clip: &Poly) -> Option<Poly> {
    if subject.len < 3 || clip.len < 3 {
        return None;
    }
    if !rects_overlap(subject.bounds, clip.bounds) {
        return None;
    }
    if clip.contains_poly(subject) {
        return Some(*subject);
    }
    let mut current = *subject;
    for i in 0..clip.len {
        let a = clip.points[i];
        let b = clip.points[(i + 1) % clip.len];
        let mut out = Poly::empty();
        let mut prev = current.points[current.len - 1];
        let mut dprev = cross_line(a, b, prev);
        for j in 0..current.len {
            let cur = current.points[j];
            let dcur = cross_line(a, b, cur);
            let pin = dprev >= 0.0;
            let cin = dcur >= 0.0;
            if cin != pin {
                let denom = dprev - dcur;
                if denom != 0.0 {
                    let t = dprev / denom;
                    let inter = Point::new(prev.x + (cur.x - prev.x) * t, prev.y + (cur.y - prev.y) * t);
                    out.push(inter)?;
                }
            }
            if cin {
                out.push(cur)?;
            }
            prev = cur;
            dprev = dcur;
        }
        if out.len < 3 {
            return None;
        }
        out.recompute_bounds();
        current = out;
    }
    Some(current)
}

#[derive(Clone)]
enum ExactInk {
    Flat(Color),
    Tile(Arc<Cell>, Affine),
}

struct ExactMark {
    adds: Vec<Poly>,
    holes: Vec<Poly>,
    ink: ExactInk,
    mean_color: Color,
    opaque: bool,
    bounds: Rect,
    /// Pattern-space curve flattening tolerance used for this mark, or 0.0 if line-only.
    curve_tol: f64,
    /// Original unflattened path, fill rule, and control-point box for curved marks so
    /// pixels crossing a boundary zoomed past `EXACT_FLATTEN_PX` can be evaluated
    /// against the true Bezier geometry instead of the pre-flattened polygon.
    curve_source: Option<(BezPath, FillRule, Rect)>,
}

struct ExactCell {
    marks: Vec<ExactMark>,
    mean: Color,
    opaque: bool,
}

fn add(dst: &mut Color, src: Color, weight: f64) {
    for (d, s) in dst.iter_mut().zip(src) {
        *d += s * weight;
    }
}

struct Cell {
    bounds: Rect,
    step: Vec2,
    regions: Vec<(Rect, Ink)>,
    general: Option<Vec<GeneralMark>>,
    exact: Option<ExactCell>,
    mean: Color,
}

#[derive(Clone)]
enum Ink {
    Flat(Color),
    Tile(Arc<Cell>, Affine, f64, Color),
}

impl Ink {
    fn mean(&self) -> Color {
        match self {
            Self::Flat(color) => *color,
            Self::Tile(_, _, _, color) => *color,
        }
    }
}

struct Mark {
    path: BezPath,
    rule: FillRule,
    ink: Ink,
}

struct GeneralMark {
    path: BezPath,
    bounds: Rect,
    rule: FillRule,
    ink: Ink,
    convex: Option<vector::ConvexPoly>,
    elements: usize,
}

struct Compiler<'r, 's> {
    renderer: &'r Renderer<'s>,
    cells: FxHashMap<(u128, bool), Arc<Cell>>,
}

struct Collector<'c, 'r, 's> {
    compiler: &'c mut Compiler<'r, 's>,
    marks: Vec<Mark>,
    clips: usize,
    supported: bool,
}

impl Compiler<'_, '_> {
    fn compile(&mut self, pattern: &TilingPattern<'_>, stroke: bool) -> Option<Arc<Cell>> {
        let key = (pattern.cache_key(), stroke);
        if let Some(cell) = self.cells.get(&key) {
            return Some(cell.clone());
        }
        let step = Vec2::new(f64::from(pattern.x_step.abs()), f64::from(pattern.y_step.abs()));
        let bounds = pattern.bbox;
        if !(bounds.is_finite()
            && bounds.width() > 0.
            && bounds.height() > 0.
            && bounds.width() <= step.x
            && bounds.height() <= step.y
            && step.is_finite()
            && pattern.matrix.inverse().is_finite())
        {
            return None;
        }
        let marks = {
            let mut collector = Collector {
                compiler: self,
                marks: Vec::new(),
                clips: 0,
                supported: true,
            };
            let result = pattern.interpret(&mut collector, Affine::IDENTITY, stroke);
            if result.is_none() || !collector.supported {
                return None;
            }
            collector.marks
        };

        let rectilinear = marks.iter().all(|mark| {
            mark.path.segments().all(|seg| match seg {
                kurbo::PathSeg::Line(line) => line.p0.x == line.p1.x || line.p0.y == line.p1.y,
                _ => false,
            })
        });
        let cell = if rectilinear {
            self.compile_rectilinear(bounds, step, marks)?
        } else {
            self.compile_general(bounds, step, marks)?
        };
        let cell = Arc::new(cell);
        self.cells.insert(key, cell.clone());
        Some(cell)
    }

    fn compile_rectilinear(&mut self, bounds: Rect, step: Vec2, marks: Vec<Mark>) -> Option<Cell> {
        // Edges partition the period into disjoint constant-paint rectangles.
        // Winding at any interior point is exact throughout such a rectangle.
        let mut xs = vec![bounds.x0, bounds.x1];
        let mut ys = vec![bounds.y0, bounds.y1];
        let mut edges = 0u64;
        for mark in &marks {
            for seg in mark.path.segments() {
                let kurbo::PathSeg::Line(line) = seg else {
                    return None;
                };
                if line.p0.x != line.p1.x && line.p0.y != line.p1.y {
                    return None;
                }
                xs.push(line.p0.x.clamp(bounds.x0, bounds.x1));
                ys.push(line.p0.y.clamp(bounds.y0, bounds.y1));
                edges += 1;
            }
        }
        for axis in [&mut xs, &mut ys] {
            axis.sort_unstable_by(f64::total_cmp);
            axis.dedup();
        }
        let work = edges
            .saturating_mul(xs.len() as u64)
            .saturating_mul(ys.len() as u64);
        let guard = &self.renderer.global.guard;
        if work > guard.left() || guard.calls_left() == 0 {
            return None;
        }
        guard.charge(work);
        let mut regions: Vec<(Rect, Ink)> = Vec::new();
        let mut mean = [0.; 4];
        for y in ys.windows(2) {
            let mut previous = None;
            for x in xs.windows(2) {
                let rect = Rect::new(x[0], y[0], x[1], y[1]);
                let mut ink = Ink::Flat([0.; 4]);
                let mut top = None;
                for (id, mark) in marks.iter().enumerate() {
                    let winding = mark.path.winding(rect.center());
                    if match mark.rule {
                        FillRule::EvenOdd => winding % 2 == 0,
                        FillRule::NonZero => winding == 0,
                    } {
                        continue;
                    }
                    top = Some(id);
                    if mark.ink.mean()[3] == 1. || ink.mean()[3] == 0. {
                        ink = mark.ink.clone();
                    } else if let (Ink::Flat(bottom), Ink::Flat(color)) = (&ink, &mark.ink) {
                        let mut over = *color;
                        add(&mut over, *bottom, 1. - color[3]);
                        ink = Ink::Flat(over);
                        top = None;
                    } else {
                        return None;
                    }
                }
                if top.is_some() && previous == top && ink.mean()[3] != 0. {
                    regions.last_mut()?.0.x1 = rect.x1;
                } else if ink.mean()[3] != 0. {
                    regions.push((rect, ink));
                }
                previous = top;
            }
        }
        // Integrate the *visible window* of each child, including its phase.
        // A parent can expose just one corner of a much larger child cell.
        for (rect, ink) in &mut regions {
            if let Ink::Tile(child, matrix, opacity, average) = ink {
                let to_pixel = Affine::scale_non_uniform(1. / rect.width(), 1. / rect.height())
                    * Affine::translate(-rect.origin().to_vec2());
                let mut pixel = Raster {
                    guard,
                    width: 1,
                    buf: vec![[0.; 4]],
                    scratch_left: 0,
                };
                let unit = [
                    Point::ZERO,
                    Point::new(1., 0.),
                    Point::new(1., 1.),
                    Point::new(0., 1.),
                ];
                flat::raster(&mut pixel, child, to_pixel * *matrix, &unit, *opacity)?;
                *average = pixel.buf[0].map(f64::from);
            }
            add(&mut mean, ink.mean(), rect.area() / (step.x * step.y));
        }
        Some(Cell {
            bounds,
            step,
            regions,
            general: None,
            exact: None,
            mean,
        })
    }

    fn compile_general(&mut self, bounds: Rect, step: Vec2, marks: Vec<Mark>) -> Option<Cell> {
        let mut general = Vec::with_capacity(marks.len());
        for mark in marks {
            let b = mark.path.control_box();
            if !b.is_finite() {
                return None;
            }
            let convex = vector::convex_polygon(&mark.path);
            let elements = mark.path.elements().len();
            general.push(GeneralMark {
                path: mark.path,
                bounds: b,
                rule: mark.rule,
                ink: mark.ink,
                convex,
                elements,
            });
        }
        let guard = &self.renderer.global.guard;
        let mean = mean_general(&general, bounds, step, guard)?;
        let exact = compile_exact(&general, bounds, step, guard);
        Some(Cell {
            bounds,
            step,
            regions: Vec::new(),
            general: Some(general),
            exact,
            mean,
        })
    }
}

fn mean_general(marks: &[GeneralMark], bounds: Rect, step: Vec2, guard: &Guard) -> Option<Color> {
    let gw = MEAN_GRID;
    let gh = MEAN_GRID;
    let to_grid = Affine::scale_non_uniform(
        f64::from(gw) / bounds.width(),
        f64::from(gh) / bounds.height(),
    ) * Affine::translate(-bounds.origin().to_vec2());
    let grid_w = usize::from(gw);
    let grid_h = usize::from(gh);
    let mut buf = vec![[0f32; 4]; grid_w * grid_h];

    for mark in marks {
        if !rects_overlap(mark.bounds, bounds) {
            continue;
        }
        let dev = to_grid.transform_rect_bbox(mark.bounds);
        if !dev.is_finite() {
            return None;
        }
        let x0 = dev.x0.floor().clamp(0.0, f64::from(gw)) as usize;
        let x1 = dev.x1.ceil().clamp(0.0, f64::from(gw)) as usize;
        let y0 = dev.y0.floor().clamp(0.0, f64::from(gh)) as usize;
        let y1 = dev.y1.ceil().clamp(0.0, f64::from(gh)) as usize;
        if x1 <= x0 || y1 <= y0 {
            continue;
        }
        let w = (x1 - x0) as u16;
        let h = (y1 - y0) as u16;
        let local = Affine::translate((-(x0 as f64), -(y0 as f64))) * to_grid;
        let lines = vector::flatten_closed(
            &mark.path,
            local,
            w,
            h,
            vector::FLATTEN_TOLERANCE,
            MAX_MARK_LINES,
        )?;
        if lines.is_empty() {
            continue;
        }
        let work = exact_work(&lines, w, h);
        if work > guard.left() || guard.calls_left() == 0 {
            return None;
        }
        guard.charge(work);
        let exact = ExactFill::new(&lines, mark.rule == FillRule::EvenOdd, w, h);
        let mut cov = vec![0f32; usize::from(w) * usize::from(h)];
        paint_exact(&exact, &mut cov, 1, guard.cancel.as_ref(), |row, cover| {
            row.copy_from_slice(cover);
        });
        let color = mark.ink.mean();
        for ry in 0..usize::from(h) {
            for rx in 0..usize::from(w) {
                let c = f64::from(cov[ry * usize::from(w) + rx]);
                if c <= 0.0 {
                    continue;
                }
                let dst = &mut buf[(y0 + ry) * grid_w + x0 + rx];
                composite_over(dst, color, c);
            }
        }
    }

    let count = (grid_w * grid_h) as f64;
    let mut sum = [0f64; 4];
    for pixel in &buf {
        for (s, v) in sum.iter_mut().zip(pixel) {
            *s += f64::from(*v);
        }
    }
    let scale = bounds.area() / (step.x * step.y) / count;
    Some(sum.map(|v| v * scale))
}

fn convex_contour(points: &[Point]) -> Option<(Poly, f64)> {
    if points.len() < 3 || points.len() > EXACT_MAX_VERTS {
        return None;
    }
    let mut poly = Poly::empty();
    for &p in points {
        poly.push(p)?;
    }
    if poly.len < 3 {
        return None;
    }
    let area2 = poly.signed_area2();
    if !area2.is_finite() || area2.abs() <= 1e-12 {
        return None;
    }
    let sign = if area2 > 0.0 { 1.0 } else { -1.0 };
    if area2 < 0.0 {
        poly.points[..poly.len].reverse();
    }
    poly.recompute_bounds();
    let n = poly.len;
    for i in 0..n {
        let a = poly.points[i];
        let b = poly.points[(i + 1) % n];
        let ex = b.x - a.x;
        let ey = b.y - a.y;
        if ex * ex + ey * ey <= 1e-24 {
            return None;
        }
        let tol = 1e-8 * ex.hypot(ey).max(1.0);
        for j in 0..n {
            if j == i || j == (i + 1) % n {
                continue;
            }
            if cross_line(a, b, poly.points[j]) < -tol {
                return None;
            }
        }
    }
    Some((poly, sign))
}

fn classify_contours(contours: Vec<(Poly, f64)>, rule: FillRule) -> Option<(Vec<Poly>, Vec<Poly>)> {
    let n = contours.len();
    if n == 0 {
        return None;
    }
    let mut contains = vec![vec![false; n]; n];
    for j in 0..n {
        for i in 0..n {
            if i != j && contours[j].0.contains_poly(&contours[i].0) {
                contains[j][i] = true;
            }
        }
    }
    for i in 0..n {
        for j in (i + 1)..n {
            if contains[i][j] && contains[j][i] {
                return None;
            }
        }
    }
    let mut depth = vec![0usize; n];
    let mut parent = vec![usize::MAX; n];
    for i in 0..n {
        for j in 0..n {
            if contains[j][i] {
                depth[i] += 1;
                parent[i] = j;
            }
        }
        if depth[i] > 1 {
            return None;
        }
    }
    for i in 0..n {
        for j in (i + 1)..n {
            if contains[i][j] || contains[j][i] {
                continue;
            }
            let min_area = contours[i].0.area().min(contours[j].0.area());
            if min_area <= 0.0 {
                return None;
            }
            if let Some(inter) = clip_convex(&contours[i].0, &contours[j].0)
                && inter.area() > 1e-7 * min_area
            {
                return None;
            }
        }
    }
    let mut adds = Vec::new();
    let mut holes = Vec::new();
    for i in 0..n {
        let (poly, sign) = &contours[i];
        match rule {
            FillRule::EvenOdd => {
                if depth[i] == 0 {
                    adds.push(*poly);
                } else {
                    holes.push(*poly);
                }
            }
            FillRule::NonZero => {
                if depth[i] == 0 {
                    adds.push(*poly);
                } else {
                    let p = parent[i];
                    if p >= n {
                        return None;
                    }
                    if *sign == -contours[p].1 {
                        holes.push(*poly);
                    }
                }
            }
        }
    }
    if adds.is_empty() {
        return None;
    }
    for hole in &holes {
        let mut count = 0usize;
        for add in &adds {
            if add.contains_poly(hole) {
                count += 1;
            }
        }
        if count != 1 {
            return None;
        }
    }
    Some((adds, holes))
}

fn union_poly_bounds(polys: &[Poly]) -> Option<Rect> {
    let first = polys.first()?;
    let mut r = first.bounds;
    for p in &polys[1..] {
        r = Rect::new(
            r.x0.min(p.bounds.x0),
            r.y0.min(p.bounds.y0),
            r.x1.max(p.bounds.x1),
            r.y1.max(p.bounds.y1),
        );
    }
    Some(r)
}

/// True if `path` contains a quadratic or cubic segment whose control points deviate
/// from its endpoint chord by more than `eps` (straight-line Beziers are exact chords).
fn has_non_linear_curve(path: &BezPath, eps: f64) -> bool {
    let off_chord = |a: Point, b: Point, p: Point| -> bool {
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let len2 = dx * dx + dy * dy;
        if len2 > 1e-24 {
            let cross = (p.x - a.x) * dy - (p.y - a.y) * dx;
            cross * cross > eps * eps * len2
        } else {
            let px = p.x - a.x;
            let py = p.y - a.y;
            px * px + py * py > eps * eps
        }
    };
    let mut cur = Point::ZERO;
    let mut start = Point::ZERO;
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                cur = p;
                start = p;
            }
            PathEl::LineTo(p) => cur = p,
            PathEl::QuadTo(c, p) => {
                if off_chord(cur, p, c) {
                    return true;
                }
                cur = p;
            }
            PathEl::CurveTo(c1, c2, p) => {
                if off_chord(cur, p, c1) || off_chord(cur, p, c2) {
                    return true;
                }
                cur = p;
            }
            PathEl::ClosePath => cur = start,
        }
    }
    false
}

fn compile_exact(general: &[GeneralMark], bounds: Rect, step: Vec2, guard: &Guard) -> Option<ExactCell> {
    let min_step = step.x.min(step.y);
    if !(min_step.is_finite() && min_step > 1e-6) {
        return None;
    }
    let tol_x = 1e-4 * step.x;
    let tol_y = 1e-4 * step.y;
    if (bounds.width() - step.x).abs() > tol_x || (bounds.height() - step.y).abs() > tol_y {
        return None;
    }
    // Scale-invariant for small cells (e.g. 1x1), and never coarser than 0.1 units
    // for large cells (e.g. 1000x1000).
    let flatten_tol = (min_step * EXACT_FLATTEN_REL).min(0.1);
    let mut marks: Vec<ExactMark> = Vec::new();
    for mark in general {
        let has_curves = has_non_linear_curve(&mark.path, min_step * 1e-12);
        let contours = vector::flatten_contours(&mark.path, flatten_tol)?;
        if contours.len() > 64 {
            return None;
        }
        if contours.is_empty() {
            continue;
        }
        let mut pieces = Vec::with_capacity(contours.len());
        for contour in contours {
            pieces.push(convex_contour(&contour)?);
        }
        let (adds, holes) = classify_contours(pieces, mark.rule)?;
        let (ink, mean_color, opaque) = match &mark.ink {
            Ink::Flat(color) => {
                if (color[3] - 1.0).abs() > 1e-6 {
                    return None;
                }
                (ExactInk::Flat(*color), *color, true)
            }
            Ink::Tile(child, matrix, opacity, _) => {
                if (opacity - 1.0).abs() > 1e-6 || !matrix.inverse().is_finite() {
                    return None;
                }
                let child_exact = child.exact.as_ref()?;
                if !child_exact.mean.iter().all(|v| v.is_finite()) {
                    return None;
                }
                (
                    ExactInk::Tile(child.clone(), *matrix),
                    child_exact.mean,
                    child_exact.opaque,
                )
            }
        };
        let mark_bounds = union_poly_bounds(&adds)?;
        marks.push(ExactMark {
            adds,
            holes,
            ink,
            mean_color,
            opaque,
            bounds: mark_bounds,
            curve_tol: if has_curves { flatten_tol } else { 0.0 },
            curve_source: has_curves.then(|| (mark.path.clone(), mark.rule, mark.bounds)),
        });
    }
    if marks.is_empty() {
        return None;
    }
    for (idx, mark) in marks.iter().enumerate() {
        let ExactInk::Tile(child, _) = &mark.ink else {
            continue;
        };
        if marks[..idx].iter().any(|p| matches!(&p.ink, ExactInk::Flat(_))) {
            return None;
        }
        if !child.exact.as_ref()?.opaque
            && marks[..idx].iter().any(|p| rects_overlap(p.bounds, mark.bounds))
        {
            return None;
        }
    }
    let bounds_poly = Poly::from_rect(bounds)?;
    let initial = guard.left().min(EXACT_COMPILE_MAX_STEPS);
    let mut budget = initial;
    let covered = flat_stack_integral(&marks, marks.len(), &bounds_poly, true, &mut budget);
    let integral = covered.and_then(|c| {
        let i = flat_stack_integral(&marks, marks.len(), &bounds_poly, false, &mut budget)?;
        Some((c, i))
    });
    guard.charge(initial - budget);
    let (covered, integral) = integral?;
    let opaque = covered[3] >= bounds.area() * (1.0 - 1e-6);
    let step_area = step.x * step.y;
    if !(step_area.is_finite() && step_area > 0.0) {
        return None;
    }
    let mean = [
        integral[0] / step_area,
        integral[1] / step_area,
        integral[2] / step_area,
        integral[3] / step_area,
    ];
    if !mean.iter().all(|v| v.is_finite()) {
        return None;
    }
    Some(ExactCell { marks, mean, opaque })
}

/// Iterative, bounded inclusion-exclusion integral of `marks[..up_to]` over `region`.
/// Uses an explicit stack of signed `(up_to, region, weight)` tasks so call-stack depth
/// is independent of mark count, and short-circuits when an opaque mark covers `region`
/// so nested opaque stacks stay linear instead of exponential.
fn flat_stack_integral(
    marks: &[ExactMark],
    up_to: usize,
    region: &Poly,
    opaque_only: bool,
    budget: &mut u64,
) -> Option<Color> {
    if up_to == 0 || region.len < 3 {
        return Some([0.; 4]);
    }
    let mut total = [0.; 4];
    let mut stack: Vec<(usize, Poly, f64)> = vec![(up_to, *region, 1.0)];
    while let Some((mut k, reg, weight)) = stack.pop() {
        while k > 0 {
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            k -= 1;
            let mark = &marks[k];
            if (opaque_only && !mark.opaque) || !rects_overlap(reg.bounds, mark.bounds) {
                continue;
            }
            if mark.holes.iter().any(|hole| hole.contains_poly(&reg)) {
                continue;
            }
            let color = if opaque_only { [0., 0., 0., 1.] } else { mark.mean_color };
            if mark.opaque && mark.adds.iter().any(|add| add.contains_poly(&reg)) {
                add_color(&mut total, color, weight * reg.area());
                for hole in &mark.holes {
                    if !rects_overlap(reg.bounds, hole.bounds) {
                        continue;
                    }
                    if *budget == 0 {
                        return None;
                    }
                    *budget -= 1;
                    let Some(piece) = clip_convex(&reg, hole) else {
                        continue;
                    };
                    let area = piece.area();
                    if area <= EXACT_EPS {
                        continue;
                    }
                    add_color(&mut total, color, -weight * area);
                    if k > 0 {
                        if stack.len() >= EXACT_MAX_STACK {
                            return None;
                        }
                        stack.push((k, piece, weight));
                    }
                }
                break;
            }
            // Push the remaining base region first (only if any piece branches) so the
            // smaller clipped pieces are drained before scanning further marks on `reg`.
            let mut branched = false;
            for (list, sign) in [(&mark.adds, 1.0), (&mark.holes, -1.0)] {
                for poly in list {
                    if !rects_overlap(reg.bounds, poly.bounds) {
                        continue;
                    }
                    if *budget == 0 {
                        return None;
                    }
                    *budget -= 1;
                    let Some(piece) = clip_convex(&reg, poly) else {
                        continue;
                    };
                    let area = piece.area();
                    if area <= EXACT_EPS {
                        continue;
                    }
                    add_color(&mut total, color, weight * sign * area);
                    if k > 0 {
                        if !branched {
                            if stack.len() >= EXACT_MAX_STACK {
                                return None;
                            }
                            stack.push((k, reg, weight));
                            branched = true;
                        }
                        if stack.len() >= EXACT_MAX_STACK {
                            return None;
                        }
                        stack.push((k, piece, -weight * sign));
                    }
                }
            }
            if branched {
                break;
            }
        }
    }
    Some(total)
}

/// Inclusive tile-copy index range covering `bbox`, returning `None` if non-finite,
/// out of `i64` range, or exceeding the per-region copy limit.
fn tile_copy_range(bbox: Rect, bounds: Rect, step: Vec2) -> Option<Option<(i64, i64, i64, i64)>> {
    const LIMIT: f64 = 1e15;
    let fx0 = ((bbox.x0 - bounds.x1) / step.x).floor();
    let fx1 = ((bbox.x1 - bounds.x0) / step.x).floor();
    let fy0 = ((bbox.y0 - bounds.y1) / step.y).floor();
    let fy1 = ((bbox.y1 - bounds.y0) / step.y).floor();
    if !(fx0.is_finite()
        && fx1.is_finite()
        && fy0.is_finite()
        && fy1.is_finite()
        && fx0.abs() < LIMIT
        && fx1.abs() < LIMIT
        && fy0.abs() < LIMIT
        && fy1.abs() < LIMIT)
    {
        return None;
    }
    let kx0 = (fx0 as i64) + 1;
    let kx1 = fx1 as i64;
    let ky0 = (fy0 as i64) + 1;
    let ky1 = fy1 as i64;
    if kx1 < kx0 || ky1 < ky0 {
        return Some(None);
    }
    let cols = kx1.abs_diff(kx0).saturating_add(1);
    let rows = ky1.abs_diff(ky0).saturating_add(1);
    if cols.saturating_mul(rows) > 4096 {
        return None;
    }
    Some(Some((kx0, kx1, ky0, ky1)))
}

fn exact_work(lines: &[Line], w: u16, h: u16) -> u64 {
    let pixels = u64::from(w) * u64::from(h);
    let mut crossings = 0u64;
    for line in lines {
        let dy = f64::from((line.p1.y - line.p0.y).abs());
        crossings = crossings.saturating_add((dy * 2.0).ceil() as u64 + 1);
    }
    pixels
        .div_ceil(10)
        .saturating_add(crossings.div_ceil(4))
        .saturating_add((lines.len() as u64).div_ceil(4))
}

fn composite_over(dst: &mut [f32; 4], src: Color, k: f64) {
    if k <= 0.0 {
        return;
    }
    let alpha = src[3] * k;
    let inv = 1.0 - alpha;
    for i in 0..4 {
        dst[i] = (src[i] * k + f64::from(dst[i]) * inv) as f32;
    }
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x0 < b.x1 && a.x1 > b.x0 && a.y0 < b.y1 && a.y1 > b.y0
}

fn close_fill_path(path: &BezPath) -> BezPath {
    let mut closed = BezPath::new();
    let mut open = false;
    for el in path.iter() {
        if matches!(el, PathEl::MoveTo(_)) && open {
            closed.close_path();
        }
        open = !matches!(el, PathEl::ClosePath);
        closed.push(el);
    }
    if open {
        closed.close_path();
    }
    closed
}

fn degenerate_point(sub: &[PathEl]) -> Option<Point> {
    let Some(PathEl::MoveTo(first)) = sub.first() else {
        return None;
    };
    let first = *first;
    let mut segment = false;
    let mut same = true;
    for el in &sub[1..] {
        match el {
            PathEl::MoveTo(p) => {
                segment = true;
                same &= *p == first;
            }
            PathEl::LineTo(p) => {
                segment = true;
                same &= *p == first;
            }
            PathEl::QuadTo(c, p) => {
                segment = true;
                same &= *c == first && *p == first;
            }
            PathEl::CurveTo(c1, c2, p) => {
                segment = true;
                same &= *c1 == first && *c2 == first && *p == first;
            }
            PathEl::ClosePath => segment = true,
        }
    }
    (same && segment).then_some(first)
}

fn max_factor(transform: &Affine) -> f64 {
    let [a, b, c, d, ..] = transform.as_coeffs();
    a.hypot(b).max(c.hypot(d))
}

impl Collector<'_, '_, '_> {
    fn resolve_ink(&mut self, paint: Paint<'_>, stroke: bool) -> Option<Ink> {
        match paint {
            Paint::Color(color) => {
                let r = self.compiler.renderer;
                if r.theme == crate::PageTheme::Original && r.shape == 0 {
                    let [cr, cg, cb, ca] = color.to_rgba().components().map(f64::from);
                    Some(Ink::Flat([cr * ca, cg * ca, cb * ca, ca]))
                } else {
                    let rgba = r.solid_color(color.to_rgba().to_rgba8());
                    Some(Ink::Flat(rgba.premultiply().components.map(f64::from)))
                }
            }
            Paint::Pattern(p) => {
                let Pattern::Tiling(t) = *p else { return None };
                let cell = self.compiler.compile(&t, stroke)?;
                let opacity = f64::from(t.opacity);
                let average = cell.mean.map(|c| c * opacity);
                Some(Ink::Tile(cell, t.matrix, opacity, average))
            }
        }
    }

    fn mark(&mut self, path: &BezPath, props: DrawProps<'_>, mode: &DrawMode) -> Option<()> {
        if props.soft_mask.is_some() || props.blend_mode != BlendMode::Normal || !props.transform.is_finite()
        {
            return None;
        }
        match mode {
            DrawMode::Fill(rule) => {
                let mut closed = close_fill_path(path);
                closed.apply_affine(props.transform);
                if !closed.is_finite() {
                    return None;
                }
                let ink = self.resolve_ink(props.paint, false)?;
                self.marks.push(Mark {
                    path: closed,
                    rule: *rule,
                    ink,
                });
                Some(())
            }
            DrawMode::Stroke(s) => self.mark_stroke(path, props.transform, props.paint, s),
            _ => None,
        }
    }

    fn mark_stroke(
        &mut self,
        path: &BezPath,
        transform: Affine,
        paint: Paint<'_>,
        s: &hayro_interpret::StrokeProps,
    ) -> Option<()> {
        if s.dash_array.is_empty()
            && s.line_width > 0.
            && s.line_join == Join::Miter
            && s.miter_limit >= std::f32::consts::SQRT_2
        {
            let rect = path.bounding_box();
            if path.elements() == rect.to_path(0.1).elements() {
                let half = f64::from(s.line_width) / 2.;
                let mut outline = rect.inflate(half, half).to_path(0.1);
                if rect.width() > 2. * half && rect.height() > 2. * half {
                    outline.extend(rect.inflate(-half, -half).path_elements(0.1));
                }
                outline.apply_affine(transform);
                if !outline.is_finite() {
                    return None;
                }
                let ink = self.resolve_ink(paint, true)?;
                self.marks.push(Mark {
                    path: outline,
                    rule: FillRule::EvenOdd,
                    ink,
                });
                return Some(());
            }
        }

        let width = f64::from(s.line_width);
        if !s.line_width.is_finite()
            || width <= 0.0
            || width > MAX_STROKE_WIDTH
            || !s.miter_limit.is_finite()
            || s.miter_limit < 1.0
            || !s.dash_offset.is_finite()
        {
            return None;
        }
        let scale = max_factor(&transform);
        if !(scale > 0.0) || !scale.is_finite() || width * scale > MAX_STROKE_WIDTH {
            return None;
        }
        let tolerance = 0.05 / scale.max(1e-12);

        if s.dash_array.len() > MAX_DASH_ENTRIES {
            return None;
        }
        let mut dash_entries: kurbo::Dashes = kurbo::Dashes::new();
        let mut dash_sum = 0.0;
        for &d in &s.dash_array {
            if !d.is_finite() || d < 0.0 {
                return None;
            }
            let v = if d == 0.0 { f64::from(0.01_f32) } else { f64::from(d) };
            dash_sum += v;
            dash_entries.push(v);
        }
        if !dash_entries.is_empty() && !(dash_sum > 0.0) {
            return None;
        }
        if !dash_entries.is_empty() {
            let mut length = 0.0;
            let mut current = Point::ZERO;
            let mut start = Point::ZERO;
            for el in path.iter() {
                match el {
                    PathEl::MoveTo(p) => {
                        current = p;
                        start = p;
                    }
                    PathEl::LineTo(p) => {
                        length += current.distance(p);
                        current = p;
                    }
                    PathEl::QuadTo(c, p) => {
                        length += current.distance(c) + c.distance(p);
                        current = p;
                    }
                    PathEl::CurveTo(c1, c2, p) => {
                        length += current.distance(c1) + c1.distance(c2) + c2.distance(p);
                        current = p;
                    }
                    PathEl::ClosePath => {
                        length += current.distance(start);
                        current = start;
                    }
                }
            }
            if !length.is_finite() {
                return None;
            }
            let odd = s.dash_array.len() % 2 == 1;
            let cycle = if odd { dash_sum * 2.0 } else { dash_sum };
            let per_cycle = if odd {
                s.dash_array.len() * 2
            } else {
                s.dash_array.len()
            };
            let pieces = ((length / cycle).ceil() + 1.0) * per_cycle as f64;
            if !pieces.is_finite() || pieces > MAX_DASHES {
                return None;
            }
        }

        let stroke = kurbo::Stroke {
            width,
            join: s.line_join,
            miter_limit: f64::from(s.miter_limit),
            start_cap: s.line_cap,
            end_cap: s.line_cap,
            dash_pattern: dash_entries,
            dash_offset: f64::from(s.dash_offset),
        };
        let half = width / 2.0;
        let mut outline = BezPath::new();
        let mut has_outline = false;
        for sub in path.subpaths() {
            if sub.len() <= 1 {
                continue;
            }
            if let Some(p) = degenerate_point(sub) {
                if !s.dash_array.is_empty() {
                    if s.line_cap == Cap::Round {
                        return None;
                    }
                    continue;
                }
                if s.line_cap == Cap::Round {
                    let circle = kurbo::Circle::new(p, half);
                    let count = circle.path_elements(tolerance).count();
                    if outline.elements().len().saturating_add(count) > MAX_MARK_LINES * 8 {
                        return None;
                    }
                    outline.extend(circle.path_elements(tolerance));
                    has_outline = true;
                }
                continue;
            }
            let stroked = kurbo::stroke(
                sub.iter().copied(),
                &stroke,
                &kurbo::StrokeOpts::default(),
                tolerance,
            );
            let count = stroked.elements().len();
            if count == 0 {
                continue;
            }
            if outline.elements().len().saturating_add(count) > MAX_MARK_LINES * 8 {
                return None;
            }
            let work = (count as u64).div_ceil(2) + 1;
            {
                let guard = &self.compiler.renderer.global.guard;
                if work > guard.left() || guard.calls_left() == 0 {
                    return None;
                }
                guard.charge(work);
            }
            outline.extend(stroked);
            has_outline = true;
        }
        if !has_outline {
            return Some(());
        }
        outline.apply_affine(transform);
        if !outline.is_finite() {
            return None;
        }
        let ink = self.resolve_ink(paint, true)?;
        self.marks.push(Mark {
            path: outline,
            rule: FillRule::NonZero,
            ink,
        });
        Some(())
    }
}

impl<'a> Device<'a> for Collector<'_, '_, '_> {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        self.compiler
            .renderer
            .global
            .guard
            .charge(path.elements().len() as u64 + 1);
        if self.supported && self.mark(path, props, mode).is_none() {
            self.supported = false;
        }
    }
    fn push_clip_path(&mut self, _: &ClipPath) {
        self.clips += 1;
        self.supported &= self.clips == 1;
    }
    fn pop_clip(&mut self) {
        self.clips = self.clips.saturating_sub(1);
    }
    fn push_transparency_group(&mut self, _: f32, _: Option<SoftMask<'a>>, _: BlendMode) {
        self.supported = false;
    }
    fn pop_transparency_group(&mut self) {}
    fn draw_glyph_run(&mut self, _: &GlyphRun<'_, 'a>, _: DrawProps<'a>, _: &DrawMode) {
        self.supported = false;
    }
    fn draw_image(&mut self, _: Image<'a, '_>, _: ImageDrawProps<'a>) {
        self.supported = false;
    }
}

fn add_color(dst: &mut [f64; 4], src: [f64; 4], sign: f64) {
    for k in 0..4 {
        dst[k] += sign * src[k];
    }
}

fn view_tolerance(bounds: Rect) -> f64 {
    1e-9 * bounds.width().max(bounds.height()).max(1.0)
}

fn rects_overlap_or_touch(a: Rect, b: Rect, tol: f64) -> bool {
    a.x0 <= b.x1 + tol && a.x1 >= b.x0 - tol && a.y0 <= b.y1 + tol && a.y1 >= b.y0 - tol
}

fn poly_intersects_view(poly: &Poly, view: &View) -> bool {
    if poly.len < 3 {
        return false;
    }
    if !rects_overlap_or_touch(poly.bounds, view.bounds, view_tolerance(poly.bounds)) {
        return false;
    }
    for i in 0..poly.len {
        let a = poly.points[i];
        let b = poly.points[(i + 1) % poly.len];
        let dx = b.x - a.x;
        let dy = b.y - a.y;
        let tol = 1e-9 * dx.hypot(dy).max(1.0);
        if view.corners.iter().all(|&p| cross_line(a, b, p) < -tol) {
            return false;
        }
    }
    let mut has_edge = false;
    for i in 0..4 {
        let a = view.corners[i];
        let b = view.corners[(i + 1) % 4];
        let len = (b.x - a.x).hypot(b.y - a.y);
        if len <= 0.0 {
            continue;
        }
        has_edge = true;
        let tol = len * 1e-9;
        if poly.points[..poly.len]
            .iter()
            .all(|&p| cross_line(a, b, p) < -tol)
        {
            return false;
        }
    }
    if !has_edge {
        return poly.contains_point(view.corners[0]);
    }
    true
}

fn mark_covers_view(mark: &ExactMark, view: &View) -> bool {
    let tol = view_tolerance(mark.bounds);
    for add in &mark.adds {
        if !add.contains_view(view) {
            continue;
        }
        for hole in &mark.holes {
            if !rects_overlap_or_touch(hole.bounds, view.bounds, tol) {
                continue;
            }
            if poly_intersects_view(hole, view) {
                return false;
            }
        }
        return true;
    }
    false
}

fn mark_may_intersect(mark: &ExactMark, view: &View) -> bool {
    let tol = view_tolerance(mark.bounds);
    if !rects_overlap_or_touch(mark.bounds, view.bounds, tol) {
        return false;
    }
    if mark.holes.iter().any(|hole| hole.contains_view(view)) {
        return false;
    }
    for add in &mark.adds {
        if !rects_overlap_or_touch(add.bounds, view.bounds, tol) {
            continue;
        }
        if poly_intersects_view(add, view) {
            return true;
        }
    }
    false
}

fn mark_integral(
    mark: &ExactMark,
    piece: &Poly,
    matrix: Affine,
    det: f64,
    depth: u32,
    budget: &mut u64,
) -> Option<[f64; 4]> {
    match &mark.ink {
        ExactInk::Flat(color) => {
            let area = piece.area() * det;
            if !(area.is_finite() && area > 0.0) {
                return None;
            }
            Some([color[0] * area, color[1] * area, color[2] * area, color[3] * area])
        }
        ExactInk::Tile(child, child_matrix) => {
            integrate_tile_region(child, *child_matrix, matrix, piece, depth, budget)
        }
    }
}

fn integrate_tile_region(
    child: &Arc<Cell>,
    child_matrix: Affine,
    parent_matrix: Affine,
    region_parent: &Poly,
    depth: u32,
    budget: &mut u64,
) -> Option<[f64; 4]> {
    if depth > EXACT_MAX_DEPTH {
        return None;
    }
    let child_exact = child.exact.as_ref()?;
    let m_dev = parent_matrix * child_matrix;
    let det_parent = parent_matrix.determinant().abs();
    if !(det_parent.is_finite() && det_parent > 0.0) {
        return None;
    }
    let [a, b, c, d, ..] = m_dev.as_coeffs();
    let w = a.hypot(b) * child.step.x;
    let h = c.hypot(d) * child.step.y;
    if !(w.is_finite() && h.is_finite()) {
        return None;
    }
    if w * h <= 0.5 {
        let area_dev = region_parent.area() * det_parent;
        let mean = child_exact.mean;
        return Some([
            mean[0] * area_dev,
            mean[1] * area_dev,
            mean[2] * area_dev,
            mean[3] * area_dev,
        ]);
    }
    let inv = child_matrix.inverse();
    if !inv.is_finite() {
        return None;
    }
    let q = region_parent.transform(inv)?;
    let bbox = q.bounds;
    let bounds = child.bounds;
    let step = child.step;
    if bbox.x0 >= bounds.x0 && bbox.x1 <= bounds.x1 && bbox.y0 >= bounds.y0 && bbox.y1 <= bounds.y1 {
        return integrate_cell_region(child, child_exact, &q, m_dev, depth + 1, budget);
    }
    let Some((kx0, kx1, ky0, ky1)) = tile_copy_range(bbox, bounds, step)? else {
        return Some([0.; 4]);
    };
    let mut total = [0.; 4];
    for j in ky0..=ky1 {
        let oy = j as f64 * step.y;
        for i in kx0..=kx1 {
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            let ox = i as f64 * step.x;
            let rect = Rect::new(bounds.x0 + ox, bounds.y0 + oy, bounds.x1 + ox, bounds.y1 + oy);
            if !rects_overlap(q.bounds, rect) {
                continue;
            }
            let rect_poly = Poly::from_rect(rect)?;
            let Some(piece) = clip_convex(&q, &rect_poly) else {
                continue;
            };
            if piece.area() <= EXACT_EPS {
                continue;
            }
            let local = piece.translate(-ox, -oy)?;
            let m_cur = m_dev * Affine::translate((ox, oy));
            let val = integrate_cell_region(child, child_exact, &local, m_cur, depth + 1, budget)?;
            add_color(&mut total, val, 1.0);
        }
    }
    Some(total)
}

fn integrate_cell_region(
    cell: &Cell,
    exact: &ExactCell,
    region: &Poly,
    matrix: Affine,
    depth: u32,
    budget: &mut u64,
) -> Option<[f64; 4]> {
    if depth > EXACT_MAX_DEPTH || region.len < 3 {
        return None;
    }
    let det = matrix.determinant().abs();
    if !(det.is_finite() && det > 0.0) {
        return None;
    }
    let [a, b, c, d, ..] = matrix.as_coeffs();
    let w = a.hypot(b) * cell.step.x;
    let h = c.hypot(d) * cell.step.y;
    if !(w.is_finite() && h.is_finite()) {
        return None;
    }
    if w * h <= 0.5 {
        let area_dev = region.area() * det;
        let mean = exact.mean;
        return Some([
            mean[0] * area_dev,
            mean[1] * area_dev,
            mean[2] * area_dev,
            mean[3] * area_dev,
        ]);
    }
    integrate_marks(exact, exact.marks.len(), region, matrix, depth, budget)
}

fn integrate_marks(
    exact: &ExactCell,
    up_to: usize,
    region: &Poly,
    matrix: Affine,
    depth: u32,
    budget: &mut u64,
) -> Option<[f64; 4]> {
    if up_to == 0 || region.len < 3 {
        return Some([0.; 4]);
    }
    if depth > EXACT_MAX_DEPTH {
        return None;
    }
    let det = matrix.determinant().abs();
    if !(det.is_finite() && det > 0.0) {
        return None;
    }
    let scale = max_factor(&matrix);
    let mut total = [0.; 4];
    let mut stack: Vec<(usize, Poly, f64)> = Vec::new();
    let mut next = Some((up_to, *region, 1.0));
    while let Some((mut k, reg, weight)) = next.take().or_else(|| stack.pop()) {
        while k > 0 {
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            k -= 1;
            let mark = &exact.marks[k];
            let coarse_curve = mark.curve_tol > 0.0 && mark.curve_tol * scale > EXACT_FLATTEN_PX;
            if coarse_curve {
                let Some((src_path, src_rule, ctrl_box)) = &mark.curve_source else {
                    return None;
                };
                let t = mark.curve_tol;
                if !rects_overlap(reg.bounds, *ctrl_box)
                    || mark.adds.iter().all(|add| add.separates_poly_margin(&reg, t))
                {
                    continue;
                }
                if mark.holes.iter().any(|hole| hole.contains_poly_margin(&reg, t)) {
                    continue;
                }
                let inside_add = mark.adds.iter().any(|add| add.contains_poly_margin(&reg, t));
                let clear_of_holes = mark
                    .holes
                    .iter()
                    .all(|hole| hole.separates_poly_margin(&reg, t));
                if !(inside_add && clear_of_holes) {
                    // Evaluate the true Bezier curve on a 4x4 subpixel partition of `reg`
                    // (or a single centroid test if `reg` is already <= 1/16 px^2).
                    let cost = src_path.elements().len() as u64 + 1;
                    let hit = |p: Point| -> bool {
                        let w = src_path.winding(p);
                        match src_rule {
                            FillRule::NonZero => w != 0,
                            FillRule::EvenOdd => (w & 1) != 0,
                        }
                    };
                    let centroid = |poly: &Poly| -> Point {
                        let mut sx = 0.0;
                        let mut sy = 0.0;
                        for i in 0..poly.len {
                            sx += poly.points[i].x;
                            sy += poly.points[i].y;
                        }
                        let inv_n = 1.0 / (poly.len as f64);
                        Point::new(sx * inv_n, sy * inv_n)
                    };
                    if reg.area() * det <= 1.0 / 16.0 {
                        if *budget < cost {
                            return None;
                        }
                        *budget -= cost;
                        if hit(centroid(&reg)) {
                            let val = mark_integral(mark, &reg, matrix, det, depth + 1, budget)?;
                            add_color(&mut total, val, weight);
                            if mark.opaque {
                                break;
                            }
                        }
                        continue;
                    }
                    const SUB: usize = 4;
                    let b = reg.bounds;
                    let dx = b.width() / SUB as f64;
                    let dy = b.height() / SUB as f64;
                    if !(dx.is_finite() && dy.is_finite() && dx > 0.0 && dy > 0.0) {
                        return None;
                    }
                    for sy in 0..SUB {
                        let y0 = b.y0 + sy as f64 * dy;
                        let y1 = if sy + 1 == SUB { b.y1 } else { y0 + dy };
                        for sx in 0..SUB {
                            let x0 = b.x0 + sx as f64 * dx;
                            let x1 = if sx + 1 == SUB { b.x1 } else { x0 + dx };
                            let Some(cell_poly) = Poly::from_rect(Rect::new(x0, y0, x1, y1)) else {
                                continue;
                            };
                            let Some(sub) = clip_convex(&reg, &cell_poly) else {
                                continue;
                            };
                            if sub.area() <= EXACT_EPS {
                                continue;
                            }
                            if *budget < cost {
                                return None;
                            }
                            *budget -= cost;
                            let inside = hit(centroid(&sub));
                            if inside {
                                let val = mark_integral(mark, &sub, matrix, det, depth + 1, budget)?;
                                add_color(&mut total, val, weight);
                            }
                            if (!inside || !mark.opaque) && k > 0 {
                                if stack.len() >= EXACT_MAX_STACK {
                                    return None;
                                }
                                stack.push((k, sub, weight));
                            }
                        }
                    }
                    break;
                }
            } else {
                if !rects_overlap(reg.bounds, mark.bounds) {
                    continue;
                }
                if mark.holes.iter().any(|hole| hole.contains_poly(&reg)) {
                    continue;
                }
            }
            if mark.opaque && mark.adds.iter().any(|add| add.contains_poly(&reg)) {
                let out = mark_integral(mark, &reg, matrix, det, depth + 1, budget)?;
                add_color(&mut total, out, weight);
                for hole in &mark.holes {
                    if !rects_overlap(reg.bounds, hole.bounds) {
                        continue;
                    }
                    if *budget == 0 {
                        return None;
                    }
                    *budget -= 1;
                    let Some(piece) = clip_convex(&reg, hole) else {
                        continue;
                    };
                    if piece.area() <= EXACT_EPS {
                        continue;
                    }
                    let hole_mark = mark_integral(mark, &piece, matrix, det, depth + 1, budget)?;
                    add_color(&mut total, hole_mark, -weight);
                    if k > 0 {
                        if stack.len() >= EXACT_MAX_STACK {
                            return None;
                        }
                        stack.push((k, piece, weight));
                    }
                }
                break;
            }
            let mut branched = false;
            for (list, sign) in [(&mark.adds, 1.0), (&mark.holes, -1.0)] {
                for poly in list {
                    if !rects_overlap(reg.bounds, poly.bounds) {
                        continue;
                    }
                    if *budget == 0 {
                        return None;
                    }
                    *budget -= 1;
                    let Some(piece) = clip_convex(&reg, poly) else {
                        continue;
                    };
                    if piece.area() <= EXACT_EPS {
                        continue;
                    }
                    let val = mark_integral(mark, &piece, matrix, det, depth + 1, budget)?;
                    add_color(&mut total, val, weight * sign);
                    if k > 0 {
                        if !branched {
                            if stack.len() >= EXACT_MAX_STACK {
                                return None;
                            }
                            stack.push((k, reg, weight));
                            branched = true;
                        }
                        if stack.len() >= EXACT_MAX_STACK {
                            return None;
                        }
                        stack.push((k, piece, -weight * sign));
                    }
                }
            }
            if branched {
                break;
            }
        }
    }
    Some(total)
}

fn view_within_rect(view: &View, rect: Rect) -> bool {
    let tol = view_tolerance(rect);
    view.bounds.x0 >= rect.x0 - tol
        && view.bounds.x1 <= rect.x1 + tol
        && view.bounds.y0 >= rect.y0 - tol
        && view.bounds.y1 <= rect.y1 + tol
}

fn axis_copy_offset(
    lo: f64,
    hi: f64,
    b0: f64,
    b1: f64,
    step: f64,
    tol: f64,
) -> Option<f64> {
    if !(step.is_finite() && step > 0.0) {
        return None;
    }
    let k_lo = ((hi - tol - b1) / step).ceil();
    let k_hi = ((lo + tol - b0) / step).floor();
    if !(k_lo.is_finite() && k_hi.is_finite() && k_lo <= k_hi) {
        return None;
    }
    let center = (0.5 * lo + 0.5 * hi - b0) / step;
    let k = if center.is_finite() {
        center.floor().clamp(k_lo, k_hi)
    } else {
        k_hi
    };
    let off = k * step;
    if !off.is_finite() {
        return None;
    }
    let s0 = b0 + off;
    let s1 = b1 + off;
    if !(s0.is_finite() && s1.is_finite()) {
        return None;
    }
    if lo < s0 - tol || hi > s1 + tol {
        return None;
    }
    Some(off)
}

fn tile_offset(view: &View, bounds: Rect, step: Vec2) -> Option<(f64, f64)> {
    let tol = view_tolerance(bounds);
    let ox = axis_copy_offset(view.bounds.x0, view.bounds.x1, bounds.x0, bounds.x1, step.x, tol)?;
    let oy = axis_copy_offset(view.bounds.y0, view.bounds.y1, bounds.y0, bounds.y1, step.y, tol)?;
    Some((ox, oy))
}

fn dominant_tile(exact: &ExactCell, view: &View) -> Option<(Arc<Cell>, Affine)> {
    for mark in exact.marks.iter().rev() {
        if !mark_may_intersect(mark, view) {
            continue;
        }
        if !mark.opaque || !mark_covers_view(mark, view) {
            return None;
        }
        if let ExactInk::Tile(child, m) = &mark.ink
            && child.exact.is_some()
        {
            return Some((child.clone(), *m));
        }
        return None;
    }
    None
}

fn descend_root(
    mut cell: Arc<Cell>,
    mut matrix: Affine,
    width: u16,
    height: u16,
) -> Option<(Arc<Cell>, Affine)> {
    let inv = matrix.inverse();
    if !inv.is_finite() {
        return Some((cell, matrix));
    }
    let w = f64::from(width);
    let h = f64::from(height);
    let mut view = View::from_corners([
        inv * Point::new(0., 0.),
        inv * Point::new(w, 0.),
        inv * Point::new(w, h),
        inv * Point::new(0., h),
    ])?;
    for _ in 0..64 {
        let Some((ox, oy)) = tile_offset(&view, cell.bounds, cell.step) else {
            break;
        };
        if ox != 0.0 || oy != 0.0 {
            let shifted = matrix * Affine::translate((ox, oy));
            if !shifted.is_finite() {
                break;
            }
            let Some(local) = view.translate(-ox, -oy) else {
                break;
            };
            matrix = shifted;
            view = local;
        }
        let next = {
            let Some(exact) = cell.exact.as_ref() else {
                break;
            };
            if !view_within_rect(&view, cell.bounds) {
                break;
            }
            dominant_tile(exact, &view)
        };
        let Some((child, child_matrix)) = next else {
            break;
        };
        if child.exact.is_none() {
            break;
        }
        let inv_child = child_matrix.inverse();
        if !inv_child.is_finite() {
            break;
        }
        let Some(q) = view.transform(inv_child) else {
            break;
        };
        let next_matrix = matrix * child_matrix;
        if !next_matrix.is_finite() {
            break;
        }
        matrix = next_matrix;
        cell = child;
        view = q;
    }
    Some((cell, matrix))
}

fn integrate_root_region(
    cell: &Cell,
    exact: &ExactCell,
    q: &Poly,
    matrix: Affine,
    budget: &mut u64,
) -> Option<[f64; 4]> {
    let bbox = q.bounds;
    let bounds = cell.bounds;
    let step = cell.step;
    if bbox.x0 >= bounds.x0 && bbox.x1 <= bounds.x1 && bbox.y0 >= bounds.y0 && bbox.y1 <= bounds.y1 {
        return integrate_cell_region(cell, exact, q, matrix, 0, budget);
    }
    let Some((kx0, kx1, ky0, ky1)) = tile_copy_range(bbox, bounds, step)? else {
        return Some([0.; 4]);
    };
    let mut total = [0.; 4];
    for j in ky0..=ky1 {
        let oy = j as f64 * step.y;
        for i in kx0..=kx1 {
            if *budget == 0 {
                return None;
            }
            *budget -= 1;
            let ox = i as f64 * step.x;
            let rect = Rect::new(bounds.x0 + ox, bounds.y0 + oy, bounds.x1 + ox, bounds.y1 + oy);
            if !rects_overlap(q.bounds, rect) {
                continue;
            }
            let rect_poly = Poly::from_rect(rect)?;
            let Some(piece) = clip_convex(q, &rect_poly) else {
                continue;
            };
            if piece.area() <= EXACT_EPS {
                continue;
            }
            let local = piece.translate(-ox, -oy)?;
            let m_cur = matrix * Affine::translate((ox, oy));
            let val = integrate_cell_region(cell, exact, &local, m_cur, 0, budget)?;
            add_color(&mut total, val, 1.0);
        }
    }
    Some(total)
}

#[allow(clippy::too_many_arguments)]
fn render_row(
    cell: &Cell,
    exact: &ExactCell,
    inv: Affine,
    matrix: Affine,
    width: u16,
    y: u16,
    row: &mut [u8],
    steps_used: &std::sync::atomic::AtomicU64,
    step_limit: u64,
    cancel: Option<&crate::CancelToken>,
) -> Option<()> {
    let yf = f64::from(y);
    let mut pending = 0u64;
    for x in 0..width {
        if (x & 63) == 0 {
            if cancel.is_some_and(|c| c.is_cancelled()) {
                return None;
            }
            if pending > 0 {
                let prev = steps_used.fetch_add(pending, std::sync::atomic::Ordering::Relaxed);
                if prev.saturating_add(pending) > step_limit {
                    return None;
                }
                pending = 0;
            } else if steps_used.load(std::sync::atomic::Ordering::Relaxed) > step_limit {
                return None;
            }
        }
        let xf = f64::from(x);
        let pixel = Poly::from_slice(&[
            Point::new(xf, yf),
            Point::new(xf + 1.0, yf),
            Point::new(xf + 1.0, yf + 1.0),
            Point::new(xf, yf + 1.0),
        ])?;
        let q = pixel.transform(inv)?;
        let mut budget = EXACT_PIXEL_MAX_STEPS;
        let val = integrate_root_region(cell, exact, &q, matrix, &mut budget);
        pending = pending.saturating_add(EXACT_PIXEL_MAX_STEPS - budget);
        let Some(val) = val else {
            steps_used.fetch_add(pending, std::sync::atomic::Ordering::Relaxed);
            return None;
        };
        let off = usize::from(x) * 4;
        let a = (val[3].clamp(0., 1.) * 255.).round() as u8;
        for (k, &value) in val[..3].iter().enumerate() {
            row[off + k] = ((value.clamp(0., 1.) * 255.).round() as u8).min(a);
        }
        row[off + 3] = a;
    }
    if pending > 0 {
        let prev = steps_used.fetch_add(pending, std::sync::atomic::Ordering::Relaxed);
        if prev.saturating_add(pending) > step_limit {
            return None;
        }
    }
    Some(())
}

fn exact_render(
    root: &Arc<Cell>,
    matrix: Affine,
    width: u16,
    height: u16,
    guard: &Guard,
) -> Option<Pixmap> {
    let root_exact = root.exact.as_ref()?;
    let [a, b, c, d, ..] = matrix.as_coeffs();
    let w = a.hypot(b) * root.step.x;
    let h = c.hypot(d) * root.step.y;
    if !(w.is_finite() && h.is_finite()) {
        return None;
    }
    let mut pixmap = Pixmap::new(width, height);
    if w * h <= 0.5 {
        let mean = root_exact.mean;
        let alpha = (mean[3].clamp(0., 1.) * 255.).round() as u8;
        let bytes = [
            ((mean[0].clamp(0., 1.) * 255.).round() as u8).min(alpha),
            ((mean[1].clamp(0., 1.) * 255.).round() as u8).min(alpha),
            ((mean[2].clamp(0., 1.) * 255.).round() as u8).min(alpha),
            alpha,
        ];
        for px in pixmap.data_as_u8_slice_mut().chunks_exact_mut(4) {
            px.copy_from_slice(&bytes);
        }
        return Some(pixmap);
    }
    let (cell, matrix) = descend_root(root.clone(), matrix, width, height)?;
    let exact = cell.exact.as_ref()?;
    let inv = matrix.inverse();
    if !inv.is_finite() {
        return None;
    }
    let cancel = guard.cancel.clone();
    let row_bytes = usize::from(width) * 4;
    #[cfg(not(target_arch = "wasm32"))]
    if usize::from(width) * usize::from(height) >= 65_536 {
        let rows = usize::from(height);
        let threads = std::thread::available_parallelism()
            .map_or(1, |n| n.get().min(8))
            .min(rows);
        if threads > 1 {
            let cost = u64::from(width) * u64::from(height);
            if cost > guard.left() {
                return None;
            }
            guard.charge(cost);
            if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
                return None;
            }
            // Reserve half of the remaining guard budget so if exact integration
            // exhausts its step allowance and declines, the Raster fallback still runs.
            let step_units = guard.left() / 2;
            let step_limit = step_units.saturating_mul(EXACT_STEPS_PER_UNIT);
            let steps_used = std::sync::atomic::AtomicU64::new(0);
            let failed = std::sync::atomic::AtomicBool::new(false);
            let rows_per = rows.div_ceil(threads);
            let cell_ref: &Cell = cell.as_ref();
            let ok = {
                let data = pixmap.data_as_u8_slice_mut();
                std::thread::scope(|scope| {
                    let mut handles = Vec::with_capacity(threads);
                    for (chunk_index, chunk) in
                        data.chunks_mut(rows_per * row_bytes).enumerate()
                    {
                        let y_start = chunk_index * rows_per;
                        let row_count = chunk.len() / row_bytes;
                        let cancel_ref = &cancel;
                        let failed_ref = &failed;
                        let steps_ref = &steps_used;
                        handles.push(scope.spawn(move || {
                            for offset in 0..row_count {
                                if failed_ref.load(std::sync::atomic::Ordering::Relaxed)
                                    || cancel_ref
                                        .as_ref()
                                        .is_some_and(|c| c.is_cancelled())
                                {
                                    return false;
                                }
                                let y = y_start + offset;
                                let row = &mut chunk
                                    [offset * row_bytes..(offset + 1) * row_bytes];
                                if render_row(
                                    cell_ref,
                                    exact,
                                    inv,
                                    matrix,
                                    width,
                                    y as u16,
                                    row,
                                    steps_ref,
                                    step_limit,
                                    cancel_ref.as_ref(),
                                )
                                .is_none()
                                {
                                    failed_ref.store(
                                        true,
                                        std::sync::atomic::Ordering::Relaxed,
                                    );
                                    return false;
                                }
                            }
                            true
                        }));
                    }
                    handles
                        .into_iter()
                        .all(|handle| handle.join().unwrap_or(false))
                })
            };
            let used = steps_used.load(std::sync::atomic::Ordering::Relaxed);
            guard.charge(used.div_ceil(EXACT_STEPS_PER_UNIT).min(step_units));
            if ok {
                return Some(pixmap);
            }
            return None;
        }
    }
    let data = pixmap.data_as_u8_slice_mut();
    let step_units = guard.left() / 2;
    let step_limit = step_units.saturating_mul(EXACT_STEPS_PER_UNIT);
    let steps_used = std::sync::atomic::AtomicU64::new(0);
    let mut charged_units = 0u64;
    for y in 0..height {
        let row_cost = u64::from(width);
        if row_cost > guard.left() {
            return None;
        }
        guard.charge(row_cost);
        if cancel.as_ref().is_some_and(|c| c.is_cancelled()) {
            return None;
        }
        let row = &mut data[usize::from(y) * row_bytes..(usize::from(y) + 1) * row_bytes];
        let ok = render_row(
            &cell,
            exact,
            inv,
            matrix,
            width,
            y,
            row,
            &steps_used,
            step_limit,
            cancel.as_ref(),
        )
        .is_some();
        let total_units = steps_used
            .load(std::sync::atomic::Ordering::Relaxed)
            .div_ceil(EXACT_STEPS_PER_UNIT)
            .min(step_units);
        if total_units > charged_units {
            let delta = (total_units - charged_units).min(guard.left());
            guard.charge(delta);
            charged_units = total_units;
        }
        if !ok {
            return None;
        }
    }
    Some(pixmap)
}

pub(super) fn integrate(
    renderer: &Renderer<'_>,
    pattern: &TilingPattern<'_>,
    area: Rect,
    pixel_scale: Vec2,
    stroke: bool,
) -> Option<Pixmap> {
    let mut compiler = Compiler {
        renderer,
        cells: FxHashMap::default(),
    };
    let root = compiler.compile(pattern, stroke)?;
    let (wf, hf) = (area.width(), area.height());
    if !wf.is_finite()
        || !hf.is_finite()
        || wf < 1.0
        || hf < 1.0
        || wf > f64::from(u16::MAX)
        || hf > f64::from(u16::MAX)
        || !pixel_scale.x.is_finite()
        || !pixel_scale.y.is_finite()
        || pixel_scale.x <= 0.0
        || pixel_scale.y <= 0.0
    {
        return None;
    }
    let (w, h) = (wf.round() as u16, hf.round() as u16);
    let guard = &renderer.global.guard;
    let pixels = usize::from(w) * usize::from(h);
    let work = (pixels as u64 * 20).div_ceil(256);
    if work > guard.left() {
        return None;
    }
    guard.charge(work);
    let placement = Affine::translate(area.origin().to_vec2())
        * Affine::scale_non_uniform(1.0 / pixel_scale.x, 1.0 / pixel_scale.y);
    let matrix = placement.inverse() * pattern.matrix;
    if root.exact.is_some()
        && let Some(pixmap) = exact_render(&root, matrix, w, h, guard)
    {
        return Some(pixmap);
    }
    let mut raster = Raster {
        guard,
        width: usize::from(w),
        buf: vec![[0.; 4]; pixels],
        scratch_left: pixels.saturating_mul(4).min(MAX_SCRATCH_PIXELS),
    };
    let rect = Rect::new(0., 0., f64::from(w), f64::from(h));
    let clip = [
        rect.origin(),
        Point::new(rect.x1, 0.),
        Point::new(rect.x1, rect.y1),
        Point::new(0., rect.y1),
    ];
    raster.draw(&root, matrix, &clip, 1., true)?;
    let mut pixmap = Pixmap::new(w, h);
    for (dst, src) in pixmap.data_as_u8_slice_mut().chunks_exact_mut(4).zip(raster.buf) {
        dst.copy_from_slice(&src.map(|x| (x * 255.).round() as u8));
    }
    Some(pixmap)
}

struct Raster<'a> {
    guard: &'a Guard,
    width: usize,
    buf: Vec<[f32; 4]>,
    scratch_left: usize,
}

fn bounds(points: &[Point]) -> Rect {
    points
        .iter()
        .fold(Rect::from_points(points[0], points[0]), |r, p| r.union_pt(*p))
}

// Intersect a convex footprint with one half-plane. Measure distances in
// pattern coordinates, but interpolate in device coordinates: at very high
// zoom even subtracting the cell's origin can erase the entire viewport.
fn cut(poly: &[Point], out: &mut Vec<Point>, distance: impl Fn(Point) -> f64) {
    out.clear();
    let Some(mut prev) = poly.last().copied() else {
        return;
    };
    let mut d = distance(prev);
    for &p in poly {
        let next = distance(p);
        if (d < 0. && next > 0.) || (d > 0. && next < 0.) {
            out.push(prev.lerp(p, d / (d - next)));
        }
        if next >= 0. {
            out.push(p);
        }
        prev = p;
        d = next;
    }
}

fn prim(x: f64) -> f64 {
    if x >= 1.0 { x - 0.5 } else { 0.5 * x.max(0.0).powi(2) }
}

fn axis_rect_poly(poly: &[Point]) -> Option<Rect> {
    if poly.len() != 4 {
        return None;
    }
    let b = bounds(poly);
    if !b.is_finite() || b.width() <= 0.0 || b.height() <= 0.0 {
        return None;
    }
    let corners = [
        Point::new(b.x0, b.y0),
        Point::new(b.x1, b.y0),
        Point::new(b.x1, b.y1),
        Point::new(b.x0, b.y1),
    ];
    let mut seen = [false; 4];
    for p in poly {
        let idx = corners.iter().position(|c| *c == *p)?;
        if seen[idx] {
            return None;
        }
        seen[idx] = true;
    }
    if seen.iter().all(|&s| s) {
        Some(b)
    } else {
        None
    }
}

fn fill_row_coverage(poly: &[Point], x0: usize, w: usize, y: usize, row: &mut [f32]) {
    if poly.len() < 3 || w == 0 {
        return;
    }
    let yf = y as f64;
    let x1 = x0 + w;
    let x1f = x1 as f64;
    let Some(mut prev) = poly.last().copied() else {
        return;
    };
    for &next in poly {
        let (lo, hi, sign) = if prev.y < next.y {
            (prev, next, 1.0)
        } else {
            (next, prev, -1.0)
        };
        prev = next;
        if hi.y == lo.y || hi.y <= yf || lo.y >= yf + 1.0 {
            continue;
        }
        let slope = (hi.x - lo.x) / (hi.y - lo.y);
        let ya = lo.y.max(yf);
        let yb = hi.y.min(yf + 1.0);
        if yb <= ya {
            continue;
        }
        let xa = lo.x + slope * (ya - lo.y);
        let xb = lo.x + slope * (yb - lo.y);
        let left = xa.min(xb);
        let right = xa.max(xb);
        if !left.is_finite() || !right.is_finite() {
            continue;
        }
        let x_end = right.ceil().clamp(0.0, x1f) as usize;
        if x_end <= x0 {
            continue;
        }
        for (px, slot) in row.iter_mut().enumerate().take(x_end - x0) {
            let t = (x0 + px) as f64;
            let weight = if left >= t + 1.0 {
                1.0
            } else if right == left {
                left - t
            } else {
                (prim(right - t) - prim(left - t)) / (right - left)
            };
            *slot += (weight * sign * (yb - ya)) as f32;
        }
    }
}

fn composite_premultiplied(dst: &mut [f32; 4], src: [f32; 4]) {
    if src.iter().all(|&v| v == 0.0) {
        return;
    }
    let sa = f64::from(src[3]).clamp(0.0, 1.0);
    let inv = 1.0 - sa;
    for i in 0..4 {
        dst[i] = (f64::from(src[i]) + f64::from(dst[i]) * inv) as f32;
    }
}

impl Raster<'_> {
    fn height(&self) -> usize {
        if self.width == 0 {
            0
        } else {
            self.buf.len() / self.width
        }
    }

    fn spend(&self, work: u64) {
        if self.guard.calls_left() == 0 {
            return;
        }
        let left = self.guard.left();
        if left > 0 {
            self.guard.charge(work.min(left));
        }
    }

    fn draw(
        &mut self,
        cell: &Cell,
        matrix: Affine,
        poly: &[Point],
        alpha: f64,
        fresh: bool,
    ) -> Option<()> {
        let inv = matrix.inverse();
        if !inv.is_finite() {
            return None;
        }
        let view = inv.transform_rect_bbox(bounds(poly));
        if !view.is_finite() {
            return None;
        }
        let [a, b, c, d, ..] = matrix.as_coeffs();
        let (w, h) = (a.hypot(b) * cell.step.x, c.hypot(d) * cell.step.y);
        if let Some(general) = &cell.general {
            return self.draw_general(
                cell, general, matrix, inv, view, poly, alpha, fresh, w, h,
            );
        }
        // Integrate subpixel periods and edge fragments analytically. For
        // resolved cells, clip each visible placement and recurse.
        if w <= 1. && h <= 1. {
            return flat::raster(self, cell, matrix, poly, alpha);
        }
        let span = |lo: f64, hi: f64, start: f64, end: f64, step: f64| {
            (((lo - end) / step).floor() as i64).saturating_add(1)..=((hi - start) / step).floor() as i64
        };
        let cols = span(view.x0, view.x1, cell.bounds.x0, cell.bounds.x1, cell.step.x);
        let rows = span(view.y0, view.y1, cell.bounds.y0, cell.bounds.y1, cell.step.y);
        if cols.is_empty() || rows.is_empty() {
            return Some(());
        }
        let copies = cols
            .start()
            .abs_diff(*cols.end())
            .saturating_add(1)
            .saturating_mul(rows.start().abs_diff(*rows.end()).saturating_add(1));
        let cost = copies.saturating_mul(1 + cell.regions.len() as u64);
        if cost > self.guard.left() || copies >= self.guard.calls_left() || w <= 1. || h <= 1. {
            if cell.regions.iter().all(|(_, ink)| matches!(ink, Ink::Flat(_))) {
                return flat::raster(self, cell, matrix, poly, alpha);
            }
            if let Some(()) = flat::raster(self, cell, matrix, poly, alpha) {
                return Some(());
            }
            self.paint_over(poly, cell.mean, alpha);
            return Some(());
        }
        let mut p = Vec::new();
        let mut q = Vec::new();
        for j in rows {
            for i in cols.clone() {
                self.guard.charge(1 + cell.regions.len() as u64);
                let offset = Vec2::new(i as f64 * cell.step.x, j as f64 * cell.step.y);
                for (rect, ink) in &cell.regions {
                    let rect = *rect + offset;
                    if !view.overlaps(rect) {
                        continue;
                    }
                    let clipped = if rect.contains_rect(view) {
                        poly
                    } else {
                        cut(poly, &mut p, |v| (inv * v).x - rect.x0);
                        cut(&p, &mut q, |v| rect.x1 - (inv * v).x);
                        cut(&q, &mut p, |v| (inv * v).y - rect.y0);
                        cut(&p, &mut q, |v| rect.y1 - (inv * v).y);
                        if q.len() < 3 {
                            continue;
                        }
                        &q
                    };
                    match ink {
                        Ink::Flat(color) => self.paint(clipped, *color, alpha),
                        Ink::Tile(child, m, opacity, _) => {
                            self.draw(
                                child,
                                matrix * Affine::translate(offset) * *m,
                                clipped,
                                alpha * opacity,
                                fresh,
                            )?;
                        }
                    }
                }
            }
        }
        Some(())
    }

    fn draw_general(
        &mut self,
        cell: &Cell,
        general: &[GeneralMark],
        matrix: Affine,
        inv: Affine,
        view: Rect,
        poly: &[Point],
        alpha: f64,
        fresh: bool,
        w: f64,
        h: f64,
    ) -> Option<()> {
        if !w.is_finite() || !h.is_finite() {
            return None;
        }
        if (w <= 1.05 && h <= 1.05) || w * h <= 1.2 || !fresh {
            self.paint_over(poly, cell.mean, alpha);
            return Some(());
        }
        let span = |lo: f64, hi: f64, start: f64, end: f64, step: f64| {
            (((lo - end) / step).floor() as i64).saturating_add(1)..=((hi - start) / step).floor() as i64
        };
        let cols = span(view.x0, view.x1, cell.bounds.x0, cell.bounds.x1, cell.step.x);
        let rows = span(view.y0, view.y1, cell.bounds.y0, cell.bounds.y1, cell.step.y);
        if cols.is_empty() || rows.is_empty() {
            return Some(());
        }
        let copies = cols
            .start()
            .abs_diff(*cols.end())
            .saturating_add(1)
            .saturating_mul(rows.start().abs_diff(*rows.end()).saturating_add(1));
        let guard = self.guard;
        let poly_bounds = bounds(poly);
        let expanded = poly_bounds.expand();
        let fx0 = expanded.x0.clamp(0.0, self.width as f64) as usize;
        let fx1 = expanded.x1.clamp(0.0, self.width as f64) as usize;
        let fy0 = expanded.y0.clamp(0.0, self.height() as f64) as usize;
        let fy1 = expanded.y1.clamp(0.0, self.height() as f64) as usize;
        let foot_pixels = fx1.saturating_sub(fx0).saturating_mul(fy1.saturating_sub(fy0)) as u64;
        let marks_n = general.len() as u64;
        let per_copy = general.iter().fold(1u64, |sum, mark| {
            sum.saturating_add(
                1u64.saturating_add((mark.elements as u64).saturating_mul(16).saturating_add(64)),
            )
        });
        let cost_est = copies
            .saturating_mul(per_copy)
            .saturating_add(foot_pixels.saturating_mul(marks_n).div_ceil(8));
        if cost_est > guard.left() || copies >= guard.calls_left() {
            self.paint_over(poly, cell.mean, alpha);
            return Some(());
        }

        let mut fp = Vec::new();
        let mut fq = Vec::new();
        if copies > 1 {
            if foot_pixels > self.scratch_left as u64 || foot_pixels > MAX_SCRATCH_PIXELS as u64 {
                self.paint_over(poly, cell.mean, alpha);
                return Some(());
            }
            let mut scratch_buf: Vec<[f32; 4]> = Vec::new();
            let mut local_poly: Vec<Point> = Vec::new();
            for j in rows {
                for i in cols.clone() {
                    guard.charge(1 + marks_n);
                    let offset = Vec2::new(i as f64 * cell.step.x, j as f64 * cell.step.y);
                    let cell_rect = cell.bounds + offset;
                    let clipped = if cell_rect.contains_rect(view) {
                        poly
                    } else {
                        cut(poly, &mut fp, |v| (inv * v).x - cell_rect.x0);
                        cut(&fp, &mut fq, |v| cell_rect.x1 - (inv * v).x);
                        cut(&fq, &mut fp, |v| (inv * v).y - cell_rect.y0);
                        cut(&fp, &mut fq, |v| cell_rect.y1 - (inv * v).y);
                        if fq.len() < 3 {
                            continue;
                        }
                        &fq
                    };
                    let b = bounds(clipped);
                    let x0 = b.x0.floor().clamp(0.0, self.width as f64) as usize;
                    let x1 = b.x1.ceil().clamp(0.0, self.width as f64) as usize;
                    let y0 = b.y0.floor().clamp(0.0, self.height() as f64) as usize;
                    let y1 = b.y1.ceil().clamp(0.0, self.height() as f64) as usize;
                    if x1 <= x0 || y1 <= y0 {
                        continue;
                    }
                    let sw = x1 - x0;
                    let sh = y1 - y0;
                    let area = sw.saturating_mul(sh);
                    if area > self.scratch_left {
                        self.add_over_poly(clipped, cell.mean, alpha);
                        continue;
                    }
                    local_poly.clear();
                    local_poly.extend(
                        clipped
                            .iter()
                            .map(|p| Point::new(p.x - x0 as f64, p.y - y0 as f64)),
                    );
                    let shift = Affine::translate((-(x0 as f64), -(y0 as f64)));
                    let local_instance = shift * (matrix * Affine::translate(offset));
                    let local_inv = inv * Affine::translate((x0 as f64, y0 as f64));
                    let old_left = self.scratch_left;
                    self.scratch_left -= area;
                    scratch_buf.clear();
                    scratch_buf.resize(area, [0f32; 4]);
                    let mut scratch = Raster {
                        guard: self.guard,
                        width: sw,
                        buf: std::mem::take(&mut scratch_buf),
                        scratch_left: self.scratch_left,
                    };
                    let result = scratch.draw_general_marks(
                        general,
                        local_instance,
                        local_inv,
                        offset,
                        view,
                        &local_poly,
                        alpha,
                    );
                    scratch_buf = std::mem::take(&mut scratch.buf);
                    self.scratch_left = old_left;
                    if result.is_none() {
                        self.add_over_poly(clipped, cell.mean, alpha);
                        continue;
                    }
                    for row in 0..sh {
                        for col in 0..sw {
                            let src = scratch_buf[row * sw + col];
                            let dst = &mut self.buf[(y0 + row) * self.width + x0 + col];
                            for (d, s) in dst.iter_mut().zip(src) {
                                *d += s;
                            }
                        }
                    }
                }
            }
            return Some(());
        }

        for j in rows {
            for i in cols.clone() {
                guard.charge(1 + marks_n);
                let offset = Vec2::new(i as f64 * cell.step.x, j as f64 * cell.step.y);
                let cell_rect = cell.bounds + offset;
                let clipped = if cell_rect.contains_rect(view) {
                    poly
                } else {
                    cut(poly, &mut fp, |v| (inv * v).x - cell_rect.x0);
                    cut(&fp, &mut fq, |v| cell_rect.x1 - (inv * v).x);
                    cut(&fq, &mut fp, |v| (inv * v).y - cell_rect.y0);
                    cut(&fp, &mut fq, |v| cell_rect.y1 - (inv * v).y);
                    if fq.len() < 3 {
                        continue;
                    }
                    &fq
                };
                let instance_matrix = matrix * Affine::translate(offset);
                self.draw_general_marks(
                    general,
                    instance_matrix,
                    inv,
                    offset,
                    view,
                    clipped,
                    alpha,
                )?;
            }
        }
        Some(())
    }

    fn draw_general_marks(
        &mut self,
        general: &[GeneralMark],
        instance_matrix: Affine,
        inv: Affine,
        offset: Vec2,
        view: Rect,
        clipped: &[Point],
        alpha: f64,
    ) -> Option<()> {
        let target = Rect::new(0., 0., self.width as f64, self.height() as f64);
        let foot_b = bounds(clipped);
        let mut rp = Vec::new();
        let mut rq = Vec::new();
        let mut dirty: Vec<Rect> = Vec::new();
        for mark in general {
            if !view.overlaps(mark.bounds + offset) {
                continue;
            }
            let mark_dev = instance_matrix.transform_rect_bbox(mark.bounds);
            if !mark_dev.is_finite() {
                return None;
            }
            if !rects_overlap(mark_dev, foot_b) {
                continue;
            }
            match &mark.ink {
                Ink::Flat(color) => {
                    self.paint_flat_mark(
                        &mark.path,
                        mark.bounds,
                        mark.rule,
                        instance_matrix,
                        clipped,
                        *color,
                        alpha,
                    )?;
                    let db = mark_dev.intersect(foot_b);
                    if rects_overlap(db, db) {
                        dirty.push(db);
                    }
                }
                Ink::Tile(child, child_matrix, opacity, average) => {
                    if let Some(convex) = &mark.convex {
                        if !clip_polygon_by_convex(
                            clipped,
                            &convex.points,
                            convex.ccw,
                            inv,
                            offset,
                            &mut rp,
                            &mut rq,
                        ) {
                            continue;
                        }
                        let clipped_mark: &[Point] = &rp;
                        let mb = bounds(clipped_mark);
                        let can_direct = !dirty
                            .iter()
                            .any(|r| rects_overlap(r.inflate(1.0, 1.0), mb));
                        self.paint_tile_polygon(
                            child,
                            *child_matrix,
                            *opacity,
                            *average,
                            instance_matrix,
                            clipped_mark,
                            alpha,
                            can_direct,
                        )?;
                        dirty.push(mb);
                    } else {
                        let db = mark_dev.intersect(foot_b).intersect(target);
                        if rects_overlap(db, db) {
                            self.paint_tile_path(
                                mark,
                                child,
                                *child_matrix,
                                *opacity,
                                *average,
                                instance_matrix,
                                clipped,
                                alpha,
                            )?;
                            dirty.push(db);
                        }
                    }
                }
            }
        }
        Some(())
    }

    fn paint_flat_mark(
        &mut self,
        path: &BezPath,
        mark_bounds: Rect,
        rule: FillRule,
        mark_matrix: Affine,
        footprint: &[Point],
        color: Color,
        alpha: f64,
    ) -> Option<()> {
        let height = self.height();
        let target = Rect::new(0., 0., self.width as f64, height as f64);
        let dev_b = mark_matrix.transform_rect_bbox(mark_bounds);
        if !dev_b.is_finite() {
            return None;
        }
        let foot_b = bounds(footprint).intersect(target);
        let clip_b = dev_b.intersect(foot_b);
        if !rects_overlap(clip_b, clip_b) {
            return Some(());
        }
        let x0 = clip_b.x0.floor().clamp(0.0, self.width as f64) as usize;
        let x1 = clip_b.x1.ceil().clamp(0.0, self.width as f64) as usize;
        let y0 = clip_b.y0.floor().clamp(0.0, height as f64) as usize;
        let y1 = clip_b.y1.ceil().clamp(0.0, height as f64) as usize;
        if x1 <= x0 || y1 <= y0 {
            return Some(());
        }
        let w = u16::try_from(x1 - x0).ok()?;
        let h = u16::try_from(y1 - y0).ok()?;
        let local = Affine::translate((-(x0 as f64), -(y0 as f64))) * mark_matrix;
        let lines = vector::flatten_closed(
            path,
            local,
            w,
            h,
            vector::FLATTEN_TOLERANCE,
            MAX_MARK_LINES,
        )?;
        if lines.is_empty() {
            return Some(());
        }
        self.spend(exact_work(&lines, w, h));
        let exact = ExactFill::new(&lines, rule == FillRule::EvenOdd, w, h);
        let mut cov = vec![0f32; usize::from(w) * usize::from(h)];
        paint_exact(&exact, &mut cov, 1, self.guard.cancel.as_ref(), |row, cover| {
            row.copy_from_slice(cover);
        });
        self.composite_mark(&cov, x0, y0, x1 - x0, y1 - y0, footprint, color, alpha);
        Some(())
    }

    fn composite_mark(
        &mut self,
        cov: &[f32],
        x0: usize,
        y0: usize,
        w: usize,
        h: usize,
        footprint: &[Point],
        color: Color,
        alpha: f64,
    ) {
        let full = axis_rect_poly(footprint).is_some_and(|r| {
            r.x0 <= x0 as f64 && r.y0 <= y0 as f64 && r.x1 >= (x0 + w) as f64 && r.y1 >= (y0 + h) as f64
        });
        if full {
            for row in 0..h {
                for col in 0..w {
                    let c = f64::from(cov[row * w + col]).clamp(0.0, 1.0);
                    if c <= 0.0 {
                        continue;
                    }
                    let dst = &mut self.buf[(y0 + row) * self.width + x0 + col];
                    composite_over(dst, color, c * alpha);
                }
            }
            return;
        }
        self.spend(((w * h) as u64).div_ceil(20));
        let mut row_cov = vec![0f32; w];
        for row in 0..h {
            row_cov.fill(0.0);
            fill_row_coverage(footprint, x0, w, y0 + row, &mut row_cov);
            for col in 0..w {
                let m = f64::from(cov[row * w + col]).clamp(0.0, 1.0);
                let f = f64::from(row_cov[col]).clamp(0.0, 1.0);
                let c = m * f;
                if c <= 0.0 {
                    continue;
                }
                let dst = &mut self.buf[(y0 + row) * self.width + x0 + col];
                composite_over(dst, color, c * alpha);
            }
        }
    }

    fn add_over_poly(&mut self, poly: &[Point], color: Color, alpha: f64) {
        if poly.len() < 3 || !(alpha > 0.0) {
            return;
        }
        let height = self.height();
        if self.width == 0 || height == 0 {
            return;
        }
        let b = bounds(poly);
        let x0 = b.x0.floor().clamp(0.0, self.width as f64) as usize;
        let x1 = b.x1.ceil().clamp(0.0, self.width as f64) as usize;
        let y0 = b.y0.floor().clamp(0.0, height as f64) as usize;
        let y1 = b.y1.ceil().clamp(0.0, height as f64) as usize;
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        self.spend((((x1 - x0) * (y1 - y0)) as u64).div_ceil(10));
        let mut row = vec![0f32; x1 - x0];
        for y in y0..y1 {
            row.fill(0.0);
            fill_row_coverage(poly, x0, x1 - x0, y, &mut row);
            for (i, &c) in row.iter().enumerate() {
                let cov = f64::from(c).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let k = cov * alpha;
                let dst = &mut self.buf[y * self.width + x0 + i];
                for (d, s) in dst.iter_mut().zip(color) {
                    *d += (s * k) as f32;
                }
            }
        }
    }

    fn paint_over(&mut self, poly: &[Point], color: Color, alpha: f64) {
        if poly.len() < 3 || !(alpha > 0.0) {
            return;
        }
        let height = self.height();
        if self.width == 0 || height == 0 {
            return;
        }
        let b = bounds(poly);
        let x0 = b.x0.floor().clamp(0.0, self.width as f64) as usize;
        let x1 = b.x1.ceil().clamp(0.0, self.width as f64) as usize;
        let y0 = b.y0.floor().clamp(0.0, height as f64) as usize;
        let y1 = b.y1.ceil().clamp(0.0, height as f64) as usize;
        if x1 <= x0 || y1 <= y0 {
            return;
        }
        self.spend((((x1 - x0) * (y1 - y0)) as u64).div_ceil(10));
        if let Some(r) = axis_rect_poly(poly)
            && r.x0.fract() == 0.0
            && r.y0.fract() == 0.0
            && r.x1.fract() == 0.0
            && r.y1.fract() == 0.0
        {
            for y in y0..y1 {
                for x in x0..x1 {
                    let dst = &mut self.buf[y * self.width + x];
                    composite_over(dst, color, alpha);
                }
            }
            return;
        }
        let mut row = vec![0f32; x1 - x0];
        for y in y0..y1 {
            row.fill(0.0);
            fill_row_coverage(poly, x0, x1 - x0, y, &mut row);
            for (i, &c) in row.iter().enumerate() {
                let cov = f64::from(c).clamp(0.0, 1.0);
                if cov <= 0.0 {
                    continue;
                }
                let dst = &mut self.buf[y * self.width + x0 + i];
                composite_over(dst, color, cov * alpha);
            }
        }
    }

    fn paint_tile_polygon(
        &mut self,
        child: &Arc<Cell>,
        child_matrix: Affine,
        opacity: f64,
        average: Color,
        instance_matrix: Affine,
        clipped: &[Point],
        alpha: f64,
        direct: bool,
    ) -> Option<()> {
        if direct {
            return self.draw(child, instance_matrix * child_matrix, clipped, alpha * opacity, true);
        }
        let height = self.height();
        let b = bounds(clipped);
        let x0 = b.x0.floor().clamp(0.0, self.width as f64) as usize;
        let x1 = b.x1.ceil().clamp(0.0, self.width as f64) as usize;
        let y0 = b.y0.floor().clamp(0.0, height as f64) as usize;
        let y1 = b.y1.ceil().clamp(0.0, height as f64) as usize;
        if x1 <= x0 || y1 <= y0 {
            return Some(());
        }
        let sw = x1 - x0;
        let sh = y1 - y0;
        let area = sw.saturating_mul(sh);
        if area > self.scratch_left || area > MAX_SCRATCH_PIXELS || self.guard.calls_left() == 0 {
            self.paint_over(clipped, average, alpha);
            return Some(());
        }
        let old_left = self.scratch_left;
        self.scratch_left -= area;
        let local_poly: Vec<Point> = clipped
            .iter()
            .map(|p| Point::new(p.x - x0 as f64, p.y - y0 as f64))
            .collect();
        let local_matrix = Affine::translate((-(x0 as f64), -(y0 as f64))) * instance_matrix;
        let mut scratch = Raster {
            guard: self.guard,
            width: sw,
            buf: vec![[0f32; 4]; area],
            scratch_left: self.scratch_left,
        };
        let result = scratch.draw(
            child,
            local_matrix * child_matrix,
            &local_poly,
            alpha * opacity,
            true,
        );
        self.scratch_left = old_left;
        if result.is_none() {
            self.paint_over(clipped, average, alpha);
            return Some(());
        }
        self.spend((area as u64).div_ceil(10));
        for row in 0..sh {
            for col in 0..sw {
                let src = scratch.buf[row * sw + col];
                let dst = &mut self.buf[(y0 + row) * self.width + x0 + col];
                composite_premultiplied(dst, src);
            }
        }
        Some(())
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_tile_path(
        &mut self,
        mark: &GeneralMark,
        child: &Arc<Cell>,
        child_matrix: Affine,
        opacity: f64,
        average: Color,
        instance_matrix: Affine,
        footprint: &[Point],
        alpha: f64,
    ) -> Option<()> {
        let height = self.height();
        let target = Rect::new(0., 0., self.width as f64, height as f64);
        let mark_dev = instance_matrix.transform_rect_bbox(mark.bounds);
        if !mark_dev.is_finite() {
            return None;
        }
        let clip_b = bounds(footprint).intersect(mark_dev).intersect(target);
        if !rects_overlap(clip_b, clip_b) {
            return Some(());
        }
        let x0 = clip_b.x0.floor().clamp(0.0, self.width as f64) as usize;
        let x1 = clip_b.x1.ceil().clamp(0.0, self.width as f64) as usize;
        let y0 = clip_b.y0.floor().clamp(0.0, height as f64) as usize;
        let y1 = clip_b.y1.ceil().clamp(0.0, height as f64) as usize;
        if x1 <= x0 || y1 <= y0 {
            return Some(());
        }
        let sw = x1 - x0;
        let sh = y1 - y0;
        let area = sw.saturating_mul(sh);
        if area > self.scratch_left
            || area > MAX_SCRATCH_PIXELS
            || self.guard.calls_left() == 0
        {
            return self.paint_flat_mark(
                &mark.path,
                mark.bounds,
                mark.rule,
                instance_matrix,
                footprint,
                average,
                alpha,
            );
        }
        let mut a = Vec::new();
        let mut b = Vec::new();
        cut(footprint, &mut a, |p| p.x - x0 as f64);
        cut(&a, &mut b, |p| x1 as f64 - p.x);
        cut(&b, &mut a, |p| p.y - y0 as f64);
        cut(&a, &mut b, |p| y1 as f64 - p.y);
        if b.len() < 3 {
            return Some(());
        }
        let local_poly: Vec<Point> = b
            .iter()
            .map(|p| Point::new(p.x - x0 as f64, p.y - y0 as f64))
            .collect();
        let w = u16::try_from(sw).ok()?;
        let h = u16::try_from(sh).ok()?;
        let local_mark_matrix = Affine::translate((-(x0 as f64), -(y0 as f64))) * instance_matrix;
        let lines = vector::flatten_closed(
            &mark.path,
            local_mark_matrix,
            w,
            h,
            vector::FLATTEN_TOLERANCE,
            MAX_MARK_LINES,
        );
        let Some(lines) = lines else {
            return self.paint_flat_mark(
                &mark.path,
                mark.bounds,
                mark.rule,
                instance_matrix,
                footprint,
                average,
                alpha,
            );
        };
        if lines.is_empty() {
            return Some(());
        }
        let old_left = self.scratch_left;
        self.scratch_left -= area;
        let mut scratch = Raster {
            guard: self.guard,
            width: sw,
            buf: vec![[0f32; 4]; area],
            scratch_left: self.scratch_left,
        };
        let result = scratch.draw(
            child,
            local_mark_matrix * child_matrix,
            &local_poly,
            alpha * opacity,
            true,
        );
        self.scratch_left = old_left;
        if result.is_none() {
            return self.paint_flat_mark(
                &mark.path,
                mark.bounds,
                mark.rule,
                instance_matrix,
                footprint,
                average,
                alpha,
            );
        }
        self.spend(exact_work(&lines, w, h) + (area as u64).div_ceil(10));
        let exact = ExactFill::new(&lines, mark.rule == FillRule::EvenOdd, w, h);
        let mut cov = vec![0f32; area];
        paint_exact(&exact, &mut cov, 1, self.guard.cancel.as_ref(), |row, cover| {
            row.copy_from_slice(cover);
        });
        for row in 0..sh {
            for col in 0..sw {
                let m = f64::from(cov[row * sw + col]).clamp(0.0, 1.0);
                if m <= 0.0 {
                    continue;
                }
                let src = scratch.buf[row * sw + col];
                if src.iter().all(|&v| v == 0.0) {
                    continue;
                }
                let sa = f64::from(src[3]).clamp(0.0, 1.0) * m;
                let inv = 1.0 - sa;
                let dst = &mut self.buf[(y0 + row) * self.width + x0 + col];
                for i in 0..4 {
                    let sv = f64::from(src[i]) * m;
                    dst[i] = (sv + f64::from(dst[i]) * inv) as f32;
                }
            }
        }
        Some(())
    }

    // Green's theorem: the covered area in a pixel is the signed integral of
    // clamp(x - left, 0, 1) dy along edges inside that pixel's horizontal strip.
    fn paint(&mut self, poly: &[Point], color: Color, alpha: f64) {
        let area = bounds(poly).expand();
        let mut prev = *poly.last().unwrap();
        for &next in poly {
            let (lo, hi, sign) = if prev.y < next.y {
                (prev, next, 1.)
            } else {
                (next, prev, -1.)
            };
            prev = next;
            if hi.y == lo.y {
                continue;
            }
            let slope = (hi.x - lo.x) / (hi.y - lo.y);
            for y in lo.y.floor() as usize..hi.y.ceil() as usize {
                let y0 = lo.y.max(y as f64);
                let y1 = hi.y.min(y as f64 + 1.);
                let x0 = lo.x + slope * (y0 - lo.y);
                let x1 = lo.x + slope * (y1 - lo.y);
                let left = x0.min(x1);
                let right = x0.max(x1);
                let prim = |x: f64| if x >= 1. { x - 0.5 } else { 0.5 * x.max(0.).powi(2) };
                for x in area.x0 as usize..(right.ceil() as usize).min(self.width) {
                    let t = x as f64;
                    let weight = if left >= t + 1. {
                        1.
                    } else if right == left {
                        left - t
                    } else {
                        (prim(right - t) - prim(left - t)) / (right - left)
                    };
                    let weight = weight * sign * alpha * (y1 - y0);
                    for (dst, src) in self.buf[y * self.width + x].iter_mut().zip(color) {
                        *dst += (weight * src) as f32;
                    }
                }
            }
        }
    }
}

fn clip_polygon_by_convex(
    poly: &[Point],
    convex: &[Point],
    ccw: bool,
    inv: Affine,
    offset: Vec2,
    first: &mut Vec<Point>,
    second: &mut Vec<Point>,
) -> bool {
    first.clear();
    first.extend_from_slice(poly);
    let n = convex.len();
    for idx in 0..n {
        let a = convex[idx];
        let b = convex[(idx + 1) % n];
        let ex = b.x - a.x;
        let ey = b.y - a.y;
        let distance = |v: Point| {
            let q = (inv * v) - offset;
            let cross = ex * (q.y - a.y) - ey * (q.x - a.x);
            if ccw { cross } else { -cross }
        };
        cut(first, second, distance);
        if second.len() < 3 {
            return false;
        }
        std::mem::swap(first, second);
    }
    true
}
