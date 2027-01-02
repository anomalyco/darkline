//! NHWC direct dense convolution, register-tiled AVX2+FMA depthwise convolution,
//! tile-pipelined fused FFN, pooling, nearest resize, fused dual-ConvTranspose,
//! LayerNorm, and SVTR multi-head attention (each paired with a portable scalar oracle).

use std::ops::Range;

use super::blocks::{matvec_packed, GAP_CHANNELS};
#[cfg(target_arch = "x86_64")]
use super::gemm::has_avx2_fma;
use super::gemm::{
    apply_act_scalar, gemm_packed_multi_k, gemm_packed_tile, Activation, Epilogue,
    KSlice, PackedB, PanelWidth, MC,
};
use super::math::softmax_inplace;
use super::pool::{par_or_single_with, AlignedBuf, EnginePool, ThreadScratch};

// ---------- Shared Spatial Geometry Types ----------

/// Spatial height x width dimensions in NHWC `(h, w)` order.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Hw { pub h: usize, pub w: usize }

impl Hw {
    #[inline] pub const fn new(h: usize, w: usize) -> Self { Self { h, w } }
    #[inline] pub const fn area(self) -> usize { self.h * self.w }
}

/// 1D convolution axis `(kernel, stride, pad)`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct ConvAxis { pub k: usize, pub stride: usize, pub pad: usize }

impl ConvAxis {
    #[inline] pub const fn new(k: usize, stride: usize, pad: usize) -> Self { Self { k, stride, pad } }
}

/// 2D convolution spatial parameters (`y`, `x`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct Conv2d { pub y: ConvAxis, pub x: ConvAxis }

impl Conv2d {
    #[inline] pub const fn new(y: ConvAxis, x: ConvAxis) -> Self { Self { y, x } }
    #[inline] pub const fn sym(k: usize, stride: usize, pad: usize) -> Self { Self { y: ConvAxis::new(k, stride, pad), x: ConvAxis::new(k, stride, pad) } }
    #[inline] pub const fn out_hw(self, inp: Hw) -> Hw { Hw::new(inp.h.div_ceil(self.y.stride), inp.w.div_ceil(self.x.stride)) }
}

/// Borrowed per-`ky` input row pointers with global horizontal context.
#[derive(Clone, Copy)]
pub(super) struct RowWindow<'a> { pub rows: &'a [Option<*const f32>], pub in_w: usize, pub x_off: usize }

/// Pointer view of an NHWC input tensor (possibly starting at vertical offset `y_off` in a larger frame).
#[derive(Clone, Copy)]
pub(super) struct InGrid { pub ptr: *const f32, pub hw: Hw, pub y_off: usize, pub c: usize }

impl InGrid {
    #[inline] pub const fn new(ptr: *const f32, hw: Hw, c: usize) -> Self { Self { ptr, hw, y_off: 0, c } }
    #[inline] pub const fn offset(ptr: *const f32, hw: Hw, y_off: usize, c: usize) -> Self { Self { ptr, hw, y_off, c } }
}

/// Destination row pointer + pixel stride (in floats).
#[derive(Clone, Copy)]
pub(super) struct OutRow { pub ptr: *mut f32, pub stride: usize }

impl OutRow {
    #[inline] pub const fn new(ptr: *mut f32, stride: usize) -> Self { Self { ptr, stride } }
}

#[derive(Clone, Copy)]
enum RowAddr { Linear { y_off: usize }, Ring { mask: usize } }

// ---------- Depthwise weights ([KH, KW, C] NHWC) ----------

pub(super) struct DwWeights { pub data: AlignedBuf, pub bias: Option<AlignedBuf>, pub kh: usize, pub kw: usize, pub c: usize }

impl DwWeights {
    /// Convert ONNX depthwise weights `[C, 1, KH, KW]` into contiguous `[KH, KW, C]`.
    #[inline(never)]
    pub fn from_oihw(w: &[f32], bias: Option<&[f32]>, c: usize, kh: usize, kw: usize) -> Self {
        let (mut data, k2) = (AlignedBuf::zeroed(kh * kw * c), kh * kw);
        let dst = data.as_mut_slice();
        for ch in 0..c { for k in 0..k2 { dst[k * c + ch] = w[ch * k2 + k]; } }
        Self { data, bias: bias.map(AlignedBuf::from_slice), kh, kw, c }
    }
}

// ---------- Shared Row/Column Geometry & Direct NHWC Dense Conv ----------

#[inline]
fn interior_x_bounds(x_range: Range<usize>, in_w: usize, x_axis: ConvAxis) -> (usize, usize) {
    let int0 = x_axis.pad.div_ceil(x_axis.stride).clamp(x_range.start, x_range.end);
    let int1 = if in_w + x_axis.pad >= x_axis.k { ((in_w + x_axis.pad - x_axis.k) / x_axis.stride + 1).clamp(int0, x_range.end) } else { int0 };
    (int0, int1)
}

