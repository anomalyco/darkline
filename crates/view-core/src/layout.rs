//! Where pages sit in the continuous vertical scroll at a zoom: pure math, no UI.

use reader_core::{Point, Rect, Size};
use std::f32::consts::{FRAC_PI_2, PI};
use std::ops::Range;
use std::sync::Arc;

/// Space between pages and around them, in view points at any zoom.
pub const GAP: f32 = 12.0;
pub const MIN_ZOOM: f32 = 0.1;
pub const MAX_ZOOM: f32 = 16.0;
/// Under each page of the grid, its number in `ty.small`.
pub const LABEL: f32 = 18.0;

/// A non-destructive clockwise quarter-turn view rotation of every page, in y-down space.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum Rotation {
    #[default]
    Cw0 = 0,
    Cw90 = 1,
    Cw180 = 2,
    Cw270 = 3,
}

impl Rotation {
    pub const ALL: [Self; 4] = [Self::Cw0, Self::Cw90, Self::Cw180, Self::Cw270];

    pub const fn quarter_turns(self) -> u8 {
        self as u8
    }

    pub const fn from_quarter_turns(turns: u8) -> Self {
        match turns & 3 {
            0 => Self::Cw0,
            1 => Self::Cw90,
            2 => Self::Cw180,
            _ => Self::Cw270,
        }
    }

    pub const fn from_degrees(degrees: i32) -> Self {
        match degrees.rem_euclid(360) {
            90 => Self::Cw90,
            180 => Self::Cw180,
            270 => Self::Cw270,
            _ => Self::Cw0,
        }
    }

    pub const fn degrees(self) -> u16 {
        self.quarter_turns() as u16 * 90
    }

    pub const fn radians(self) -> f32 {
        match self {
            Self::Cw0 => 0.0,
            Self::Cw90 => FRAC_PI_2,
            Self::Cw180 => PI,
            Self::Cw270 => 3.0 * FRAC_PI_2,
        }
    }

    pub const fn is_zero(self) -> bool {
        matches!(self, Self::Cw0)
    }

    pub const fn swaps_axes(self) -> bool {
        matches!(self, Self::Cw90 | Self::Cw270)
    }

    pub const fn rotate_cw(self) -> Self {
        Self::from_quarter_turns(self.quarter_turns() + 1)
    }

    pub const fn rotate_ccw(self) -> Self {
        Self::from_quarter_turns(self.quarter_turns().wrapping_add(3))
    }

    pub const fn turn(self, delta_degrees: i32) -> Self {
        Self::from_degrees(self.degrees() as i32 + delta_degrees)
    }

    pub const fn size(self, s: Size) -> Size {
        if self.swaps_axes() { Size::new(s.h, s.w) } else { s }
    }

    /// Maps a core page-space point to display-page-local points.
    pub fn to_display(self, p: Point, page: Size) -> Point {
        match self {
            Self::Cw0 => p,
            Self::Cw90 => Point::new(page.h - p.y, p.x),
            Self::Cw180 => Point::new(page.w - p.x, page.h - p.y),
            Self::Cw270 => Point::new(p.y, page.w - p.x),
        }
    }

    /// Maps a display-page-local point back to core page-space points.
    pub fn to_page(self, d: Point, page: Size) -> Point {
        match self {
            Self::Cw0 => d,
            Self::Cw90 => Point::new(d.y, page.h - d.x),
            Self::Cw180 => Point::new(page.w - d.x, page.h - d.y),
            Self::Cw270 => Point::new(page.w - d.y, d.x),
        }
    }

    /// Maps a display-space offset back to a core page-space offset.
    pub fn delta_to_page(self, dx: f32, dy: f32) -> [f32; 2] {
        match self {
            Self::Cw0 => [dx, dy],
            Self::Cw90 => [dy, -dx],
            Self::Cw180 => [-dx, -dy],
            Self::Cw270 => [-dy, dx],
        }
    }

