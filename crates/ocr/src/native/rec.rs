//! Native NHWC inference engine for `PP-OCRv6_small_rec` and `PP-OCRv6_tiny_rec`.
//! LPT parallel execution on `EnginePool` and page-wide blocked CTC GEMM.

use std::num::NonZeroUsize;
use std::ops::Range;

use super::blocks::{
    match_backbone_block, match_dense_conv, match_dense_conv_squeeze_bn, match_dw_conv,
    match_dw_conv_squeeze_bn, match_gelu, match_hardswish, match_lcnet_v3_block, match_silu,
    match_stem_v6, BackboneBlock, Cursor, DenseConv, LcNetV3Block, RawDenseConv, StemInput, StemV6,
};
use super::conv::{
    avgpool_3x2_nhwc, conv_dense_row, dw_conv_nhwc, layernorm_rows, svtr_mha_head_from_qkv,
    Conv2d, ConvAxis, DwWeights, Hw, InGrid, OutRow,
};
use super::gemm::{ctc_argmax_cond_softmax, gemm_packed, Activation, Output, PackedB, PanelWidth};
use super::onnx::{parse_onnx, Broadcast};
use super::pool::{ensure_vec, par_or_single, par_or_single_with, AlignedBuf, EnginePool, ThreadScratch};
use crate::geom::Strip;
use crate::simd_img::{crop_line_nhwc, REC_H};
use crate::{CancelToken, ImageRef, OcrError};

/// Maximum padded pixel columns (`chunk.len() * bw`) in one recognition batch, bounding peak
/// input and CTC output tensor memory on wide/dense pages while still batching normal lines.
const MAX_REC_BATCH_WIDTH: usize = 4096;

/// One validated line scheduled for recognition (`width <= t_steps * 8`, `padded_width = t_steps * 8`).
pub(crate) struct PlannedLine<'a> {
    pub strip: &'a Strip,
    width: NonZeroUsize,
    t_steps: NonZeroUsize,
}

impl<'a> PlannedLine<'a> {
    #[inline] pub fn width(&self) -> usize { self.width.get() }
    #[inline] pub fn t_steps(&self) -> usize { self.t_steps.get() }
    #[inline] pub fn padded_width(&self) -> usize { self.t_steps.get() * 8 }
}

/// Validated recognition schedule shared between native and `rten` backends (same batch padding so
/// `ReduceMean` is bit-exact, plus a construction-guaranteed duplicate-free `asc_order` permutation).
pub(crate) struct RecBatchPlan<'a> {
    lines: Vec<PlannedLine<'a>>,
    asc_order: Vec<usize>,
    chunks: Vec<Range<usize>>,
}

impl<'a> RecBatchPlan<'a> {
    pub fn new(boxes: &'a [(Strip, f32)], max_batch: usize) -> Self {
        let max_batch = max_batch.max(1);
        let widths: Vec<usize> = boxes
            .iter()
            .map(|(q, _)| ((REC_H as f32 * q.length() / q.thickness().max(1.0)).round() as usize).clamp(16, 4000))
            .collect();
        let mut asc_order: Vec<usize> = (0..boxes.len()).collect();
        asc_order.sort_by_key(|&i| widths[i]);

        let padded = |w: usize| w.max(64).next_multiple_of(8);
        let mut chunks = Vec::new();
        let mut line_t = vec![0usize; boxes.len()];
        let mut start = 0;
        while start < asc_order.len() {
            let mut end = start + 1;
            while end < asc_order.len() && end - start < max_batch {
                let bw = padded(widths[asc_order[end]]);
                if (end - start + 1) * bw > MAX_REC_BATCH_WIDTH { break; }
                end += 1;
            }
            let bw = padded(widths[asc_order[end - 1]]);
            for &i in &asc_order[start..end] { line_t[i] = bw / 8; }
            chunks.push(start..end);
            start = end;
        }
        let lines = boxes
            .iter()
            .zip(widths)
            .zip(line_t)
            .map(|(((strip, _), w), t)| PlannedLine {
                strip,
                width: NonZeroUsize::new(w).unwrap(),
                t_steps: NonZeroUsize::new(t).unwrap(),
            })
            .collect();
        Self { lines, asc_order, chunks }
    }

    #[inline] pub fn len(&self) -> usize { self.lines.len() }
    #[inline] pub fn lines(&self) -> &[PlannedLine<'a>] { &self.lines }
    #[inline] pub fn chunks(&self) -> impl Iterator<Item = &[usize]> { self.chunks.iter().map(|r| &self.asc_order[r.clone()]) }
    #[inline] pub fn chunk_slices(&self) -> Vec<&[usize]> { self.chunks().collect() }
}

#[derive(Default)]
struct LineBufs { a: AlignedBuf, b: AlignedBuf, c: AlignedBuf, qkv: AlignedBuf }

#[derive(Default)]
pub(crate) struct RecArena {
    hidden_page: AlignedBuf,
    scratch: Vec<ThreadScratch>,
    line_bufs: Vec<LineBufs>,
}

impl RecArena {
    fn ensure_scratch(&mut self, n: usize) { ensure_vec(&mut self.scratch, n); ensure_vec(&mut self.line_bufs, n); }

    #[inline(never)]
    pub fn trim_outliers(&mut self) {
        const MAX_LINE: usize = 1_048_576; // 4 MiB
        self.hidden_page.shrink_if_gt(MAX_LINE);
        for s in &mut self.scratch { s.trim(524_288); }
        for lb in &mut self.line_bufs {
            for b in [&mut lb.a, &mut lb.b, &mut lb.c] { b.shrink_if_gt(MAX_LINE); }
            lb.qkv.shrink_if_gt(524_288);
        }
    }
}

struct Linear { w: PackedB, bias: AlignedBuf }
impl Linear {
    #[inline(never)]
    fn from_pw_conv(rc: RawDenseConv<'_>, ic: usize) -> Option<Self> {
        rc.is_pw(ic).then(|| Linear { w: rc.pack_w(PanelWidth::auto_kn(rc.ic, rc.oc)), bias: rc.bias_or_zero() })
    }
    fn run(&self, pool: Option<&EnginePool>, inp: &[f32], out: &mut [f32], rows: usize, act: Activation) {
        gemm_packed(pool, inp, &self.w, out, rows, Output::Write(Some(self.bias.as_slice()), act));
    }
    fn add(&self, pool: Option<&EnginePool>, inp: &[f32], out: &mut [f32], rows: usize) {
        gemm_packed(pool, inp, &self.w, out, rows, Output::Add(self.bias.as_slice()));
    }
}

struct LayerNorm { gamma: AlignedBuf, beta: AlignedBuf, eps: f32 }
impl LayerNorm {
    fn run(&self, inp: &[f32], rows: usize, d: usize, out: &mut [f32]) {
        layernorm_rows(inp, rows, d, self.gamma.as_slice(), self.beta.as_slice(), self.eps, out);
    }
}