#[inline]
unsafe fn resolve_row_ptrs<const K: usize>(
    inp: *const f32, in_h: usize, addr: RowAddr, row_stride: usize, y_axis: ConvAxis, oy: usize,
) -> [Option<*const f32>; K] {
    let (mut rows, iy_base) = ([None; K], oy as isize * y_axis.stride as isize - y_axis.pad as isize);
    for (ky, slot) in rows.iter_mut().enumerate().take(y_axis.k) {
        let iy = iy_base + ky as isize;
        if iy >= 0 && (iy as usize) < in_h {
            let local_y = match addr { RowAddr::Linear { y_off } => iy as usize - y_off, RowAddr::Ring { mask } => (iy as usize) & mask };
            *slot = Some(unsafe { inp.add(local_y * row_stride) });
        }
    }
    rows
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn conv_dense_borders(
    win: RowWindow<'_>, ic: usize, w: &PackedB, x_axis: ConvAxis, ox0: usize,
    borders: [(usize, usize); 2], out: OutRow, epi: Epilogue<'_>,
) {
    debug_assert!(epi.residual.is_none(), "conv_dense_borders does not offset Epilogue::residual");
    let (k_total, mut stack, mut heap) = (win.rows.len() * x_axis.k * ic, [std::mem::MaybeUninit::<f32>::uninit(); 1024], Vec::new());
    let patch = if k_total <= stack.len() { stack.as_mut_ptr() as *mut f32 } else { heap.resize(k_total, 0.0); heap.as_mut_ptr() };
    for (bx0, bx1) in borders {
        for ox in bx0..bx1 {
            unsafe { std::ptr::write_bytes(patch, 0, k_total) };
            let ix_base = ox as isize * x_axis.stride as isize - x_axis.pad as isize;
            for (ky, &row_opt) in win.rows.iter().enumerate() {
                let Some(rp) = row_opt else { continue };
                for kx in 0..x_axis.k {
                    let ix = ix_base + kx as isize;
                    if ix >= 0 && (ix as usize) < win.in_w {
                        unsafe { std::ptr::copy_nonoverlapping(rp.add((ix as usize - win.x_off) * ic), patch.add((ky * x_axis.k + kx) * ic), ic) };
                    }
                }
            }
            unsafe { gemm_packed_tile(patch, k_total, w, out.ptr.add((ox - ox0) * out.stride), out.stride, 1, epi) };
        }
    }
}

/// Compute output columns `ox_range` of one dense NHWC conv row from per-`ky` input row pointers.
#[inline(never)]
pub(super) unsafe fn conv_dense_row_ptrs_xrange(
    win: RowWindow<'_>, ic: usize, w: &PackedB, x_axis: ConvAxis,
    ox_range: Range<usize>, out: OutRow, epi: Epilogue<'_>,
) {
    debug_assert!(epi.residual.is_none(), "conv_dense_row_ptrs_xrange does not offset Epilogue::residual");
    let (ox0, ox1) = (ox_range.start, ox_range.end);
    if ox0 >= ox1 { return; }
    let (ox_start, ox_end) = interior_x_bounds(ox0..ox1, win.in_w, x_axis);
    if ox_start < ox_end {
        let (mut slices, mut ns, ix0) = ([KSlice { a: std::ptr::null(), k_off: 0, k_len: 0 }; 4], 0, (ox_start * x_axis.stride - x_axis.pad) - win.x_off);
        for (ky, &row_opt) in win.rows.iter().enumerate() {
            if let Some(rp) = row_opt { slices[ns] = KSlice { a: unsafe { rp.add(ix0 * ic) }, k_off: ky * x_axis.k * ic, k_len: x_axis.k * ic }; ns += 1; }
        }
        unsafe { gemm_packed_multi_k(&slices[..ns], x_axis.stride * ic, w, out.ptr.add((ox_start - ox0) * out.stride), out.stride, ox_end - ox_start, epi) };
    }
    let borders = if ox_start < ox_end { [(ox0, ox_start), (ox_end, ox1)] } else { [(ox0, ox1), (0, 0)] };
    if borders[0].0 < borders[0].1 || borders[1].0 < borders[1].1 {
        unsafe { conv_dense_borders(win, ic, w, x_axis, ox0, borders, out, epi) };
    }
}

/// Compute one full output row `oy` of a dense NHWC convolution directly on unpacked NHWC input.
pub(super) unsafe fn conv_dense_row(
    inp: InGrid, w: &PackedB, geom: &Conv2d, oy: usize, out_w: usize, out: OutRow, epi: Epilogue<'_>,
) {
    let rows = unsafe { resolve_row_ptrs::<4>(inp.ptr, inp.hw.h, RowAddr::Linear { y_off: inp.y_off }, inp.hw.w * inp.c, geom.y, oy) };
    let win = RowWindow { rows: &rows[..geom.y.k], in_w: inp.hw.w, x_off: 0 };
    unsafe { conv_dense_row_ptrs_xrange(win, inp.c, w, geom.x, 0..out_w, out, epi) };
}

/// Scalar oracle for dense NHWC conv (full image, `in_y_offset = 0`).
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn conv_dense_nhwc_scalar(
    inp: &[f32], in_hw: Hw, ic: usize, w_oihw: &[f32], bias: Option<&[f32]>, oc: usize,
    geom: &Conv2d, out_hw: Hw, out: &mut [f32], out_stride: usize, act: Activation,
) {
    let (kh, kw) = (geom.y.k, geom.x.k);
    for oy in 0..out_hw.h {
        let iy_base = oy as isize * geom.y.stride as isize - geom.y.pad as isize;
        for ox in 0..out_hw.w {
            let (ix_base, o_base) = (ox as isize * geom.x.stride as isize - geom.x.pad as isize, (oy * out_hw.w + ox) * out_stride);
            for o in 0..oc {
                let mut acc = bias.map_or(0.0, |b| b[o]);
                for ky in 0..kh {
                    let iy = iy_base + ky as isize;
                    if iy < 0 || (iy as usize) >= in_hw.h { continue; }
                    for kx in 0..kw {
                        let ix = ix_base + kx as isize;
                        if ix < 0 || (ix as usize) >= in_hw.w { continue; }
                        let in_off = (iy as usize * in_hw.w + ix as usize) * ic;
                        for c in 0..ic { acc += inp[in_off + c] * w_oihw[((o * ic + c) * kh + ky) * kw + kx]; }
                    }
                }
                out[o_base + o] = apply_act_scalar(acc, act);
            }
        }
    }
}

// ---------- Single-Pass AVX2+FMA / NEON NHWC Depthwise Conv ----------

/// Fixed-order per-task GAP accumulator: each task writes only its disjoint `[t * c .. (t + 1) * c]`
/// slice, so the final sum is independent of which worker claimed a task. Falls back to
/// `scratch[0].gap` (zero allocation) for one task or no pool, where tasks always run sequentially on thread 0.
struct TaskGaps {
    buf: Vec<f32>,
    c: usize,
    n_tasks: usize,
    has_gap: bool,
    direct: bool,
}

/// Mutable-provenance view of [`TaskGaps`] captured by parallel worker closures.
#[derive(Clone, Copy)]
struct TaskGapView {
    base: *mut f32,
    c: usize,
    n_tasks: usize,
    has_gap: bool,
    direct: bool,
}

// SAFETY: each task `t < n_tasks` accesses only its disjoint `[t * c .. (t + 1) * c]` range,
// so concurrent workers never alias. When `direct` is true, `base` is unused and every task
// runs sequentially on thread 0 against its own `sc.gap`.
unsafe impl Send for TaskGapView {}
unsafe impl Sync for TaskGapView {}

impl TaskGaps {
    #[inline]
    fn new(has_gap: bool, parallel: bool, n_tasks: usize, c: usize, scratch: &mut [ThreadScratch]) -> Self {
        if !has_gap || n_tasks == 0 {
            return Self { buf: Vec::new(), c, n_tasks, has_gap, direct: true };
        }
        if !parallel || n_tasks <= 1 {
            scratch[0].gap.clear();
            scratch[0].gap.resize(c, 0.0);
            return Self { buf: Vec::new(), c, n_tasks, has_gap: true, direct: true };
        }
        let buf = vec![0.0f32; n_tasks.checked_mul(c).expect("GAP task buffer overflow")];
        Self { buf, c, n_tasks, has_gap: true, direct: false }
    }

    /// Take a mutable-provenance view before the task closures borrow `self`.
    #[inline]
    fn view(&mut self) -> TaskGapView {
        TaskGapView { base: self.buf.as_mut_ptr(), c: self.c, n_tasks: self.n_tasks, has_gap: self.has_gap, direct: self.direct }
    }

    #[inline(never)]
    fn reduce(self, dst: &mut [f32], scratch: &[ThreadScratch], div: Option<usize>) {
        if !self.has_gap { return; }
        dst.fill(0.0);
        if self.n_tasks == 0 { return; }
        if self.direct {
            for (d, &v) in dst.iter_mut().zip(&scratch[0].gap) { *d = v; }
        } else {
            // Fixed task order with f64 accumulation is bit-identical across thread interleavings.
            let mut acc = vec![0.0f64; self.c];
            for t in 0..self.n_tasks {
                let row = &self.buf[t * self.c..(t + 1) * self.c];
                for (a, &v) in acc.iter_mut().zip(row) { *a += f64::from(v); }
            }
            for (d, &a) in dst.iter_mut().zip(&acc) { *d = a as f32; }
        }
        if let Some(pixels) = div && pixels > 0 {
            let inv = 1.0 / pixels as f32; for d in dst { *d *= inv; }
        }
    }
}

impl TaskGapView {
    #[inline]
    fn task_ptr(&self, t: usize, sc: &mut ThreadScratch) -> Option<*mut f32> {
        if !self.has_gap {
            None
        } else if self.direct {
            Some(sc.gap.as_mut_ptr())
        } else {
            debug_assert!(t < self.n_tasks);
            // SAFETY: `t < n_tasks`, `base` carries mutable provenance from `TaskGaps::view`, and
            // this task writes only its disjoint `[t * c .. (t + 1) * c]` slice.
            Some(unsafe { self.base.add(t * self.c) })
        }
    }
}

/// Unified portable scalar oracle for one depthwise row sub-range `x_range` from explicit row pointers.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn dw_conv_row_ptrs_xrange_scalar(
    row_ptrs: &[Option<*const f32>], in_w: usize, w: &DwWeights, x_axis: ConvAxis,
    x_range: Range<usize>, out_buf: *mut f32, act: Activation, gap_acc: Option<*mut f32>,
) {
    let (c, kw, w_ptr, b_ptr) = (w.c, w.kw, w.data.as_ptr(), w.bias.as_ref().map(AlignedBuf::as_ptr));
    let x0 = x_range.start;
    for ox in x_range {
        let (ix_base, dst) = (ox as isize * x_axis.stride as isize - x_axis.pad as isize, unsafe { out_buf.add((ox - x0) * c) });
        if let Some(bp) = b_ptr { unsafe { std::ptr::copy_nonoverlapping(bp, dst, c) }; } else { unsafe { std::ptr::write_bytes(dst, 0, c) }; }
        for (ky, &rp_opt) in row_ptrs.iter().enumerate() {
            let Some(in_y) = rp_opt else { continue };
            for kx in 0..kw {
                let ix = ix_base + kx as isize;
                if ix < 0 || (ix as usize) >= in_w { continue; }
                let (src, wp) = unsafe { (in_y.add(ix as usize * c), w_ptr.add((ky * kw + kx) * c)) };
                for ch in 0..c { unsafe { *dst.add(ch) += *src.add(ch) * *wp.add(ch) }; }
            }
        }
        if act != Activation::None { for ch in 0..c { unsafe { *dst.add(ch) = apply_act_scalar(*dst.add(ch), act) }; } }
        if let Some(gp) = gap_acc { for ch in 0..c { unsafe { *gp.add(ch) += *dst.add(ch) }; } }
    }
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn dw_conv_row_xrange_scalar(
    inp: *const f32, in_hw: Hw, w: &DwWeights, geom: &Conv2d, oy: usize,
    x_range: Range<usize>, out_buf: *mut f32, act: Activation, gap_acc: Option<*mut f32>,
) {
    let rows = unsafe { resolve_row_ptrs::<7>(inp, in_hw.h, RowAddr::Linear { y_off: 0 }, in_hw.w * w.c, geom.y, oy) };
    unsafe { dw_conv_row_ptrs_xrange_scalar(&rows[..w.kh], in_hw.w, w, geom.x, x_range, out_buf, act, gap_acc) };
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn dw_row_ptrs_xrange(
    row_ptrs: &[Option<*const f32>], in_w: usize, w: &DwWeights, x_axis: ConvAxis,
    x_range: Range<usize>, out_buf: *mut f32, act: Activation, gap_acc: Option<*mut f32>,
) {
    let (x0, x1) = (x_range.start, x_range.end);
    if x0 >= x1 { return; }
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() && w.c.is_multiple_of(8) && w.c > 0 {
        let (c, kh, kw, sw, pad_left) = (w.c, w.kh, w.kw, x_axis.stride, x_axis.pad);
        let (int0, int1) = interior_x_bounds(x0..x1, in_w, x_axis);
        let (quad_end, wp, bp) = (int0 + ((int1 - int0) & !3), w.data.as_ptr(), w.bias.as_ref().map(AlignedBuf::as_ptr));
        let ran = if int0 >= quad_end {
            false
        } else if kh == 3 && kw == 3 && (sw == 1 || sw == 2) {
            let rows = [row_ptrs[0], row_ptrs[1], row_ptrs[2]];
            unsafe { if sw == 1 { avx2::dw3x3_interior::<1>(rows, wp, bp, c, pad_left, x0, int0, quad_end, out_buf); } else { avx2::dw3x3_interior::<2>(rows, wp, bp, c, pad_left, x0, int0, quad_end, out_buf); } }
            true
        } else if sw == 1 && matches!(kw, 5 | 7) && kh <= 7 && let Some(ky0) = row_ptrs.iter().take(kh).position(Option::is_some) {
            let ky1 = row_ptrs.iter().take(kh).rposition(Option::is_some).unwrap_or(ky0);
            unsafe { if kw == 7 { avx2::dw_ptrs_tile_kw::<7>(row_ptrs, ky0, ky1, wp, bp, c, pad_left, x0, int0, quad_end, out_buf); } else { avx2::dw_ptrs_tile_kw::<5>(row_ptrs, ky0, ky1, wp, bp, c, pad_left, x0, int0, quad_end, out_buf); } }
            true
        } else { false };
        if ran {
            for (bx0, bx1) in [(x0, int0), (quad_end, x1)] {
                if bx0 < bx1 { unsafe { dw_conv_row_ptrs_xrange_scalar(row_ptrs, in_w, w, x_axis, bx0..bx1, out_buf.add((bx0 - x0) * c), Activation::None, None) }; }
            }
            if act != Activation::None || gap_acc.is_some() { unsafe { avx2::apply_act_gap_row(out_buf, x1 - x0, c, act, gap_acc) }; }
            return;
        }
    }
    #[cfg(target_arch = "aarch64")]
    if w.c.is_multiple_of(4) && w.c > 0 {
        let (c, kh, kw, sw, pad_left) = (w.c, w.kh, w.kw, x_axis.stride, x_axis.pad);
        let (int0, int1) = interior_x_bounds(x0..x1, in_w, x_axis);
        let (quad_end, wp, bp) = (int0 + ((int1 - int0) & !3), w.data.as_ptr(), w.bias.as_ref().map(AlignedBuf::as_ptr));
        let ran = if int0 >= quad_end {
            false
        } else if kh == 3 && kw == 3 && (sw == 1 || sw == 2) {
            let rows = [row_ptrs[0], row_ptrs[1], row_ptrs[2]];
            unsafe { if sw == 1 { neon::dw3x3_interior::<1>(rows, wp, bp, c, pad_left, x0, int0, quad_end, out_buf); } else { neon::dw3x3_interior::<2>(rows, wp, bp, c, pad_left, x0, int0, quad_end, out_buf); } }
            true
        } else if sw == 1 && matches!(kw, 5 | 7) && kh <= 7 && let Some(ky0) = row_ptrs.iter().take(kh).position(Option::is_some) {
            let ky1 = row_ptrs.iter().take(kh).rposition(Option::is_some).unwrap_or(ky0);
            unsafe { if kw == 7 { neon::dw_ptrs_tile_kw::<7>(row_ptrs, ky0, ky1, wp, bp, c, pad_left, x0, int0, quad_end, out_buf); } else { neon::dw_ptrs_tile_kw::<5>(row_ptrs, ky0, ky1, wp, bp, c, pad_left, x0, int0, quad_end, out_buf); } }
            true
        } else { false };
        if ran {
            for (bx0, bx1) in [(x0, int0), (quad_end, x1)] {
                if bx0 < bx1 { unsafe { dw_conv_row_ptrs_xrange_scalar(row_ptrs, in_w, w, x_axis, bx0..bx1, out_buf.add((bx0 - x0) * c), Activation::None, None) }; }
            }
            if act != Activation::None || gap_acc.is_some() { unsafe { neon::apply_act_gap_row(out_buf, x1 - x0, c, act, gap_acc) }; }
            return;
        }
    }
    unsafe { dw_conv_row_ptrs_xrange_scalar(row_ptrs, in_w, w, x_axis, x0..x1, out_buf, act, gap_acc) };
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn dw_row_xrange(
    inp: *const f32, in_hw: Hw, w: &DwWeights, geom: &Conv2d, oy: usize,
    x_range: Range<usize>, out_buf: *mut f32, act: Activation, gap_acc: Option<*mut f32>,
) {
    let rows = unsafe { resolve_row_ptrs::<7>(inp, in_hw.h, RowAddr::Linear { y_off: 0 }, in_hw.w * w.c, geom.y, oy) };
    unsafe { dw_row_ptrs_xrange(&rows[..w.kh], in_hw.w, w, geom.x, x_range, out_buf, act, gap_acc) };
}

#[cfg(test)]
#[inline]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn dw3x3_row_range(
    inp: *const f32, in_hw: Hw, w: &DwWeights, sh: usize, sw: usize, oy: usize,
    x_range: Range<usize>, out_buf: *mut f32, act: Activation, gap_acc: Option<*mut f32>,
) {
    let geom = Conv2d::new(ConvAxis::new(3, sh, 1), ConvAxis::new(3, sw, 1));
    unsafe { dw_row_xrange(inp, in_hw, w, &geom, oy, x_range, out_buf, act, gap_acc) };
}

/// Run NHWC depthwise convolution `[in_h, in_w, C]` -> `[out_h, out_w, C]`, optionally accumulating GAP.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn dw_conv_nhwc(
    pool: Option<&EnginePool>, inp: &[f32], in_hw: Hw, w: &DwWeights, geom: &Conv2d,
    out: &mut [f32], act: Activation, gap_out: Option<&mut [f32]>, scratch: &mut [ThreadScratch],
) {
    let (out_hw, c) = (geom.out_hw(in_hw), w.c);
    assert!(geom.y.k == w.kh && geom.x.k == w.kw && w.kh <= 7 && inp.len() >= in_hw.area() * c && out.len() >= out_hw.area() * c);
    assert!(gap_out.as_ref().is_none_or(|g| g.len() >= c));
    let (nt, has_gap, out_addr) = (pool.map_or(1, EnginePool::num_threads), gap_out.is_some(), out.as_mut_ptr() as usize);
    let rpt = if pool.is_some() { (out_hw.h / (nt * 4)).clamp(1, 16) } else { out_hw.h.max(1) };
    let n_tasks = out_hw.h.div_ceil(rpt);
    let mut gaps = TaskGaps::new(has_gap, pool.is_some(), n_tasks, c, scratch);
    let gap_view = gaps.view();
    par_or_single_with(pool, scratch, n_tasks, |sc, t| {
        let (y0, y1, gp) = (t * rpt, ((t + 1) * rpt).min(out_hw.h), gap_view.task_ptr(t, sc));
        for oy in y0..y1 { unsafe { dw_row_xrange(inp.as_ptr(), in_hw, w, geom, oy, 0..out_hw.w, (out_addr as *mut f32).add(oy * out_hw.w * c), act, gp) }; }
    });
    if let Some(gap) = gap_out { gaps.reduce(gap, scratch, Some(out_hw.area())); }
}

#[cfg(test)]
pub(super) fn dw_conv_nhwc_scalar(
    inp: &[f32], in_hw: Hw, w: &DwWeights, geom: &Conv2d, out: &mut [f32], act: Activation, mut gap_out: Option<&mut [f32]>,
) {
    let (out_hw, c) = (geom.out_hw(in_hw), w.c);
    if let Some(g) = gap_out.as_deref_mut() { g[..c].fill(0.0); }
    let gp = gap_out.as_deref_mut().map(<[f32]>::as_mut_ptr);
    for oy in 0..out_hw.h {
        unsafe { dw_conv_row_xrange_scalar(inp.as_ptr(), in_hw, w, geom, oy, 0..out_hw.w, out.as_mut_ptr().add(oy * out_hw.w * c), act, gp) };
    }
    if let Some(g) = gap_out { let inv = 1.0 / out_hw.area() as f32; for v in &mut g[..c] { *v *= inv; } }
}

// ---------- Tile-Pipelined Fused FFN ----------

#[derive(Clone, Copy)]
pub(super) struct FfnSpec<'a> { pub pw1: &'a PackedB, pub b1: &'a [f32], pub act1: Activation, pub pw2: &'a PackedB, pub b2: &'a [f32], pub has_res: bool }

impl FfnSpec<'_> {
    #[inline]
    unsafe fn tile(&self, input: *const f32, c_in: usize, hidden: *mut f32, out: *mut f32, rm: usize, gap_acc: Option<*mut f32>) {
        unsafe {
            gemm_packed_tile(input, c_in, self.pw1, hidden, self.pw1.n, rm, Epilogue::bias_act(Some(self.b1), self.act1));
            gemm_packed_tile(hidden, self.pw1.n, self.pw2, out, self.pw2.n, rm, Epilogue { bias: Some(self.b2), residual: self.has_res.then_some((input, c_in)), act: Activation::None, gap_acc });
        }
    }
}