    pub fn rect_to_display(self, r: Rect, page: Size) -> Rect {
        let corners = [
            self.to_display(Point::new(r.x0, r.y0), page),
            self.to_display(Point::new(r.x1, r.y1), page),
        ];
        let (a, b) = (corners[0], corners[1]);
        Rect::new(a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y))
    }

    pub fn rect_to_page(self, r: Rect, page: Size) -> Rect {
        let corners = [
            self.to_page(Point::new(r.x0, r.y0), page),
            self.to_page(Point::new(r.x1, r.y1), page),
        ];
        let (a, b) = (corners[0], corners[1]);
        Rect::new(a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y))
    }

    /// Translation that places an element of unrotated size `(raw_w, raw_h)`, turned by
    /// [`Self::radians`] about `origin(0, 0)`, inside a parent of size `self.size(raw)`.
    pub const fn turned_offset(self, raw_w: f32, raw_h: f32) -> (f32, f32) {
        match self {
            Self::Cw0 => (0.0, 0.0),
            Self::Cw90 => (raw_h, 0.0),
            Self::Cw180 => (raw_w, raw_h),
            Self::Cw270 => (0.0, raw_w),
        }
    }

    /// An element of unrotated size `(raw_w, raw_h)` turned clockwise by this rotation.
    pub fn turned_el(self, key: impl Into<String>, raw_w: f32, raw_h: f32) -> rune::El {
        let key = key.into();
        if self.is_zero() {
            return rune::el().key(key).absolute(0.0, 0.0).size(raw_w, raw_h);
        }
        let (ox, oy) = self.turned_offset(raw_w, raw_h);
        rune::el()
            .key(key)
            .absolute(ox, oy)
            .size(raw_w, raw_h)
            .origin(0.0, 0.0)
            .rotate(self.radians())
            .motion(rune::Spring::NONE)
            .instant_changes()
    }
}

/// How the pages are set out: pages per row (1, a column; 2, a spread; 4 to 16, a grid), page 1
/// in the first row's second cell, as a book's cover (`cover`), and rows read right to left
/// (`r2l`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Arrange {
    pub per_row: u8,
    pub cover: bool,
    pub r2l: bool,
}

impl Default for Arrange {
    fn default() -> Self {
        Self { per_row: 1, cover: false, r2l: false }
    }
}

impl Arrange {
    /// The steps, like the zoom levels of Photos' grid.
    pub const COUNTS: [u8; 5] = [1, 2, 4, 8, 16];

    pub fn grid(self) -> bool {
        self.per_row >= 4
    }
}

/// How many pages the first row holds before rows of `per_row`: one short of it for a cover,
/// so with an even count per row each pair of cells holds a spread (2-3, 4-5, ...).
fn first_row(a: Arrange, len: usize) -> usize {
    let n = a.per_row.max(1) as usize;
    if a.cover && n.is_multiple_of(2) { (n - 1).min(len) } else { 0 }
}

/// What a fit fills the view with for page `page` arranged as `a`: the page, or the largest of
/// its row's pages on each axis, after `rotation`.
pub fn row_size_rotated(sizes: &[Size], a: Arrange, page: usize, rotation: Rotation) -> Size {
    let (n, first) = (a.per_row.max(1) as usize, first_row(a, sizes.len()));
    let page = page.min(sizes.len().saturating_sub(1));
    let start = if page < first { 0 } else { first + (page - first) / n * n };
    let end = if page < first { first } else { (start + n).min(sizes.len()) };
    sizes.get(start..end).unwrap_or_default().iter().fold(Size::default(), |a, s| {
        let s = rotation.size(*s);
        Size::new(a.w.max(s.w), a.h.max(s.h))
    })
}

/// What a fit fills the view with for page `page` arranged as `a`.
pub fn row_size(sizes: &[Size], a: Arrange, page: usize) -> Size {
    row_size_rotated(sizes, a, page, Rotation::Cw0)
}

/// The zoom at which `n` columns of pages `max_w` wide fill `width` (the grid's).
pub fn grid_zoom(max_w: f32, width: f32, n: usize) -> f32 {
    let n = n.max(1);
    ((width - (n + 1) as f32 * GAP) / (n as f32 * max_w.max(1.0))).max(0.005)
}

