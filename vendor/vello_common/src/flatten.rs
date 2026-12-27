// Copyright 2025 the Vello Authors
// SPDX-License-Identifier: Apache-2.0 OR MIT

//! Flattening filled and stroked paths.

use crate::flatten_simd::{Callback, LinePathEl};
use crate::geometry::RectU16;
#[cfg(not(feature = "std"))]
use crate::kurbo::common::FloatFuncs as _;
use crate::kurbo::{
    self, Affine, BezPath, Cap, Join, PathEl, Point as KurboPoint, Stroke, StrokeCtx, StrokeOpts,
};
use alloc::vec::Vec;
use fearless_simd::{Level, Simd, dispatch};
use log::warn;
use smallvec::SmallVec;

pub use crate::flatten_simd::FlattenCtx;

// The current tolerance is set to 0.25. Since `sqrt` doesn't work in const contexts, we instead
// hardcode the squared tolerance and derive the others from that.
pub(crate) const SQRT_TOL: f64 = 0.5;
pub(crate) const TOL: f64 = SQRT_TOL * SQRT_TOL;
pub(crate) const TOL_2: f64 = TOL * TOL;

/// A point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Point {
    /// The x coordinate of the point.
    pub x: f32,
    /// The y coordinate of the point.
    pub y: f32,
}

impl Point {
    /// The point `(0, 0)`.
    pub const ZERO: Self = Self::new(0., 0.);

    /// Create a new point.
    pub const fn new(x: f32, y: f32) -> Self {
        Self { x, y }
    }
}

impl From<kurbo::Point> for Point {
    #[inline(always)]
    fn from(value: kurbo::Point) -> Self {
        Self {
            x: value.x as f32,
            y: value.y as f32,
        }
    }
}

impl core::ops::Add for Point {
    type Output = Self;

    fn add(self, rhs: Self) -> Self {
        Self::new(self.x + rhs.x, self.y + rhs.y)
    }
}

impl core::ops::Sub for Point {
    type Output = Self;

    fn sub(self, rhs: Self) -> Self {
        Self::new(self.x - rhs.x, self.y - rhs.y)
    }
}

impl core::ops::Mul<f32> for Point {
    type Output = Self;

    fn mul(self, rhs: f32) -> Self {
        Self::new(self.x * rhs, self.y * rhs)
    }
}

/// A line.
#[derive(Clone, Copy, Debug)]
pub struct Line {
    /// The start point of the line.
    pub p0: Point,
    /// The end point of the line.
    pub p1: Point,
}

impl Line {
    /// Create a new line.
    pub fn new(p0: Point, p1: Point) -> Self {
        Self { p0, p1 }
    }
}

/// Flatten a filled Bézier path into line segments.
///
/// # Open subpaths and culling
///
/// Open subpaths in the input path get closed by connecting the last endpoint in the subpath to
/// the starting point. The output lines in `line_buf` describe the flattened path, but these lines
/// may describe open subpaths, as some path elements may have been culled.
///
/// For example, consider the following, where the box describes the viewport, a path is marked by
/// `*`, and the region to be filled in the viewport is shaded. For ease of drawing the ASCII art,
/// the path elements are all lines ([`PathEl::LineTo`]), but the same also holds for Bézier path
/// elements.
///
/// ```text
///    ---> winding scan direction
///
///                   * * * * *
///                 *         *
///    ---------- * -----     *
///    |        *░░░░░░░|     *
///    |      *░░░░░░░░░|     *
///    |    *░░░░░░░░░░░|     *
///    |  *░░░░░░░░░░░░░|     *
///    |*░░░░░░░░░░░░░░░|     *
///   *|░░░░░░░░░░░░░░░░|     *
/// *  |░░░░░░░░░░░░░░░░|     *
/// *  |░░░░░░░░░░░░░░░░|     *
/// *  ------------------     *
/// *                         *
/// *                         *
/// *                         *
/// *                         *
/// *                         *
/// *                         *
/// *                         *
/// * * * * * * * * * * * * * *
/// ```
///
/// Because the winding scan direction is from left to right, only the left-of-viewport and
/// diagonal lines matter in later stages of rendering for the winding number and pixel coverage.
/// The other three lines can be culled.
///
/// ```text
///                   *
///                 *
///    ---------- * -----
///    |        *░░░░░░░|
///    |      *░░░░░░░░░|
///    |    *░░░░░░░░░░░|
///    |  *░░░░░░░░░░░░░|
///    |*░░░░░░░░░░░░░░░|
///   *|░░░░░░░░░░░░░░░░|
/// *  |░░░░░░░░░░░░░░░░|
/// *  |░░░░░░░░░░░░░░░░|
/// *  ------------------
/// *
/// *
/// *
/// *
/// *
/// *
/// *
/// ```
///
/// It is important to keep these flattened subpaths open after culling, as closing the subpaths
/// might yield different geometry like the following.
///
/// ```text
///                   *
///                 **
///    ---------- * *----
///    |        *░░*    |
///    |      *░░░*     |
///    |    *░░░░*      |
///    |  *░░░░░*       |
///    |*░░░░░░*        |
///   *|░░░░░░*         |
/// *  |░░░░░*          |
/// *  |░░░░*           |
/// *  --- * ------------
/// *     *
/// *    *
/// *   *
/// *  *
/// * *
/// **
/// *
/// ```
pub fn fill(
    level: Level,
    path: impl IntoIterator<Item = PathEl>,
    affine: Affine,
    line_buf: &mut Vec<Line>,
    ctx: &mut FlattenCtx,
    cull_bbox: RectU16,
) {
    dispatch!(level, simd => fill_impl(simd, path, affine, line_buf, ctx, cull_bbox));
}

