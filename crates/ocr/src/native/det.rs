//! Native NHWC inference engine for `PP-OCRv6_small_det` and `PP-OCRv6_tiny_det`.
//! L2-tiled rolling-ring stem, fused FFN backbone, algebraic FPN SE-Add folding (`W @ GAP(X)`), and fused DB head.

use std::num::NonZeroUsize;

use super::blocks::{
    match_backbone_block, match_dense_conv, match_dw_conv, match_se, match_stem_v6, matvec_packed,
    BackboneBlock, Cursor, DenseConv, SeBlock, SeMode, StemInput, StemV6, GAP_CHANNELS,
};
use super::conv::{
    compute_dw_gap_exact, compute_fused_lat_dw_gap_exact, conv_dense_row, dw_then_pw_se_fused,
    fused_lat_up2_pan_head, lateral_se_plus_up2_fused, Conv2d, DualConvTranspose, DwWeights, Hw,
    InGrid, OutRow,
};
use super::gemm::{gemm_packed, Activation, Output, PackedB, PackedBScratch, PanelWidth};
use super::onnx::{parse_onnx, Broadcast};
use super::pool::{ensure_vec, AlignedBuf, EnginePool, ThreadScratch};
use crate::{ImageRef, OcrError};

const MAX_SE_PROJ_CHANNELS: usize = 256;
// The largest spatial tensor has up to GAP_CHANNELS (512) channels at quarter resolution (1/16 pixels).
const MAX_DET_INPUT_PIXELS: usize = isize::MAX as usize / size_of::<f32>() / (GAP_CHANNELS / 16);

/// Validated detector input dimensions: `w, h >= 32`, multiples of 32, overflow-safe for all stages.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct DetSize {
    w: NonZeroUsize,
    h: NonZeroUsize,
}

impl DetSize {
    /// Compute validated `(DetSize, sx, sy)` for `img` clamped to `max_side`.
    pub fn for_image(img: ImageRef<'_>, max_side: u32) -> Result<(Self, f32, f32), OcrError> {
        let (w, h) = (img.width() as f32, img.height() as f32);
        let long = w.max(h);
        let mut scale = (max_side as f32 / long).min(2.0);
        if long * scale < 736.0 {
            scale = (736.0 / long).min(2.0);
        }
        let nw = (((w * scale) / 32.0).round() as usize).max(1).saturating_mul(32);
        let nh = (((h * scale) / 32.0).round() as usize).max(1).saturating_mul(32);
        if nw > MAX_DET_INPUT_PIXELS / nh || nw > u32::MAX as usize || nh > u32::MAX as usize {
            return Err(OcrError::InvalidImage("detection input too large".into()));
        }
        let size = Self { w: NonZeroUsize::new(nw).unwrap(), h: NonZeroUsize::new(nh).unwrap() };
        Ok((size, w / nw as f32, h / nh as f32))
    }

    #[inline] pub fn w(self) -> usize { self.w.get() }
    #[inline] pub fn h(self) -> usize { self.h.get() }
    #[inline] pub fn w_nz(self) -> NonZeroUsize { self.w }
    #[inline] pub fn h_nz(self) -> NonZeroUsize { self.h }
}

/// Reusable workspace for one detector invocation (`p[3..1]` = taps/pan5..3, `a` = scratch/pan2, `p[0]` = tap0/prob).
#[derive(Default)]
pub(crate) struct DetArena {
    a: AlignedBuf,
    b: AlignedBuf,
    p: [AlignedBuf; 4],
    scaled_lat: PackedBScratch,
    scaled_pw: PackedBScratch,
    scratch: Vec<ThreadScratch>,
}

impl DetArena {
    fn ensure_scratch(&mut self, n: usize) { ensure_vec(&mut self.scratch, n); }

    #[inline(never)]
    pub fn trim_outliers(&mut self) {
        const MAX_STAGE: [usize; 4] = [11_000_000, 5_500_000, 2_750_000, 1_375_000];
        self.a.shrink_if_gt(MAX_STAGE[0]); self.b.shrink_if_gt(MAX_STAGE[0]);
        for (buf, max_f) in self.p.iter_mut().zip(MAX_STAGE) { buf.shrink_if_gt(max_f); }
        for s in &mut self.scratch { s.trim(524_288); }
    }
}