#[derive(Clone, Default)]
pub struct Layout {
    pub zoom: f32,
    pub arrange: Arrange,
    /// The display scale it was laid out for.
    pub scale: f32,
    /// Core page-space sizes, unrotated. The view rotation is applied on display.
    pub sizes: Arc<Vec<Size>>,
    pub rotation: Rotation,
    pub tops: Vec<f32>,
    pub lefts: Vec<f32>,
    /// Each page's row, top to bottom (its label included): equal along a row, and never
    /// decreasing, so the pages in a band are found by binary search whatever the arrangement.
    pub row_tops: Vec<f32>,
    pub row_bottoms: Vec<f32>,
    /// The scrollable content's size in view points.
    pub width: f32,
    pub height: f32,
}

impl Layout {
    /// One column (`arranged` with the default).
    pub fn new(sizes: Arc<Vec<Size>>, zoom: f32, viewport: [f32; 2], scale: f32) -> Self {
        Self::arranged(sizes, zoom, viewport, scale, Arrange::default())
    }

    /// Pages in rows of `a.per_row`, centred in `viewport`, each edge on a device pixel at
    /// `scale`. An axis scrolls only where the pages overflow the view: the margins around them
    /// give way first (`GAP` once they overflow by twice that), and on an axis they fit they sit
    /// in the middle, as PDFKit's. A spread's pages meet at the spine, `GAP` apart; a grid's are
    /// centred in equal cells that fill the width (its `zoom` is the grid's own), each with its
    /// number under it.
    pub fn arranged(sizes: Arc<Vec<Size>>, zoom: f32, viewport: [f32; 2], scale: f32, a: Arrange) -> Self {
        Self::arranged_rotated(sizes, zoom, viewport, scale, a, Rotation::Cw0)
    }

    /// Like `arranged`, with every page displayed at `rotation`. The stored `sizes` stay in
    /// core page space; rows, cells and page rectangles use the rotated display sizes.
    pub fn arranged_rotated(sizes: Arc<Vec<Size>>, zoom: f32, viewport: [f32; 2], scale: f32, a: Arrange, rotation: Rotation) -> Self {
        let scale = if scale.is_finite() && scale > 0.0 { scale } else { 1.0 };
        let snap = |v: f32| (v * scale).round() / scale;
        let n = a.per_row.max(1) as usize;
        let max_w = sizes.iter().map(|s| rotation.size(*s).w).fold(0.0, f32::max);
        let zoom = if a.grid() { grid_zoom(max_w, viewport[0], n) } else { zoom };
        // Tiles render at a scale quantised to 1/256 (`TileKey::quantize`); a zoom on the same
        // grid draws them one device pixel per pixel, so nothing is resampled.
        let zoom = reader_core::TileKey::quantize(zoom * scale) as f32 / 256.0 / scale;
        let label = if a.grid() { LABEL } else { 0.0 };
        // A cover leaves the first cell empty (`first_row`), in a grid as in a spread.
        let cover = a.cover && n.is_multiple_of(2);
        // The rows as page ranges: one short first for a cover, then `n` at a time.
        let first = first_row(a, sizes.len());
        let rows = (first > 0).then_some(0..first).into_iter().chain((first..sizes.len()).step_by(n).map(|s| s..(s + n).min(sizes.len())));
        let row_h = |r: &Range<usize>| sizes[r.clone()].iter().map(|s| rotation.size(*s).h).fold(0.0, f32::max) * zoom + label;
        let (cell, count) = (max_w * zoom, rows.clone().count());
        let row_w = n as f32 * cell + (n - 1) as f32 * GAP;
        let pages_h = rows.clone().map(|r| row_h(&r)).sum::<f32>() + GAP * count.saturating_sub(1) as f32;
        let margin = |pages: f32, view: f32| ((pages - view) * 0.5).clamp(0.0, GAP);
        let width = viewport[0].max(row_w + 2.0 * margin(row_w, viewport[0]));
        let height = viewport[1].max(pages_h + 2.0 * margin(pages_h, viewport[1]));
        let x0 = (width - row_w) * 0.5;
        let len = sizes.len();
        let (mut tops, mut lefts) = (Vec::with_capacity(len), Vec::with_capacity(len));
        let (mut row_tops, mut row_bottoms) = (Vec::with_capacity(len), Vec::with_capacity(len));
        let mut y = (height - pages_h) * 0.5;
        for r in rows {
            let (top, h) = (snap(y), row_h(&r));
            // The cover sits in the second cell, beside the spine.
            let skip = if cover && r.start == 0 { 1 } else { 0 };
            for (k, i) in r.clone().enumerate() {
                let ds = rotation.size(sizes[i]);
                let (pw, ph) = (ds.w * zoom, ds.h * zoom);
                let slot = k + skip;
                let col = if a.r2l { n - 1 - slot } else { slot };
                let cx = x0 + col as f32 * (cell + GAP);
                let left = match n {
                    1 => (width - pw) * 0.5,
                    // A spread's pages meet at the spine.
                    2 if col == 0 => cx + cell - pw,
                    2 => cx,
                    _ => cx + (cell - pw) * 0.5,
                };
                let t = snap(top + (h - label - ph) * 0.5);
                tops.push(t);
                lefts.push(snap(left));
                row_tops.push(top);
                row_bottoms.push(top + h);
            }
            y = top + h + GAP;
        }
        Self { zoom, arrange: a, scale, sizes, rotation, tops, lefts, row_tops, row_bottoms, width, height }
    }

