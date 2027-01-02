//! Shared PP-OCR graph-matching primitives and execution blocks (StemV6, SE, ResBlock/DownBlock/LCNetV3, affine folding).

use std::cell::Cell;
use std::ops::Range;

use super::conv::{
    conv_dense_row_ptrs_xrange, dw3x3_ffn_fused, dw_conv_nhwc, ffn_fused,
    maxpool2x2_same_upper_row_ext, Conv2d, ConvAxis, DwWeights, FfnSpec, FfnTileBudget, Hw,
    OutRow, RowWindow,
};
use super::gemm::{gemm_packed, gemm_packed_tile, Activation, Epilogue, Output, PackedB, PanelWidth};
use super::math::hardsigmoid_scalar;
use super::onnx::{Broadcast, Graph, Node};
use super::pool::{AlignedBuf, EnginePool, ThreadScratch};
use crate::image::ResizePlan;

// ---------- Shared Weight Blocks ----------

const SE_MID: usize = 128;
pub(super) const GAP_CHANNELS: usize = 512;

pub(super) struct DenseConv { pub w: PackedB, pub bias: Option<AlignedBuf> }
impl DenseConv { #[inline] pub fn epi(&self, act: Activation) -> Epilogue<'_> { Epilogue::bias_act(self.bias.as_ref().map(AlignedBuf::as_slice), act) } }

/// Whether an SE gate multiplies (`x * s`) or applies a residual gate (`x * (1 + s)`).
#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum SeMode { Scale, ResidualScale }

/// Contiguous `[fc1_w (mid*c) | fc1_b (mid) | fc2_w (c*mid) | fc2_b (c)]` buffer (1 allocation / 1 drop field).
pub(super) struct SeBlock { data: Box<[f32]>, c: usize, mid: usize, alpha: f32, beta: f32, mode: SeMode }

impl SeBlock {
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn try_new(fc1_w: &[f32], fc1_b: Option<&[f32]>, fc2_w: &[f32], fc2_b: Option<&[f32]>, c: usize, mid: usize, alpha: f32, beta: f32, mode: SeMode) -> Option<Self> {
        if mid > SE_MID { return None; }
        let mut data = Vec::with_capacity(2 * mid * c + mid + c);
        data.extend_from_slice(fc1_w);
        if let Some(b) = fc1_b { data.extend_from_slice(b); } else { data.resize(data.len() + mid, 0.0); }
        data.extend_from_slice(fc2_w);
        if let Some(b) = fc2_b { data.extend_from_slice(b); } else { data.resize(data.len() + c, 0.0); }
        Some(Self { data: data.into_boxed_slice(), c, mid, alpha, beta, mode })
    }

    #[inline(never)]
    pub fn eval(&self, gap: &[f32], out: &mut [f32]) {
        let (c, mid, n1, mut mid_buf) = (self.c, self.mid, self.mid * self.c, [0.0f32; SE_MID]);
        let (fc1_w, fc1_b, fc2_w, fc2_b) = (&self.data[..n1], &self.data[n1..n1 + mid], &self.data[n1 + mid..2 * n1 + mid], &self.data[2 * n1 + mid..]);
        for (m, dst) in mid_buf[..mid].iter_mut().enumerate() {
            *dst = fc1_w[m * c..(m + 1) * c].iter().zip(gap).fold(fc1_b[m], |a, (&w, &g)| a + w * g).max(0.0);
        }
        let add_one = self.mode == SeMode::ResidualScale;
        for (o, dst) in out.iter_mut().enumerate().take(c) {
            let s = hardsigmoid_scalar(fc2_w[o * mid..(o + 1) * mid].iter().zip(&mid_buf[..mid]).fold(fc2_b[o], |a, (&w, &mv)| a + w * mv), self.alpha, self.beta);
            *dst = if add_one { 1.0 + s } else { s };
        }
    }
}

/// Evaluate `out[n] = sum_k x[k] * B[k, n]` directly from a `PackedB` (for exact FPN `W @ GAP(X)` hoisting).
#[inline(never)]
pub(super) fn matvec_packed(x: &[f32], b: &PackedB, out: &mut [f32]) {
    let nr = b.panel.nr();
    out.fill(0.0);
    for pb in 0..b.n.div_ceil(nr) {
        let (n0, n_len, base) = (pb * nr, (b.n - pb * nr).min(nr), b.panel_ptr(pb, 0));
        for (kk, &xv) in x.iter().enumerate().take(b.k) {
            let bp = unsafe { base.add(kk * nr) };
            for l in 0..n_len { out[n0 + l] += xv * unsafe { *bp.add(l) }; }
        }
    }
}

/// Input source for `StemV6::run_tile`: on-the-fly resized BGR LUT rows (`det`) or normalized `f32` NHWC (`rec`).
pub(super) enum StemInput<'a> { Image(&'a ResizePlan<'a>), F32 { data: &'a [f32], hw: Hw } }

impl StemInput<'_> {
    #[inline]
    fn hw(&self) -> Hw {
        match self { Self::Image(p) => Hw::new(p.dst_h(), p.dst_w()), Self::F32 { hw, .. } => *hw }
    }
}

/// Pure spatial halo & scratch plan for one `[y4_range, x4_range]` tile of `StemV6`.
struct StemTilePlan {
    hw: Hw, hw2: Hw, w4: usize, tw4: usize,
    y4_0: usize, y4_1: usize, x4_0: usize, x4_1: usize,
    x2_0: usize, cat_x1: usize, c1_x1: usize, c0_x1: usize,
    c0_w: usize, c1_w: usize, cat_w: usize, mp_has_right: bool,
    in_x0: usize, in_x1: usize, in_w_buf: usize,
    batch_max: usize, y2_min: usize,
}

