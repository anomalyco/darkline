//! Flattening and geometric helpers for general tiling cells.

use kurbo::{Affine, BezPath, PathEl, Point, Rect};
use vello_common::flatten::{Line, Point as FlatPoint};

/// Maximum recursion depth while flattening a curve segment.
const MAX_DEPTH: u32 = 96;
/// Upper bound on the vertices of a convex polygon used for a direct cell clip.
const MAX_POLYGON_POINTS: usize = 64;

/// Maximum distance in device pixels between a flattened curve and the true curve.
pub(super) const FLATTEN_TOLERANCE: f64 = 0.05;

/// A simple convex polygon in pattern space.
pub(super) struct ConvexPoly {
    pub(super) points: Vec<Point>,
    /// Whether the vertices are ordered counter-clockwise in mathematical coordinates.
    pub(super) ccw: bool,
}

/// Return the vertices of a single simple convex polygon path, if the path is one.
pub(super) fn convex_polygon(path: &BezPath) -> Option<ConvexPoly> {
    let mut pts = Vec::new();
    let mut closed = false;
    for el in path.iter() {
        match el {
            PathEl::MoveTo(p) => {
                if !pts.is_empty() || closed {
                    return None;
                }
                pts.push(p);
            }
            PathEl::LineTo(p) => {
                if pts.is_empty() || closed {
                    return None;
                }
                pts.push(p);
            }
            PathEl::ClosePath => {
                if pts.is_empty() || closed {
                    return None;
                }
                closed = true;
            }
            PathEl::QuadTo(..) | PathEl::CurveTo(..) => return None,
        }
    }

    let mut clean: Vec<Point> = Vec::with_capacity(pts.len());
    for p in pts {
        if !p.is_finite() {
            return None;
        }
        if clean.last().is_some_and(|q| q.distance_squared(p) == 0.0) {
            continue;
        }
        clean.push(p);
    }
    while clean.len() > 1 && clean[0].distance_squared(*clean.last()?) == 0.0 {
        clean.pop();
    }
    if clean.len() < 3 || clean.len() > MAX_POLYGON_POINTS {
        return None;
    }

    let n = clean.len();
    let mut area2 = 0.0;
    for i in 0..n {
        let a = clean[i];
        let b = clean[(i + 1) % n];
        area2 += a.x * b.y - b.x * a.y;
    }
    if !area2.is_finite() || area2 == 0.0 {
        return None;
    }
    let ccw = area2 > 0.0;

    // Every vertex must lie on the interior side of every edge. This rejects
    // self-intersecting and concave polygons, not only reflex vertices.
    for i in 0..n {
        let a = clean[i];
        let b = clean[(i + 1) % n];
        let ex = b.x - a.x;
        let ey = b.y - a.y;
        let len = ex.hypot(ey);
        if len == 0.0 {
            return None;
        }
        let eps = 1e-12 * len * len.max(1.0);
        for p in &clean {
            if *p == a || *p == b {
                continue;
            }
            let cross = ex * (p.y - a.y) - ey * (p.x - a.x);
            if (ccw && cross < -eps) || (!ccw && cross > eps) {
                return None;
            }
        }
    }

    Some(ConvexPoly { points: clean, ccw })
}

/// Flatten a filled path into lines in a local device-space target, clipped to
/// the target rectangle in double precision. Open subpaths are closed, as for
/// a PDF fill. Returns `None` if the geometry cannot be represented within
/// `max_lines`.
pub(super) fn flatten_closed(
    path: &BezPath,
    matrix: Affine,
    width: u16,
    height: u16,
    tolerance: f64,
    max_lines: usize,
) -> Option<Vec<Line>> {
    if width == 0 || height == 0 {
        return Some(Vec::new());
    }
    if matrix.as_coeffs().iter().any(|c| !c.is_finite()) {
        return None;
    }
    let inv = matrix.inverse();
    if !inv.is_finite() {
        return None;
    }
    let target = Rect::new(0.0, 0.0, f64::from(width), f64::from(height));
    let view = inv.transform_rect_bbox(target);
    if !view.is_finite() {
        return None;
    }

    let mut flattener = Flattener {
        matrix,
        width: f64::from(width),
        height: f64::from(height),
        tolerance,
        max_lines,
        lines: Vec::new(),
        overflow: false,
    };

    let mut start = Point::ZERO;
    let mut current = Point::ZERO;
    let mut open = false;
    for el in path.iter() {
        match el {
            PathEl::MoveTo(p) => {
                if !p.is_finite() {
                    return None;
                }
                if open {
                    flattener.emit_pattern_line(current, start);
                }
                start = p;
                current = p;
                open = true;
            }
            PathEl::LineTo(p) => {
                if !p.is_finite() {
                    return None;
                }
                if !open {
                    start = current;
                    open = true;
                }
                flattener.emit_pattern_line(current, p);
                current = p;
            }
            PathEl::QuadTo(c, p) => {
                if !c.is_finite() || !p.is_finite() {
                    return None;
                }
                if !open {
                    start = current;
                    open = true;
                }
                flattener.quad(current, c, p, 0);
                current = p;
            }
            PathEl::CurveTo(c1, c2, p) => {
                if !c1.is_finite() || !c2.is_finite() || !p.is_finite() {
                    return None;
                }
                if !open {
                    start = current;
                    open = true;
                }
                flattener.cubic(current, c1, c2, p, 0);
                current = p;
            }
            PathEl::ClosePath => {
                if open {
                    flattener.emit_pattern_line(current, start);
                    open = false;
                }
                current = start;
            }
        }
        if flattener.overflow {
            return None;
        }
    }
    if open {
        flattener.emit_pattern_line(current, start);
    }
    if flattener.overflow {
        return None;
    }
    Some(flattener.lines)
}