/// L2 cache tile budget for `dw3x3_ffn_fused` (orthogonal to thread-pool concurrency).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FfnTileBudget { FixedMc, AdaptiveL2 }

#[derive(Clone, Copy)]
enum SpatialTile { RowChunks { chunk_w: usize, rpt: usize }, RowBatches { rpt: usize } }

struct FfnTilePlan { mc_eff: usize, tiling: SpatialTile, tasks: usize }

impl FfnTilePlan {
    fn new(out_hw: Hw, c_exp: usize, budget: FfnTileBudget, parallel: bool, nt: usize) -> Self {
        let mc_eff = match budget { FfnTileBudget::FixedMc => MC, FfnTileBudget::AdaptiveL2 => ffn_mc(c_exp) };
        let tiling = if out_hw.w >= mc_eff {
            let chunk_w = (out_hw.w.div_ceil(out_hw.w.div_ceil(mc_eff)).div_ceil(12) * 12).min(mc_eff);
            let rpt = if parallel { (out_hw.h / (nt * 4)).clamp(1, 4) } else { out_hw.h.max(1) };
            SpatialTile::RowChunks { chunk_w, rpt }
        } else {
            let max_rpt = if parallel { (out_hw.h / nt).max(1) } else { out_hw.h.max(1) };
            SpatialTile::RowBatches { rpt: (mc_eff / out_hw.w.max(1)).clamp(1, max_rpt) }
        };
        let rpt = match tiling { SpatialTile::RowChunks { rpt, .. } | SpatialTile::RowBatches { rpt } => rpt };
        Self { mc_eff, tiling, tasks: out_hw.h.div_ceil(rpt) }
    }
}

#[inline] fn ffn_mc(c_exp: usize) -> usize { if c_exp >= 512 { 48 } else if c_exp >= 256 { 72 } else { MC } }

#[inline(never)]
fn prep_ffn(pool: Option<&EnginePool>, ffn: FfnSpec<'_>, c_in: usize, a_len: usize, mc_eff: usize, scratch: &mut [ThreadScratch]) {
    let (c_exp, c_out, nt) = (ffn.pw1.n, ffn.pw2.n, pool.map_or(1, EnginePool::num_threads));
    assert!(ffn.pw1.k == c_in && ffn.pw2.k == c_exp && ffn.b1.len() == c_exp && ffn.b2.len() == c_out && (!ffn.has_res || c_out == c_in));
    for s in scratch.iter_mut().take(nt) { if a_len > 0 { s.buf_a.ensure_len(a_len); } s.buf_b.ensure_len(mc_eff * c_exp); }
}

/// Tile-pipelined L2-resident fused FFN (`optional SE scale -> PW1+act1 -> PW2+ResAdd+GAP`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn ffn_fused(
    pool: Option<&EnginePool>, inp: &[f32], m: usize, c_in: usize, se_scale: Option<&[f32]>,
    ffn: FfnSpec<'_>, out: &mut [f32], gap_out: Option<&mut [f32]>, scratch: &mut [ThreadScratch],
) {
    let (mc_eff, c_out, out_addr, has_gap) = (ffn_mc(ffn.pw1.n), ffn.pw2.n, out.as_mut_ptr() as usize, gap_out.is_some());
    assert!(inp.len() >= m * c_in && out.len() >= m * c_out && se_scale.is_none_or(|s| s.len() >= c_in) && gap_out.as_ref().is_none_or(|g| g.len() >= c_out));
    prep_ffn(pool, ffn, c_in, se_scale.map_or(0, |_| mc_eff * c_in), mc_eff, scratch);
    let n_tasks = m.div_ceil(mc_eff);
    let mut gaps = TaskGaps::new(has_gap, pool.is_some(), n_tasks, c_out, scratch);
    let gap_view = gaps.view();
    par_or_single_with(pool, scratch, n_tasks, |sc, ti| {
        let (r0, rm, gap) = (ti * mc_eff, (m - ti * mc_eff).min(mc_eff), gap_view.task_ptr(ti, sc));
        let in_ptr = inp[r0 * c_in..].as_ptr();
        let x_mid = if let Some(scale) = se_scale {
            let dst = sc.buf_a.as_mut_ptr();
            for r in 0..rm {
                let (s, d) = unsafe { (std::slice::from_raw_parts(in_ptr.add(r * c_in), c_in), std::slice::from_raw_parts_mut(dst.add(r * c_in), c_in)) };
                for ((o, &v), &sv) in d.iter_mut().zip(s).zip(scale) { *o = v * sv; }
            }
            dst as *const f32
        } else { in_ptr };
        unsafe { ffn.tile(x_mid, c_in, sc.buf_b.as_mut_ptr(), (out_addr as *mut f32).add(r0 * c_out), rm, gap) };
    });
    if let Some(gap) = gap_out { gaps.reduce(gap, scratch, Some(m)); }
}

/// Fused single-pass `DW 3x3 (pad=1) -> PW1+act1 -> PW2+ResAdd+GAP` in L2 (parallel or single).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn dw3x3_ffn_fused(
    pool: Option<&EnginePool>, inp: &[f32], in_hw: Hw, dw: &DwWeights, sh: usize, sw: usize,
    ffn: FfnSpec<'_>, budget: FfnTileBudget, out: &mut [f32], gap_out: Option<&mut [f32]>, scratch: &mut [ThreadScratch],
) {
    let geom = Conv2d::new(ConvAxis::new(3, sh, 1), ConvAxis::new(3, sw, 1));
    let (out_hw, c_in, c_out, has_gap) = (geom.out_hw(in_hw), dw.c, ffn.pw2.n, gap_out.is_some());
    assert!(dw.kh == 3 && dw.kw == 3 && inp.len() >= in_hw.area() * c_in && out.len() >= out_hw.area() * c_out && gap_out.as_ref().is_none_or(|g| g.len() >= c_out));
    let nt = pool.map_or(1, EnginePool::num_threads);
    let plan = FfnTilePlan::new(out_hw, ffn.pw1.n, budget, pool.is_some(), nt);
    let out_addr = out.as_mut_ptr() as usize;
    prep_ffn(pool, ffn, c_in, plan.mc_eff * c_in, plan.mc_eff, scratch);
    let mut gaps = TaskGaps::new(has_gap, pool.is_some(), plan.tasks, c_out, scratch);
    let gap_view = gaps.view();
    par_or_single_with(pool, scratch, plan.tasks, |sc, ti| {
        let gap = gap_view.task_ptr(ti, sc);
        let (dw_buf, hidden, out_ptr) = (sc.buf_a.as_mut_ptr(), sc.buf_b.as_mut_ptr(), out_addr as *mut f32);
        match plan.tiling {
            SpatialTile::RowChunks { chunk_w, rpt } => {
                for oy in (ti * rpt)..((ti + 1) * rpt).min(out_hw.h) {
                    let (out_row, mut x0) = (unsafe { out_ptr.add(oy * out_hw.w * c_out) }, 0usize);
                    while x0 < out_hw.w {
                        let x1 = (x0 + chunk_w).min(out_hw.w);
                        unsafe { dw_row_xrange(inp.as_ptr(), in_hw, dw, &geom, oy, x0..x1, dw_buf, Activation::None, None); ffn.tile(dw_buf, c_in, hidden, out_row.add(x0 * c_out), x1 - x0, gap); }
                        x0 = x1;
                    }
                }
            }
            SpatialTile::RowBatches { rpt } => {
                let (y0, y1) = (ti * rpt, ((ti + 1) * rpt).min(out_hw.h));
                for dy in 0..(y1 - y0) { unsafe { dw_row_xrange(inp.as_ptr(), in_hw, dw, &geom, y0 + dy, 0..out_hw.w, dw_buf.add(dy * out_hw.w * c_in), Activation::None, None) }; }
                unsafe { ffn.tile(dw_buf, c_in, hidden, out_ptr.add(y0 * out_hw.w * c_out), (y1 - y0) * out_hw.w, gap) };
            }
        }
    });
    if let Some(gap) = gap_out { gaps.reduce(gap, scratch, Some(out_hw.area())); }
}

// ---------- MaxPool 2x2 s1 SAME_UPPER & AveragePool 3x2 s(3,2) ----------

#[inline(never)]
pub(super) unsafe fn maxpool2x2_same_upper_row_ext(
    row0: *const f32, row1: Option<*const f32>, w: usize, c: usize, out: OutRow, has_right_edge: bool,
) {
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() && c.is_multiple_of(8) { unsafe { avx2::maxpool2x2_row(row0, row1, w, c, out.ptr, out.stride, has_right_edge) }; return; }
    #[cfg(target_arch = "aarch64")]
    if c.is_multiple_of(4) && c > 0 { unsafe { neon::maxpool2x2_row(row0, row1, w, c, out.ptr, out.stride, has_right_edge) }; return; }
    unsafe { maxpool2x2_same_upper_row_scalar_ext(row0, row1, w, c, out, has_right_edge) };
}

#[inline(never)]
pub(super) unsafe fn maxpool2x2_same_upper_row_scalar_ext(
    row0: *const f32, row1: Option<*const f32>, w: usize, c: usize, out: OutRow, has_right_edge: bool,
) {
    let r1 = row1.unwrap_or(row0);
    for ox in 0..w {
        let (off, off_r, dst) = (ox * c, if has_right_edge || ox + 1 < w { (ox + 1) * c } else { ox * c }, unsafe { out.ptr.add(ox * out.stride) });
        for ch in 0..c { unsafe { *dst.add(ch) = (*row0.add(off + ch)).max(*row0.add(off_r + ch)).max((*r1.add(off + ch)).max(*r1.add(off_r + ch))); } }
    }
}

#[inline(never)]
pub(super) fn avgpool_3x2_nhwc(inp: &[f32], in_w: usize, c: usize, out: &mut [f32]) {
    let out_w = in_w / 2;
    assert!(in_w.checked_mul(c).is_some_and(|row| row <= inp.len() / 3) && out.len() >= out_w * c);
    let (r0, r1, r2) = (&inp[..in_w * c], &inp[in_w * c..2 * in_w * c], &inp[2 * in_w * c..3 * in_w * c]);
    for ox in 0..out_w {
        let ((i0, i1), dst) = ((2 * ox * c, (2 * ox + 1) * c), &mut out[ox * c..(ox + 1) * c]);
        for ch in 0..c { dst[ch] = (r0[i0 + ch] + r0[i1 + ch] + r1[i0 + ch] + r1[i1 + ch] + r2[i0 + ch] + r2[i1 + ch]) / 6.0; }
    }
}

// ---------- Exact Algebraic FPN GAP + Fused FPN Kernels ----------

#[inline(never)]
fn for_dw_gap_bands(len: usize, k: usize, pad: usize, f: &mut dyn FnMut(Range<usize>, Range<usize>)) {
    let pt = |i: usize| (i..i + 1, (i + pad + 1).saturating_sub(len)..(i + pad + 1).min(k));
    if len > 2 * pad {
        for i in 0..pad { let (r, kr) = pt(i); f(r, kr); }
        f(pad..len - pad, 0..k);
        for i in len - pad..len { let (r, kr) = pt(i); f(r, kr); }
    } else { for i in 0..len { let (r, kr) = pt(i); f(r, kr); } }
}

#[inline(never)]
fn sum_dw_window(dw: &DwWeights, ky_r: Range<usize>, kx_r: Range<usize>, out: &mut [f32]) {
    let (c, kw, w_data) = (dw.c, dw.kw, dw.data.as_slice());
    out.fill(0.0);
    for ky in ky_r { for kx in kx_r.clone() { for (d, &v) in out.iter_mut().zip(&w_data[(ky * kw + kx) * c..(ky * kw + kx + 1) * c]) { *d += v; } } }
}

