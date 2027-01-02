//! High-accuracy portable scalar + AVX2/FMA vectorized activation and exponential math.
//! Every SIMD routine has a portable scalar oracle verified against `f64` in `checkasm.rs`.

/// Single-cache-line (64 B) constant table for direct-in-`x` `[5/5]` rational minimax GELU (`< 9.4e-7` max error).
#[repr(C, align(64))]
pub(super) struct GeluConsts {
    pub half: f32, pub abs_mask: u32, pub sat_x: f32, pub two: f32, // +0, +4, +8, +12
    pub p: [f32; 6], pub q: [f32; 6],                               // +16..+36, +40..+60
}

const _: () = {
    assert!(size_of::<GeluConsts>() == 64 && std::mem::offset_of!(GeluConsts, half) == 0 && std::mem::offset_of!(GeluConsts, abs_mask) == 4);
    assert!(std::mem::offset_of!(GeluConsts, sat_x) == 8 && std::mem::offset_of!(GeluConsts, two) == 12 && std::mem::offset_of!(GeluConsts, p) == 16 && std::mem::offset_of!(GeluConsts, q) == 40);
};

pub(super) static GELU_CONSTS: GeluConsts = GeluConsts {
    half: 0.5, abs_mask: 0x7fff_ffff, sat_x: 6.010_407_4, two: 2.0, // sat_x = 4.25 * sqrt(2)
    p: [4.372_437_3e-8, 1.272_003_9e-5, 0.000_352_619_4, 0.009_444_083, 0.069_262_45, 0.797_884_6],
    q: [1.172_187_9e-6, 7.581_9e-5, 0.001_926_978_2, 0.029_083_88, 0.253_473_22, 1.0],
};

#[inline]
pub(super) fn gelu_scalar(x: f32) -> f32 {
    let (h, ax) = (0.5 * x, x.abs());
    let erf = if ax >= GELU_CONSTS.sat_x { 1.0 } else {
        let t = ax * ax;
        let num = GELU_CONSTS.p.into_iter().reduce(|a, c| a * t + c).unwrap();
        let den = GELU_CONSTS.q.into_iter().reduce(|a, c| a * t + c).unwrap();
        (ax * num / den).min(1.0)
    };
    h.abs() * erf + h
}

#[inline] pub(super) fn sigmoid_scalar(x: f32) -> f32 { 1.0 / (1.0 + (-x).exp()) }
#[inline] pub(super) fn silu_scalar(x: f32) -> f32 { x * sigmoid_scalar(x) }
#[inline] pub(super) fn hardsigmoid_scalar(x: f32, alpha: f32, beta: f32) -> f32 { (x * alpha + beta).clamp(0.0, 1.0) }
#[inline] pub(super) fn hardswish_scalar(x: f32, alpha: f32, beta: f32) -> f32 { x * hardsigmoid_scalar(x, alpha, beta) }

/// In-place softmax over a contiguous slice (AVX2+FMA / NEON fast path + scalar fallback).
#[inline(never)]
pub(super) fn softmax_inplace(x: &mut [f32]) {
    if x.is_empty() { return; }
    #[cfg(target_arch = "x86_64")]
    if super::gemm::has_avx2_fma() { unsafe { avx2::softmax_inplace_avx2(x) }; return; }
    #[cfg(target_arch = "aarch64")]
    { unsafe { neon::softmax_inplace_neon(x) } }
    #[cfg(not(target_arch = "aarch64"))]
    softmax_inplace_scalar(x);
}

#[cfg(any(test, not(target_arch = "aarch64")))]
#[inline(never)]
pub(super) fn softmax_inplace_scalar(x: &mut [f32]) {
    let (m, mut sum) = (x.iter().copied().fold(f32::NEG_INFINITY, f32::max), 0.0f32);
    for v in x.iter_mut() { *v = (*v - m).exp(); sum += *v; }
    let inv = 1.0 / sum;
    for v in x.iter_mut() { *v *= inv; }
}

