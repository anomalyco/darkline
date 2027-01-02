#[cfg(feature = "paddle")]
use std::num::NonZeroUsize;
#[cfg(feature = "paddle")]
use std::ops::Range;

#[cfg(feature = "paddle")]
use crate::simd_img::BilerpAxis;
use crate::simd_img::{self, MARKS_BLOCK};
use crate::{OcrError, WorkPool};

/// A borrowed RGBA8 image (straight alpha; transparent pixels count as white).
#[derive(Clone, Copy, Debug)]
pub struct ImageRef<'a> {
    data: &'a [u8],
    width: u32,
    height: u32,
    stride: usize,
}

/// Integer pixel rectangle.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PixelRect {
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
}

/// ImageNet BGR normalization table `(v / 255.0 - MEAN[c]) / STD[c]` shared by detector and orientation.
#[cfg(feature = "paddle")]
pub(crate) const IMAGENET_BGR_LUT: [[f32; 256]; 3] = {
    const MEAN: [f32; 3] = [0.485, 0.456, 0.406];
    const STD: [f32; 3] = [0.229, 0.224, 0.225];
    let (mut lut, mut c) = ([[0.0f32; 256]; 3], 0);
    while c < 3 {
        let mut v = 0;
        while v < 256 { lut[c][v] = (v as f32 / 255.0 - MEAN[c]) / STD[c]; v += 1; }
        c += 1;
    }
    lut
};

// For box sums a <= 255*n and 1 <= n <= 32, (a * ceil(2^32 / n)) >> 32 equals floor(a / n).
#[cfg(feature = "paddle")]
const RECIP_LUT: [u64; 33] = {
    let (mut t, mut n) = ([0; 33], 1);
    while n < 33 { t[n] = (1u64 << 32).div_ceil(n as u64); n += 1; }
    t
};

#[cfg(feature = "paddle")]
#[inline]
fn box_span(o: usize, scale: f64, lim: u32) -> (usize, usize) {
    let a = ((o as f64 * scale) as u32).min(lim - 1);
    (a as usize, (((o as u64 + 1) as f64 * scale).ceil() as u32).clamp(a + 1, lim) as usize)
}

#[cfg(feature = "paddle")]
#[inline]
fn up_coord(o: usize, scale: f64, lim: u32) -> (u32, u32, f32) {
    let f = ((o as f64 + 0.5) * scale - 0.5).clamp(0.0, (lim - 1) as f64);
    let a = (f.floor() as u32).min(lim - 1);
    (a, (a + 1).min(lim - 1), ((f - a as f64) as f32).clamp(0.0, 1.0))
}

#[cfg(feature = "paddle")]
#[inline]
fn div_box(a: [u64; 3], n: usize) -> [usize; 3] {
    if n <= 32 { let rc = RECIP_LUT[n]; a.map(|v| (((v * rc) >> 32) as u8) as usize) }
    else { let nu = n as u64; a.map(|v| ((v / nu) as u8) as usize) }
}

#[cfg(feature = "paddle")]
enum ResizeKind {
    Down { sy: f64, x_bounds: Vec<(usize, usize)> },
    Up { sy: f64, x_axis: BilerpAxis },
}

/// Prevalidated image-bound horizontal sampling plan for zero-`rgb` direct-resize stem execution.
#[cfg(feature = "paddle")]
pub(crate) struct ResizePlan<'a> {
    img: ImageRef<'a>,
    dst_w: usize,
    dst_h: usize,
    x_range: Range<usize>,
    kind: ResizeKind,
}

#[cfg(feature = "paddle")]
impl<'a> ResizePlan<'a> {
    pub fn new(img: ImageRef<'a>, dst_w: NonZeroUsize, dst_h: NonZeroUsize) -> Self {
        Self::new_x_range(img, dst_w, dst_h, 0..dst_w.get())
    }

    pub fn new_x_range(img: ImageRef<'a>, dst_w: NonZeroUsize, dst_h: NonZeroUsize, x_range: Range<usize>) -> Self {
        let (dst_w, dst_h) = (dst_w.get(), dst_h.get());
        assert!(x_range.start <= x_range.end && x_range.end <= dst_w);
        let (sx, sy) = (img.width as f64 / dst_w as f64, img.height as f64 / dst_h as f64);
        let kind = if sx > 1.0 || sy > 1.0 {
            ResizeKind::Down { sy, x_bounds: x_range.clone().map(|ox| box_span(ox, sx, img.width)).collect() }
        } else {
            ResizeKind::Up { sy, x_axis: BilerpAxis::new_range(img.width, x_range.clone(), sx) }
        };
        Self { img, dst_w, dst_h, x_range, kind }
    }

    #[inline] pub fn dst_w(&self) -> usize { self.dst_w }
    #[inline] pub fn dst_h(&self) -> usize { self.dst_h }

    #[inline]
    fn local_range(&self, x_range: Range<usize>) -> Range<usize> {
        assert!(
            x_range.start <= x_range.end && x_range.start >= self.x_range.start && x_range.end <= self.x_range.end,
            "x_range {x_range:?} outside plan {:?}",
            self.x_range,
        );
        (x_range.start - self.x_range.start)..(x_range.end - self.x_range.start)
    }