struct SvtrBlock { ln1: LayerNorm, qkv: Linear, num_heads: usize, scale: f32, proj: Linear, ln2: LayerNorm, ffn1: Linear, ffn2: Linear }
enum RecStem { V6(Box<StemV6>), LcNetV3(DenseConv), Tiny { conv0: DenseConv, conv1: DenseConv } }
enum RecBackbone { V6(Vec<BackboneBlock>), LcNetV3(Vec<LcNetV3Block>) }
enum RecNeck {
    SmallSvtr { shortcut: Linear, proj_in: Linear, local_dw: DwWeights, svtr: Box<[SvtrBlock; 2]>, final_ln: LayerNorm },
    V5Svtr { conv_in: DenseConv, proj_in: Linear, svtr: Box<[SvtrBlock; 2]>, final_ln: LayerNorm, proj_out: Linear, conv_out: DenseConv, head: Linear },
    TinyNeck { dw: DwWeights, dw_hs: Activation, pw: Linear, pw_hs: Activation, lin0: Linear },
}

pub(crate) struct NativeRecModel { stem: RecStem, blocks: RecBackbone, neck: RecNeck, ctc: Linear }
pub(crate) struct RecognizedPage { classes: Vec<u32>, probs: Vec<f32>, offsets: Vec<usize> }

impl RecognizedPage {
    /// Per-timestep `(class, prob)` tokens for line `i` together with its timestep count.
    #[inline]
    pub fn line_tokens(&self, i: usize) -> (usize, impl Iterator<Item = (usize, f32)> + '_) {
        let range = self.offsets[i]..self.offsets[i + 1];
        (range.len(), self.classes[range.clone()].iter().zip(&self.probs[range]).map(|(&c, &p)| (c as usize, p)))
    }
}

impl NativeRecModel { pub fn num_classes(&self) -> usize { self.ctc.w.n } }

// ---------- Graph Matchers ----------

#[inline(never)]
fn match_linear<'a>(c: &Cursor<'a>, inp: &str, exp_k: usize, exp_n: Option<usize>, panel: Option<PanelWidth>) -> Option<(Linear, &'a str)> {
    let mm = c.next_op("MatMul").filter(|n| n.inputs[0] == inp)?;
    let (&[k, n], ws) = c.init_f32(mm.inputs[1])? else { return None };
    if k != exp_k || k > 1024 || n > 65_536 || exp_n.is_some_and(|e| n != e) { return None; }
    let (out, bs) = c.binary_init_f32("Add", mm.output, Broadcast::LastAxis { rank: 3, len: n })?;
    Some((Linear { w: PackedB::from_matmul_kn(ws, k, n, panel.unwrap_or_else(|| PanelWidth::auto_kn(k, n))), bias: AlignedBuf::from_slice(bs) }, out))
}

#[inline(never)]
fn match_reduce_mean_last<'a>(c: &Cursor<'a>, inp: &str) -> Option<&'a str> {
    c.unary_node("ReduceMean", inp)
        .filter(|n| n.attr_ints("axes") == Some(&[-1]) && n.attr_i("keepdims").unwrap_or(1) == 1)
        .map(|n| n.output)
}

#[inline(never)]
fn match_reshape_vec_param<'a>(c: &Cursor<'a>, d: usize) -> Option<(&'a str, &'a [f32])> {
    let n = c.next_op("Reshape").filter(|n| n.inputs.len() == 2 && n.attr_i("allowzero").unwrap_or(0) == 0)?;
    let vals = c.init_f32_1d(n.inputs[0], d)?;
    if c.init_i64_1d(n.inputs[1])? != [-1] { return None; }
    Some((n.output, vals))
}

#[inline(never)]
fn match_layernorm<'a>(c: &Cursor<'a>, inp: &str, d: usize) -> Option<(LayerNorm, &'a str)> {
    let sub = c.binary("Sub", inp, match_reduce_mean_last(c, inp)?)?;
    let (pow, exp) = c.binary_scalar("Pow", sub, 3)?;
    if !exp.is_finite() || (exp - 2.0).abs() > 1e-5 { return None; }
    let (add_eps, eps) = c.binary_scalar("Add", match_reduce_mean_last(c, pow)?, 3)?;
    if !(eps.is_finite() && eps > 0.0) { return None; }
    let sd = c.unary("Sqrt", add_eps)?;
    let (out, gamma, beta) = if c.peek().is_some_and(|n| n.op_type == "Shape") {
        let shape = match_shape(c, inp)?;
        let _unused_shape_dim = match_slice(c, shape, 2, 3)?;
        let (gamma_name, gamma) = match_reshape_vec_param(c, d)?;
        let (beta_name, beta) = match_reshape_vec_param(c, d)?;
        let dv = c.binary("Div", sub, sd)?;
        let mul = c.comm("Mul", dv, gamma_name)?;
        let out = c.comm("Add", mul, beta_name)?;
        (out, gamma, beta)
    } else {
        let dv = c.binary("Div", sub, sd)?;
        let (mul, gamma) = c.binary_init_f32("Mul", dv, Broadcast::LastAxis { rank: 3, len: d })?;
        let (out, beta) = c.binary_init_f32("Add", mul, Broadcast::LastAxis { rank: 3, len: d })?;
        (out, gamma, beta)
    };
    Some((LayerNorm { gamma: AlignedBuf::from_slice(gamma), beta: AlignedBuf::from_slice(beta), eps }, out))
}

#[inline(never)]
fn match_shape<'a>(c: &Cursor<'a>, inp: &str) -> Option<&'a str> {
    c.unary_node("Shape", inp).filter(|n| !n.has_attr("start") && !n.has_attr("end")).map(|n| n.output)
}

#[inline(never)]
fn match_avgpool_3x2<'a>(c: &Cursor<'a>, inp: &str) -> Option<&'a str> {
    let ap = c.unary_node("AveragePool", inp)?;
    if ap.attr_ints("kernel_shape") != Some(&[3, 2]) || ap.attr_ints("strides") != Some(&[3, 2])
        || ap.attr_ints("pads").unwrap_or(&[0; 4]) != [0; 4] || ap.attr_i("ceil_mode").unwrap_or(0) != 0
        || ap.attr_i("count_include_pad").unwrap_or(0) != 0 || ap.attr_s("auto_pad").unwrap_or("NOTSET") != "NOTSET"
        || (ap.has_attr("dilations") && ap.attr_ints("dilations") != Some(&[1, 1]))
    { return None; }
    Some(ap.output)
}

#[inline(never)]
fn match_slice<'a>(c: &Cursor<'a>, inp: &str, start: i64, end: i64) -> Option<&'a str> {
    let s = c.next_op("Slice")?;
    let ok = if c.graph.opset < 10 {
        let axes_ok = s.attr_ints("axes").unwrap_or(&[0]) == [0];
        let steps_ok = !s.has_attr("steps") || s.attr_ints("steps") == Some(&[1]);
        s.inputs.len() == 1 && s.inputs[0] == inp && axes_ok && steps_ok
            && s.attr_ints("starts") == Some(&[start]) && s.attr_ints("ends") == Some(&[end])
    } else {
        s.inputs.len() >= 4 && s.inputs[0] == inp && c.init_i64_1d(s.inputs[1])? == [start] && c.init_i64_1d(s.inputs[2])? == [end]
            && c.init_i64_1d(s.inputs[3])? == [0] && (s.inputs.len() < 5 || c.init_i64_1d(s.inputs[4])? == [1])
    };
    ok.then_some(s.output)
}
fn match_sq_slice<'a>(c: &Cursor<'a>, inp: &str, idx: i64) -> Option<&'a str> { c.unary_attr_ints("Squeeze", match_slice(c, inp, idx, idx + 1)?, "axes", &[0]) }