// ymm0..3 hold |x|, ymm14/15 sat_x and abs_mask; $a3 stores clamped |x|, $buf holds x; results land in ymm4..7.
#[cfg(target_arch = "x86_64")]
macro_rules! asm_gelu_4x8 {
    (@2 $op:literal, [$a0:expr,$a1:expr,$a2:expr,$a3:expr], [$b0:expr,$b1:expr,$b2:expr,$b3:expr]) => {
        concat!($op," ",$a0,", ",$b0,"\n",$op," ",$a1,", ",$b1,"\n",$op," ",$a2,", ",$b2,"\n",$op," ",$a3,", ",$b3,"\n")
    };
    (@3 $op:literal, [$a0:expr,$a1:expr,$a2:expr,$a3:expr], [$b0:expr,$b1:expr,$b2:expr,$b3:expr], [$c0:expr,$c1:expr,$c2:expr,$c3:expr]) => {
        concat!($op," ",$a0,", ",$b0,", ",$c0,"\n",$op," ",$a1,", ",$b1,", ",$c1,"\n",$op," ",$a2,", ",$b2,", ",$c2,"\n",$op," ",$a3,", ",$b3,", ",$c3,"\n")
    };
    (@3s $op:literal, $a:tt, $b:tt, $c:literal) => { asm_gelu_4x8!(@3 $op, $a, $b, [$c,$c,$c,$c]) };
    (@horner $c:literal, $p:literal, $q:literal) => {
        concat!(
            "vbroadcastss ymm12, dword ptr [",$c," + ",$p,"]\nvbroadcastss ymm13, dword ptr [",$c," + ",$q,"]\n",
            asm_gelu_4x8!(@3s "vfmadd213ps", ["ymm4","ymm5","ymm6","ymm7"], ["ymm0","ymm1","ymm2","ymm3"], "ymm12"),
            asm_gelu_4x8!(@3s "vfmadd213ps", ["ymm8","ymm9","ymm10","ymm11"], ["ymm0","ymm1","ymm2","ymm3"], "ymm13"),
        )
    };
    ($c:literal, $buf:literal, $a3:literal) => {
        concat!(
            asm_gelu_4x8!(@3s "vminps", ["ymm0","ymm1","ymm2","ymm3"], ["ymm0","ymm1","ymm2","ymm3"], "ymm14"),
            asm_gelu_4x8!(@2  "vmovaps", [concat!("[",$a3," + 0]"), concat!("[",$a3," + 32]"), concat!("[",$a3," + 64]"), concat!("[",$a3," + 96]")], ["ymm0","ymm1","ymm2","ymm3"]),
            asm_gelu_4x8!(@3  "vmulps", ["ymm0","ymm1","ymm2","ymm3"], ["ymm0","ymm1","ymm2","ymm3"], ["ymm0","ymm1","ymm2","ymm3"]),
            "vbroadcastss ymm4, dword ptr [",$c," + 16]\nvbroadcastss ymm8, dword ptr [",$c," + 40]\n\
             vmovaps ymm5, ymm4\nvmovaps ymm6, ymm4\nvmovaps ymm7, ymm4\n\
             vmovaps ymm9, ymm8\nvmovaps ymm10, ymm8\nvmovaps ymm11, ymm8\n",
            asm_gelu_4x8!(@horner $c, "20", "44"), asm_gelu_4x8!(@horner $c, "24", "48"),
            asm_gelu_4x8!(@horner $c, "28", "52"), asm_gelu_4x8!(@horner $c, "32", "56"),
            asm_gelu_4x8!(@horner $c, "36", "60"),
            // ymm13 now holds q0 = 1.0, reused below for clamping erf to <= 1.0.
            "vbroadcastss ymm12, dword ptr [",$c," + 12]\n",
            asm_gelu_4x8!(@2  "vrcpps", ["ymm0","ymm1","ymm2","ymm3"], ["ymm8","ymm9","ymm10","ymm11"]),
            asm_gelu_4x8!(@3s "vfnmadd213ps", ["ymm8","ymm9","ymm10","ymm11"], ["ymm0","ymm1","ymm2","ymm3"], "ymm12"),
            asm_gelu_4x8!(@3  "vmulps", ["ymm0","ymm1","ymm2","ymm3"], ["ymm0","ymm1","ymm2","ymm3"], ["ymm8","ymm9","ymm10","ymm11"]),
            asm_gelu_4x8!(@3  "vmulps", ["ymm4","ymm5","ymm6","ymm7"], ["ymm4","ymm5","ymm6","ymm7"], ["ymm0","ymm1","ymm2","ymm3"]),
            asm_gelu_4x8!(@3  "vmulps", ["ymm4","ymm5","ymm6","ymm7"], ["ymm4","ymm5","ymm6","ymm7"], [concat!("ymmword ptr [",$a3," + 0]"), concat!("ymmword ptr [",$a3," + 32]"), concat!("ymmword ptr [",$a3," + 64]"), concat!("ymmword ptr [",$a3," + 96]")]),
            asm_gelu_4x8!(@3s "vminps", ["ymm4","ymm5","ymm6","ymm7"], ["ymm4","ymm5","ymm6","ymm7"], "ymm13"),
            "vbroadcastss ymm12, dword ptr [",$c," + 0]\n",
            asm_gelu_4x8!(@3  "vmulps", ["ymm8","ymm9","ymm10","ymm11"], ["ymm12","ymm12","ymm12","ymm12"], [concat!("ymmword ptr [",$buf," + 0]"), concat!("ymmword ptr [",$buf," + 32]"), concat!("ymmword ptr [",$buf," + 64]"), concat!("ymmword ptr [",$buf," + 96]")]),
            asm_gelu_4x8!(@3s "vandps", ["ymm0","ymm1","ymm2","ymm3"], ["ymm8","ymm9","ymm10","ymm11"], "ymm15"),
            asm_gelu_4x8!(@3  "vfmadd213ps", ["ymm4","ymm5","ymm6","ymm7"], ["ymm0","ymm1","ymm2","ymm3"], ["ymm8","ymm9","ymm10","ymm11"]),
        )
    };
}
#[cfg(target_arch = "x86_64")] pub(super) use asm_gelu_4x8;

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::GELU_CONSTS;
    use std::arch::x86_64::*;

    // Cody-Waite exp constants + degree-5 minimax polynomial on [-ln(2)/2, ln(2)/2].
    const LN2_HI: f32 = 0.693_145_75;
    const LN2_LO: f32 = 1.428_606_8e-6;
    const EXP_C: [f32; 6] = [0.00837147, 0.04189822, 0.16666491, 0.49999145, 1.0, 1.0];

    #[inline] #[target_feature(enable = "avx2,fma")]
    pub(crate) unsafe fn avx2_gelu_ps(x: __m256) -> __m256 {
        let sign = _mm256_set1_ps(-0.0);
        let ax = _mm256_min_ps(_mm256_andnot_ps(sign, x), _mm256_set1_ps(GELU_CONSTS.sat_x));
        let (t, mut num, mut den) = (_mm256_mul_ps(ax, ax), _mm256_set1_ps(GELU_CONSTS.p[0]), _mm256_set1_ps(GELU_CONSTS.q[0]));
        for i in 1..6 { num = _mm256_fmadd_ps(num, t, _mm256_set1_ps(GELU_CONSTS.p[i])); den = _mm256_fmadd_ps(den, t, _mm256_set1_ps(GELU_CONSTS.q[i])); }
        let r = _mm256_rcp_ps(den);
        let inv_den = _mm256_mul_ps(r, _mm256_fnmadd_ps(den, r, _mm256_set1_ps(2.0)));
        let erf_abs = _mm256_min_ps(_mm256_mul_ps(_mm256_mul_ps(ax, num), inv_den), _mm256_set1_ps(1.0));
        let half_x = _mm256_mul_ps(x, _mm256_set1_ps(0.5));
        _mm256_fmadd_ps(_mm256_andnot_ps(sign, half_x), erf_abs, half_x)
    }

    #[inline] #[target_feature(enable = "avx2,fma")]
    pub(crate) unsafe fn avx2_exp_ps(x: __m256) -> __m256 { unsafe { exp_avx2::<false>(x) } }

    #[inline] #[target_feature(enable = "avx2,fma")]
    pub(crate) unsafe fn exp_avx2<const NONPOSITIVE: bool>(x: __m256) -> __m256 {
        let lo = _mm256_set1_ps(-87.33654);
        let (zero_mask, mut xc) = (_mm256_cmp_ps(x, lo, _CMP_GE_OQ), _mm256_max_ps(x, lo));
        if !NONPOSITIVE { xc = _mm256_min_ps(xc, _mm256_set1_ps(88.72284)); }
        let kf = _mm256_round_ps(_mm256_mul_ps(xc, _mm256_set1_ps(std::f32::consts::LOG2_E)), _MM_FROUND_TO_NEAREST_INT | _MM_FROUND_NO_EXC);
        let r = _mm256_fnmadd_ps(kf, _mm256_set1_ps(LN2_LO), _mm256_fnmadd_ps(kf, _mm256_set1_ps(LN2_HI), xc));
        let mut p = EXP_C[1..].iter().fold(_mm256_set1_ps(EXP_C[0]), |p, &c| _mm256_fmadd_ps(p, r, _mm256_set1_ps(c)));
        let mut ki = _mm256_cvtps_epi32(kf);
        if !NONPOSITIVE {
            // At k = 128, 2^k overflows alone even when p < 1; scale by 2^127 and double p exactly.
            let top = _mm256_cmp_ps(kf, _mm256_set1_ps(128.0), _CMP_EQ_OQ);
            ki = _mm256_add_epi32(ki, _mm256_castps_si256(top));
            p = _mm256_add_ps(p, _mm256_and_ps(p, top));
        }
        let pow2k = _mm256_castsi256_ps(_mm256_slli_epi32(_mm256_add_epi32(ki, _mm256_set1_epi32(127)), 23));
        // Preserve NaN lanes as quiet NaN (all-ones) instead of masking them to +0.0.
        let is_nan = _mm256_cmp_ps(x, x, _CMP_UNORD_Q);
        _mm256_or_ps(_mm256_and_ps(_mm256_mul_ps(p, pow2k), zero_mask), is_nan)
    }

    #[inline] #[target_feature(enable = "avx2,fma")]
    pub(crate) unsafe fn avx2_sigmoid_ps(x: __m256) -> __m256 {
        let one = _mm256_set1_ps(1.0);
        _mm256_div_ps(one, _mm256_add_ps(one, unsafe { avx2_exp_ps(_mm256_xor_ps(x, _mm256_set1_ps(-0.0))) }))
    }
    #[inline] #[target_feature(enable = "avx2,fma")]
    pub(crate) unsafe fn avx2_silu_ps(x: __m256) -> __m256 { _mm256_mul_ps(x, unsafe { avx2_sigmoid_ps(x) }) }
    #[inline] #[target_feature(enable = "avx2,fma")]
    pub(crate) unsafe fn avx2_hardswish_ps(x: __m256, alpha: f32, beta: f32) -> __m256 {
        _mm256_mul_ps(x, _mm256_min_ps(_mm256_max_ps(_mm256_fmadd_ps(x, _mm256_set1_ps(alpha), _mm256_set1_ps(beta)), _mm256_setzero_ps()), _mm256_set1_ps(1.0)))
    }

    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    pub(crate) unsafe fn softmax_inplace_avx2(x: &mut [f32]) {
        let (chunks, rem) = x.as_chunks_mut::<8>();
        // Keep `a` (initialized to -Inf, never NaN) as the second operand so `vmaxps` cannot
        // overwrite a valid finite maximum with a NaN lane and pass `x - m > 0` to `exp_avx2::<true>`.
        let vmax = chunks.iter().fold(_mm256_set1_ps(f32::NEG_INFINITY), |a, c| _mm256_max_ps(unsafe { _mm256_loadu_ps(c.as_ptr()) }, a));
        let m = rem.iter().copied().fold(unsafe { hmax256_ps(vmax) }, f32::max);
        let (vm, mut vsum) = (_mm256_set1_ps(m), _mm256_setzero_ps());
        for c in chunks.iter_mut() {
            let e = unsafe { exp_avx2::<true>(_mm256_sub_ps(_mm256_loadu_ps(c.as_ptr()), vm)) };
            unsafe { _mm256_storeu_ps(c.as_mut_ptr(), e) };
            vsum = _mm256_add_ps(vsum, e);
        }
        let mut sum = unsafe { hsum256_ps(vsum) };
        for v in rem.iter_mut() { *v = (*v - m).exp(); sum += *v; }
        let (inv, vinv) = (1.0 / sum, _mm256_set1_ps(1.0 / sum));
        for c in chunks.iter_mut() { unsafe { _mm256_storeu_ps(c.as_mut_ptr(), _mm256_mul_ps(_mm256_loadu_ps(c.as_ptr()), vinv)) }; }
        for v in rem.iter_mut() { *v *= inv; }
    }

    macro_rules! define_hreduce256 {
        ($name:ident, $op_ps:ident, $op_ss:ident) => {
            #[inline] #[target_feature(enable = "avx2")]
            pub(crate) unsafe fn $name(v: __m256) -> f32 {
                let r4 = $op_ps(_mm256_castps256_ps128(v), _mm256_extractf128_ps(v, 1));
                let r2 = $op_ps(r4, _mm_movehdup_ps(r4));
                _mm_cvtss_f32($op_ss(r2, _mm_movehl_ps(r2, r2)))
            }
        };
    }
    define_hreduce256!(hsum256_ps, _mm_add_ps, _mm_add_ss);
    define_hreduce256!(hmax256_ps, _mm_max_ps, _mm_max_ss);
}

