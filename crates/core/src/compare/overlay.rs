//! Overlaying two page renders (old and new) to show what changed in place.
//!
//! The blend keeps shared ink neutral: where both renders have ink the result is the palette's
//! ink colour, never a mix that drifts toward another hue.

use crate::geom::Transform;
use crate::render::Bitmap;

/// Which side(s) to draw in an overlay.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub enum OverlayMode {
    #[default]
    Both,
    Old,
    New,
}

/// How to combine the old (A) and new (B) renders.
#[derive(Clone, Copy, Debug, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
pub struct OverlayOptions {
    pub mode: OverlayMode,
    pub opacity_a: f32,
    pub opacity_b: f32,
    pub offset_x_pt: f32,
    pub offset_y_pt: f32,
    pub dark: bool,
}

impl Default for OverlayOptions {
    fn default() -> Self {
        Self {
            mode: OverlayMode::Both,
            opacity_a: 1.0,
            opacity_b: 1.0,
            offset_x_pt: 0.0,
            offset_y_pt: 0.0,
            dark: false,
        }
    }
}

struct Palette {
    paper: [f32; 3],
    ink: [f32; 3],
    red: [f32; 3],
    blue: [f32; 3],
}

const LIGHT: Palette = Palette {
    paper: [255.0, 255.0, 255.0],
    ink: [27.0, 29.0, 32.0],
    red: [217.0, 56.0, 58.0],
    blue: [29.0, 111.0, 214.0],
};

const DARK: Palette = Palette {
    paper: [24.0, 24.0, 26.0],
    ink: [228.0, 228.0, 231.0],
    red: [229.0, 72.0, 77.0],
    blue: [59.0, 158.0, 255.0],
};

/// Whiteness of a pixel over white paper: 1.0 is paper, 0.0 is full ink.
#[inline]
fn whiteness_at(b: &Bitmap, x: i64, y: i64) -> f32 {
    if x < 0 || y < 0 || x >= i64::from(b.width) || y >= i64::from(b.height) {
        return 1.0;
    }
    let i = ((y * i64::from(b.width) + x) * 4) as usize;
    let px = &b.data[i..i + 4];
    let lum = (3.0 * f32::from(px[0]) + 6.0 * f32::from(px[1]) + f32::from(px[2])) / 2550.0;
    let alpha = f32::from(px[3]) / 255.0;
    1.0 - (1.0 - lum) * alpha
}

/// Maximum side of one overlay render, matching [`crate::render::RenderRequest::fits`].
fn clamp_fit(mut w: u32, mut h: u32) -> (u32, u32) {
    w = w.max(1);
    h = h.max(1);
    while !crate::render::RenderRequest::fits(w, h) {
        if w >= h {
            w = (w / 2).max(1);
        } else {
            h = (h / 2).max(1);
        }
    }
    (w, h)
}

/// The pixel offset for one axis, ignoring a non-finite offset or scale.
fn offset_px(pt: f32, scale: f32) -> i64 {
    if !pt.is_finite() || !scale.is_finite() {
        return 0;
    }
    let v = (f64::from(pt) * f64::from(scale)).round().clamp(i64::MIN as f64, i64::MAX as f64);
    v as i64
}

/// Blends the old render A and the new render B into one bitmap. Rendering parameters are
/// ignored; the result is an opaque image with the palette's paper as its background.
pub fn composite_overlay(a: Option<&Bitmap>, b: Option<&Bitmap>, scale: f32, opts: &OverlayOptions) -> Bitmap {
    let w = a.map_or(0, |b| b.width).max(b.map_or(0, |b| b.width)).max(1);
    let h = a.map_or(0, |b| b.height).max(b.map_or(0, |b| b.height)).max(1);
    let (w, h) = clamp_fit(w, h);
    let len = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
    match len {
        Some(len) => composite_impl(a, b, scale, opts, w, h, len),
        None => composite_impl(None, None, scale, opts, 1, 1, 4),
    }
}