struct SeProj { w: PackedB, se: SeBlock }
impl SeProj {
    // Bias-free 1x1 projections hoist `GAP(W @ X) = W @ GAP(X)` and fold `1 + SE` into weights.
    #[inline(never)]
    fn scale_into<'s>(&self, gap_in: &[f32], out: &'s mut PackedBScratch) -> &'s PackedB {
        let (mut gap_y, mut scale) = ([0.0f32; MAX_SE_PROJ_CHANNELS], [0.0f32; MAX_SE_PROJ_CHANNELS]);
        matvec_packed(gap_in, &self.w, &mut gap_y[..self.w.n]);
        self.se.eval(&gap_y[..self.w.n], &mut scale[..self.w.n]);
        self.w.scale_cols_into(&scale[..self.w.n], out)
    }
}

struct FpnPanHead { dw: DwWeights, proj: SeProj }

/// One of the 4 pyramid stages (index `0` = finest P2/stride-4 .. index `3` = coarsest P5/stride-32).
struct DetStage {
    blocks: Vec<BackboneBlock>,
    lateral: SeProj,
    pan_head: FpnPanHead,
}

pub(crate) struct NativeDetModel {
    stem: StemV6,
    stages: [DetStage; 4],
    head_conv: DenseConv,
    dual_ct: DualConvTranspose,
}

#[inline(never)]
fn match_se_proj<'a>(c: &Cursor<'a>, inp: &str, ic: usize, oc: &mut usize, max_oc: usize) -> Option<(SeProj, &'a str)> {
    let rc = match_dense_conv(c, inp)?;
    if !rc.is_pw(ic) || rc.bias.is_some() || rc.oc > max_oc.min(MAX_SE_PROJ_CHANNELS) { return None; }
    if *oc == 0 { *oc = rc.oc; } else if rc.oc != *oc { return None; }
    let (se, out) = match_se(c, rc.out_name, rc.oc, SeMode::ResidualScale)?;
    Some((SeProj { w: rc.pack_w(PanelWidth::auto_kn(rc.ic, rc.oc)), se }, out))
}

#[inline(never)]
fn match_ct2x2<'a>(c: &Cursor<'a>, inp: &str, ic: usize, oc: usize) -> Option<(&'a str, &'a [f32])> {
    let n = c.next_op("ConvTranspose")?;
    if n.inputs.len() != 2 || n.inputs[0] != inp
        || n.attr_ints("kernel_shape") != Some(&[2, 2]) || n.attr_ints("strides") != Some(&[2, 2])
        || n.attr_i("group").unwrap_or(1) != 1 || n.attr_ints("dilations").unwrap_or(&[1, 1]) != [1, 1]
        || n.attr_s("auto_pad").unwrap_or("NOTSET") != "NOTSET" || n.attr_ints("pads").unwrap_or(&[0; 4]) != [0; 4]
        || n.attr_ints("output_padding").unwrap_or(&[0, 0]) != [0, 0] || n.has_attr("output_shape")
    { return None; }
    let (d, w) = c.init_f32(n.inputs[1])?;
    (d == [ic, oc, 2, 2]).then_some((n.output, w))
}

#[inline(never)]
fn match_resize_nearest<'a>(c: &Cursor<'a>, inp: &str, scale: f32) -> Option<&'a str> {
    let n = c.next_op("Resize").filter(|n| n.inputs.len() == 3 && n.inputs[0] == inp)?;
    let roi_ok = n.inputs[1].is_empty() || c.graph.initializers.get(n.inputs[1]).is_some_and(|t| t.dims == [0]);
    (roi_ok && n.attr_s("mode") == Some("nearest")
        && n.attr_s("coordinate_transformation_mode") == Some("asymmetric")
        && n.attr_s("nearest_mode") == Some("floor")
        && n.attr_i("exclude_outside").unwrap_or(0) == 0 && n.attr_i("antialias").unwrap_or(0) == 0
        && !n.has_attr("axes")
        && c.init_f32_1d(n.inputs[2], 4)? == [1.0, 1.0, scale, scale])
    .then_some(n.output)
}

