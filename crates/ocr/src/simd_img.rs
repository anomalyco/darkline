//! Bit-exact SIMD preprocessing and postprocessing kernels with portable scalar oracles.
//! Every kernel keeps its exact scalar oracle intact as both fallback and `checkasm` ground truth.

#[cfg(feature = "paddle")]
use std::ops::Range;

use crate::image::GrayImage;
use crate::types::Quad;
#[cfg(feature = "paddle")]
use crate::{geom::Strip, ImageRef};

/// Block size shared between `GrayImage::marks` background grid and `marks_diff_row`.
pub(crate) const MARKS_BLOCK: usize = 16;
const _: () = assert!(MARKS_BLOCK == 16);

/// Recognition line input height and supersampling factor shared by native and `rten` paths.
#[cfg(feature = "paddle")]
pub(crate) const REC_H: usize = 48;

#[cfg(feature = "paddle")]
#[inline]
pub(crate) fn rec_supersample_k(thickness: f32) -> usize {
    ((thickness / REC_H as f32).ceil() as usize).clamp(1, 4)
}

macro_rules! dispatch_avx2 {
    (if $cond:expr => $avx2:expr, $scalar:expr) => {{
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if $cond && std::arch::is_x86_feature_detected!("avx2") { return unsafe { $avx2 }; }
        $scalar
    }};
    ($avx2:expr, $scalar:expr) => {{
        #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
        if std::arch::is_x86_feature_detected!("avx2") { return unsafe { $avx2 }; }
        $scalar
    }};
}

// ---------- Bit-exact dispatchers & portable scalar oracles ----------

/// Bit-exact RGBA8 -> 8-bit luminance (straight alpha composited over white).
#[inline(never)]
pub(crate) fn rgba_to_gray_row(src: &[u8], dst: &mut [u8]) {
    let need = dst.len().checked_mul(4).expect("rgba row overflow");
    assert!(src.len() >= need);
    dispatch_avx2!(avx2::rgba_to_gray_row(src, dst), rgba_to_gray_row_scalar(src, dst))
}

#[inline(never)]
pub(crate) fn rgba_to_gray_row_scalar(src: &[u8], dst: &mut [u8]) {
    for (x, out) in dst.iter_mut().enumerate() {
        let (r, g, b, a) = (src[x * 4] as u32, src[x * 4 + 1] as u32, src[x * 4 + 2] as u32, src[x * 4 + 3] as u32);
        let (r, g, b) = if a == 255 { (r, g, b) } else { let inv = 255 * (255 - a); ((r * a + inv) / 255, (g * a + inv) / 255, (b * a + inv) / 255) };
        *out = ((r * 77 + g * 150 + b * 29) >> 8) as u8;
    }
}

/// Bit-exact 2x2 grayscale box downsample row.
#[inline(never)]
pub(crate) fn downsample2x2_row(r0: &[u8], r1: &[u8], dst: &mut [u8]) {
    let need = dst.len().checked_mul(2).expect("downsample row overflow");
    assert!(r0.len() >= need && r1.len() >= need);
    dispatch_avx2!(avx2::downsample2x2_row(r0, r1, dst), downsample2x2_row_scalar(r0, r1, dst))
}

#[inline(never)]
pub(crate) fn downsample2x2_row_scalar(r0: &[u8], r1: &[u8], dst: &mut [u8]) {
    for (x, out) in dst.iter_mut().enumerate() {
        *out = ((r0[2 * x] as u32 + r0[2 * x + 1] as u32 + r1[2 * x] as u32 + r1[2 * x + 1] as u32) >> 2) as u8;
    }
}

#[inline(never)]
fn gt_mask_f32_impl<const ABS: bool>(src: &[f32], thr: f32, out: &mut [u8]) {
    assert_eq!(src.len(), out.len());
    dispatch_avx2!(avx2::gt_mask_f32::<ABS>(src, thr, out), gt_mask_f32_scalar_impl::<ABS>(src, thr, out))
}

#[inline(never)]
fn gt_mask_f32_scalar_impl<const ABS: bool>(src: &[f32], thr: f32, out: &mut [u8]) {
    for (o, &v) in out.iter_mut().zip(src) { *o = if (if ABS { v.abs() } else { v }) > thr { 0xFF } else { 0 }; }
}

/// Bit-exact NaN-safe threshold mask (`v > thr` -> `0xFF`, else `0x00`).
#[cfg(feature = "paddle")]
pub(crate) fn gt_mask_f32(src: &[f32], thr: f32, out: &mut [u8]) { gt_mask_f32_impl::<false>(src, thr, out); }
#[cfg(all(test, feature = "paddle"))]
pub(crate) fn gt_mask_f32_scalar(src: &[f32], thr: f32, out: &mut [u8]) { gt_mask_f32_scalar_impl::<false>(src, thr, out); }

/// Bit-exact NaN-safe absolute threshold mask (`v.abs() > thr` -> `0xFF`, else `0x00`).
pub(crate) fn abs_gt_mask_f32(src: &[f32], thr: f32, out: &mut [u8]) { gt_mask_f32_impl::<true>(src, thr, out); }
#[cfg(all(test, feature = "paddle"))]
pub(crate) fn abs_gt_mask_f32_scalar(src: &[f32], thr: f32, out: &mut [u8]) { gt_mask_f32_scalar_impl::<true>(src, thr, out); }

/// Find the first index `i >= start` with `mask[i] != 0` (or `mask.len()`).
#[inline(never)]
pub(crate) fn find_next_nonzero_u8(mask: &[u8], start: usize) -> usize {
    if start >= mask.len() {
        return mask.len();
    }
    dispatch_avx2!(avx2::find_next_nonzero_u8(mask, start), find_next_nonzero_u8_scalar(mask, start))
}

#[inline(never)]
pub(crate) fn find_next_nonzero_u8_scalar(mask: &[u8], mut i: usize) -> usize {
    if i >= mask.len() {
        return mask.len();
    }
    while i < mask.len() && mask[i] == 0 { i += 1; }
    i
}

/// Bit-exact `GrayImage::marks` background subtraction row (`MARKS_BLOCK = 16`, `1/16 = 0.0625` exact).
#[inline(never)]
pub(crate) fn marks_diff_row(half_row: &[u8], bg_y0: &[f32], bg_y1: &[f32], ty: f32, out_diff: &mut [f32]) {
    assert!(half_row.len() == out_diff.len() && !bg_y0.is_empty() && bg_y0.len() == bg_y1.len());
    dispatch_avx2!(
        if out_diff.len() <= (1 << 23) => avx2::marks_diff_row(half_row, bg_y0, bg_y1, ty, out_diff),
        marks_diff_row_scalar(half_row, bg_y0, bg_y1, ty, out_diff)
    )
}

