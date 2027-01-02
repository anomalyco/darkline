//! Permanent `checkasm`-style verification suite for all native SIMD and inline ASM kernels.
//! Verifies every kernel against its scalar oracle across adversarial sizes, unaligned pointers,
//! and explicit pre/post/stride-gap output canaries (`CanaryBuf`).

use std::num::NonZeroUsize;
use std::ops::{Deref, DerefMut};

use super::blocks::{DenseConv, StemInput, StemV6};
use super::pool::{AlignedBuf, EnginePool, ThreadScratch};
use super::rec::RecBatchPlan;
use super::{conv::*, gemm::*, math::*};
use crate::geom::Strip;
use crate::image::{flood_component_8, GrayImage, ImageRef, IMAGENET_BGR_LUT};
use crate::paddle::{convex_hull, quad_mean_score, quad_mean_score_scalar, region_from_pixels_fast};
use crate::types::{Point, Quad};

// ---------- PRNG, Canary Buffers & Shared Oracles ----------

struct Rng(u64);
impl Rng {
    fn new(seed: u64) -> Self { Self(seed ^ 0x9e37_79b9_7f4a_7c15) }
    fn next_u32(&mut self) -> u32 { let mut x = self.0; x ^= x << 13; x ^= x >> 7; x ^= x << 17; self.0 = x; (x >> 32) as u32 }
    fn f32(&mut self, lo: f32, hi: f32) -> f32 { (lo as f64 + (self.next_u32() as f64 / u32::MAX as f64) * (hi as f64 - lo as f64)) as f32 }
    fn vec(&mut self, n: usize, lo: f32, hi: f32) -> Vec<f32> { (0..n).map(|_| self.f32(lo, hi)).collect() }
    fn sym(&mut self, n: usize, lim: f32) -> Vec<f32> { self.vec(n, -lim, lim) }
    fn u8s(&mut self, n: usize) -> Vec<u8> { (0..n).map(|_| self.next_u32() as u8).collect() }
    fn rgba(&mut self, px: usize, a_st: usize) -> Vec<u8> {
        (0..px).flat_map(|i| [self.next_u32() as u8, self.next_u32() as u8, self.next_u32() as u8, if a_st > 0 && i % a_st == 0 { self.next_u32() as u8 } else { 255 }]).collect()
    }
    fn packed_kn(&mut self, k: usize, n: usize, p: PanelWidth) -> PackedB { PackedB::from_matmul_kn(&self.sym(k * n, 0.3), k, n, p) }
    fn packed_conv(&mut self, oc: usize, ic: usize, kh: usize, kw: usize, lim: f32, p: PanelWidth) -> (Vec<f32>, PackedB) { let w = self.sym(oc * ic * kh * kw, lim); let pb = PackedB::from_conv_oihw(&w, oc, ic, kh, kw, p); (w, pb) }
    fn dw(&mut self, c: usize, kh: usize, kw: usize, bias: bool) -> DwWeights { let (w, b) = (self.sym(c * kh * kw, 0.35), bias.then(|| self.sym(c, 0.2))); DwWeights::from_oihw(&w, b.as_deref(), c, kh, kw) }
    fn scaled_pw<'s>(&mut self, oc: usize, ic: usize, slot: &'s mut PackedBScratch) -> &'s PackedB {
        self.packed_conv(oc, ic, 1, 1, 0.3, PanelWidth::auto(oc)).1.scale_cols_into(&self.vec(oc, 1.0, 2.0), slot)
    }
}
fn pool_scratch(n: usize) -> (EnginePool, Vec<ThreadScratch>) { (EnginePool::new(n), (0..n).map(|_| ThreadScratch::default()).collect()) }

const GUARD: usize = 64;
const CANARY_F32_BITS: u32 = 0x7FC0_DEAD; // distinct quiet NaN sentinel
trait CanaryVal: Copy { const SENTINEL: Self; fn is_sentinel(self) -> bool; }
impl CanaryVal for f32 { const SENTINEL: Self = f32::from_bits(CANARY_F32_BITS); fn is_sentinel(self) -> bool { self.to_bits() == CANARY_F32_BITS } }
macro_rules! impl_canary { ($($t:ty => $s:expr),+) => { $(impl CanaryVal for $t { const SENTINEL: Self = $s; fn is_sentinel(self) -> bool { self == $s } })+ }; }
impl_canary!(u8 => 0xA5, u32 => 0xDEAD_BEEF, [u32; 4] => [0xDEAD_BEEF; 4]);

struct CanaryBuf<T: CanaryVal> { buf: Vec<T>, offset: usize, len: usize }
impl<T: CanaryVal> Deref for CanaryBuf<T> { type Target = [T]; fn deref(&self) -> &[T] { &self.buf[self.offset..self.offset + self.len] } }
impl<T: CanaryVal> DerefMut for CanaryBuf<T> { fn deref_mut(&mut self) -> &mut [T] { &mut self.buf[self.offset..self.offset + self.len] } }
impl<T: CanaryVal> CanaryBuf<T> {
    fn new(len: usize, u: usize) -> Self { let offset = GUARD + u; Self { buf: vec![T::SENTINEL; offset + len + GUARD], offset, len } }
    fn from(data: &[T], u: usize) -> Self { let mut c = Self::new(data.len(), u); c.copy_from_slice(data); c }
    fn zeroed(len: usize, u: usize) -> CanaryBuf<f32> { let mut c = CanaryBuf::new(len, u); c.fill(0.0); c }
    fn check(&self, ctx: &str) {
        assert!(self.buf[..self.offset].iter().all(|v| v.is_sentinel()), "{ctx}: pre-canary clobbered");
        assert!(self.buf[self.offset + self.len..].iter().all(|v| v.is_sentinel()), "{ctx}: post-canary clobbered");
    }
}

fn assert_close(actual: &[f32], expected: &[f32], tol: f32, ctx: &str) {
    assert_eq!(actual.len(), expected.len(), "{ctx}: len mismatch");
    for (i, (&a, &e)) in actual.iter().zip(expected).enumerate() {
        let (d, l) = ((a - e).abs(), tol + tol * e.abs());
        assert!(d <= l && a.is_finite(), "{ctx}: idx {i}: got={a} ref={e} diff={d} tol={l}");
    }
}
#[allow(clippy::too_many_arguments)]
fn assert_strided(buf: &CanaryBuf<f32>, rows: usize, cols: usize, st: usize, gap: bool, tol: f32, ctx: &str, exp: &[f32]) {
    buf.check(ctx);
    for r in 0..rows {
        assert_close(&buf[r * st..r * st + cols], &exp[r * st..r * st + cols], tol, ctx);
        if gap { assert!(buf[r * st + cols..(r + 1) * st].iter().all(|v| v.is_sentinel()), "{ctx}: gap row={r}"); }
    }
}
fn canary_run<T: CanaryVal>(len: usize, u: usize, ctx: &str, f: impl FnOnce(&mut [T])) -> CanaryBuf<T> { let mut b = CanaryBuf::new(len, u); f(&mut b); b.check(ctx); b }
fn check_close_buf(u: usize, tol: f32, ctx: &str, exp: &[f32], f: impl FnOnce(&mut [f32])) { assert_close(&canary_run(exp.len(), u, ctx, f), exp, tol, ctx); }
fn cmp_close(len: usize, u: usize, tol: f32, ctx: &str, fast: impl FnOnce(&mut [f32]), oracle: impl FnOnce(&mut [f32])) { let mut e = vec![0.0; len]; oracle(&mut e); check_close_buf(u, tol, ctx, &e, fast); }
fn cmp_exact<T: CanaryVal + Default + PartialEq + std::fmt::Debug>(len: usize, u: usize, ctx: &str, fast: impl FnOnce(&mut [T]), oracle: impl FnOnce(&mut [T])) -> Vec<T> { let mut e = vec![T::default(); len]; oracle(&mut e); assert_eq!(&*canary_run(len, u, ctx, fast), &e[..], "{ctx}"); e }
fn cmp_bits(len: usize, u: usize, ctx: &str, fast: impl FnOnce(&mut [f32]), oracle: impl FnOnce(&mut [f32])) -> Vec<f32> { let mut e = vec![0.0; len]; oracle(&mut e); for (a, b) in canary_run(len, u, ctx, fast).iter().zip(&e) { assert_eq!(a.to_bits(), b.to_bits(), "{ctx}"); } e }
#[allow(clippy::too_many_arguments)]
fn cmp_strided(rows: usize, cols: usize, st: usize, u: usize, tol: f32, ctx: &str, fast: impl FnOnce(&mut [f32]), oracle: impl FnOnce(&mut [f32])) { let mut e = vec![0.0; rows * st]; oracle(&mut e); assert_strided(&canary_run(rows * st, u, ctx, fast), rows, cols, st, true, tol, ctx, &e); }
#[allow(clippy::too_many_arguments)]
fn check_par_gap(pool: &EnginePool, out_ref: &[f32], gap_ref: Option<&[f32]>, u: usize, tol: f32, gtol: f32, ctx: &str, mut f: impl FnMut(Option<&EnginePool>, &mut [f32], Option<&mut [f32]>)) {
    for p in [Some(pool), None] {
        let (mut out, mut gap) = (CanaryBuf::new(out_ref.len(), u), gap_ref.map(|g| CanaryBuf::<f32>::zeroed(g.len(), 1)));
        f(p, &mut out, gap.as_deref_mut()); out.check(ctx); assert_close(&out, out_ref, tol, ctx);
        if let (Some(g), Some(gr)) = (&gap, gap_ref) { g.check(ctx); assert_close(g, gr, gtol, ctx); }
    }
}