#[inline(never)]
fn match_reshape<'a>(c: &Cursor<'a>, inp: &str) -> Option<(&'a str, &'a str)> {
    let n = c.next_op("Reshape").filter(|n| n.inputs.len() == 2 && n.inputs[0] == inp && n.attr_i("allowzero").unwrap_or(0) == 0)?;
    Some((n.output, n.inputs[1]))
}

#[inline(never)]
fn match_svtr_block<'a>(c: &Cursor<'a>, x: &str, dim: usize) -> Option<(SvtrBlock, &'a str)> {
    let (ln1, ln1_out) = match_layernorm(c, x, dim)?;
    let (qkv, qkv_out) = match_linear(c, ln1_out, dim, Some(3 * dim), None)?;
    let (rsh_out_0, rsh_shape) = match_reshape(c, qkv_out)?;
    let &[0, -1, 3, nh, hd] = c.init_i64_1d(rsh_shape)? else { return None };
    let (num_heads, head_dim) = (usize::try_from(nh).ok()?, usize::try_from(hd).ok()?);
    if num_heads.checked_mul(head_dim)? != dim { return None; }
    let qkv_t = c.transpose(rsh_out_0, &[2, 0, 3, 1, 4])?;
    let q = match_sq_slice(c, qkv_t, 0)?;
    let (q_mul, scale) = c.binary_scalar("Mul", q, 4)?;
    if !scale.is_finite() { return None; }
    let q_rsh = if c.peek().is_some_and(|n| n.op_type == "Shape") {
        let q_shape_node = match_shape(c, q)?;
        let (q_rsh, q_shape) = match_reshape(c, q_mul)?;
        if q_shape != q_shape_node { return None; }
        q_rsh
    } else {
        let (q_add, offset) = c.binary_scalar("Add", q_mul, 4)?;
        if !offset.is_finite() || offset != 0.0 { return None; }
        q_add
    };
    let (k, v) = (match_sq_slice(c, qkv_t, 1)?, match_sq_slice(c, qkv_t, 2)?);
    let qk = c.binary("MatMul", q_rsh, c.transpose(k, &[0, 1, 3, 2])?)?;
    let av = c.binary("MatMul", c.unary_attr_i("Softmax", qk, "axis", 3)?, v)?;
    let (rsh_out, shape_name) = match_reshape(c, c.transpose(av, &[0, 2, 1, 3])?)?;
    if c.init_i64_1d(shape_name)? != [0, -1, dim as i64] { return None; }
    let (proj, proj_out) = match_linear(c, rsh_out, dim, Some(dim), None)?;
    let res1 = c.comm("Add", x, proj_out)?;
    let (ln2, ln2_out) = match_layernorm(c, res1, dim)?;
    let (ffn1, ffn1_out) = match_linear(c, ln2_out, dim, None, None)?;
    let (ffn2, ffn2_out) = match_linear(c, match_silu(c, ffn1_out)?, ffn1.w.n, Some(dim), None)?;
    Some((SvtrBlock { ln1, qkv, num_heads, scale, proj, ln2, ffn1, ffn2 }, c.comm("Add", res1, ffn2_out)?))
}

#[inline(never)]
fn match_backbone<'a>(c: &Cursor<'a>, mut cur: &'a str, mut cur_c: usize) -> Option<(Vec<BackboneBlock>, &'a str, usize)> {
    let mut blocks = Vec::new();
    while c.peek().is_some_and(|n| n.op_type == "Conv") {
        let (blk, out, out_c) = match_backbone_block(c, cur, cur_c)?;
        if blk.sw != 1 { return None; }
        blocks.push(blk);
        (cur, cur_c) = (out, out_c);
    }
    if blocks.iter().filter(|b| b.sh == 2).count() != 2 { return None; }
    Some((blocks, match_avgpool_3x2(c, cur)?, cur_c))
}

#[inline(never)]
fn match_pw_silu<'a>(c: &Cursor<'a>, inp: &str, ic: usize, exp_oc: Option<usize>) -> Option<(Linear, &'a str, usize)> {
    let rc = match_dense_conv(c, inp)?;
    if exp_oc.is_some_and(|o| rc.oc != o) { return None; }
    let (oc, out) = (rc.oc, match_silu(c, rc.out_name)?);
    Some((Linear::from_pw_conv(rc, ic)?, out, oc))
}

#[inline(never)]
fn match_small_neck<'a>(c: &Cursor<'a>, pool_out: &str, cur_c: usize) -> Option<(RecNeck, &'a str, usize)> {
    let (shortcut, sc_silu, svtr_dim) = match_pw_silu(c, pool_out, cur_c, None)?;
    let (proj_in, pin_silu, _) = match_pw_silu(c, pool_out, cur_c, Some(svtr_dim))?;
    let dw_raw = match_dw_conv(c, pin_silu)?;
    if !dw_raw.has_k(1, 7, svtr_dim) { return None; }
    let (dw_silu, local_dw) = (match_silu(c, dw_raw.out_name)?, dw_raw.into_dw());
    let local_add = c.comm("Add", pin_silu, dw_silu)?;

    let (seq_len, sl2) = (match_sq_slice(c, match_shape(c, local_add)?, 3)?, match_slice(c, match_shape(c, local_add)?, 0, 2)?);
    let cat_s = c.next_op("Concat")?;
    if cat_s.inputs.len() != 2 || cat_s.inputs[0] != sl2 || cat_s.attr_i("axis")? != 0 || c.init_i64_1d(cat_s.inputs[1])? != [-1] { return None; }
    let (rsh_in, rsh_in_shape) = match_reshape(c, local_add)?;
    if rsh_in_shape != cat_s.output { return None; }
    let tr = c.transpose(rsh_in, &[0, 2, 1])?;
    let (svtr0, s0_out) = match_svtr_block(c, tr, svtr_dim)?;
    let (svtr1, s1_out) = match_svtr_block(c, s0_out, svtr_dim)?;
    let (final_ln, fln_out) = match_layernorm(c, s1_out, svtr_dim)?;

    let usq = c.unary_attr_ints("Unsqueeze", seq_len, "axes", &[0])?;
    let cat_r = c.next_op("Concat")?;
    if cat_r.inputs.len() != 4 || cat_r.attr_i("axis")? != 0 || cat_r.inputs[2] != usq
        || c.init_i64_1d(cat_r.inputs[0])? != [0] || c.init_i64_1d(cat_r.inputs[1])? != [1] || c.init_i64_1d(cat_r.inputs[3])? != [svtr_dim as i64]
    { return None; }
    let (rsh_back, rsh_back_shape) = match_reshape(c, fln_out)?;
    if rsh_back_shape != cat_r.output { return None; }
    let tr_b = c.transpose(rsh_back, &[0, 3, 1, 2])?;
    let tr_ctc = c.transpose(c.unary_attr_ints("Squeeze", c.comm("Add", tr_b, sc_silu)?, "axes", &[2])?, &[0, 2, 1])?;
    Some((RecNeck::SmallSvtr { shortcut, proj_in, local_dw, svtr: Box::new([svtr0, svtr1]), final_ln }, tr_ctc, svtr_dim))
}