/// Decompose `i -> (i / 2).min(c_len - 1)` over `r` into <= 3 non-empty `(coarse_range, multiplicity)` runs.
#[inline(never)]
fn coarse_runs(r: Range<usize>, c_len: usize) -> ([(Range<usize>, u32); 3], usize) {
    let (mut out, mut n) = ([(0..0, 0), (0..0, 0), (0..0, 0)], 0usize);
    if r.is_empty() || c_len == 0 { return (out, 0); }
    let (c0, c1) = ((r.start / 2).min(c_len - 1), ((r.end - 1) / 2).min(c_len - 1));
    if c0 == c1 { out[0] = (c0..c0 + 1, r.len() as u32); return (out, 1); }
    let mut push = |rng: Range<usize>, m: u32| { out[n] = (rng, m); n += 1; };
    let mid0 = if r.start & 1 == 1 { push(c0..c0 + 1, 1); c0 + 1 } else { c0 };
    let m_right = r.end - 2 * c1;
    let mid1 = if m_right == 2 { c1 + 1 } else { c1 };
    if mid0 < mid1 { push(mid0..mid1, 2); }
    if m_right != 2 { push(c1..c1 + 1, m_right as u32); }
    (out, n)
}

/// Sum NHWC rectangle `y_r x x_r` into `out[..c]` (parallel AVX2 when large, direct on thin borders).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn sum_rect_nhwc(
    pool: &EnginePool, inp: &[f32], w: usize, c: usize, y_r: Range<usize>, x_r: Range<usize>,
    out: &mut [f32], scratch: &mut [ThreadScratch],
) {
    let (bh, bw) = (y_r.len(), x_r.len());
    let par = (bh * bw >= 4096 && bh >= 4).then_some(pool);
    let nt = par.map_or(1, EnginePool::num_threads);
    let (rpt, inp_addr) = (if par.is_some() { (bh / (nt * 4)).clamp(1, 32) } else { bh.max(1) }, inp.as_ptr() as usize);
    let n_tasks = bh.div_ceil(rpt);
    let mut gaps = TaskGaps::new(true, par.is_some(), n_tasks, c, scratch);
    let gap_view = gaps.view();
    par_or_single_with(par, scratch, n_tasks, |sc, t| {
        let (y0, y1, gp) = (y_r.start + t * rpt, (y_r.start + (t + 1) * rpt).min(y_r.end), gap_view.task_ptr(t, sc));
        let Some(gp) = gp else { return };
        for iy in y0..y1 {
            let row = unsafe { std::slice::from_raw_parts((inp_addr as *const f32).add((iy * w + x_r.start) * c), bw * c) };
            #[cfg(target_arch = "x86_64")]
            if has_avx2_fma() { unsafe { avx2::add_pixels_to_acc(row.as_ptr(), bw, c, gp) }; continue; }
            #[cfg(target_arch = "aarch64")]
            if c.is_multiple_of(4) && c > 0 { unsafe { neon::add_pixels_to_acc(row.as_ptr(), bw, c, gp) }; continue; }
            // Row-level sum before adding to the task accumulator prevents multi-row f32 precision loss on large feature maps.
            for ch in 0..c { let mut s = 0.0f32; for p in 0..bw { s += row[p * c + ch]; } unsafe { *gp.add(ch) += s }; }
        }
    });
    gaps.reduce(out, scratch, None);
}

type BandSum<'a> = dyn FnMut(Range<usize>, Range<usize>, &mut [f32]) + 'a;

#[inline(never)]
fn dw_gap_bands_acc(hw: Hw, dw: &DwWeights, pad: usize, out_gap: &mut [f32], sum_band: &mut BandSum<'_>) {
    let c = dw.c;
    assert!(c <= GAP_CHANNELS && out_gap.len() >= c && hw.h > 0 && hw.w > 0);
    let (mut acc, mut w_eff, mut band) = ([0.0f32; GAP_CHANNELS], [0.0f32; GAP_CHANNELS], [0.0f32; GAP_CHANNELS]);
    for_dw_gap_bands(hw.h, dw.kh, pad, &mut |yr, kyr| {
        for_dw_gap_bands(hw.w, dw.kw, pad, &mut |xr, kxr| {
            sum_dw_window(dw, kyr.clone(), kxr, &mut w_eff[..c]);
            sum_band(yr.clone(), xr, &mut band[..c]);
            for ch in 0..c { acc[ch] += band[ch] * w_eff[ch]; }
        });
    });
    let (inv, bias) = (1.0 / hw.area() as f32, dw.bias.as_ref().map(AlignedBuf::as_slice));
    for (ch, dst) in out_gap.iter_mut().enumerate().take(c) { *dst = acc[ch] * inv + bias.map_or(0.0, |b| b[ch]); }
}

/// Exact algebraic `GAP(DW(inp))` for stride-1 zero-padded depthwise conv without materializing `DW(inp)`.
#[inline(never)]
pub(super) fn compute_dw_gap_exact(pool: &EnginePool, inp: &[f32], hw: Hw, dw: &DwWeights, pad: usize, out_gap: &mut [f32], scratch: &mut [ThreadScratch]) {
    let c = dw.c;
    assert!(inp.len() >= hw.area() * c);
    dw_gap_bands_acc(hw, dw, pad, out_gap, &mut |yr, xr, band| sum_rect_nhwc(pool, inp, hw.w, c, yr, xr, band, scratch));
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn acc_coarse_rect(pool: &EnginePool, src: &[f32], w: usize, c: usize, yr: Range<usize>, xr: Range<usize>, f: f32, band: &mut [f32], tmp: &mut [f32], scratch: &mut [ThreadScratch]) {
    sum_rect_nhwc(pool, src, w, c, yr, xr, tmp, scratch);
    for (d, &v) in band.iter_mut().zip(tmp.iter()) { *d += v * f; }
}

/// Exact algebraic `GAP(DW(p2 @ W_lat_scaled + up2(out3)))` without ever materializing `out2`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn compute_fused_lat_dw_gap_exact(
    pool: &EnginePool, p2: &[f32], fine: Hw, scaled_lat_w: &PackedB, out3: &[f32], coarse: Hw,
    dw: &DwWeights, pad: usize, out_gap: &mut [f32], scratch: &mut [ThreadScratch],
) {
    let (in_c, fpn_c) = (scaled_lat_w.k, dw.c);
    assert!(in_c <= GAP_CHANNELS && scaled_lat_w.n == fpn_c && coarse.h > 0 && coarse.w > 0);
    assert!(p2.len() >= fine.area() * in_c && out3.len() >= coarse.area() * fpn_c);
    let (mut p2_sum, mut row_o3) = ([0.0f32; GAP_CHANNELS], [0.0f32; GAP_CHANNELS]);
    dw_gap_bands_acc(fine, dw, pad, out_gap, &mut |yr, xr, band| {
        sum_rect_nhwc(pool, p2, fine.w, in_c, yr.clone(), xr.clone(), &mut p2_sum[..in_c], scratch);
        matvec_packed(&p2_sum[..in_c], scaled_lat_w, band);
        let ((y_runs, ny), (x_runs, nx)) = (coarse_runs(yr, coarse.h), coarse_runs(xr, coarse.w));
        for (cy_r, my) in &y_runs[..ny] {
            for (cx_r, mx) in &x_runs[..nx] {
                acc_coarse_rect(pool, out3, coarse.w, fpn_c, cy_r.clone(), cx_r.clone(), (my * mx) as f32, band, &mut row_o3[..fpn_c], scratch);
            }
        }
    });
}

#[inline]
unsafe fn maybe_up2_row(coarse: *const f32, fy: usize, coarse_hw: Hw, last_cy: &mut usize, fw: usize, c: usize, dst: *mut f32) {
    let cy = (fy / 2).min(coarse_hw.h - 1);
    if cy != *last_cy {
        let c_row = unsafe { coarse.add(cy * coarse_hw.w * c) };
        for fx in 0..fw { unsafe { std::ptr::copy_nonoverlapping(c_row.add((fx / 2).min(coarse_hw.w - 1) * c), dst.add(fx * c), c) }; }
        *last_cy = cy;
    }
}

#[inline(never)]
fn prep_rows_buf_a(pool: &EnginePool, scratch: &mut [ThreadScratch], h: usize, buf_a_len: usize) -> usize {
    let nt = pool.num_threads();
    for s in scratch.iter_mut().take(nt) { s.buf_a.ensure_len(buf_a_len); }
    (h / (nt * 4)).clamp(1, 8)
}

/// Fused L2-resident FPN PAN Head: runs `DW(kxk)` row-by-row into L2 scratch and feeds `PW(1x1)`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn dw_then_pw_se_fused(
    pool: &EnginePool, inp: &[f32], hw: Hw, dw: &DwWeights, pad: usize, pw: &PackedB, out: &mut [f32], scratch: &mut [ThreadScratch],
) {
    let (fpn_c, c_head, out_addr, epi) = (dw.c, pw.n, out.as_mut_ptr() as usize, Epilogue::bias_act(None, Activation::None));
    assert!(pw.k == fpn_c && dw.kh <= 7 && inp.len() >= hw.area() * fpn_c && out.len() >= hw.area() * c_head);
    let geom = Conv2d::new(ConvAxis::new(dw.kh, 1, pad), ConvAxis::new(dw.kw, 1, pad));
    let rpt = prep_rows_buf_a(pool, scratch, hw.h, hw.w * fpn_c);
    pool.par_for_with(scratch, hw.h.div_ceil(rpt), |sc, t| {
        let row_buf = sc.buf_a.as_mut_ptr();
        for oy in (t * rpt)..((t + 1) * rpt).min(hw.h) {
            unsafe {
                dw_row_xrange(inp.as_ptr(), hw, dw, &geom, oy, 0..hw.w, row_buf, Activation::None, None);
                gemm_packed_tile(row_buf, fpn_c, pw, (out_addr as *mut f32).add(oy * hw.w * c_head), c_head, hw.w, epi);
            }
        }
    });
}

/// Fused FPN Lateral + Nearest-2x Upsample Add: `out = (inp @ W) + up2(coarse)`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn lateral_se_plus_up2_fused(
    pool: &EnginePool, inp: &[f32], fine: Hw, w: &PackedB, coarse: &[f32], coarse_hw: Hw, out: &mut [f32], scratch: &mut [ThreadScratch],
) {
    let (fpn_c, in_c, coarse_addr, out_addr) = (w.n, w.k, coarse.as_ptr() as usize, out.as_mut_ptr() as usize);
    assert!(coarse_hw.h > 0 && coarse_hw.w > 0 && inp.len() >= fine.area() * in_c && coarse.len() >= coarse_hw.area() * fpn_c && out.len() >= fine.area() * fpn_c);
    let rpt = prep_rows_buf_a(pool, scratch, fine.h, fine.w * fpn_c);
    pool.par_for_with(scratch, fine.h.div_ceil(rpt), |sc, t| {
        let (up_row, mut last_cy) = (sc.buf_a.as_mut_ptr(), usize::MAX);
        for fy in (t * rpt)..((t + 1) * rpt).min(fine.h) {
            unsafe {
                maybe_up2_row(coarse_addr as *const f32, fy, coarse_hw, &mut last_cy, fine.w, fpn_c, up_row);
                gemm_packed_tile(inp.as_ptr().add(fy * fine.w * in_c), in_c, w, (out_addr as *mut f32).add(fy * fine.w * fpn_c), fpn_c, fine.w, Epilogue { residual: Some((up_row, fpn_c)), ..Epilogue::bias_act(None, Activation::None) });
            }
        }
    });
}

/// Fused rolling-ring Level-2 FPN (`lat[3] + up2(out3) -> 8-row ring -> DW -> PW_scaled -> pan2`).
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) fn fused_lat_up2_pan_head(
    pool: &EnginePool, p2: &[f32], fine: Hw, scaled_lat_w: &PackedB, out3: &[f32], coarse: Hw,
    dw: &DwWeights, pad: usize, scaled_pw: &PackedB, pan_out: &mut [f32], scratch: &mut [ThreadScratch],
) {
    if fine.h == 0 || fine.w == 0 { return; }
    let (in_c, fpn_c, c_head, kh, nt) = (scaled_lat_w.k, dw.c, scaled_pw.n, dw.kh, pool.num_threads());
    assert!(kh <= 7 && kh == 2 * pad + 1 && dw.kw == 2 * pad + 1 && scaled_lat_w.n == fpn_c && scaled_pw.k == fpn_c && coarse.h > 0 && coarse.w > 0);
    assert!(p2.len() >= fine.area() * in_c && out3.len() >= coarse.area() * fpn_c && pan_out.len() >= fine.area() * c_head);
    for s in scratch.iter_mut().take(nt) { s.buf_a.ensure_len(fine.w * fpn_c); s.buf_b.ensure_len(8 * fine.w * fpn_c); s.buf_c.ensure_len(fine.w * fpn_c); }
    let (y_axis, x_axis) = (ConvAxis::new(kh, 1, pad), ConvAxis::new(dw.kw, 1, pad));
    let (p2_addr, o3_addr, pan_addr, strip_h, epi_pw) = (p2.as_ptr() as usize, out3.as_ptr() as usize, pan_out.as_mut_ptr() as usize, fine.h.div_ceil(nt).clamp(16, 64), Epilogue::bias_act(None, Activation::None));
    pool.par_for_with(scratch, fine.h.div_ceil(strip_h), |sc, si| {
        let (y0, y1) = (si * strip_h, ((si + 1) * strip_h).min(fine.h));
        let (up_row, ring, dw_row, mut next_iy, mut last_cy) = (sc.buf_a.as_mut_ptr(), sc.buf_b.as_mut_ptr(), sc.buf_c.as_mut_ptr(), y0.saturating_sub(pad), usize::MAX);
        for oy in y0..y1 {
            while next_iy < (oy + pad + 1).min(fine.h) {
                unsafe {
                    maybe_up2_row(o3_addr as *const f32, next_iy, coarse, &mut last_cy, fine.w, fpn_c, up_row);
                    gemm_packed_tile((p2_addr as *const f32).add(next_iy * fine.w * in_c), in_c, scaled_lat_w, ring.add((next_iy & 7) * fine.w * fpn_c), fpn_c, fine.w, Epilogue { residual: Some((up_row, fpn_c)), ..epi_pw });
                }
                next_iy += 1;
            }
            let rptrs = unsafe { resolve_row_ptrs::<7>(ring, fine.h, RowAddr::Ring { mask: 7 }, fine.w * fpn_c, y_axis, oy) };
            unsafe { dw_row_ptrs_xrange(&rptrs[..kh], fine.w, dw, x_axis, 0..fine.w, dw_row, Activation::None, None); gemm_packed_tile(dw_row, fpn_c, scaled_pw, (pan_addr as *mut f32).add(oy * fine.w * c_head), c_head, fine.w, epi_pw); }
        }
    });
}