    #[cold] #[inline(never)]
    fn write_rgb_row_slow(&self, oy: usize, x_range: Range<usize>, dst: &mut [[u8; 3]]) {
        let local = self.local_range(x_range);
        match &self.kind {
            ResizeKind::Down { sy, x_bounds } => {
                let (y0u, y1u) = box_span(oy, *sy, self.img.height);
                for (out, &(bx0, bx1)) in dst.iter_mut().zip(&x_bounds[local]) {
                    let mut a = [0u64; 3];
                    for y in y0u..y1u {
                        for x in bx0..bx1 { let p = self.img.rgb(x as u32, y as u32); for c in 0..3 { a[c] += p[c] as u64; } }
                    }
                    *out = div_box(a, (bx1 - bx0) * (y1u - y0u)).map(|v| v as u8);
                }
            }
            ResizeKind::Up { sy, x_axis } => {
                let (y0, y1, ty) = up_coord(oy, *sy, self.img.height);
                let omt_y = 1.0 - ty;
                for (out, ox) in dst.iter_mut().zip(local) {
                    let (ax0, ax1, txv) = x_axis.tap(ox);
                    let omt_x = 1.0 - txv;
                    let (p00, p10, p01, p11) = (self.img.rgb(ax0, y0), self.img.rgb(ax1, y0), self.img.rgb(ax0, y1), self.img.rgb(ax1, y1));
                    *out = std::array::from_fn(|c| ((p00[c] as f32 * omt_x + p10[c] as f32 * txv) * omt_y + (p01[c] as f32 * omt_x + p11[c] as f32 * txv) * ty) as u8);
                }
            }
        }
    }

    #[inline]
    fn box_avg(rsum: &[[u32; 4]], bx0: usize, bx1: usize, sx0: usize, dy: usize) -> [usize; 3] {
        let mut a = [0u64; 3];
        for px in &rsum[bx0 - sx0..bx1 - sx0] { for c in 0..3 { a[c] += px[c] as u64; } }
        div_box(a, (bx1 - bx0) * dy)
    }

    fn down_opaque_row<'s>(&self, oy: usize, sy: f64, x_bounds: &[(usize, usize)], row_sum: &'s mut Vec<[u32; 4]>) -> Option<(usize, usize, &'s [[u32; 4]])> {
        let (first, last) = (x_bounds.first()?, x_bounds.last()?);
        let (y0u, y1u) = box_span(oy, sy, self.img.height);
        let (dy, sx0, sx1) = (y1u - y0u, first.0, last.1);
        if dy > (u32::MAX / 255) as usize { return None; }
        let span = sx1 - sx0;
        row_sum.resize(span, [0; 4]);
        // Chunk by 8 rows to stay within hardware stream-prefetcher and L1 dTLB limits on wide images.
        let mut rows = [&[][..]; 8];
        let mut y = y0u;
        while y < y1u {
            let chunk = (y1u - y).min(rows.len());
            for (ri, slot) in rows[..chunk].iter_mut().enumerate() {
                let b = (y + ri) * self.img.stride + sx0 * 4;
                *slot = &self.img.data[b..b + span * 4];
            }
            let ok = if y == y0u {
                simd_img::accumulate_rgba_rows_if_opaque(&rows[..chunk], span, &mut row_sum[..span])
            } else {
                simd_img::accumulate_rgba_rows_add_if_opaque(&rows[..chunk], span, &mut row_sum[..span])
            };
            if !ok { return None; }
            y += chunk;
        }
        Some((sx0, dy, &row_sum[..span]))
    }

    fn write_rgb_row(&self, oy: usize, x_range: Range<usize>, dst: &mut [[u8; 3]], row_sum: &mut Vec<[u32; 4]>) {
        if x_range.is_empty() { return; }
        if let ResizeKind::Down { sy, x_bounds } = &self.kind {
            let bounds = &x_bounds[self.local_range(x_range.clone())];
            if let Some((sx0, dy, rsum)) = self.down_opaque_row(oy, *sy, bounds, row_sum) {
                for (out, &(bx0, bx1)) in dst.iter_mut().zip(bounds) {
                    *out = Self::box_avg(rsum, bx0, bx1, sx0, dy).map(|v| v as u8);
                }
                return;
            }
        }
        self.write_rgb_row_slow(oy, x_range, dst);
    }

    /// Resized & ImageNet-BGR-LUT-normalized NHWC row slice `x_range` of row `oy`
    /// directly from the bound `ImageRef` (bit-exact `as u8` before LUT; zero intermediate `rgb` buffer).
    #[inline(never)]
    pub fn emit_bgr_nhwc_row_range(&self, oy: usize, x_range: Range<usize>, out_bgr: &mut [f32], row_sum_scratch: &mut Vec<[u32; 4]>) {
        if x_range.is_empty() { return; }
        let lut = &IMAGENET_BGR_LUT;
        let local = self.local_range(x_range.clone());
        match &self.kind {
            ResizeKind::Down { sy, x_bounds } => {
                let bounds = &x_bounds[local];
                if let Some((sx0, dy, rsum)) = self.down_opaque_row(oy, *sy, bounds, row_sum_scratch) {
                    for (dst, &(bx0, bx1)) in out_bgr[..x_range.len() * 3].as_chunks_mut::<3>().0.iter_mut().zip(bounds) {
                        let [r, g, b] = Self::box_avg(rsum, bx0, bx1, sx0, dy);
                        *dst = [lut[0][b], lut[1][g], lut[2][r]];
                    }
                    return;
                }
            }
            ResizeKind::Up { sy, x_axis } => {
                let (y0, y1, ty) = up_coord(oy, *sy, self.img.height);
                if simd_img::resize_up_rgba_to_bgr_if_opaque(
                    self.img.row(y0), self.img.row(y1), x_axis, local, ty, lut, out_bgr,
                ) { return; }
            }
        }
        let (mut tmp, mut cx) = ([[0u8; 3]; 256], x_range.start);
        while cx < x_range.end {
            let len = (x_range.end - cx).min(tmp.len());
            self.write_rgb_row_slow(oy, cx..cx + len, &mut tmp[..len]);
            let base = (cx - x_range.start) * 3;
            for (dst, &[r, g, b]) in out_bgr[base..base + len * 3].as_chunks_mut::<3>().0.iter_mut().zip(&tmp[..len]) {
                *dst = [lut[0][b as usize], lut[1][g as usize], lut[2][r as usize]];
            }
            cx += len;
        }
    }
}