/// Like [`composite_overlay`], but an overlay whose dimensions cannot be rendered is an error
/// instead of being clamped.
pub fn try_composite_overlay(a: Option<&Bitmap>, b: Option<&Bitmap>, scale: f32, opts: &OverlayOptions) -> crate::Result<Bitmap> {
    let w = a.map_or(0, |b| b.width).max(b.map_or(0, |b| b.width)).max(1);
    let h = a.map_or(0, |b| b.height).max(b.map_or(0, |b| b.height)).max(1);
    let fits = crate::render::RenderRequest::fits(w, h);
    let len = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4));
    let Some(len) = len else {
        return Err(crate::Error::new(crate::ErrorKind::InvalidArgument, "overlay image exceeds maximum render dimensions"));
    };
    if !fits {
        return Err(crate::Error::new(crate::ErrorKind::InvalidArgument, "overlay image exceeds maximum render dimensions"));
    }
    Ok(composite_impl(a, b, scale, opts, w, h, len))
}

fn composite_impl(a: Option<&Bitmap>, b: Option<&Bitmap>, scale: f32, opts: &OverlayOptions, w: u32, h: u32, len: usize) -> Bitmap {
    let dx = offset_px(opts.offset_x_pt, scale);
    let dy = offset_px(opts.offset_y_pt, scale);
    let sanitize = |v: f32| if v.is_finite() { v.clamp(0.0, 1.0) } else { 0.0 };
    let oa = sanitize(opts.opacity_a);
    let ob = sanitize(opts.opacity_b);
    let use_a = opts.mode != OverlayMode::New;
    let use_b = opts.mode != OverlayMode::Old;
    let pal = if opts.dark { &DARK } else { &LIGHT };

    let mut data = vec![0u8; len];
    let row_len = (w as usize) * 4;
    for y in 0..h {
        let yi = i64::from(y);
        let sy = yi.checked_sub(dy);
        let row = &mut data[(y as usize) * row_len..(y as usize + 1) * row_len];
        for (x, out) in (0u32..w).zip(row.as_chunks_mut::<4>().0.iter_mut()) {
            let xi = i64::from(x);
            let sx = xi.checked_sub(dx);
            let ga = if use_a { a.map_or(1.0, |a| whiteness_at(a, xi, yi)) } else { 1.0 };
            let gb = if use_b {
                match (b, sx, sy) {
                    (Some(b), Some(sx), Some(sy)) => whiteness_at(b, sx, sy),
                    _ => 1.0,
                }
            } else {
                1.0
            };
            let ia = (1.0 - ga) * oa;
            let ib = (1.0 - gb) * ob;
            if ia == 0.0 && ib == 0.0 {
                out[0] = pal.paper[0] as u8;
                out[1] = pal.paper[1] as u8;
                out[2] = pal.paper[2] as u8;
                out[3] = 255;
                continue;
            }
            // Changed ink is boosted so faint revision text stays legible; unchanged ink keeps
            // its exact shared value.
            let shared = ia.min(ib);
            let mut only_a = ia - shared;
            let mut only_b = ib - shared;
            if only_a > 0.05 && oa > 0.0 {
                let norm = (only_a / oa).clamp(0.0, 1.0);
                only_a = norm.powf(0.55).max(0.62) * oa;
            }
            if only_b > 0.05 && ob > 0.0 {
                let norm = (only_b / ob).clamp(0.0, 1.0);
                only_b = norm.powf(0.55).max(0.62) * ob;
            }
            let shared_a = shared.min(1.0 - only_a);
            let shared_b = shared.min(1.0 - only_b);
            let ia_e = (shared_a + only_a).clamp(0.0, 1.0);
            let ib_e = (shared_b + only_b).clamp(0.0, 1.0);
            let ae = 1.0 - ia_e;
            let be = 1.0 - ib_e;
            let w_pp = ae * be;
            let w_rb = ia_e * be;
            let w_br = ae * ib_e;
            let w_ii = ia_e * ib_e;
            for (c, slot) in out.iter_mut().take(3).enumerate() {
                let v = pal.paper[c] * w_pp
                    + pal.red[c] * w_rb
                    + pal.blue[c] * w_br
                    + pal.ink[c] * w_ii;
                *slot = v.round().clamp(0.0, 255.0) as u8;
            }
            out[3] = 255;
        }
    }
    Bitmap {
        width: w,
        height: h,
        data,
        page_to_pixel: Transform::IDENTITY,
        truncated: false,
        provisional: false,
    }
}

/// The page-space translation that brings a point on the old page onto the matching point on the
/// new page, in points.
pub fn align_offset_from_points(old_pt: [f64; 2], new_pt: [f64; 2]) -> (f32, f32) {
    ((old_pt[0] - new_pt[0]) as f32, (old_pt[1] - new_pt[1]) as f32)
}