struct MatchedStages<'a> { blocks: [Vec<BackboneBlock>; 4], taps: [&'a str; 4], chs: [usize; 4] }
struct MatchedFpn<'a> { laterals: [SeProj; 4], pan_heads: [FpnPanHead; 4], pan_outs: [&'a str; 4], c_head: usize }

#[inline(never)]
fn match_stages<'a>(c: &Cursor<'a>, mut cur_name: &'a str, mut cur_c: usize) -> Option<MatchedStages<'a>> {
    let (mut blocks, mut taps, mut chs, mut st) = ([Vec::new(), Vec::new(), Vec::new(), Vec::new()], [""; 4], [0; 4], 0usize);
    loop {
        let next = c.peek().filter(|n| n.op_type == "Conv")?;
        if next.attr_i("group").unwrap_or(1) == 1 {
            if st != 3 || blocks[3].is_empty() { return None; }
            (taps[3], chs[3]) = (cur_name, cur_c);
            return Some(MatchedStages { blocks, taps, chs });
        }
        match next.attr_ints("strides").unwrap_or(&[1, 1]) {
            [2, 2] if st < 3 && !blocks[st].is_empty() => { (taps[st], chs[st]) = (cur_name, cur_c); st += 1; }
            [1, 1] => {}
            _ => return None,
        }
        let (blk, out_name, out_c) = match_backbone_block(c, cur_name, cur_c)?;
        blocks[st].push(blk);
        (cur_name, cur_c) = (out_name, out_c);
    }
}