impl StemTilePlan {
    fn new(hw: Hw, y4: Range<usize>, x4: Range<usize>, is_image: bool) -> Option<Self> {
        if y4.is_empty() || x4.is_empty() { return None; }
        let (hw2, w4, tw4) = (Hw::new(hw.h / 2, hw.w / 2), hw.w / 4, x4.len());
        let batch_max = if x4.start == 0 && x4.end == w4 { 3 } else { 1 };
        // X-bounds at /2 resolution (including 2x2 SAME_UPPER right halo for MaxPool/Conv1/Conv2).
        let (x2_0, cat_x1) = ((2 * x4.start).saturating_sub(1), (2 * (x4.end - 1) + 2).min(hw2.w));
        let (c1_x1, c0_x1) = ((cat_x1 + 1).min(hw2.w), (cat_x1 + 2).min(hw2.w));
        let (in_x0, in_x1, in_w_buf) = if is_image {
            let (x0, x1) = ((2 * x2_0).saturating_sub(1), (2 * (c0_x1 - 1) + 2).min(hw.w));
            (x0, x1, x1 - x0)
        } else { (0, hw.w, hw.w) };
        Some(Self {
            hw, hw2, w4, tw4, y4_0: y4.start, y4_1: y4.end, x4_0: x4.start, x4_1: x4.end,
            x2_0, cat_x1, c1_x1, c0_x1,
            c0_w: c0_x1 - x2_0, c1_w: c1_x1 - x2_0, cat_w: cat_x1 - x2_0, mp_has_right: cat_x1 < hw2.w,
            in_x0, in_x1, in_w_buf, batch_max, y2_min: (2 * y4.start).saturating_sub(1),
        })
    }
}

/// PP-OCRv6 stem: `Conv0(3x3 s2) -> MaxPool(2x2 SAME_UPPER) || (Conv1(2x2) -> Conv2(2x2)) -> Concat -> Conv3(3x3 s2) -> Conv4(1x1)`.
pub(super) struct StemV6 { pub conv0: DenseConv, pub conv1: DenseConv, pub conv2: DenseConv, pub conv3: DenseConv, pub conv4: DenseConv }

impl StemV6 {
    /// Execute one `[y4_range, x4_range]` tile of `[H/4, W/4, c1]` using 4-row rolling L2 rings.
    /// Full-width strips batch 3 `conv3` rows into `conv4` so `3 * w4` stays divisible by 6.
    #[inline(never)]
    pub unsafe fn run_tile(&self, input: StemInput<'_>, y4_range: Range<usize>, x4_range: Range<usize>, out: *mut f32, scratch: &mut ThreadScratch) {
        #[derive(Clone, Copy)] struct Ring { ptr: *mut f32, row: usize }
        impl Ring {
            #[inline] unsafe fn at(self, y: usize) -> *mut f32 { unsafe { self.ptr.add((y & 3) * self.row) } }
            #[inline] unsafe fn win2(self, y: usize, lim: usize) -> [Option<*const f32>; 2] { [Some(unsafe { self.at(y) }), (y + 1 < lim).then(|| unsafe { self.at(y + 1) as *const f32 })] }
            #[inline] unsafe fn win3(self, oy: usize, lim: usize) -> [Option<*const f32>; 3] { [(oy > 0).then(|| unsafe { self.at(2 * oy - 1) as *const f32 }), Some(unsafe { self.at(2 * oy) }), (2 * oy + 1 < lim).then(|| unsafe { self.at(2 * oy + 1) as *const f32 })] }
        }
        let Some(p) = StemTilePlan::new(input.hw(), y4_range, x4_range, matches!(input, StemInput::Image(_))) else { return };
        let (c0, c_mid, c1) = (self.conv0.w.n, self.conv1.w.n, self.conv4.w.n);
        let c1_ring_len = 4 * p.c1_w * c_mid;
        scratch.buf_a.ensure_len(c1_ring_len + p.batch_max * p.tw4 * c0);
        scratch.buf_b.ensure_len(4 * p.c0_w * c0);
        scratch.buf_c.ensure_len(4 * p.cat_w * 2 * c0);
        if matches!(input, StemInput::Image(_)) { scratch.buf_d.ensure_len(4 * p.in_w_buf * 3); }
        let (c1_r, c0_r) = (Ring { ptr: scratch.buf_a.as_mut_ptr(), row: p.c1_w * c_mid }, Ring { ptr: scratch.buf_b.as_mut_ptr(), row: p.c0_w * c0 });
        let (c3_buf, cat_r, in_r, row_sum) = (unsafe { c1_r.ptr.add(c1_ring_len) }, Ring { ptr: scratch.buf_c.as_mut_ptr(), row: p.cat_w * 2 * c0 }, Ring { ptr: scratch.buf_d.as_mut_ptr(), row: p.in_w_buf * 3 }, &mut scratch.row_sum);

        let (mut in_next, mut c0_next, mut c1_next, mut cat_next) = ((2 * p.y2_min).saturating_sub(1), p.y2_min, p.y2_min, p.y2_min);
        let (ax_3s2, ax_2s1) = (ConvAxis::new(3, 2, 1), ConvAxis::new(2, 1, 0));
        let mut produce_c0 = |y2: usize| {
            let in_rows = match input {
                StemInput::Image(plan) => {
                    while in_next <= (2 * y2 + 1).min(p.hw.h - 1) {
                        plan.emit_bgr_nhwc_row_range(in_next, p.in_x0..p.in_x1, unsafe { std::slice::from_raw_parts_mut(in_r.at(in_next), p.in_w_buf * 3) }, row_sum);
                        in_next += 1;
                    }
                    unsafe { in_r.win3(y2, p.hw.h) }
                }
                StemInput::F32 { data, hw } => { let r = |y: usize| unsafe { data.as_ptr().add(y * hw.w * 3) }; [(y2 > 0).then(|| r(2 * y2 - 1)), Some(r(2 * y2)), (2 * y2 + 1 < hw.h).then(|| r(2 * y2 + 1))] }
            };
            let win = RowWindow { rows: &in_rows, in_w: p.hw.w, x_off: p.in_x0 };
            unsafe { conv_dense_row_ptrs_xrange(win, 3, &self.conv0.w, ax_3s2, p.x2_0..p.c0_x1, OutRow::new(c0_r.at(y2), c0), self.conv0.epi(Activation::Relu)) };
        };
        let mut produce_c1 = |y2: usize| {
            while c0_next <= (y2 + 1).min(p.hw2.h - 1) { produce_c0(c0_next); c0_next += 1; }
            let rows = unsafe { c0_r.win2(y2, p.hw2.h) };
            let win = RowWindow { rows: &rows, in_w: p.hw2.w, x_off: p.x2_0 };
            unsafe { conv_dense_row_ptrs_xrange(win, c0, &self.conv1.w, ax_2s1, p.x2_0..p.c1_x1, OutRow::new(c1_r.at(y2), c_mid), self.conv1.epi(Activation::Relu)) };
        };
        let mut produce_cat = |y2: usize| {
            while c1_next <= (y2 + 1).min(p.hw2.h - 1) { produce_c1(c1_next); c1_next += 1; }
            unsafe {
                let (dst, [m0, m1]) = (cat_r.at(y2), c0_r.win2(y2, p.hw2.h));
                maxpool2x2_same_upper_row_ext(m0.unwrap(), m1, p.cat_w, c0, OutRow::new(dst, 2 * c0), p.mp_has_right);
                let rows = c1_r.win2(y2, p.hw2.h);
                let win = RowWindow { rows: &rows, in_w: p.hw2.w, x_off: p.x2_0 };
                conv_dense_row_ptrs_xrange(win, c_mid, &self.conv2.w, ax_2s1, p.x2_0..p.cat_x1, OutRow::new(dst.add(c0), 2 * c0), self.conv2.epi(Activation::Relu));
            }
        };

        let (mut batch_start, mut batch_cnt) = (p.y4_0, 0usize);
        for oy4 in p.y4_0..p.y4_1 {
            while cat_next <= (2 * oy4 + 1).min(p.hw2.h - 1) { produce_cat(cat_next); cat_next += 1; }
            let rows = unsafe { cat_r.win3(oy4, p.hw2.h) };
            let win = RowWindow { rows: &rows, in_w: p.hw2.w, x_off: p.x2_0 };
            unsafe { conv_dense_row_ptrs_xrange(win, 2 * c0, &self.conv3.w, ax_3s2, p.x4_0..p.x4_1, OutRow::new(c3_buf.add(batch_cnt * p.tw4 * c0), c0), self.conv3.epi(Activation::Relu)) };
            batch_cnt += 1;
            if batch_cnt == p.batch_max || oy4 + 1 == p.y4_1 {
                unsafe { gemm_packed_tile(c3_buf, c0, &self.conv4.w, out.add((batch_start * p.w4 + p.x4_0) * c1), c1, batch_cnt * p.tw4, self.conv4.epi(Activation::Relu)) };
                (batch_start, batch_cnt) = (oy4 + 1, 0);
            }
        }
    }
}