#[inline(never)]
fn match_tiny_neck<'a>(c: &Cursor<'a>, pool_out: &str, cur_c: usize) -> Option<(RecNeck, &'a str, usize)> {
    let tr1 = c.transpose(c.transpose(c.unary_attr_ints("Squeeze", pool_out, "axes", &[2])?, &[0, 2, 1])?, &[0, 2, 1])?;
    let dw_raw = match_dw_conv_squeeze_bn(c, c.unary_attr_ints("Unsqueeze", tr1, "axes", &[2])?)?;
    if !dw_raw.has_k(1, 5, cur_c) { return None; }
    let ((hs1, a1, b1), dw) = (match_hardswish(c, dw_raw.out_name)?, dw_raw.into_dw());
    let pw_raw = match_dense_conv_squeeze_bn(c, c.unary_attr_ints("Unsqueeze", hs1, "axes", &[2])?)?;
    if pw_raw.oc != cur_c { return None; }
    let ((hs2, a2, b2), pw) = (match_hardswish(c, pw_raw.out_name)?, Linear::from_pw_conv(pw_raw, cur_c)?);
    let (lin0, l0_out) = match_linear(c, c.transpose(hs2, &[0, 2, 1])?, cur_c, None, None)?;
    let k_ctc = lin0.w.n;
    Some((RecNeck::TinyNeck { dw, dw_hs: Activation::HardSwish { alpha: a1, beta: b1 }, pw, pw_hs: Activation::HardSwish { alpha: a2, beta: b2 }, lin0 }, l0_out, k_ctc))
}

#[inline(never)]
fn match_tiny_stem<'a>(c: &Cursor<'a>, inp: &str) -> Option<(RecStem, &'a str, usize)> {
    let rc0 = match_dense_conv(c, inp)?;
    if !rc0.is_dense(3, 2, 3) { return None; }
    let rc1 = match_dense_conv(c, match_gelu(c, rc0.out_name)?)?;
    if !rc1.is_dense(3, 2, rc0.oc) { return None; }
    let (out, ch) = (rc1.out_name, rc1.oc);
    Some((RecStem::Tiny { conv0: rc0.into_dense(), conv1: rc1.into_dense() }, out, ch))
}

#[inline(never)]
fn match_lcnet_v3_stem<'a>(c: &Cursor<'a>, inp: &str) -> Option<(RecStem, &'a str, usize)> {
    let rc = match_dense_conv(c, inp)?;
    if !rc.is_dense(3, 2, 3) || rc.oc == 0 { return None; }
    let (out, ch) = (rc.out_name, rc.oc);
    Some((RecStem::LcNetV3(rc.into_dense()), out, ch))
}

#[inline(never)]
fn match_lcnet_v3_backbone<'a>(c: &Cursor<'a>, mut cur: &'a str, mut cur_c: usize) -> Option<(Vec<LcNetV3Block>, &'a str, usize)> {
    let (mut blocks, mut h, mut w_div) = (Vec::new(), REC_H / 2, 2usize);
    while c.peek().is_some_and(|n| n.op_type == "Conv") {
        let (blk, out, out_c) = match_lcnet_v3_block(c, cur, cur_c)?;
        let (sh, sw) = blk.strides();
        if !h.is_multiple_of(sh) { return None; }
        h /= sh;
        w_div = w_div.checked_mul(sw)?;
        blocks.push(blk);
        (cur, cur_c) = (out, out_c);
    }
    if h != 3 || w_div != 4 || blocks.is_empty() { return None; }
    Some((blocks, match_avgpool_3x2(c, cur)?, cur_c))
}

#[inline(never)]
fn match_v5_neck<'a>(c: &Cursor<'a>, pool_out: &str, cur_c: usize) -> Option<(RecNeck, &'a str, usize)> {
    let pool_unsq = c.unary_attr_ints("Unsqueeze", pool_out, "axes", &[0])?;
    let (pool_add, zero) = c.binary_scalar("Add", pool_unsq, 5)?;
    if !zero.is_finite() || zero != 0.0 { return None; }
    let pool = c.unary_attr_ints("Squeeze", pool_add, "axes", &[0])?;

    let rc1 = match_dense_conv(c, pool)?;
    if !(rc1.kh == 1 && rc1.kw == 3 && rc1.sh == 1 && rc1.sw == 1 && rc1.ic == cur_c) { return None; }
    let h0 = rc1.oc;
    let swish0 = match_silu(c, rc1.out_name)?;
    let conv_in = rc1.into_dense();
    let rc2 = match_dense_conv(c, swish0)?;
    if !rc2.is_pw(h0) { return None; }
    let dim = rc2.oc;
    let swish1 = match_silu(c, rc2.out_name)?;
    let proj_in = Linear::from_pw_conv(rc2, h0)?;

    let shape_a = match_shape(c, swish1)?;
    let seq_len = match_sq_slice(c, shape_a, 3)?;
    let shape_b = match_shape(c, swish1)?;
    let sl2 = match_slice(c, shape_b, 0, 2)?;
    let cat_s = c.next_op("Concat")?;
    if cat_s.inputs.len() != 2 || cat_s.inputs[0] != sl2 || cat_s.attr_i("axis")? != 0 || c.init_i64_1d(cat_s.inputs[1])? != [-1] { return None; }
    let (rsh_in, rsh_in_shape) = match_reshape(c, swish1)?;
    if rsh_in_shape != cat_s.output { return None; }
    let tr = c.transpose(rsh_in, &[0, 2, 1])?;
    let (svtr0, s0_out) = match_svtr_block(c, tr, dim)?;
    let (svtr1, s1_out) = match_svtr_block(c, s0_out, dim)?;
    let (final_ln, fln_out) = match_layernorm(c, s1_out, dim)?;

    // Reassemble [1, T, dim] -> [1, dim, 1, T] through four scalar Reshape/Unsqueeze/Concat shape entries.
    let mut scalar_names = Vec::with_capacity(4);
    for expected in [Some(0i64), Some(1), None, Some(dim as i64)] {
        let r = c.next_op("Reshape").filter(|n| n.inputs.len() == 2 && n.attr_i("allowzero").unwrap_or(0) == 0)?;
        if !c.init_i64_1d(r.inputs[1])?.is_empty() { return None; }
        match expected {
            Some(v) => if c.init_i64_scalar(r.inputs[0]) != Some(v) { return None; },
            None => if r.inputs[0] != seq_len { return None; },
        }
        scalar_names.push(r.output);
    }
    let mut parts = Vec::with_capacity(4);
    for name in scalar_names { parts.push(c.unary_attr_ints("Unsqueeze", name, "axes", &[0])?); }
    let cat = c.next_op("Concat")?;
    if cat.attr_i("axis") != Some(0) || cat.inputs.len() != 4 || cat.inputs != parts { return None; }
    let (rsh_back, rsh_shape) = match_reshape(c, fln_out)?;
    if rsh_shape != cat.output { return None; }
    let tr_b = c.transpose(rsh_back, &[0, 3, 1, 2])?;

    let rc3 = match_dense_conv(c, tr_b)?;
    if !rc3.is_pw(dim) || rc3.oc != cur_c { return None; }
    let swish4 = match_silu(c, rc3.out_name)?;
    let proj_out = Linear::from_pw_conv(rc3, dim)?;
    let cat_all = c.concat(1, &[pool, swish4])?;
    let rc4 = match_dense_conv(c, cat_all)?;
    if !(rc4.kh == 1 && rc4.kw == 3 && rc4.sh == 1 && rc4.sw == 1 && rc4.ic == 2 * cur_c) { return None; }
    let h1 = rc4.oc;
    let swish5 = match_silu(c, rc4.out_name)?;
    let conv_out = rc4.into_dense();
    let rc5 = match_dense_conv(c, swish5)?;
    if !rc5.is_pw(h1) { return None; }
    let ctc_k = rc5.oc;
    let swish6 = match_silu(c, rc5.out_name)?;
    let head = Linear::from_pw_conv(rc5, h1)?;
    let out_sq = c.unary_attr_ints("Squeeze", swish6, "axes", &[2])?;
    let out_tr = c.transpose(out_sq, &[0, 2, 1])?;
    Some((RecNeck::V5Svtr { conv_in, proj_in, svtr: Box::new([svtr0, svtr1]), final_ln, proj_out, conv_out, head }, out_tr, ctc_k))
}