// ---------- Fused Dual-ConvTranspose 2x2 s2 (DB Head) ----------

/// Prepacked weights for `ConvTranspose(2x2, s2)` pair (`x -> ReLU(ct1) -> Sigmoid(ct2) -> 4x4 prob`).
pub(super) struct DualConvTranspose {
    pub c_head: usize, pub ct1_w: PackedB, pub ct1_b4: AlignedBuf, pub ct2_w: PackedB,
    #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))] pub ct2_w_rm: AlignedBuf,
    pub ct2_b4: [f32; 4],
}

impl DualConvTranspose {
    #[inline(never)]
    pub fn new(w1: &[f32], b1: &[f32], w2: &[f32], b2: f32, c_head: usize) -> Self {
        let (n1, mut mat1) = (4 * c_head, vec![0.0f32; 4 * c_head * c_head]);
        for (w_ic, m_ic) in w1.chunks_exact(n1).take(c_head).zip(mat1.chunks_exact_mut(n1)) {
            for (oc, q4) in w_ic.as_chunks::<4>().0.iter().enumerate() { for (q, &v) in q4.iter().enumerate() { m_ic[q * c_head + oc] = v; } }
        }
        let (ct1_w, mut ct1_b4) = (PackedB::from_matmul_kn(&mat1, c_head, n1, PanelWidth::auto_kn(c_head, n1)), AlignedBuf::zeroed(n1));
        for dst in ct1_b4.as_mut_slice().chunks_exact_mut(c_head) { dst.copy_from_slice(b1); }
        let (w2, ct2_w) = (&w2[..n1], PackedB::from_matmul_kn(&w2[..n1], c_head, 4, PanelWidth::N16));
        #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))]
        let ct2_w_rm = {
            let mut tr = AlignedBuf::zeroed(n1);
            let out = tr.as_mut_slice();
            for (ic, q4) in w2.as_chunks::<4>().0.iter().enumerate() { for (q, &v) in q4.iter().enumerate() { out[q * c_head + ic] = v; } }
            tr
        };
        let _ = w2;
        Self { c_head, ct1_w, ct1_b4, ct2_w, #[cfg(any(target_arch = "x86_64", target_arch = "aarch64"))] ct2_w_rm, ct2_b4: [b2; 4] }
    }

    #[inline(never)]
    unsafe fn scatter_4x4(out4_buf: *const f32, w4: usize, rows: [*mut f32; 4]) {
        for ox in 0..w4 {
            let (p, x) = (unsafe { out4_buf.add(ox * 16) }, 4 * ox);
            for qy in 0..2 { for qx in 0..2 { let qp = unsafe { p.add((qy * 2 + qx) * 4) }; for dy in 0..2 { unsafe { std::ptr::copy_nonoverlapping(qp.add(dy * 2), rows[2 * qy + dy].add(x + 2 * qx), 2) }; } } }
        }
    }

    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn run_row(&self, in_row: *const f32, w4: usize, oy: usize, prob_w: usize, prob: *mut f32, mid_buf: *mut f32, out4_buf: *mut f32) {
        let (c, rows): (_, [*mut f32; 4]) = (self.c_head, std::array::from_fn(|r| unsafe { prob.add((4 * oy + r) * prob_w) }));
        unsafe { gemm_packed_tile(in_row, c, &self.ct1_w, mid_buf, 4 * c, w4, Epilogue::bias_act(Some(self.ct1_b4.as_slice()), Activation::Relu)) };
        #[cfg(target_arch = "x86_64")]
        if has_avx2_fma() && c.is_multiple_of(8) && c > 0 { unsafe { avx2::ct2_sigmoid_scatter(mid_buf, self.ct2_w_rm.as_ptr(), self.ct2_b4[0], c, w4, rows) }; return; }
        #[cfg(target_arch = "aarch64")]
        if c.is_multiple_of(4) && c > 0 { unsafe { neon::ct2_sigmoid_scatter(mid_buf, self.ct2_w_rm.as_ptr(), self.ct2_b4[0], c, w4, rows) }; return; }
        unsafe { gemm_packed_tile(mid_buf, c, &self.ct2_w, out4_buf, 4, w4 * 4, Epilogue::bias_act(Some(&self.ct2_b4), Activation::Sigmoid)); Self::scatter_4x4(out4_buf, w4, rows); }
    }

    #[cfg(test)]
    #[allow(clippy::too_many_arguments)]
    pub unsafe fn run_row_scalar(&self, in_row: *const f32, w4: usize, oy: usize, prob_w: usize, prob: *mut f32, mid_buf: *mut f32, out4_buf: *mut f32) {
        let (c, rows): (_, [*mut f32; 4]) = (self.c_head, std::array::from_fn(|r| unsafe { prob.add((4 * oy + r) * prob_w) }));
        unsafe {
            super::gemm::gemm_packed_tile_scalar(in_row, c, &self.ct1_w, mid_buf, 4 * c, w4, Epilogue::bias_act(Some(self.ct1_b4.as_slice()), Activation::Relu));
            super::gemm::gemm_packed_tile_scalar(mid_buf, c, &self.ct2_w, out4_buf, 4, w4 * 4, Epilogue::bias_act(Some(&self.ct2_b4), Activation::Sigmoid));
            Self::scatter_4x4(out4_buf, w4, rows);
        }
    }
}

// ---------- LayerNorm & SVTR Multi-Head Attention ----------

#[inline(never)]
pub(super) fn layernorm_rows(inp: &[f32], rows: usize, d: usize, gamma: &[f32], beta: &[f32], eps: f32, out: &mut [f32]) {
    assert!(d > 0 && gamma.len() >= d && beta.len() >= d && inp.len() >= rows * d && out.len() >= rows * d);
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() && d.is_multiple_of(8) { unsafe { avx2::layernorm_rows(inp, rows, d, gamma, beta, eps, out) }; return; }
    #[cfg(target_arch = "aarch64")]
    { unsafe { neon::layernorm_rows(inp, rows, d, gamma, beta, eps, out) } }
    #[cfg(not(target_arch = "aarch64"))]
    layernorm_rows_scalar(inp, rows, d, gamma, beta, eps, out);
}

#[cfg(any(test, not(target_arch = "aarch64")))]
#[inline(never)]
pub(super) fn layernorm_rows_scalar(inp: &[f32], rows: usize, d: usize, gamma: &[f32], beta: &[f32], eps: f32, out: &mut [f32]) {
    let inv_d = 1.0f32 / d as f32;
    for r in 0..rows {
        let (src, dst) = (&inp[r * d..(r + 1) * d], &mut out[r * d..(r + 1) * d]);
        let mean = src.iter().copied().sum::<f32>() * inv_d;
        let inv_std = 1.0 / (src.iter().map(|&v| (v - mean) * (v - mean)).sum::<f32>() * inv_d + eps).sqrt();
        for i in 0..d { dst[i] = (src[i] - mean) * inv_std * gamma[i] + beta[i]; }
    }
}

#[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn gather_qkv_head<'a>(qkv_b: *const f32, t_len: usize, c: usize, h: usize, head_dim: usize, d_pad: usize, scale: f32, scratch_buf: *mut f32) -> (*const f32, *const f32, *const f32, &'a mut [f32]) {
    let (qh, kh, vh) = unsafe { (scratch_buf, scratch_buf.add(t_len * d_pad), scratch_buf.add(2 * t_len * d_pad)) };
    let (scores, pad) = (unsafe { std::slice::from_raw_parts_mut(scratch_buf.add(3 * t_len * d_pad), 4 * t_len) }, d_pad - head_dim);
    for t in 0..t_len {
        unsafe {
            let (tok, qd, kd, vd) = (qkv_b.add(t * 3 * c + h * head_dim), qh.add(t * d_pad), kh.add(t * d_pad), vh.add(t * d_pad));
            for i in 0..head_dim { *qd.add(i) = *tok.add(i) * scale; }
            std::ptr::copy_nonoverlapping(tok.add(c), kd, head_dim);
            std::ptr::copy_nonoverlapping(tok.add(2 * c), vd, head_dim);
            if pad > 0 { for p in [qd, kd, vd] { std::ptr::write_bytes(p.add(head_dim), 0, pad); } }
        }
    }
    (qh, kh, vh, scores)
}

#[cold] #[inline(never)]
#[allow(clippy::too_many_arguments)]
unsafe fn svtr_mha_head_scalar(qh: *const f32, kh: *const f32, vh: *const f32, t_len: usize, head_dim: usize, d_pad: usize, scores: &mut [f32], out_b: *mut f32, c: usize, h: usize) {
    for t1 in 0..t_len {
        let (qp, dst) = unsafe { (qh.add(t1 * d_pad), out_b.add(t1 * c + h * head_dim)) };
        for (t2, sc) in scores.iter_mut().enumerate().take(t_len) {
            let kp = unsafe { kh.add(t2 * d_pad) };
            *sc = (0..head_dim).map(|i| unsafe { *qp.add(i) * *kp.add(i) }).sum();
        }
        softmax_inplace(&mut scores[..t_len]);
        unsafe { std::ptr::write_bytes(dst, 0, head_dim) };
        for (t2, &w) in scores.iter().enumerate().take(t_len) {
            let vp = unsafe { vh.add(t2 * d_pad) };
            for i in 0..head_dim { unsafe { *dst.add(i) += w * *vp.add(i) }; }
        }
    }
}

/// Gather `Q*scale`, `K`, `V` for head `h` into `[T, d_pad]` inside `scratch_buf` and compute attention into `out_b`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn svtr_mha_head_from_qkv(qkv_b: *const f32, t_len: usize, c: usize, h: usize, head_dim: usize, d_pad: usize, scale: f32, scratch_buf: *mut f32, out_b: *mut f32) {
    let (qh, kh, vh, scores) = unsafe { gather_qkv_head(qkv_b, t_len, c, h, head_dim, d_pad, scale, scratch_buf) };
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() && d_pad == 16 { unsafe { avx2::svtr_mha_head_d16(qh, kh, vh, t_len, head_dim, scores, out_b, c, h) }; return; }
    #[cfg(target_arch = "aarch64")]
    if d_pad.is_multiple_of(4) && d_pad > 0 { unsafe { neon::svtr_mha_head(qh, kh, vh, t_len, head_dim, d_pad, scores, out_b, c, h) }; return; }
    unsafe { svtr_mha_head_scalar(qh, kh, vh, t_len, head_dim, d_pad, scores, out_b, c, h) };
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn svtr_mha_head_from_qkv_scalar(qkv_b: *const f32, t_len: usize, c: usize, h: usize, head_dim: usize, d_pad: usize, scale: f32, scratch_buf: *mut f32, out_b: *mut f32) {
    let (qh, kh, vh, scores) = unsafe { gather_qkv_head(qkv_b, t_len, c, h, head_dim, d_pad, scale, scratch_buf) };
    unsafe { svtr_mha_head_scalar(qh, kh, vh, t_len, head_dim, d_pad, scores, out_b, c, h) };
}