/// Backbone block: `DW(3x3, sh, sw) -> optional SE -> PW1(1x1)+GELU -> PW2(1x1) -> optional ResAdd`.
pub(super) struct BackboneBlock {
    pub dw: DwWeights, pub sh: usize, pub sw: usize, pub se: Option<SeBlock>,
    pub pw1_w: PackedB, pub pw1_b: AlignedBuf, pub pw2_w: PackedB, pub pw2_b: AlignedBuf, pub has_res: bool,
}

impl BackboneBlock {
    #[inline] fn ffn_spec(&self) -> FfnSpec<'_> { FfnSpec { pw1: &self.pw1_w, b1: self.pw1_b.as_slice(), act1: Activation::Gelu, pw2: &self.pw2_w, b2: self.pw2_b.as_slice(), has_res: self.has_res } }
    #[inline] fn dw_geom(&self) -> Conv2d { Conv2d::new(ConvAxis::new(3, self.sh, 1), ConvAxis::new(3, self.sw, 1)) }

    fn dw_and_se(&self, pool: Option<&EnginePool>, se: &SeBlock, (inp, in_hw): (&[f32], Hw), mid: &mut AlignedBuf, scale: &mut [f32; GAP_CHANNELS], scratch: &mut [ThreadScratch]) -> Hw {
        let (geom, c_in, mut gap) = (self.dw_geom(), self.dw.c, [0.0f32; GAP_CHANNELS]);
        let out_hw = geom.out_hw(in_hw);
        dw_conv_nhwc(pool, inp, in_hw, &self.dw, &geom, mid.acquire(out_hw.area() * c_in), Activation::None, Some(&mut gap[..c_in]), scratch);
        se.eval(&gap[..c_in], &mut scale[..c_in]);
        out_hw
    }

    /// Execute into caller-chosen `out` (zero buffer swaps; preserves `DetArena` tap capacities).
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn run_into(&self, pool: Option<&EnginePool>, inp: &[f32], in_hw: Hw, mid: &mut AlignedBuf, out: &mut AlignedBuf, gap_out: Option<&mut [f32]>, scratch: &mut [ThreadScratch]) -> Hw {
        let out_hw = self.dw_geom().out_hw(in_hw);
        let out_slice = out.acquire(out_hw.area() * self.pw2_w.n);
        if let Some(se) = &self.se {
            let mut scale = [0.0f32; GAP_CHANNELS];
            self.dw_and_se(pool, se, (inp, in_hw), mid, &mut scale, scratch);
            ffn_fused(pool, mid.as_slice(), out_hw.area(), self.dw.c, Some(&scale[..self.dw.c]), self.ffn_spec(), out_slice, gap_out, scratch);
        } else {
            dw3x3_ffn_fused(pool, inp, in_hw, &self.dw, self.sh, self.sw, self.ffn_spec(), FfnTileBudget::FixedMc, out_slice, gap_out, scratch);
        }
        out_hw
    }