/// 8-connected DFS flood-fill from `start` over a `w x h` nonzero mask, clearing visited pixels.
#[inline]
pub(crate) fn flood_component_8(mask: &mut [u8], w: usize, h: usize, start: usize, stack: &mut Vec<(u32, u32)>, mut visit: impl FnMut(usize, usize, usize)) {
    assert_eq!(mask.len(), w * h);
    mask[start] = 0;
    stack.clear();
    stack.push(((start % w) as u32, (start / w) as u32));
    while let Some((xu, yu)) = stack.pop() {
        let (x, y) = (xu as usize, yu as usize);
        visit(x, y, y * w + x);
        let (nx0, nx1) = (x.saturating_sub(1), (x + 1).min(w - 1));
        for ny in y.saturating_sub(1)..=(y + 1).min(h - 1) {
            for (dx, m) in mask[ny * w + nx0..=ny * w + nx1].iter_mut().enumerate() {
                if *m != 0 { *m = 0; stack.push(((nx0 + dx) as u32, ny as u32)); }
            }
        }
    }
}

fn rgba_row_bytes(width: u32) -> Result<usize, OcrError> {
    (width as usize).checked_mul(4).ok_or_else(|| OcrError::InvalidImage("row size overflow".into()))
}

impl<'a> ImageRef<'a> {
    /// `stride` is bytes per row (at least `width * 4`).
    pub fn new(data: &'a [u8], width: u32, height: u32, stride: usize) -> Result<Self, OcrError> {
        if width == 0 || height == 0 {
            return Err(OcrError::InvalidImage("empty image".into()));
        }
        let row_bytes = rgba_row_bytes(width)?;
        if stride < row_bytes {
            return Err(OcrError::InvalidImage(format!("stride {stride} < width*4")));
        }
        let need = (height as usize - 1)
            .checked_mul(stride)
            .and_then(|offset| offset.checked_add(row_bytes))
            .ok_or_else(|| OcrError::InvalidImage("image size overflow".into()))?;
        if data.len() < need {
            return Err(OcrError::InvalidImage(format!("buffer is {} bytes, need {need}", data.len())));
        }
        Ok(ImageRef { data, width, height, stride })
    }

    pub fn width(&self) -> u32 { self.width }
    pub fn height(&self) -> u32 { self.height }
    pub fn stride(&self) -> usize { self.stride }
    /// Raw bytes, starting at the first pixel. Rows are `stride` apart.
    pub fn data(&self) -> &'a [u8] { self.data }