/// Strictly match and compile supported recognition graphs; `None` falls back to `rten`.
#[inline(never)]
pub(crate) fn try_load_rec(onnx_bytes: &[u8]) -> Option<NativeRecModel> {
    let graph = parse_onnx(onnx_bytes)?;
    let c = Cursor::new(&graph);
    let (stem, blocks, neck, neck_out, ctc_k) = if let Some((stem, stem_out)) = c.try_match(|c| match_stem_v6(c, graph.input)) {
        let stem_c = stem.conv4.w.n;
        let (bb, pool_out, cur_c) = match_backbone(&c, stem_out, stem_c)?;
        let (neck, neck_out, ctc_k) = match_small_neck(&c, pool_out, cur_c)?;
        (RecStem::V6(Box::new(stem)), RecBackbone::V6(bb), neck, neck_out, ctc_k)
    } else if let Some((stem, bb, neck, neck_out, ctc_k)) = c.try_match(|c| {
        let (stem, stem_out, stem_c) = match_lcnet_v3_stem(c, graph.input)?;
        let (bb, pool_out, cur_c) = match_lcnet_v3_backbone(c, stem_out, stem_c)?;
        let (neck, neck_out, ctc_k) = match_v5_neck(c, pool_out, cur_c)?;
        Some((stem, bb, neck, neck_out, ctc_k))
    }) {
        (stem, RecBackbone::LcNetV3(bb), neck, neck_out, ctc_k)
    } else {
        let (stem, stem_out, stem_c) = match_tiny_stem(&c, graph.input)?;
        let (bb, pool_out, cur_c) = match_backbone(&c, stem_out, stem_c)?;
        let (neck, neck_out, ctc_k) = match_tiny_neck(&c, pool_out, cur_c)?;
        (stem, RecBackbone::V6(bb), neck, neck_out, ctc_k)
    };
    let (ctc, logits) = match_linear(&c, neck_out, ctc_k, None, Some(PanelWidth::N16))?;
    (c.unary_attr_i("Softmax", logits, "axis", 2)? == graph.output && c.is_eof()).then_some(NativeRecModel { stem, blocks, neck, ctc })
}

// ---------- Execution ----------

impl NativeRecModel {
    /// Run recognition for all planned lines on a page (LPT-ordered via reversed `plan.asc_order`,
    /// inter-line or intra-line parallel, followed by one page-wide blocked CTC GEMM + online softmax).
    #[inline(never)]
    pub fn recognize_page(&self, pool: &EnginePool, img: ImageRef<'_>, plan: &RecBatchPlan<'_>, arena: &mut RecArena, cancel: &CancelToken, allowed_mask: Option<&[u16]>) -> Result<RecognizedPage, OcrError> {
        let (n_lines, nt, k) = (plan.len(), pool.num_threads(), self.ctc.w.k);
        arena.ensure_scratch(nt);
        let too_large = || OcrError::InvalidImage("recognition page too large".into());
        let (mut offsets, mut total_t) = (Vec::with_capacity(n_lines + 1), 0usize);
        for line in &plan.lines { offsets.push(total_t); total_t = total_t.checked_add(line.t_steps()).ok_or_else(too_large)?; }
        offsets.push(total_t);
        let hidden_len = total_t.checked_mul(k).filter(|&n| n <= isize::MAX as usize / size_of::<f32>()).ok_or_else(too_large)?;
        let mut is_line_start = vec![false; total_t];
        for &off in &offsets[..n_lines] { is_line_start[off] = true; }
        arena.hidden_page.ensure_len(hidden_len);

        // `plan.asc_order` is ascending by width (and therefore `padded_width`); reversing schedules longest lines first.
        if n_lines < nt {
            for &li in plan.asc_order.iter().rev() {
                cancel.check()?;
                let out = &mut arena.hidden_page.as_mut_slice()[offsets[li] * k..offsets[li + 1] * k];
                self.run_line(Some(pool), img, &plan.lines[li], out, &mut arena.line_bufs[0], &mut arena.scratch);
            }
        } else {
            assert!(arena.line_bufs.len() >= nt && arena.scratch.len() >= nt);
            let (hidden_addr, lines, scratch) = (arena.hidden_page.as_mut_ptr() as usize, arena.line_bufs.as_mut_ptr() as usize, arena.scratch.as_mut_ptr() as usize);
            pool.par_for(n_lines, |tid, task_idx| {
                if cancel.is_cancelled() { return; }
                let li = plan.asc_order[n_lines - 1 - task_idx];
                // SAFETY: `plan.asc_order` is a duplicate-free permutation of `0..n_lines`, so every
                // `li` owns a disjoint slice of `hidden_page`, and `tid < nt` owns unique scratch slots.
                unsafe {
                    let out = std::slice::from_raw_parts_mut((hidden_addr as *mut f32).add(offsets[li] * k), (offsets[li + 1] - offsets[li]) * k);
                    self.run_line(None, img, &plan.lines[li], out, &mut *(lines as *mut LineBufs).add(tid), std::slice::from_mut(&mut *(scratch as *mut ThreadScratch).add(tid)));
                }
            });
        }
        cancel.check()?;
        let (mut classes, mut probs) = (vec![0u32; total_t], vec![0.0f32; total_t]);
        ctc_argmax_cond_softmax(pool, arena.hidden_page.as_slice(), &self.ctc.w, self.ctc.bias.as_slice(), total_t, &is_line_start, allowed_mask, &mut classes, &mut probs, &mut arena.scratch, cancel);
        cancel.check()?;
        Ok(RecognizedPage { classes, probs, offsets })
    }