fn gemm_scalar_plain(a: &[f32], lda: usize, b: &PackedB, m: usize) -> Vec<f32> { let mut o = vec![0.0; m * b.n]; unsafe { gemm_packed_tile_scalar(a.as_ptr(), lda, b, o.as_mut_ptr(), b.n, m, Epilogue::bias_act(None, Activation::None)) }; o }
fn dw_scalar_oracle(inp: &[f32], hw: Hw, dw: &DwWeights, geom: &Conv2d, act: Activation, gap: bool) -> (Vec<f32>, Vec<f32>) {
    let out_hw = geom.out_hw(hw); let (mut o, mut g) = (vec![0.0; out_hw.area() * dw.c], vec![0.0; dw.c]);
    dw_conv_nhwc_scalar(inp, hw, dw, geom, &mut o, act, gap.then_some(&mut g)); (o, g)
}
fn fpn_lat_up2_oracle(inp: &[f32], fine: Hw, ic: usize, slat: &PackedB, coarse: &[f32], coarse_hw: Hw) -> Vec<f32> {
    let (fc, mut out) = (slat.n, gemm_scalar_plain(inp, ic, slat, fine.area()));
    for fy in 0..fine.h { for fx in 0..fine.w { let (d, s) = ((fy * fine.w + fx) * fc, ((fy / 2).min(coarse_hw.h - 1) * coarse_hw.w + (fx / 2).min(coarse_hw.w - 1)) * fc); for c in 0..fc { out[d + c] += coarse[s + c]; } } } out
}
fn ffn_scalar_oracle(inp: &[f32], m: usize, c_in: usize, se: Option<&[f32]>, ffn: FfnSpec<'_>, want_gap: bool) -> (Vec<f32>, Vec<f32>) {
    let (ce, co) = (ffn.pw1.n, ffn.pw2.n);
    let xm: Vec<f32> = se.map_or_else(|| inp.to_vec(), |s| (0..m).flat_map(|r| (0..c_in).map(move |c| inp[r * c_in + c] * s[c])).collect());
    let (mut hid, mut out, mut gap) = (vec![0.0; m * ce], vec![0.0; m * co], vec![0.0; co]);
    let e2 = Epilogue { bias: Some(ffn.b2), residual: ffn.has_res.then_some((xm.as_ptr(), c_in)), act: Activation::None, gap_acc: want_gap.then_some(gap.as_mut_ptr()) };
    unsafe { gemm_packed_tile_scalar(xm.as_ptr(), c_in, ffn.pw1, hid.as_mut_ptr(), ce, m, Epilogue::bias_act(Some(ffn.b1), ffn.act1)); gemm_packed_tile_scalar(hid.as_ptr(), ce, ffn.pw2, out.as_mut_ptr(), co, m, e2); }
    if want_gap { gap.iter_mut().for_each(|g| *g /= m as f32); } (out, gap)
}

// ---------- 1. GEMM 6x16 & 4x24 Inline ASM + Epilogues + Multi-K + Stride Gaps ----------

#[allow(clippy::too_many_arguments)]
fn check_gemm_case(a: *const f32, lda: usize, b: &PackedB, m: usize, ldc: usize, u: usize, bias: Option<&[f32]>, res: Option<&[f32]>, ip: bool, act: Activation, gap: bool, tol: f32, ctx: &str) {
    let mut out_a = if ip { CanaryBuf::from(res.unwrap(), u) } else { CanaryBuf::new(m * ldc, u) };
    let (mut out_ref, mut gap_a, mut gap_ref, dst) = (vec![0.0; m * ldc], CanaryBuf::<f32>::zeroed(b.n, 1), vec![0.0; b.n], out_a.as_mut_ptr());
    let mk = |r, g| Epilogue { bias, residual: r, act, gap_acc: g };
    unsafe {
        gemm_packed_tile(a, lda, b, dst, ldc, m, mk(res.map(|r| (if ip { dst.cast_const() } else { r.as_ptr() }, ldc)), gap.then_some(gap_a.as_mut_ptr())));
        gemm_packed_tile_scalar(a, lda, b, out_ref.as_mut_ptr(), ldc, m, mk(res.map(|r| (r.as_ptr(), ldc)), gap.then_some(gap_ref.as_mut_ptr())));
    }
    assert_strided(&out_a, m, b.n, ldc, !ip, tol, ctx, &out_ref); gap_a.check(ctx);
    if gap { assert_close(&gap_a, &gap_ref, 5e-5, ctx); }
}

#[test]
fn checkasm_gemm_asm_6x16_and_4x24_adversarial() {
    type A = Activation;
    let (mut rng, acts) = (Rng::new(101), [A::None, A::Relu, A::Gelu, A::Silu, A::Sigmoid, A::HardSwish { alpha: 1.0 / 6.0, beta: 0.5 }]);
    for panel in [PanelWidth::N16, PanelWidth::N24] {
        let nr = panel.nr();
        for &k in &[1usize, 2, 3, 4, 5, 7, 9, 13, 24, 37, 120, 384, 773] { for &n in &[1usize, 3, 7, 15, 16, 17, 23, 24, 25, 31, 33, 48, 96, 120] {
            let (packed, bias) = (rng.packed_kn(k, n, panel), rng.sym(n, 0.3));
            for m in 1usize..=13 {
                if k >= 384 && !matches!(m, 1 | 4 | 5 | 6 | 7 | 13) { continue; }
                let (lda, ldc, act) = (k + m % 3, n + k % 5, acts[(m + n + k) % 6]);
                let (a, res) = (CanaryBuf::from(&rng.sym(m * lda, 1.0), (m + n) % 4), CanaryBuf::from(&rng.sym(m * ldc, 0.5), (n + 1) % 4));
                check_gemm_case(a.as_ptr(), lda, &packed, m, ldc, (m + k) % 4, ((m + k) % 2 == 0).then_some(&bias), ((m + n) % 2 == 1).then_some(&res), false, act, (m + n + k) % 4 == 0, 2e-5, "gemm");
            }
        }}
        // Extended fused ASM epilogue matrix (multi-KC K=385,768,773, m=49, in-place res) + scale_cols_into
        let mut scaled_slot = PackedBScratch::default();
        for &n in &[nr, nr * 2, nr * 3, 19, 37] { for &k in &[13usize, 128, 385, 768, 773] {
            let (packed, scale, a_sc) = (rng.packed_kn(k, n, panel), rng.vec(n, 0.5, 1.8), rng.sym(7 * k, 1.0));
            let scaled = packed.scale_cols_into(&scale, &mut scaled_slot);
            let mut out_ref = gemm_scalar_plain(&a_sc, k, &packed, 7);
            out_ref.chunks_exact_mut(n).for_each(|r| r.iter_mut().zip(&scale).for_each(|(d, &s)| *d *= s));
            check_close_buf(1, 5e-5, "scale_cols", &out_ref, |o| unsafe { gemm_packed_tile(a_sc.as_ptr(), k, scaled, o.as_mut_ptr(), n, 7, Epilogue::bias_act(None, A::None)) });
            if n % nr != 0 || (k >= 385 && n > nr * 2) { continue; }
            let bias = rng.sym(n, 0.3);
            for &m in &[1usize, 2, 3, 4, 5, 6, 7, 10, 12, 14, 49] {
                if k >= 768 && !matches!(m, 2 | 4 | 6 | 7 | 49) { continue; }
                let (ldc, a, res) = (n + 3, CanaryBuf::from(&rng.sym(m * k, 0.8), 1), rng.sym(m * (n + 3), 0.5));
                for &(b, r, ip, act) in &[
                    (true, false, false, A::None), (false, false, false, A::None), (true, false, false, A::Relu), (true, false, false, A::Gelu),
                    (true, true, false, A::None), (false, true, false, A::None), (true, true, true, A::None), (true, true, false, A::Relu),
                ] { check_gemm_case(a.as_ptr(), k, &packed, m, ldc, 2, b.then_some(&bias), r.then_some(&res), ip, act, false, 5e-5, "fused_asm"); }
            }
        }}
    }
}

#[test]
fn checkasm_gemm_multi_k_canaries() {
    let mut rng = Rng::new(202);
    for panel in [PanelWidth::N16, PanelWidth::N24] { for &n in &[panel.nr(), 48, 37] { for ns in 1usize..=5 { for &m in &[1usize, 4, 6, 11] {
        let (ke, ldc, packed, bias) = (15usize, n + 3, rng.packed_kn(15 * ns, n, panel), rng.sym(n, 0.2));
        let a_slices: Vec<Vec<f32>> = (0..ns).map(|_| rng.sym(m * (ke + 3), 1.0)).collect();
        let ptrs: Vec<KSlice> = a_slices.iter().enumerate().map(|(i, v)| KSlice { a: v.as_ptr(), k_off: i * ke, k_len: ke }).collect();
        for act in [Activation::None, Activation::Relu] {
            let epi = Epilogue::bias_act(Some(&bias), act);
            cmp_strided(m, n, ldc, 3, 2e-5, "multi_k", |o| unsafe { gemm_packed_multi_k(&ptrs, ke + 3, &packed, o.as_mut_ptr(), ldc, m, epi) }, |o| unsafe { gemm_packed_multi_k_scalar(&ptrs, ke + 3, &packed, o.as_mut_ptr(), ldc, m, epi) });
        }
    }}}}
}

// ---------- 2. Math Kernels (erf, gelu, exp, sigmoid, silu, hardswish, softmax) ----------