    pub fn len(&self) -> usize {
        self.tops.len()
    }

    pub fn is_empty(&self) -> bool {
        self.tops.is_empty()
    }

    /// The displayed page size in page points, after `self.rotation`.
    pub fn display_size(&self, i: usize) -> Size {
        self.sizes.get(i).map(|s| self.rotation.size(*s)).unwrap_or_default()
    }

    pub fn page_rect(&self, i: usize) -> Rect {
        let (Some(&left), Some(&top)) = (self.lefts.get(i), self.tops.get(i)) else {
            return Rect::from_xywh(0.0, 0.0, 0.0, 0.0);
        };
        let s = self.display_size(i);
        Rect::from_xywh(left, top, s.w * self.zoom, s.h * self.zoom)
    }

    /// Pages whose rows intersect the band `y0..y1`.
    pub fn range(&self, y0: f32, y1: f32) -> Range<usize> {
        let first = self.row_bottoms.partition_point(|b| *b <= y0);
        let last = self.row_tops.partition_point(|t| *t < y1);
        first..last.max(first)
    }

    /// A page in the row at height `y` (its last), the nearer row in a gap.
    pub fn page_at(&self, y: f32) -> usize {
        if self.tops.is_empty() || self.row_tops.is_empty() || self.row_bottoms.is_empty() {
            return 0;
        }
        let i = self.row_tops.partition_point(|t| *t <= y).saturating_sub(1);
        if i + 1 < self.row_tops.len() && i < self.row_bottoms.len() && y > (self.row_bottoms[i] + self.row_tops[i + 1]) * 0.5 { i + 1 } else { i }
    }

    /// The pages of `i`'s row.
    pub fn row_of(&self, i: usize) -> Range<usize> {
        let Some(&t) = self.row_tops.get(i) else { return 0..0 };
        self.row_tops.partition_point(|r| *r < t)..self.row_tops.partition_point(|r| *r <= t)
    }

    /// The page at content point `w`: in its row, the one nearest across.
    pub fn page_at_point(&self, w: Point) -> usize {
        let i = self.page_at(w.y);
        if self.arrange.per_row <= 1 || self.tops.is_empty() {
            return i;
        }
        let off = |j: &usize| {
            let Some(&x0) = self.lefts.get(*j) else {
                return f32::INFINITY;
            };
            let x1 = x0 + self.display_size(*j).w * self.zoom;
            (x0 - w.x).max(w.x - x1).max(0.0)
        };
        self.row_of(i).min_by(|a, b| off(a).total_cmp(&off(b))).unwrap_or(i)
    }