    #[inline]
    pub fn row(&self, y: u32) -> &'a [u8] {
        let o = y as usize * self.stride;
        &self.data[o..o + self.width as usize * 4]
    }

    /// Zero-copy sub-image. The rectangle is clamped to the image.
    pub fn crop(&self, r: PixelRect) -> ImageRef<'a> {
        let x = r.x.min(self.width - 1);
        let y = r.y.min(self.height - 1);
        let w = r.width.min(self.width - x).max(1);
        let h = r.height.min(self.height - y).max(1);
        let o = y as usize * self.stride + x as usize * 4;
        let end = o + (h as usize - 1) * self.stride + w as usize * 4;
        ImageRef { data: &self.data[o..end], width: w, height: h, stride: self.stride }
    }

    /// Opaque RGB of a pixel, alpha composited over white.
    #[inline]
    pub fn rgb(&self, x: u32, y: u32) -> [u8; 3] {
        let o = y as usize * self.stride + x as usize * 4;
        let p = &self.data[o..o + 4];
        if p[3] == 255 {
            [p[0], p[1], p[2]]
        } else {
            let a = p[3] as u32;
            let f = |c: u8| ((c as u32 * a + 255 * (255 - a)) / 255) as u8;
            [f(p[0]), f(p[1]), f(p[2])]
        }
    }

    /// Bilinear sample of RGB at a fractional position (pixel centres at +0.5).
    #[inline]
    pub(crate) fn sample(&self, x: f64, y: f64) -> [f32; 3] {
        let fx = (x - 0.5).clamp(0.0, (self.width - 1) as f64);
        let fy = (y - 0.5).clamp(0.0, (self.height - 1) as f64);
        let x0 = (fx.floor() as u32).min(self.width - 1);
        let y0 = (fy.floor() as u32).min(self.height - 1);
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = ((fx - x0 as f64) as f32).clamp(0.0, 1.0);
        let ty = ((fy - y0 as f64) as f32).clamp(0.0, 1.0);
        let p00 = self.rgb(x0, y0);
        let p10 = self.rgb(x1, y0);
        let p01 = self.rgb(x0, y1);
        let p11 = self.rgb(x1, y1);
        let mut out = [0f32; 3];
        for c in 0..3 {
            let top = p00[c] as f32 * (1.0 - tx) + p10[c] as f32 * tx;
            let bot = p01[c] as f32 * (1.0 - tx) + p11[c] as f32 * tx;
            out[c] = top * (1.0 - ty) + bot * ty;
        }
        out
    }

    /// Build an image-bound resize plan targeting `dst_w x dst_h`.
    #[cfg(feature = "paddle")]
    pub(crate) fn resize_plan(&self, dst_w: NonZeroUsize, dst_h: NonZeroUsize) -> ResizePlan<'a> {
        ResizePlan::new(*self, dst_w, dst_h)
    }

    /// Resize to `rw` x `rh` RGB and compute only the `crop` window
    /// (bit-exact with cropping [`ImageRef::resize_rgb`], without full-width allocations).
    #[cfg(feature = "paddle")]
    #[inline(never)]
    pub(crate) fn resize_rgb_region_in(&self, rw: u32, rh: u32, crop: PixelRect, pool: WorkPool<'_>) -> Vec<[u8; 3]> {
        let PixelRect { x: ox, y: oy, width: cw, height: ch } = crop;
        assert!(ox <= rw && cw <= rw - ox && oy <= rh && ch <= rh - oy, "resize region out of bounds");
        let (nw, nh) = (cw as usize, ch as usize);
        let mut out = vec![[0u8; 3]; nw.checked_mul(nh).expect("resize dimensions overflow")];
        if nw == 0 || nh == 0 {
            return out;
        }
        let (dw, dh) = (NonZeroUsize::new(rw as usize).unwrap(), NonZeroUsize::new(rh as usize).unwrap());
        let x_range = ox as usize..ox as usize + nw;
        let plan = ResizePlan::new_x_range(*self, dw, dh, x_range.clone());
        let work = match &plan.kind {
            ResizeKind::Down { sy, x_bounds } => {
                let (y0, _) = box_span(oy as usize, *sy, self.height);
                let (_, y1) = box_span(oy as usize + nh - 1, *sy, self.height);
                (x_bounds[nw - 1].1 - x_bounds[0].0).saturating_mul(y1 - y0)
            }
            ResizeKind::Up { .. } => nw.saturating_mul(nh),
        };
        let (dst_addr, oy0) = (out.as_mut_ptr() as usize, oy as usize);
        pool.try_par_ranges(work >= 262_144, nh, 8, 1, |ry0, ry1| {
            let mut row_sum = Vec::new();
            for ry in ry0..ry1 {
                // SAFETY: `try_par_ranges` partitions `0..nh` into disjoint row ranges.
                let row = unsafe { std::slice::from_raw_parts_mut((dst_addr as *mut [u8; 3]).add(ry * nw), nw) };
                plan.write_rgb_row(oy0 + ry, x_range.clone(), row, &mut row_sum);
            }
        });
        out
    }

    #[inline]
    fn resize_rgb_pixel(&self, sx: f64, sy: f64, gx: u64, gy: u64) -> [u8; 3] {
        if sx > 1.0 || sy > 1.0 {
            let x0 = ((gx as f64 * sx) as u32).min(self.width - 1);
            let x1 = ((((gx + 1) as f64 * sx).ceil()) as u32).clamp(x0 + 1, self.width);
            let y0 = ((gy as f64 * sy) as u32).min(self.height - 1);
            let y1 = ((((gy + 1) as f64 * sy).ceil()) as u32).clamp(y0 + 1, self.height);
            let mut acc = [0u64; 3];
            for y in y0..y1 {
                for x in x0..x1 {
                    let p = self.rgb(x, y);
                    acc[0] += p[0] as u64;
                    acc[1] += p[1] as u64;
                    acc[2] += p[2] as u64;
                }
            }
            let n = (x1 - x0) as u64 * (y1 - y0) as u64;
            [(acc[0] / n) as u8, (acc[1] / n) as u8, (acc[2] / n) as u8]
        } else {
            let s = self.sample((gx as f64 + 0.5) * sx, (gy as f64 + 0.5) * sy);
            [s[0] as u8, s[1] as u8, s[2] as u8]
        }
    }

    /// Resize to a virtual `rw` x `rh` RGB grid (with `u64` dimensions/offsets for extreme
    /// aspect ratios) and return only the `cw` x `ch` window starting at `(ox, oy)`.
    pub(crate) fn resize_rgb_region_u64(&self, rw: u64, rh: u64, ox: u64, oy: u64, cw: u32, ch: u32) -> Vec<[u8; 3]> {
        if rw == 0 || rh == 0 || cw == 0 || ch == 0 {
            return Vec::new();
        }
        let sx = self.width as f64 / rw as f64;
        let sy = self.height as f64 / rh as f64;
        let cw_usize = cw as usize;
        let ch_usize = ch as usize;
        let mut out = vec![[0u8; 3]; cw_usize.checked_mul(ch_usize).expect("resize_rgb_region size overflow")];
        for dy in 0..ch_usize {
            let gy = oy.saturating_add(dy as u64);
            let row = &mut out[dy * cw_usize..(dy + 1) * cw_usize];
            for (dx, px) in row.iter_mut().enumerate() {
                let gx = ox.saturating_add(dx as u64);
                *px = self.resize_rgb_pixel(sx, sy, gx, gy);
            }
        }
        out
    }

    /// Resize to a virtual `rw` x `rh` RGB grid and return only the `cw` x `ch`
    /// window starting at `(ox, oy)` (area average when shrinking, bilinear when growing).
    pub fn resize_rgb_region(&self, rw: u32, rh: u32, ox: u32, oy: u32, cw: u32, ch: u32) -> Vec<[u8; 3]> {
        self.resize_rgb_region_u64(rw as u64, rh as u64, ox as u64, oy as u64, cw, ch)
    }

    /// Resize to `w` x `h` RGB (area average when shrinking, bilinear when growing).
    pub fn resize_rgb(&self, w: u32, h: u32) -> Vec<[u8; 3]> {
        self.resize_rgb_region(w, h, 0, 0, w, h)
    }

    /// Parallel `resize_rgb` for uncapped native desktop detection.
    #[cfg(all(feature = "paddle", not(target_arch = "wasm32")))]
    pub(crate) fn resize_rgb_par(&self, w: u32, h: u32) -> Vec<[u8; 3]> {
        use rayon::prelude::*;
        if w == 0 || h == 0 {
            return Vec::new();
        }
        let sx = self.width as f64 / w as f64;
        let sy = self.height as f64 / h as f64;
        let w_usize = w as usize;
        let mut out = vec![[0u8; 3]; w_usize.checked_mul(h as usize).expect("resize_rgb_par size overflow")];
        out.par_chunks_mut(w_usize).enumerate().for_each(|(oy, row)| {
            for (ox, px) in row.iter_mut().enumerate() {
                *px = self.resize_rgb_pixel(sx, sy, ox as u64, oy as u64);
            }
        });
        out
    }

    pub fn to_owned(&self) -> OwnedImage {
        let mut data = Vec::with_capacity(self.width as usize * self.height as usize * 4);
        for y in 0..self.height {
            data.extend_from_slice(self.row(y));
        }
        OwnedImage { data, width: self.width, height: self.height }
    }

    /// 8-bit luminance (bit-exact AVX2 fast path + portable scalar fallback).
    pub fn to_gray(&self) -> GrayImage {
        self.to_gray_in(WorkPool::NONE)
    }

    pub(crate) fn to_gray_in(self, pool: WorkPool<'_>) -> GrayImage {
        let (w, h) = (self.width as usize, self.height as usize);
        let mut data = vec![0u8; w * h];
        let dst_addr = data.as_mut_ptr() as usize;
        pool.try_par_ranges(w * h >= 262_144, h, 32, 1, |y0, y1| {
            for y in y0..y1 {
                // SAFETY: `try_par_ranges` partitions `0..h` into disjoint row ranges.
                simd_img::rgba_to_gray_row(self.row(y as u32), unsafe { std::slice::from_raw_parts_mut((dst_addr as *mut u8).add(y * w), w) });
            }
        });
        GrayImage { width: self.width, height: self.height, data }
    }
}