pub(crate) fn marks_diff_row_scalar(half_row: &[u8], bg_y0: &[f32], bg_y1: &[f32], ty: f32, out_diff: &mut [f32]) {
    marks_diff_range_scalar(0, half_row, bg_y0, bg_y1, ty, out_diff);
}

#[inline(never)]
fn marks_diff_range_scalar(x_off: usize, half_row: &[u8], bg_y0: &[f32], bg_y1: &[f32], ty: f32, out_diff: &mut [f32]) {
    let (last, inv_ty, inv_block) = (bg_y0.len() - 1, 1.0 - ty, 1.0 / MARKS_BLOCK as f32);
    for (i, (&h, d)) in half_row.iter().zip(out_diff).enumerate() {
        let fx = (((x_off + i) as f32 + 0.5) * inv_block - 0.5).clamp(0.0, last as f32);
        let (x0, x1) = ((fx as usize).min(last), ((fx as usize).min(last) + 1).min(last));
        let (tx, inv_tx) = (fx - x0 as f32, 1.0 - (fx - x0 as f32));
        let (top, bot) = (bg_y0[x0] * inv_tx + bg_y0[x1] * tx, bg_y1[x0] * inv_tx + bg_y1[x1] * tx);
        *d = h as f32 - (top * inv_ty + bot * ty);
    }
}

/// Validated bilinear grayscale row sampler hiding AVX2 signed-`i32` offset and interior bounds.
pub(crate) struct GrayRowSampler<'a> {
    gray: &'a GrayImage,
    /// `[top_x, top_y, dx, dy]` slices (length `cols`, or `0` when `!gray.valid_dimensions()`),
    /// proven in-bounds when `interior` is true.
    rays: [&'a [f32]; 4],
    interior: bool,
}

impl<'a> GrayRowSampler<'a> {
    pub fn new(gray: &'a GrayImage, quad: &Quad, cols: usize, scratch: &'a mut Vec<f32>) -> Self {
        if !gray.valid_dimensions() {
            return Self { gray, rays: [&[]; 4], interior: false };
        }
        scratch.resize(cols.checked_mul(4).expect("ray buffer overflow"), 0.0);
        let (top_x, rest) = scratch.split_at_mut(cols);
        let (top_y, rest) = rest.split_at_mut(cols);
        let (dx, dy) = rest.split_at_mut(cols);
        // AVX2 uses signed 32-bit offsets; require exact f32 coordinates and keep both ray endpoints
        // strictly inside `[0.501, w - 1.5] x [0.501, h - 1.5]` so `(x0 + 1, y0 + 1)` stay in-bounds.
        let mut interior = gray.data.len() <= i32::MAX as usize
            && (2..=1 << 20).contains(&gray.width)
            && (2..=1 << 20).contains(&gray.height);
        let (max_fx, max_fy) = (gray.width.saturating_sub(2) as f32, gray.height.saturating_sub(2) as f32);
        let cols_f = cols as f32;
        for x in 0..cols {
            let s = (x as f32 + 0.5) / cols_f;
            let (top, bot) = (quad.0[0].lerp(quad.0[1], s), quad.0[3].lerp(quad.0[2], s));
            let (tx, ty, ddx, ddy) = (top.x, top.y, bot.x - top.x, bot.y - top.y);
            (top_x[x], top_y[x], dx[x], dy[x]) = (tx, ty, ddx, ddy);
            if interior {
                let (ex, ey) = (tx + ddx, ty + ddy);
                let ok = |v: f32, max_f: f32| v >= 0.501 && (v - 0.5) <= max_f;
                interior = ok(tx, max_fx) && ok(ex, max_fx) && ok(ty, max_fy) && ok(ey, max_fy);
            }
        }
        Self { gray, rays: [top_x, top_y, dx, dy], interior }
    }

    #[inline]
    pub fn sample_row(&self, t: f32, out: &mut [u8]) {
        let cols = self.rays[0].len();
        if self.interior && out.len() == cols && (0.0..=1.0).contains(&t) {
            // SAFETY: `GrayRowSampler::new` proved `gray.valid_dimensions()`, `gray.data.len() <= i32::MAX`,
            // `2 <= w, h <= 2^20`, and every ray's `t=0` and `t=1` endpoints keep `fx = px - 0.5` in
            // `(0, w - 2]` and `fy = py - 0.5` in `(0, h - 2]`, so convex combinations stay in-bounds.
            unsafe { sample_gray_row_interior(&self.gray.data, self.gray.width as usize, self.rays, t, out) };
        } else {
            let n = out.len().min(cols);
            if n > 0 {
                sample_gray_row_clamped(self.gray, self.rays, t, &mut out[..n]);
            }
            out[n..].fill(0);
        }
    }
}

#[cold] #[inline(never)]
fn sample_gray_row_clamped(gray: &GrayImage, rays: [&[f32]; 4], t: f32, row: &mut [u8]) {
    for (x, out) in row.iter_mut().enumerate() {
        *out = gray.sample(rays[0][x] + rays[2][x] * t, rays[1][x] + rays[3][x] * t).round().clamp(0.0, 255.0) as u8;
    }
}

/// Bit-exact interior bilinear grayscale row sampling (`(px, py)` must lie in `[0.5, w-1.5] x [0.5, h-1.5]`
/// and `gray.len() <= i32::MAX`).
#[inline(never)]
pub(crate) unsafe fn sample_gray_row_interior(gray: &[u8], w: usize, rays: [&[f32]; 4], t: f32, out: &mut [u8]) {
    assert!(rays.iter().all(|r| r.len() >= out.len()));
    dispatch_avx2!(avx2::sample_gray_row_interior(gray, w, rays, t, out), sample_gray_row_interior_scalar(gray, w, rays, t, out))
}