#[cfg(target_arch = "x86_64")] pub(super) use avx2::*;

#[cfg(target_arch = "aarch64")]
mod neon {
    use super::GELU_CONSTS;
    use crate::native::gemm::Activation;
    use std::arch::aarch64::*;

    // Cody-Waite exp constants + degree-5 minimax polynomial on [-ln(2)/2, ln(2)/2].
    const LN2_HI: f32 = 0.693_145_75;
    const LN2_LO: f32 = 1.428_606_8e-6;
    const EXP_C: [f32; 6] = [0.00837147, 0.04189822, 0.16666491, 0.49999145, 1.0, 1.0];

    #[inline]
    pub(crate) unsafe fn neon_gelu_f32(x: float32x4_t) -> float32x4_t {
        let ax = unsafe { vminq_f32(vabsq_f32(x), vdupq_n_f32(GELU_CONSTS.sat_x)) };
        let t = unsafe { vmulq_f32(ax, ax) };
        let (mut num, mut den) = unsafe { (vdupq_n_f32(GELU_CONSTS.p[0]), vdupq_n_f32(GELU_CONSTS.q[0])) };
        for i in 1..6 {
            unsafe {
                num = vfmaq_f32(vdupq_n_f32(GELU_CONSTS.p[i]), num, t);
                den = vfmaq_f32(vdupq_n_f32(GELU_CONSTS.q[i]), den, t);
            }
        }
        let half_x = unsafe { vmulq_f32(x, vdupq_n_f32(GELU_CONSTS.half)) };
        let erf_abs = unsafe { vminq_f32(vdivq_f32(vmulq_f32(ax, num), den), vdupq_n_f32(1.0)) };
        unsafe { vfmaq_f32(half_x, vabsq_f32(half_x), erf_abs) }
    }