    /// Two-buffer ping-pong (`cur` holds input on entry and output on exit); keeps `alt` as SE `mid` so `lb.c` stays tiny.
    #[inline(never)]
    pub fn run_pingpong(&self, pool: Option<&EnginePool>, cur: &mut AlignedBuf, alt: &mut AlignedBuf, in_hw: Hw, scratch: &mut [ThreadScratch]) -> Hw {
        if let Some(se) = &self.se {
            let mut scale = [0.0f32; GAP_CHANNELS];
            let out_hw = self.dw_and_se(pool, se, (cur.as_slice(), in_hw), alt, &mut scale, scratch);
            ffn_fused(pool, alt.as_slice(), out_hw.area(), self.dw.c, Some(&scale[..self.dw.c]), self.ffn_spec(), cur.acquire(out_hw.area() * self.pw2_w.n), None, scratch);
            out_hw
        } else {
            let out_hw = self.dw_geom().out_hw(in_hw);
            dw3x3_ffn_fused(pool, cur.as_slice(), in_hw, &self.dw, self.sh, self.sw, self.ffn_spec(), FfnTileBudget::AdaptiveL2, alt.acquire(out_hw.area() * self.pw2_w.n), None, scratch);
            std::mem::swap(cur, alt);
            out_hw
        }
    }
}

// ---------- Graph Matching Helpers ----------

pub(super) struct Cursor<'a> { pub graph: &'a Graph<'a>, pos: Cell<usize> }

impl<'a> Cursor<'a> {
    pub fn new(graph: &'a Graph<'a>) -> Self { Cursor { graph, pos: Cell::new(0) } }
    pub fn peek(&self) -> Option<&'a Node<'a>> { self.graph.nodes.get(self.pos.get()) }
    pub fn is_eof(&self) -> bool { self.pos.get() == self.graph.nodes.len() }
    #[inline(never)]
    pub fn next_op(&self, op: &str) -> Option<&'a Node<'a>> {
        let p = self.pos.get();
        let n = self.graph.nodes.get(p).filter(|n| n.op_type == op)?;
        self.pos.set(p + 1);
        Some(n)
    }
    pub fn try_match<T>(&self, f: impl FnOnce(&Self) -> Option<T>) -> Option<T> { let s = self.pos.get(); f(self).or_else(|| { self.pos.set(s); None }) }
    #[inline(never)] pub fn init_f32(&self, name: &str) -> Option<(&'a [usize], &'a [f32])> { let t = self.graph.initializers.get(name)?; Some((&t.dims, t.as_f32()?)) }
    #[inline(never)] pub fn init_f32_1d(&self, name: &str, len: usize) -> Option<&'a [f32]> { self.graph.initializers.get(name)?.as_f32_1d(len) }
    #[inline(never)] pub fn init_i64_1d(&self, name: &str) -> Option<&'a [i64]> { self.graph.initializers.get(name)?.as_i64_1d() }
    #[inline(never)] pub fn init_i64_scalar(&self, name: &str) -> Option<i64> { self.graph.initializers.get(name)?.as_i64_scalar() }
    #[inline(never)] pub fn unary_node(&self, op: &str, in0: &str) -> Option<&'a Node<'a>> { self.next_op(op).filter(|n| n.inputs.len() == 1 && n.inputs[0] == in0) }
    pub fn unary(&self, op: &str, in0: &str) -> Option<&'a str> { Some(self.unary_node(op, in0)?.output) }
    #[inline(never)] pub fn unary_attr_i(&self, op: &str, in0: &str, attr: &str, val: i64) -> Option<&'a str> { self.unary_node(op, in0).filter(|n| n.attr_i(attr) == Some(val)).map(|n| n.output) }
    #[inline(never)] pub fn unary_attr_ints(&self, op: &str, in0: &str, attr: &str, vals: &[i64]) -> Option<&'a str> { self.unary_node(op, in0).filter(|n| n.attr_ints(attr) == Some(vals)).map(|n| n.output) }
    pub fn transpose(&self, in0: &str, perm: &[i64]) -> Option<&'a str> { self.unary_attr_ints("Transpose", in0, "perm", perm) }
    #[inline(never)]
    pub fn binary_other(&self, op: &str, in0: &str, comm: bool) -> Option<(&'a str, &'a str)> {
        let n = self.next_op(op).filter(|n| n.inputs.len() == 2)?;
        let other = if n.inputs[0] == in0 { n.inputs[1] } else if comm && n.inputs[1] == in0 { n.inputs[0] } else { return None };
        Some((n.output, other))
    }
    pub fn binary(&self, op: &str, a: &str, b: &str) -> Option<&'a str> { let (o, x) = self.binary_other(op, a, false)?; (x == b).then_some(o) }
    pub fn comm(&self, op: &str, a: &str, b: &str) -> Option<&'a str> { let (o, x) = self.binary_other(op, a, true)?; (x == b).then_some(o) }
    #[inline(never)]
    pub fn binary_init_f32(&self, op: &str, in0: &str, bcast: Broadcast) -> Option<(&'a str, &'a [f32])> {
        let (o, x) = self.binary_other(op, in0, matches!(op, "Add" | "Mul"))?;
        Some((o, self.graph.initializers.get(x)?.as_f32_broadcast(bcast)?))
    }
    pub fn binary_scalar(&self, op: &str, in0: &str, max_rank: usize) -> Option<(&'a str, f32)> {
        let (o, v) = self.binary_init_f32(op, in0, Broadcast::Scalar { max_rank })?;
        Some((o, v[0]))
    }
    #[inline(never)] pub fn concat(&self, axis: i64, inputs: &[&str]) -> Option<&'a str> { self.next_op("Concat").filter(|n| n.attr_i("axis") == Some(axis) && n.inputs == inputs).map(|n| n.output) }
}