#[test]
fn checkasm_math_accuracy_and_simd_parity() {
    let erf_f64 = |x: f64| { let t = 1.0 / (1.0 + 0.3275911 * x.abs()); x.signum() * (1.0 - t * (0.254829592 + t * (-0.284496736 + t * (1.421413741 + t * (-1.453152027 + t * 1.061405429)))) * (-x * x).exp()) };
    let mut xs: Vec<f32> = (-1000..=1000).map(|i| i as f32 * 0.01).collect();
    xs.extend_from_slice(&[-100.0, -88.0, -87.3, -20.0, -4.0, -0.0, 0.0, 1e-7, 4.0, 20.0, 80.0, 88.5, 88.72283, 88.72284, 89.0]);
    for &x in &xs { let r = (0.5 * x as f64 * (1.0 + erf_f64(x as f64 / std::f64::consts::SQRT_2))) as f32; assert!((gelu_scalar(x) - r).abs() < 2e-6 + 1e-6 * r.abs(), "gelu({x})"); }
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() {
        use std::arch::x86_64::*;
        unsafe { for c in xs.as_chunks::<8>().0 {
            let v = _mm256_loadu_ps(c.as_ptr());
            for (vo, f, atol, rtol, name) in [
                (avx2_gelu_ps(v), gelu_scalar as fn(f32) -> f32, 2e-6, 1e-6, "gelu"), (avx2_exp_ps(v), f32::exp, 1e-6, 2e-6, "exp"),
                (avx2_sigmoid_ps(v), sigmoid_scalar, 1e-6, 0.0, "sigmoid"), (avx2_silu_ps(v), silu_scalar, 2e-6, 2e-6, "silu"),
                (avx2_hardswish_ps(v, 1.0 / 6.0, 0.5), |x| hardswish_scalar(x, 1.0 / 6.0, 0.5), 2e-6, 1e-6, "hswish"),
            ] {
                let mut out = [0.0f32; 8]; _mm256_storeu_ps(out.as_mut_ptr(), vo);
                for (&a, &x) in out.iter().zip(c) { let r = f(x); if r.is_infinite() { assert_eq!(a, r, "{name}"); } else { assert!((a - r).abs() <= atol + rtol * r.abs(), "{name}({x})"); } }
            }
        }}
    }
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        unsafe { for c in xs.as_chunks::<4>().0 {
            let v = vld1q_f32(c.as_ptr());
            for (vo, f, atol, rtol, name) in [
                (neon_gelu_f32(v), gelu_scalar as fn(f32) -> f32, 2e-6, 1e-6, "gelu"), (neon_exp_f32(v), f32::exp, 1e-6, 2e-6, "exp"),
                (neon_sigmoid_f32(v), sigmoid_scalar, 1e-6, 0.0, "sigmoid"), (neon_silu_f32(v), silu_scalar, 2e-6, 2e-6, "silu"),
                (neon_hardswish_f32(v, 1.0 / 6.0, 0.5), |x| hardswish_scalar(x, 1.0 / 6.0, 0.5), 2e-6, 1e-6, "hswish"),
            ] {
                let mut out = [0.0f32; 4]; vst1q_f32(out.as_mut_ptr(), vo);
                for (&a, &x) in out.iter().zip(c) { let r = f(x); if r.is_infinite() { assert_eq!(a, r, "{name}"); } else { assert!((a - r).abs() <= atol + rtol * r.abs(), "{name}({x})"); } }
            }
        }}
    }
    let mut rng = Rng::new(303);
    for len in [1usize, 3, 7, 8, 9, 15, 16, 17, 31, 127, 257] {
        let mut sm_ref = rng.sym(len, 12.0); let mut sm_a = CanaryBuf::from(&sm_ref, len % 4);
        softmax_inplace(&mut sm_a); softmax_inplace_scalar(&mut sm_ref); sm_a.check("softmax"); assert_close(&sm_a, &sm_ref, 2e-6, "softmax");
    }
    // NaN/Inf parity: NaN must not turn into 0.0 (sigmoid 1.0) or mask a larger finite softmax max.
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() {
        use std::arch::x86_64::*;
        let special = [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, -0.0, 0.0, -1000.0, 1000.0, -f32::NAN];
        let (mut eo, mut so) = ([0.0f32; 8], [0.0f32; 8]);
        unsafe {
            let v = _mm256_loadu_ps(special.as_ptr());
            _mm256_storeu_ps(eo.as_mut_ptr(), avx2_exp_ps(v));
            _mm256_storeu_ps(so.as_mut_ptr(), avx2_sigmoid_ps(v));
        }
        assert!(eo[0].is_nan() && eo[7].is_nan() && so[0].is_nan() && so[7].is_nan());
        assert_eq!((eo[1], eo[2], so[1], so[2]), (0.0, f32::INFINITY, 0.0, 1.0));
    }
    #[cfg(target_arch = "aarch64")]
    {
        use std::arch::aarch64::*;
        let special = [f32::NAN, f32::NEG_INFINITY, f32::INFINITY, -0.0, 0.0, -1000.0, 1000.0, -f32::NAN];
        let (mut eo, mut so, mut go, mut ho) = ([0.0f32; 8], [0.0f32; 8], [0.0f32; 8], [0.0f32; 8]);
        unsafe {
            for (i, c) in special.as_chunks::<4>().0.iter().enumerate() {
                let v = vld1q_f32(c.as_ptr());
                let off = i * 4;
                vst1q_f32(eo.as_mut_ptr().add(off), neon_exp_f32(v));
                vst1q_f32(so.as_mut_ptr().add(off), neon_sigmoid_f32(v));
                vst1q_f32(go.as_mut_ptr().add(off), neon_gelu_f32(v));
                vst1q_f32(ho.as_mut_ptr().add(off), neon_hardswish_f32(v, 1.0 / 6.0, 0.5));
            }
        }
        assert!(eo[0].is_nan() && eo[7].is_nan() && so[0].is_nan() && so[7].is_nan());
        assert_eq!((eo[1], eo[2], so[1], so[2]), (0.0, f32::INFINITY, 0.0, 1.0));
        assert!(go[0].is_nan() && go[7].is_nan() && ho[0].is_nan() && ho[7].is_nan());
    }
    let mut sm_nan = [100.0f32, 0.0, 0.0, 0.0, f32::NAN, 0.0, 0.0, 0.0];
    softmax_inplace(&mut sm_nan);
    assert!(sm_nan.iter().all(|v| v.is_nan()), "softmax NaN propagation: {sm_nan:?}");
    // CTC: a NaN in the upper 8 lanes of a 16-class panel must not mask a valid argmax in the lower 8.
    let mut ctc_bias = vec![0.0f32; 32];
    ctc_bias[16] = 100.0;
    ctc_bias[24] = f32::NAN;
    let w_ctc = PackedB::from_matmul_kn(&vec![0.0f32; 4 * 32], 4, 32, PanelWidth::N16);
    let hidden = vec![0.0f32; 7 * 4];
    let starts = vec![true; 7];
    let (mut cls, mut prob, mut sc) = (vec![0u32; 7], vec![0.0f32; 7], vec![ThreadScratch::default()]);
    let pool = EnginePool::new(1);
    ctc_argmax_cond_softmax(&pool, &hidden, &w_ctc, &ctc_bias, 7, &starts, None, &mut cls, &mut prob, &mut sc, &crate::CancelToken::new());
    assert!(cls.iter().all(|&c| c == 16), "CTC NaN masked valid argmax: {cls:?}");
}