    /// Maps content point `w` to core page-space point on `page`.
    pub fn to_page_on(&self, page: usize, w: Point) -> Point {
        if self.is_empty() || !self.zoom.is_finite() || self.zoom <= 0.0 {
            return Point::new(0.0, 0.0);
        }
        let (Some(&left), Some(&top), Some(&raw)) = (self.lefts.get(page), self.tops.get(page), self.sizes.get(page)) else {
            return Point::new(0.0, 0.0);
        };
        let display = Point::new((w.x - left) / self.zoom, (w.y - top) / self.zoom);
        self.rotation.to_page(display, raw)
    }

    /// A content point as a page and a core page-space point.
    pub fn to_page(&self, w: Point) -> (usize, Point) {
        if self.is_empty() {
            return (0, Point::new(0.0, 0.0));
        }
        let i = self.page_at_point(w);
        if !self.zoom.is_finite() || self.zoom <= 0.0 {
            return (i, Point::new(0.0, 0.0));
        }
        (i, self.to_page_on(i, w))
    }

    /// Maps core page-space point `p` on `page` to content/view coordinates.
    pub fn to_view(&self, page: usize, p: Point) -> Point {
        let (Some(&left), Some(&top), Some(&raw)) = (self.lefts.get(page), self.tops.get(page), self.sizes.get(page)) else {
            return Point::new(0.0, 0.0);
        };
        let d = self.rotation.to_display(p, raw);
        Point::new(left + d.x * self.zoom, top + d.y * self.zoom)
    }

    /// Maps core page-space rect `r` to display-page-local coordinates scaled by `self.zoom`.
    pub fn rect_to_local(&self, page: usize, r: Rect) -> Rect {
        let (Some(&raw), Some(&_left), Some(&_top)) = (self.sizes.get(page), self.lefts.get(page), self.tops.get(page)) else {
            return Rect::from_xywh(0.0, 0.0, 0.0, 0.0);
        };
        let d = self.rotation.rect_to_display(r, raw);
        let z = self.zoom;
        Rect::new(d.x0 * z, d.y0 * z, d.x1 * z, d.y1 * z)
    }

