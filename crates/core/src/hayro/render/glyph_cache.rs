use super::Renderer;
use super::canvas::Canvas;
use ab_glyph_rasterizer::{Rasterizer, point};
use kurbo::{Affine, BezPath, PathEl, Point, Rect, Shape};
use rustc_hash::FxHashMap;
use std::cell::RefCell;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, Weak};
use vello_cpu::color::palette::css::BLACK;
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::peniko::{self, ImageAlphaType, ImageQuality, ImageSampler};
use vello_cpu::{Image, ImageSource, PixelMetadata, Pixmap, Tint, TintMode};

const SUBPIXEL_STEPS: f64 = 4.0;
const MAX_CACHED_SIZE: f64 = 128.0;

/// Glyph bitmaps by glyph, transform and subpixel offset, and the bytes they hold.
#[derive(Default)]
pub(crate) struct GlyphCache {
    map: FxHashMap<GlyphKey, Option<Arc<CachedGlyph>>>,
    bytes: usize,
}

/// Bytes of glyph bitmaps one thread's render cache keeps (`set_glyph_budget`): no bound by
/// default, the cache being dropped every few hundred renders anyway (`RENDERS_PER_CACHE`).
static GLYPH_BUDGET: AtomicUsize = AtomicUsize::new(usize::MAX);

/// Bound the glyph bitmaps each rendering thread keeps (its render cache's, and those for lists
/// replayed at other scales, each) to `bytes`: past it they're dropped and drawn again.
pub fn set_glyph_budget(bytes: usize) {
    GLYPH_BUDGET.store(bytes, Ordering::Relaxed);
}

/// The render caches' glyph budget.
pub fn glyph_budget() -> usize {
    GLYPH_BUDGET.load(Ordering::Relaxed)
}

impl GlyphCache {
    /// Bytes of glyph bitmaps currently cached.
    pub(crate) fn bytes(&self) -> usize {
        self.bytes
    }
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(crate) struct GlyphKey {
    glyph: u128,
    hinted: bool,
    linear: [u64; 4],
    subpixel: u8,
}

pub(crate) struct CachedGlyph {
    pixmap: Arc<Pixmap>,
    x: i32,
    y: i32,
}

impl CachedGlyph {
    /// The bitmap as a paint.
    pub(crate) fn image(&self) -> Image {
        Image {
            image: ImageSource::Pixmap(self.pixmap.clone()),
            sampler: ImageSampler {
                x_extend: peniko::Extend::Pad,
                y_extend: peniko::Extend::Pad,
                quality: ImageQuality::Low,
                alpha: 1.0,
            },
        }
    }

    pub(crate) fn pixmap(&self) -> &Arc<Pixmap> {
        &self.pixmap
    }

    pub(crate) fn bytes(&self) -> usize {
        usize::from(self.pixmap.width()) * usize::from(self.pixmap.height()) * 4
    }

    /// Where the bitmap goes for a glyph placed at `(x, y)`.
    pub(crate) fn rect(&self, x: i32, y: i32) -> Rect {
        // Added as f64: a glyph far off the page (its position saturated to i32) overflowed i32.
        let (x0, y0) = (f64::from(x) + f64::from(self.x), f64::from(y) + f64::from(self.y));
        Rect::new(x0, y0, x0 + f64::from(self.pixmap.width()), y0 + f64::from(self.pixmap.height()))
    }
}

impl Renderer<'_> {
    pub(crate) fn fill_cached_glyph(
        &mut self,
        glyph: u128,
        hinted: bool,
        outline: &BezPath,
        transform: Affine,
        color: AlphaColor<Srgb>,
    ) -> bool {
        let placed = place(&mut self.global.glyph_cache.borrow_mut(), glyph, hinted, outline, transform, glyph_budget());
        match placed {
            None => false,
            Some(None) => true,
            Some(Some((cached, x, y))) => {
                draw_placed(self.ctx, &cached, x, y, color, Affine::IDENTITY);
                true
            }
        }
    }
}