// ---------- x86_64 AVX2+FMA Kernels ----------

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use std::arch::x86_64::*;

    use super::{apply_act_scalar, Activation};
    use crate::native::gemm::apply_act_avx2;
    use crate::native::math::{avx2_sigmoid_ps, hsum256_ps, softmax_inplace_avx2};

    #[inline] #[target_feature(enable = "avx2")]
    unsafe fn load_bias(b_ptr: Option<*const f32>, ch: usize) -> __m256 {
        b_ptr.map_or_else(|| _mm256_setzero_ps(), |bp| unsafe { _mm256_loadu_ps(bp.add(ch)) })
    }

    #[inline] #[target_feature(enable = "avx2")]
    unsafe fn hsum4_ps(a0: __m256, a1: __m256, a2: __m256, a3: __m256) -> __m128 {
        let s = _mm256_hadd_ps(_mm256_hadd_ps(a0, a1), _mm256_hadd_ps(a2, a3));
        _mm_add_ps(_mm256_castps256_ps128(s), _mm256_extractf128_ps(s, 1))
    }

    #[inline(never)] #[target_feature(enable = "avx2")]
    pub(super) unsafe fn add_pixels_to_acc(pixels: *const f32, n_px: usize, c: usize, acc: *mut f32) {
        let mut ch = 0usize;
        while ch + 8 <= c {
            let (mut s, mut p) = (_mm256_setzero_ps(), unsafe { pixels.add(ch) });
            for _ in 0..n_px { s = _mm256_add_ps(s, unsafe { _mm256_loadu_ps(p) }); p = p.wrapping_add(c); }
            unsafe { _mm256_storeu_ps(acc.add(ch), _mm256_add_ps(_mm256_loadu_ps(acc.add(ch)), s)) };
            ch += 8;
        }
        while ch < c {
            let mut s = 0.0f32;
            for px in 0..n_px { s += unsafe { *pixels.add(px * c + ch) }; }
            unsafe { *acc.add(ch) += s };
            ch += 1;
        }
    }

    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    pub(super) unsafe fn apply_act_gap_row(out_buf: *mut f32, n_px: usize, c: usize, act: Activation, gap_acc: Option<*mut f32>) {
        if act != Activation::None {
            let (total, mut i) = (n_px * c, 0usize);
            while i + 8 <= total { unsafe { _mm256_storeu_ps(out_buf.add(i), apply_act_avx2(_mm256_loadu_ps(out_buf.add(i)), act)) }; i += 8; }
            while i < total { unsafe { *out_buf.add(i) = apply_act_scalar(*out_buf.add(i), act) }; i += 1; }
        }
        if let Some(gp) = gap_acc { unsafe { add_pixels_to_acc(out_buf, n_px, c, gp) }; }
    }

    macro_rules! accum_dw3x3_quad {
        ($sw:expr, $c:expr, $p:expr, $w:expr, $a:ident) => {{
            let (p, [wa, wb, wc]) = ($p, $w);
            if $sw == 1 {
                for i in 0..6 {
                    let v = unsafe { _mm256_loadu_ps(p.add(i * $c)) };
                    if i >= 2 { $a[i - 2] = _mm256_fmadd_ps(v, wc, $a[i - 2]); }
                    if (1..5).contains(&i) { $a[i - 1] = _mm256_fmadd_ps(v, wb, $a[i - 1]); }
                    if i < 4 { $a[i] = _mm256_fmadd_ps(v, wa, $a[i]); }
                }
            } else {
                for q in 0..4 {
                    let x = unsafe { _mm256_loadu_ps(p.add(2 * q * $c)) };
                    if q > 0 { $a[q - 1] = _mm256_fmadd_ps(x, wc, $a[q - 1]); }
                    $a[q] = _mm256_fmadd_ps(x, wa, $a[q]);
                    $a[q] = _mm256_fmadd_ps(unsafe { _mm256_loadu_ps(p.add((2 * q + 1) * $c)) }, wb, $a[q]);
                }
                $a[3] = _mm256_fmadd_ps(unsafe { _mm256_loadu_ps(p.add(8 * $c)) }, wc, $a[3]);
            }
        }};
    }

    #[cold] #[inline(never)] #[target_feature(enable = "avx2,fma")]
    #[allow(clippy::too_many_arguments)]
    unsafe fn dw3x3_edge(rows: &[Option<*const f32>; 3], w_ptr: *const f32, b_ptr: Option<*const f32>, sw: usize, c: usize, n_quads: usize, in_off0: usize, out_off0: usize, in_step: usize, out_step: usize, out_buf: *mut f32) {
        for ch in (0..c).step_by(8) {
            let (bvec, mut dst) = (unsafe { load_bias(b_ptr, ch) }, unsafe { out_buf.add(out_off0 + ch) });
            for q in 0..n_quads {
                let mut a = [bvec; 4];
                for (ky, &rp_opt) in rows.iter().enumerate() {
                    let Some(rp) = rp_opt else { continue };
                    let (p, wk) = (unsafe { rp.add(in_off0 + q * in_step + ch) }, unsafe { w_ptr.add(ky * 3 * c + ch) });
                    let w = unsafe { [_mm256_loadu_ps(wk), _mm256_loadu_ps(wk.add(c)), _mm256_loadu_ps(wk.add(2 * c))] };
                    if sw == 1 { accum_dw3x3_quad!(1, c, p, w, a); } else { accum_dw3x3_quad!(2, c, p, w, a); }
                }
                for (j, &v) in a.iter().enumerate() { unsafe { _mm256_storeu_ps(dst.add(j * c), v) }; }
                dst = dst.wrapping_add(out_step);
            }
        }
    }

    /// Single-pass 3x3 AVX2+FMA interior depthwise kernel (`SW` in `{1, 2}`): 9 weights + 4 accs + 1 input = 14 YMMs.
    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn dw3x3_interior<const SW: usize>(rows: [Option<*const f32>; 3], w_ptr: *const f32, b_ptr: Option<*const f32>, c: usize, pad_left: usize, x0: usize, int0: usize, quad_end: usize, out_buf: *mut f32) {
        let (in_step, out_step, mut tx0) = (4 * SW * c, 4 * c, int0);
        while tx0 < quad_end {
            let tx1 = (tx0 + 64).min(quad_end);
            let (n_quads, in_off0, out_off0) = ((tx1 - tx0) / 4, (tx0 * SW - pad_left) * c, (tx0 - x0) * c);
            if let [Some(r0), Some(r1), Some(r2)] = rows {
                for ch in (0..c).step_by(8) {
                    let bvec = unsafe { load_bias(b_ptr, ch) };
                    let w: [[__m256; 3]; 3] = std::array::from_fn(|ky| std::array::from_fn(|kx| unsafe { _mm256_loadu_ps(w_ptr.add((ky * 3 + kx) * c + ch)) }));
                    let (mut p0, mut p1, mut p2, mut dst) = unsafe { (r0.add(in_off0 + ch), r1.add(in_off0 + ch), r2.add(in_off0 + ch), out_buf.add(out_off0 + ch)) };
                    for _ in 0..n_quads {
                        let mut a = [bvec; 4];
                        accum_dw3x3_quad!(SW, c, p0, w[0], a); accum_dw3x3_quad!(SW, c, p1, w[1], a); accum_dw3x3_quad!(SW, c, p2, w[2], a);
                        for (q, &v) in a.iter().enumerate() { unsafe { _mm256_storeu_ps(dst.add(q * c), v) }; }
                        p0 = p0.wrapping_add(in_step); p1 = p1.wrapping_add(in_step); p2 = p2.wrapping_add(in_step); dst = dst.wrapping_add(out_step);
                    }
                }
            } else {
                unsafe { dw3x3_edge(&rows, w_ptr, b_ptr, SW, c, n_quads, in_off0, out_off0, in_step, out_step, out_buf) };
            }
            tx0 = tx1;
        }
    }

    /// Sliding-register AVX2+FMA `5x5`/`7x7`/`1x5`/`1x7` depthwise kernel (`KW <= 7` weights + 4 inputs + 4 accs <= 15 YMMs).
    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn dw_ptrs_tile_kw<const KW: usize>(row_ptrs: &[Option<*const f32>], ky_first: usize, ky_last: usize, w_ptr: *const f32, b_ptr: Option<*const f32>, c: usize, pad_left: usize, x0: usize, int0: usize, quad_end: usize, out_buf: *mut f32) {
        #[repr(C, align(32))] struct DwStripAcc([f32; 64 * 8]);
        let mut strip = std::mem::MaybeUninit::<DwStripAcc>::uninit();
        let (acc_base, mut tx0) = (strip.as_mut_ptr() as *mut f32, int0);
        while tx0 < quad_end {
            let tx1 = (tx0 + 64).min(quad_end);
            let (tile_w, ix_tile) = (tx1 - tx0, tx0 - pad_left);
            for ch in (0..c).step_by(8) {
                let (bvec, out_base) = (unsafe { load_bias(b_ptr, ch) }, unsafe { out_buf.add((tx0 - x0) * c + ch) });
                for dx in 0..tile_w { unsafe { _mm256_store_ps(acc_base.add(dx * 8), bvec) }; }
                for (ky, &rp_opt) in row_ptrs.iter().enumerate().take(ky_last + 1).skip(ky_first) {
                    let Some(rp) = rp_opt else { continue };
                    let (in_row, w_ky) = unsafe { (rp.add(ix_tile * c + ch), w_ptr.add(ky * KW * c + ch)) };
                    let (dst_base, dst_stride) = if ky == ky_last { (out_base, c) } else { (acc_base, 8) };
                    let w: [__m256; KW] = std::array::from_fn(|k| unsafe { _mm256_loadu_ps(w_ky.add(k * c)) });
                    for dx in (0..tile_w).step_by(4) {
                        let mut a: [__m256; 4] = std::array::from_fn(|i| unsafe { _mm256_load_ps(acc_base.add((dx + i) * 8)) });
                        let p = unsafe { in_row.add(dx * c) };
                        let mut x: [__m256; 4] = std::array::from_fn(|i| unsafe { _mm256_loadu_ps(p.add(i * c)) });
                        for (kx, &wk) in w.iter().enumerate() {
                            if kx > 0 { x[(kx - 1) & 3] = unsafe { _mm256_loadu_ps(p.add((kx + 3) * c)) }; }
                            for i in 0..4 { a[i] = _mm256_fmadd_ps(x[(kx + i) & 3], wk, a[i]); }
                        }
                        for (i, &v) in a.iter().enumerate() { unsafe { _mm256_storeu_ps(dst_base.add((dx + i) * dst_stride), v) }; }
                    }
                }
            }
            tx0 = tx1;
        }
    }

    #[inline(never)] #[target_feature(enable = "avx2")]
    pub(super) unsafe fn maxpool2x2_row(row0: *const f32, row1: Option<*const f32>, w: usize, c: usize, out_row: *mut f32, out_stride: usize, has_right_edge: bool) {
        let r1 = row1.unwrap_or(row0);
        for ox in 0..w {
            let (off, off_r, dst) = (ox * c, if has_right_edge || ox + 1 < w { (ox + 1) * c } else { ox * c }, unsafe { out_row.add(ox * out_stride) });
            for ch in (0..c).step_by(8) {
                unsafe {
                    let m0 = _mm256_max_ps(_mm256_loadu_ps(row0.add(off + ch)), _mm256_loadu_ps(row0.add(off_r + ch)));
                    let m1 = _mm256_max_ps(_mm256_loadu_ps(r1.add(off + ch)), _mm256_loadu_ps(r1.add(off_r + ch)));
                    _mm256_storeu_ps(dst.add(ch), _mm256_max_ps(m0, m1));
                }
            }
        }
    }

    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    unsafe fn sigmoid_store_row(src: *const f32, dst: *mut f32, n8: usize, vb2: __m256) {
        for x in (0..n8).step_by(8) { unsafe { _mm256_storeu_ps(dst.add(x), avx2_sigmoid_ps(_mm256_add_ps(_mm256_load_ps(src.add(x)), vb2))) }; }
    }

    /// Unified AVX2+FMA `DualConvTranspose` CT2: 4x4 dot products + vectorized `avx2_sigmoid_ps` store.
    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    pub(super) unsafe fn ct2_sigmoid_scatter(mid_buf: *const f32, w_rm: *const f32, b2: f32, c: usize, w4: usize, r: [*mut f32; 4]) {
        #[repr(C, align(32))] struct Ct2Chunk([[f32; 128]; 4]);
        let mut tmp = std::mem::MaybeUninit::<Ct2Chunk>::uninit();
        let (base, vb2) = (tmp.as_mut_ptr() as *mut f32, _mm256_set1_ps(b2));
        let (l, wp): ([*mut f32; 4], [*const f32; 4]) = (std::array::from_fn(|q| unsafe { base.add(q * 128) }), std::array::from_fn(|q| unsafe { w_rm.add(q * c) }));
        let dot_pair = |pa: *const f32, pb: *const f32| -> (__m128, __m128) {
            let (mut a, mut b) = ([_mm256_setzero_ps(); 4], [_mm256_setzero_ps(); 4]);
            for ch in (0..c).step_by(8) {
                unsafe {
                    let (xa, xb) = (_mm256_loadu_ps(pa.add(ch)), _mm256_loadu_ps(pb.add(ch)));
                    for q in 0..4 { let wq = _mm256_loadu_ps(wp[q].add(ch)); a[q] = _mm256_fmadd_ps(xa, wq, a[q]); b[q] = _mm256_fmadd_ps(xb, wq, b[q]); }
                }
            }
            let (va, vb) = unsafe { (hsum4_ps(a[0], a[1], a[2], a[3]), hsum4_ps(b[0], b[1], b[2], b[3])) };
            (_mm_movelh_ps(va, vb), _mm_movehl_ps(vb, va))
        };
        let mut ox = 0usize;
        while ox < w4 {
            let (n_ox, x0) = ((w4 - ox).min(32), 4 * ox);
            if c == 16 {
                // Pin all 8 weight vectors (4 outputs x 16 channels) in YMMs outside `for dx`.
                let w: [[__m256; 2]; 4] = std::array::from_fn(|q| unsafe { [_mm256_loadu_ps(wp[q]), _mm256_loadu_ps(wp[q].add(8))] });
                let dot1 = |p: *const f32| -> __m128 {
                    let (x0, x1) = unsafe { (_mm256_loadu_ps(p), _mm256_loadu_ps(p.add(8))) };
                    unsafe { hsum4_ps(_mm256_fmadd_ps(x1, w[0][1], _mm256_mul_ps(x0, w[0][0])), _mm256_fmadd_ps(x1, w[1][1], _mm256_mul_ps(x0, w[1][0])), _mm256_fmadd_ps(x1, w[2][1], _mm256_mul_ps(x0, w[2][0])), _mm256_fmadd_ps(x1, w[3][1], _mm256_mul_ps(x0, w[3][0]))) }
                };
                for dx in 0..n_ox {
                    let p = unsafe { mid_buf.add((ox + dx) * 64) };
                    let (va, vb, vc, vd) = (dot1(p), dot1(unsafe { p.add(16) }), dot1(unsafe { p.add(32) }), dot1(unsafe { p.add(48) }));
                    for (q, v) in [_mm_movelh_ps(va, vb), _mm_movehl_ps(vb, va), _mm_movelh_ps(vc, vd), _mm_movehl_ps(vd, vc)].into_iter().enumerate() {
                        unsafe { _mm_storeu_ps(l[q].add(4 * dx), v) };
                    }
                }
            } else {
                for dx in 0..n_ox {
                    let p = unsafe { mid_buf.add((ox + dx) * 4 * c) };
                    let ((t0, b0), (t1, b1)) = (dot_pair(p, unsafe { p.add(c) }), dot_pair(unsafe { p.add(2 * c) }, unsafe { p.add(3 * c) }));
                    for (q, v) in [t0, b0, t1, b1].into_iter().enumerate() { unsafe { _mm_storeu_ps(l[q].add(4 * dx), v) }; }
                }
            }
            let (n_px, n8) = (n_ox * 4, (n_ox * 4) & !7);
            for q in 0..4 { unsafe { sigmoid_store_row(l[q], r[q].add(x0), n8, vb2) }; }
            if n8 < n_px {
                for pair in [0, 2] {
                    unsafe {
                        let v = avx2_sigmoid_ps(_mm256_add_ps(_mm256_insertf128_ps(_mm256_castps128_ps256(_mm_load_ps(l[pair].add(n8))), _mm_load_ps(l[pair + 1].add(n8)), 1), vb2));
                        _mm_storeu_ps(r[pair].add(x0 + n8), _mm256_castps256_ps128(v));
                        _mm_storeu_ps(r[pair + 1].add(x0 + n8), _mm256_extractf128_ps(v, 1));
                    }
                }
            }
            ox += n_ox;
        }
    }

    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    pub(super) unsafe fn layernorm_rows(inp: &[f32], rows: usize, d: usize, gamma: &[f32], beta: &[f32], eps: f32, out: &mut [f32]) {
        let (inv_d, gp, bp) = (1.0f32 / d as f32, gamma.as_ptr(), beta.as_ptr());
        for r in 0..rows {
            let (src, dst, mut vsum) = (unsafe { inp.as_ptr().add(r * d) }, unsafe { out.as_mut_ptr().add(r * d) }, _mm256_setzero_ps());
            for i in (0..d).step_by(8) { vsum = _mm256_add_ps(vsum, unsafe { _mm256_loadu_ps(src.add(i)) }); }
            let (vmean, mut vvar) = (_mm256_set1_ps(unsafe { hsum256_ps(vsum) } * inv_d), _mm256_setzero_ps());
            for i in (0..d).step_by(8) { let diff = _mm256_sub_ps(unsafe { _mm256_loadu_ps(src.add(i)) }, vmean); vvar = _mm256_fmadd_ps(diff, diff, vvar); }
            let vinv = _mm256_set1_ps(1.0 / (unsafe { hsum256_ps(vvar) } * inv_d + eps).sqrt());
            for i in (0..d).step_by(8) {
                let norm = _mm256_mul_ps(_mm256_sub_ps(unsafe { _mm256_loadu_ps(src.add(i)) }, vmean), vinv);
                unsafe { _mm256_storeu_ps(dst.add(i), _mm256_fmadd_ps(norm, _mm256_loadu_ps(gp.add(i)), _mm256_loadu_ps(bp.add(i)))) };
            }
        }
    }

    /// Fast path for `d_pad == 16` (`PP-OCRv6_small_rec` `head_dim = 15`): 4-way blocked `Q*K^T` + 4-row `P*V`.
    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn svtr_mha_head_d16(qh: *const f32, kh: *const f32, vh: *const f32, t_len: usize, head_dim: usize, scores: &mut [f32], out_b: *mut f32, c: usize, h: usize) {
        let compute_row_scores = |qp: *const f32, dst: &mut [f32]| {
            let (q0, q1, sp) = unsafe { (_mm256_loadu_ps(qp), _mm256_loadu_ps(qp.add(8)), dst.as_mut_ptr()) };
            let dot = |t: usize| unsafe { let kp = kh.add(t * 16); _mm256_fmadd_ps(q1, _mm256_loadu_ps(kp.add(8)), _mm256_mul_ps(q0, _mm256_loadu_ps(kp))) };
            let mut t2 = 0usize;
            while t2 + 4 <= t_len { unsafe { _mm_storeu_ps(sp.add(t2), hsum4_ps(dot(t2), dot(t2 + 1), dot(t2 + 2), dot(t2 + 3))) }; t2 += 4; }
            while t2 < t_len { dst[t2] = unsafe { hsum256_ps(dot(t2)) }; t2 += 1; }
            if t_len > 0 { unsafe { softmax_inplace_avx2(&mut dst[..t_len]) }; }
        };
        let (mut tmp, mut t1) = ([0.0f32; 16], 0usize);
        while t1 < t_len {
            let rows = (t_len - t1).min(4);
            for dr in 0..rows { compute_row_scores(unsafe { qh.add((t1 + dr) * 16) }, &mut scores[dr * t_len..(dr + 1) * t_len]); }
            let (mut al, mut ah, sp) = ([_mm256_setzero_ps(); 4], [_mm256_setzero_ps(); 4], scores.as_ptr());
            for t2 in 0..t_len {
                unsafe {
                    let (vl, vh_v) = (_mm256_loadu_ps(vh.add(t2 * 16)), _mm256_loadu_ps(vh.add(t2 * 16 + 8)));
                    for dr in 0..rows { let w = _mm256_broadcast_ss(&*sp.add(dr * t_len + t2)); al[dr] = _mm256_fmadd_ps(w, vl, al[dr]); ah[dr] = _mm256_fmadd_ps(w, vh_v, ah[dr]); }
                }
            }
            for dr in 0..rows { unsafe { _mm256_storeu_ps(tmp.as_mut_ptr(), al[dr]); _mm256_storeu_ps(tmp.as_mut_ptr().add(8), ah[dr]); std::ptr::copy_nonoverlapping(tmp.as_ptr(), out_b.add((t1 + dr) * c + h * head_dim), head_dim); } }
            t1 += rows;
        }
    }
}