    #[inline(never)]
    fn run_line(&self, pool: Option<&EnginePool>, img: ImageRef<'_>, line: &PlannedLine<'_>, out_hidden: &mut [f32], lb: &mut LineBufs, scratch: &mut [ThreadScratch]) {
        let (wi, bw) = (line.width(), line.padded_width());
        let mut hw = match &self.stem {
            RecStem::V6(stem) => {
                let hw = Hw::new(REC_H / 4, bw / 4);
                crop_line_nhwc(img, line.strip, wi, bw, lb.b.acquire(REC_H * bw * 3));
                let dst = lb.a.acquire(hw.area() * stem.conv4.w.n).as_mut_ptr() as usize;
                let src = lb.b.as_slice();
                par_or_single_with(pool, scratch, hw.w.div_ceil(64), |sc, tile| {
                    let x = tile * 64;
                    unsafe { stem.run_tile(StemInput::F32 { data: src, hw: Hw::new(REC_H, bw) }, 0..hw.h, x..(x + 64).min(hw.w), dst as *mut f32, sc) };
                });
                hw
            }
            RecStem::LcNetV3(conv) => {
                crop_line_nhwc(img, line.strip, wi, bw, lb.b.acquire(REC_H * bw * 3));
                tiny_conv(pool, &lb.b, &mut lb.a, Hw::new(REC_H, bw), conv, Activation::None);
                Hw::new(REC_H / 2, bw / 2)
            }
            RecStem::Tiny { conv0, conv1 } => {
                // Crop into `lb.a` (same capacity as `conv1` output) so `lb.c` stays tiny for `TinyNeck`.
                crop_line_nhwc(img, line.strip, wi, bw, lb.a.acquire(REC_H * bw * 3));
                tiny_conv(pool, &lb.a, &mut lb.b, Hw::new(REC_H, bw), conv0, Activation::Gelu);
                tiny_conv(pool, &lb.b, &mut lb.a, Hw::new(REC_H / 2, bw / 2), conv1, Activation::None);
                Hw::new(REC_H / 4, bw / 4)
            }
        };
        match &self.blocks {
            RecBackbone::V6(blocks) => { for blk in blocks { hw = blk.run_pingpong(pool, &mut lb.a, &mut lb.b, hw, scratch); } }
            RecBackbone::LcNetV3(blocks) => { for blk in blocks { hw = blk.run_pingpong(pool, &mut lb.a, &mut lb.b, hw, scratch); } }
        }
        debug_assert_eq!(hw.h, 3);
        let channels = match &self.blocks {
            RecBackbone::V6(blocks) => blocks.last().map_or(0, |b| b.pw2_w.n),
            RecBackbone::LcNetV3(blocks) => blocks.last().map_or(0, |b| b.out_channels()),
        };
        let tlen = hw.w / 2;
        avgpool_3x2_nhwc(lb.a.as_slice(), hw.w, channels, lb.b.acquire(tlen * channels));
        // Below 64 steps the barriers cost more than parallelizing attention saves.
        let neck_pool = pool.filter(|_| tlen >= 64);
        match &self.neck {
            RecNeck::SmallSvtr { shortcut, proj_in, local_dw, svtr, final_ln } => {
                let dim = shortcut.w.n;
                shortcut.run(neck_pool, lb.b.as_slice(), lb.a.acquire(tlen * dim), tlen, Activation::Silu);
                proj_in.run(neck_pool, lb.b.as_slice(), lb.c.acquire(tlen * dim), tlen, Activation::Silu);
                let local_geom = Conv2d::new(ConvAxis::new(1, 1, 0), ConvAxis::new(7, 1, 3));
                dw_conv_nhwc(None, lb.c.as_slice(), Hw::new(1, tlen), local_dw, &local_geom, lb.b.acquire(tlen * dim), Activation::Silu, None, scratch);
                add_inplace(lb.b.as_mut_slice(), lb.c.as_slice(), tlen * dim);
                for blk in svtr.iter() {
                    blk.ln1.run(lb.b.as_slice(), tlen, dim, lb.c.as_mut_slice());
                    blk.qkv.run(neck_pool, lb.c.as_slice(), lb.qkv.acquire(tlen * 3 * dim), tlen, Activation::None);
                    blk.attention(neck_pool, lb.qkv.as_slice(), tlen, lb.c.as_mut_slice(), scratch);
                    blk.proj.add(neck_pool, lb.c.as_slice(), lb.b.as_mut_slice(), tlen);
                    blk.ln2.run(lb.b.as_slice(), tlen, dim, lb.c.as_mut_slice());
                    blk.ffn1.run(neck_pool, lb.c.as_slice(), lb.qkv.acquire(tlen * blk.ffn1.w.n), tlen, Activation::Silu);
                    blk.ffn2.add(neck_pool, lb.qkv.as_slice(), lb.b.as_mut_slice(), tlen);
                }
                final_ln.run(lb.b.as_slice(), tlen, dim, out_hidden);
                add_inplace(out_hidden, lb.a.as_slice(), tlen * dim);
            }
            RecNeck::V5Svtr { conv_in, proj_in, svtr, final_ln, proj_out, conv_out, head } => {
                let (dim, c_pool) = (proj_in.w.n, proj_out.w.n);
                let tmp = lb.c.acquire(tlen * conv_in.w.n);
                run_conv_1x3(conv_in, lb.b.as_slice(), c_pool, tlen, tmp, Activation::Silu);
                proj_in.run(neck_pool, lb.c.as_slice(), lb.a.acquire(tlen * dim), tlen, Activation::Silu);
                lb.c.acquire(tlen * dim);
                for blk in svtr.iter() {
                    blk.ln1.run(lb.a.as_slice(), tlen, dim, lb.c.as_mut_slice());
                    blk.qkv.run(neck_pool, lb.c.as_slice(), lb.qkv.acquire(tlen * 3 * dim), tlen, Activation::None);
                    blk.attention(neck_pool, lb.qkv.as_slice(), tlen, lb.c.as_mut_slice(), scratch);
                    blk.proj.add(neck_pool, lb.c.as_slice(), lb.a.as_mut_slice(), tlen);
                    blk.ln2.run(lb.a.as_slice(), tlen, dim, lb.c.as_mut_slice());
                    blk.ffn1.run(neck_pool, lb.c.as_slice(), lb.qkv.acquire(tlen * blk.ffn1.w.n), tlen, Activation::Silu);
                    blk.ffn2.add(neck_pool, lb.qkv.as_slice(), lb.a.as_mut_slice(), tlen);
                }
                final_ln.run(lb.a.as_slice(), tlen, dim, lb.c.as_mut_slice());
                proj_out.run(neck_pool, lb.c.as_slice(), lb.a.acquire(tlen * c_pool), tlen, Activation::Silu);
                let cat = lb.c.acquire(tlen * 2 * c_pool);
                {
                    let (pool_s, proj_s) = (lb.b.as_slice(), lb.a.as_slice());
                    for t in 0..tlen {
                        let row = &mut cat[t * 2 * c_pool..(t + 1) * 2 * c_pool];
                        row[..c_pool].copy_from_slice(&pool_s[t * c_pool..(t + 1) * c_pool]);
                        row[c_pool..].copy_from_slice(&proj_s[t * c_pool..(t + 1) * c_pool]);
                    }
                }
                let out1 = lb.a.acquire(tlen * conv_out.w.n);
                run_conv_1x3(conv_out, lb.c.as_slice(), 2 * c_pool, tlen, out1, Activation::Silu);
                head.run(neck_pool, lb.a.as_slice(), out_hidden, tlen, Activation::Silu);
            }
            RecNeck::TinyNeck { dw, dw_hs, pw, pw_hs, lin0 } => {
                let neck_geom = Conv2d::new(ConvAxis::new(1, 1, 0), ConvAxis::new(5, 1, 2));
                dw_conv_nhwc(None, lb.b.as_slice(), Hw::new(1, tlen), dw, &neck_geom, lb.a.acquire(tlen * dw.c), *dw_hs, None, scratch);
                pw.run(None, lb.a.as_slice(), lb.c.acquire(tlen * dw.c), tlen, *pw_hs);
                lin0.run(None, lb.c.as_slice(), out_hidden, tlen, Activation::None);
            }
        }
    }
}