/// A glyph's cached bitmap for `transform` (made on first use) and the pixel it's placed at:
/// `None` when it's too big to cache (it's filled as a path), `Some(None)` when it covers nothing.
/// The cache is emptied before adding a bitmap past `limit` bytes; one larger than `limit` isn't kept.
pub(crate) fn place(
    cache: &mut GlyphCache,
    glyph: u128,
    hinted: bool,
    outline: &BezPath,
    transform: Affine,
    limit: usize,
) -> Option<Option<(Arc<CachedGlyph>, i32, i32)>> {
    let [a, b, c, d, e, f] = transform.as_coeffs();
    // Unhinted display-size glyphs are not grid-fitted; fill their exact vector
    // outline rather than quantizing their position to a subpixel bin. Keep small
    // unhinted glyphs (including rotated ones) cached so dense rotated text runs
    // reuse bitmaps and blank-phase stamps instead of re-flattening every glyph.
    if !hinted && a.hypot(b).max(c.hypot(d)) * 1000.0 > super::glyph::MAX_HINTING_PPEM {
        return None;
    }
    let steps_x = (e * SUBPIXEL_STEPS).round() as i64;
    let x = steps_x.div_euclid(SUBPIXEL_STEPS as i64) as i32;
    let sx = steps_x.rem_euclid(SUBPIXEL_STEPS as i64) as u8;
    // Hinted glyphs align horizontal stems to integer pixel rows; unhinted small
    // upright glyphs keep fractional vertical phase to avoid up to 0.5 px jitter.
    let (y, sy) = if hinted {
        (f.round() as i32, 0)
    } else {
        let steps_y = (f * SUBPIXEL_STEPS).round() as i64;
        (
            steps_y.div_euclid(SUBPIXEL_STEPS as i64) as i32,
            steps_y.rem_euclid(SUBPIXEL_STEPS as i64) as u8,
        )
    };
    let subpixel = (sx << 4) | sy;
    let key = GlyphKey {
        glyph,
        hinted,
        linear: [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()],
        subpixel,
    };

    let cached = match cache.map.get(&key) {
        Some(cached) => cached.clone(),
        None => {
            let offset_x = f64::from(sx) / SUBPIXEL_STEPS;
            let offset_y = f64::from(sy) / SUBPIXEL_STEPS;
            let rasterized = rasterize(outline, Affine::new([a, b, c, d, offset_x, offset_y]))?.map(Arc::new);
            let cost = rasterized.as_ref().map_or(0, |g| g.bytes()) + 64;
            if cost > limit {
                if cache.bytes > limit {
                    *cache = GlyphCache::default();
                }
                rasterized
            } else {
                if cache.bytes.saturating_add(cost) > limit {
                    *cache = GlyphCache::default();
                }
                cache.bytes += cost;
                cache.map.insert(key, rasterized.clone());
                rasterized
            }
        }
    };
    Some(cached.map(|g| (g, x, y)))
}

/// Look up an already-rasterized glyph bitmap without touching its outline.
/// Returns `Some(Some((glyph, x, y)))` on a hit, `Some(None)` for a cached
/// empty glyph, and `None` on a cache miss (or when ineligible for caching).
#[inline]
pub(crate) fn lookup(
    cache: &GlyphCache,
    glyph: u128,
    hinted: bool,
    transform: Affine,
) -> Option<Option<(Arc<CachedGlyph>, i32, i32)>> {
    let [a, b, c, d, e, f] = transform.as_coeffs();
    if !hinted && a.hypot(b).max(c.hypot(d)) * 1000.0 > super::glyph::MAX_HINTING_PPEM {
        return None;
    }
    let steps_x = (e * SUBPIXEL_STEPS).round() as i64;
    let x = steps_x.div_euclid(SUBPIXEL_STEPS as i64) as i32;
    let sx = steps_x.rem_euclid(SUBPIXEL_STEPS as i64) as u8;
    let (y, sy) = if hinted {
        (f.round() as i32, 0)
    } else {
        let steps_y = (f * SUBPIXEL_STEPS).round() as i64;
        (
            steps_y.div_euclid(SUBPIXEL_STEPS as i64) as i32,
            steps_y.rem_euclid(SUBPIXEL_STEPS as i64) as u8,
        )
    };
    let key = GlyphKey {
        glyph,
        hinted,
        linear: [a.to_bits(), b.to_bits(), c.to_bits(), d.to_bits()],
        subpixel: (sx << 4) | sy,
    };
    cache.map.get(&key).map(|entry| entry.clone().map(|g| (g, x, y)))
}