/// An owned, tightly packed RGBA8 image.
#[derive(Clone, Debug)]
pub struct OwnedImage {
    pub data: Vec<u8>,
    pub width: u32,
    pub height: u32,
}

impl OwnedImage {
    pub fn new(data: Vec<u8>, width: u32, height: u32) -> Result<Self, OcrError> {
        ImageRef::new(&data, width, height, rgba_row_bytes(width)?)?;
        Ok(OwnedImage { data, width, height })
    }

    /// Panics if the public fields no longer describe a valid RGBA image.
    pub fn as_ref(&self) -> ImageRef<'_> {
        rgba_row_bytes(self.width)
            .and_then(|stride| ImageRef::new(&self.data, self.width, self.height, stride))
            .expect("invalid OwnedImage")
    }

    /// Rotate clockwise by `quarter_turns` * 90 degrees.
    pub fn rotate(&self, quarter_turns: u32) -> OwnedImage {
        let (w, h) = (self.width as usize, self.height as usize);
        let q = quarter_turns % 4;
        if q == 0 {
            return self.clone();
        }
        let (nw, nh) = if q % 2 == 1 { (h, w) } else { (w, h) };
        let mut out = vec![0u8; nw * nh * 4];
        for y in 0..h {
            for x in 0..w {
                let (nx, ny) = match q {
                    1 => (h - 1 - y, x),
                    2 => (w - 1 - x, h - 1 - y),
                    _ => (y, w - 1 - x),
                };
                let s = (y * w + x) * 4;
                let d = (ny * nw + nx) * 4;
                out[d..d + 4].copy_from_slice(&self.data[s..s + 4]);
            }
        }
        OwnedImage { data: out, width: nw as u32, height: nh as u32 }
    }
}