/// Flatten a filled bezier path into line segments.
///
/// See the note about open subpaths and culling on [`fill`].
#[inline(always)]
pub fn fill_impl<S: Simd>(
    simd: S,
    path: impl IntoIterator<Item = PathEl>,
    affine: Affine,
    line_buf: &mut Vec<Line>,
    flatten_ctx: &mut FlattenCtx,
    cull_bbox: RectU16,
) {
    line_buf.clear();
    let mut lb = FlattenerCallback {
        line_buf,
        start: Point::ZERO,
        p0: Point::ZERO,
        is_nan: false,
    };

    crate::flatten_simd::flatten(simd, path, affine, &mut lb, flatten_ctx, cull_bbox);

    // A path that contains NaN is ill-defined, so ignore it.
    if lb.is_nan {
        warn!("A path contains NaN, ignoring it.");

        line_buf.clear();
    }
}
/// Flatten a stroked Bézier path into line segments.
///
/// See the note about open subpaths and culling on [`fill`].
pub fn stroke(
    level: Level,
    path: impl IntoIterator<Item = PathEl>,
    style: &Stroke,
    affine: Affine,
    line_buf: &mut Vec<Line>,
    flatten_ctx: &mut FlattenCtx,
    stroke_ctx: &mut StrokeCtx,
    cull_bbox: RectU16,
) {
    let elements: SmallVec<[PathEl; 8]> = path.into_iter().collect();
    if !stroke_width_is_valid(style) {
        line_buf.clear();
        return;
    }
    let (tolerance, force_union) = stroke_expansion_params(&elements, style, affine);
    if force_union || stroke_needs_union(&elements, style) {
        let expanded = expand_stroke_union(elements.into_iter(), style, tolerance);
        fill(level, &expanded, affine, line_buf, flatten_ctx, cull_bbox);
    } else {
        expand_stroke(elements.into_iter(), style, tolerance, stroke_ctx);
        fill(
            level,
            stroke_ctx.output(),
            affine,
            line_buf,
            flatten_ctx,
            cull_bbox,
        );
    }
}

/// Expand a stroked path into a filled path.
///
/// The returned path is suitable for filling with the nonzero winding rule. Its
/// primitives all have positive orientation, so overlapping stroke regions
/// merge instead of cancelling when half the line width is large relative to a
/// subpath's geometry. Invalid or non-positive widths produce an empty path.
pub fn expand_stroke_path(
    path: impl IntoIterator<Item = PathEl>,
    style: &Stroke,
    tolerance: f64,
) -> BezPath {
    let elements: SmallVec<[PathEl; 8]> = path.into_iter().collect();
    if !stroke_width_is_valid(style) {
        return BezPath::new();
    }
    if stroke_needs_union(&elements, style) {
        expand_stroke_union(elements.into_iter(), style, tolerance)
    } else {
        kurbo::stroke(elements, style, &StrokeOpts::default(), tolerance)
    }
}

/// Expand a stroked path slice into a filled path.
///
/// This is equivalent to calling [`expand_stroke_path`] with the slice
/// elements and is suitable for filling with the nonzero winding rule.
pub fn stroke_outline(path: &[PathEl], style: &Stroke, tolerance: f64) -> BezPath {
    expand_stroke_path(path.iter().copied(), style, tolerance)
}

/// Return the `(tolerance, force_union)` expansion parameters that [`stroke`]
/// uses for `path` under `style` and `affine`, so callers that cache or
/// pre-expand stroke outlines produce the exact same geometry.
pub fn stroke_expansion_params(path: &[PathEl], style: &Stroke, affine: Affine) -> (f64, bool) {
    // Scale the tolerance by the largest column norm of the transform so that
    // rotations and skews do not under- or over-estimate the device-space error.
    let [a, b, c, d, _, _] = affine.as_coeffs();
    let col0 = a.hypot(b);
    let col1 = c.hypot(d);
    let max_scale = col0.max(col1);
    let min_scale = col0.min(col1);
    // When a curved stroke is thinner than 4 * TOL (1 px) in device space,
    // expanding into separate left/right offset Beziers and flattening each
    // contour independently at device-space TOL lets the two edges pinch or
    // cross, cancelling signed winding and dropping most of the stroke's ink.
    // Flatten the centerline first so each segment's two edges are parallel
    // straight lines separated by the exact stroke width.
    let thin_curved = style.width * min_scale < 4.0 * TOL
        && max_scale.is_finite()
        && max_scale > 0.0
        && path
            .iter()
            .any(|el| matches!(el, PathEl::QuadTo(..) | PathEl::CurveTo(..)));
    if thin_curved {
        // 0.1 device pixels preserves the arc length of tight subpixel curves
        // without over-subdividing large user-space paths scaled far down.
        ((0.1 / max_scale).max(f64::MIN_POSITIVE), true)
    } else {
        (TOL / max_scale.max(1.0), false)
    }
}