    #[inline]
    pub(crate) unsafe fn neon_exp_f32(x: float32x4_t) -> float32x4_t { unsafe { exp_neon::<false>(x) } }

    #[inline]
    pub(crate) unsafe fn exp_neon<const NONPOSITIVE: bool>(x: float32x4_t) -> float32x4_t {
        let lo = unsafe { vdupq_n_f32(-87.33654) };
        // Ordered `>=` compares false for NaN, matching `_CMP_GE_OQ`.
        let zero_mask = unsafe { vcgeq_f32(x, lo) };
        // `vmaxnmq_f32` maps NaN to `lo` so the integer conversion below never sees NaN.
        let mut xc = unsafe { vmaxnmq_f32(x, lo) };
        if !NONPOSITIVE { xc = unsafe { vminnmq_f32(xc, vdupq_n_f32(88.72284)) }; }
        let kf = unsafe { vrndnq_f32(vmulq_f32(xc, vdupq_n_f32(std::f32::consts::LOG2_E))) };
        let r = unsafe { vfmsq_f32(vfmsq_f32(xc, kf, vdupq_n_f32(LN2_HI)), kf, vdupq_n_f32(LN2_LO)) };
        let mut p = unsafe { vdupq_n_f32(EXP_C[0]) };
        for &c in &EXP_C[1..] { p = unsafe { vfmaq_f32(vdupq_n_f32(c), p, r) }; }
        let mut ki = unsafe { vcvtq_s32_f32(kf) };
        if !NONPOSITIVE {
            // At k = 128, 2^k overflows alone even when p < 1; scale by 2^127 and double p exactly.
            let top = unsafe { vceqq_f32(kf, vdupq_n_f32(128.0)) };
            ki = unsafe { vaddq_s32(ki, vreinterpretq_s32_u32(top)) };
            p = unsafe { vaddq_f32(p, vreinterpretq_f32_u32(vandq_u32(vreinterpretq_u32_f32(p), top))) };
        }
        let pow2k = unsafe { vreinterpretq_f32_s32(vshlq_n_s32::<23>(vaddq_s32(ki, vdupq_n_s32(127)))) };
        // Preserve NaN lanes as quiet NaN (all-ones) instead of masking them to +0.0.
        let is_nan = unsafe { vmvnq_u32(vceqq_f32(x, x)) };
        unsafe { vreinterpretq_f32_u32(vorrq_u32(vandq_u32(vreinterpretq_u32_f32(vmulq_f32(p, pow2k)), zero_mask), is_nan)) }
    }