#[test]
fn checkasm_ctc_masked_parity() {
    let (mut rng, (pool, mut scratch)) = (Rng::new(505), pool_scratch(2));

    // Crafted case: c_dict = 53 (3 full panels + 5-class tail). Mask keeps blank (0),
    // class 3, panel-2 classes 32/36, tail classes 49/52; panel 1 (classes 16..32) is
    // completely masked (0x0000). A masked class sits 30 logits above the best allowed
    // class (class 2 = 80 vs class 32 = 50), beyond the 24-logit conditional-softmax
    // window, so the allowed path must still find class 32 while calibrating its
    // probability against the full softmax denominator.
    let (cd, tt, k) = (53usize, 7usize, 3usize);
    let mut bias: Vec<f32> = (0..cd).map(|i| -10.0 - 0.1 * i as f32).collect();
    bias[0] = 20.0;
    bias[2] = 80.0;
    bias[17] = 75.0;
    bias[32] = 50.0;
    bias[36] = 45.0;
    bias[49] = 30.0;
    bias[52] = 40.0;
    let mask: Vec<u16> = vec![0x0009, 0x0000, 0x0011, 0x0012];
    let w_ctc = PackedB::from_matmul_kn(&vec![0.0f32; k * cd], k, cd, PanelWidth::N16);
    let hid = rng.sym(tt * k, 1.0);
    let starts = vec![true; tt];
    let (mut cls, mut prob) = (CanaryBuf::<u32>::new(tt, 0), CanaryBuf::new(tt, 1));
    ctc_argmax_cond_softmax(&pool, &hid, &w_ctc, &bias, tt, &starts, Some(&mask), &mut cls, &mut prob, &mut scratch, &crate::CancelToken::new());
    cls.check("ctc masked cls"); prob.check("ctc masked probs");
    let (mut cls_sc, mut prob_sc, mut row_buf) = (vec![0u32; tt], vec![0.0f32; tt], vec![0.0f32; cd]);
    unsafe { ctc_tile_scalar(hid.as_ptr(), &w_ctc, &bias, tt, row_buf.as_mut_ptr(), &starts, &mut cls_sc, &mut prob_sc, Some(&mask)) };
    let max_all = bias.iter().copied().fold(f32::NEG_INFINITY, f32::max);
    let denom: f32 = bias.iter().map(|&v| (v - max_all).exp()).sum();
    let expected_p = (bias[32] - max_all).exp() / denom;
    for t in 0..tt {
        assert_eq!(cls[t], 32, "masked ctc class t={t}");
        assert_eq!(cls_sc[t], 32, "masked ctc scalar class t={t}");
        assert!((prob[t] - expected_p).abs() < 1e-5, "masked ctc full-softmax prob t={t}: {} vs {expected_p}", prob[t]);
        assert!((prob[t] - prob_sc[t]).abs() < 1e-5, "masked ctc prob parity t={t}: {} vs {}", prob[t], prob_sc[t]);
    }

    // Randomised parity against the scalar oracle and exact full-softmax reference across
    // tails, completely masked panels, partial panels, and masked classes far above allowed.
    for &(tt, k, cd) in &[(1usize, 13, 17), (19, 80, 257), (37, 120, 67), (193, 120, 145)] {
        let (hid, wr, mut bias) = (rng.sym(tt * k, 1.0), rng.sym(k * cd, 0.5), rng.sym(cd, 0.5));
        if tt == 37 { bias[2] += 35.0; }
        let mut mask = vec![0u16; cd.div_ceil(16)];
        for (pb, slot) in mask.iter_mut().enumerate() {
            let (n0, n_len) = (pb * 16, (cd - pb * 16).min(16));
            let mut bits = match pb {
                0 => 0x0001 | (1 << 5) | (1 << 9),
                1 => 0x0000,
                _ => 0x9999,
            };
            if n_len < 16 { bits &= (1 << n_len) - 1; }
            if (n0..n0 + 16).contains(&(cd - 1)) { bits |= 1 << (cd - 1 - n0); }
            *slot = bits;
        }
        let (w_ctc, is_start) = (PackedB::from_matmul_kn(&wr, k, cd, PanelWidth::N16), (0..tt).map(|t| matches!(t, 0 | 10 | 96)).collect::<Vec<_>>());
        let (mut cls_a, mut prob_a) = (CanaryBuf::<u32>::new(tt, 0), CanaryBuf::new(tt, 1));
        ctc_argmax_cond_softmax(&pool, &hid, &w_ctc, &bias, tt, &is_start, Some(&mask), &mut cls_a, &mut prob_a, &mut scratch, &crate::CancelToken::new());
        cls_a.check("ctc masked cls"); prob_a.check("ctc masked probs");
        let (mut cls_sc, mut prob_sc, mut row_buf) = (vec![0u32; tt], vec![0.0f32; tt], vec![0.0f32; cd]);
        unsafe { ctc_tile_scalar(hid.as_ptr(), &w_ctc, &bias, tt, row_buf.as_mut_ptr(), &is_start, &mut cls_sc, &mut prob_sc, Some(&mask)) };
        let (mut prev, mut logits) = (0u32, vec![0.0f32; cd]);
        for t in 0..tt {
            if is_start[t] { prev = 0; }
            for o in 0..cd { logits[o] = (0..k).fold(bias[o], |s, i| s + hid[t * k + i] * wr[i * cd + o]); }
            let max_all = logits.iter().copied().fold(f32::NEG_INFINITY, f32::max);
            let (rc, rv) = logits.iter().enumerate().fold((0usize, f32::NEG_INFINITY), |a, (i, &v)| {
                if (mask[i / 16] >> (i % 16)) & 1 != 0 && v > a.1 { (i, v) } else { a }
            });
            let rp = (rv - max_all).exp() / logits.iter().map(|&v| (v - max_all).exp()).sum::<f32>();
            assert_eq!(cls_a[t] as usize, rc, "ctc masked t={t}");
            assert_eq!(cls_sc[t] as usize, rc, "ctc masked scalar t={t}");
            if rc != 0 && rc as u32 != prev {
                assert!((prob_a[t] - rp).abs() < 1e-5, "ctc masked prob t={t}: {} vs {rp}", prob_a[t]);
                assert!((prob_sc[t] - rp).abs() < 1e-5, "ctc masked scalar prob t={t}: {} vs {rp}", prob_sc[t]);
                assert!((prob_a[t] - prob_sc[t]).abs() < 1e-5, "ctc masked parity t={t}: {} vs {}", prob_a[t], prob_sc[t]);
            } else if rc == 0 {
                assert_eq!(prob_a[t], 0.0, "ctc masked blank prob t={t}");
            }
            prev = rc as u32;
        }
    }
}

// ---------- 3. Direct NHWC Dense Conv & Depthwise Conv (Full + Row-Range) ----------

#[test]
fn checkasm_direct_dense_and_depthwise_conv() {
    type A = Activation;
    let (mut rng, (pool, mut scratch)) = (Rng::new(404), pool_scratch(2));
    // Dense Conv (incl. SAME_UPPER 2x2 strided Concat & 1x1 edge)
    for &(ih, iw, ic, oc, kh, kw, sh, sw, pt, pl, ex) in &[
        (8usize, 8usize, 3, 24, 3, 3, 2, 2, 1, 1, 0), (7, 9, 3, 16, 3, 3, 2, 2, 1, 1, 0), (9, 11, 24, 12, 2, 2, 1, 1, 0, 0, 0),
        (9, 11, 12, 24, 2, 2, 1, 1, 0, 0, 24), (10, 13, 48, 24, 3, 3, 2, 2, 1, 1, 0), (7, 7, 96, 24, 3, 3, 1, 1, 1, 1, 0), (1, 1, 16, 17, 3, 3, 1, 1, 1, 1, 0),
    ] {
        let (in_hw, geom) = (Hw::new(ih, iw), Conv2d::new(ConvAxis::new(kh, sh, pt), ConvAxis::new(kw, sw, pl)));
        let out_hw = Hw::new(if kh == 2 && pt == 0 { ih } else { (ih + 2 * pt - kh) / sh + 1 }, if kw == 2 && pl == 0 { iw } else { (iw + 2 * pl - kw) / sw + 1 });
        let (st, inp, bias, (w, packed)) = (oc + ex, rng.sym(ih * iw * ic, 1.0), rng.sym(oc, 0.2), rng.packed_conv(oc, ic, kh, kw, 0.4, PanelWidth::auto(oc)));
        cmp_strided(out_hw.area(), oc, st, 1, 3e-5, "dense_conv",
            |o| { let epi = Epilogue::bias_act(Some(&bias), A::Relu); for oy in 0..out_hw.h { unsafe { conv_dense_row(InGrid::new(inp.as_ptr(), in_hw, ic), &packed, &geom, oy, out_hw.w, OutRow::new(o.as_mut_ptr().add(oy * out_hw.w * st), st), epi) }; } },
            |o| conv_dense_nhwc_scalar(&inp, in_hw, ic, &w, Some(&bias), oc, &geom, out_hw, o, st, A::Relu));
    }
    // Depthwise Conv (3x3/5x5/7x7/1x7/1x5, strides, prime C, kernel > image, par & single + GAP)
    for &(h, w, c, kh, kw, sh, sw, pt, pl, act) in &[
        (9usize, 13usize, 48, 3, 3, 1, 1, 1, 1, A::None), (10, 14, 32, 3, 3, 2, 2, 1, 1, A::None), (12, 17, 96, 3, 3, 2, 1, 1, 1, A::None),
        (11, 15, 64, 5, 5, 1, 1, 2, 2, A::None), (13, 19, 96, 7, 7, 1, 1, 3, 3, A::None), (1, 23, 120, 1, 7, 1, 1, 0, 3, A::Silu),
        (1, 21, 160, 1, 5, 1, 1, 0, 2, A::HardSwish { alpha: 1.0 / 6.0, beta: 0.5 }), (5, 7, 19, 3, 3, 1, 1, 1, 1, A::Relu), (3, 3, 7, 7, 7, 1, 1, 3, 3, A::None),
    ] {
        let (hw, geom, inp, dw) = (Hw::new(h, w), Conv2d::new(ConvAxis::new(kh, sh, pt), ConvAxis::new(kw, sw, pl)), rng.sym(h * w * c, 1.0), rng.dw(c, kh, kw, true));
        let (out_ref, gap_ref) = dw_scalar_oracle(&inp, hw, &dw, &geom, act, true);
        check_par_gap(&pool, &out_ref, Some(&gap_ref), 3, 3e-5, 5e-5, "dw_conv", |p, o, g| dw_conv_nhwc(p, &inp, hw, &dw, &geom, o, act, g, &mut scratch));
    }
    // `dw3x3_row_range` (interior AVX2, stride-2, sub-ranges)
    for &(h, w, c, sh, sw, act) in &[(9usize, 37usize, 48, 1, 1, A::None), (10, 34, 96, 2, 2, A::None), (8, 29, 19, 1, 1, A::Relu), (6, 25, 64, 2, 1, A::None)] {
        let (hw, geom, inp, dw) = (Hw::new(h, w), Conv2d::new(ConvAxis::new(3, sh, 1), ConvAxis::new(3, sw, 1)), rng.sym(h * w * c, 1.0), rng.dw(c, 3, 3, true));
        let out_hw = geom.out_hw(hw);
        for oy in [0, out_hw.h / 2, out_hw.h - 1] { for &(x0, x1) in &[(0usize, out_hw.w), (0, (out_hw.w / 2).max(1)), (1.min(out_hw.w - 1), out_hw.w)] {
            cmp_close((x1 - x0) * c, 1, 3e-5, "dw3x3_range",
                |o| unsafe { dw3x3_row_range(inp.as_ptr(), hw, &dw, sh, sw, oy, x0..x1, o.as_mut_ptr(), act, None) },
                |o| unsafe { dw_conv_row_xrange_scalar(inp.as_ptr(), hw, &dw, &geom, oy, x0..x1, o.as_mut_ptr(), act, None) });
        }}
    }
}

// ---------- 4. Pool, Dual-ConvTranspose, LayerNorm, SVTR MHA, Fused FFN/DW-FFN, CTC ----------