/// Expand a stroked path slice using `(tolerance, force_union)` from
/// [`stroke_expansion_params`], matching [`stroke`] identically.
pub fn stroke_outline_with(
    path: &[PathEl],
    style: &Stroke,
    tolerance: f64,
    force_union: bool,
) -> BezPath {
    if !stroke_width_is_valid(style) {
        return BezPath::new();
    }
    stroke_outline_exact(path, style, tolerance, force_union || stroke_needs_union(path, style))
}

/// Patched: expand a stroked path slice using the caller's exact `use_union` choice without
/// re-probing `stroke_needs_union`, so a trimmed tile subpath keeps the full path's expansion
/// mode even when the trimmed run alone would have switched to union expansion.
pub fn stroke_outline_exact(
    path: &[PathEl],
    style: &Stroke,
    tolerance: f64,
    use_union: bool,
) -> BezPath {
    if !stroke_width_is_valid(style) {
        return BezPath::new();
    }
    if use_union {
        expand_stroke_union(path.iter().copied(), style, tolerance)
    } else {
        kurbo::stroke(path.iter().copied(), style, &StrokeOpts::default(), tolerance)
    }
}

/// Expand a stroked path to a filled path in a reusable context.
///
/// This writes the offset-contour expansion produced by `kurbo::stroke_with`
/// into `stroke_ctx`. Callers that need the positive-union expansion used by
/// [`stroke`] and [`expand_stroke_path`] must use [`expand_stroke_path`],
/// because the expanded path is owned and cannot be stored in a `StrokeCtx`.
pub fn expand_stroke(
    path: impl IntoIterator<Item = PathEl>,
    style: &Stroke,
    tolerance: f64,
    stroke_ctx: &mut StrokeCtx,
) {
    kurbo::stroke_with(path, style, &StrokeOpts::default(), tolerance, stroke_ctx);
}

const MAX_ARC_STEPS: usize = 64;
const MAX_CURVE_DEPTH: u32 = 12;
const MAX_FLATTEN_SEGMENTS: usize = 1 << 18;

fn stroke_width_is_valid(style: &Stroke) -> bool {
    style.width.is_finite() && style.width > 0.0
}

fn point_is_finite(p: KurboPoint) -> bool {
    p.x.is_finite() && p.y.is_finite()
}

fn same_point(a: KurboPoint, b: KurboPoint) -> bool {
    a.x == b.x && a.y == b.y
}

fn points_span(points: &[KurboPoint]) -> f64 {
    let mut min_x = points[0].x;
    let mut max_x = min_x;
    let mut min_y = points[0].y;
    let mut max_y = min_y;
    for &p in &points[1..] {
        if p.x < min_x {
            min_x = p.x;
        }
        if p.x > max_x {
            max_x = p.x;
        }
        if p.y < min_y {
            min_y = p.y;
        }
        if p.y > max_y {
            max_y = p.y;
        }
    }
    (max_x - min_x).max(max_y - min_y)
}

fn midpoint(a: KurboPoint, b: KurboPoint) -> KurboPoint {
    KurboPoint::new(a.x * 0.5 + b.x * 0.5, a.y * 0.5 + b.y * 0.5)
}

fn unit_tangent(a: KurboPoint, b: KurboPoint) -> Option<(f64, f64)> {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len = dx.hypot(dy);
    if len > 0.0 && len.is_finite() {
        Some((dx / len, dy / len))
    } else {
        None
    }
}

#[derive(Clone, Copy)]
struct EdgeVec {
    dx: f64,
    dy: f64,
    len: f64,
}

struct SubpathProbe {
    start: KurboPoint,
    current: KurboPoint,
    min_x: f64,
    min_y: f64,
    max_x: f64,
    max_y: f64,
    first_edge: Option<EdgeVec>,
    prev_edge: Option<EdgeVec>,
    perimeter: f64,
    area2: f64,
    prev_rel_x: f64,
    prev_rel_y: f64,
    closed: bool,
    valid: bool,
    short_sharp: bool,
    tiny_element: bool,
}

impl SubpathProbe {
    fn new(start: KurboPoint) -> Self {
        Self {
            start,
            current: start,
            min_x: start.x,
            min_y: start.y,
            max_x: start.x,
            max_y: start.y,
            first_edge: None,
            prev_edge: None,
            perimeter: 0.0,
            area2: 0.0,
            prev_rel_x: 0.0,
            prev_rel_y: 0.0,
            closed: false,
            valid: point_is_finite(start),
            short_sharp: false,
            tiny_element: false,
        }
    }

    fn include(&mut self, p: KurboPoint) {
        if p.x < self.min_x {
            self.min_x = p.x;
        }
        if p.y < self.min_y {
            self.min_y = p.y;
        }
        if p.x > self.max_x {
            self.max_x = p.x;
        }
        if p.y > self.max_y {
            self.max_y = p.y;
        }
    }

    fn sharp_pair(a: EdgeVec, b: EdgeVec, width: f64) -> bool {
        a.len < width && b.len < width && a.dx * b.dx + a.dy * b.dy <= 0.5 * a.len * b.len
    }

    fn note_edge(&mut self, dx: f64, dy: f64, width: f64) {
        let len = dx.hypot(dy);
        if !len.is_finite() || len <= 0.0 {
            return;
        }
        let edge = EdgeVec { dx, dy, len };
        if let Some(prev) = self.prev_edge {
            self.short_sharp |= Self::sharp_pair(prev, edge, width);
        } else {
            self.first_edge = Some(edge);
        }
        self.prev_edge = Some(edge);
    }