#[inline(never)]
fn run_conv_1x3(conv: &DenseConv, inp: &[f32], ic: usize, tlen: usize, dst: &mut [f32], act: Activation) {
    let (oc, geom) = (conv.w.n, Conv2d::new(ConvAxis::new(1, 1, 0), ConvAxis::new(3, 1, 1)));
    debug_assert_eq!(conv.w.k, 3 * ic);
    assert!(inp.len() >= tlen * ic && dst.len() >= tlen * oc);
    unsafe { conv_dense_row(InGrid::new(inp.as_ptr(), Hw::new(1, tlen), ic), &conv.w, &geom, 0, tlen, OutRow::new(dst.as_mut_ptr(), oc), conv.epi(act)); }
}

#[inline(never)]
fn tiny_conv(pool: Option<&EnginePool>, input: &AlignedBuf, out: &mut AlignedBuf, hw: Hw, conv: &DenseConv, act: Activation) {
    let (ic, oc, row) = (conv.w.k / 9, conv.w.n, hw.w / 2 * conv.w.n);
    let dst = out.acquire(hw.h / 2 * row).as_mut_ptr() as usize;
    let (geom, epi) = (Conv2d::sym(3, 2, 1), conv.epi(act));
    par_or_single(pool, hw.h / 2, |_, y| unsafe {
        conv_dense_row(InGrid::new(input.as_ptr(), hw, ic), &conv.w, &geom, y, hw.w / 2, OutRow::new((dst as *mut f32).add(y * row), oc), epi);
    });
}

#[inline(never)]
fn add_inplace(dst: &mut [f32], src: &[f32], len: usize) { for (d, &s) in dst[..len].iter_mut().zip(&src[..len]) { *d += s; } }

impl SvtrBlock {
    #[inline(never)]
    fn attention(&self, pool: Option<&EnginePool>, qkv: &[f32], tlen: usize, out: &mut [f32], scratch: &mut [ThreadScratch]) {
        let (c, head_dim) = (self.proj.w.n, self.proj.w.n / self.num_heads);
        let (d_pad, dst, need) = (head_dim.div_ceil(8) * 8, out.as_mut_ptr() as usize, 3 * tlen * head_dim.div_ceil(8) * 8 + 4 * tlen);
        par_or_single_with(pool, scratch, self.num_heads, |sc, head| {
            let buf = sc.buf_c.acquire(need).as_mut_ptr();
            unsafe { svtr_mha_head_from_qkv(qkv.as_ptr(), tlen, c, head, head_dim, d_pad, self.scale, buf, dst as *mut f32) };
        });
    }
}

#[cfg(test)]
#[test]
fn rec_matcher_guards() {
    use super::onnx::test_pb::*;
    let ap = [attr_ints("kernel_shape", &[3, 2]), attr_ints("strides", &[3, 2])];
    for (dil, ok) in [(None, true), (Some(&[1, 1][..]), true), (Some(&[2, 1][..]), false)] {
        let mut a = ap.to_vec(); if let Some(d) = dil { a.push(attr_ints("dilations", d)); }
        assert_eq!(with_cursor(19, &[node("AveragePool", &["x"], "y", &a)], &[], |c| match_avgpool_3x2(c, "x") == Some("y")), ok);
    }
    for (attrs, ok) in [(&[][..], true), (&[attr_i("start", 1)][..], false), (&[attr_i("end", 3)][..], false)] {
        assert_eq!(with_cursor(15, &[node("Shape", &["x"], "y", attrs)], &[], |c| match_shape(c, "x") == Some("y")), ok);
    }
    let ln = [
        node("ReduceMean", &["x"], "m1", &[attr_ints("axes", &[-1]), attr_i("keepdims", 1)]),
        node("Sub", &["x", "m1"], "sub", &[]), node("Pow", &["sub", "exp"], "sq", &[]),
        node("ReduceMean", &["sq"], "m2", &[attr_ints("axes", &[-1]), attr_i("keepdims", 1)]),
        node("Add", &["m2", "eps"], "ae", &[]), node("Sqrt", &["ae"], "sd", &[]),
        node("Div", &["sub", "sd"], "dv", &[]), node("Mul", &["dv", "gm"], "ml", &[]), node("Add", &["ml", "bt"], "y", &[]),
    ];
    for (exp, ok) in [(2.0f32, true), (f32::NAN, false)] {
        let inits = [f32_tensor("exp", &[], &[exp]), f32_tensor("eps", &[], &[1e-5]), f32_tensor("gm", &[4], &[1.0; 4]), f32_tensor("bt", &[4], &[0.0; 4])];
        assert_eq!(with_cursor(11, &ln, &inits, |c| match_layernorm(c, "x", 4).is_some()), ok);
    }
}