#[test]
fn checkasm_pool_dual_ct_ln_mha_ffn_ctc() {
    let (mut rng, (pool, mut scratch)) = (Rng::new(606), pool_scratch(4));
    // MaxPool 2x2 s1 SAME_UPPER (strided Concat, with/without right edge & row1)
    for &(w, c, st) in &[(1usize, 16, 32), (13, 24, 48), (19, 19, 38)] {
        let (r0, r1) = (rng.sym((w + 1) * c, 2.0), rng.sym((w + 1) * c, 2.0));
        for (hr1, hr) in [(true, false), (true, true), (false, false), (false, true)] {
            let r1p = hr1.then_some(r1.as_ptr());
            cmp_strided(w, c, st, 1, 0.0, "maxpool", |o| unsafe { maxpool2x2_same_upper_row_ext(r0.as_ptr(), r1p, w, c, OutRow::new(o.as_mut_ptr(), st), hr) }, |o| unsafe { maxpool2x2_same_upper_row_scalar_ext(r0.as_ptr(), r1p, w, c, OutRow::new(o.as_mut_ptr(), st), hr) });
        }
    }
    // Dual-ConvTranspose 2x2 s2 (`c_head={16,24,17}`, multi-chunk `w4` + naive 2-step NCHW oracle)
    for &ch in &[16usize, 24, 17] { for &w4 in &[1usize, 2, 3, 7, 16, 33, 67] {
        let (h4, b2, h, w) = (3usize, 0.201487f32, 12usize, w4 * 4);
        let (inp, w1, b1, w2) = (rng.sym(h4 * w4 * ch, 1.0), rng.sym(ch * ch * 4, 0.3), rng.sym(ch, 0.2), rng.sym(ch * 4, 0.4));
        let (dct, mut prob_sc, mut mid, mut out4) = (DualConvTranspose::new(&w1, &b1, &w2, b2, ch), vec![0.0; h * w], vec![0.0; w4 * 4 * ch], vec![0.0; w4 * 16]);
        for oy in 0..h4 { unsafe { dct.run_row_scalar(inp.as_ptr().add(oy * w4 * ch), w4, oy, w, prob_sc.as_mut_ptr(), mid.as_mut_ptr(), out4.as_mut_ptr()) }; }
        check_close_buf(3, 2e-5, "dual_ct", &prob_sc, |o| for oy in 0..h4 { unsafe { dct.run_row(inp.as_ptr().add(oy * w4 * ch), w4, oy, w, o.as_mut_ptr(), mid.as_mut_ptr(), out4.as_mut_ptr()) }; });
        if w4 == 7 && ch != 17 {
            let (h2, w2s, mut t1, mut prob_ref) = (h4 * 2, w4 * 2, vec![0.0; h4 * w4 * 4 * ch], vec![0.0; h * w]);
            for y in 0..h4 { for x in 0..w4 { for a in 0..2 { for b in 0..2 { for oc in 0..ch { t1[((2 * y + a) * w2s + 2 * x + b) * ch + oc] = (0..ch).fold(b1[oc], |s, ic| s + inp[(y * w4 + x) * ch + ic] * w1[((ic * ch + oc) * 2 + a) * 2 + b]).max(0.0); }}}}}
            for y2 in 0..h2 { for x2 in 0..w2s { for c in 0..2 { for d in 0..2 { prob_ref[(2 * y2 + c) * w + 2 * x2 + d] = sigmoid_scalar((0..ch).fold(b2, |s, ic| s + t1[(y2 * w2s + x2) * ch + ic] * w2[(ic * 2 + c) * 2 + d])); }}}}
            assert_close(&prob_sc, &prob_ref, 2e-5, "dual_ct_nchw");
        }
    }}
    // LayerNorm & SVTR MHA (`hd=15`/`hd=11` d_pad=16 AVX2 + `hd=8` d_pad=8 scalar)
    for &d in &[13usize, 120] {
        let (rows, inp, gamma, beta) = (11, rng.sym(11 * d, 2.0), rng.vec(d, 0.5, 1.5), rng.sym(d, 0.5));
        cmp_close(rows * d, 2, 2e-5, "layernorm", |o| layernorm_rows(&inp, rows, d, &gamma, &beta, 1e-5, o), |o| layernorm_rows_scalar(&inp, rows, d, &gamma, &beta, 1e-5, o));
    }
    for &(heads, hd) in &[(8usize, 15), (3, 11), (4, 8)] {
        let (b, t, c, scale, d_pad, qkv) = (2, 13, heads * hd, 1.0 / (hd as f32).sqrt(), hd.div_ceil(8) * 8, rng.sym(2 * 13 * 3 * heads * hd, 0.6));
        let buf = scratch[0].buf_c.acquire(3 * t * d_pad + 4 * t).as_mut_ptr();
        let mut out_ref = vec![0.0; b * t * c];
        for bi in 0..b { for h in 0..heads { unsafe { svtr_mha_head_from_qkv_scalar(qkv.as_ptr().add(bi * t * 3 * c), t, c, h, hd, d_pad, scale, buf, out_ref.as_mut_ptr().add(bi * t * c)) }; } }
        check_close_buf(1, 2e-5, "svtr_mha", &out_ref, |o| for bi in 0..b { for h in 0..heads { unsafe { svtr_mha_head_from_qkv(qkv.as_ptr().add(bi * t * 3 * c), t, c, h, hd, d_pad, scale, buf, o.as_mut_ptr().add(bi * t * c)) }; } });
    }
    // Tile-pipelined Fused FFN (SE + res + GAP, par & single)
    let (m, cin, cexp) = (137, 48, 96);
    let (inp, se, pw1, pw2, b1, b2) = (rng.sym(m * cin, 1.0), rng.vec(cin, 0.2, 1.0), rng.packed_kn(cin, cexp, PanelWidth::N16), rng.packed_kn(cexp, cin, PanelWidth::N16), rng.sym(cexp, 0.2), rng.sym(cin, 0.2));
    let spec = FfnSpec { pw1: &pw1, b1: &b1, act1: Activation::Gelu, pw2: &pw2, b2: &b2, has_res: true };
    let (out_ref, gap_ref) = ffn_scalar_oracle(&inp, m, cin, Some(&se), spec, true);
    check_par_gap(&pool, &out_ref, Some(&gap_ref), 2, 4e-5, 4e-5, "ffn_fused", |p, o, g| ffn_fused(p, &inp, m, cin, Some(&se), spec, o, g, &mut scratch));
    // Fused single-pass `dw3x3_ffn_fused` (par & single across `FixedMc`/`AdaptiveL2`, strides, prime C)
    for &(ih, iw, cin, cexp, cout, sh, sw, has_res, want_gap) in &[
        (5usize, 110usize, 48, 96, 48, 1, 1, true, true), (10, 14, 96, 384, 192, 2, 2, false, false),
        (4, 62, 192, 512, 192, 1, 1, true, true), (6, 30, 192, 384, 192, 2, 1, true, false), (7, 11, 19, 32, 19, 1, 1, true, true),
    ] {
        let (hw, geom, inp, dw) = (Hw::new(ih, iw), Conv2d::new(ConvAxis::new(3, sh, 1), ConvAxis::new(3, sw, 1)), rng.sym(ih * iw * cin, 0.8), rng.dw(cin, 3, 3, true));
        let (pw1, pw2, b1, b2) = (rng.packed_kn(cin, cexp, PanelWidth::auto(cexp)), rng.packed_kn(cexp, cout, PanelWidth::auto_kn(cexp, cout)), rng.sym(cexp, 0.15), rng.sym(cout, 0.15));
        let spec = FfnSpec { pw1: &pw1, b1: &b1, act1: Activation::Gelu, pw2: &pw2, b2: &b2, has_res };
        let (dw_ref, _) = dw_scalar_oracle(&inp, hw, &dw, &geom, Activation::None, false);
        let (out_ref, gap_ref) = ffn_scalar_oracle(&dw_ref, geom.out_hw(hw).area(), cin, None, spec, want_gap);
        for budget in [FfnTileBudget::FixedMc, FfnTileBudget::AdaptiveL2] {
            check_par_gap(&pool, &out_ref, want_gap.then_some(&gap_ref), 2, 5e-5, 5e-5, "dw3x3_ffn", |p, o, g| dw3x3_ffn_fused(p, &inp, hw, &dw, sh, sw, spec, budget, o, g, &mut scratch));
        }
    }
    // Page-wide zero-logit MC=96 CTC + online softmax (deep valleys, tied winners across panels, 2 full tiles + tail)
    for &(tt, k, cd) in &[(1usize, 13, 17), (19, 80, 257), (37, 120, 67), (193, 120, 145)] {
        let (hid, mut wr, mut bias) = (rng.sym(tt * k, 1.0), rng.sym(k * cd, 0.5), rng.sym(cd, 0.5));
        if cd > 50 { bias[16..48].iter_mut().for_each(|b| *b -= 45.0); bias[5] += 18.0; bias[cd - 3] += 18.0; }
        if tt == 193 { bias[cd - 3] = bias[5]; wr.chunks_exact_mut(cd).for_each(|r| r[cd - 3] = r[5]); }
        let (w_ctc, is_start, mut cls_a, mut prob_a) = (PackedB::from_matmul_kn(&wr, k, cd, PanelWidth::N16), (0..tt).map(|t| matches!(t, 0 | 10 | 96)).collect::<Vec<_>>(), CanaryBuf::<u32>::new(tt, 0), CanaryBuf::new(tt, 1));
        ctc_argmax_cond_softmax(&pool, &hid, &w_ctc, &bias, tt, &is_start, None, &mut cls_a, &mut prob_a, &mut scratch, &crate::CancelToken::new());
        cls_a.check("ctc cls"); prob_a.check("ctc probs");
        let (mut cls_sc, mut prob_sc, mut row_buf) = (vec![0u32; tt], vec![0.0f32; tt], vec![0.0f32; cd]);
        unsafe { ctc_tile_scalar(hid.as_ptr(), &w_ctc, &bias, tt, row_buf.as_mut_ptr(), &is_start, &mut cls_sc, &mut prob_sc, None) };
        let (mut prev, mut logits) = (0u32, vec![0.0; cd]);
        for t in 0..tt {
            if is_start[t] { prev = 0; }
            for o in 0..cd { logits[o] = (0..k).fold(bias[o], |s, i| s + hid[t * k + i] * wr[i * cd + o]); }
            softmax_inplace_scalar(&mut logits);
            let (rc, rp) = logits.iter().enumerate().fold((0usize, f32::MIN), |a, (i, &p)| if p > a.1 { (i, p) } else { a });
            assert_eq!(cls_a[t] as usize, rc, "ctc t={t}");
            assert_eq!(cls_sc[t] as usize, rc, "ctc_scalar t={t}");
            if rc != 0 && rc as u32 != prev {
                assert!((prob_a[t] - rp).abs() < 2e-5, "ctc prob t={t}");
                assert!((prob_sc[t] - rp).abs() < 2e-5, "ctc_scalar prob t={t}");
            }
            prev = rc as u32;
        }
    }
}