#[inline(never)]
pub(crate) fn sample_gray_row_interior_scalar(gray: &[u8], w: usize, rays: [&[f32]; 4], t: f32, out: &mut [u8]) {
    let [top_x, top_y, dx, dy] = rays;
    for (x, dst) in out.iter_mut().enumerate() {
        let (fx, fy) = ((top_x[x] + dx[x] * t) - 0.5, (top_y[x] + dy[x] * t) - 0.5);
        let (x0, y0) = (fx as usize, fy as usize);
        let (tx, ty, o0, o1) = (fx - x0 as f32, fy - y0 as f32, y0 * w + x0, (y0 + 1) * w + x0);
        let top = gray[o0] as f32 * (1.0 - tx) + gray[o0 + 1] as f32 * tx;
        let bot = gray[o1] as f32 * (1.0 - tx) + gray[o1 + 1] as f32 * tx;
        *dst = (top * (1.0 - ty) + bot * ty).round().clamp(0.0, 255.0) as u8;
    }
}

/// Vertically sum `1..=8` RGBA8 slices into `out[x] = [sum_r, sum_g, sum_b, sum_a]`, returning `false` if any `alpha != 255`.
#[cfg(feature = "paddle")]
#[inline(never)]
pub(crate) fn accumulate_rgba_rows_if_opaque(rows: &[&[u8]], pixels: usize, out: &mut [[u32; 4]]) -> bool {
    accumulate_rgba_rows_impl::<false>(rows, pixels, out)
}

/// Vertically sum `1..=8` RGBA8 slices, adding into existing `out` accumulators (for `dy > 8` chunks).
#[cfg(feature = "paddle")]
#[inline(never)]
pub(crate) fn accumulate_rgba_rows_add_if_opaque(rows: &[&[u8]], pixels: usize, out: &mut [[u32; 4]]) -> bool {
    accumulate_rgba_rows_impl::<true>(rows, pixels, out)
}

#[cfg(feature = "paddle")]
#[inline]
fn accumulate_rgba_rows_impl<const ADD: bool>(rows: &[&[u8]], pixels: usize, out: &mut [[u32; 4]]) -> bool {
    let need = pixels.checked_mul(4).expect("rgba row size overflow");
    assert!(rows.len() <= 8 && out.len() >= pixels && rows.iter().all(|r| r.len() >= need));
    dispatch_avx2!(
        if !rows.is_empty() && pixels >= 8 => avx2::accumulate_rgba_rows_if_opaque::<ADD>(rows, pixels, out),
        accumulate_rgba_rows_tail::<ADD>(rows, 0, pixels, out)
    )
}

#[cfg(all(test, feature = "paddle"))]
pub(crate) fn accumulate_rgba_rows_if_opaque_scalar(rows: &[&[u8]], pixels: usize, out: &mut [[u32; 4]]) -> bool {
    accumulate_rgba_rows_tail::<false>(rows, 0, pixels, out)
}

#[cfg(feature = "paddle")]
#[inline(never)]
fn accumulate_rgba_rows_tail<const ADD: bool>(rows: &[&[u8]], x0: usize, pixels: usize, out: &mut [[u32; 4]]) -> bool {
    if !ADD { out[x0..pixels].fill([0; 4]); }
    let mut alpha_and = 0xFFu8;
    for row in rows {
        for (xi, slot) in out[x0..pixels].iter_mut().enumerate() {
            let o = (x0 + xi) * 4;
            alpha_and &= row[o + 3];
            for c in 0..4 { slot[c] += row[o + c] as u32; }
        }
    }
    alpha_and == 0xFF
}

/// Prevalidated horizontal bilinear tap table proving every `x0[i], x1[i] < src_w`.
#[cfg(feature = "paddle")]
pub(crate) struct BilerpAxis {
    src_w: u32,
    x0: Vec<u32>,
    x1: Vec<u32>,
    tx: Vec<f32>,
}

#[cfg(feature = "paddle")]
impl BilerpAxis {
    #[cfg(test)]
    pub fn new(src_w: u32, dst_w: usize, sx: f32) -> Self {
        Self::new_range(src_w, 0..dst_w, sx as f64)
    }

    pub fn new_range(src_w: u32, x_range: Range<usize>, sx: f64) -> Self {
        assert!(src_w >= 1);
        let len = x_range.len();
        let (mut x0, mut x1, mut tx) = (Vec::with_capacity(len), Vec::with_capacity(len), Vec::with_capacity(len));
        for ox in x_range {
            let f = ((ox as f64 + 0.5) * sx - 0.5).clamp(0.0, (src_w - 1) as f64);
            let a = (f.floor() as u32).min(src_w - 1);
            x0.push(a);
            x1.push((a + 1).min(src_w - 1));
            tx.push(((f - a as f64) as f32).clamp(0.0, 1.0));
        }
        Self { src_w, x0, x1, tx }
    }

    #[inline] pub fn tap(&self, ox: usize) -> (u32, u32, f32) { (self.x0[ox], self.x1[ox], self.tx[ox]) }
}

/// Bit-exact bilinear upsample of opaque RGBA rows `(row0, row1)` to BGR-LUT NHWC `out_bgr`.
/// Returns `false` if any sampled pixel has `alpha != 255`.
#[cfg(feature = "paddle")]
#[inline(never)]
pub(crate) fn resize_up_rgba_to_bgr_if_opaque(
    row0: &[u8], row1: &[u8], axis: &BilerpAxis, x_range: Range<usize>, ty: f32,
    lut: &[[f32; 256]; 3], out_bgr: &mut [f32],
) -> bool {
    let n = x_range.len();
    let need_bytes = (axis.src_w as usize).checked_mul(4).expect("rgba row size overflow");
    assert!(x_range.end <= axis.x0.len() && out_bgr.len() >= n * 3 && row0.len() >= need_bytes && row1.len() >= need_bytes);
    let (x0, x1, tx) = (&axis.x0[x_range.clone()], &axis.x1[x_range.clone()], &axis.tx[x_range]);
    dispatch_avx2!(
        if axis.src_w <= i32::MAX as u32 => avx2::resize_up_rgba_to_bgr_if_opaque(row0, row1, x0, x1, tx, ty, lut, out_bgr),
        resize_up_rgba_to_bgr_if_opaque_slices(row0, row1, x0, x1, tx, ty, lut, out_bgr)
    )
}

#[cfg(all(test, feature = "paddle"))]
pub(crate) fn resize_up_rgba_to_bgr_if_opaque_scalar(
    row0: &[u8], row1: &[u8], axis: &BilerpAxis, x_range: Range<usize>, ty: f32,
    lut: &[[f32; 256]; 3], out_bgr: &mut [f32],
) -> bool {
    resize_up_rgba_to_bgr_if_opaque_slices(row0, row1, &axis.x0[x_range.clone()], &axis.x1[x_range.clone()], &axis.tx[x_range], ty, lut, out_bgr)
}

