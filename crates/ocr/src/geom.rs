use serde::{Deserialize, Serialize};

use crate::types::Point;
#[cfg(feature = "paddle")]
use crate::types::Quad;

/// A 2D affine transform in PDF matrix order `[a b c d e f]`:
/// `x' = a*x + c*y + e`, `y' = b*x + d*y + f`.
///
/// Used to map image pixels (origin top-left, y down) to page space.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(from = "[f32; 6]", into = "[f32; 6]")]
pub struct Affine {
    pub a: f32,
    pub b: f32,
    pub c: f32,
    pub d: f32,
    pub e: f32,
    pub f: f32,
}

impl From<[f32; 6]> for Affine {
    fn from(m: [f32; 6]) -> Self {
        Affine { a: m[0], b: m[1], c: m[2], d: m[3], e: m[4], f: m[5] }
    }
}

impl From<Affine> for [f32; 6] {
    fn from(m: Affine) -> Self {
        [m.a, m.b, m.c, m.d, m.e, m.f]
    }
}

impl Affine {
    pub const IDENTITY: Affine = Affine { a: 1.0, b: 0.0, c: 0.0, d: 1.0, e: 0.0, f: 0.0 };

    pub fn scale(sx: f32, sy: f32) -> Affine {
        Affine { a: sx, d: sy, ..Self::IDENTITY }
    }

    /// Map pixels of an image rendered from a PDF page to PDF user space
    /// (origin bottom-left, y up), given the page box `[x0, y0, x1, y1]` the
    /// image shows. Page rotation is not applied: for a rotated page, compose
    /// with the page's rotation matrix.
    pub fn image_to_pdf(img_w: u32, img_h: u32, page_box: [f32; 4]) -> Affine {
        let [x0, y0, x1, y1] = page_box;
        let sx = (x1 - x0) / img_w as f32;
        let sy = (y1 - y0) / img_h as f32;
        Affine { a: sx, b: 0.0, c: 0.0, d: -sy, e: x0, f: y1 }
    }

    /// Map pixels to a top-left-origin page space in points (as most viewers
    /// use for layout), e.g. `image_to_page_top_left(w, h, 612.0, 792.0)`.
    pub fn image_to_page_top_left(img_w: u32, img_h: u32, page_w: f32, page_h: f32) -> Affine {
        Affine::scale(page_w / img_w as f32, page_h / img_h as f32)
    }

    /// `self` then `other`.
    pub fn then(&self, o: &Affine) -> Affine {
        Affine {
            a: self.a * o.a + self.b * o.c,
            b: self.a * o.b + self.b * o.d,
            c: self.c * o.a + self.d * o.c,
            d: self.c * o.b + self.d * o.d,
            e: self.e * o.a + self.f * o.c + o.e,
            f: self.e * o.b + self.f * o.d + o.f,
        }
    }

    pub fn apply(&self, p: Point) -> Point {
        Point::new(self.a * p.x + self.c * p.y + self.e, self.b * p.x + self.d * p.y + self.f)
    }
}

/// A detected text line as a ribbon of cross-sections ("ribs", top point to
/// bottom point) in writing order. Straight lines have two ribs; curled
/// lines in photos of book pages have more, and are straightened for
/// recognition so word boxes follow the curve.
#[cfg(feature = "paddle")]
#[derive(Clone, Debug)]
pub struct Strip {
    ribs: Vec<(Point, Point)>,
    cum: Vec<f32>,
    len: f32,
}

#[cfg(feature = "paddle")]
impl Strip {
    pub fn new(ribs: Vec<(Point, Point)>) -> Strip {
        let mids: Vec<Point> = ribs.iter().map(|(a, b)| a.lerp(*b, 0.5)).collect();
        let mut cum = vec![0f32];
        for w in mids.windows(2) {
            cum.push(cum.last().unwrap() + w[0].dist(w[1]));
        }
        let len = *cum.last().unwrap();
        if len > 0.0 {
            for c in &mut cum {
                *c /= len;
            }
        } else {
            let n = (cum.len() - 1).max(1) as f32;
            cum = (0..cum.len()).map(|i| i as f32 / n).collect();
        }
        Strip { ribs, cum, len }
    }

    pub fn from_quad(q: Quad) -> Strip {
        Strip::new(vec![(q.0[0], q.0[3]), (q.0[1], q.0[2])])
    }

    pub fn length(&self) -> f32 {
        self.len
    }

    pub fn thickness(&self) -> f32 {
        self.ribs.iter().map(|(a, b)| a.dist(*b)).sum::<f32>() / self.ribs.len() as f32
    }

    /// Point at fraction `s` along the line and `t` from top to bottom.
    pub fn at(&self, s: f32, t: f32) -> Point {
        let n = self.ribs.len();
        let mut i = 0;
        while i + 2 < n && s > self.cum[i + 1] {
            i += 1;
        }
        let span = (self.cum[i + 1] - self.cum[i]).max(1e-6);
        let f = (s - self.cum[i]) / span;
        let top = self.ribs[i].0.lerp(self.ribs[i + 1].0, f);
        let bot = self.ribs[i].1.lerp(self.ribs[i + 1].1, f);
        top.lerp(bot, t)
    }

    pub fn sub(&self, s0: f32, s1: f32) -> Quad {
        Quad([self.at(s0, 0.0), self.at(s1, 0.0), self.at(s1, 1.0), self.at(s0, 1.0)])
    }

    /// The chord quad from the first rib to the last.
    pub fn quad(&self) -> Quad {
        self.sub(0.0, 1.0)
    }

    /// The same line read upside down (the page turned 180 degrees).
    pub fn flipped(&self) -> Strip {
        Strip::new(self.ribs.iter().rev().map(|(a, b)| (*b, *a)).collect())
    }

    pub fn map(&self, f: impl Fn(Point) -> Point) -> Strip {
        Strip::new(self.ribs.iter().map(|(a, b)| (f(*a), f(*b))).collect())
    }

    /// Fast-path accessor for straight 2-rib strips (`(top_left, bot_left, top_right, bot_right)`).
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    #[inline]
    pub(crate) fn two_ribs(&self) -> Option<(Point, Point, Point, Point)> {
        (self.ribs.len() == 2 && self.cum[1] - self.cum[0] >= 0.999_999)
            .then(|| (self.ribs[0].0, self.ribs[0].1, self.ribs[1].0, self.ribs[1].1))
    }
}