struct Flattener {
    matrix: Affine,
    width: f64,
    height: f64,
    tolerance: f64,
    max_lines: usize,
    lines: Vec<Line>,
    overflow: bool,
}

impl Flattener {
    fn emit_pattern_line(&mut self, p0: Point, p1: Point) {
        if self.overflow {
            return;
        }
        if !p0.is_finite() || !p1.is_finite() {
            self.overflow = true;
            return;
        }
        let a = self.matrix * p0;
        let b = self.matrix * p1;
        if !a.is_finite() || !b.is_finite() {
            self.overflow = true;
            return;
        }
        self.clip_emit(a, b);
    }

    /// Clip a line to the local target while preserving the winding of edges
    /// left of the target, as the exact coverage rasteriser does.
    fn clip_emit(&mut self, p0: Point, p1: Point) {
        if self.overflow {
            return;
        }
        if !p0.is_finite() || !p1.is_finite() {
            self.overflow = true;
            return;
        }
        let (top, bottom, forward) = if p0.y < p1.y { (p0, p1, true) } else { (p1, p0, false) };
        if top.y >= bottom.y || bottom.y <= 0.0 || top.y >= self.height {
            return;
        }
        let dxdy = (bottom.x - top.x) / (bottom.y - top.y);
        if !dxdy.is_finite() {
            self.overflow = true;
            return;
        }
        let x_at = |y: f64| top.x + (y - top.y) * dxdy;
        let y0 = top.y.max(0.0);
        let y1 = bottom.y.min(self.height);
        if y1 <= y0 {
            return;
        }
        let mut cuts = [y0, y0, y0, y1];
        for (i, side) in [0.0, self.width].into_iter().enumerate() {
            if dxdy != 0.0 {
                let y = top.y + (side - top.x) / dxdy;
                if y > y0 && y < y1 {
                    cuts[i + 1] = y;
                }
            }
        }
        cuts[1..3].sort_by(f64::total_cmp);
        for window in cuts.windows(2) {
            let (ya, yb) = (window[0], window[1]);
            if yb <= ya {
                continue;
            }
            let mid = x_at(0.5 * (ya + yb));
            if !mid.is_finite() {
                self.overflow = true;
                return;
            }
            if mid > self.width {
                continue;
            }
            let (xa, xb) = if mid < 0.0 {
                (0.0, 0.0)
            } else {
                (x_at(ya).clamp(0.0, self.width), x_at(yb).clamp(0.0, self.width))
            };
            if !xa.is_finite() || !xb.is_finite() {
                self.overflow = true;
                return;
            }
            let (ya32, yb32) = (ya as f32, yb as f32);
            if yb32 <= ya32 {
                continue;
            }
            let (xa32, xb32) = (xa as f32, xb as f32);
            if self.lines.len() >= self.max_lines {
                self.overflow = true;
                return;
            }
            let line = if forward {
                Line::new(FlatPoint::new(xa32, ya32), FlatPoint::new(xb32, yb32))
            } else {
                Line::new(FlatPoint::new(xb32, yb32), FlatPoint::new(xa32, ya32))
            };
            self.lines.push(line);
        }
    }