#[inline(never)]
fn match_fpn<'a>(c: &Cursor<'a>, taps: [&'a str; 4], chs: [usize; 4]) -> Option<MatchedFpn<'a>> {
    let (mut laterals, mut pan_heads, mut lat_outs, mut pan_outs, mut fpn_c, mut c_head) = (Vec::with_capacity(4), Vec::with_capacity(4), [""; 4], [""; 4], 0, 0);
    for i in 0..4 { let (p, o) = match_se_proj(c, taps[3 - i], chs[3 - i], &mut fpn_c, 256)?; lat_outs[i] = o; laterals.push(p); }
    let mut td_outs = [lat_outs[0]; 4];
    for i in 1..4 { td_outs[i] = c.comm("Add", lat_outs[i], match_resize_nearest(c, td_outs[i - 1], 2.0)?)?; }
    for i in 0..4 {
        let dw_raw = match_dw_conv(c, td_outs[i])?;
        if dw_raw.sh != 1 || dw_raw.sw != 1 || dw_raw.kh != dw_raw.kw || dw_raw.c != fpn_c || !matches!(dw_raw.kh, 1 | 3 | 5 | 7) { return None; }
        let (dw_out, dw) = (dw_raw.out_name, dw_raw.into_dw());
        let (proj, out) = match_se_proj(c, dw_out, fpn_c, &mut c_head, 128)?;
        pan_outs[i] = out;
        pan_heads.push(FpnPanHead { dw, proj });
    }
    // Store in stage order `0..4` (P2..P5), reversing the graph's top-down P5..P2 order once at load time.
    laterals.reverse();
    pan_heads.reverse();
    Some(MatchedFpn { laterals: laterals.try_into().ok()?, pan_heads: pan_heads.try_into().ok()?, pan_outs, c_head })
}

/// Strictly match and compile `PP-OCRv6_small_det` or `PP-OCRv6_tiny_det`; `None` falls back to `rten`.
#[inline(never)]
pub(crate) fn try_load_det(onnx_bytes: &[u8]) -> Option<NativeDetModel> {
    let graph = parse_onnx(onnx_bytes)?;
    if graph.opset < 11 { return None; }
    let c = Cursor::new(&graph);
    let (stem, stem_out) = match_stem_v6(&c, graph.input)?;
    let MatchedStages { blocks, taps, chs } = match_stages(&c, stem_out, stem.conv4.w.n)?;
    let MatchedFpn { laterals, pan_heads, pan_outs, c_head } = match_fpn(&c, taps, chs)?;

    let cat = c.concat(1, &[
        match_resize_nearest(&c, pan_outs[0], 8.0)?, match_resize_nearest(&c, pan_outs[1], 4.0)?,
        match_resize_nearest(&c, pan_outs[2], 2.0)?, pan_outs[3],
    ])?;
    let hc_raw = match_dense_conv(&c, cat)?;
    if !hc_raw.is_dense(3, 1, 4 * c_head) || hc_raw.oc != c_head { return None; }
    let (hc_relu, head_conv) = (c.unary("Relu", hc_raw.out_name)?, hc_raw.into_dense());
    let (ct1_out, ct1_w) = match_ct2x2(&c, hc_relu, c_head, c_head)?;
    let (ct1_add, ct1_b) = c.binary_init_f32("Add", ct1_out, Broadcast::NchwChannel(c_head))?;
    let (ct2_out, ct2_w) = match_ct2x2(&c, c.unary("Relu", ct1_add)?, c_head, 1)?;
    let (ct2_add, ct2_b) = c.binary_scalar("Add", ct2_out, 4)?;
    if c.unary("Sigmoid", ct2_add)? != graph.output || !c.is_eof() { return None; }
    let [b0, b1, b2, b3] = blocks;
    let [l0, l1, l2, l3] = laterals;
    let [p0, p1, p2, p3] = pan_heads;
    let stages = [
        DetStage { blocks: b0, lateral: l0, pan_head: p0 },
        DetStage { blocks: b1, lateral: l1, pan_head: p1 },
        DetStage { blocks: b2, lateral: l2, pan_head: p2 },
        DetStage { blocks: b3, lateral: l3, pan_head: p3 },
    ];
    Some(NativeDetModel { stem, stages, head_conv, dual_ct: DualConvTranspose::new(ct1_w, ct1_b, ct2_w, ct2_b, c_head) })
}

impl NativeDetModel {
    /// Run full PP-OCRv6 detector directly from `ImageRef<'_>` at validated `size`, checking
    /// `cancel` between the stem, each backbone stage, FPN, and DB head, and returning `[h * w]`
    /// probability map stored in lifetime-aliased `arena.p[0]`.
    #[inline(never)]
    pub(crate) fn run<'a>(&self, pool: &EnginePool, img: ImageRef<'_>, size: DetSize, arena: &'a mut DetArena, cancel: &crate::CancelToken) -> Result<&'a [f32], OcrError> {
        cancel.check()?;
        arena.ensure_scratch(pool.num_threads());
        let (h, w) = (size.h(), size.w());
        let (hw4, c1) = (Hw::new(h / 4, w / 4), self.stem.conv4.w.n);

        // 1. Zero-`rgb` rolling-ring stem (parity matches stage 0 so stage 0 lands in `p[0]` with zero swaps).
        let stem_out = if self.stages[0].blocks.len().is_multiple_of(2) { &mut arena.p[0] } else { &mut arena.a };
        let out_addr = stem_out.acquire(hw4.area() * c1).as_mut_ptr() as usize;
        let plan = img.resize_plan(size.w_nz(), size.h_nz());
        pool.par_for_with(&mut arena.scratch, hw4.h.div_ceil(16), |sc, si| {
            unsafe { self.stem.run_tile(StemInput::Image(&plan), (si * 16)..(si * 16 + 16).min(hw4.h), 0..hw4.w, out_addr as *mut f32, sc) };
        });
        cancel.check()?;

        // 2. Backbone stages 0..4 (zero `std::mem::swap` preserves `DetArena` tap capacities).
        let (mut stage_gaps, mut dims) = ([[0.0f32; GAP_CHANNELS]; 4], [Hw::new(0, 0); 4]);
        for st in 0..4 {
            let (prev, rest) = arena.p.split_at_mut(st);
            let (prev_tap, in_hw, c_out) = ((st > 0).then(|| &prev[st - 1]), if st == 0 { hw4 } else { dims[st - 1] }, self.stages[st].lateral.w.k);
            dims[st] = run_stage(pool, &self.stages[st].blocks, prev_tap, &mut arena.a, &mut arena.b, &mut rest[0], in_hw, &mut stage_gaps[st][..c_out], &mut arena.scratch);
            cancel.check()?;
        }
        let [d0, d1, d2, d3] = dims;
        debug_assert_eq!(dims, [hw4, Hw::new(hw4.h / 2, hw4.w / 2), Hw::new(hw4.h / 4, hw4.w / 4), Hw::new(hw4.h / 8, hw4.w / 8)]);

        // 3. Lifetime-Aliased LKPAN Top-Down + PAN Heads (P5 -> P4 -> P3 -> P2).
        let mut gap_dw = [0.0f32; MAX_SE_PROJ_CHANNELS];
        for (i, st) in [3usize, 2, 1].into_iter().enumerate() {
            let (fine, stage) = (dims[st], &self.stages[st]);
            let (lat, head) = (&stage.lateral, &stage.pan_head);
            let (coarse, td_out) = if i == 1 { (&arena.b, &mut arena.a) } else { (&arena.a, &mut arena.b) };
            let td_slice = td_out.acquire(fine.area() * lat.w.n);
            let scaled_lat = lat.scale_into(&stage_gaps[st][..lat.w.k], &mut arena.scaled_lat);
            if i == 0 {
                gemm_packed(Some(pool), arena.p[st].as_slice(), scaled_lat, td_slice, fine.area(), Output::Write(None, Activation::None));
            } else {
                lateral_se_plus_up2_fused(pool, arena.p[st].as_slice(), fine, scaled_lat, coarse.as_slice(), dims[st + 1], td_slice, &mut arena.scratch);
            }
            let (fpn_c, pad) = (head.dw.c, head.dw.kh / 2);
            compute_dw_gap_exact(pool, td_out.as_slice(), fine, &head.dw, pad, &mut gap_dw[..fpn_c], &mut arena.scratch);
            let scaled_pw = head.proj.scale_into(&gap_dw[..fpn_c], &mut arena.scaled_pw);
            let pan_out = arena.p[st].acquire(fine.area() * head.proj.w.n);
            dw_then_pw_se_fused(pool, td_out.as_slice(), fine, &head.dw, pad, scaled_pw, pan_out, &mut arena.scratch);
        }
        // Level 2 (stage 0): fused rolling-ring lat[0](p[0]) + up2(out3=b) -> pan2 in arena.a.
        let (lat, head) = (&self.stages[0].lateral, &self.stages[0].pan_head);
        let (fpn_c, pad) = (lat.w.n, head.dw.kh / 2);
        let pan2_out = arena.a.acquire(d0.area() * head.proj.w.n);
        let scaled_lat = lat.scale_into(&stage_gaps[0][..lat.w.k], &mut arena.scaled_lat);
        compute_fused_lat_dw_gap_exact(pool, arena.p[0].as_slice(), d0, scaled_lat, arena.b.as_slice(), d1, &head.dw, pad, &mut gap_dw[..fpn_c], &mut arena.scratch);
        let scaled_pw = head.proj.scale_into(&gap_dw[..fpn_c], &mut arena.scaled_pw);
        fused_lat_up2_pan_head(pool, arena.p[0].as_slice(), d0, scaled_lat, arena.b.as_slice(), d1, &head.dw, pad, scaled_pw, pan2_out, &mut arena.scratch);
        cancel.check()?;

        // 4. L2-Tiled Fused DB Head: pan5..pan2 (`p[3..1], a`) -> `prob[h * w]` in dead `arena.p[0]`.
        let (c_head, cat_c, epi_hc) = (self.head_conv.w.n, 4 * self.head_conv.w.n, self.head_conv.epi(Activation::Relu));
        let head_geom = Conv2d::sym(3, 1, 1);
        let prob_addr = arena.p[0].acquire(h * w).as_mut_ptr() as usize;
        let (p5, p4, p3, p2) = (arena.p[3].as_ptr() as usize, arena.p[2].as_ptr() as usize, arena.p[1].as_ptr() as usize, arena.a.as_ptr() as usize);
        pool.par_for_with(&mut arena.scratch, hw4.h.div_ceil(8), |sc, si| {
            let (y0, y1) = (si * 8, (si * 8 + 8).min(hw4.h));
            let (cy0, cy1) = (y0.saturating_sub(1), (y1 + 1).min(hw4.h));
            let cat_ptr = sc.buf_a.acquire((cy1 - cy0) * hw4.w * cat_c).as_mut_ptr();
            let hc_row = sc.buf_b.acquire(hw4.w * c_head).as_mut_ptr();
            let mid_ct = sc.buf_c.acquire(hw4.w * cat_c).as_mut_ptr();
            let out4_ct = sc.buf_d.acquire(hw4.w * 16).as_mut_ptr();
            for cy in cy0..cy1 {
                unsafe {
                    let rows = [(p5 as *const f32).add((cy >> 3) * d3.w * c_head), (p4 as *const f32).add((cy >> 2) * d2.w * c_head), (p3 as *const f32).add((cy >> 1) * d1.w * c_head), (p2 as *const f32).add(cy * hw4.w * c_head)];
                    concat_db_row_dispatch(rows, cat_ptr.add((cy - cy0) * hw4.w * cat_c), hw4.w, c_head);
                }
            }
            let (in_grid, out_hc, prob_ptr) = (InGrid::offset(cat_ptr, hw4, cy0, cat_c), OutRow::new(hc_row, c_head), prob_addr as *mut f32);
            for oy in y0..y1 {
                unsafe {
                    conv_dense_row(in_grid, &self.head_conv.w, &head_geom, oy, hw4.w, out_hc, epi_hc);
                    self.dual_ct.run_row(hc_row, hw4.w, oy, w, prob_ptr, mid_ct, out4_ct);
                }
            }
        });
        cancel.check()?;
        Ok(&arena.p[0].as_slice()[..h * w])
    }
}

#[inline]
unsafe fn concat_db_row<const C: usize>(r: [*const f32; 4], dst: *mut f32, w4: usize, c_dyn: usize) {
    let c = if C != 0 { C } else { c_dyn };
    for x in 0..w4 {
        let d = unsafe { dst.add(x * 4 * c) };
        for (k, sh) in [(0, 3), (1, 2), (2, 1), (3, 0)] { unsafe { std::ptr::copy_nonoverlapping(r[k].add((x >> sh) * c), d.add(k * c), c) }; }
    }
}

#[inline(never)]
unsafe fn concat_db_row_dispatch(r: [*const f32; 4], dst: *mut f32, w4: usize, c_head: usize) {
    unsafe { match c_head { 24 => concat_db_row::<24>(r, dst, w4, 24), 16 => concat_db_row::<16>(r, dst, w4, 16), _ => concat_db_row::<0>(r, dst, w4, c_head) } }
}

/// Run one backbone stage landing in `tap_out` with zero `std::mem::swap`.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn run_stage(pool: &EnginePool, blocks: &[BackboneBlock], mut prev_tap: Option<&AlignedBuf>, buf_a: &mut AlignedBuf, mid: &mut AlignedBuf, tap_out: &mut AlignedBuf, mut hw: Hw, gap_out: &mut [f32], scratch: &mut [ThreadScratch]) -> Hw {
    let last = blocks.len() - 1;
    for (i, blk) in blocks.iter().enumerate() {
        let (inp, out) = match (prev_tap.take(), (last - i).is_multiple_of(2)) {
            (Some(p), true) => (p.as_slice(), &mut *tap_out), (Some(p), false) => (p.as_slice(), &mut *buf_a),
            (None, true) => (buf_a.as_slice(), &mut *tap_out), (None, false) => (tap_out.as_slice(), &mut *buf_a),
        };
        hw = blk.run_into(Some(pool), inp, hw, mid, out, (i == last).then_some(&mut *gap_out), scratch);
    }
    hw
}

#[cfg(test)]
#[test]
fn det_resize_matcher_rejects_axes() {
    use super::onnx::test_pb::*;
    let sc = [f32_tensor("sc", &[4], &[1.0, 1.0, 2.0, 2.0])];
    let base = [attr_s("mode", "nearest"), attr_s("coordinate_transformation_mode", "asymmetric"), attr_s("nearest_mode", "floor")];
    let mut bad = base.to_vec(); bad.push(attr_ints("axes", &[2, 3]));
    assert!(with_cursor(14, &[node("Resize", &["x", "", "sc"], "y", &base)], &sc, |c| match_resize_nearest(c, "x", 2.0) == Some("y")));
    assert!(with_cursor(18, &[node("Resize", &["x", "", "sc"], "y", &bad)], &sc, |c| match_resize_nearest(c, "x", 2.0).is_none()));
}