/// Fold `BatchNormalization` into Conv weights `[OC, IC_g, KH, KW]` and optional bias `[OC]` in `f64` precision.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn fold_bn(w: &[f32], b: Option<&[f32]>, oc: usize, gamma: &[f32], beta: &[f32], mean: &[f32], var: &[f32], eps: f32) -> Option<(Vec<f32>, Vec<f32>)> {
    if oc == 0 || !eps.is_finite() || gamma.len() != oc || beta.len() != oc || mean.len() != oc || var.len() != oc || !w.len().is_multiple_of(oc) { return None; }
    let (inner, mut w_out, mut b_out) = (w.len() / oc, vec![0.0f32; w.len()], vec![0.0f32; oc]);
    for o in 0..oc {
        let denom = var[o] as f64 + eps as f64;
        if !(denom > 0.0 && denom.is_finite()) { return None; }
        let scale = gamma[o] as f64 / denom.sqrt();
        if !scale.is_finite() { return None; }
        let bo = ((b.map_or(0.0, |bs| bs[o] as f64) - mean[o] as f64) * scale + beta[o] as f64) as f32;
        if !bo.is_finite() { return None; }
        b_out[o] = bo;
        for (dst, &src) in w_out[o * inner..(o + 1) * inner].iter_mut().zip(&w[o * inner..(o + 1) * inner]) {
            let wo = (src as f64 * scale) as f32;
            if !wo.is_finite() { return None; }
            *dst = wo;
        }
    }
    Some((w_out, b_out))
}

/// Fold a scalar affine `y = x * scale + bias` into Conv weights `[OC, inner]` and optional bias `[OC]` in `f64` precision.
#[inline(never)]
fn fold_scalar_affine(w: &[f32], b: Option<&[f32]>, oc: usize, scale: f32, bias: f32) -> Option<(Vec<f32>, Vec<f32>)> {
    if oc == 0 || !scale.is_finite() || !bias.is_finite() || !w.len().is_multiple_of(oc) { return None; }
    let (inner, mut w_out, mut b_out) = (w.len() / oc, vec![0.0f32; w.len()], vec![0.0f32; oc]);
    for o in 0..oc {
        let bo = (b.map_or(0.0, |bs| bs[o] as f64) * scale as f64 + bias as f64) as f32;
        if !bo.is_finite() { return None; }
        b_out[o] = bo;
        for (dst, &src) in w_out[o * inner..(o + 1) * inner].iter_mut().zip(&w[o * inner..(o + 1) * inner]) {
            let wo = (src as f64 * scale as f64) as f32;
            if !wo.is_finite() { return None; }
            *dst = wo;
        }
    }
    Some((w_out, b_out))
}

#[inline]
pub(super) fn affine_inplace(s: &mut [f32], scale: f32, bias: f32) {
    if scale == 1.0 && bias == 0.0 { return; }
    for v in s { *v = *v * scale + bias; }
}

pub(super) struct RawDwConv<'a> { pub out_name: &'a str, pub w: Vec<f32>, pub bias: Option<Vec<f32>>, pub c: usize, pub kh: usize, pub kw: usize, pub sh: usize, pub sw: usize }
pub(super) struct RawDenseConv<'a> { pub out_name: &'a str, pub w: Vec<f32>, pub bias: Option<Vec<f32>>, pub oc: usize, pub ic: usize, pub kh: usize, pub kw: usize, pub sh: usize, pub sw: usize }

impl RawDwConv<'_> {
    pub fn has_k(&self, kh: usize, kw: usize, c: usize) -> bool { self.kh == kh && self.kw == kw && self.c == c }
    pub fn into_dw(self) -> DwWeights { DwWeights::from_oihw(&self.w, self.bias.as_deref(), self.c, self.kh, self.kw) }
}

impl RawDenseConv<'_> {
    pub fn is_pw(&self, ic: usize) -> bool { self.kh == 1 && self.kw == 1 && self.ic == ic }
    pub fn is_dense(&self, k: usize, s: usize, ic: usize) -> bool { self.kh == k && self.kw == k && self.sh == s && self.sw == s && self.ic == ic }
    pub fn pack_w(&self, panel: PanelWidth) -> PackedB { PackedB::from_conv_oihw(&self.w, self.oc, self.ic, self.kh, self.kw, panel) }
    pub fn bias_or_zero(&self) -> AlignedBuf { AlignedBuf::from_opt_slice(self.bias.as_deref(), self.oc) }
    #[inline(never)]
    pub fn into_dense(self) -> DenseConv {
        DenseConv { w: self.pack_w(PanelWidth::auto_kn(self.ic * self.kh * self.kw, self.oc)), bias: self.bias.map(|b| AlignedBuf::from_slice(&b)) }
    }
}

pub(super) enum MatchedConv<'a> { Depthwise(RawDwConv<'a>), Dense(RawDenseConv<'a>) }

/// Match a trailing Conv bias `Add`: either a direct NCHW-broadcast initializer (`[1, OC, 1, 1]` / `[OC, 1, 1]`)
/// or `Reshape(init_1d[OC], [1, -1, 1, 1])` (also `[1, OC, 1, 1]` / `[OC, 1, 1]`) followed by `Add`.
#[inline(never)]
fn match_bias_add<'a>(c: &Cursor<'a>, out_name: &str, oc: usize) -> Option<(&'a str, Vec<f32>)> {
    if let Some((next_out, bs)) = c.try_match(|c| c.binary_init_f32("Add", out_name, Broadcast::NchwChannel(oc))) {
        return Some((next_out, bs.to_vec()));
    }
    c.try_match(|c| {
        let r = c.next_op("Reshape").filter(|n| n.inputs.len() == 2 && n.attr_i("allowzero").unwrap_or(0) == 0)?;
        let bs = c.init_f32_1d(r.inputs[0], oc)?;
        let shape = c.init_i64_1d(r.inputs[1])?;
        let shape_ok = shape == [1, -1, 1, 1] || shape == [1, oc as i64, 1, 1] || shape == [oc as i64, 1, 1];
        if !shape_ok { return None; }
        let add_out = c.comm("Add", out_name, r.output)?;
        Some((add_out, bs.to_vec()))
    })
}