#[cfg(test)]
#[test]
fn rec_v5_matcher_guards() {
    use super::onnx::test_pb::*;

    // Empty 1D INT64 tensor (dims = [0]) must return None from init_i64_scalar instead of panicking.
    let empty_i64 = [i64_tensor("e", &[0], &[])];
    assert!(with_cursor(7, &[], &empty_i64, |c| c.init_i64_scalar("e").is_none()));

    // Opset-7 Slice attribute form vs opset 10+ input form.
    let attr_slice = [node("Slice", &["x"], "y", &[attr_ints("starts", &[2]), attr_ints("ends", &[3]), attr_ints("axes", &[0])])];
    assert!(with_cursor(7, &attr_slice, &[], |c| match_slice(c, "x", 2, 3) == Some("y")));
    assert!(with_cursor(10, &attr_slice, &[], |c| match_slice(c, "x", 2, 3).is_none()));
    let bad_axes = [node("Slice", &["x"], "y", &[attr_ints("starts", &[2]), attr_ints("ends", &[3]), attr_ints("axes", &[1])])];
    assert!(with_cursor(7, &bad_axes, &[], |c| match_slice(c, "x", 2, 3).is_none()));

    // Conv bias via Reshape(init_1d[oc], [1, -1, 1, 1]) -> Add is folded; a bad shape is left unconsumed.
    let conv_attrs = [attr_ints("dilations", &[1, 1]), attr_ints("kernel_shape", &[3, 3]), attr_ints("strides", &[2, 2]), attr_i("group", 1), attr_ints("pads", &[1, 1, 1, 1])];
    let conv_nodes = [
        node("Conv", &["x", "cw"], "cv", &conv_attrs),
        node("Reshape", &["cb", "bshape"], "cbr", &[]),
        node("Add", &["cv", "cbr"], "out", &[]),
    ];
    let conv_inits = [f32_tensor("cw", &[16, 3, 3, 3], &[0.0; 16 * 3 * 9]), f32_tensor("cb", &[16], &[0.0; 16]), i64_tensor("bshape", &[4], &[1, -1, 1, 1])];
    assert!(with_cursor(7, &conv_nodes, &conv_inits, |c| match_dense_conv(c, "x").is_some_and(|r| r.out_name == "out" && r.bias.is_some())));
    let bad_shape_inits = [f32_tensor("cw", &[16, 3, 3, 3], &[0.0; 16 * 3 * 9]), f32_tensor("cb", &[16], &[0.0; 16]), i64_tensor("bshape", &[4], &[16, 1, 1, 1])];
    assert!(with_cursor(7, &conv_nodes, &bad_shape_inits, |c| match_dense_conv(c, "x").is_some_and(|r| r.out_name == "cv" && r.bias.is_none())));

    // BatchNormalization spatial=0 is not folded; spatial=1 is.
    let bn_inits = [
        f32_tensor("cw", &[16, 3, 3, 3], &[0.0; 16 * 3 * 9]),
        f32_tensor("g", &[16], &[1.0; 16]), f32_tensor("bt", &[16], &[0.0; 16]),
        f32_tensor("mn", &[16], &[0.0; 16]), f32_tensor("vr", &[16], &[1.0; 16]),
    ];
    for spatial in [0, 1] {
        let bn_nodes = [
            node("Conv", &["x", "cw"], "cv", &conv_attrs),
            node("BatchNormalization", &["cv", "g", "bt", "mn", "vr"], "out", &[attr_i("spatial", spatial), attr_f("epsilon", 1e-5)]),
        ];
        let want = if spatial == 1 { "out" } else { "cv" };
        assert!(with_cursor(7, &bn_nodes, &bn_inits, |c| match_dense_conv(c, "x").is_some_and(|r| r.out_name == want && r.bias.is_some() == (spatial == 1))));
    }

    // Minimal LCNetV3 block (no SE) for LAB finiteness and spatial-invariant guards.
    let block = |s2: f32, b3: f32| {
        let nodes = vec![
            node("Conv", &["x", "dw_w", "dw_b"], "dw", &[
                attr_ints("dilations", &[1, 1]), attr_ints("kernel_shape", &[3, 3]), attr_ints("strides", &[1, 1]),
                attr_i("group", 16), attr_ints("pads", &[1, 1, 1, 1]),
            ]),
            node("Mul", &["s1", "dw"], "m1", &[]),
            node("Add", &["m1", "b1"], "a1", &[]),
            node("HardSigmoid", &["a1"], "hs1", &[attr_f("alpha", 1.0 / 6.0), attr_f("beta", 0.5)]),
            node("Mul", &["a1", "hs1"], "h1", &[]),
            node("Mul", &["s2", "h1"], "m2", &[]),
            node("Add", &["m2", "b2"], "a2", &[]),
            node("Conv", &["a2", "pw_w", "pw_b"], "pw", &[
                attr_ints("dilations", &[1, 1]), attr_ints("kernel_shape", &[1, 1]), attr_ints("strides", &[1, 1]),
                attr_i("group", 1), attr_ints("pads", &[0, 0, 0, 0]),
            ]),
            node("Mul", &["s3", "pw"], "m3", &[]),
            node("Add", &["m3", "b3"], "a3", &[]),
            node("HardSigmoid", &["a3"], "hs3", &[attr_f("alpha", 1.0 / 6.0), attr_f("beta", 0.5)]),
            node("Mul", &["a3", "hs3"], "h3", &[]),
            node("Mul", &["s4", "h3"], "m4", &[]),
            node("Add", &["m4", "b4"], "out", &[]),
        ];
        let inits = vec![
            f32_tensor("dw_w", &[16, 1, 3, 3], &[0.0; 16 * 9]), f32_tensor("dw_b", &[16], &[0.0; 16]),
            f32_tensor("pw_w", &[32, 16, 1, 1], &[0.0; 32 * 16]), f32_tensor("pw_b", &[32], &[0.0; 32]),
            f32_tensor("s1", &[1], &[1.0]), f32_tensor("b1", &[1], &[0.0]),
            f32_tensor("s2", &[1], &[s2]), f32_tensor("b2", &[1], &[0.0]),
            f32_tensor("s3", &[1], &[1.0]), f32_tensor("b3", &[1], &[b3]),
            f32_tensor("s4", &[1], &[1.0]), f32_tensor("b4", &[1], &[0.0]),
        ];
        (nodes, inits)
    };
    let (nodes, inits) = block(1.0, 0.0);
    assert!(with_cursor(7, &nodes, &inits, |c| match_lcnet_v3_block(c, "x", 16).is_some_and(|(b, out, oc)| out == "out" && oc == 32 && b.out_channels() == 32)));
    assert!(with_cursor(7, &nodes, &inits, |c| match_lcnet_v3_block(c, "x", 32).is_none()));
    for (s2, b3) in [(f32::NAN, 0.0), (f32::INFINITY, 0.0), (1.0, f32::NEG_INFINITY)] {
        let (nodes, inits) = block(s2, b3);
        assert!(with_cursor(7, &nodes, &inits, |c| match_lcnet_v3_block(c, "x", 16).is_none()));
    }
    // Backbone requires final spatial h == 3 and w_div == 4 (one 3x3 stride-1 block leaves h=24, w_div=2).
    let (nodes, inits) = block(1.0, 0.0);
    assert!(with_cursor(7, &nodes, &inits, |c| match_lcnet_v3_backbone(c, "x", 16).is_none()));
}