/// 8-bit grayscale image.
#[derive(Clone, Debug)]
pub struct GrayImage {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

impl GrayImage {
    pub(crate) fn valid_dimensions(&self) -> bool {
        self.width != 0 && self.height != 0 && u64::from(self.width) * u64::from(self.height) <= self.data.len() as u64
    }

    /// Whether the image is blank paper, so a recogniser has nothing to read.
    ///
    /// Conservative by design: anything that could be text keeps the image
    /// (see Marks::could_be_text); when in doubt it says "not blank". Measured
    /// against the image's own noise, so faint, small, light-grey and
    /// light-coloured marks (pencil, a footnote, a page number, a light stamp,
    /// show-through from the back of the leaf) all keep it. Only dust, specks
    /// and faint paper stains, alone on the page, make it blank.
    ///
    /// px_per_mm: the image's resolution (a guess on the low side is safe).
    pub fn is_blank(&self, px_per_mm: f32) -> bool {
        self.is_blank_in(px_per_mm, WorkPool::NONE)
    }

    pub(crate) fn is_blank_in(&self, px_per_mm: f32, pool: WorkPool<'_>) -> bool {
        match self.marks_inner(px_per_mm, true, pool) {
            Some(m) => !m.could_be_text(),
            None => false,
        }
    }

    /// Everything that stands out from the paper, at half resolution.
    pub fn marks(&self, px_per_mm: f32) -> Option<Marks> {
        self.marks_inner(px_per_mm, false, WorkPool::NONE)
    }

    fn marks_inner(&self, px_per_mm: f32, early_exit: bool, pool: WorkPool<'_>) -> Option<Marks> {
        let (w, h) = (self.width as usize, self.height as usize);
        if w < 64 || h < 64 || !self.valid_dimensions() || px_per_mm.partial_cmp(&0.0) != Some(std::cmp::Ordering::Greater) {
            return None;
        }
        // Halve the resolution (2x2 mean) fused per 16-row strip with 16x16 local background mean
        // so `half` stays hot in L1d/L2 while computing `bg` (100% bit-exact).
        let (hw, hh) = (w / 2, h / 2);
        let (bw, bh) = (hw.div_ceil(MARKS_BLOCK), hh.div_ceil(MARKS_BLOCK));
        let total = hw * hh;
        let mut half = vec![0u8; total];
        let mut bg = vec![0f32; bw * bh];
        let can_par = total >= 131_072;
        let (half_addr, bg_addr) = (half.as_mut_ptr() as usize, bg.as_mut_ptr() as usize);
        pool.try_par_ranges(can_par, bh, 2, 1, |by0, by1| {
            for by in by0..by1 {
                let (y0, y1) = (by * MARKS_BLOCK, ((by + 1) * MARKS_BLOCK).min(hh));
                for y in y0..y1 {
                    let dst = unsafe { std::slice::from_raw_parts_mut((half_addr as *mut u8).add(y * hw), hw) };
                    simd_img::downsample2x2_row(&self.data[2 * y * w..2 * y * w + 2 * hw], &self.data[(2 * y + 1) * w..(2 * y + 1) * w + 2 * hw], dst);
                }
                for bx in 0..bw {
                    let ((x0, x1), mut s) = ((bx * MARKS_BLOCK, ((bx + 1) * MARKS_BLOCK).min(hw)), 0u32);
                    for y in y0..y1 { s += unsafe { std::slice::from_raw_parts((half_addr as *const u8).add(y * hw + x0), x1 - x0) }.iter().map(|&v| v as u32).sum::<u32>(); }
                    unsafe { *(bg_addr as *mut f32).add(by * bw + bx) = s as f32 / ((x1 - x0) * (y1 - y0)) as f32 };
                }
            }
        });

        let mut diff = vec![0f32; total];
        let diff_addr = diff.as_mut_ptr() as usize;
        pool.try_par_ranges(can_par, hh, 16, 1, |ry0, ry1| {
            for y in ry0..ry1 {
                let fy = ((y as f32 + 0.5) / MARKS_BLOCK as f32 - 0.5).clamp(0.0, (bh - 1) as f32);
                let (y0, y1) = ((fy as usize).min(bh - 1), ((fy as usize).min(bh - 1) + 1).min(bh - 1));
                let drow = unsafe { std::slice::from_raw_parts_mut((diff_addr as *mut f32).add(y * hw), hw) };
                simd_img::marks_diff_row(&half[y * hw..(y + 1) * hw], &bg[y0 * bw..(y0 + 1) * bw], &bg[y1 * bw..(y1 + 1) * bw], fy - y0 as f32, drow);
            }
        });
        // Noise: median absolute deviation from the background, as a sigma.
        let mut sample: Vec<f32> = diff.iter().step_by(7).map(|d| d.abs()).collect();
        let mid = sample.len() / 2;
        let mad = *sample.select_nth_unstable_by(mid, |a, b| a.partial_cmp(b).unwrap()).1;
        let sigma = (mad * 1.4826).max(0.5);
        // Ink: 4 sigma from the paper and at least 6 levels.
        let thr = (4.0 * sigma).max(6.0);
        let mut ink = vec![0u8; total];
        let ink_addr = ink.as_mut_ptr() as usize;
        pool.try_par_ranges(can_par, total, 16_384, 16, |start, end| {
            simd_img::abs_gt_mask_f32(&diff[start..end], thr, unsafe { std::slice::from_raw_parts_mut((ink_addr as *mut u8).add(start), end - start) });
        });
        let mm = px_per_mm / 2.0; // half-resolution pixels per mm
        let mut marks = Vec::new();
        let mut stack = Vec::new();
        let edge = (hw as f32 * 0.02).max(2.0) as usize;
        let mut inner_count = 0usize;
        let mut idx = 0usize;
        while idx < total {
            idx = simd_img::find_next_nonzero_u8(&ink, idx);
            if idx >= total {
                break;
            }
            let start = idx;
            idx += 1;
            let (mut x0, mut y0, mut x1, mut y1) = (usize::MAX, usize::MAX, 0, 0);
            let (mut n, mut peak) = (0usize, 0f32);
            flood_component_8(&mut ink, hw, hh, start, &mut stack, |x, y, i| {
                n += 1;
                peak = peak.max(diff[i].abs());
                x0 = x0.min(x);
                x1 = x1.max(x);
                y0 = y0.min(y);
                y1 = y1.max(y);
            });
            let size = (x1 - x0 + 1).max(y1 - y0 + 1) as f32 / mm;
            // Smaller than 0.3 mm: dust and noise, never part of legible text.
            if size < 0.3 {
                continue;
            }
            let in_margin = x1 < edge || y1 < edge || x0 + edge >= hw || y0 + edge >= hh;
            let mark = Mark {
                x0: x0 as f32 / mm,
                y0: y0 as f32 / mm,
                x1: (x1 + 1) as f32 / mm,
                y1: (y1 + 1) as f32 / mm,
                pixels: n,
                contrast: peak,
                in_margin,
            };
            // Every clause in `Marks::could_be_text` is monotone in non-margin marks: once any
            // single-mark or count threshold trips, `is_blank` is guaranteed `false`.
            let done = early_exit && !in_margin && {
                inner_count += 1;
                inner_count >= 24 || mark.alone_could_be_text()
            };
            marks.push(mark);
            if done {
                break;
            }
        }
        Some(Marks { marks, sigma })
    }
}

/// A connected mark that stands out from the paper. Coordinates in mm.
#[derive(Clone, Debug)]
pub struct Mark {
    pub x0: f32,
    pub y0: f32,
    pub x1: f32,
    pub y1: f32,
    /// Its size in half-resolution pixels.
    pub pixels: usize,
    /// Largest difference from the paper, in grey levels.
    pub contrast: f32,
    /// It lies in the outer 2% of the image (scanner edges, frames).
    pub in_margin: bool,
}

impl Mark {
    pub fn size(&self) -> f32 {
        (self.x1 - self.x0).max(self.y1 - self.y0)
    }