    /// Maps core page-space rect `r` to content/layout-space coordinates.
    pub fn rect_to_view(&self, page: usize, r: Rect) -> Rect {
        let (Some(&left), Some(&top)) = (self.lefts.get(page), self.tops.get(page)) else {
            return Rect::from_xywh(0.0, 0.0, 0.0, 0.0);
        };
        let l = self.rect_to_local(page, r);
        Rect::new(left + l.x0, top + l.y0, left + l.x1, top + l.y1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn close(a: f32, b: f32) {
        assert!((a - b).abs() < 1e-3, "{a} != {b}");
    }

    fn close_pt(a: Point, b: Point) {
        close(a.x, b.x);
        close(a.y, b.y);
    }

    fn close_rect(a: Rect, b: Rect) {
        close(a.x0, b.x0);
        close(a.y0, b.y0);
        close(a.x1, b.x1);
        close(a.y1, b.y1);
    }

    /// #813: an empty layout (a Start tab, or one still loading) must answer every position query
    /// without indexing its empty page vectors.
    #[test]
    fn empty_layout_queries_do_not_panic() {
        let empty = Arc::new(Vec::new());
        let viewport = [800.0, 600.0];
        let layouts = [
            Layout::default(),
            Layout::new(empty.clone(), 1.0, viewport, 1.0),
            Layout::arranged(empty.clone(), 1.0, viewport, 0.0, Arrange::default()),
            Layout::arranged(empty, 0.0, viewport, 1.0, Arrange::default()),
        ];
        for layout in &layouts {
            let (_, pt) = layout.to_page(Point::new(100.0, 200.0));
            assert!(pt.x.is_finite() && pt.y.is_finite(), "to_page must stay finite: {pt:?}");
            let _ = layout.to_view(0, Point::new(10.0, 20.0));
            let r = layout.page_rect(0);
            assert_eq!((r.width(), r.height()), (0.0, 0.0), "page_rect must be zero-sized: {r:?}");
            assert_eq!(layout.row_of(0), 0..0);
            assert_eq!(layout.page_at(100.0), 0);
            assert_eq!(layout.page_at_point(Point::new(100.0, 200.0)), 0);
            assert_eq!(layout.range(0.0, 600.0), 0..0);
            assert_eq!(layout.display_size(0), Size::new(0.0, 0.0));
            assert_eq!(layout.to_page_on(0, Point::new(100.0, 200.0)), Point::new(0.0, 0.0));
            let z = layout.rect_to_local(0, Rect::new(1.0, 2.0, 3.0, 4.0));
            assert_eq!((z.width(), z.height()), (0.0, 0.0));
            let v = layout.rect_to_view(0, Rect::new(1.0, 2.0, 3.0, 4.0));
            assert_eq!((v.width(), v.height()), (0.0, 0.0));
        }
    }

    #[test]
    fn rotation_enum_contract() {
        assert_eq!(Rotation::default(), Rotation::Cw0);
        assert_eq!(Rotation::ALL, [Rotation::Cw0, Rotation::Cw90, Rotation::Cw180, Rotation::Cw270]);
        for (i, r) in Rotation::ALL.into_iter().enumerate() {
            assert_eq!(r.quarter_turns(), i as u8);
            assert_eq!(Rotation::from_quarter_turns(i as u8), r);
            assert_eq!(Rotation::from_quarter_turns(i as u8 + 4), r);
            assert_eq!(Rotation::from_degrees(r.degrees() as i32), r);
            assert_eq!(Rotation::from_degrees(r.degrees() as i32 - 360), r);
            assert_eq!(r.rotate_cw().quarter_turns(), (r.quarter_turns() + 1) & 3);
            assert_eq!(r.rotate_ccw().quarter_turns(), (r.quarter_turns() + 3) & 3);
            assert_eq!(r.rotate_cw().rotate_ccw(), r);
            assert_eq!(r.turn(90), r.rotate_cw());
            assert_eq!(r.turn(-90), r.rotate_ccw());
            assert_eq!(r.swaps_axes(), i % 2 == 1);
            assert_eq!(r.is_zero(), i == 0);
        }
        assert_eq!(Rotation::from_degrees(45), Rotation::Cw0);
        assert_eq!(Rotation::from_degrees(-90), Rotation::Cw270);
        assert_eq!(Rotation::from_degrees(450), Rotation::Cw90);
        assert_eq!(Rotation::Cw0.degrees(), 0);
        assert_eq!(Rotation::Cw90.degrees(), 90);
        assert_eq!(Rotation::Cw180.degrees(), 180);
        assert_eq!(Rotation::Cw270.degrees(), 270);
        assert_eq!(Rotation::Cw0.radians(), 0.0);
        assert_eq!(Rotation::Cw90.radians(), FRAC_PI_2);
        assert_eq!(Rotation::Cw180.radians(), PI);
        assert_eq!(Rotation::Cw270.radians(), 3.0 * FRAC_PI_2);
        let s = Size::new(612.0, 792.0);
        assert_eq!(Rotation::Cw0.size(s), s);
        assert_eq!(Rotation::Cw90.size(s), Size::new(792.0, 612.0));
        assert_eq!(Rotation::Cw180.size(s), s);
        assert_eq!(Rotation::Cw270.size(s), Size::new(792.0, 612.0));
    }

    #[test]
    fn point_round_trips_for_portrait_and_landscape() {
        for page in [Size::new(612.0, 792.0), Size::new(792.0, 612.0)] {
            let points = [
                Point::new(0.0, 0.0),
                Point::new(page.w, 0.0),
                Point::new(0.0, page.h),
                Point::new(page.w, page.h),
                Point::new(73.5, 211.25),
                Point::new(page.w - 31.0, page.h - 47.0),
            ];
            for rotation in Rotation::ALL {
                for p in points {
                    let d = rotation.to_display(p, page);
                    let back = rotation.to_page(d, page);
                    close_pt(back, p);
                    let d2 = rotation.to_display(rotation.to_page(d, page), page);
                    close_pt(d2, d);
                    let base = Point::new(23.0, 41.0);
                    let (dx, dy) = (17.0, -9.0);
                    let a = rotation.to_page(base, page);
                    let b = rotation.to_page(Point::new(base.x + dx, base.y + dy), page);
                    let expected = rotation.delta_to_page(dx, dy);
                    close(b.x - a.x, expected[0]);
                    close(b.y - a.y, expected[1]);
                }
            }
        }
    }

    #[test]
    fn layout_round_trips_and_rect_maps_at_every_rotation() {
        for page in [Size::new(612.0, 792.0), Size::new(792.0, 612.0)] {
            for rotation in Rotation::ALL {
                let sizes = Arc::new(vec![page]);
                let zoom = 1.25;
                let layout = Layout::arranged_rotated(sizes.clone(), zoom, [1200.0, 1200.0], 1.0, Arrange::default(), rotation);
                assert_eq!(layout.sizes.as_slice(), &[page]);
                let disp = rotation.size(page);
                assert_eq!(layout.display_size(0), disp);
                let pr = layout.page_rect(0);
                close(pr.width(), disp.w * zoom);
                close(pr.height(), disp.h * zoom);
                close(pr.x0, layout.lefts[0]);
                close(pr.y0, layout.tops[0]);

                let points = [
                    Point::new(0.0, 0.0),
                    Point::new(page.w, 0.0),
                    Point::new(0.0, page.h),
                    Point::new(page.w, page.h),
                    Point::new(73.5, 211.25),
                    Point::new(page.w - 31.0, page.h - 47.0),
                ];
                for p in points {
                    let v = layout.to_view(0, p);
                    let d = rotation.to_display(p, page);
                    close(v.x, pr.x0 + d.x * zoom);
                    close(v.y, pr.y0 + d.y * zoom);
                    let (i, back) = layout.to_page(v);
                    assert_eq!(i, 0);
                    close_pt(back, p);
                    close_pt(layout.to_page_on(0, v), p);
                }

                let r = Rect::new(50.0, 80.0, 200.0, 300.0);
                let dr = rotation.rect_to_display(r, page);
                close_rect(rotation.rect_to_page(dr, page), r);
                let full = rotation.rect_to_display(Rect::new(0.0, 0.0, page.w, page.h), page);
                close_rect(full, Rect::new(0.0, 0.0, disp.w, disp.h));

                let local = layout.rect_to_local(0, r);
                close_rect(local, Rect::new(dr.x0 * zoom, dr.y0 * zoom, dr.x1 * zoom, dr.y1 * zoom));
                let view = layout.rect_to_view(0, r);
                close_rect(view, Rect::new(local.x0 + pr.x0, local.y0 + pr.y0, local.x1 + pr.x0, local.y1 + pr.y0));
                let corners = [
                    layout.to_view(0, Point::new(r.x0, r.y0)),
                    layout.to_view(0, Point::new(r.x1, r.y1)),
                    layout.to_view(0, Point::new(r.x0, r.y1)),
                    layout.to_view(0, Point::new(r.x1, r.y0)),
                ];
                let min_x = corners.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
                let max_x = corners.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
                let min_y = corners.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
                let max_y = corners.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
                close_rect(view, Rect::new(min_x, min_y, max_x, max_y));

                let raw_size = Size::new(612.0, 792.0);
                let (ox, oy) = rotation.turned_offset(raw_size.w, raw_size.h);
                let turned_disp = rotation.size(raw_size);
                let shifted = [
                    Point::new(0.0, 0.0),
                    Point::new(raw_size.w, 0.0),
                    Point::new(0.0, raw_size.h),
                    Point::new(raw_size.w, raw_size.h),
                ]
                .map(|p| {
                    let (sin, cos) = (rotation.radians().sin(), rotation.radians().cos());
                    Point::new(p.x * cos - p.y * sin + ox, p.x * sin + p.y * cos + oy)
                });
                let min_x = shifted.iter().map(|p| p.x).fold(f32::INFINITY, f32::min);
                let max_x = shifted.iter().map(|p| p.x).fold(f32::NEG_INFINITY, f32::max);
                let min_y = shifted.iter().map(|p| p.y).fold(f32::INFINITY, f32::min);
                let max_y = shifted.iter().map(|p| p.y).fold(f32::NEG_INFINITY, f32::max);
                close(min_x, 0.0);
                close(min_y, 0.0);
                close(max_x, turned_disp.w);
                close(max_y, turned_disp.h);
            }
        }
    }

    #[test]
    fn row_size_rotates_rows_and_layout_keeps_core_sizes() {
        let sizes = [Size::new(600.0, 800.0), Size::new(700.0, 750.0)];
        let a = Arrange { per_row: 2, cover: false, r2l: false };
        assert_eq!(row_size(&sizes, a, 0), Size::new(700.0, 800.0));
        assert_eq!(row_size(&sizes, a, 0), row_size_rotated(&sizes, a, 0, Rotation::Cw0));
        assert_eq!(row_size_rotated(&sizes, a, 0, Rotation::Cw90), Size::new(800.0, 700.0));
        assert_eq!(row_size_rotated(&sizes, a, 0, Rotation::Cw180), Size::new(700.0, 800.0));
        assert_eq!(row_size_rotated(&sizes, a, 0, Rotation::Cw270), Size::new(800.0, 700.0));
        assert_eq!(row_size_rotated(&sizes[..1], a, 0, Rotation::Cw90), Size::new(800.0, 600.0));
    }

    #[test]
    fn spreads_and_grids_rotate_consistently() {
        let pages = Arc::new(vec![Size::new(612.0, 792.0); 6]);
        for rotation in Rotation::ALL {
            let disp = rotation.size(pages[0]);
            for r2l in [false, true] {
                let a = Arrange { per_row: 2, cover: true, r2l };
                let layout = Layout::arranged_rotated(pages.clone(), 1.0, [1600.0, 1200.0], 1.0, a, rotation);
                assert_eq!(layout.sizes.as_slice(), pages.as_slice());
                assert_eq!(layout.row_of(0), 0..1);
                assert_eq!(layout.row_of(1), 1..3);
                assert_eq!(layout.row_of(3), 3..5);
                assert_eq!(layout.row_of(5), 5..6);
                for i in 0..pages.len() {
                    let pr = layout.page_rect(i);
                    close(pr.width(), disp.w * layout.zoom);
                    close(pr.height(), disp.h * layout.zoom);
                    assert!(pr.x0 >= -0.01 && pr.x1 <= layout.width + 0.01, "{rotation:?} page {i}: {pr:?} in {}", layout.width);
                    assert!(pr.y0 >= -0.01 && pr.y1 <= layout.height + 0.01);
                    let center = Point::new(pages[i].w * 0.5, pages[i].h * 0.5);
                    let v = layout.to_view(i, center);
                    assert_eq!(layout.page_at_point(v), i, "{rotation:?} r2l={r2l} page {i}");
                    let (j, p) = layout.to_page(v);
                    assert_eq!(j, i);
                    close_pt(p, center);
                }
                for i in 0..pages.len() {
                    for j in i + 1..pages.len() {
                        assert!(!layout.page_rect(i).intersects(&layout.page_rect(j)), "{rotation:?} {i} {j}");
                    }
                }
            }
            let a = Arrange { per_row: 4, cover: false, r2l: false };
            let layout = Layout::arranged_rotated(pages.clone(), 1.0, [1600.0, 1200.0], 1.0, a, rotation);
            assert_eq!(layout.sizes.as_slice(), pages.as_slice());
            assert_eq!(layout.row_of(0), 0..4);
            assert_eq!(layout.row_of(4), 4..6);
            for i in 0..pages.len() {
                let pr = layout.page_rect(i);
                close(pr.width(), disp.w * layout.zoom);
                close(pr.height(), disp.h * layout.zoom);
                let center = Point::new(pages[i].w * 0.5, pages[i].h * 0.5);
                let v = layout.to_view(i, center);
                assert_eq!(layout.page_at_point(v), i, "{rotation:?} grid page {i}");
                let (j, p) = layout.to_page(v);
                assert_eq!(j, i);
                close_pt(p, center);
            }
            for i in 0..pages.len() {
                for j in i + 1..pages.len() {
                    assert!(!layout.page_rect(i).intersects(&layout.page_rect(j)));
                }
            }
        }
    }
}