// ---------- aarch64 NEON Kernels ----------

#[cfg(target_arch = "aarch64")]
mod neon {
    use std::arch::aarch64::*;

    use super::{apply_act_scalar, Activation};
    use crate::native::math::{apply_act_neon, neon_sigmoid_f32, softmax_inplace_neon};

    #[inline]
    unsafe fn load_bias(b_ptr: Option<*const f32>, ch: usize) -> float32x4_t {
        b_ptr.map_or_else(|| unsafe { vdupq_n_f32(0.0) }, |bp| unsafe { vld1q_f32(bp.add(ch)) })
    }

    #[inline(never)]
    pub(super) unsafe fn add_pixels_to_acc(pixels: *const f32, n_px: usize, c: usize, acc: *mut f32) {
        let mut ch = 0usize;
        while ch + 8 <= c {
            let (mut s0, mut s1) = (unsafe { vdupq_n_f32(0.0) }, unsafe { vdupq_n_f32(0.0) });
            let mut p = unsafe { pixels.add(ch) };
            for _ in 0..n_px {
                s0 = unsafe { vaddq_f32(s0, vld1q_f32(p)) };
                s1 = unsafe { vaddq_f32(s1, vld1q_f32(p.add(4))) };
                p = p.wrapping_add(c);
            }
            unsafe {
                vst1q_f32(acc.add(ch), vaddq_f32(vld1q_f32(acc.add(ch)), s0));
                vst1q_f32(acc.add(ch + 4), vaddq_f32(vld1q_f32(acc.add(ch + 4)), s1));
            }
            ch += 8;
        }
        while ch + 4 <= c {
            let mut s = unsafe { vdupq_n_f32(0.0) };
            let mut p = unsafe { pixels.add(ch) };
            for _ in 0..n_px {
                s = unsafe { vaddq_f32(s, vld1q_f32(p)) };
                p = p.wrapping_add(c);
            }
            unsafe { vst1q_f32(acc.add(ch), vaddq_f32(vld1q_f32(acc.add(ch)), s)) };
            ch += 4;
        }
        while ch < c {
            let mut s = 0.0f32;
            for px in 0..n_px { s += unsafe { *pixels.add(px * c + ch) }; }
            unsafe { *acc.add(ch) += s };
            ch += 1;
        }
    }

    #[inline(never)]
    pub(super) unsafe fn apply_act_gap_row(out_buf: *mut f32, n_px: usize, c: usize, act: Activation, gap_acc: Option<*mut f32>) {
        if act != Activation::None {
            let (total, mut i) = (n_px * c, 0usize);
            while i + 4 <= total { unsafe { vst1q_f32(out_buf.add(i), apply_act_neon(vld1q_f32(out_buf.add(i)), act)) }; i += 4; }
            while i < total { unsafe { *out_buf.add(i) = apply_act_scalar(*out_buf.add(i), act) }; i += 1; }
        }
        if let Some(gp) = gap_acc { unsafe { add_pixels_to_acc(out_buf, n_px, c, gp) }; }
    }

    macro_rules! accum_dw3x3_quad {
        ($sw:expr, $c:expr, $p:expr, $w:expr, $a:ident) => {{
            let (p, [wa, wb, wc]) = ($p, $w);
            if $sw == 1 {
                for i in 0..6 {
                    let v = unsafe { vld1q_f32(p.add(i * $c)) };
                    if i >= 2 { $a[i - 2] = unsafe { vfmaq_f32($a[i - 2], v, wc) }; }
                    if (1..5).contains(&i) { $a[i - 1] = unsafe { vfmaq_f32($a[i - 1], v, wb) }; }
                    if i < 4 { $a[i] = unsafe { vfmaq_f32($a[i], v, wa) }; }
                }
            } else {
                for q in 0..4 {
                    let x = unsafe { vld1q_f32(p.add(2 * q * $c)) };
                    if q > 0 { $a[q - 1] = unsafe { vfmaq_f32($a[q - 1], x, wc) }; }
                    $a[q] = unsafe { vfmaq_f32($a[q], x, wa) };
                    $a[q] = unsafe { vfmaq_f32($a[q], vld1q_f32(p.add((2 * q + 1) * $c)), wb) };
                }
                $a[3] = unsafe { vfmaq_f32($a[3], vld1q_f32(p.add(8 * $c)), wc) };
            }
        }};
    }