// ---------- 5. Fused L2 FPN Kernels (DW GAP, DW->PW*SE, Lat*SE+up2, Zero-out2 Level-2 FPN) ----------

#[test]
fn checkasm_fused_fpn_kernels_and_canaries() {
    let (mut rng, (pool, mut scratch)) = (Rng::new(808), pool_scratch(2));
    for &(h, w, c, k, pad, has_bias) in &[(13usize, 17usize, 96, 7, 3, true), (11, 15, 64, 5, 2, true), (9, 11, 19, 3, 1, false), (3, 4, 24, 7, 3, true), (1, 7, 17, 5, 2, true)] {
        let (hw, geom, inp, dw) = (Hw::new(h, w), Conv2d::sym(k, 1, pad), rng.sym(h * w * c, 1.0), rng.dw(c, k, k, has_bias));
        let (_, gap_ref) = dw_scalar_oracle(&inp, hw, &dw, &geom, Activation::None, true);
        check_close_buf(1, 3e-5, "dw_gap", &gap_ref, |o| compute_dw_gap_exact(&pool, &inp, hw, &dw, pad, o, &mut scratch));
    }
    for &(h, w, fc, ch, k, pad) in &[(13usize, 19usize, 96, 24, 7, 3), (11, 15, 64, 16, 5, 2), (7, 9, 19, 17, 3, 1)] {
        let (hw, geom, inp, dw, mut spw_slot) = (Hw::new(h, w), Conv2d::sym(k, 1, pad), rng.sym(h * w * fc, 1.0), rng.dw(fc, k, k, true), PackedBScratch::default());
        let spw = rng.scaled_pw(ch, fc, &mut spw_slot);
        let (dw_ref, _) = dw_scalar_oracle(&inp, hw, &dw, &geom, Activation::None, false);
        check_close_buf(1, 4e-5, "dw_pw_se", &gemm_scalar_plain(&dw_ref, fc, spw, hw.area()), |o| dw_then_pw_se_fused(&pool, &inp, hw, &dw, pad, spw, o, &mut scratch));
    }
    for &(ch, cw, fh, fw, ic, fc) in &[(5usize, 7usize, 10, 14, 48, 96), (6, 5, 11, 10, 32, 64), (3, 4, 7, 9, 19, 17)] {
        let (fine, coarse_hw, mut slat_slot) = (Hw::new(fh, fw), Hw::new(ch, cw), PackedBScratch::default());
        let (inp, coarse, slat) = (rng.sym(fine.area() * ic, 1.0), rng.sym(coarse_hw.area() * fc, 1.0), rng.scaled_pw(fc, ic, &mut slat_slot));
        check_close_buf(1, 3e-5, "lat_up2", &fpn_lat_up2_oracle(&inp, fine, ic, slat, &coarse, coarse_hw), |o| lateral_se_plus_up2_fused(&pool, &inp, fine, slat, &coarse, coarse_hw, o, &mut scratch));
    }
    // Zero-out2 fused Level-2 FPN (multi-X-tile `w0=140`, 5x5, tiny `3x4` kernel > image)
    for &(h0, w0, ic, fc, ch, k, pad) in &[(14usize, 140usize, 48, 96, 24, 7, 3), (13, 19, 32, 64, 16, 5, 2), (3, 4, 19, 17, 17, 7, 3)] {
        let (fine, coarse_hw, geom) = (Hw::new(h0, w0), Hw::new(h0.div_ceil(2), w0.div_ceil(2)), Conv2d::sym(k, 1, pad));
        let (p2, out3, dw) = (rng.sym(fine.area() * ic, 1.0), rng.sym(coarse_hw.area() * fc, 1.0), rng.dw(fc, k, k, true));
        let (mut slat_slot, mut spw_slot) = (PackedBScratch::default(), PackedBScratch::default());
        let (slat, spw) = (rng.scaled_pw(fc, ic, &mut slat_slot), rng.scaled_pw(ch, fc, &mut spw_slot));
        let (dw_ref, gap_ref) = dw_scalar_oracle(&fpn_lat_up2_oracle(&p2, fine, ic, slat, &out3, coarse_hw), fine, &dw, &geom, Activation::None, true);
        check_close_buf(1, 5e-5, "fused_l2 gap", &gap_ref, |o| compute_fused_lat_dw_gap_exact(&pool, &p2, fine, slat, &out3, coarse_hw, &dw, pad, o, &mut scratch));
        check_close_buf(2, 6e-5, "fused_l2 pan", &gemm_scalar_plain(&dw_ref, fc, spw, fine.area()), |o| fused_lat_up2_pan_head(&pool, &p2, fine, slat, &out3, coarse_hw, &dw, pad, spw, o, &mut scratch));
    }
}

// ---------- 6. Unified Rolling-Ring StemV6 (F32 X-Tiles & Image Strips) vs Scalar Oracle ----------

#[test]
fn checkasm_stem_v6_rolling_ring_and_canaries() {
    let mut rng = Rng::new(909);
    let mut mk = |ic, oc, k| { let ((w, pb), b) = (rng.packed_conv(oc, ic, k, k, 0.25, PanelWidth::auto_kn(ic * k * k, oc)), rng.sym(oc, 0.1)); (w, b.clone(), DenseConv { w: pb, bias: Some(AlignedBuf::from_slice(&b)) }) };
    let ((kw0, b0, conv0), (kw1, b1, conv1), (kw2, b2, conv2), (kw3, b3, conv3), (kw4, b4, conv4)) = (mk(3, 24, 3), mk(24, 12, 2), mk(12, 24, 2), mk(48, 24, 3), mk(24, 48, 1));
    let (stem, mut scratch) = (StemV6 { conv0, conv1, conv2, conv3, conv4 }, [ThreadScratch::default(), ThreadScratch::default()]);
    let stem_oracle = |inp: &[f32], hw: Hw| {
        let (hw2, hw4) = (Hw::new(hw.h / 2, hw.w / 2), Hw::new(hw.h / 4, hw.w / 4));
        let (mut t0, mut t1, mut cat, mut t3, mut out) = (vec![0.0; hw2.area() * 24], vec![0.0; hw2.area() * 12], vec![0.0; hw2.area() * 48], vec![0.0; hw4.area() * 24], vec![0.0; hw4.area() * 48]);
        let conv = |i: &[f32], ihw, ic, kw: &[f32], b: &[f32], oc, geom, ohw, o: &mut [f32], st| conv_dense_nhwc_scalar(i, ihw, ic, kw, Some(b), oc, &geom, ohw, o, st, Activation::Relu);
        conv(inp, hw, 3, &kw0, &b0, 24, Conv2d::sym(3, 2, 1), hw2, &mut t0, 24); conv(&t0, hw2, 24, &kw1, &b1, 12, Conv2d::sym(2, 1, 0), hw2, &mut t1, 12);
        for oy in 0..hw2.h { unsafe { maxpool2x2_same_upper_row_scalar_ext(t0.as_ptr().add(oy * hw2.w * 24), (oy + 1 < hw2.h).then(|| t0.as_ptr().add((oy + 1) * hw2.w * 24)), hw2.w, 24, OutRow::new(cat.as_mut_ptr().add(oy * hw2.w * 48), 48), false) }; }
        conv(&t1, hw2, 12, &kw2, &b2, 24, Conv2d::sym(2, 1, 0), hw2, &mut cat[24..], 48); conv(&cat, hw2, 48, &kw3, &b3, 24, Conv2d::sym(3, 2, 1), hw4, &mut t3, 24);
        conv(&t3, hw4, 24, &kw4, &b4, 48, Conv2d::sym(1, 1, 0), hw4, &mut out, 48); out
    };
    for &(w, tile_w4) in &[(64usize, 64), (96, 13), (136, 17), (320, 64), (512, 64)] {
        let (hw, h4, w4, inp) = (Hw::new(48, w), 12usize, w / 4, rng.sym(48 * w * 3, 1.0));
        check_close_buf(1, 3e-5, "stem_f32", &stem_oracle(&inp, hw), |o| for x4 in (0..w4).step_by(tile_w4) { unsafe { stem.run_tile(StemInput::F32 { data: &inp, hw }, 0..h4, x4..(x4 + tile_w4).min(w4), o.as_mut_ptr(), &mut scratch[0]) }; });
    }
    for &(sw, sh, dw, dh, alpha) in &[(150u32, 110, 96usize, 64usize, false), (150, 110, 96, 64, true), (40, 30, 64, 64, false), (40, 30, 64, 64, true)] {
        let (rgba, h4, w4) = (rng.rgba((sw * sh) as usize, if alpha { 17 } else { 0 }), dh / 4, dw / 4);
        let img = ImageRef::new(&rgba, sw, sh, sw as usize * 4).unwrap();
        let plan = img.resize_plan(NonZeroUsize::new(dw).unwrap(), NonZeroUsize::new(dh).unwrap());
        let f32_in: Vec<f32> = img.resize_rgb(dw as u32, dh as u32).iter().flat_map(|p| [IMAGENET_BGR_LUT[0][p[2] as usize], IMAGENET_BGR_LUT[1][p[1] as usize], IMAGENET_BGR_LUT[2][p[0] as usize]]).collect();
        check_close_buf(2, 3e-5, "stem_img", &stem_oracle(&f32_in, Hw::new(dh, dw)), |o| for (i, yr) in [0..h4 / 2, h4 / 2..h4].into_iter().enumerate() { unsafe { stem.run_tile(StemInput::Image(&plan), yr, 0..w4, o.as_mut_ptr(), &mut scratch[i]) }; });
    }
}