    #[inline]
    pub(crate) unsafe fn neon_sigmoid_f32(x: float32x4_t) -> float32x4_t {
        let one = unsafe { vdupq_n_f32(1.0) };
        unsafe { vdivq_f32(one, vaddq_f32(one, neon_exp_f32(vnegq_f32(x)))) }
    }

    #[inline]
    pub(crate) unsafe fn neon_silu_f32(x: float32x4_t) -> float32x4_t {
        unsafe { vmulq_f32(x, neon_sigmoid_f32(x)) }
    }

    #[inline]
    pub(crate) unsafe fn neon_hardswish_f32(x: float32x4_t, alpha: f32, beta: f32) -> float32x4_t {
        let y = unsafe {
            let y = vfmaq_f32(vdupq_n_f32(beta), x, vdupq_n_f32(alpha));
            vminnmq_f32(vmaxnmq_f32(y, vdupq_n_f32(0.0)), vdupq_n_f32(1.0))
        };
        unsafe { vmulq_f32(x, y) }
    }

    #[inline]
    pub(crate) unsafe fn apply_act_neon(x: float32x4_t, act: Activation) -> float32x4_t {
        match act {
            Activation::None => x,
            // `vmaxnmq_f32` returns 0.0 for NaN, matching scalar `x.max(0.0)` and the AVX2 path.
            Activation::Relu => unsafe { vmaxnmq_f32(x, vdupq_n_f32(0.0)) },
            Activation::Gelu => unsafe { neon_gelu_f32(x) },
            Activation::Silu => unsafe { neon_silu_f32(x) },
            Activation::Sigmoid => unsafe { neon_sigmoid_f32(x) },
            Activation::HardSwish { alpha, beta } => unsafe { neon_hardswish_f32(x, alpha, beta) },
        }
    }