/// Match `Conv` plus optional trailing bias `Add([1, OC, 1, 1])` and/or `BatchNormalization` (or `Squeeze(2)->BN`).
#[inline(never)]
fn match_conv_inner<'a>(c: &Cursor<'a>, expected_in: &str, allow_squeeze_bn: bool) -> Option<MatchedConv<'a>> {
    let n = c.next_op("Conv")?;
    if n.inputs.len() < 2 || n.inputs[0] != expected_in || n.attr_ints("dilations").is_some_and(|d| d != [1, 1]) { return None; }
    let (&[oc, ic_g, kh, kw], w_slice) = c.init_f32(n.inputs[1])? else { return None };
    // Keep channel products and packed tiles representable on 32-bit targets (widest v6 is 768).
    if oc == 0 || ic_g == 0 || kh == 0 || kw == 0 || oc > 2 * GAP_CHANNELS || ic_g > 2 * GAP_CHANNELS || kh > 7 || kw > 7 || n.attr_ints("kernel_shape").is_some_and(|k| k != [kh as i64, kw as i64]) { return None; }
    let is_dw = match usize::try_from(n.attr_i("group").unwrap_or(1)).ok()? { 1 => false, g if g == oc && ic_g == 1 => true, _ => return None };
    let (sh, sw) = match n.attr_ints("strides").unwrap_or(&[1, 1]) {
        [1, 1] => (1, 1),
        [2, 1] if matches!((kh, kw), (3, 3) | (5, 5)) => (2, 1),
        [1, 2] if (kh, kw) == (3, 3) => (1, 2),
        [2, 2] if (kh, kw) == (3, 3) => (2, 2),
        _ => return None,
    };
    let (pads, auto_pad) = (n.attr_ints("pads").unwrap_or(&[0; 4]), n.attr_s("auto_pad").unwrap_or("NOTSET"));
    let pad_ok = if (kh, kw) == (2, 2) {
        auto_pad == "SAME_UPPER" && pads == [0; 4]
    } else {
        let (y, x) = ((kh / 2) as i64, (kw / 2) as i64);
        auto_pad == "NOTSET" && pads == [y, x, y, x]
    };
    if !pad_ok { return None; }

    let (mut w, mut out_name) = (w_slice.to_vec(), n.output);
    let mut bias = if n.inputs.len() >= 3 && !n.inputs[2].is_empty() {
        Some(c.init_f32_1d(n.inputs[2], oc)?.to_vec())
    } else { None };
    if bias.is_none() && let Some((next_out, bs)) = match_bias_add(c, out_name, oc) {
        (bias, out_name) = (Some(bs), next_out);
    }

    let saved = c.pos.get();
    let bn_in = if allow_squeeze_bn { c.try_match(|c| c.unary_attr_ints("Squeeze", out_name, "axes", &[2])).unwrap_or(out_name) } else { out_name };
    if let Some(bn) = c.try_match(|c| {
        c.next_op("BatchNormalization")
            .filter(|n| n.inputs.len() == 5 && n.inputs[0] == bn_in && n.attr_i("training_mode").unwrap_or(0) == 0 && n.attr_i("spatial").unwrap_or(1) == 1)
    }) {
        let (g, b, m, v) = (c.init_f32_1d(bn.inputs[1], oc)?, c.init_f32_1d(bn.inputs[2], oc)?, c.init_f32_1d(bn.inputs[3], oc)?, c.init_f32_1d(bn.inputs[4], oc)?);
        let (wf, bf) = fold_bn(&w, bias.as_deref(), oc, g, b, m, v, bn.attr_f("epsilon").unwrap_or(1e-5))?;
        (w, bias, out_name) = (wf, Some(bf), bn.output);
    } else { c.pos.set(saved); }
    Some(if is_dw {
        MatchedConv::Depthwise(RawDwConv { out_name, w, bias, c: oc, kh, kw, sh, sw })
    } else {
        MatchedConv::Dense(RawDenseConv { out_name, w, bias, oc, ic: ic_g, kh, kw, sh, sw })
    })
}

pub(super) fn match_dense_conv<'a>(c: &Cursor<'a>, inp: &str) -> Option<RawDenseConv<'a>> {
    match match_conv_inner(c, inp, false)? { MatchedConv::Dense(d) => Some(d), MatchedConv::Depthwise(_) => None }
}
pub(super) fn match_dw_conv<'a>(c: &Cursor<'a>, inp: &str) -> Option<RawDwConv<'a>> {
    match match_conv_inner(c, inp, false)? { MatchedConv::Depthwise(d) => Some(d), MatchedConv::Dense(_) => None }
}
pub(super) fn match_dense_conv_squeeze_bn<'a>(c: &Cursor<'a>, inp: &str) -> Option<RawDenseConv<'a>> {
    match match_conv_inner(c, inp, true)? { MatchedConv::Dense(d) => Some(d), MatchedConv::Depthwise(_) => None }
}
pub(super) fn match_dw_conv_squeeze_bn<'a>(c: &Cursor<'a>, inp: &str) -> Option<RawDwConv<'a>> {
    match match_conv_inner(c, inp, true)? { MatchedConv::Depthwise(d) => Some(d), MatchedConv::Dense(_) => None }
}

#[inline(never)] pub(super) fn match_silu<'a>(c: &Cursor<'a>, inp: &str) -> Option<&'a str> { c.comm("Mul", inp, c.unary("Sigmoid", inp)?) }
#[inline(never)] pub(super) fn match_hardswish<'a>(c: &Cursor<'a>, inp: &str) -> Option<(&'a str, f32, f32)> { let hs = c.unary_node("HardSigmoid", inp)?; Some((c.comm("Mul", inp, hs.output)?, hs.attr_f("alpha").unwrap_or(0.2), hs.attr_f("beta").unwrap_or(0.5))) }

#[inline(never)]
pub(super) fn match_gelu<'a>(c: &Cursor<'a>, inp: &str) -> Option<&'a str> {
    let (div, d) = c.binary_scalar("Div", inp, 4)?;
    let (add, a) = c.binary_scalar("Add", c.unary("Erf", div)?, 4)?;
    let (mul2, half) = c.binary_scalar("Mul", c.comm("Mul", inp, add)?, 4)?;
    ((d - std::f32::consts::SQRT_2).abs() <= 1e-4 && (a - 1.0).abs() <= 1e-5 && (half - 0.5).abs() < 1e-5).then_some(mul2)
}