    fn advance_to(&mut self, p: KurboPoint, perimeter_add: f64) {
        let rel_x = p.x - self.start.x;
        let rel_y = p.y - self.start.y;
        self.area2 += self.prev_rel_x * rel_y - rel_x * self.prev_rel_y;
        self.perimeter += perimeter_add;
        self.prev_rel_x = rel_x;
        self.prev_rel_y = rel_y;
        self.current = p;
        self.include(p);
    }

    fn add_line(&mut self, p: KurboPoint, width: f64) {
        if !self.valid {
            return;
        }
        if !point_is_finite(p) {
            self.valid = false;
            return;
        }
        self.include(p);
        let dx = p.x - self.current.x;
        let dy = p.y - self.current.y;
        let len = dx.hypot(dy);
        if len > 0.0 && len.is_finite() {
            if len < width {
                self.tiny_element = true;
            }
            self.note_edge(dx, dy, width);
            self.advance_to(p, len);
        } else {
            self.current = p;
        }
    }

    fn add_quad(&mut self, p1: KurboPoint, p2: KurboPoint, width: f64) {
        if !self.valid {
            return;
        }
        if !point_is_finite(p1) || !point_is_finite(p2) {
            self.valid = false;
            return;
        }
        self.include(p1);
        self.include(p2);
        let p0 = self.current;
        if same_point(p1, p0) && same_point(p2, p0) {
            self.current = p2;
            return;
        }
        if points_span(&[p0, p1, p2]) < width && (p2.x - p0.x).hypot(p2.y - p0.y) < width {
            self.tiny_element = true;
        }
        let mut dx = p2.x - p0.x;
        let mut dy = p2.y - p0.y;
        if dx == 0.0 && dy == 0.0 {
            dx = p1.x - p0.x;
            dy = p1.y - p0.y;
        }
        if dx != 0.0 || dy != 0.0 {
            self.note_edge(dx, dy, width);
        }
        let perimeter = (p1.x - p0.x).hypot(p1.y - p0.y) + (p2.x - p1.x).hypot(p2.y - p1.y);
        self.advance_to(p2, perimeter);
    }

    fn add_cubic(&mut self, p1: KurboPoint, p2: KurboPoint, p3: KurboPoint, width: f64) {
        if !self.valid {
            return;
        }
        if !point_is_finite(p1) || !point_is_finite(p2) || !point_is_finite(p3) {
            self.valid = false;
            return;
        }
        self.include(p1);
        self.include(p2);
        self.include(p3);
        let p0 = self.current;
        if same_point(p1, p0) && same_point(p2, p0) && same_point(p3, p0) {
            self.current = p3;
            return;
        }
        if points_span(&[p0, p1, p2, p3]) < width && (p3.x - p0.x).hypot(p3.y - p0.y) < width {
            self.tiny_element = true;
        }
        let mut dx = p3.x - p0.x;
        let mut dy = p3.y - p0.y;
        if dx == 0.0 && dy == 0.0 {
            dx = p1.x - p0.x;
            dy = p1.y - p0.y;
            if dx == 0.0 && dy == 0.0 {
                dx = p2.x - p0.x;
                dy = p2.y - p0.y;
            }
        }
        if dx != 0.0 || dy != 0.0 {
            self.note_edge(dx, dy, width);
        }
        let perimeter = (p1.x - p0.x).hypot(p1.y - p0.y)
            + (p2.x - p1.x).hypot(p2.y - p1.y)
            + (p3.x - p2.x).hypot(p3.y - p2.y);
        self.advance_to(p3, perimeter);
    }

    fn finish(&mut self, width: f64) -> bool {
        if !self.valid {
            return false;
        }
        if self.closed {
            let dx = self.start.x - self.current.x;
            let dy = self.start.y - self.current.y;
            let len = dx.hypot(dy);
            if len > 0.0 && len.is_finite() {
                self.note_edge(dx, dy, width);
                let start = self.start;
                self.advance_to(start, len);
            }
            if let (Some(prev), Some(first)) = (self.prev_edge, self.first_edge)
                && Self::sharp_pair(prev, first, width)
            {
                self.short_sharp = true;
            }
        }
        if self.short_sharp || (self.closed && self.tiny_element) {
            return true;
        }
        if self.closed
            && self.perimeter > 0.0
            && self.perimeter.is_finite()
            && self.area2.is_finite()
            && width * self.perimeter >= self.area2.abs()
        {
            return true;
        }
        let min_dim = (self.max_x - self.min_x).min(self.max_y - self.min_y);
        if min_dim > 0.0 && min_dim.is_finite() {
            if width * 2.0 >= min_dim {
                return true;
            }
            if self.closed && width * 4.0 >= min_dim {
                return true;
            }
        }
        false
    }
}