// ---------- 7. Bit-exact Image, simd_img, Crop, DB Postprocess, Blank & Dekker Pool ----------

#[test]
fn checkasm_image_simd_crop_postprocess_and_pool() {
    use crate::simd_img::*;
    let mut rng = Rng::new(707);

    // 1. `rgba_to_gray`, `downsample2x2`, `marks_diff_row`, `gt_mask_f32`/`abs_gt_mask_f32` (+ NaN), `find_next_nonzero_u8`, `accumulate_rgba_rows_if_opaque`
    fn check_gt(p: &[f32], abs: bool) {
        let r = if abs {
            cmp_exact(p.len(), 0, "abs_gt_mask", |o| abs_gt_mask_f32(p, 12.5, o), |o| abs_gt_mask_f32_scalar(p, 12.5, o))
        } else {
            cmp_exact(p.len(), 0, "gt_mask", |o| gt_mask_f32(p, 12.5, o), |o| gt_mask_f32_scalar(p, 12.5, o))
        };
        for st in 0..=p.len() { assert_eq!(find_next_nonzero_u8(&r, st), find_next_nonzero_u8_scalar(&r, st)); }
    }
    for &w in &[1usize, 2, 3, 7, 8, 9, 15, 16, 17, 31, 32, 33, 37, 67, 131] {
        let (rgba, r0, r1) = (rng.rgba(w, 11), rng.u8s(2 * w), rng.u8s(2 * w));
        cmp_exact(w, 0, "to_gray", |o| rgba_to_gray_row(&rgba, o), |o| rgba_to_gray_row_scalar(&rgba, o));
        cmp_exact(w, 0, "ds2x2", |o| downsample2x2_row(&r0, &r1, o), |o| downsample2x2_row_scalar(&r0, &r1, o));
        let (half, mut ref_diff) = (rng.u8s(w), Vec::new());
        for bw in [w.div_ceil(MARKS_BLOCK).max(1), w.div_ceil(MARKS_BLOCK).max(2)] {
            let (bg0, bg1) = (rng.vec(bw, 0.0, 255.0), rng.vec(bw, 0.0, 255.0));
            ref_diff = cmp_bits(w, 1, "marks_diff", |o| marks_diff_row(&half, &bg0, &bg1, 0.3125, o), |o| marks_diff_row_scalar(&half, &bg0, &bg1, 0.3125, o));
        }
        ref_diff[0] = f32::NAN; check_gt(&ref_diff, true); check_gt(&ref_diff, false);
        let (row0, row1) = (rng.rgba(w, 0), rng.rgba(w, 0));
        let mut sum_ref = cmp_exact(w, 0, "accum_opaque", |o| assert!(accumulate_rgba_rows_if_opaque(&[&row0, &row1], w, o)), |o| assert!(accumulate_rgba_rows_if_opaque_scalar(&[&row0, &row1], w, o)));
        for bad_x in [0, w / 2, w - 1] {
            let mut row_a = row1.clone(); row_a[bad_x * 4 + 3] = 200;
            assert!(!accumulate_rgba_rows_if_opaque_scalar(&[&row0, &row_a], w, &mut sum_ref));
            canary_run::<[u32; 4]>(w, 0, "accum_alpha", |o| assert!(!accumulate_rgba_rows_if_opaque(&[&row0, &row_a], w, o)));
        }
        let axis = BilerpAxis::new(w as u32, w, 0.7);
        let mut up_ref = cmp_bits(w * 3, 1, "resize_up", |o| assert!(resize_up_rgba_to_bgr_if_opaque(&row0, &row1, &axis, 0..w, 0.37, &IMAGENET_BGR_LUT, o)), |o| assert!(resize_up_rgba_to_bgr_if_opaque_scalar(&row0, &row1, &axis, 0..w, 0.37, &IMAGENET_BGR_LUT, o)));
        for &bad_x in &[axis.tap(0).0 as usize, axis.tap(w / 2).1 as usize, axis.tap(w - 1).1 as usize] {
            let mut row_a = row1.clone(); row_a[bad_x * 4 + 3] = 128;
            assert!(!resize_up_rgba_to_bgr_if_opaque_scalar(&row0, &row_a, &axis, 0..w, 0.37, &IMAGENET_BGR_LUT, &mut up_ref));
            canary_run::<f32>(w * 3, 1, "resize_up_alpha", |o| assert!(!resize_up_rgba_to_bgr_if_opaque(&row0, &row_a, &axis, 0..w, 0.37, &IMAGENET_BGR_LUT, o)));
        }
    }
    // 1b. `flood_component_8` exact row-major 8-neighbor order
    for &(fw, fh) in &[(1usize, 1), (1, 7), (7, 1), (19, 13)] {
        let orig: Vec<u8> = rng.u8s(fw * fh).into_iter().map(|v| u8::from(v % 5 < 2)).collect();
        let (mut m_got, mut m_ref, mut stack) = (orig.clone(), orig, Vec::new());
        for start in 0..fw * fh {
            if m_got[start] == 0 { assert_eq!(m_ref[start], 0); continue; }
            let (mut got, mut exp, mut rs) = (Vec::new(), Vec::new(), vec![start]);
            flood_component_8(&mut m_got, fw, fh, start, &mut stack, |x, y, i| got.push((x, y, i)));
            m_ref[start] = 0;
            while let Some(i) = rs.pop() {
                let (x, y) = (i % fw, i / fw); exp.push((x, y, i));
                for (dx, dy) in [(-1i32, -1), (0, -1), (1, -1), (-1, 0), (1, 0), (-1, 1), (0, 1), (1, 1)] {
                    let (nx, ny) = (x as i32 + dx, y as i32 + dy);
                    if (0..fw as i32).contains(&nx) && (0..fh as i32).contains(&ny) { let j = ny as usize * fw + nx as usize; if m_ref[j] != 0 { m_ref[j] = 0; rs.push(j); } }
                }
            }
            assert_eq!(got, exp, "flood {fw}x{fh}");
        }
        assert_eq!(m_got, m_ref);
    }
    // 2. Exhaustive `RECIP_LUT` proof `n=1..=32` & 3. `sample_gray_row_interior`
    for n in 1usize..=32 { let r = (1u64 << 32).div_ceil(n as u64); for a in 0..=(255 * n) { assert_eq!(((a as u64 * r) >> 32) as u8, (a / n) as u8); } }
    let (gw, gray) = (128usize, rng.u8s(128 * 96));
    for &cw in &[1usize, 7, 8, 15, 31, 67] {
        let seq = |f: fn(usize) -> f32| (0..cw).map(f).collect::<Vec<_>>();
        let (tx, ty, dx, dy) = (seq(|i| 4.5 + i as f32 * 1.4), seq(|i| 3.25 + (i % 7) as f32 * 0.3), seq(|i| (i % 5) as f32 * 0.1 - 0.2), vec![18.75; cw]);
        let rays = [&tx[..], &ty[..], &dx[..], &dy[..]];
        cmp_exact(cw, 0, "sample_gray", |o| unsafe { sample_gray_row_interior(&gray, gw, rays, 0.37, o) }, |o| sample_gray_row_interior_scalar(&gray, gw, rays, 0.37, o));
    }
    // 4. Bit-exact `crop_line_nhwc` (`k=1..=4`, slanted, alpha fallback, `bw > wi`)
    let (iw, ih, mut rgba) = (320u32, 260u32, rng.rgba(320 * 260, 0));
    rgba[(100 * iw as usize + 120) * 4 + 3] = 128;
    let img = ImageRef::new(&rgba, iw, ih, iw as usize * 4).unwrap();
    for &(thick, wi, bw) in &[(28.0f32, 71usize, 80usize), (64.0, 93, 96), (118.0, 57, 64), (180.0, 39, 64)] {
        let strip = Strip::from_quad(Quad([Point::new(12.3, 18.7), Point::new(288.4, 29.2), Point::new(285.9, 29.2 + thick), Point::new(9.8, 18.7 + thick)]));
        cmp_bits(REC_H * bw * 3, 1, "crop_line", |o| crop_line_nhwc(img, &strip, wi, bw, o), |o| crop_line_nhwc_scalar(img, &strip, wi, bw, o));
    }
    // 5. Analytical scanline `quad_mean_score` (200 random + reversed + degenerate) + convex hull parity
    let (w, h, prob) = (137usize, 113usize, rng.vec(137 * 113, 0.0, 1.0));
    let check_q = |q: Quad| assert_eq!(quad_mean_score(&prob, w, h, &q), quad_mean_score_scalar(&prob, w, h, &q));
    const ANGS: [f32; 5] = [0.0, std::f32::consts::FRAC_PI_2, 1e-4, -1e-7, std::f32::consts::FRAC_PI_4];
    for case in 0..200 {
        let (cx, cy, len, th) = (rng.f32(-5.0, w as f32 + 5.0), rng.f32(-5.0, h as f32 + 5.0), rng.f32(2.0, 90.0), rng.f32(2.0, 35.0));
        let (sa, ca) = ANGS.get(case).copied().unwrap_or_else(|| rng.f32(-std::f32::consts::PI, std::f32::consts::PI)).sin_cos();
        let pt = |a: f32, b: f32| Point::new(cx + ca * a - sa * b, cy + sa * a + ca * b);
        let mut c = [pt(-len * 0.5, -th * 0.5), pt(len * 0.5, -th * 0.5), pt(len * 0.5, th * 0.5), pt(-len * 0.5, th * 0.5)];
        if case % 2 == 1 { c.reverse(); } check_q(Quad(c));
    }
    check_q(Quad([Point::new(10.0, 10.0), Point::new(40.0, 10.0), Point::new(40.0, 10.0), Point::new(10.0, 10.0)]));
    check_q(Quad([Point::new(10.0, 10.0), Point::new(10.0, 10.0), Point::new(40.0, 15.0), Point::new(15.0, 35.0)]));
    let (mut row_ext, mut ext_pts) = (vec![(u32::MAX, 0u32); h], Vec::new());
    for trial in 0..30 {
        let (mut mask, mut pixels, y_lo, x_lo) = (vec![false; w * h], Vec::new(), (trial * 3) % (h - 20), (trial * 7) % (w - 30));
        for y in y_lo..y_lo + 19 { for x in x_lo..x_lo + 29 { if (x + y * 3 + trial) % 5 != 0 && !(x > x_lo + 6 && x < x_lo + 14 && y > y_lo + 5 && y < y_lo + 12) { mask[y * w + x] = true; pixels.push(y * w + x); } }}
        let mut edge_pts: Vec<_> = pixels.iter().copied().filter(|&i| {
            let (x, y) = (i % w, i / w); x == 0 || y == 0 || x + 1 == w || y + 1 == h || !mask[i - 1] || !mask[i + 1] || !mask[i - w] || !mask[i + w]
        }).flat_map(|i| { let (fx, fy) = ((i % w) as f32, (i / w) as f32); [(fx, fy), (fx + 1.0, fy), (fx, fy + 1.0), (fx + 1.0, fy + 1.0)] }).collect();
        region_from_pixels_fast(pixels, w, &mut row_ext, &mut ext_pts).unwrap();
        assert!(row_ext.iter().all(|&r| r == (u32::MAX, 0))); assert_eq!(convex_hull(&mut ext_pts), convex_hull(&mut edge_pts));
    }
    // 6. Early-exit `GrayImage::is_blank`, `RecBatchPlan` invariants, & Dekker `EnginePool` rapid dispatch
    let (w, h, ppm, blank) = (400u32, 520u32, 300.0 / 25.4, vec![248u8; 400 * 520]);
    let check_blank = |data: Vec<u8>, expect: Option<bool>| {
        let g = GrayImage { data, width: w, height: h }; let got = g.is_blank(ppm);
        assert_eq!(got, g.marks(ppm).is_none_or(|m| !m.could_be_text()));
        if let Some(e) = expect { assert_eq!(got, e); }
    };
    check_blank(blank.clone(), Some(true));
    let mut margin = blank.clone(); for y in 20..200 { margin[y * 400..y * 400 + 10].fill(20); } check_blank(margin, None);
    let mut text = blank; for g in 0..8 { for y in 180..210 { text[y * 400 + 90 + g * 24..y * 400 + 100 + g * 24].fill(30); } } check_blank(text, Some(false));
    let boxes: Vec<(Strip, f32)> = [30.0f32, 240.0, 95.0, 420.0, 12.0].into_iter()
        .map(|len| (Strip::from_quad(Quad([Point::new(0.0, 0.0), Point::new(len, 0.0), Point::new(len, 24.0), Point::new(0.0, 24.0)])), 0.9))
        .collect();
    let plan = RecBatchPlan::new(&boxes, 2);
    assert_eq!(plan.len(), boxes.len());
    for line in plan.lines() { assert!(line.width() > 0 && line.padded_width() >= line.width() && line.padded_width().is_multiple_of(8)); }
    let pool = EnginePool::new(4);
    for iter in 0..32usize {
        let (n, sum) = (17 + (iter % 23), std::sync::atomic::AtomicUsize::new(0));
        pool.par_for(n, |_tid, i| { sum.fetch_add(i + 1, std::sync::atomic::Ordering::Relaxed); });
        assert_eq!(sum.load(std::sync::atomic::Ordering::Relaxed), n * (n + 1) / 2);
    }
    let mut per_thread = vec![0usize; pool.num_threads()];
    pool.par_for_with(&mut per_thread, 29, |slot, i| { *slot += i + 1; });
    assert_eq!(per_thread.into_iter().sum::<usize>(), 29 * 30 / 2);

    // Partial wakeup (`tasks = 2` on 4-thread pool), `IN_POOL` nested re-entrancy, and worker panic reuse.
    let part = std::sync::atomic::AtomicUsize::new(0);
    pool.par_for(2, |tid, i| { assert!(tid < 2); part.fetch_add(i + 1, std::sync::atomic::Ordering::Relaxed); });
    assert_eq!(part.load(std::sync::atomic::Ordering::Relaxed), 3);
    let nested = std::sync::atomic::AtomicUsize::new(0);
    pool.par_for(8, |_tid, i| {
        pool.par_for(4, |ntid, j| { assert_eq!(ntid, 0); nested.fetch_add(i * 4 + j + 1, std::sync::atomic::Ordering::Relaxed); });
        #[cfg(not(target_arch = "wasm32"))]
        pool.try_par_for(3, |ntid, _| { assert_eq!(ntid, 0); nested.fetch_add(1, std::sync::atomic::Ordering::Relaxed); });
    });
    #[cfg(not(target_arch = "wasm32"))]
    assert_eq!(nested.load(std::sync::atomic::Ordering::Relaxed), 32 * 33 / 2 + 24);
    #[cfg(target_arch = "wasm32")]
    assert_eq!(nested.load(std::sync::atomic::Ordering::Relaxed), 32 * 33 / 2);
    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        pool.par_for(16, |_tid, i| { if i == 5 { panic!("pool_worker_boom"); } });
    }));
    assert!(panicked.is_err());
    let after = std::sync::atomic::AtomicUsize::new(0);
    pool.par_for(19, |_tid, i| { after.fetch_add(i + 1, std::sync::atomic::Ordering::Relaxed); });
    assert_eq!(after.load(std::sync::atomic::Ordering::Relaxed), 19 * 20 / 2);
}