    fn alone_could_be_text(&self) -> bool {
        let s = self.size();
        s >= 25.0 || (s >= 0.8 && self.contrast >= 20.0) || (s >= 1.2 && self.contrast >= 12.0)
    }
}

/// The marks on an image (see GrayImage::marks).
#[derive(Clone, Debug)]
pub struct Marks {
    pub marks: Vec<Mark>,
    /// Paper noise, in grey levels.
    pub sigma: f32,
}

impl Marks {
    /// Whether anything here could be text. True when any of:
    /// - a mark 0.8 mm or larger with 20 grey levels (8%) of contrast or more,
    ///   or 1.2 mm or larger with 12 levels (5%): one letter of 6 pt type is
    ///   about 1 mm, a lone page number digit 2 mm;
    /// - two marks of 0.6 mm or more side by side, about the same height and
    ///   8 levels of contrast or more (the letters of a faint word, the digits
    ///   of a faint page number; Vision reads a word at 10 levels);
    /// - many marks (show-through, a texture, a picture): the recogniser
    ///   decides;
    /// - anything 25 mm or larger inside the page: a picture, a frame, a rule.
    ///
    /// Marks in the outer 2% of the image (scanner edges) don't count. What is
    /// left out: dust and specks under 0.8 mm, and lone marks fainter than 5%
    /// (under 1.2 mm: 8%), which on scans are paper stains.
    pub fn could_be_text(&self) -> bool {
        let inner: Vec<&Mark> = self.marks.iter().filter(|m| !m.in_margin).collect();
        if inner.len() >= 24 || inner.iter().any(|m| m.alone_could_be_text()) {
            return true;
        }
        let glyphs: Vec<&&Mark> = inner.iter().filter(|m| m.size() >= 0.6 && m.contrast >= 8.0).collect();
        for (i, a) in glyphs.iter().enumerate() {
            for b in &glyphs[i + 1..] {
                let (ha, hb) = (a.y1 - a.y0, b.y1 - b.y0);
                let similar = ha.max(hb) <= 2.0 * ha.min(hb).max(0.3);
                let gap = (a.x0.max(b.x0) - a.x1.min(b.x1)).max(0.0);
                let overlap_y = a.y1.min(b.y1) - a.y0.max(b.y0);
                if similar && gap <= 1.5 * ha.max(hb) && overlap_y > 0.3 * ha.min(hb) {
                    return true;
                }
            }
        }
        false
    }
}

impl GrayImage {
    #[inline]
    pub fn get(&self, x: u32, y: u32) -> u8 {
        self.data[y as usize * self.width as usize + x as usize]
    }