/// Patched: whether `elements` contains a short/sharp corner or tight closed loop that selects
/// `expand_stroke_union` in [`stroke`], exposed so callers trimming off-tile segments can keep
/// the same expansion mode as the full path (avoiding AA drift across tile boundaries).
pub fn stroke_needs_union(elements: &[PathEl], style: &Stroke) -> bool {
    let width = style.width;
    let mut active: Option<SubpathProbe> = None;
    let mut pending_start: Option<KurboPoint> = None;
    for &el in elements {
        if !matches!(el, PathEl::MoveTo(_) | PathEl::ClosePath) && active.is_none() {
            if let Some(start) = pending_start.take() {
                active = Some(SubpathProbe::new(start));
            } else {
                continue;
            }
        }
        match el {
            PathEl::MoveTo(p) => {
                if let Some(probe) = active.as_mut()
                    && probe.finish(width)
                {
                    return true;
                }
                active = Some(SubpathProbe::new(p));
                pending_start = None;
            }
            PathEl::LineTo(p) => {
                if let Some(probe) = active.as_mut() {
                    probe.add_line(p, width);
                }
            }
            PathEl::QuadTo(p1, p2) => {
                if let Some(probe) = active.as_mut() {
                    probe.add_quad(p1, p2, width);
                }
            }
            PathEl::CurveTo(p1, p2, p3) => {
                if let Some(probe) = active.as_mut() {
                    probe.add_cubic(p1, p2, p3, width);
                }
            }
            PathEl::ClosePath => {
                if let Some(mut probe) = active.take() {
                    probe.closed = true;
                    let start = probe.start;
                    if probe.finish(width) {
                        return true;
                    }
                    pending_start = Some(start);
                }
            }
        }
        if active.as_ref().is_some_and(|probe| probe.short_sharp) {
            return true;
        }
        if active.as_ref().is_some_and(|probe| !probe.valid) {
            active = None;
        }
    }
    active.as_mut().is_some_and(|probe| probe.finish(width))
}

struct StrokeExpander<'a> {
    style: &'a Stroke,
    half_width: f64,
    tolerance: f64,
    out: BezPath,
    scratch: Vec<KurboPoint>,
    flatten_budget: usize,
}

struct SubpathBuilder {
    points: Vec<KurboPoint>,
    interior: Vec<bool>,
    start: KurboPoint,
    current: KurboPoint,
    valid: bool,
    closed: bool,
    has_segment: bool,
}

impl SubpathBuilder {
    fn new(start: KurboPoint) -> Self {
        let mut points = Vec::new();
        points.push(start);
        let mut interior = Vec::new();
        interior.push(false);
        Self {
            points,
            interior,
            start,
            current: start,
            valid: point_is_finite(start),
            closed: false,
            has_segment: false,
        }
    }

    fn push_point(&mut self, p: KurboPoint, interior_vertex: bool) {
        if !self.valid {
            return;
        }
        if !point_is_finite(p) {
            self.valid = false;
            return;
        }
        if self.points.last().is_some_and(|last| same_point(*last, p)) {
            if !interior_vertex && let Some(flag) = self.interior.last_mut() {
                *flag = false;
            }
            self.current = p;
            return;
        }
        self.points.push(p);
        self.interior.push(interior_vertex);
        self.current = p;
    }

    fn add_line(&mut self, p: KurboPoint) {
        if !self.valid {
            return;
        }
        if !point_is_finite(p) {
            self.valid = false;
            return;
        }
        self.has_segment = true;
        if same_point(self.current, p) {
            return;
        }
        self.push_point(p, false);
    }

    fn add_quad(&mut self, p1: KurboPoint, p2: KurboPoint, tolerance: f64, budget: &mut usize) {
        if !self.valid {
            return;
        }
        if !point_is_finite(p1) || !point_is_finite(p2) {
            self.valid = false;
            return;
        }
        self.has_segment = true;
        let p0 = self.current;
        if same_point(p1, p0) && same_point(p2, p0) {
            self.current = p2;
            return;
        }
        flatten_quad(self, p0, p1, p2, tolerance, MAX_CURVE_DEPTH, budget, true);
    }

    fn add_cubic(
        &mut self,
        p1: KurboPoint,
        p2: KurboPoint,
        p3: KurboPoint,
        tolerance: f64,
        budget: &mut usize,
    ) {
        if !self.valid {
            return;
        }
        if !point_is_finite(p1) || !point_is_finite(p2) || !point_is_finite(p3) {
            self.valid = false;
            return;
        }
        self.has_segment = true;
        let p0 = self.current;
        if same_point(p1, p0) && same_point(p2, p0) && same_point(p3, p0) {
            self.current = p3;
            return;
        }
        flatten_cubic(
            self,
            p0,
            p1,
            p2,
            p3,
            tolerance,
            MAX_CURVE_DEPTH,
            budget,
            true,
        );
    }
}

fn point_segment_dist_sq(p: KurboPoint, a: KurboPoint, b: KurboPoint) -> f64 {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len2 = dx * dx + dy * dy;
    let px = p.x - a.x;
    let py = p.y - a.y;
    if len2 > 0.0 && len2.is_finite() {
        let t = (px * dx + py * dy) / len2;
        if t <= 0.0 {
            px * px + py * py
        } else if t >= 1.0 {
            let qx = p.x - b.x;
            let qy = p.y - b.y;
            qx * qx + qy * qy
        } else {
            let cross = px * dy - py * dx;
            (cross * cross) / len2
        }
    } else {
        px * px + py * py
    }
}

fn quad_is_flat(p0: KurboPoint, p1: KurboPoint, p2: KurboPoint, tolerance: f64) -> bool {
    let tol2 = tolerance * tolerance;
    point_segment_dist_sq(p1, p0, p2) <= tol2
}