    #[cold] #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    unsafe fn dw3x3_edge(rows: &[Option<*const f32>; 3], w_ptr: *const f32, b_ptr: Option<*const f32>, sw: usize, c: usize, n_quads: usize, in_off0: usize, out_off0: usize, in_step: usize, out_step: usize, out_buf: *mut f32) {
        for ch in (0..c).step_by(4) {
            let (bvec, mut dst) = (unsafe { load_bias(b_ptr, ch) }, unsafe { out_buf.add(out_off0 + ch) });
            for q in 0..n_quads {
                let mut a = [bvec; 4];
                for (ky, &rp_opt) in rows.iter().enumerate() {
                    let Some(rp) = rp_opt else { continue };
                    let (p, wk) = (unsafe { rp.add(in_off0 + q * in_step + ch) }, unsafe { w_ptr.add(ky * 3 * c + ch) });
                    let w = unsafe { [vld1q_f32(wk), vld1q_f32(wk.add(c)), vld1q_f32(wk.add(2 * c))] };
                    if sw == 1 { accum_dw3x3_quad!(1, c, p, w, a); } else { accum_dw3x3_quad!(2, c, p, w, a); }
                }
                for (j, &v) in a.iter().enumerate() { unsafe { vst1q_f32(dst.add(j * c), v) }; }
                dst = dst.wrapping_add(out_step);
            }
        }
    }

    /// Single-pass 3x3 NEON interior depthwise kernel (`SW` in `{1, 2}`): 9 weights + 4 accs + 1 input.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn dw3x3_interior<const SW: usize>(rows: [Option<*const f32>; 3], w_ptr: *const f32, b_ptr: Option<*const f32>, c: usize, pad_left: usize, x0: usize, int0: usize, quad_end: usize, out_buf: *mut f32) {
        let (in_step, out_step, mut tx0) = (4 * SW * c, 4 * c, int0);
        while tx0 < quad_end {
            let tx1 = (tx0 + 64).min(quad_end);
            let (n_quads, in_off0, out_off0) = ((tx1 - tx0) / 4, (tx0 * SW - pad_left) * c, (tx0 - x0) * c);
            if let [Some(r0), Some(r1), Some(r2)] = rows {
                for ch in (0..c).step_by(4) {
                    let bvec = unsafe { load_bias(b_ptr, ch) };
                    let w: [[float32x4_t; 3]; 3] = std::array::from_fn(|ky| std::array::from_fn(|kx| unsafe { vld1q_f32(w_ptr.add((ky * 3 + kx) * c + ch)) }));
                    let (mut p0, mut p1, mut p2, mut dst) = unsafe { (r0.add(in_off0 + ch), r1.add(in_off0 + ch), r2.add(in_off0 + ch), out_buf.add(out_off0 + ch)) };
                    for _ in 0..n_quads {
                        let mut a = [bvec; 4];
                        accum_dw3x3_quad!(SW, c, p0, w[0], a);
                        accum_dw3x3_quad!(SW, c, p1, w[1], a);
                        accum_dw3x3_quad!(SW, c, p2, w[2], a);
                        for (q, &v) in a.iter().enumerate() { unsafe { vst1q_f32(dst.add(q * c), v) }; }
                        p0 = p0.wrapping_add(in_step); p1 = p1.wrapping_add(in_step); p2 = p2.wrapping_add(in_step); dst = dst.wrapping_add(out_step);
                    }
                }
            } else {
                unsafe { dw3x3_edge(&rows, w_ptr, b_ptr, SW, c, n_quads, in_off0, out_off0, in_step, out_step, out_buf) };
            }
            tx0 = tx1;
        }
    }

    /// Sliding-register NEON `5x5`/`7x7`/`1x5`/`1x7` depthwise kernel (`KW <= 7` weights + 4 inputs + 4 accs).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn dw_ptrs_tile_kw<const KW: usize>(row_ptrs: &[Option<*const f32>], ky_first: usize, ky_last: usize, w_ptr: *const f32, b_ptr: Option<*const f32>, c: usize, pad_left: usize, x0: usize, int0: usize, quad_end: usize, out_buf: *mut f32) {
        #[repr(C, align(16))] struct DwStripAcc([f32; 64 * 4]);
        let mut strip = std::mem::MaybeUninit::<DwStripAcc>::uninit();
        let (acc_base, mut tx0) = (strip.as_mut_ptr() as *mut f32, int0);
        while tx0 < quad_end {
            let tx1 = (tx0 + 64).min(quad_end);
            let (tile_w, ix_tile) = (tx1 - tx0, tx0 - pad_left);
            for ch in (0..c).step_by(4) {
                let (bvec, out_base) = (unsafe { load_bias(b_ptr, ch) }, unsafe { out_buf.add((tx0 - x0) * c + ch) });
                for dx in 0..tile_w { unsafe { vst1q_f32(acc_base.add(dx * 4), bvec) }; }
                for (ky, &rp_opt) in row_ptrs.iter().enumerate().take(ky_last + 1).skip(ky_first) {
                    let Some(rp) = rp_opt else { continue };
                    let (in_row, w_ky) = unsafe { (rp.add(ix_tile * c + ch), w_ptr.add(ky * KW * c + ch)) };
                    let (dst_base, dst_stride) = if ky == ky_last { (out_base, c) } else { (acc_base, 4) };
                    let w: [float32x4_t; KW] = std::array::from_fn(|k| unsafe { vld1q_f32(w_ky.add(k * c)) });
                    for dx in (0..tile_w).step_by(4) {
                        let mut a: [float32x4_t; 4] = std::array::from_fn(|i| unsafe { vld1q_f32(acc_base.add((dx + i) * 4)) });
                        let p = unsafe { in_row.add(dx * c) };
                        let mut x: [float32x4_t; 4] = std::array::from_fn(|i| unsafe { vld1q_f32(p.add(i * c)) });
                        for (kx, &wk) in w.iter().enumerate() {
                            if kx > 0 { x[(kx - 1) & 3] = unsafe { vld1q_f32(p.add((kx + 3) * c)) }; }
                            for i in 0..4 { a[i] = unsafe { vfmaq_f32(a[i], x[(kx + i) & 3], wk) }; }
                        }
                        for (i, &v) in a.iter().enumerate() { unsafe { vst1q_f32(dst_base.add((dx + i) * dst_stride), v) }; }
                    }
                }
            }
            tx0 = tx1;
        }
    }

    #[inline(never)]
    pub(super) unsafe fn maxpool2x2_row(row0: *const f32, row1: Option<*const f32>, w: usize, c: usize, out_row: *mut f32, out_stride: usize, has_right_edge: bool) {
        let r1 = row1.unwrap_or(row0);
        for ox in 0..w {
            let (off, off_r, dst) = (ox * c, if has_right_edge || ox + 1 < w { (ox + 1) * c } else { ox * c }, unsafe { out_row.add(ox * out_stride) });
            let mut ch = 0usize;
            while ch + 4 <= c {
                unsafe {
                    let m0 = vmaxnmq_f32(vld1q_f32(row0.add(off + ch)), vld1q_f32(row0.add(off_r + ch)));
                    let m1 = vmaxnmq_f32(vld1q_f32(r1.add(off + ch)), vld1q_f32(r1.add(off_r + ch)));
                    vst1q_f32(dst.add(ch), vmaxnmq_f32(m0, m1));
                }
                ch += 4;
            }
            while ch < c {
                unsafe { *dst.add(ch) = (*row0.add(off + ch)).max(*row0.add(off_r + ch)).max((*r1.add(off + ch)).max(*r1.add(off_r + ch))); }
                ch += 1;
            }
        }
    }

    /// Unified NEON `DualConvTranspose` CT2: 4x4 dot products + vectorized `neon_sigmoid_f32` store.
    #[inline(never)]
    pub(super) unsafe fn ct2_sigmoid_scatter(mid_buf: *const f32, w_rm: *const f32, b2: f32, c: usize, w4: usize, r: [*mut f32; 4]) {
        let wp: [*const f32; 4] = std::array::from_fn(|q| unsafe { w_rm.add(q * c) });
        let (vb2, zero) = (unsafe { vdupq_n_f32(b2) }, unsafe { vdupq_n_f32(0.0) });
        for ox in 0..w4 {
            let p = unsafe { mid_buf.add(ox * 4 * c) };
            let mut acc = [[zero; 4]; 4];
            for ch in (0..c).step_by(4) {
                unsafe {
                    let x: [float32x4_t; 4] = std::array::from_fn(|s| vld1q_f32(p.add(s * c + ch)));
                    let w: [float32x4_t; 4] = std::array::from_fn(|q| vld1q_f32(wp[q].add(ch)));
                    for s in 0..4 { for q in 0..4 { acc[s][q] = vfmaq_f32(acc[s][q], x[s], w[q]); } }
                }
            }
            let d: [[f32; 4]; 4] = std::array::from_fn(|s| std::array::from_fn(|q| unsafe { vaddvq_f32(acc[s][q]) }));
            for qy in 0..2 {
                for dy in 0..2 {
                    let (q0, q1, s0, s1) = (dy * 2, dy * 2 + 1, qy * 2, qy * 2 + 1);
                    let vals = [d[s0][q0], d[s0][q1], d[s1][q0], d[s1][q1]];
                    unsafe {
                        let sig = neon_sigmoid_f32(vaddq_f32(vld1q_f32(vals.as_ptr()), vb2));
                        vst1q_f32(r[2 * qy + dy].add(4 * ox), sig);
                    }
                }
            }
        }
    }

    #[inline(never)]
    pub(super) unsafe fn layernorm_rows(inp: &[f32], rows: usize, d: usize, gamma: &[f32], beta: &[f32], eps: f32, out: &mut [f32]) {
        let (inv_d, chunks, rem, gp, bp) = (1.0f32 / d as f32, d / 4, d % 4, gamma.as_ptr(), beta.as_ptr());
        let zero = unsafe { vdupq_n_f32(0.0) };
        for r in 0..rows {
            let (src, dst) = (unsafe { inp.as_ptr().add(r * d) }, unsafe { out.as_mut_ptr().add(r * d) });
            let mut vsum = zero;
            for i in 0..chunks { vsum = unsafe { vaddq_f32(vsum, vld1q_f32(src.add(i * 4))) }; }
            let mut sum = unsafe { vaddvq_f32(vsum) };
            for i in 0..rem { sum += unsafe { *src.add(chunks * 4 + i) }; }
            let (mean, vmean, mut vvar) = (sum * inv_d, unsafe { vdupq_n_f32(sum * inv_d) }, zero);
            for i in 0..chunks {
                let diff = unsafe { vsubq_f32(vld1q_f32(src.add(i * 4)), vmean) };
                vvar = unsafe { vfmaq_f32(vvar, diff, diff) };
            }
            let mut var_sum = unsafe { vaddvq_f32(vvar) };
            for i in 0..rem {
                let diff = unsafe { *src.add(chunks * 4 + i) } - mean;
                var_sum += diff * diff;
            }
            let (inv_std, vinv) = (1.0 / (var_sum * inv_d + eps).sqrt(), unsafe { vdupq_n_f32(1.0 / (var_sum * inv_d + eps).sqrt()) });
            for i in 0..chunks {
                let norm = unsafe { vmulq_f32(vsubq_f32(vld1q_f32(src.add(i * 4)), vmean), vinv) };
                let vg = unsafe { vld1q_f32(gp.add(i * 4)) };
                let vb = unsafe { vld1q_f32(bp.add(i * 4)) };
                unsafe { vst1q_f32(dst.add(i * 4), vfmaq_f32(vb, norm, vg)) };
            }
            for i in 0..rem {
                let idx = chunks * 4 + i;
                unsafe { *dst.add(idx) = (*src.add(idx) - mean) * inv_std * *gp.add(idx) + *bp.add(idx) };
            }
        }
    }

    /// 4-query-row NEON multi-head attention mirroring the AVX2 path across any multiple-of-4 `d_pad`.
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn svtr_mha_head(qh: *const f32, kh: *const f32, vh: *const f32, t_len: usize, head_dim: usize, d_pad: usize, scores: &mut [f32], out_b: *mut f32, c: usize, h: usize) {
        let vd = head_dim.div_ceil(4);
        let compute_row_scores = |qp: *const f32, dst: &mut [f32]| {
            let sp = dst.as_mut_ptr();
            for t2 in 0..t_len {
                let (kp, mut acc) = (unsafe { kh.add(t2 * d_pad) }, unsafe { vdupq_n_f32(0.0) });
                for vi in 0..vd {
                    let i = vi * 4;
                    acc = unsafe { vfmaq_f32(acc, vld1q_f32(qp.add(i)), vld1q_f32(kp.add(i))) };
                }
                unsafe { *sp.add(t2) = vaddvq_f32(acc) };
            }
            if t_len > 0 { unsafe { softmax_inplace_neon(&mut dst[..t_len]) }; }
        };
        let zero = unsafe { vdupq_n_f32(0.0) };
        let mut t1 = 0usize;
        while t1 < t_len {
            let rows = (t_len - t1).min(4);
            for dr in 0..rows { compute_row_scores(unsafe { qh.add((t1 + dr) * d_pad) }, &mut scores[dr * t_len..(dr + 1) * t_len]); }
            let sp = scores.as_ptr();
            for vi in 0..vd {
                let i0 = vi * 4;
                let mut acc = [zero; 4];
                for t2 in 0..t_len {
                    let vv = unsafe { vld1q_f32(vh.add(t2 * d_pad + i0)) };
                    for (dr, slot) in acc.iter_mut().enumerate().take(rows) {
                        let w = unsafe { vdupq_n_f32(*sp.add(dr * t_len + t2)) };
                        *slot = unsafe { vfmaq_f32(*slot, w, vv) };
                    }
                }
                if i0 + 4 <= head_dim {
                    for (dr, &a) in acc.iter().enumerate().take(rows) { unsafe { vst1q_f32(out_b.add((t1 + dr) * c + h * head_dim + i0), a) }; }
                } else {
                    let mut tmp = [0.0f32; 4];
                    for (dr, &a) in acc.iter().enumerate().take(rows) {
                        unsafe { vst1q_f32(tmp.as_mut_ptr(), a) };
                        for (j, &v) in tmp.iter().enumerate().take(head_dim - i0) { unsafe { *out_b.add((t1 + dr) * c + h * head_dim + i0 + j) = v; } }
                    }
                }
            }
            t1 += rows;
        }
    }
}