    #[inline]
    pub fn sample(&self, x: f32, y: f32) -> f32 {
        let fx = (x - 0.5).clamp(0.0, (self.width - 1) as f32);
        let fy = (y - 0.5).clamp(0.0, (self.height - 1) as f32);
        let x0 = (fx.floor() as u32).min(self.width - 1);
        let y0 = (fy.floor() as u32).min(self.height - 1);
        let x1 = (x0 + 1).min(self.width - 1);
        let y1 = (y0 + 1).min(self.height - 1);
        let tx = (fx - x0 as f32).clamp(0.0, 1.0);
        let ty = (fy - y0 as f32).clamp(0.0, 1.0);
        let top = self.get(x0, y0) as f32 * (1.0 - tx) + self.get(x1, y0) as f32 * tx;
        let bot = self.get(x0, y1) as f32 * (1.0 - tx) + self.get(x1, y1) as f32 * tx;
        top * (1.0 - ty) + bot * ty
    }
}

#[cfg(all(test, feature = "paddle"))]
mod tests {
    use super::*;

    fn synthetic_rgba(w: u32, h: u32, with_alpha: bool) -> Vec<u8> {
        let mut buf = Vec::with_capacity(w as usize * h as usize * 4);
        for y in 0..h {
            for x in 0..w {
                let a = if with_alpha && (x + y) % 19 == 0 { 128 } else { 255 };
                buf.extend_from_slice(&[((x * 17 + y * 5) % 256) as u8, ((x * 7 + y * 29) % 256) as u8, ((x * 3 + y * 11) % 256) as u8, a]);
            }
        }
        buf
    }

    #[test]
    fn resize_rgb_region_matches_resize_rgb_crop_and_handles_narrow_strips() {
        let cases = [
            // Downscale dy=5, dy=10 (>8), dy=21 (>8), dy=37 (>32 multi-chunk), upscale, and narrow strip.
            (250u32, 250u32, 50u32, 50u32, 7u32, 6u32, 31u32, 29u32),
            (300, 300, 30, 30, 4, 5, 21, 19),
            (420, 420, 20, 20, 2, 3, 15, 14),
            (370, 370, 10, 10, 1, 2, 8, 6),
            (100, 100, 256, 256, 16, 16, 224, 224),
            (200, 1, 512, 26, 128, 3, 224, 20),
        ];
        for with_alpha in [false, true] {
            for (sw, sh, rw, rh, ox, oy, cw, ch) in cases {
                let rgba = synthetic_rgba(sw, sh, with_alpha);
                let img = ImageRef::new(&rgba, sw, sh, sw as usize * 4).unwrap();
                let full = img.resize_rgb(rw, rh);
                let region = img.resize_rgb_region_in(rw, rh, PixelRect { x: ox, y: oy, width: cw, height: ch }, WorkPool::NONE);
                assert_eq!(region.len(), (cw * ch) as usize);
                // Also verify against the scalar slow oracle directly (covers dy > 8 SIMD path).
                let plan = ResizePlan::new_x_range(
                    img,
                    NonZeroUsize::new(rw as usize).unwrap(),
                    NonZeroUsize::new(rh as usize).unwrap(),
                    ox as usize..(ox + cw) as usize,
                );
                let mut slow_row = vec![[0u8; 3]; cw as usize];
                for y in 0..ch {
                    plan.write_rgb_row_slow((oy + y) as usize, ox as usize..(ox + cw) as usize, &mut slow_row);
                    let got_row = &region[y as usize * cw as usize..(y as usize + 1) * cw as usize];
                    let full_row = &full[(oy + y) as usize * rw as usize + ox as usize..(oy + y) as usize * rw as usize + (ox + cw) as usize];
                    assert_eq!(got_row, full_row, "region vs full ({sw}x{sh} -> {rw}x{rh}, alpha={with_alpha}, y={y})");
                    assert_eq!(got_row, slow_row.as_slice(), "region vs slow ({sw}x{sh} -> {rw}x{rh}, alpha={with_alpha}, y={y})");
                }
            }
        }

        // Extreme narrow strip (20_000 x 1 -> rw=5_120_000, rh=256): center 224x224 crop allocates ~150 KiB, not 3.66 GiB.
        let mut strip = vec![255u8; 20_000 * 4];
        for x in 0..20_000usize {
            strip[x * 4] = (x % 251) as u8;
            strip[x * 4 + 1] = ((x / 3) % 251) as u8;
            strip[x * 4 + 2] = ((x / 7) % 251) as u8;
        }
        let img = ImageRef::new(&strip, 20_000, 1, 20_000 * 4).unwrap();
        let (rw, rh) = (5_120_000u32, 256u32);
        let (ox, oy) = ((rw - 224) / 2, (rh - 224) / 2);
        let crop = img.resize_rgb_region_in(rw, rh, PixelRect { x: ox, y: oy, width: 224, height: 224 }, WorkPool::NONE);
        assert_eq!(crop.len(), 224 * 224);
        // Every row of a height-1 strip is identical.
        for y in 1..224 {
            assert_eq!(&crop[y * 224..(y + 1) * 224], &crop[..224]);
        }
    }
}