fn cubic_is_flat(
    p0: KurboPoint,
    p1: KurboPoint,
    p2: KurboPoint,
    p3: KurboPoint,
    tolerance: f64,
) -> bool {
    let tol2 = tolerance * tolerance;
    point_segment_dist_sq(p1, p0, p3) <= tol2 && point_segment_dist_sq(p2, p0, p3) <= tol2
}

fn flatten_quad(
    builder: &mut SubpathBuilder,
    p0: KurboPoint,
    p1: KurboPoint,
    p2: KurboPoint,
    tolerance: f64,
    depth: u32,
    budget: &mut usize,
    is_final: bool,
) {
    if !builder.valid {
        return;
    }
    let flat = depth == 0 || *budget == 0 || quad_is_flat(p0, p1, p2, tolerance);
    if flat {
        if *budget > 0 {
            *budget -= 1;
        }
        builder.push_point(p2, !is_final);
        return;
    }
    let p01 = midpoint(p0, p1);
    let p12 = midpoint(p1, p2);
    let mid = midpoint(p01, p12);
    flatten_quad(builder, p0, p01, mid, tolerance, depth - 1, budget, false);
    flatten_quad(
        builder,
        mid,
        p12,
        p2,
        tolerance,
        depth - 1,
        budget,
        is_final,
    );
}

fn flatten_cubic(
    builder: &mut SubpathBuilder,
    p0: KurboPoint,
    p1: KurboPoint,
    p2: KurboPoint,
    p3: KurboPoint,
    tolerance: f64,
    depth: u32,
    budget: &mut usize,
    is_final: bool,
) {
    if !builder.valid {
        return;
    }
    let flat = depth == 0 || *budget == 0 || cubic_is_flat(p0, p1, p2, p3, tolerance);
    if flat {
        if *budget > 0 {
            *budget -= 1;
        }
        builder.push_point(p3, !is_final);
        return;
    }
    let p01 = midpoint(p0, p1);
    let p12 = midpoint(p1, p2);
    let p23 = midpoint(p2, p3);
    let p012 = midpoint(p01, p12);
    let p123 = midpoint(p12, p23);
    let mid = midpoint(p012, p123);
    flatten_cubic(
        builder,
        p0,
        p01,
        p012,
        mid,
        tolerance,
        depth - 1,
        budget,
        false,
    );
    flatten_cubic(
        builder,
        mid,
        p123,
        p23,
        p3,
        tolerance,
        depth - 1,
        budget,
        is_final,
    );
}

fn arc_steps(angle: f64, radius: f64, tolerance: f64) -> usize {
    if !angle.is_finite() || angle <= 0.0 {
        return 0;
    }
    let ratio = if radius > 0.0 {
        (1.0 - tolerance / radius).clamp(-1.0, 1.0)
    } else {
        1.0
    };
    let max_step_angle = 2.0 * ratio.acos();
    if !max_step_angle.is_finite() || max_step_angle <= 0.0 {
        return MAX_ARC_STEPS;
    }
    let steps = (angle / max_step_angle).ceil();
    if !steps.is_finite() || steps >= MAX_ARC_STEPS as f64 {
        MAX_ARC_STEPS
    } else {
        (steps as usize).max(1)
    }
}

fn push_positive_poly(out: &mut BezPath, pts: &[KurboPoint]) {
    if pts.len() < 3 {
        return;
    }
    for &p in pts {
        if !point_is_finite(p) {
            return;
        }
    }
    let origin = pts[0];
    let mut area2 = 0.0;
    for pair in pts[1..].windows(2) {
        let ax = pair[0].x - origin.x;
        let ay = pair[0].y - origin.y;
        let bx = pair[1].x - origin.x;
        let by = pair[1].y - origin.y;
        area2 += ax * by - bx * ay;
    }
    if !area2.is_finite() || area2 == 0.0 {
        return;
    }
    out.move_to(origin);
    if area2 > 0.0 {
        for p in &pts[1..] {
            out.line_to(*p);
        }
    } else {
        for p in pts[1..].iter().rev() {
            out.line_to(*p);
        }
    }
    out.close_path();
}

impl<'a> StrokeExpander<'a> {
    fn new(style: &'a Stroke, tolerance: f64) -> Self {
        Self {
            style,
            half_width: style.width * 0.5,
            tolerance,
            out: BezPath::new(),
            scratch: Vec::with_capacity(MAX_ARC_STEPS + 2),
            flatten_budget: MAX_FLATTEN_SEGMENTS,
        }
    }

    fn into_path(self) -> BezPath {
        self.out
    }

    fn expand_path(&mut self, path: impl IntoIterator<Item = PathEl>) {
        let mut builder: Option<SubpathBuilder> = None;
        let mut pending_start: Option<KurboPoint> = None;
        for el in path {
            if !matches!(el, PathEl::MoveTo(_) | PathEl::ClosePath) && builder.is_none() {
                if let Some(start) = pending_start.take() {
                    builder = Some(SubpathBuilder::new(start));
                } else {
                    continue;
                }
            }
            match el {
                PathEl::MoveTo(p) => {
                    if let Some(previous) = builder.take() {
                        self.flush_subpath(previous);
                    }
                    builder = Some(SubpathBuilder::new(p));
                    pending_start = None;
                }
                PathEl::LineTo(p) => {
                    if let Some(current) = builder.as_mut() {
                        current.add_line(p);
                    }
                }
                PathEl::QuadTo(p1, p2) => {
                    let tolerance = self.tolerance;
                    if let Some(current) = builder.as_mut() {
                        current.add_quad(p1, p2, tolerance, &mut self.flatten_budget);
                    }
                }
                PathEl::CurveTo(p1, p2, p3) => {
                    let tolerance = self.tolerance;
                    if let Some(current) = builder.as_mut() {
                        current.add_cubic(p1, p2, p3, tolerance, &mut self.flatten_budget);
                    }
                }
                PathEl::ClosePath => {
                    if let Some(mut previous) = builder.take() {
                        previous.closed = true;
                        previous.has_segment = true;
                        let start = previous.start;
                        self.flush_subpath(previous);
                        pending_start = Some(start);
                    }
                }
            }
        }
        if let Some(previous) = builder.take() {
            self.flush_subpath(previous);
        }
    }