#[inline(never)]
pub(super) fn match_se<'a>(c: &Cursor<'a>, x_name: &str, c_ch: usize, mode: SeMode) -> Option<(SeBlock, &'a str)> {
    let pool_out = match c.peek()?.op_type {
        "ReduceMean" if c.peek()?.attr_i("keepdims").unwrap_or(1) == 1 => c.unary_attr_ints("ReduceMean", x_name, "axes", &[2, 3])?,
        "GlobalAveragePool" => c.unary("GlobalAveragePool", x_name)?,
        _ => return None,
    };
    let fc1 = match_dense_conv(c, pool_out)?;
    if !fc1.is_pw(c_ch) || fc1.oc > SE_MID { return None; }
    let fc2 = match_dense_conv(c, c.unary("Relu", fc1.out_name)?)?;
    if !fc2.is_pw(fc1.oc) || fc2.oc != c_ch { return None; }
    let hs = c.unary_node("HardSigmoid", fc2.out_name)?;
    let (alpha, beta) = (hs.attr_f("alpha").unwrap_or(0.2), hs.attr_f("beta").unwrap_or(0.5));
    if !alpha.is_finite() || !beta.is_finite() { return None; }
    let mul = c.comm("Mul", x_name, hs.output)?;
    let out = match mode { SeMode::ResidualScale => c.comm("Add", x_name, mul)?, SeMode::Scale => mul };
    Some((SeBlock::try_new(&fc1.w, fc1.bias.as_deref(), &fc2.w, fc2.bias.as_deref(), c_ch, fc1.oc, alpha, beta, mode)?, out))
}

#[inline(never)]
fn match_conv_relu<'a>(c: &Cursor<'a>, inp: &str, k: usize, s: usize, ic: usize, oc: Option<usize>, max_oc: usize) -> Option<(DenseConv, &'a str)> {
    let rc = match_dense_conv(c, inp)?;
    if !rc.is_dense(k, s, ic) || rc.oc > max_oc || oc.is_some_and(|o| rc.oc != o) { return None; }
    let out = c.unary("Relu", rc.out_name)?;
    Some((rc.into_dense(), out))
}

#[inline(never)]
pub(super) fn match_stem_v6<'a>(c: &Cursor<'a>, x_name: &str) -> Option<(StemV6, &'a str)> {
    let (conv0, r0) = match_conv_relu(c, x_name, 3, 2, 3, None, 128)?;
    let c0 = conv0.w.n;
    let (conv1, r1) = match_conv_relu(c, r0, 2, 1, c0, None, 128)?;
    let (conv2, r2) = match_conv_relu(c, r1, 2, 1, conv1.w.n, Some(c0), 128)?;
    let mp = c.unary_node("MaxPool", r0)?;
    if mp.attr_ints("kernel_shape") != Some(&[2, 2]) || mp.attr_ints("strides") != Some(&[1, 1]) || mp.attr_s("auto_pad") != Some("SAME_UPPER")
        || mp.attr_ints("pads").unwrap_or(&[0; 4]) != [0; 4] || mp.attr_ints("dilations").unwrap_or(&[1, 1]) != [1, 1]
        || mp.attr_i("ceil_mode").unwrap_or(0) != 0 || mp.attr_i("storage_order").unwrap_or(0) != 0
    { return None; }
    let (conv3, r3) = match_conv_relu(c, c.concat(1, &[mp.output, r2])?, 3, 2, 2 * c0, Some(c0), 128)?;
    let (conv4, r4) = match_conv_relu(c, r3, 1, 1, c0, None, usize::MAX)?;
    Some((StemV6 { conv0, conv1, conv2, conv3, conv4 }, r4))
}

#[inline(never)]
pub(super) fn match_backbone_block<'a>(c: &Cursor<'a>, x_name: &str, expected_c_in: usize) -> Option<(BackboneBlock, &'a str, usize)> {
    let dw_raw = match_dw_conv(c, x_name)?;
    if !dw_raw.has_k(3, 3, expected_c_in) || expected_c_in > GAP_CHANNELS { return None; }
    let (sh, sw, dw_out, dw) = (dw_raw.sh, dw_raw.sw, dw_raw.out_name, dw_raw.into_dw());
    let (se, x_mid) = match c.try_match(|c| match_se(c, dw_out, expected_c_in, SeMode::Scale)) { Some((s, o)) => (Some(s), o), None => (None, dw_out) };
    let pw1 = match_dense_conv(c, x_mid)?;
    if !pw1.is_pw(expected_c_in) { return None; }
    let pw2 = match_dense_conv(c, match_gelu(c, pw1.out_name)?)?;
    if !pw2.is_pw(pw1.oc) || pw2.oc > GAP_CHANNELS { return None; }
    let (c_out, pw2_out) = (pw2.oc, pw2.out_name);
    let (has_res, out_name) = match c.try_match(|c| c.comm("Add", x_mid, pw2_out)) { Some(out) => { if c_out != expected_c_in { return None; } (true, out) } None => (false, pw2_out) };
    // PW1 (+GELU) uses `PanelWidth::auto` so 16-divisible widths hit fused 6x16 Bias+GELU ASM; PW2 uses `auto_kn`.
    let (pw1_w, pw1_b, pw2_w, pw2_b) = (pw1.pack_w(PanelWidth::auto(pw1.oc)), pw1.bias_or_zero(), pw2.pack_w(PanelWidth::auto_kn(pw2.ic, pw2.oc)), pw2.bias_or_zero());
    Some((BackboneBlock { dw, sh, sw, se, pw1_w, pw1_b, pw2_w, pw2_b, has_res }, out_name, c_out))
}