/// A placed glyph's bitmap drawn in `color`, assuming `paint_transform` is
/// already `Affine::IDENTITY` (as in `fill_outline_run`).
#[inline]
pub(crate) fn draw_placed_identity_paint(ctx: &mut dyn Canvas, cached: &CachedGlyph, x: i32, y: i32, color: AlphaColor<Srgb>) {
    let r = cached.rect(x, y);
    ctx.set_transform(Affine::translate((r.x0, r.y0)));
    ctx.set_paint(cached.image());
    let tint = color != BLACK;
    if tint {
        ctx.set_tint(Some(Tint {
            color,
            mode: TintMode::AlphaMask,
        }));
    }
    ctx.fill_rect(&Rect::new(0.0, 0.0, f64::from(cached.pixmap.width()), f64::from(cached.pixmap.height())));
    if tint {
        ctx.set_tint(None);
    }
}

/// A placed glyph's bitmap drawn in `color`, after `base` (a tile's offset).
pub(crate) fn draw_placed(ctx: &mut dyn Canvas, cached: &CachedGlyph, x: i32, y: i32, color: AlphaColor<Srgb>, base: Affine) {
    let r = cached.rect(x, y);
    ctx.set_transform(base * Affine::translate((r.x0, r.y0)));
    ctx.set_paint_transform(Affine::IDENTITY);
    ctx.set_paint(cached.image());
    let tint = color != BLACK;
    if tint {
        ctx.set_tint(Some(Tint {
            color,
            mode: TintMode::AlphaMask,
        }));
    }
    ctx.fill_rect(&Rect::new(0.0, 0.0, f64::from(cached.pixmap.width()), f64::from(cached.pixmap.height())));
    if tint {
        ctx.set_tint(None);
    }
}

/// A glyph's outline filled in `color` under `transform`.
pub(crate) fn fill_glyph_path(ctx: &mut dyn Canvas, outline: &BezPath, transform: Affine, color: AlphaColor<Srgb>) {
    ctx.set_paint(color);
    ctx.set_transform(transform);
    ctx.fill_path(outline);
}

/// Bytes of bitmaps a thread keeps for glyphs of lists replayed at other scales than they were
/// recorded at: every zoom step makes new sizes, so they're dropped past this, not kept for good.
pub(super) const REPLAYED_BYTES: usize = 16 << 20;

#[derive(Default)]
struct Replayed {
    /// Document whose rescaled glyphs are stored; cleared when another document
    /// replays on this thread so non-cryptographic font content hashes can never
    /// collide across documents.
    doc: u64,
    glyphs: GlyphCache,
}

thread_local! {
    static REPLAYED: Arc<Mutex<Replayed>> = {
        let r = Arc::default();
        let mut all = replayed().lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|t| t.strong_count() > 0);
        all.push(Arc::downgrade(&r));
        r
    };
}

/// Every thread's replayed glyphs, for `trim_all_replayed`.
fn replayed() -> &'static Mutex<Vec<Weak<Mutex<Replayed>>>> {
    static ALL: Mutex<Vec<Weak<Mutex<Replayed>>>> = Mutex::new(Vec::new());
    &ALL
}