#[test]
fn checkasm_gap_deterministic_across_runs() {
    let (mut rng, (pool, mut scratch)) = (Rng::new(707), pool_scratch(4));
    // Depthwise conv with enough rows to split across all four workers.
    let (h, w, c) = (24usize, 16usize, 48usize);
    let (hw, geom) = (Hw::new(h, w), Conv2d::new(ConvAxis::new(3, 1, 1), ConvAxis::new(3, 1, 1)));
    let (inp, dw) = (rng.sym(h * w * c, 1.0), rng.dw(c, 3, 3, true));
    let out_hw = geom.out_hw(hw);
    let mut out = vec![0.0f32; out_hw.area() * c];
    let mut gap_ref = vec![0.0f32; c];
    dw_conv_nhwc(Some(&pool), &inp, hw, &dw, &geom, &mut out, Activation::Relu, Some(&mut gap_ref), &mut scratch);
    for _ in 0..9 {
        let mut gap = vec![0.0f32; c];
        dw_conv_nhwc(Some(&pool), &inp, hw, &dw, &geom, &mut out, Activation::Relu, Some(&mut gap), &mut scratch);
        for (a, b) in gap.iter().zip(&gap_ref) { assert_eq!(a.to_bits(), b.to_bits(), "dw_conv_nhwc GAP not deterministic"); }
    }
    // Fused FFN with four 96-row tasks on the same pool.
    let (m, cin, cexp) = (300usize, 48usize, 96usize);
    let (inp, se, pw1, pw2, b1, b2) = (rng.sym(m * cin, 1.0), rng.vec(cin, 0.2, 1.0), rng.packed_kn(cin, cexp, PanelWidth::N16), rng.packed_kn(cexp, cin, PanelWidth::N16), rng.sym(cexp, 0.2), rng.sym(cin, 0.2));
    let spec = FfnSpec { pw1: &pw1, b1: &b1, act1: Activation::Gelu, pw2: &pw2, b2: &b2, has_res: true };
    let mut out = vec![0.0f32; m * cin];
    let mut gap_ref = vec![0.0f32; cin];
    ffn_fused(Some(&pool), &inp, m, cin, Some(&se), spec, &mut out, Some(&mut gap_ref), &mut scratch);
    for _ in 0..9 {
        let mut gap = vec![0.0f32; cin];
        ffn_fused(Some(&pool), &inp, m, cin, Some(&se), spec, &mut out, Some(&mut gap), &mut scratch);
        for (a, b) in gap.iter().zip(&gap_ref) { assert_eq!(a.to_bits(), b.to_bits(), "ffn_fused GAP not deterministic"); }
    }
}