/// PP-LCNetV3 block: `DW(3x3|5x5, sh, sw) -> LAB -> HardSwish -> LAB -> optional SE -> PW(1x1) -> LAB -> HardSwish -> LAB`.
/// The pre-activation affine folds into the preceding conv; the post-activation affine runs in place.
pub(super) struct LcNetV3Block {
    dw: DwWeights, geom: Conv2d, dw_hs: Activation, lab2: (f32, f32), se: Option<SeBlock>,
    pw: PackedB, pw_bias: AlignedBuf, pw_hs: Activation, lab4: (f32, f32),
}

impl LcNetV3Block {
    #[inline] pub fn out_channels(&self) -> usize { self.pw.n }
    #[inline] pub fn strides(&self) -> (usize, usize) { (self.geom.y.stride, self.geom.x.stride) }

    /// Two-buffer ping-pong (`cur` holds input on entry and output on exit; `alt` holds the depthwise intermediate).
    #[inline(never)]
    pub fn run_pingpong(&self, pool: Option<&EnginePool>, cur: &mut AlignedBuf, alt: &mut AlignedBuf, in_hw: Hw, scratch: &mut [ThreadScratch]) -> Hw {
        let (out_hw, c, oc) = (self.geom.out_hw(in_hw), self.dw.c, self.pw.n);
        let m = out_hw.area();
        let mid = alt.acquire(m * c);
        if let Some(se) = &self.se {
            let (mut gap, mut scale) = ([0.0f32; GAP_CHANNELS], [0.0f32; GAP_CHANNELS]);
            dw_conv_nhwc(pool, cur.as_slice(), in_hw, &self.dw, &self.geom, mid, self.dw_hs, Some(&mut gap[..c]), scratch);
            for g in gap.iter_mut().take(c) { *g = *g * self.lab2.0 + self.lab2.1; }
            affine_inplace(mid, self.lab2.0, self.lab2.1);
            se.eval(&gap[..c], &mut scale[..c]);
            for px in 0..m {
                for ch in 0..c { mid[px * c + ch] *= scale[ch]; }
            }
        } else {
            dw_conv_nhwc(pool, cur.as_slice(), in_hw, &self.dw, &self.geom, mid, self.dw_hs, None, scratch);
            affine_inplace(mid, self.lab2.0, self.lab2.1);
        }
        let out = cur.acquire(m * oc);
        gemm_packed(pool, mid, &self.pw, out, m, Output::Write(Some(self.pw_bias.as_slice()), self.pw_hs));
        affine_inplace(out, self.lab4.0, self.lab4.1);
        out_hw
    }
}

#[inline(never)]
fn match_scalar_affine<'a>(c: &Cursor<'a>, inp: &str) -> Option<(&'a str, f32, f32)> {
    let (mul, scale) = c.binary_scalar("Mul", inp, 4)?;
    let (out, bias) = c.binary_scalar("Add", mul, 4)?;
    (scale.is_finite() && bias.is_finite()).then_some((out, scale, bias))
}

#[inline(never)]
fn match_hardswish_checked<'a>(c: &Cursor<'a>, inp: &str) -> Option<(&'a str, Activation)> {
    let (out, alpha, beta) = match_hardswish(c, inp)?;
    (alpha.is_finite() && beta.is_finite()).then_some((out, Activation::HardSwish { alpha, beta }))
}

#[inline(never)]
pub(super) fn match_lcnet_v3_block<'a>(c: &Cursor<'a>, x_name: &str, expected_c_in: usize) -> Option<(LcNetV3Block, &'a str, usize)> {
    let dw_raw = match_dw_conv(c, x_name)?;
    if dw_raw.c != expected_c_in || expected_c_in == 0 || expected_c_in > GAP_CHANNELS || dw_raw.kh != dw_raw.kw { return None; }
    let (kh, kw, sh, sw) = (dw_raw.kh, dw_raw.kw, dw_raw.sh, dw_raw.sw);
    if !matches!((kh, sh, sw), (3, 1, 1) | (3, 2, 1) | (3, 1, 2) | (5, 1, 1) | (5, 2, 1)) { return None; }
    let geom = Conv2d::new(ConvAxis::new(kh, sh, kh / 2), ConvAxis::new(kw, sw, kw / 2));
    let (lab1_out, s1, b1) = match_scalar_affine(c, dw_raw.out_name)?;
    let (dw_w, dw_b) = fold_scalar_affine(&dw_raw.w, dw_raw.bias.as_deref(), dw_raw.c, s1, b1)?;
    let dw = DwWeights::from_oihw(&dw_w, Some(&dw_b), dw_raw.c, kh, kw);
    let (hs_out, dw_hs) = match_hardswish_checked(c, lab1_out)?;
    let (lab2_out, s2, b2) = match_scalar_affine(c, hs_out)?;
    let (se, x_mid) = match c.try_match(|c| match_se(c, lab2_out, expected_c_in, SeMode::Scale)) { Some((s, o)) => (Some(s), o), None => (None, lab2_out) };
    let pw_raw = match_dense_conv(c, x_mid)?;
    if !pw_raw.is_pw(expected_c_in) || pw_raw.oc == 0 || pw_raw.oc > GAP_CHANNELS { return None; }
    let oc = pw_raw.oc;
    let (lab3_out, s3, b3) = match_scalar_affine(c, pw_raw.out_name)?;
    let (hs3_out, pw_hs) = match_hardswish_checked(c, lab3_out)?;
    let (out_name, s4, b4) = match_scalar_affine(c, hs3_out)?;
    let (pw_w, pw_b) = fold_scalar_affine(&pw_raw.w, pw_raw.bias.as_deref(), oc, s3, b3)?;
    let pw = PackedB::from_conv_oihw(&pw_w, oc, expected_c_in, 1, 1, PanelWidth::auto_kn(expected_c_in, oc));
    Some((LcNetV3Block { dw, geom, dw_hs, lab2: (s2, b2), se, pw, pw_bias: AlignedBuf::from_slice(&pw_b), pw_hs, lab4: (s4, b4) }, out_name, oc))
}