    fn quad(&mut self, p0: Point, p1: Point, p2: Point, depth: u32) {
        if self.overflow {
            return;
        }
        let d0 = self.matrix * p0;
        let d1 = self.matrix * p1;
        let d2 = self.matrix * p2;
        if !d0.is_finite() || !d1.is_finite() || !d2.is_finite() {
            self.overflow = true;
            return;
        }
        let db = control_box(&[d0, d1, d2]);
        let dev = Rect::new(0.0, 0.0, self.width, self.height);
        if !rects_overlap(db, dev) {
            // Only curves to the left of the viewport crossing its y span affect winding at x=0.
            if db.x1 < 0.0 && db.y1 >= 0.0 && db.y0 <= self.height {
                if depth >= MAX_DEPTH || monotonic_y(&[d0, d1, d2]) {
                    self.clip_emit(d0, d2);
                } else {
                    self.split_quad(p0, p1, p2, depth + 1);
                }
            }
            return;
        }
        if depth >= MAX_DEPTH || flat_quad(d0, d1, d2, self.tolerance) {
            self.clip_emit(d0, d2);
        } else {
            self.split_quad(p0, p1, p2, depth + 1);
        }
    }

    fn split_quad(&mut self, p0: Point, p1: Point, p2: Point, depth: u32) {
        let p01 = midpoint(p0, p1);
        let p12 = midpoint(p1, p2);
        let pm = midpoint(p01, p12);
        self.quad(p0, p01, pm, depth);
        self.quad(pm, p12, p2, depth);
    }

    fn cubic(&mut self, p0: Point, p1: Point, p2: Point, p3: Point, depth: u32) {
        if self.overflow {
            return;
        }
        let d0 = self.matrix * p0;
        let d1 = self.matrix * p1;
        let d2 = self.matrix * p2;
        let d3 = self.matrix * p3;
        if !d0.is_finite() || !d1.is_finite() || !d2.is_finite() || !d3.is_finite() {
            self.overflow = true;
            return;
        }
        let db = control_box(&[d0, d1, d2, d3]);
        let dev = Rect::new(0.0, 0.0, self.width, self.height);
        if !rects_overlap(db, dev) {
            // Only curves to the left of the viewport crossing its y span affect winding at x=0.
            if db.x1 < 0.0 && db.y1 >= 0.0 && db.y0 <= self.height {
                if depth >= MAX_DEPTH || monotonic_y(&[d0, d1, d2, d3]) {
                    self.clip_emit(d0, d3);
                } else {
                    self.split_cubic(p0, p1, p2, p3, depth + 1);
                }
            }
            return;
        }
        if depth >= MAX_DEPTH || flat_cubic(d0, d1, d2, d3, self.tolerance) {
            self.clip_emit(d0, d3);
        } else {
            self.split_cubic(p0, p1, p2, p3, depth + 1);
        }
    }

    fn split_cubic(&mut self, p0: Point, p1: Point, p2: Point, p3: Point, depth: u32) {
        let p01 = midpoint(p0, p1);
        let p12 = midpoint(p1, p2);
        let p23 = midpoint(p2, p3);
        let p012 = midpoint(p01, p12);
        let p123 = midpoint(p12, p23);
        let pm = midpoint(p012, p123);
        self.cubic(p0, p01, p012, pm, depth);
        self.cubic(pm, p123, p23, p3, depth);
    }
}

fn midpoint(a: Point, b: Point) -> Point {
    Point::new(0.5 * (a.x + b.x), 0.5 * (a.y + b.y))
}

fn control_box(points: &[Point]) -> Rect {
    let (mut x0, mut y0, mut x1, mut y1) = (f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY);
    for p in points {
        x0 = x0.min(p.x);
        y0 = y0.min(p.y);
        x1 = x1.max(p.x);
        y1 = y1.max(p.y);
    }
    Rect::new(x0, y0, x1, y1)
}

fn rects_overlap(a: Rect, b: Rect) -> bool {
    a.x0 <= b.x1 && a.x1 >= b.x0 && a.y0 <= b.y1 && a.y1 >= b.y0
}

fn monotonic_y(points: &[Point]) -> bool {
    points.windows(2).all(|w| w[0].y <= w[1].y)
        || points.windows(2).all(|w| w[0].y >= w[1].y)
}

fn near_segment(a: Point, b: Point, p: Point, tolerance: f64) -> bool {
    let dx = b.x - a.x;
    let dy = b.y - a.y;
    let len2 = dx * dx + dy * dy;
    if len2 > 1e-24 {
        let cross = (p.x - a.x) * dy - (p.y - a.y) * dx;
        cross * cross <= tolerance * tolerance * len2
    } else {
        let px = p.x - a.x;
        let py = p.y - a.y;
        px * px + py * py <= tolerance * tolerance
    }
}

const CONTOUR_MAX_POINTS: usize = 48;
const CONTOUR_DEPTH: u32 = 24;