    fn flush_subpath(&mut self, builder: SubpathBuilder) {
        if !builder.valid {
            return;
        }
        let mut count = builder.points.len();
        if builder.closed && count >= 2 && same_point(builder.points[0], builder.points[count - 1])
        {
            count -= 1;
        }
        if count < 2 {
            // A zero-length subpath with a segment or close and round caps
            // paints a filled circle of diameter line_width (ISO 32000-1 §8.5.3.2).
            if count == 1
                && builder.has_segment
                && self.style.start_cap == Cap::Round
                && self.style.end_cap == Cap::Round
            {
                let steps =
                    arc_steps(core::f64::consts::PI, self.half_width, self.tolerance).max(8);
                self.push_semicircle(builder.points[0], (1.0, 0.0), steps);
                self.push_semicircle(builder.points[0], (-1.0, 0.0), steps);
            }
            return;
        }
        self.expand_polyline(
            &builder.points[..count],
            &builder.interior[..count],
            builder.closed,
        );
    }

    fn expand_polyline(&mut self, points: &[KurboPoint], interior: &[bool], closed: bool) {
        let count = points.len();
        if count < 2 {
            return;
        }
        let style_join = self.style.join;
        if closed {
            for (i, &a) in points.iter().enumerate() {
                let b = points[(i + 1) % count];
                if let Some(tangent) = unit_tangent(a, b) {
                    self.push_segment(a, b, tangent.0, tangent.1);
                }
            }
            for (i, &vertex) in points.iter().enumerate() {
                let prev = points[(i + count - 1) % count];
                let next = points[(i + 1) % count];
                if let (Some(t0), Some(t1)) =
                    (unit_tangent(prev, vertex), unit_tangent(vertex, next))
                {
                    let join = if interior.get(i).copied().unwrap_or(false) {
                        Join::Round
                    } else {
                        style_join
                    };
                    self.push_join(vertex, t0, t1, join);
                }
            }
        } else {
            for pair in points.windows(2) {
                let a = pair[0];
                let b = pair[1];
                if let Some(tangent) = unit_tangent(a, b) {
                    self.push_segment(a, b, tangent.0, tangent.1);
                }
            }
            if let Some(tangent) = unit_tangent(points[0], points[1]) {
                self.push_cap(points[0], (-tangent.0, -tangent.1), self.style.start_cap);
            }
            if let Some(tangent) = unit_tangent(points[count - 2], points[count - 1]) {
                self.push_cap(points[count - 1], tangent, self.style.end_cap);
            }
            for (i, &vertex) in points
                .iter()
                .enumerate()
                .skip(1)
                .take(count.saturating_sub(2))
            {
                let t0 = unit_tangent(points[i - 1], vertex);
                let t1 = unit_tangent(vertex, points[i + 1]);
                if let (Some(t0), Some(t1)) = (t0, t1) {
                    let join = if interior.get(i).copied().unwrap_or(false) {
                        Join::Round
                    } else {
                        style_join
                    };
                    self.push_join(vertex, t0, t1, join);
                }
            }
        }
    }

    fn push_segment(&mut self, a: KurboPoint, b: KurboPoint, tx: f64, ty: f64) {
        let nx = -ty;
        let ny = tx;
        let hw = self.half_width;
        let poly = [
            KurboPoint::new(a.x - nx * hw, a.y - ny * hw),
            KurboPoint::new(b.x - nx * hw, b.y - ny * hw),
            KurboPoint::new(b.x + nx * hw, b.y + ny * hw),
            KurboPoint::new(a.x + nx * hw, a.y + ny * hw),
        ];
        push_positive_poly(&mut self.out, &poly);
    }