    #[inline(never)]
    pub(crate) unsafe fn softmax_inplace_neon(x: &mut [f32]) {
        let (chunks, rem) = x.as_chunks_mut::<4>();
        // Keep `vmax` as the first operand of `vmaxnmq_f32`: if a lane is NaN, `vmaxnm` returns
        // the non-NaN operand `vmax`, matching `f32::max` and the AVX2 path.
        let mut vmax = unsafe { vdupq_n_f32(f32::NEG_INFINITY) };
        for c in chunks.iter() { vmax = unsafe { vmaxnmq_f32(vmax, vld1q_f32(c.as_ptr())) }; }
        let m = rem.iter().copied().fold(unsafe { vmaxnmvq_f32(vmax) }, f32::max);
        let (vm, mut vsum) = (unsafe { vdupq_n_f32(m) }, unsafe { vdupq_n_f32(0.0) });
        for c in chunks.iter_mut() {
            let e = unsafe { exp_neon::<true>(vsubq_f32(vld1q_f32(c.as_ptr()), vm)) };
            unsafe { vst1q_f32(c.as_mut_ptr(), e) };
            vsum = unsafe { vaddq_f32(vsum, e) };
        }
        let mut sum = unsafe { vaddvq_f32(vsum) };
        for v in rem.iter_mut() { *v = (*v - m).exp(); sum += *v; }
        let (inv, vinv) = (1.0 / sum, unsafe { vdupq_n_f32(1.0 / sum) });
        for c in chunks.iter_mut() { unsafe { vst1q_f32(c.as_mut_ptr(), vmulq_f32(vld1q_f32(c.as_ptr()), vinv)) }; }
        for v in rem.iter_mut() { *v *= inv; }
    }
}

#[cfg(target_arch = "aarch64")] pub(super) use neon::*;