#[cfg(feature = "paddle")]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn resize_up_rgba_to_bgr_if_opaque_slices(
    row0: &[u8], row1: &[u8], x0: &[u32], x1: &[u32], tx: &[f32], ty: f32,
    lut: &[[f32; 256]; 3], out_bgr: &mut [f32],
) -> bool {
    let (omt_y, mut alpha_and) = (1.0 - ty, 0xFFu8);
    for (dst, ((&ax0, &ax1), &txv)) in out_bgr[..x0.len() * 3].as_chunks_mut::<3>().0.iter_mut().zip(x0.iter().zip(x1).zip(tx)) {
        let (b0, b1, omt_x) = (ax0 as usize * 4, ax1 as usize * 4, 1.0 - txv);
        alpha_and &= row0[b0 + 3] & row0[b1 + 3] & row1[b0 + 3] & row1[b1 + 3];
        let ch = |c: usize| -> usize {
            let top = row0[b0 + c] as f32 * omt_x + row0[b1 + c] as f32 * txv;
            let bot = row1[b0 + c] as f32 * omt_x + row1[b1 + c] as f32 * txv;
            (top * omt_y + bot * ty) as u8 as usize
        };
        *dst = [lut[0][ch(2)], lut[1][ch(1)], lut[2][ch(0)]];
    }
    alpha_and == 0xFF
}

/// Crop one line strip into NHWC `[REC_H, bw, 3]` normalized to `[-1, 1]` BGR (`p0 + t*(p1 - p0)`, zero drift).
#[cfg(feature = "paddle")]
#[inline(never)]
pub(crate) fn crop_line_nhwc(img: ImageRef<'_>, strip: &Strip, wi: usize, bw: usize, dst: &mut [f32]) {
    let need = bw.checked_mul(REC_H * 3).expect("crop buffer overflow");
    assert!(wi > 0 && bw >= wi && dst.len() >= need);
    #[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
    if std::arch::is_x86_feature_detected!("avx2")
        && let Some(ribs) = strip.two_ribs()
        && img.width() >= 2 && img.height() >= 2 && img.width().max(img.height()) <= 1 << 20
    {
        let (max_x, max_y) = (img.width() as f32 - 1.51, img.height() as f32 - 1.51);
        if [ribs.0, ribs.1, ribs.2, ribs.3].iter().all(|p| p.x >= 0.51 && p.x <= max_x && p.y >= 0.51 && p.y <= max_y) {
            let k = rec_supersample_k(strip.thickness());
            let dst = &mut dst[..need];
            dst.fill(0.0);
            unsafe { avx2::crop_line_2rib_interior(img, strip, ribs, wi, bw, k, dst) };
            return;
        }
    }
    crop_line_nhwc_scalar(img, strip, wi, bw, dst);
}

#[cfg(feature = "paddle")]
#[inline(never)]
fn crop_line_scalar_row(img: ImageRef<'_>, strip: &Strip, wi: usize, k: usize, v: usize, u_range: Range<usize>, dst_row: &mut [f32]) {
    let (wi_f, h_f, k_f, n_f) = (wi as f32, REC_H as f32, k as f32, (k * k) as f32);
    for u in u_range {
        let mut acc = [0.0f32; 3];
        for sy in 0..k {
            let t = (v as f32 + (sy as f32 + 0.5) / k_f) / h_f;
            for sx in 0..k {
                let p = strip.at((u as f32 + (sx as f32 + 0.5) / k_f) / wi_f, t);
                let px = img.sample(p.x as f64, p.y as f64);
                for c in 0..3 { acc[c] += px[c]; }
            }
        }
        for (dst_c, acc_c) in dst_row[u * 3..u * 3 + 3].iter_mut().zip([acc[2], acc[1], acc[0]]) { *dst_c = (acc_c / n_f / 255.0 - 0.5) / 0.5; }
    }
}

/// Portable scalar oracle for `crop_line_nhwc` (exact IEEE division matching `paddle::read_chunk`).
#[cfg(feature = "paddle")]
#[inline(never)]
pub(crate) fn crop_line_nhwc_scalar(img: ImageRef<'_>, strip: &Strip, wi: usize, bw: usize, dst: &mut [f32]) {
    let need = bw.checked_mul(REC_H * 3).expect("crop buffer overflow");
    assert!(wi > 0 && bw >= wi && dst.len() >= need);
    let dst = &mut dst[..need];
    dst.fill(0.0);
    let k = rec_supersample_k(strip.thickness());
    for (v, row) in dst.chunks_exact_mut(bw * 3).enumerate() { crop_line_scalar_row(img, strip, wi, k, v, 0..wi, row); }
}

// ---------- Non-FMA AVX2 kernels (strictly `enable = "avx2"` WITHOUT `fma` for bit-exact IEEE parity) ----------

#[cfg(any(target_arch = "x86", target_arch = "x86_64"))]
mod avx2 {
    #[cfg(target_arch = "x86")] use std::arch::x86::*;
    #[cfg(target_arch = "x86_64")] use std::arch::x86_64::*;

    use super::{
        downsample2x2_row_scalar, find_next_nonzero_u8_scalar, gt_mask_f32_scalar_impl,
        marks_diff_range_scalar, rgba_to_gray_row_scalar, sample_gray_row_interior_scalar,
    };
    #[cfg(feature = "paddle")]
    use super::{crop_line_scalar_row, REC_H};
    #[cfg(feature = "paddle")]
    use crate::{geom::Strip, ImageRef, Point};

    #[inline] #[target_feature(enable = "avx2")]
    unsafe fn bilerp_ps([p00, p10, p01, p11]: [__m256; 4], tx: __m256, omt_x: __m256, ty: __m256, omt_y: __m256) -> __m256 {
        let top = _mm256_add_ps(_mm256_mul_ps(p00, omt_x), _mm256_mul_ps(p10, tx));
        let bot = _mm256_add_ps(_mm256_mul_ps(p01, omt_x), _mm256_mul_ps(p11, tx));
        _mm256_add_ps(_mm256_mul_ps(top, omt_y), _mm256_mul_ps(bot, ty))
    }