    fn push_join(&mut self, vertex: KurboPoint, t0: (f64, f64), t1: (f64, f64), join: Join) {
        let n0 = (-t0.1, t0.0);
        let n1 = (-t1.1, t1.0);
        let cross = t0.0 * t1.1 - t0.1 * t1.0;
        let dot = t0.0 * t1.0 + t0.1 * t1.1;
        if cross == 0.0 {
            if dot < 0.0 && join == Join::Round {
                let steps =
                    arc_steps(core::f64::consts::PI, self.half_width, self.tolerance).max(2);
                self.push_semicircle(vertex, t0, steps);
            }
            return;
        }
        let (o0, o1) = if cross > 0.0 {
            ((-n0.0, -n0.1), (-n1.0, -n1.1))
        } else {
            (n0, n1)
        };
        let hw = self.half_width;
        let p0 = KurboPoint::new(vertex.x + o0.0 * hw, vertex.y + o0.1 * hw);
        let p1 = KurboPoint::new(vertex.x + o1.0 * hw, vertex.y + o1.1 * hw);
        match join {
            Join::Bevel => {
                push_positive_poly(&mut self.out, &[vertex, p0, p1]);
            }
            Join::Miter => {
                let mx = o0.0 + o1.0;
                let my = o0.1 + o1.1;
                let m_len_sq = mx * mx + my * my;
                let limit = self.style.miter_limit;
                let allowed = m_len_sq > 0.0
                    && limit > 0.0
                    && (limit.is_infinite() || 4.0 <= limit * limit * m_len_sq);
                let mut mitered = false;
                if allowed {
                    let scale = 2.0 * hw / m_len_sq;
                    let apex = KurboPoint::new(vertex.x + mx * scale, vertex.y + my * scale);
                    if point_is_finite(apex) {
                        push_positive_poly(&mut self.out, &[vertex, p0, apex, p1]);
                        mitered = true;
                    }
                }
                if !mitered {
                    push_positive_poly(&mut self.out, &[vertex, p0, p1]);
                }
            }
            Join::Round => {
                let signed_angle = cross.atan2(dot);
                let steps = arc_steps(signed_angle.abs(), hw, self.tolerance);
                if steps > 0 {
                    self.push_arc_fan(vertex, o0, o1, signed_angle, steps);
                }
            }
        }
    }

    fn push_arc_fan(
        &mut self,
        center: KurboPoint,
        o0: (f64, f64),
        o1: (f64, f64),
        signed_angle: f64,
        steps: usize,
    ) {
        let radius = self.half_width;
        self.scratch.clear();
        self.scratch.push(center);
        let perp = (-o0.1, o0.0);
        for k in 0..=steps {
            let unit = if k == 0 {
                o0
            } else if k == steps {
                o1
            } else {
                let angle = signed_angle * (k as f64 / steps as f64);
                let (sin_a, cos_a) = angle.sin_cos();
                (cos_a * o0.0 + sin_a * perp.0, cos_a * o0.1 + sin_a * perp.1)
            };
            self.scratch.push(KurboPoint::new(
                center.x + unit.0 * radius,
                center.y + unit.1 * radius,
            ));
        }
        push_positive_poly(&mut self.out, &self.scratch);
    }

    fn push_semicircle(&mut self, center: KurboPoint, dir: (f64, f64), steps: usize) {
        if steps == 0 {
            return;
        }
        let radius = self.half_width;
        let perp = (-dir.1, dir.0);
        self.scratch.clear();
        self.scratch.push(center);
        for k in 0..=steps {
            let angle =
                -core::f64::consts::FRAC_PI_2 + core::f64::consts::PI * (k as f64 / steps as f64);
            let (sin_a, cos_a) = angle.sin_cos();
            let ux = cos_a * dir.0 + sin_a * perp.0;
            let uy = cos_a * dir.1 + sin_a * perp.1;
            self.scratch.push(KurboPoint::new(
                center.x + ux * radius,
                center.y + uy * radius,
            ));
        }
        push_positive_poly(&mut self.out, &self.scratch);
    }

    fn push_cap(&mut self, center: KurboPoint, dir: (f64, f64), cap: Cap) {
        let hw = self.half_width;
        match cap {
            Cap::Butt => {}
            Cap::Square => {
                let px = -dir.1;
                let py = dir.0;
                let poly = [
                    KurboPoint::new(center.x - px * hw, center.y - py * hw),
                    KurboPoint::new(center.x + px * hw, center.y + py * hw),
                    KurboPoint::new(center.x + (px + dir.0) * hw, center.y + (py + dir.1) * hw),
                    KurboPoint::new(center.x + (dir.0 - px) * hw, center.y + (dir.1 - py) * hw),
                ];
                push_positive_poly(&mut self.out, &poly);
            }
            Cap::Round => {
                let steps = arc_steps(core::f64::consts::PI, hw, self.tolerance).max(2);
                self.push_semicircle(center, dir, steps);
            }
        }
    }
}

fn expand_stroke_union(
    path: impl Iterator<Item = PathEl>,
    style: &Stroke,
    tolerance: f64,
) -> BezPath {
    if !stroke_width_is_valid(style) {
        return BezPath::new();
    }
    let tolerance = if tolerance.is_finite() && tolerance > 0.0 {
        tolerance
    } else {
        TOL
    };
    let mut expander = StrokeExpander::new(style, tolerance);
    if style.dash_pattern.is_empty() {
        expander.expand_path(path);
    } else {
        let dashed = kurbo::dash(path, style.dash_offset, &style.dash_pattern);
        expander.expand_path(dashed);
    }
    expander.into_path()
}

struct FlattenerCallback<'a> {
    line_buf: &'a mut Vec<Line>,
    start: Point,
    p0: Point,
    is_nan: bool,
}

impl Callback for FlattenerCallback<'_> {
    #[inline(always)]
    fn callback(&mut self, el: LinePathEl) {
        match el {
            LinePathEl::MoveTo(p) => {
                self.is_nan |= p.is_nan();

                let p = p.into();
                self.start = p;
                self.p0 = p;
            }
            LinePathEl::LineTo(p) => {
                self.is_nan |= p.is_nan();

                let p = p.into();
                self.line_buf.push(Line::new(self.p0, p));
                self.p0 = p;
            }
        }
    }
}