/// A list's glyph drawn at another scale than it was recorded at: from its unhinted `outline`
/// under `transform`, after `base` (a tile's offset).
pub(crate) fn draw_rescaled(ctx: &mut dyn Canvas, doc: u64, glyph: u128, outline: &BezPath, transform: Affine, color: AlphaColor<Srgb>, base: Affine) {
    REPLAYED.with(|r| {
        let mut r = r.lock().unwrap_or_else(|e| e.into_inner());
        if r.doc != doc {
            r.doc = doc;
            r.glyphs = GlyphCache::default();
        }
        let placed = place(&mut r.glyphs, glyph, false, outline, transform, REPLAYED_BYTES.min(glyph_budget()));
        match placed {
            Some(Some((g, x, y))) => draw_placed(ctx, &g, x, y, color, base),
            Some(None) => {}
            None => fill_glyph_path(ctx, outline, base * transform, color),
        }
    });
}

/// Drop the glyphs placed for lists replayed at other scales (an idle thread's).
pub(crate) fn trim_replayed() {
    let _ = REPLAYED.try_with(|r| {
        if let Ok(mut r) = r.try_lock() {
            *r = Replayed::default();
        }
    });
}

/// Drop every thread's replayed glyphs (memory pressure); a thread drawing them now keeps its own.
pub(crate) fn trim_all_replayed() {
    let all: Vec<_> = replayed().lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    for r in all {
        if let Ok(mut r) = r.try_lock() {
            *r = Replayed::default();
        }
    }
}

fn rasterize(outline: &BezPath, transform: Affine) -> Option<Option<CachedGlyph>> {
    let path = transform * outline.clone();
    let bbox = path.bounding_box();

    if bbox.width() > MAX_CACHED_SIZE || bbox.height() > MAX_CACHED_SIZE {
        return None;
    }

    if bbox.is_zero_area() {
        return Some(None);
    }

    let x0 = bbox.x0.floor();
    let y0 = bbox.y0.floor();
    let width = (bbox.x1.ceil() - x0) as u16;
    let height = (bbox.y1.ceil() - y0) as u16;

    let mut rasterizer = Rasterizer::new(usize::from(width), usize::from(height));
    let to_point = |p: Point| point((p.x - x0) as f32, (p.y - y0) as f32);
    let mut start = Point::ZERO;
    let mut last = Point::ZERO;

    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                if last != start {
                    rasterizer.draw_line(to_point(last), to_point(start));
                }
                start = p;
                last = p;
            }
            PathEl::LineTo(p) => {
                rasterizer.draw_line(to_point(last), to_point(p));
                last = p;
            }
            PathEl::QuadTo(p1, p2) => {
                rasterizer.draw_quad(to_point(last), to_point(p1), to_point(p2));
                last = p2;
            }
            PathEl::CurveTo(p1, p2, p3) => {
                rasterizer.draw_cubic(to_point(last), to_point(p1), to_point(p2), to_point(p3));
                last = p3;
            }
            PathEl::ClosePath => {
                if last != start {
                    rasterizer.draw_line(to_point(last), to_point(start));
                }
                last = start;
            }
        }
    }

    if last != start {
        rasterizer.draw_line(to_point(last), to_point(start));
    }

    // TODO: Store a single coverage channel once vello supports one-channel images.
    let mut data = vec![0; usize::from(width) * usize::from(height) * 4];
    rasterizer.for_each_pixel(|idx, coverage| {
        data[idx * 4 + 3] = (coverage.min(1.0) * 255.0).round() as u8;
    });

    let pixmap = Pixmap::from_parts(
        data,
        width,
        height,
        PixelMetadata {
            may_have_transparency: true,
            alpha_type: ImageAlphaType::AlphaPremultiplied,
        },
    );

    Some(Some(CachedGlyph {
        pixmap: Arc::new(pixmap),
        x: x0 as i32,
        y: y0 as i32,
    }))
}