    #[cfg(feature = "paddle")]
    #[inline] #[target_feature(enable = "avx2")]
    unsafe fn bilerp_rgba8(g: [__m256i; 4], tx: __m256, omt_x: __m256, ty: __m256, omt_y: __m256) -> [__m256; 3] {
        let mask_ff = _mm256_set1_epi32(0xff);
        let ch = |q: [__m256i; 4]| unsafe { bilerp_ps(q.map(|v| _mm256_cvtepi32_ps(_mm256_and_si256(v, mask_ff))), tx, omt_x, ty, omt_y) };
        [ch(g), ch(g.map(|v| _mm256_srli_epi32::<8>(v))), ch(g.map(|v| _mm256_srli_epi32::<16>(v)))]
    }

    #[inline] #[target_feature(enable = "avx2")]
    unsafe fn store_u32x8_as_u8x8(v: __m256i, dst: *mut u8) {
        let p16 = _mm_packus_epi32(_mm256_castsi256_si128(v), _mm256_extracti128_si256(v, 1));
        unsafe { _mm_storel_epi64(dst as *mut __m128i, _mm_packus_epi16(p16, p16)) };
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn rgba_to_gray_row(src: &[u8], dst: &mut [u8]) {
        let (w, sp, dp, mut x) = (dst.len(), src.as_ptr(), dst.as_mut_ptr(), 0usize);
        let (mask_ff, alpha_mask) = (_mm256_set1_epi32(0xff), _mm256_set1_epi32(0xff00_0000u32 as i32));
        let (c77, c150, c29) = (_mm256_set1_epi32(77), _mm256_set1_epi32(150), _mm256_set1_epi32(29));
        while x + 8 <= w {
            let px = unsafe { _mm256_loadu_si256(sp.add(x * 4) as *const __m256i) };
            if _mm256_movemask_epi8(_mm256_cmpeq_epi32(_mm256_and_si256(px, alpha_mask), alpha_mask)) == -1 {
                let (r, g, b) = (_mm256_and_si256(px, mask_ff), _mm256_and_si256(_mm256_srli_epi32(px, 8), mask_ff), _mm256_and_si256(_mm256_srli_epi32(px, 16), mask_ff));
                let y = _mm256_add_epi32(_mm256_add_epi32(_mm256_mullo_epi32(r, c77), _mm256_mullo_epi32(g, c150)), _mm256_mullo_epi32(b, c29));
                unsafe { store_u32x8_as_u8x8(_mm256_srli_epi32(y, 8), dp.add(x)) };
            } else { rgba_to_gray_row_scalar(&src[x * 4..(x + 8) * 4], &mut dst[x..x + 8]); }
            x += 8;
        }
        if x < w { rgba_to_gray_row_scalar(&src[x * 4..w * 4], &mut dst[x..w]); }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn downsample2x2_row(r0: &[u8], r1: &[u8], dst: &mut [u8]) {
        let (hw, p0, p1, dp, ones, mut x) = (dst.len(), r0.as_ptr(), r1.as_ptr(), dst.as_mut_ptr(), _mm256_set1_epi8(1), 0usize);
        while x + 16 <= hw {
            let s0 = _mm256_maddubs_epi16(unsafe { _mm256_loadu_si256(p0.add(2 * x) as *const __m256i) }, ones);
            let s1 = _mm256_maddubs_epi16(unsafe { _mm256_loadu_si256(p1.add(2 * x) as *const __m256i) }, ones);
            let avg = _mm256_srli_epi16(_mm256_add_epi16(s0, s1), 2);
            let ordered = _mm256_permute4x64_epi64(_mm256_packus_epi16(avg, avg), 0xD8);
            unsafe { _mm_storeu_si128(dp.add(x) as *mut __m128i, _mm256_castsi256_si128(ordered)) };
            x += 16;
        }
        if x < hw { downsample2x2_row_scalar(&r0[2 * x..2 * hw], &r1[2 * x..2 * hw], &mut dst[x..hw]); }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn gt_mask_f32<const ABS: bool>(src: &[f32], thr: f32, out: &mut [u8]) {
        let (n, sp, dp, mut i) = (src.len(), src.as_ptr(), out.as_mut_ptr(), 0usize);
        let (v_thr, abs_mask) = (_mm256_set1_ps(thr), _mm256_castsi256_ps(_mm256_set1_epi32(0x7fff_ffff)));
        while i + 16 <= n {
            let (mut v0, mut v1) = unsafe { (_mm256_loadu_ps(sp.add(i)), _mm256_loadu_ps(sp.add(i + 8))) };
            if ABS { (v0, v1) = (_mm256_and_ps(v0, abs_mask), _mm256_and_ps(v1, abs_mask)); }
            // Ordered quiet comparison ensures NaN > thr evaluates to 0.
            let (c0, c1) = (_mm256_castps_si256(_mm256_cmp_ps(v0, v_thr, _CMP_GT_OQ)), _mm256_castps_si256(_mm256_cmp_ps(v1, v_thr, _CMP_GT_OQ)));
            let b16 = _mm_packs_epi16(_mm_packs_epi32(_mm256_castsi256_si128(c0), _mm256_extracti128_si256(c0, 1)), _mm_packs_epi32(_mm256_castsi256_si128(c1), _mm256_extracti128_si256(c1, 1)));
            unsafe { _mm_storeu_si128(dp.add(i) as *mut __m128i, b16) };
            i += 16;
        }
        gt_mask_f32_scalar_impl::<ABS>(&src[i..], thr, &mut out[i..]);
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn find_next_nonzero_u8(mask: &[u8], mut i: usize) -> usize {
        let (n, ptr, zero) = (mask.len(), mask.as_ptr(), _mm256_setzero_si256());
        if i >= n { return n; }
        while n - i >= 32 {
            let nz = !(_mm256_movemask_epi8(_mm256_cmpeq_epi8(unsafe { _mm256_loadu_si256(ptr.add(i) as *const __m256i) }, zero)) as u32);
            if nz != 0 { return i + nz.trailing_zeros() as usize; }
            i += 32;
        }
        find_next_nonzero_u8_scalar(mask, i)
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn marks_diff_row(half_row: &[u8], bg_y0: &[f32], bg_y1: &[f32], ty: f32, out_diff: &mut [f32]) {
        // MARKS_BLOCK = 16 and x < 2^23: each aligned 8-pixel block maps to 1 `(x0, x1)` pair and 1 of 3 exact power-of-two `tx` vectors.
        let (hw, last) = (out_diff.len(), bg_y0.len() - 1);
        let (v_ty, v_inv_ty, v_zero, v_one) = (_mm256_set1_ps(ty), _mm256_set1_ps(1.0 - ty), _mm256_setzero_ps(), _mm256_set1_ps(1.0));
        let tx_lo = _mm256_setr_ps(1.0 / 32.0, 3.0 / 32.0, 5.0 / 32.0, 7.0 / 32.0, 9.0 / 32.0, 11.0 / 32.0, 13.0 / 32.0, 15.0 / 32.0);
        let tx_hi = _mm256_setr_ps(17.0 / 32.0, 19.0 / 32.0, 21.0 / 32.0, 23.0 / 32.0, 25.0 / 32.0, 27.0 / 32.0, 29.0 / 32.0, 31.0 / 32.0);
        let (inv_lo, inv_hi, hp, dp, mut x) = (_mm256_sub_ps(v_one, tx_lo), _mm256_sub_ps(v_one, tx_hi), half_row.as_ptr(), out_diff.as_mut_ptr(), 0usize);
        while x + 8 <= hw {
            let k = x >> 3;
            let (x0, x1, v_tx, v_inv_tx) = if k == 0 { (0, 1.min(last), v_zero, v_one) }
                else if (k - 1) >> 1 < last { let j = (k - 1) >> 1; if k & 1 == 1 { (j, j + 1, tx_lo, inv_lo) } else { (j, j + 1, tx_hi, inv_hi) } }
                else { (last, last, v_zero, v_one) };
            let bg = unsafe { bilerp_ps([_mm256_set1_ps(bg_y0[x0]), _mm256_set1_ps(bg_y0[x1]), _mm256_set1_ps(bg_y1[x0]), _mm256_set1_ps(bg_y1[x1])], v_tx, v_inv_tx, v_ty, v_inv_ty) };
            let hf = _mm256_cvtepi32_ps(_mm256_cvtepu8_epi32(unsafe { _mm_loadl_epi64(hp.add(x) as *const __m128i) }));
            unsafe { _mm256_storeu_ps(dp.add(x), _mm256_sub_ps(hf, bg)) };
            x += 8;
        }
        if x < hw { marks_diff_range_scalar(x, &half_row[x..], bg_y0, bg_y1, ty, &mut out_diff[x..]); }
    }

    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn sample_gray_row_interior(gray: &[u8], w: usize, rays: [&[f32]; 4], t: f32, out: &mut [u8]) {
        let (cw, gp, dp, mut x) = (out.len(), gray.as_ptr(), out.as_mut_ptr(), 0usize);
        let (v_t, v_half, v_one, v_w, mask_ff) = (_mm256_set1_ps(t), _mm256_set1_ps(0.5), _mm256_set1_ps(1.0), _mm256_set1_epi32(w as i32), _mm256_set1_epi32(0xff));
        let [txp, typ, dxp, dyp] = rays.map(<[f32]>::as_ptr);
        while x + 8 <= cw {
            let px = _mm256_add_ps(unsafe { _mm256_loadu_ps(txp.add(x)) }, _mm256_mul_ps(unsafe { _mm256_loadu_ps(dxp.add(x)) }, v_t));
            let py = _mm256_add_ps(unsafe { _mm256_loadu_ps(typ.add(x)) }, _mm256_mul_ps(unsafe { _mm256_loadu_ps(dyp.add(x)) }, v_t));
            let (fx, fy) = (_mm256_sub_ps(px, v_half), _mm256_sub_ps(py, v_half));
            let (x0, y0) = (_mm256_cvttps_epi32(fx), _mm256_cvttps_epi32(fy));
            let (tx, ty) = (_mm256_sub_ps(fx, _mm256_cvtepi32_ps(x0)), _mm256_sub_ps(fy, _mm256_cvtepi32_ps(y0)));
            let (mut offs, mut p0, mut p1) = ([0i32; 8], [0i32; 8], [0i32; 8]);
            unsafe { _mm256_storeu_si256(offs.as_mut_ptr().cast(), _mm256_add_epi32(_mm256_mullo_epi32(y0, v_w), x0)) };
            for i in 0..8 {
                let o = offs[i] as usize;
                (p0[i], p1[i]) = unsafe { (std::ptr::read_unaligned(gp.add(o) as *const u16) as i32, std::ptr::read_unaligned(gp.add(o + w) as *const u16) as i32) };
            }
            let (g0, g1) = unsafe { (_mm256_loadu_si256(p0.as_ptr().cast()), _mm256_loadu_si256(p1.as_ptr().cast())) };
            let val = unsafe { bilerp_ps([_mm256_cvtepi32_ps(_mm256_and_si256(g0, mask_ff)), _mm256_cvtepi32_ps(_mm256_srli_epi32(g0, 8)), _mm256_cvtepi32_ps(_mm256_and_si256(g1, mask_ff)), _mm256_cvtepi32_ps(_mm256_srli_epi32(g1, 8))], tx, _mm256_sub_ps(v_one, tx), ty, _mm256_sub_ps(v_one, ty)) };
            // Exact round-half-away-from-zero matching `f32::round()` on `[0.0, 255.0]`.
            let fl = _mm256_floor_ps(val);
            let bump = _mm256_and_ps(_mm256_cmp_ps(_mm256_sub_ps(val, fl), v_half, _CMP_GE_OQ), v_one);
            unsafe { store_u32x8_as_u8x8(_mm256_min_epi32(_mm256_cvttps_epi32(_mm256_add_ps(fl, bump)), mask_ff), dp.add(x)) };
            x += 8;
        }
        if x < cw { sample_gray_row_interior_scalar(gray, w, rays.map(|r| &r[x..]), t, &mut out[x..]); }
    }

    #[cfg(feature = "paddle")]
    #[target_feature(enable = "avx2")]
    pub(super) unsafe fn accumulate_rgba_rows_if_opaque<const ADD: bool>(rows: &[&[u8]], pixels: usize, out: &mut [[u32; 4]]) -> bool {
        let (zero, dp, alpha_mask) = (_mm256_setzero_si256(), out.as_mut_ptr() as *mut i32, _mm256_set1_epi32(0xFF00_0000u32 as i32));
        let (mut alpha_and, mut x) = (alpha_mask, 0usize);
        while x + 8 <= pixels {
            let (mut s_lo, mut s_hi) = (_mm256_setzero_si256(), _mm256_setzero_si256());
            for row in rows {
                let v = unsafe { _mm256_loadu_si256(row.as_ptr().add(x * 4) as *const __m256i) };
                alpha_and = _mm256_and_si256(alpha_and, v);
                s_lo = _mm256_add_epi16(s_lo, _mm256_unpacklo_epi8(v, zero));
                s_hi = _mm256_add_epi16(s_hi, _mm256_unpackhi_epi8(v, zero));
            }
            let p = [_mm256_unpacklo_epi16(s_lo, zero), _mm256_unpackhi_epi16(s_lo, zero), _mm256_unpacklo_epi16(s_hi, zero), _mm256_unpackhi_epi16(s_hi, zero)];
            unsafe {
                let d = dp.add(x * 4);
                for (k, &v) in p.iter().enumerate() {
                    let (lo, hi) = (_mm256_castsi256_si128(v), _mm256_extracti128_si256(v, 1));
                    let (d0, d1) = (d.add(k * 4) as *mut __m128i, d.add((k + 4) * 4) as *mut __m128i);
                    if ADD {
                        _mm_storeu_si128(d0, _mm_add_epi32(_mm_loadu_si128(d0), lo));
                        _mm_storeu_si128(d1, _mm_add_epi32(_mm_loadu_si128(d1), hi));
                    } else {
                        _mm_storeu_si128(d0, lo);
                        _mm_storeu_si128(d1, hi);
                    }
                }
            }
            x += 8;
        }
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(alpha_and, alpha_mask)) == -1
            && (x == pixels || super::accumulate_rgba_rows_tail::<ADD>(rows, x, pixels, out))
    }

    #[cfg(feature = "paddle")]
    #[target_feature(enable = "avx2")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn resize_up_rgba_to_bgr_if_opaque(
        row0: &[u8], row1: &[u8], x0: &[u32], x1: &[u32], tx: &[f32], ty: f32,
        lut: &[[f32; 256]; 3], out_bgr: &mut [f32],
    ) -> bool {
        let (n, r0, r1) = (x0.len(), row0.as_ptr() as *const i32, row1.as_ptr() as *const i32);
        let (x0p, x1p, txp, dp) = (x0.as_ptr() as *const i32, x1.as_ptr() as *const i32, tx.as_ptr(), out_bgr.as_mut_ptr());
        let (v_one, v_ty, v_omty) = (_mm256_set1_ps(1.0), _mm256_set1_ps(ty), _mm256_set1_ps(1.0 - ty));
        let alpha_mask = _mm256_set1_epi32(0xFF00_0000u32 as i32);
        let (mut alpha_and, mut i) = (alpha_mask, 0usize);
        let (l0, l1, l2) = (lut[0].as_ptr(), lut[1].as_ptr(), lut[2].as_ptr());
        while i + 8 <= n {
            let (vx0, vx1, vtx) = unsafe { (_mm256_loadu_si256(x0p.add(i) as *const __m256i), _mm256_loadu_si256(x1p.add(i) as *const __m256i), _mm256_loadu_ps(txp.add(i))) };
            let (g00, g10) = unsafe { (_mm256_i32gather_epi32::<4>(r0, vx0), _mm256_i32gather_epi32::<4>(r0, vx1)) };
            let (g01, g11) = unsafe { (_mm256_i32gather_epi32::<4>(r1, vx0), _mm256_i32gather_epi32::<4>(r1, vx1)) };
            alpha_and = _mm256_and_si256(alpha_and, _mm256_and_si256(_mm256_and_si256(g00, g10), _mm256_and_si256(g01, g11)));
            let [rf, gf, bf] = unsafe { bilerp_rgba8([g00, g10, g01, g11], vtx, _mm256_sub_ps(v_one, vtx), v_ty, v_omty) };
            let (mut ri, mut gi, mut bi) = ([0i32; 8], [0i32; 8], [0i32; 8]);
            unsafe {
                _mm256_storeu_si256(ri.as_mut_ptr().cast(), _mm256_cvttps_epi32(rf));
                _mm256_storeu_si256(gi.as_mut_ptr().cast(), _mm256_cvttps_epi32(gf));
                _mm256_storeu_si256(bi.as_mut_ptr().cast(), _mm256_cvttps_epi32(bf));
                let d = dp.add(i * 3);
                for k in 0..8 {
                    *d.add(k * 3) = *l0.add((bi[k] as u8) as usize);
                    *d.add(k * 3 + 1) = *l1.add((gi[k] as u8) as usize);
                    *d.add(k * 3 + 2) = *l2.add((ri[k] as u8) as usize);
                }
            }
            i += 8;
        }
        _mm256_movemask_epi8(_mm256_cmpeq_epi8(alpha_and, alpha_mask)) == -1
            && (i == n || super::resize_up_rgba_to_bgr_if_opaque_slices(row0, row1, &x0[i..], &x1[i..], &tx[i..], ty, lut, &mut out_bgr[i * 3..]))
    }

    #[cfg(feature = "paddle")]
    #[inline(never)] #[target_feature(enable = "avx2")]
    pub(super) unsafe fn crop_line_2rib_interior(img: ImageRef<'_>, strip: &Strip, ribs: (Point, Point, Point, Point), wi: usize, bw: usize, k: usize, dst: &mut [f32]) {
        let ((tl, bl, tr, br), data, stride) = (ribs, img.data().as_ptr(), img.stride());
        let (wi_f, h_f, k_f, n_f) = (wi as f32, REC_H as f32, k as f32, (k * k) as f32);
        let (v_tlx, v_tly, v_blx, v_bly) = (_mm256_set1_ps(tl.x), _mm256_set1_ps(tl.y), _mm256_set1_ps(bl.x), _mm256_set1_ps(bl.y));
        let (v_dtx, v_dty, v_dbx, v_dby) = (_mm256_set1_ps(tr.x - tl.x), _mm256_set1_ps(tr.y - tl.y), _mm256_set1_ps(br.x - bl.x), _mm256_set1_ps(br.y - bl.y));
        let (v_wi, v_half, v_one, v_255, v_two, v_n, lanes07) = (_mm256_set1_ps(wi_f), _mm256_set1_ps(0.5), _mm256_set1_ps(1.0), _mm256_set1_ps(255.0), _mm256_set1_ps(2.0), _mm256_set1_ps(n_f), _mm256_setr_ps(0.0, 1.0, 2.0, 3.0, 4.0, 5.0, 6.0, 7.0));
        let lerp = |a, d, t| _mm256_add_ps(a, _mm256_mul_ps(d, t));
        let sample8 = |px: __m256, py: __m256| -> Option<[__m256; 3]> {
            let (fx, fy) = (_mm256_sub_ps(px, v_half), _mm256_sub_ps(py, v_half));
            let (x0_v, y0_v) = (_mm256_cvttps_epi32(fx), _mm256_cvttps_epi32(fy));
            let (tx, ty) = (_mm256_sub_ps(fx, _mm256_cvtepi32_ps(x0_v)), _mm256_sub_ps(fy, _mm256_cvtepi32_ps(y0_v)));
            let (mut x0s, mut y0s, mut p, mut all_opaque) = ([0i32; 8], [0i32; 8], [[0i32; 8]; 4], u64::MAX);
            unsafe { _mm256_storeu_si256(x0s.as_mut_ptr().cast(), x0_v); _mm256_storeu_si256(y0s.as_mut_ptr().cast(), y0_v); }
            for i in 0..8 {
                let o0 = y0s[i] as usize * stride + x0s[i] as usize * 4;
                let (p0, p1) = unsafe { (std::ptr::read_unaligned(data.add(o0) as *const u64), std::ptr::read_unaligned(data.add(o0 + stride) as *const u64)) };
                all_opaque &= p0 & p1;
                (p[0][i], p[1][i], p[2][i], p[3][i]) = (p0 as u32 as i32, (p0 >> 32) as u32 as i32, p1 as u32 as i32, (p1 >> 32) as u32 as i32);
            }
            if (all_opaque & 0xFF00_0000_FF00_0000) != 0xFF00_0000_FF00_0000 { return None; }
            unsafe { Some(bilerp_rgba8(p.each_ref().map(|q| _mm256_loadu_si256(q.as_ptr().cast())), tx, _mm256_sub_ps(v_one, tx), ty, _mm256_sub_ps(v_one, ty))) }
        };
        for (v, row) in dst.chunks_exact_mut(bw * 3).enumerate() {
            let mut u = 0usize;
            while u + 8 <= wi {
                let (u_vec, mut acc, mut ok) = (_mm256_add_ps(_mm256_set1_ps(u as f32), lanes07), [_mm256_setzero_ps(); 3], true);
                'sub: for sy in 0..k {
                    let v_t = _mm256_set1_ps((v as f32 + (sy as f32 + 0.5) / k_f) / h_f);
                    for sx in 0..k {
                        let s = _mm256_div_ps(_mm256_add_ps(u_vec, _mm256_set1_ps((sx as f32 + 0.5) / k_f)), v_wi);
                        let (tx, ty, bx, by) = (lerp(v_tlx, v_dtx, s), lerp(v_tly, v_dty, s), lerp(v_blx, v_dbx, s), lerp(v_bly, v_dby, s));
                        let (px, py) = (lerp(tx, _mm256_sub_ps(bx, tx), v_t), lerp(ty, _mm256_sub_ps(by, ty), v_t));
                        if let Some(rgb) = sample8(px, py) { for c in 0..3 { acc[c] = _mm256_add_ps(acc[c], rgb[c]); } } else { ok = false; break 'sub; }
                    }
                }
                if ok {
                    let mut ch = [[0.0f32; 8]; 3];
                    for (dst_c, a) in ch.iter_mut().zip([acc[2], acc[1], acc[0]]) {
                        let avg = if k == 1 { a } else { _mm256_div_ps(a, v_n) };
                        unsafe { _mm256_storeu_ps(dst_c.as_mut_ptr(), _mm256_mul_ps(_mm256_sub_ps(_mm256_div_ps(avg, v_255), v_half), v_two)) };
                    }
                    for (i, d) in row[u * 3..(u + 8) * 3].as_chunks_mut::<3>().0.iter_mut().enumerate() { *d = [ch[0][i], ch[1][i], ch[2][i]]; }
                } else { crop_line_scalar_row(img, strip, wi, k, v, u..u + 8, row); }
                u += 8;
            }
            if u < wi { crop_line_scalar_row(img, strip, wi, k, v, u..wi, row); }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::types::Point;

    #[test]
    fn gray_row_sampler_and_find_nonzero_are_safe_on_adversarial_inputs() {
        // Overflow-prone start index must never wrap in AVX2 loop.
        assert_eq!(find_next_nonzero_u8(&[0; 64], usize::MAX - 16), 64);
        assert_eq!(find_next_nonzero_u8(&[1; 64], usize::MAX), 64);
        assert_eq!(find_next_nonzero_u8(&[0; 64], 64), 64);

        let quad = Quad([Point::new(2.0, 2.0), Point::new(18.0, 2.0), Point::new(18.0, 14.0), Point::new(2.0, 14.0)]);
        let mut scratch = Vec::new();

        // Truncated and empty GrayImages must never read OOB or panic.
        for bad in [
            GrayImage { width: 64, height: 64, data: vec![7; 32] },
            GrayImage { width: 0, height: 10, data: Vec::new() },
        ] {
            let sampler = GrayRowSampler::new(&bad, &quad, 24, &mut scratch);
            let mut out = vec![99u8; 24];
            sampler.sample_row(0.5, &mut out);
            assert!(out.iter().all(|&v| v == 0));
        }

        // Valid interior quad: out-of-range / NaN `t` and mismatched `out.len()` stay memory-safe,
        // and in-range `t` matches `GrayImage::sample` bit-for-bit.
        let data: Vec<u8> = (0..32 * 24).map(|i| ((i * 37 + 13) % 251) as u8).collect();
        let gray = GrayImage { width: 32, height: 24, data };
        let sampler = GrayRowSampler::new(&gray, &quad, 25, &mut scratch);
        let mut out = vec![0u8; 25];
        for t in [-5.0, -0.001, 0.0, 0.37, 1.0, 2.5, f32::NAN, f32::INFINITY] {
            sampler.sample_row(t, &mut out);
            if t.is_finite() {
                for (x, &got) in out.iter().enumerate() {
                    let s = (x as f32 + 0.5) / 25.0;
                    let (top, bot) = (quad.0[0].lerp(quad.0[1], s), quad.0[3].lerp(quad.0[2], s));
                    let expected = gray.sample(top.x + (bot.x - top.x) * t, top.y + (bot.y - top.y) * t).round().clamp(0.0, 255.0) as u8;
                    assert_eq!(got, expected, "mismatch at t={t}, x={x}");
                }
            }
        }
        let mut short = vec![0u8; 7];
        sampler.sample_row(0.5, &mut short);
        let mut long = vec![42u8; 40];
        sampler.sample_row(0.5, &mut long);
        assert!(long[25..].iter().all(|&v| v == 0));
    }
}