/// Flatten a path into closed polygon contours in path space. Curves are
/// flattened to `tolerance` in path units; returns `None` for degenerate,
/// non-finite or overlong contours so the caller can keep its general path.
pub(super) fn flatten_contours(path: &BezPath, tolerance: f64) -> Option<Vec<Vec<Point>>> {
    if !(tolerance > 0.0 && tolerance.is_finite()) {
        return None;
    }
    let mut contours = Vec::new();
    let mut current: Vec<Point> = Vec::new();
    let mut start = Point::ZERO;
    let mut point = Point::ZERO;
    let mut open = false;
    for el in path.iter() {
        match el {
            PathEl::MoveTo(p) => {
                if !p.is_finite() {
                    return None;
                }
                if open {
                    finish_contour(&mut current, &mut contours)?;
                }
                current.clear();
                current.push(p);
                start = p;
                point = p;
                open = true;
            }
            PathEl::LineTo(p) => {
                if !p.is_finite() {
                    return None;
                }
                if !open {
                    current.clear();
                    push_contour_point(&mut current, point)?;
                    start = point;
                    open = true;
                }
                push_contour_point(&mut current, p)?;
                point = p;
            }
            PathEl::QuadTo(c, p) => {
                if !c.is_finite() || !p.is_finite() {
                    return None;
                }
                if !open {
                    current.clear();
                    push_contour_point(&mut current, point)?;
                    start = point;
                    open = true;
                }
                flatten_quad_contour(point, c, p, tolerance, &mut current, 0)?;
                point = p;
            }
            PathEl::CurveTo(c1, c2, p) => {
                if !c1.is_finite() || !c2.is_finite() || !p.is_finite() {
                    return None;
                }
                if !open {
                    current.clear();
                    push_contour_point(&mut current, point)?;
                    start = point;
                    open = true;
                }
                flatten_cubic_contour(point, c1, c2, p, tolerance, &mut current, 0)?;
                point = p;
            }
            PathEl::ClosePath => {
                if open {
                    push_contour_point(&mut current, start)?;
                    finish_contour(&mut current, &mut contours)?;
                    open = false;
                }
                point = start;
            }
        }
    }
    if open {
        finish_contour(&mut current, &mut contours)?;
    }
    Some(contours)
}

fn push_contour_point(out: &mut Vec<Point>, p: Point) -> Option<()> {
    if !p.is_finite() {
        return None;
    }
    if out.last().is_some_and(|q| q.distance_squared(p) <= 1e-24) {
        return Some(());
    }
    if out.len() >= CONTOUR_MAX_POINTS {
        return None;
    }
    out.push(p);
    Some(())
}

fn finish_contour(current: &mut Vec<Point>, contours: &mut Vec<Vec<Point>>) -> Option<()> {
    if current.is_empty() {
        return Some(());
    }
    while current.len() > 1 && current[0].distance_squared(*current.last()?) <= 1e-24 {
        current.pop();
    }
    if current.len() >= 3 {
        contours.push(std::mem::take(current));
    } else {
        current.clear();
    }
    Some(())
}

fn flatten_quad_contour(
    p0: Point,
    p1: Point,
    p2: Point,
    tolerance: f64,
    out: &mut Vec<Point>,
    depth: u32,
) -> Option<()> {
    if depth >= CONTOUR_DEPTH || flat_quad(p0, p1, p2, tolerance) {
        return push_contour_point(out, p2);
    }
    let p01 = midpoint(p0, p1);
    let p12 = midpoint(p1, p2);
    let pm = midpoint(p01, p12);
    flatten_quad_contour(p0, p01, pm, tolerance, out, depth + 1)?;
    flatten_quad_contour(pm, p12, p2, tolerance, out, depth + 1)
}

fn flatten_cubic_contour(
    p0: Point,
    p1: Point,
    p2: Point,
    p3: Point,
    tolerance: f64,
    out: &mut Vec<Point>,
    depth: u32,
) -> Option<()> {
    if depth >= CONTOUR_DEPTH || flat_cubic(p0, p1, p2, p3, tolerance) {
        return push_contour_point(out, p3);
    }
    let p01 = midpoint(p0, p1);
    let p12 = midpoint(p1, p2);
    let p23 = midpoint(p2, p3);
    let p012 = midpoint(p01, p12);
    let p123 = midpoint(p12, p23);
    let pm = midpoint(p012, p123);
    flatten_cubic_contour(p0, p01, p012, pm, tolerance, out, depth + 1)?;
    flatten_cubic_contour(pm, p123, p23, p3, tolerance, out, depth + 1)
}

fn flat_quad(a: Point, b: Point, c: Point, tolerance: f64) -> bool {
    near_segment(a, c, b, tolerance)
}

fn flat_cubic(a: Point, b: Point, c: Point, d: Point, tolerance: f64) -> bool {
    near_segment(a, d, b, tolerance) && near_segment(a, d, c, tolerance)
}
