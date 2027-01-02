//! Hand-tuned AVX2+FMA inline `asm!` GEMM microkernels (`6x16`, `4x24`) with unified fused
//! epilogues (Bias, Residual, ReLU, GELU, CTC), `aarch64` NEON (`4x16` & `4x12`) and `wasm32`
//! SIMD128 (`4x8`) parity kernels, weight prepacker, page-wide zero-logit `MC=96` CTC, and
//! portable scalar oracle.

use super::math::{gelu_scalar, hardswish_scalar, sigmoid_scalar, silu_scalar};
use super::pool::{par_or_single, AlignedBuf, EnginePool, ThreadScratch};

/// Blocking parameters tuned for Zen 3 (32 KB L1d, 512 KB L2, 32 MB L3); divisible by MR=6 and MR=4.
pub(super) const MC: usize = 96;
const MC_CTC_MAX: usize = 96;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum PanelWidth { #[default] N16, N24 }

impl PanelWidth {
    #[inline] pub fn nr(self) -> usize { match self { Self::N16 => 16, Self::N24 => 24 } }
    #[cfg(target_arch = "x86_64")]
    #[inline] pub(self) fn mr_avx2(self) -> usize { match self { Self::N16 => 6, Self::N24 => 4 } }
    // `KC_N16 = 384` (24 KB) and `KC_N24 = 256` (24 KB) keep one B-panel + 48-row AccStrip (<= 4.5 KB) in Zen 3 L1d.
    #[cfg(target_arch = "x86_64")]
    #[inline] pub(self) fn kc_avx2(self) -> usize { match self { Self::N16 => 384, Self::N24 => 256 } }
    /// `N24` (`4x24`: 1.71 FMAs/load) for 24-divisible non-16-divisible widths (`24, 120, 360`); `N16` otherwise.
    #[inline] pub fn auto(n: usize) -> Self { if n.is_multiple_of(24) && !n.is_multiple_of(16) { Self::N24 } else { Self::N16 } }
    /// Hybrid `(K, N)` selector for non-GELU layers (`N24` when B-panel fits L1d `k <= 256`).
    #[inline] pub fn auto_kn(k: usize, n: usize) -> Self {
        if k > 256 && n >= 16 && n.is_multiple_of(16) { Self::N16 } else if n >= 24 && n.is_multiple_of(24) { Self::N24 } else { Self::N16 }
    }
}

/// Prepacked weight matrix stored in 64-byte-aligned `[ceil(N/NR), K, NR]` panels.
pub(super) struct PackedB { pub data: AlignedBuf, pub k: usize, pub n: usize, pub panel: PanelWidth }

/// Reusable backing slot for dynamically column-scaled `PackedB` weights (cannot be read without scaling first).
pub(super) struct PackedBScratch(PackedB);
impl Default for PackedBScratch {
    fn default() -> Self { Self(PackedB { data: AlignedBuf::new(), k: 0, n: 0, panel: PanelWidth::N16 }) }
}

impl PackedB {
    /// Pack ONNX `Conv` weights `[O, I, KH, KW]` into `[N/NR, KH*KW*I, NR]` (`ky, kx, c` order).
    #[inline(never)]
    pub fn from_conv_oihw(w: &[f32], oc: usize, ic: usize, kh: usize, kw: usize, panel: PanelWidth) -> Self {
        let (nr, k) = (panel.nr(), kh * kw * ic);
        let mut data = AlignedBuf::zeroed(oc.div_ceil(nr) * k * nr);
        let dst = data.as_mut_slice();
        for o in 0..oc {
            let base = (o / nr) * k * nr + (o % nr);
            for ky in 0..kh {
                for kx in 0..kw {
                    let k_xy = (ky * kw + kx) * ic;
                    for c in 0..ic { dst[base + (k_xy + c) * nr] = w[((o * ic + c) * kh + ky) * kw + kx]; }
                }
            }
        }
        PackedB { data, k, n: oc, panel }
    }

    /// Pack ONNX `MatMul` weights `[K, N]` (row-major) into `[N/NR, K, NR]`.
    #[inline(never)]
    pub fn from_matmul_kn(w: &[f32], k: usize, n: usize, panel: PanelWidth) -> Self {
        let (nr, n_panels) = (panel.nr(), n.div_ceil(panel.nr()));
        let mut data = AlignedBuf::zeroed(n_panels * k * nr);
        let dst = data.as_mut_slice();
        for kk in 0..k {
            let row = &w[kk * n..(kk + 1) * n];
            for pb in 0..n_panels {
                let (n0, d_off) = (pb * nr, (pb * k + kk) * nr);
                let n_len = (n - n0).min(nr);
                dst[d_off..d_off + n_len].copy_from_slice(&row[n0..n0 + n_len]);
            }
        }
        PackedB { data, k, n, panel }
    }

    #[inline] pub fn panel_ptr(&self, pb: usize, k_offset: usize) -> *const f32 {
        unsafe { self.data.as_ptr().add((pb * self.k + k_offset) * self.panel.nr()) }
    }

    /// Multiply every output column `n` by `scale[n]` into reusable `dst`, returning the valid borrow.
    #[inline(never)]
    pub fn scale_cols_into<'s>(&self, scale: &[f32], dst: &'s mut PackedBScratch) -> &'s PackedB {
        assert!(scale.len() >= self.n);
        let (nr, out_b) = (self.panel.nr(), &mut dst.0);
        let out = out_b.data.acquire(self.n.div_ceil(nr) * self.k * nr);
        (out_b.k, out_b.n, out_b.panel) = (self.k, self.n, self.panel);
        let src = self.data.as_slice();
        for (pb, panel) in scale[..self.n].chunks(nr).enumerate() {
            let mut padded = [0.0f32; 24];
            padded[..panel.len()].copy_from_slice(panel);
            let base = pb * self.k * nr;
            for kk in 0..self.k {
                let off = base + kk * nr;
                for l in 0..nr { out[off + l] = src[off + l] * padded[l]; }
            }
        }
        out_b
    }
}

/// One contiguous K-slice of input `A` aligned with `B[k_off..k_off + k_len]`.
#[derive(Clone, Copy)]
pub(super) struct KSlice { pub a: *const f32, pub k_off: usize, pub k_len: usize }

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) enum Activation { None, Relu, Gelu, Silu, Sigmoid, HardSwish { alpha: f32, beta: f32 } }

#[inline]
pub(super) fn apply_act_scalar(x: f32, act: Activation) -> f32 {
    match act {
        Activation::None => x,
        Activation::Relu => x.max(0.0),
        Activation::Gelu => gelu_scalar(x),
        Activation::Silu => silu_scalar(x),
        Activation::Sigmoid => sigmoid_scalar(x),
        Activation::HardSwish { alpha, beta } => hardswish_scalar(x, alpha, beta),
    }
}

/// Fused output epilogue: `v = act(acc + bias + residual)`, optional `gap_acc += v`.
#[derive(Clone, Copy)]
pub(super) struct Epilogue<'a> {
    pub bias: Option<&'a [f32]>, pub residual: Option<(*const f32, usize)>,
    pub act: Activation, pub gap_acc: Option<*mut f32>,
}
unsafe impl Sync for Epilogue<'_> {}
unsafe impl Send for Epilogue<'_> {}

impl<'a> Epilogue<'a> {
    pub const fn bias_act(bias: Option<&'a [f32]>, act: Activation) -> Self { Self { bias, residual: None, act, gap_acc: None } }
    #[inline] pub fn offset_rows(&self, row_offset: usize) -> Self {
        Self { residual: self.residual.map(|(p, ldr)| (unsafe { p.add(row_offset * ldr) }, ldr)), ..*self }
    }
}

/// 32-byte aligned stack tile for microkernel accumulation (`[0..96]`) and `6x16` GELU scratch (`[96..128]`).
#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", all(target_arch = "wasm32", target_feature = "simd128")))]
#[repr(C, align(32))]
struct AccTile([f32; 128]);

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", all(target_arch = "wasm32", target_feature = "simd128")))]
struct CtcState {
    /// Maximum logit over all classes (calibration denominator), and its threshold.
    max: [f32; MC_CTC_MAX],
    thresh: [f32; MC_CTC_MAX],
    /// Decoded class (allowed-only when a mask is active) and its logit maximum.
    argmax: [u32; MC_CTC_MAX],
    sum_exp: [f32; MC_CTC_MAX],
    /// When a script mask is active: max logit over allowed classes and the panel-entry
    /// threshold `min(thresh, allowed_max)` so allowed classes are never skipped.
    allowed_max: [f32; MC_CTC_MAX],
    allowed_thresh: [f32; MC_CTC_MAX],
}

#[cfg(any(target_arch = "x86_64", target_arch = "aarch64", all(target_arch = "wasm32", target_feature = "simd128")))]
impl CtcState {
    fn new() -> Self {
        Self {
            max: [f32::NEG_INFINITY; MC_CTC_MAX],
            thresh: [f32::NEG_INFINITY; MC_CTC_MAX],
            argmax: [0u32; MC_CTC_MAX],
            sum_exp: [0.0; MC_CTC_MAX],
            allowed_max: [f32::NEG_INFINITY; MC_CTC_MAX],
            allowed_thresh: [f32::NEG_INFINITY; MC_CTC_MAX],
        }
    }

    fn write_output(&self, rm: usize, is_line_start: &[bool], cls_out: &mut [u32], prob_out: &mut [f32], masked: bool) {
        for r in 0..rm {
            let c = self.argmax[r];
            cls_out[r] = c;
            prob_out[r] = if c != 0 && (r == 0 || is_line_start[r] || c != self.argmax[r - 1]) {
                if masked {
                    if self.allowed_max[r].is_finite() && self.sum_exp[r] > 0.0 {
                        (self.allowed_max[r] - self.max[r]).exp() / self.sum_exp[r]
                    } else {
                        0.0
                    }
                } else {
                    1.0 / self.sum_exp[r]
                }
            } else {
                0.0
            };
        }
    }
}

/// An in-place residual must be read through the same borrow that writes the output.
pub(super) enum Output<'a> { Write(Option<&'a [f32]>, Activation), Add(&'a [f32]) }

// ---------- Runtime CPU dispatch & scalar oracles ----------

#[cfg(target_arch = "x86_64")]
#[inline]
pub(super) fn has_avx2_fma() -> bool {
    is_x86_feature_detected!("avx2") && is_x86_feature_detected!("fma")
}

/// Execute `C[0..m, 0..N] = epilogue(A[0..m, 0..K] * B_packed[0..K, 0..N])` on the current thread.
#[inline(never)]
pub(super) unsafe fn gemm_packed_tile(a: *const f32, lda: usize, b: &PackedB, c: *mut f32, ldc: usize, m: usize, epi: Epilogue<'_>) {
    if m == 0 || b.n == 0 || b.k == 0 { return; }
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() { unsafe { avx2::gemm_packed_tile(a, lda, b, c, ldc, m, epi) }; return; }
    unsafe { gemm_packed_multi_k(&[KSlice { a, k_off: 0, k_len: b.k }], lda, b, c, ldc, m, epi) };
}

/// GEMM over contiguous rows. A worker already processing a line owns the full tile.
#[inline(never)]
pub(super) fn gemm_packed(pool: Option<&EnginePool>, a: &[f32], b: &PackedB, c: &mut [f32], m: usize, output: Output<'_>) {
    if m == 0 || b.n == 0 { return; }
    assert!(b.k > 0 && b.k <= a.len() / m && b.n <= c.len() / m);
    let (a_addr, dst) = (a.as_ptr() as usize, c.as_mut_ptr());
    let epi = match output {
        Output::Write(bias, act) => Epilogue::bias_act(bias, act),
        Output::Add(bias) => Epilogue { residual: Some((dst, b.n)), ..Epilogue::bias_act(Some(bias), Activation::None) },
    };
    assert!(epi.bias.is_none_or(|bias| bias.len() == b.n));
    let (c_addr, (tasks, step)) = (dst as usize, if pool.is_some() { (m.div_ceil(MC), MC) } else { (1, m) });
    par_or_single(pool, tasks, |_tid, t| {
        let (r0, rm) = (t * step, (m - t * step).min(step));
        unsafe { gemm_packed_tile((a_addr as *const f32).add(r0 * b.k), b.k, b, (c_addr as *mut f32).add(r0 * b.n), b.n, rm, epi.offset_rows(r0)) };
    });
}

#[inline]
unsafe fn store_scalar(mut v: f32, col: usize, row_offset: usize, dst_row: *mut f32, res_row: Option<*const f32>, epi: Epilogue<'_>) {
    if let Some(bias) = epi.bias { v += bias[col]; }
    if let Some(rp) = res_row { v += unsafe { *rp.add(row_offset) }; }
    v = apply_act_scalar(v, epi.act);
    if let Some(gp) = epi.gap_acc { unsafe { *gp.add(col) += v }; }
    unsafe { *dst_row.add(row_offset) = v };
}

/// Portable scalar oracle for `gemm_packed_tile` (kept intact for checkasm).
#[cfg(test)]
pub(super) unsafe fn gemm_packed_tile_scalar(a: *const f32, lda: usize, b: &PackedB, c: *mut f32, ldc: usize, m: usize, epi: Epilogue<'_>) {
    unsafe { gemm_packed_multi_k_scalar(&[KSlice { a, k_off: 0, k_len: b.k }], lda, b, c, ldc, m, epi) };
}

/// Multi-slice K-accumulation for direct NHWC convolutions (`3x3` / `2x2`) with zero im2col.
#[inline(never)]
pub(super) unsafe fn gemm_packed_multi_k(
    slices: &[KSlice], lda: usize, b: &PackedB, c: *mut f32, ldc: usize, m: usize, epi: Epilogue<'_>,
) {
    if m == 0 || b.n == 0 { return; }
    #[cfg(target_arch = "x86_64")]
    if has_avx2_fma() { unsafe { avx2::gemm_packed_slices(slices, lda, b, c, ldc, m, epi) }; return; }
    #[cfg(any(target_arch = "aarch64", all(target_arch = "wasm32", target_feature = "simd128")))]
    { unsafe { simd4::gemm_packed_multi_k(slices, lda, b, c, ldc, m, epi) }; return; }
    #[allow(unreachable_code)]
    unsafe { gemm_packed_multi_k_scalar(slices, lda, b, c, ldc, m, epi) };
}

#[inline(never)]
pub(super) unsafe fn gemm_packed_multi_k_scalar(
    slices: &[KSlice], lda: usize, b: &PackedB, c: *mut f32, ldc: usize, m: usize, epi: Epilogue<'_>,
) {
    let (nr, n_panels) = (b.panel.nr(), b.n.div_ceil(b.panel.nr()));
    for r in 0..m {
        let (c_row, res_row) = (unsafe { c.add(r * ldc) }, epi.residual.map(|(p, ldr)| unsafe { p.add(r * ldr) }));
        for pb in 0..n_panels {
            let (n0, n_len, mut acc) = (pb * nr, (b.n - pb * nr).min(nr), [0.0f32; 24]);
            for &KSlice { a, k_off, k_len } in slices {
                let (a_row, b_base) = (unsafe { a.add(r * lda) }, b.panel_ptr(pb, k_off));
                for kk in 0..k_len {
                    let (av, bp) = (unsafe { *a_row.add(kk) }, unsafe { b_base.add(kk * nr) });
                    for (l, acc_l) in acc.iter_mut().enumerate().take(n_len) { *acc_l += av * unsafe { *bp.add(l) }; }
                }
            }
            for (l, &acc_l) in acc.iter().enumerate().take(n_len) { unsafe { store_scalar(acc_l, n0 + l, n0 + l, c_row, res_row, epi) }; }
        }
    }
}

// ---------- Hand-tuned AVX2+FMA Unified Inline ASM Microkernels (`6x16` & `4x24`) ----------

#[cfg(target_arch = "x86_64")]
mod avx2 {
    use super::{store_scalar, AccTile, Activation, CtcState, Epilogue, KSlice, PackedB, PanelWidth, MC, MC_CTC_MAX};
    use crate::native::math::{
        asm_gelu_4x8, avx2_gelu_ps, avx2_hardswish_ps, avx2_sigmoid_ps, avx2_silu_ps, exp_avx2,
        hsum256_ps, GeluConsts, GELU_CONSTS,
    };
    use std::arch::x86_64::*;
    use std::mem::{offset_of, MaybeUninit};
    use std::ptr::{null, null_mut};

    #[repr(C, align(32))] struct AccStrip([f32; 48 * 24]);
    #[repr(C, align(32))] struct SmallStrip([f32; 24 * 24]); // 2.3 KB (< 4 KB page, zero stack probe)
    #[repr(C)] #[derive(Clone, Copy)] struct MultiKSlice { a_ptr: *const f32, b_ptr: *const f32, k_len: usize }

    /// Epilogue mode passed to inline ASM at `[ep + 48]`. `Gelu` and `Ctc` are `6x16` (`N16`) only.
    #[repr(usize)]
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum MicroEpiMode { Plain = 0, Relu = 1, Gelu = 2, Ctc = 3 }

    #[repr(C)] #[derive(Clone, Copy)]
    struct MicroEpi {
        acc_in: *const f32, bias: *const f32, res: *const f32, ldr: usize,          // +0, +8, +16, +24
        out: *mut f32, ldc: usize, mode: MicroEpiMode, scratch: *mut f32,           // +32, +40, +48, +56
        gelu_consts: *const GeluConsts, thresh: *const f32,                         // +64, +72
        slices: *const MultiKSlice, ns: usize,                                      // +80, +88
    }

    const _: () = {
        assert!(offset_of!(MultiKSlice, a_ptr) == 0 && offset_of!(MultiKSlice, b_ptr) == 8 && offset_of!(MultiKSlice, k_len) == 16 && size_of::<MultiKSlice>() == 24);
        assert!(offset_of!(MicroEpi, acc_in) == 0 && offset_of!(MicroEpi, bias) == 8 && offset_of!(MicroEpi, res) == 16 && offset_of!(MicroEpi, ldr) == 24);
        assert!(offset_of!(MicroEpi, out) == 32 && offset_of!(MicroEpi, ldc) == 40 && offset_of!(MicroEpi, mode) == 48 && offset_of!(MicroEpi, scratch) == 56);
        assert!(offset_of!(MicroEpi, gelu_consts) == 64 && offset_of!(MicroEpi, thresh) == 72 && offset_of!(MicroEpi, slices) == 80 && offset_of!(MicroEpi, ns) == 88);
    };

    impl MicroEpi {
        const PLAIN: Self = Self {
            acc_in: null(), bias: null(), res: null(), ldr: 0, out: null_mut(), ldc: 0,
            mode: MicroEpiMode::Plain, scratch: null_mut(), gelu_consts: &GELU_CONSTS, thresh: null(), slices: null(), ns: 0,
        };
        #[inline]
        unsafe fn fused(epi: &Epilogue<'_>, n0: usize, ldc_b: usize, mode: MicroEpiMode, gelu_scratch: *mut f32) -> Self {
            Self { bias: epi.bias.map_or(null(), |bs| unsafe { bs.as_ptr().add(n0) }), ldr: epi.residual.map_or(0, |(_, l)| l * 4), ldc: ldc_b, mode, scratch: gelu_scratch, ..Self::PLAIN }
        }
        #[inline]
        const fn to_strip(strip_ptr: *mut f32, nr: usize) -> Self {
            Self { out: strip_ptr, ldc: nr * 4, ..Self::PLAIN }
        }
    }

    #[inline]
    fn fast_epi_mode(epi: &Epilogue<'_>, panel: PanelWidth, full_panel: bool) -> Option<MicroEpiMode> {
        if !full_panel || epi.gap_acc.is_some() { return None; }
        match epi.act {
            Activation::None => Some(MicroEpiMode::Plain),
            Activation::Relu => Some(MicroEpiMode::Relu),
            Activation::Gelu if panel == PanelWidth::N16 => Some(MicroEpiMode::Gelu),
            _ => None,
        }
    }

    macro_rules! asm_ymm0_11 {
        (@r $k:ident, $($y:literal),+) => { concat!($(asm_ymm0_11!(@one $k, $y)),+) };
        (@one zero, $y:literal) => { concat!("vxorps ",$y,", ",$y,", ",$y,"\n") };
        (@one relu, $y:literal) => { concat!("vmaxps ",$y,", ",$y,", ymm14\n") };
        (@mem $k:ident, $r:literal, $(($y:literal, $o:literal)),+) => { concat!($(asm_ymm0_11!(@m1 $k, $r, $y, $o)),+) };
        (@m1 load,  $r:literal, $y:literal, $o:literal) => { concat!("vmovaps ",$y,", [",$r," + ",$o,"]\n") };
        (@m1 store, $r:literal, $y:literal, $o:literal) => { concat!("vmovaps [",$r," + ",$o,"], ",$y,"\n") };
        (zero) => { asm_ymm0_11!(@r zero, "ymm0","ymm1","ymm2","ymm3","ymm4","ymm5","ymm6","ymm7","ymm8","ymm9","ymm10","ymm11") };
        (relu) => { concat!("vxorps ymm14, ymm14, ymm14\n", asm_ymm0_11!(@r relu, "ymm0","ymm1","ymm2","ymm3","ymm4","ymm5","ymm6","ymm7","ymm8","ymm9","ymm10","ymm11")) };
        ($k:ident $r:literal) => {
            asm_ymm0_11!(@mem $k, $r, ("ymm0","0"),("ymm1","32"),("ymm2","64"),("ymm3","96"),("ymm4","128"),("ymm5","160"),
                                      ("ymm6","192"),("ymm7","224"),("ymm8","256"),("ymm9","288"),("ymm10","320"),("ymm11","352"))
        };
    }

    macro_rules! asm_kstep_6x16 {
        ($a:literal, $b0:literal, $b1:literal) => {
            concat!(
                "vmovaps ymm12, [{b} + ",$b0,"]\nvmovaps ymm13, [{b} + ",$b1,"]\n\
                 vbroadcastss ymm14, dword ptr [{a0}",$a,"]\nvbroadcastss ymm15, dword ptr [{a0} + {lda}",$a,"]\n\
                 vfmadd231ps ymm0, ymm14, ymm12\nvfmadd231ps ymm1, ymm14, ymm13\n\
                 vbroadcastss ymm14, dword ptr [{a0} + {lda2}",$a,"]\n\
                 vfmadd231ps ymm2, ymm15, ymm12\nvfmadd231ps ymm3, ymm15, ymm13\n\
                 vbroadcastss ymm15, dword ptr [{a3}",$a,"]\n\
                 vfmadd231ps ymm4, ymm14, ymm12\nvfmadd231ps ymm5, ymm14, ymm13\n\
                 vbroadcastss ymm14, dword ptr [{a3} + {lda}",$a,"]\n\
                 vfmadd231ps ymm6, ymm15, ymm12\nvfmadd231ps ymm7, ymm15, ymm13\n\
                 vbroadcastss ymm15, dword ptr [{a3} + {lda2}",$a,"]\n\
                 vfmadd231ps ymm8, ymm14, ymm12\nvfmadd231ps ymm9, ymm14, ymm13\n\
                 vfmadd231ps ymm10, ymm15, ymm12\nvfmadd231ps ymm11, ymm15, ymm13\n"
            )
        };
    }

    macro_rules! asm_kstep_4x24 {
        ($a:literal, $b0:literal, $b1:literal, $b2:literal) => {
            concat!(
                "vmovaps ymm12, [{b} + ",$b0,"]\nvmovaps ymm13, [{b} + ",$b1,"]\nvmovaps ymm14, [{b} + ",$b2,"]\n\
                 vbroadcastss ymm15, dword ptr [{a0}",$a,"]\n\
                 vfmadd231ps ymm0, ymm15, ymm12\nvfmadd231ps ymm1, ymm15, ymm13\nvfmadd231ps ymm2, ymm15, ymm14\n\
                 vbroadcastss ymm15, dword ptr [{a0} + {lda}",$a,"]\n\
                 vfmadd231ps ymm3, ymm15, ymm12\nvfmadd231ps ymm4, ymm15, ymm13\nvfmadd231ps ymm5, ymm15, ymm14\n\
                 vbroadcastss ymm15, dword ptr [{a0} + {lda2}",$a,"]\n\
                 vfmadd231ps ymm6, ymm15, ymm12\nvfmadd231ps ymm7, ymm15, ymm13\nvfmadd231ps ymm8, ymm15, ymm14\n\
                 vbroadcastss ymm15, dword ptr [{a3}",$a,"]\n\
                 vfmadd231ps ymm9, ymm15, ymm12\nvfmadd231ps ymm10, ymm15, ymm13\nvfmadd231ps ymm11, ymm15, ymm14\n"
            )
        };
    }

    /// 4x K-unrolled FMA body (labels 4, 5, 7). Expects `lda2 = 2*lda`, `a3 = a0 + 3*lda`.
    macro_rules! asm_kloop {
        ($step:ident, $pf:literal, $b4:literal, $b1:literal, $done:literal, [$(($a:literal, $($bo:literal),+)),+], ($($bo1:literal),+)) => {
            concat!(
                "cmp {k}, 4\njb 5f\n4:\nprefetcht0 [{b} + ",$pf,"]\n",
                $($step!($a, $($bo),+),)+
                "add {a0}, 16\nadd {a3}, 16\nadd {b}, ",$b4,"\nsub {k}, 4\ncmp {k}, 4\njae 4b\n5:\n\
                 test {k}, {k}\njz ",$done,"\n7:\n",
                $step!("", $($bo1),+),
                "add {a0}, 4\nadd {a3}, 4\nadd {b}, ",$b1,"\ndec {k}\njnz 7b\n"
            )
        };
        (6x16, $done:literal) => { asm_kloop!(asm_kstep_6x16, "512", "256", "64", $done, [("","0","32"),(" + 4","64","96"),(" + 8","128","160"),(" + 12","192","224")], ("0","32")) };
        (4x24, $done:literal) => { asm_kloop!(asm_kstep_4x24, "768", "384", "96", $done, [("","0","32","64"),(" + 4","96","128","160"),(" + 8","192","224","256"),(" + 12","288","320","352")], ("0","32","64")) };
    }

    macro_rules! asm_epi_bias {
        (@p2 $(($a:literal,$b:literal)),+) => { concat!($("vaddps ",$a,", ",$a,", ymm12\nvaddps ",$b,", ",$b,", ymm13\n"),+) };
        (@p3 $(($a:literal,$b:literal,$c:literal)),+) => { concat!($("vaddps ",$a,", ",$a,", ymm12\nvaddps ",$b,", ",$b,", ymm13\nvaddps ",$c,", ",$c,", ymm14\n"),+) };
        (6x16, $r:literal) => { concat!("vmovups ymm12, [",$r," + 0]\nvmovups ymm13, [",$r," + 32]\n", asm_epi_bias!(@p2 ("ymm0","ymm1"),("ymm2","ymm3"),("ymm4","ymm5"),("ymm6","ymm7"),("ymm8","ymm9"),("ymm10","ymm11"))) };
        (4x24, $r:literal) => { concat!("vmovups ymm12, [",$r," + 0]\nvmovups ymm13, [",$r," + 32]\nvmovups ymm14, [",$r," + 64]\n", asm_epi_bias!(@p3 ("ymm0","ymm1","ymm2"),("ymm3","ymm4","ymm5"),("ymm6","ymm7","ymm8"),("ymm9","ymm10","ymm11"))) };
    }

    macro_rules! asm_strided {
        (@op add,   $y:literal, $a:expr) => { concat!("vaddps ",$y,", ",$y,", ymmword ptr [",$a,"]\n") };
        (@op store, $y:literal, $a:expr) => { concat!("vmovups [",$a,"], ",$y,"\n") };
        (@r2 $k:ident, $y0:literal, $y1:literal, $p:expr) => { concat!(asm_strided!(@op $k, $y0, $p), asm_strided!(@op $k, $y1, concat!($p," + 32"))) };
        (@r3 $k:ident, $y0:literal, $y1:literal, $y2:literal, $p:expr) => { concat!(asm_strided!(@op $k, $y0, $p), asm_strided!(@op $k, $y1, concat!($p," + 32")), asm_strided!(@op $k, $y2, concat!($p," + 64"))) };
        (6x16, $k:ident, $base:literal, $ld:literal) => {
            concat!(
                "lea {lda2}, [",$ld," + ",$ld,"]\nlea {a3}, [",$base," + {lda2}]\nadd {a3}, ",$ld,"\n",
                asm_strided!(@r2 $k, "ymm0",  "ymm1",  $base), asm_strided!(@r2 $k, "ymm2",  "ymm3",  concat!($base," + ",$ld)),
                asm_strided!(@r2 $k, "ymm4",  "ymm5",  concat!($base," + {lda2}")), asm_strided!(@r2 $k, "ymm6",  "ymm7",  "{a3}"),
                asm_strided!(@r2 $k, "ymm8",  "ymm9",  concat!("{a3} + ",$ld)), asm_strided!(@r2 $k, "ymm10", "ymm11", "{a3} + {lda2}"),
            )
        };
        (4x24, $k:ident, $base:literal, $ld:literal) => {
            concat!(
                "lea {lda2}, [",$ld," + ",$ld,"]\nlea {a3}, [",$base," + {lda2}]\nadd {a3}, ",$ld,"\n",
                asm_strided!(@r3 $k, "ymm0", "ymm1", "ymm2", $base), asm_strided!(@r3 $k, "ymm3", "ymm4", "ymm5", concat!($base," + ",$ld)),
                asm_strided!(@r3 $k, "ymm6", "ymm7", "ymm8", concat!($base," + {lda2}")), asm_strided!(@r3 $k, "ymm9", "ymm10", "ymm11", "{a3}"),
            )
        };
    }

    macro_rules! asm_ctc_cmp_rows {
        (@one $y0:literal, $y1:literal, $off:literal, $dst:literal, $tail:literal) => {
            // Quiet _CMP_GT_OQ (30) on both halves separately so a NaN in $y1 cannot mask a valid
            // argmax in $y0 (and never raises #IA when MXCSR.IM is unmasked).
            concat!(
                "vbroadcastss ymm13, dword ptr [{b} + ",$off,"]\n",
                "vcmpps ymm12, ",$y0,", ymm13, 30\n",
                "vcmpps ymm14, ",$y1,", ymm13, 30\n",
                "vorps ",$dst,", ymm12, ymm14\n",
                $tail
            )
        };
        () => {
            concat!(
                asm_ctc_cmp_rows!(@one "ymm0",  "ymm1",  "0",  "ymm15", ""),
                asm_ctc_cmp_rows!(@one "ymm2",  "ymm3",  "4",  "ymm12", "vorps ymm15, ymm15, ymm12\n"),
                asm_ctc_cmp_rows!(@one "ymm4",  "ymm5",  "8",  "ymm12", "vorps ymm15, ymm15, ymm12\n"),
                asm_ctc_cmp_rows!(@one "ymm6",  "ymm7",  "12", "ymm12", "vorps ymm15, ymm15, ymm12\n"),
                asm_ctc_cmp_rows!(@one "ymm8",  "ymm9",  "16", "ymm12", "vorps ymm15, ymm15, ymm12\n"),
                asm_ctc_cmp_rows!(@one "ymm10", "ymm11", "20", "ymm12", "vorps ymm15, ymm15, ymm12\n"),
            )
        };
    }

    macro_rules! asm_tile_advance {
        (6x16) => {
            "lea {a0}, [{lda} + {lda} * 2]\nlea {a_off}, [{a_off} + {a0} * 2]\n\
             mov {t0}, [{ep} + 40]\nlea {t0}, [{t0} + {t0} * 2]\nadd {t0}, {t0}\nadd [{ep} + 32], {t0}\n\
             mov {t0}, [{ep} + 0]\ntest {t0}, {t0}\njz 36f\nadd {t0}, 384\nmov [{ep} + 0], {t0}\n\
             36:\nmov {t0}, [{ep} + 16]\ntest {t0}, {t0}\njz 40b\n\
             mov {t1}, [{ep} + 24]\nlea {t1}, [{t1} + {t1} * 2]\nadd {t1}, {t1}\nadd {t0}, {t1}\nmov [{ep} + 16], {t0}\njmp 40b\n"
        };
        (4x24) => {
            "lea {a_off}, [{a_off} + {lda} * 4]\n\
             mov {t0}, [{ep} + 40]\nshl {t0}, 2\nadd [{ep} + 32], {t0}\n\
             mov {t0}, [{ep} + 0]\ntest {t0}, {t0}\njz 36f\nadd {t0}, 384\nmov [{ep} + 0], {t0}\n\
             36:\nmov {t0}, [{ep} + 16]\ntest {t0}, {t0}\njz 40b\n\
             mov {t1}, [{ep} + 24]\nshl {t1}, 2\nadd {t0}, {t1}\nmov [{ep} + 16], {t0}\njmp 40b\n"
        };
    }

    /// Unified `#[inline(never)]` `6x16` / `4x24` AVX2+FMA batched microkernel (`n_tiles >= 1`,
    /// `options(nostack)`). Looping `n_tiles` inside ASM eliminates per-tile `vzeroupper` + `call`/`ret`
    /// overhead on small-K Stem layers while keeping the 4x-unrolled K-loop branchless.
    macro_rules! define_unified_ukernel {
        ($name:ident, $shape:tt, $flags_tail:expr) => {
            #[inline(never)] #[target_feature(enable = "avx2,fma")]
            unsafe fn $name(lda_bytes: usize, n_tiles: usize, epi: &mut MicroEpi) -> usize {
                debug_assert!(n_tiles >= 1);
                let ret: usize;
                unsafe {
                    core::arch::asm!(
                        "40:\nmov {a3}, [{ep} + 0]\ntest {a3}, {a3}\njnz 20f", asm_ymm0_11!(zero),
                        "jmp 21f\n20:", asm_ymm0_11!(load "{a3}"),
                        "21:\nlea {lda2}, [{lda} + {lda}]\nmov {t0}, [{ep} + 80]\nmov {t1}, [{ep} + 88]\ntest {t1}, {t1}\njz 25f\n\
                         23:\nmov {a0}, [{t0} + 0]\nadd {a0}, {a_off}\nmov {b}, [{t0} + 8]\nmov {k}, [{t0} + 16]\n\
                         add {t0}, 24\nlea {a3}, [{a0} + {lda2}]\nadd {a3}, {lda}",
                        asm_kloop!($shape, "22f"),
                        "22:\ndec {t1}\njnz 23b\n\
                         25:\nmov {a0}, [{ep} + 8]\ntest {a0}, {a0}\njz 26f", asm_epi_bias!($shape, "{a0}"),
                        "26:\nmov {a0}, [{ep} + 16]\ntest {a0}, {a0}\njz 27f\nmov {t1}, [{ep} + 24]", asm_strided!($shape, add, "{a0}", "{t1}"),
                        "27:", $flags_tail,
                        "38:\ndec {tiles}\njz 39f", asm_tile_advance!($shape),
                        "39:\nvzeroupper\n",
                        lda = in(reg) lda_bytes, tiles = inout(reg) n_tiles => _, ep = in(reg) epi as *mut MicroEpi,
                        a_off = inout(reg) 0usize => _, a0 = out(reg) _, b = out(reg) _, k = out(reg) ret,
                        lda2 = out(reg) _, a3 = out(reg) _, t0 = out(reg) _, t1 = out(reg) _,
                        out("ymm0") _, out("ymm1") _, out("ymm2") _, out("ymm3") _, out("ymm4") _, out("ymm5") _, out("ymm6") _, out("ymm7") _,
                        out("ymm8") _, out("ymm9") _, out("ymm10") _, out("ymm11") _, out("ymm12") _, out("ymm13") _, out("ymm14") _, out("ymm15") _,
                        options(nostack),
                    );
                }
                ret
            }
        };
    }

    define_unified_ukernel!(ukernel_6x16_asm, 6x16, concat!(
        "mov {k}, [{ep} + 48]\ntest {k}, {k}\njz 28f\ncmp {k}, 1\njne 29f\n", asm_ymm0_11!(relu),
        "28:\nmov {t0}, [{ep} + 32]\nmov {t1}, [{ep} + 40]\n", asm_strided!(6x16, store, "{t0}", "{t1}"),
        "jmp 38f\n29:\ncmp {k}, 2\njne 31f\nmov {t0}, [{ep} + 56]\n", asm_ymm0_11!(store "{t0}"),
        "mov {a0}, [{ep} + 32]\nmov {t1}, [{ep} + 40]\nmov {b}, [{ep} + 64]\n\
         lea {a3}, [{t0} + 384]\nlea {lda2}, [{t1} + {t1}]\n\
         vbroadcastss ymm15, dword ptr [{b} + 4]\nvbroadcastss ymm14, dword ptr [{b} + 8]\n\
         mov {k}, 3\njmp 30f\n\
         32:\nvmovaps ymm0, [{t0} + 0]\nvmovaps ymm1, [{t0} + 32]\n\
         vmovaps ymm2, [{t0} + 64]\nvmovaps ymm3, [{t0} + 96]\n\
         30:\nvandps ymm0, ymm0, ymm15\nvandps ymm1, ymm1, ymm15\n\
         vandps ymm2, ymm2, ymm15\nvandps ymm3, ymm3, ymm15\n",
        asm_gelu_4x8!("{b}", "{t0}", "{a3}"),
        "vmovups [{a0} + 0], ymm4\nvmovups [{a0} + 32], ymm5\n\
         vmovups [{a0} + {t1} + 0], ymm6\nvmovups [{a0} + {t1} + 32], ymm7\n\
         add {t0}, 128\nadd {a0}, {lda2}\ndec {k}\njnz 32b\njmp 38f\n\
         31:\nmov {b}, [{ep} + 72]\n",
        asm_ctc_cmp_rows!(),
        "vmovmskps {k:e}, ymm15\ntest {k:e}, {k:e}\njz 39f\nmov {a0}, [{ep} + 32]\n",
        asm_ymm0_11!(store "{a0}"), "jmp 39f\n"
    ));

    define_unified_ukernel!(ukernel_4x24_asm, 4x24, concat!(
        "mov {k}, [{ep} + 48]\ntest {k}, {k}\njz 28f\n", asm_ymm0_11!(relu),
        "28:\nmov {t0}, [{ep} + 32]\nmov {t1}, [{ep} + 40]\n", asm_strided!(4x24, store, "{t0}", "{t1}")
    ));

    #[inline] #[target_feature(enable = "avx2,fma")]
    unsafe fn call_ukernel(panel: PanelWidth, lda_b: usize, n_tiles: usize, ep: &mut MicroEpi) -> usize {
        debug_assert!(panel == PanelWidth::N16 || matches!(ep.mode, MicroEpiMode::Plain | MicroEpiMode::Relu));
        match panel {
            PanelWidth::N16 => unsafe { ukernel_6x16_asm(lda_b, n_tiles, ep) },
            PanelWidth::N24 => unsafe { ukernel_4x24_asm(lda_b, n_tiles, ep) },
        }
    }

    #[inline] #[target_feature(enable = "avx2,fma")] #[allow(clippy::needless_range_loop)]
    unsafe fn tail_step<const MR: usize, const NVEC: usize>(a_ptr: *const f32, lda: usize, b_ptr: *const f32, k: usize, c_ptr: *mut f32, accumulate: bool) {
        let (nr, mut acc) = (NVEC * 8, [[_mm256_setzero_ps(); NVEC]; MR]);
        if accumulate { for r in 0..MR { for v in 0..NVEC { acc[r][v] = unsafe { _mm256_load_ps(c_ptr.add(r * nr + v * 8)) }; } } }
        let a_rows: [*const f32; MR] = std::array::from_fn(|r| unsafe { a_ptr.add(r * lda) });
        for kk in 0..k {
            let bp = unsafe { b_ptr.add(kk * nr) };
            let bv: [__m256; NVEC] = std::array::from_fn(|v| unsafe { _mm256_load_ps(bp.add(v * 8)) });
            for r in 0..MR {
                let av = unsafe { _mm256_broadcast_ss(&*a_rows[r].add(kk)) };
                for v in 0..NVEC { acc[r][v] = _mm256_fmadd_ps(av, bv[v], acc[r][v]); }
            }
        }
        for r in 0..MR { for v in 0..NVEC { unsafe { _mm256_store_ps(c_ptr.add(r * nr + v * 8), acc[r][v]) }; } }
    }

    /// Compact `#[inline(never)]` AVX2+FMA tail microkernel (`rm < mr`): 2-row + 1-row loop.
    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    #[allow(clippy::too_many_arguments)]
    unsafe fn ukernel_tail(rm: usize, panel: PanelWidth, a_ptr: *const f32, lda: usize, b_ptr: *const f32, k: usize, c_ptr: *mut f32, accumulate: bool) {
        let nr = panel.nr();
        macro_rules! run_nvec {
            ($nvec:literal) => {{
                let mut r = 0usize;
                while r + 2 <= rm { unsafe { tail_step::<2, $nvec>(a_ptr.add(r * lda), lda, b_ptr, k, c_ptr.add(r * nr), accumulate) }; r += 2; }
                if r < rm { unsafe { tail_step::<1, $nvec>(a_ptr.add(r * lda), lda, b_ptr, k, c_ptr.add(r * nr), accumulate) }; }
            }};
        }
        match panel { PanelWidth::N16 => run_nvec!(2), PanelWidth::N24 => run_nvec!(3) }
    }

    #[inline] #[target_feature(enable = "avx2,fma")]
    pub(crate) unsafe fn apply_act_avx2(v: __m256, act: Activation) -> __m256 {
        match act {
            Activation::None => v,
            Activation::Relu => _mm256_max_ps(v, _mm256_setzero_ps()),
            Activation::Gelu => unsafe { avx2_gelu_ps(v) },
            Activation::Silu => unsafe { avx2_silu_ps(v) },
            Activation::Sigmoid => unsafe { avx2_sigmoid_ps(v) },
            Activation::HardSwish { alpha, beta } => unsafe { avx2_hardswish_ps(v, alpha, beta) },
        }
    }

    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    #[allow(clippy::too_many_arguments)]
    unsafe fn store_epilogue(tile: *mut f32, nr: usize, m_len: usize, n0: usize, n_len: usize, out: *mut f32, ldc: usize, epi: Epilogue<'_>) {
        let (full_vecs, tail) = (n_len / 8, n_len % 8);
        let (mut b_vec, mut g_vec) = ([_mm256_setzero_ps(); 3], [_mm256_setzero_ps(); 3]);
        if let Some(bias) = epi.bias { for (v, d) in b_vec.iter_mut().enumerate().take(full_vecs) { *d = unsafe { _mm256_loadu_ps(bias.as_ptr().add(n0 + v * 8)) }; } }
        for r in 0..m_len {
            let (src_row, dst_row, res_row) = (unsafe { tile.add(r * nr) }, unsafe { out.add(r * ldc + n0) }, epi.residual.map(|(p, ldr)| unsafe { p.add(r * ldr + n0) }));
            for v in 0..full_vecs {
                let off = v * 8;
                let mut val = unsafe { _mm256_load_ps(src_row.add(off)) };
                if epi.bias.is_some() { val = _mm256_add_ps(val, b_vec[v]); }
                if let Some(rp) = res_row { val = _mm256_add_ps(val, unsafe { _mm256_loadu_ps(rp.add(off)) }); }
                val = unsafe { apply_act_avx2(val, epi.act) };
                if epi.gap_acc.is_some() { g_vec[v] = _mm256_add_ps(g_vec[v], val); }
                unsafe { _mm256_storeu_ps(dst_row.add(off), val) };
            }
            for l in 0..tail { unsafe { store_scalar(*src_row.add(full_vecs * 8 + l), n0 + full_vecs * 8 + l, full_vecs * 8 + l, dst_row, res_row, epi) }; }
        }
        if let Some(gp) = epi.gap_acc {
            for (v, &gv) in g_vec.iter().enumerate().take(full_vecs) {
                unsafe { _mm256_storeu_ps(gp.add(n0 + v * 8), _mm256_add_ps(_mm256_loadu_ps(gp.add(n0 + v * 8)), gv)) };
            }
        }
    }

    #[target_feature(enable = "avx2,fma")]
    pub(super) unsafe fn gemm_packed_tile(a: *const f32, lda: usize, b: &PackedB, c: *mut f32, ldc: usize, m: usize, epi: Epilogue<'_>) {
        if b.k > b.panel.kc_avx2() {
            unsafe { gemm_packed_tile_multikc(a, lda, b, c, ldc, m, epi) };
        } else {
            unsafe { gemm_packed_slices(&[KSlice { a, k_off: 0, k_len: b.k }], lda, b, c, ldc, m, epi) };
        }
    }

    /// Multi-KC L1d-blocked path (`k > KC`). Kept `#[inline(never)]` so `k <= KC` avoids a 4.5 KB stack probe.
    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    unsafe fn gemm_packed_tile_multikc(a: *const f32, lda: usize, b: &PackedB, c: *mut f32, ldc: usize, m: usize, epi: Epilogue<'_>) {
        let (mr, nr, kc) = (b.panel.mr_avx2(), b.panel.nr(), b.panel.kc_avx2());
        let (mut strip, mut gscratch) = (MaybeUninit::<AccStrip>::uninit(), MaybeUninit::<AccTile>::uninit());
        let (strip_ptr, gscratch_ptr) = (strip.as_mut_ptr() as *mut f32, gscratch.as_mut_ptr() as *mut f32);
        let (k, n, lda_b, ldc_b, mut m0) = (b.k, b.n, lda * 4, ldc * 4, 0usize);
        while m0 < m {
            let (m_blk, a_blk, c_blk, epi_blk) = ((m - m0).min(48), unsafe { a.add(m0 * lda) }, unsafe { c.add(m0 * ldc) }, epi.offset_rows(m0));
            let (n_tiles, full_m) = (m_blk / mr, (m_blk / mr) * mr);
            let rm_tail = m_blk - full_m;
            for pb in 0..n.div_ceil(nr) {
                let (n0, n_len, mut kk) = (pb * nr, (n - pb * nr).min(nr), 0usize);
                let fast_mode = fast_epi_mode(&epi, b.panel, n_len == nr);
                let fused_ep = fast_mode.map(|mode| unsafe { MicroEpi::fused(&epi, n0, ldc_b, mode, gscratch_ptr) });
                while kk < k {
                    let (kl, bp) = ((k - kk).min(kc), b.panel_ptr(pb, kk));
                    let is_last = kk + kl == k;
                    if n_tiles > 0 {
                        let sl = MultiKSlice { a_ptr: unsafe { a_blk.add(kk) }, b_ptr: bp, k_len: kl };
                        let mut ep = match (is_last, fused_ep) {
                            (true, Some(mut e)) => {
                                e.out = unsafe { c_blk.add(n0) };
                                if let Some((rp, _)) = epi_blk.residual { e.res = unsafe { rp.add(n0) }; }
                                e
                            }
                            _ => MicroEpi::to_strip(strip_ptr, nr),
                        };
                        ep.acc_in = if kk > 0 { strip_ptr.cast_const() } else { null() };
                        (ep.slices, ep.ns) = (&sl, 1);
                        unsafe { call_ukernel(b.panel, lda_b, n_tiles, &mut ep) };
                        if is_last && fused_ep.is_none() { unsafe { store_epilogue(strip_ptr, nr, full_m, n0, n_len, c_blk, ldc, epi_blk) }; }
                    }
                    if rm_tail > 0 {
                        let slot = unsafe { strip_ptr.add(full_m * nr) };
                        unsafe { ukernel_tail(rm_tail, b.panel, a_blk.add(full_m * lda + kk), lda, bp, kl, slot, kk > 0) };
                        if is_last { unsafe { store_epilogue(slot, nr, rm_tail, n0, n_len, c_blk.add(full_m * ldc), ldc, epi_blk.offset_rows(full_m)) }; }
                    }
                    kk += kl;
                }
            }
            m0 += m_blk;
        }
    }

    struct PanelTileCtx<'a> {
        b: &'a PackedB,
        pb: usize,
        lda: usize,
        ldc: usize,
        c_blk: *mut f32,
        strip_ptr: *mut f32,
        epi_blk: Epilogue<'a>,
        fused_ep: Option<MicroEpi>,
    }

    #[cold] #[inline(never)] #[target_feature(enable = "avx2,fma")]
    unsafe fn run_multi_k_tiles(ctx: &PanelTileCtx<'_>, slices: &[KSlice], m0: usize, n_tiles: usize) {
        let (mr, nr, lda_b) = (ctx.b.panel.mr_avx2(), ctx.b.panel.nr(), ctx.lda * 4);
        let (n0, n_len, n_chunks) = (ctx.pb * nr, (ctx.b.n - ctx.pb * nr).min(nr), slices.len().div_ceil(4).max(1));
        for t in 0..n_tiles {
            let (r, mut has_acc) = (t * mr, false);
            for ci in 0..n_chunks {
                let chunk = &slices[(ci * 4).min(slices.len())..((ci + 1) * 4).min(slices.len())];
                let (mut msl, mut ns) = ([MultiKSlice { a_ptr: null(), b_ptr: null(), k_len: 0 }; 4], 0usize);
                for &KSlice { a, k_off, k_len } in chunk {
                    if k_len > 0 { msl[ns] = MultiKSlice { a_ptr: unsafe { a.add((m0 + r) * ctx.lda) }, b_ptr: ctx.b.panel_ptr(ctx.pb, k_off), k_len }; ns += 1; }
                }
                let is_last = ci + 1 == n_chunks;
                if ns == 0 && !is_last { continue; }
                let mut ep = match (is_last, ctx.fused_ep) {
                    (true, Some(mut e)) => {
                        e.out = unsafe { ctx.c_blk.add(r * ctx.ldc + n0) };
                        if let Some((rp, ldr)) = ctx.epi_blk.residual { e.res = unsafe { rp.add(r * ldr + n0) }; }
                        e
                    }
                    _ => MicroEpi::to_strip(ctx.strip_ptr, nr),
                };
                (ep.acc_in, ep.slices, ep.ns) = (if has_acc { ctx.strip_ptr } else { null() }, msl.as_ptr(), ns);
                unsafe { call_ukernel(ctx.b.panel, lda_b, 1, &mut ep) };
                has_acc = true;
            }
            if ctx.fused_ep.is_none() { unsafe { store_epilogue(ctx.strip_ptr, nr, mr, n0, n_len, ctx.c_blk.add(r * ctx.ldc), ctx.ldc, ctx.epi_blk.offset_rows(r)) }; }
        }
    }

    /// Unified single-KC and multi-K AVX2+FMA GEMM driver (non-generic over `PanelWidth`).
    #[inline(never)] #[target_feature(enable = "avx2,fma")]
    pub(super) unsafe fn gemm_packed_slices(slices: &[KSlice], lda: usize, b: &PackedB, c: *mut f32, ldc: usize, m: usize, epi: Epilogue<'_>) {
        let (mr, nr, mut strip) = (b.panel.mr_avx2(), b.panel.nr(), MaybeUninit::<SmallStrip>::uninit());
        let (strip_ptr, n, lda_b, ldc_b, fast_slices, mut m0) = (strip.as_mut_ptr() as *mut f32, b.n, lda * 4, ldc * 4, slices.len() <= 4, 0usize);
        while m0 < m {
            let (m_blk, c_blk, epi_blk) = ((m - m0).min(MC), unsafe { c.add(m0 * ldc) }, epi.offset_rows(m0));
            let (n_tiles, full_m) = (m_blk / mr, (m_blk / mr) * mr);
            for pb in 0..n.div_ceil(nr) {
                let (n0, n_len) = (pb * nr, (n - pb * nr).min(nr));
                let fused_ep = fast_epi_mode(&epi, b.panel, n_len == nr).map(|mode| unsafe { MicroEpi::fused(&epi, n0, ldc_b, mode, strip_ptr) });
                if n_tiles > 0 {
                    if fast_slices {
                        let (mut msl, mut ns) = ([MultiKSlice { a_ptr: null(), b_ptr: null(), k_len: 0 }; 4], 0usize);
                        for &KSlice { a, k_off, k_len } in slices {
                            if k_len > 0 { msl[ns] = MultiKSlice { a_ptr: unsafe { a.add(m0 * lda) }, b_ptr: b.panel_ptr(pb, k_off), k_len }; ns += 1; }
                        }
                        if let Some(mut ep) = fused_ep {
                            ep.out = unsafe { c_blk.add(n0) };
                            if let Some((rp, _)) = epi_blk.residual { ep.res = unsafe { rp.add(n0) }; }
                            (ep.slices, ep.ns) = (msl.as_ptr(), ns);
                            unsafe { call_ukernel(b.panel, lda_b, n_tiles, &mut ep) };
                        } else {
                            // Batch up to 24 rows per ASM call into 2.3 KB L1d strip, then apply epilogue once.
                            let (batch_tiles, mut r) = (24 / mr, 0usize);
                            while r < full_m {
                                let bt = ((full_m - r) / mr).min(batch_tiles);
                                let mut b_msl = msl;
                                for s in &mut b_msl[..ns] { s.a_ptr = unsafe { s.a_ptr.add(r * lda) }; }
                                let mut ep = MicroEpi::to_strip(strip_ptr, nr);
                                (ep.slices, ep.ns) = (b_msl.as_ptr(), ns);
                                unsafe {
                                    call_ukernel(b.panel, lda_b, bt, &mut ep);
                                    store_epilogue(strip_ptr, nr, bt * mr, n0, n_len, c_blk.add(r * ldc), ldc, epi_blk.offset_rows(r));
                                }
                                r += bt * mr;
                            }
                        }
                    } else {
                        let ctx = PanelTileCtx { b, pb, lda, ldc, c_blk, strip_ptr, epi_blk, fused_ep };
                        unsafe { run_multi_k_tiles(&ctx, slices, m0, n_tiles) };
                    }
                }
                if full_m < m_blk {
                    let (rm, row, mut first) = (m_blk - full_m, m0 + full_m, true);
                    for &KSlice { a, k_off, k_len } in slices {
                        if k_len > 0 { unsafe { ukernel_tail(rm, b.panel, a.add(row * lda), lda, b.panel_ptr(pb, k_off), k_len, strip_ptr, !first) }; first = false; }
                    }
                    if first { unsafe { std::ptr::write_bytes(strip_ptr, 0, mr * nr) }; }
                    unsafe { store_epilogue(strip_ptr, nr, rm, n0, n_len, c_blk.add(full_m * ldc), ldc, epi_blk.offset_rows(full_m)) };
                }
            }
            m0 += m_blk;
        }
    }

    #[cold] #[allow(clippy::too_many_arguments)] #[target_feature(enable = "avx2,fma")]
    unsafe fn ctc_update_rows_16(tile_ptr: *const f32, r0: usize, r_len: usize, n0: usize, n_len: usize, pm: u16, masked: bool, st: &mut CtcState) {
        for dr in 0..r_len {
            let (i, src) = (r0 + dr, unsafe { tile_ptr.add(dr * 16) });
            let (v0, v1) = unsafe { (_mm256_load_ps(src), _mm256_load_ps(src.add(8))) };
            let thr = if masked && pm != 0 { st.allowed_thresh[i] } else { st.thresh[i] };
            let vt = _mm256_set1_ps(thr);
            let hit = _mm256_or_ps(_mm256_cmp_ps(v0, vt, _CMP_GT_OQ), _mm256_cmp_ps(v1, vt, _CMP_GT_OQ));
            if _mm256_movemask_ps(hit) == 0 { continue; }
            let (old_max, old_thresh) = (st.max[i], st.thresh[i]);
            let mut panel_max = f32::NEG_INFINITY;
            if masked {
                if pm != 0 {
                    let mut a_max = st.allowed_max[i];
                    for l in 0..n_len {
                        let val = unsafe { *src.add(l) };
                        if val > panel_max { panel_max = val; }
                        if (pm >> l) & 1 != 0 && val > a_max { (a_max, st.argmax[i]) = (val, (n0 + l) as u32); }
                    }
                    st.allowed_max[i] = a_max;
                } else {
                    for l in 0..n_len { let val = unsafe { *src.add(l) }; if val > panel_max { panel_max = val; } }
                }
            } else {
                let mut panel_arg = 0u32;
                for l in 0..n_len { let val = unsafe { *src.add(l) }; if val > panel_max { (panel_max, panel_arg) = (val, (n0 + l) as u32); } }
                if panel_max > old_max { st.argmax[i] = panel_arg; }
            }
            if panel_max > old_max {
                if st.sum_exp[i] > 0.0 { st.sum_exp[i] *= (old_max - panel_max).exp(); }
                (st.max[i], st.thresh[i]) = (panel_max, panel_max - 24.0);
            }
            if masked { st.allowed_thresh[i] = st.thresh[i].min(st.allowed_max[i]); }
            if panel_max > old_thresh {
                let vm = _mm256_set1_ps(st.max[i]);
                let e = _mm256_add_ps(unsafe { exp_avx2::<true>(_mm256_sub_ps(v0, vm)) }, unsafe { exp_avx2::<true>(_mm256_sub_ps(v1, vm)) });
                st.sum_exp[i] += unsafe { hsum256_ps(e) };
            }
        }
    }

    #[inline(never)] #[allow(clippy::too_many_arguments)] #[target_feature(enable = "avx2,fma")]
    pub(super) unsafe fn ctc_tile(a_ptr: *const f32, w_ctc: &PackedB, bias: &[f32], rm: usize, is_line_start: &[bool], cls_out: &mut [u32], prob_out: &mut [f32], allowed_mask: Option<&[u16]>) {
        debug_assert!(rm <= MC_CTC_MAX);
        let (c_dict, k, lda_b, mut tile) = (w_ctc.n, w_ctc.k, w_ctc.k * 4, MaybeUninit::<AccTile>::uninit());
        let tile_ptr = tile.as_mut_ptr() as *mut f32;
        let mut st = CtcState::new();
        let Some(mask) = allowed_mask else {
            for pb in 0..c_dict.div_ceil(16) {
                let (n0, n_len, bp, mut padded_bias) = (pb * 16, (c_dict - pb * 16).min(16), w_ctc.panel_ptr(pb, 0), [f32::NEG_INFINITY; 16]);
                let bias_p = if n_len == 16 { unsafe { bias.as_ptr().add(n0) } } else { padded_bias[..n_len].copy_from_slice(&bias[n0..n0 + n_len]); padded_bias.as_ptr() };
                let (mut ep, mut r) = (MicroEpi { bias: bias_p, out: tile_ptr, mode: MicroEpiMode::Ctc, ns: 1, ..MicroEpi::PLAIN }, 0usize);
                while r + 6 <= rm {
                    let sl = MultiKSlice { a_ptr: unsafe { a_ptr.add(r * k) }, b_ptr: bp, k_len: k };
                    (ep.thresh, ep.slices) = (unsafe { st.thresh.as_ptr().add(r) }, &sl);
                    if unsafe { ukernel_6x16_asm(lda_b, 1, &mut ep) } != 0 { unsafe { ctc_update_rows_16(tile_ptr, r, 6, n0, n_len, 0, false, &mut st) }; }
                    r += 6;
                }
                if r < rm {
                    let (r_len, b0, b1) = (rm - r, unsafe { _mm256_loadu_ps(bias_p) }, unsafe { _mm256_loadu_ps(bias_p.add(8)) });
                    unsafe { ukernel_tail(r_len, PanelWidth::N16, a_ptr.add(r * k), k, bp, k, tile_ptr, false) };
                    for dr in 0..r_len {
                        let src = unsafe { tile_ptr.add(dr * 16) };
                        unsafe { _mm256_store_ps(src, _mm256_add_ps(_mm256_load_ps(src), b0)); _mm256_store_ps(src.add(8), _mm256_add_ps(_mm256_load_ps(src.add(8)), b1)); }
                    }
                    unsafe { ctc_update_rows_16(tile_ptr, r, r_len, n0, n_len, 0, false, &mut st) };
                }
            }
            st.write_output(rm, is_line_start, cls_out, prob_out, false);
            return;
        };
        debug_assert!(mask.len() == c_dict.div_ceil(16));
        for (pb, &pm) in mask.iter().enumerate() {
            let (n0, n_len, bp, mut padded_bias) = (pb * 16, (c_dict - pb * 16).min(16), w_ctc.panel_ptr(pb, 0), [f32::NEG_INFINITY; 16]);
            let bias_p = if n_len == 16 { unsafe { bias.as_ptr().add(n0) } } else { padded_bias[..n_len].copy_from_slice(&bias[n0..n0 + n_len]); padded_bias.as_ptr() };
            let (mut ep, mut r) = (MicroEpi { bias: bias_p, out: tile_ptr, mode: MicroEpiMode::Ctc, ns: 1, ..MicroEpi::PLAIN }, 0usize);
            while r + 6 <= rm {
                let sl = MultiKSlice { a_ptr: unsafe { a_ptr.add(r * k) }, b_ptr: bp, k_len: k };
                let thr = if pm != 0 { unsafe { st.allowed_thresh.as_ptr().add(r) } } else { unsafe { st.thresh.as_ptr().add(r) } };
                (ep.thresh, ep.slices) = (thr, &sl);
                if unsafe { ukernel_6x16_asm(lda_b, 1, &mut ep) } != 0 { unsafe { ctc_update_rows_16(tile_ptr, r, 6, n0, n_len, pm, true, &mut st) }; }
                r += 6;
            }
            if r < rm {
                let (r_len, b0, b1) = (rm - r, unsafe { _mm256_loadu_ps(bias_p) }, unsafe { _mm256_loadu_ps(bias_p.add(8)) });
                unsafe { ukernel_tail(r_len, PanelWidth::N16, a_ptr.add(r * k), k, bp, k, tile_ptr, false) };
                for dr in 0..r_len {
                    let src = unsafe { tile_ptr.add(dr * 16) };
                    unsafe { _mm256_store_ps(src, _mm256_add_ps(_mm256_load_ps(src), b0)); _mm256_store_ps(src.add(8), _mm256_add_ps(_mm256_load_ps(src.add(8)), b1)); }
                }
                unsafe { ctc_update_rows_16(tile_ptr, r, r_len, n0, n_len, pm, true, &mut st) };
            }
        }
        st.write_output(rm, is_line_start, cls_out, prob_out, true);
    }
}

#[cfg(target_arch = "x86_64")]
pub(super) use avx2::apply_act_avx2;

// ---------- Unified 4-lane SIMD Backend (`aarch64` NEON + `wasm32` SIMD128) ----------

#[cfg(any(target_arch = "aarch64", all(target_arch = "wasm32", target_feature = "simd128")))]
mod simd4 {
    use super::{store_scalar, AccTile, CtcState, Epilogue, KSlice, PackedB, MC, MC_CTC_MAX};
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    use super::Activation;
    #[cfg(target_arch = "aarch64")]
    use crate::native::math::{apply_act_neon, exp_neon};

    #[cfg(target_arch = "aarch64")]
    mod arch {
        use std::arch::aarch64::*;
        pub type V4 = float32x4_t;
        #[inline(always)] pub unsafe fn load(p: *const f32) -> V4 { unsafe { vld1q_f32(p) } }
        #[inline(always)] pub unsafe fn store(p: *mut f32, v: V4) { unsafe { vst1q_f32(p, v) } }
        #[inline(always)] pub unsafe fn add(a: V4, b: V4) -> V4 { unsafe { vaddq_f32(a, b) } }
    }
    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    mod arch {
        use core::arch::wasm32::*;
        pub type V4 = v128;
        #[inline(always)] pub unsafe fn splat(x: f32) -> V4 { f32x4_splat(x) }
        #[inline(always)] pub unsafe fn load(p: *const f32) -> V4 { unsafe { v128_load(p as *const v128) } }
        #[inline(always)] pub unsafe fn store(p: *mut f32, v: V4) { unsafe { v128_store(p as *mut v128, v) } }
        #[inline(always)] pub unsafe fn add(a: V4, b: V4) -> V4 { f32x4_add(a, b) }
        #[inline(always)] pub unsafe fn fma(acc: V4, b: V4, a: V4) -> V4 { f32x4_add(acc, f32x4_mul(a, b)) }
        #[inline(always)] pub unsafe fn max_zero(v: V4, zero: V4) -> V4 { f32x4_pmax(zero, v) }
    }
    use arch::*;

    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
    #[allow(clippy::needless_range_loop, clippy::too_many_arguments)]
    unsafe fn ukernel_rx<const MR: usize, const NVEC: usize>(a_ptr: *const f32, lda: usize, b_ptr: *const f32, b_stride: usize, k: usize, c_ptr: *mut f32, c_stride: usize, accumulate: bool) {
        let mut acc = [[unsafe { splat(0.0) }; NVEC]; MR];
        if accumulate { for r in 0..MR { for v in 0..NVEC { acc[r][v] = unsafe { load(c_ptr.add(r * c_stride + v * 4)) }; } } }
        let a_rows: [*const f32; MR] = std::array::from_fn(|r| unsafe { a_ptr.add(r * lda) });
        for kk in 0..k {
            let bp = unsafe { b_ptr.add(kk * b_stride) };
            let bv: [V4; NVEC] = std::array::from_fn(|v| unsafe { load(bp.add(v * 4)) });
            for r in 0..MR {
                let av = unsafe { splat(*a_rows[r].add(kk)) };
                for v in 0..NVEC { acc[r][v] = unsafe { fma(acc[r][v], bv[v], av) }; }
            }
        }
        for r in 0..MR { for v in 0..NVEC { unsafe { store(c_ptr.add(r * c_stride + v * 4), acc[r][v]) }; } }
    }

    /// NEON `MR x (4*NVEC)` microkernel, k-unrolled by 4 with `vfmaq_laneq_f32` broadcasting one
    /// loaded A vector per row instead of four scalar splats. B is streamed one vector at a time
    /// so `4x24` uses 24 accumulators + 4 A + 1 B = 29 of the 32 NEON registers.
    #[cfg(target_arch = "aarch64")]
    #[allow(clippy::needless_range_loop, clippy::too_many_arguments)]
    unsafe fn ukernel_neon_rx<const MR: usize, const NVEC: usize>(a_ptr: *const f32, lda: usize, b_ptr: *const f32, b_stride: usize, k: usize, c_ptr: *mut f32, c_stride: usize, accumulate: bool) {
        use std::arch::aarch64::*;
        let mut acc = [[unsafe { vdupq_n_f32(0.0) }; NVEC]; MR];
        if accumulate {
            for r in 0..MR { for v in 0..NVEC { acc[r][v] = unsafe { vld1q_f32(c_ptr.add(r * c_stride + v * 4)) }; } }
        }
        let a_rows: [*const f32; MR] = std::array::from_fn(|r| unsafe { a_ptr.add(r * lda) });
        let k4 = k & !3;
        let mut kk = 0usize;
        while kk < k4 {
            let a_vec: [float32x4_t; MR] = std::array::from_fn(|r| unsafe { vld1q_f32(a_rows[r].add(kk)) });
            let bp = unsafe { b_ptr.add(kk * b_stride) };
            macro_rules! k_lane {
                ($lane:literal) => {{
                    let b_base = unsafe { bp.add($lane * b_stride) };
                    for v in 0..NVEC {
                        let bv = unsafe { vld1q_f32(b_base.add(v * 4)) };
                        for r in 0..MR {
                            acc[r][v] = unsafe { vfmaq_laneq_f32::<$lane>(acc[r][v], bv, a_vec[r]) };
                        }
                    }
                }};
            }
            k_lane!(0);
            k_lane!(1);
            k_lane!(2);
            k_lane!(3);
            kk += 4;
        }
        for kk in k4..k {
            let bp = unsafe { b_ptr.add(kk * b_stride) };
            for r in 0..MR {
                let av = unsafe { vdupq_n_f32(*a_rows[r].add(kk)) };
                for v in 0..NVEC {
                    let bv = unsafe { vld1q_f32(bp.add(v * 4)) };
                    acc[r][v] = unsafe { vfmaq_f32(acc[r][v], bv, av) };
                }
            }
        }
        for r in 0..MR { for v in 0..NVEC { unsafe { vst1q_f32(c_ptr.add(r * c_stride + v * 4), acc[r][v]) }; } }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    unsafe fn ukernel_rows<const MR: usize>(nr: usize, n_len: usize, a: *const f32, lda: usize, b: *const f32, k: usize, tile: *mut f32, accumulate: bool) {
        #[cfg(target_arch = "aarch64")]
        {
            if nr == 16 { unsafe { ukernel_neon_rx::<MR, 4>(a, lda, b, 16, k, tile, 16, accumulate) }; }
            else if n_len <= 12 { unsafe { ukernel_neon_rx::<MR, 3>(a, lda, b, 24, k, tile, 24, accumulate) }; }
            else { unsafe { ukernel_neon_rx::<MR, 6>(a, lda, b, 24, k, tile, 24, accumulate) }; }
        }
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        {
            let _ = n_len;
            for col in (0..nr).step_by(8) { unsafe { ukernel_rx::<MR, 2>(a, lda, b.add(col), nr, k, tile.add(col), nr, accumulate) }; }
        }
    }

    #[inline]
    #[allow(clippy::too_many_arguments)]
    unsafe fn ukernel_rows_dispatch(rm: usize, nr: usize, n_len: usize, a: *const f32, lda: usize, b: *const f32, k: usize, tile: *mut f32, accumulate: bool) {
        #[cfg(target_arch = "aarch64")]
        match rm {
            4 => unsafe { ukernel_rows::<4>(nr, n_len, a, lda, b, k, tile, accumulate) },
            3 => unsafe { ukernel_rows::<3>(nr, n_len, a, lda, b, k, tile, accumulate) },
            2 => unsafe { ukernel_rows::<2>(nr, n_len, a, lda, b, k, tile, accumulate) },
            _ => unsafe { ukernel_rows::<1>(nr, n_len, a, lda, b, k, tile, accumulate) },
        }
        #[cfg(not(target_arch = "aarch64"))]
        if rm == 4 { unsafe { ukernel_rows::<4>(nr, n_len, a, lda, b, k, tile, accumulate) } }
        else { for dr in 0..rm { unsafe { ukernel_rows::<1>(nr, n_len, a.add(dr * lda), lda, b, k, tile.add(dr * nr), accumulate) } } }
    }

    #[allow(clippy::too_many_arguments)]
    unsafe fn store_epilogue(tile: *const f32, nr: usize, m_len: usize, n0: usize, n_len: usize, out: *mut f32, ldc: usize, epi: Epilogue<'_>) {
        #[cfg(target_arch = "aarch64")]
        let full_vecs = n_len / 4;
        #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
        let (full_vecs, zero, is_relu) = (if matches!(epi.act, Activation::None | Activation::Relu) { n_len / 4 } else { 0 }, unsafe { splat(0.0) }, epi.act == Activation::Relu);
        for r in 0..m_len {
            let (src_row, dst_row, res_row) = (unsafe { tile.add(r * nr) }, unsafe { out.add(r * ldc + n0) }, epi.residual.map(|(p, ldr)| unsafe { p.add(r * ldr + n0) }));
            for v in 0..full_vecs {
                let off = v * 4;
                unsafe {
                    let mut val = load(src_row.add(off));
                    if let Some(bias) = epi.bias { val = add(val, load(bias.as_ptr().add(n0 + off))); }
                    if let Some(rp) = res_row { val = add(val, load(rp.add(off))); }
                    #[cfg(target_arch = "aarch64")]
                    { val = apply_act_neon(val, epi.act); }
                    #[cfg(all(target_arch = "wasm32", target_feature = "simd128"))]
                    if is_relu { val = max_zero(val, zero); }
                    if let Some(gp) = epi.gap_acc { store(gp.add(n0 + off), add(load(gp.add(n0 + off)), val)); }
                    store(dst_row.add(off), val);
                }
            }
            for l in full_vecs * 4..n_len { unsafe { store_scalar(*src_row.add(l), n0 + l, l, dst_row, res_row, epi) }; }
        }
    }

    pub(super) unsafe fn gemm_packed_multi_k(slices: &[KSlice], lda: usize, b: &PackedB, c: *mut f32, ldc: usize, m: usize, epi: Epilogue<'_>) {
        let mut tile = std::mem::MaybeUninit::<AccTile>::uninit();
        let (tile_ptr, nr, mut m0) = (tile.as_mut_ptr() as *mut f32, b.panel.nr(), 0usize);
        while m0 < m {
            let (m_blk, c_blk, epi_blk) = ((m - m0).min(MC), unsafe { c.add(m0 * ldc) }, epi.offset_rows(m0));
            for pb in 0..b.n.div_ceil(nr) {
                let (n0, n_len, mut r) = (pb * nr, (b.n - pb * nr).min(nr), 0usize);
                while r < m_blk {
                    let (rm, row, mut first) = ((m_blk - r).min(4), m0 + r, true);
                    for &KSlice { a, k_off, k_len } in slices {
                        if k_len > 0 {
                            let (a_r, bp) = (unsafe { a.add(row * lda) }, b.panel_ptr(pb, k_off));
                            unsafe { ukernel_rows_dispatch(rm, nr, n_len, a_r, lda, bp, k_len, tile_ptr, !first) };
                            first = false;
                        }
                    }
                    if first { unsafe { std::ptr::write_bytes(tile_ptr, 0, 96) }; }
                    unsafe { store_epilogue(tile_ptr, nr, rm, n0, n_len, c_blk.add(r * ldc), ldc, epi_blk.offset_rows(r)) };
                    r += rm;
                }
            }
            m0 += m_blk;
        }
    }

    /// Vectorized full-16-class online-softmax update for one CTC row on `aarch64`.
    #[cfg(target_arch = "aarch64")]
    #[allow(clippy::too_many_arguments)]
    unsafe fn ctc_update_row_16_neon(src: *const f32, i: usize, n0: usize, bias_v: [V4; 4], pm: u16, masked: bool, st: &mut CtcState) {
        use std::arch::aarch64::*;
        let (v0, v1, v2, v3) = unsafe {
            (
                vaddq_f32(vld1q_f32(src), bias_v[0]),
                vaddq_f32(vld1q_f32(src.add(4)), bias_v[1]),
                vaddq_f32(vld1q_f32(src.add(8)), bias_v[2]),
                vaddq_f32(vld1q_f32(src.add(12)), bias_v[3]),
            )
        };
        // `vmaxnmq_f32` ignores NaN lanes so a NaN cannot mask a valid logit elsewhere in the panel.
        let pm_vec = unsafe { vmaxnmq_f32(vmaxnmq_f32(v0, v1), vmaxnmq_f32(v2, v3)) };
        let panel_max = unsafe { vmaxnmvq_f32(pm_vec) };
        let (old_max, old_thresh) = (st.max[i], st.thresh[i]);
        if masked {
            let thr = if pm != 0 { st.allowed_thresh[i] } else { old_thresh };
            if panel_max <= thr || panel_max.is_nan() { return; }
            if pm != 0 && panel_max > st.allowed_max[i] {
                let mut vals = [0.0f32; 16];
                unsafe {
                    vst1q_f32(vals.as_mut_ptr(), v0);
                    vst1q_f32(vals.as_mut_ptr().add(4), v1);
                    vst1q_f32(vals.as_mut_ptr().add(8), v2);
                    vst1q_f32(vals.as_mut_ptr().add(12), v3);
                }
                let (mut a_max, mut a_arg) = (st.allowed_max[i], st.argmax[i]);
                for (l, &val) in vals.iter().enumerate() {
                    if (pm >> l) & 1 != 0 && val > a_max { (a_max, a_arg) = (val, (n0 + l) as u32); }
                }
                (st.allowed_max[i], st.argmax[i]) = (a_max, a_arg);
            }
            if panel_max > st.max[i] {
                if st.sum_exp[i] > 0.0 { st.sum_exp[i] *= (old_max - panel_max).exp(); }
                (st.max[i], st.thresh[i]) = (panel_max, panel_max - 24.0);
            }
            st.allowed_thresh[i] = st.thresh[i].min(st.allowed_max[i]);
            if panel_max > old_thresh {
                let vm = unsafe { vdupq_n_f32(st.max[i]) };
                let e = unsafe {
                    vaddq_f32(
                        vaddq_f32(exp_neon::<true>(vsubq_f32(v0, vm)), exp_neon::<true>(vsubq_f32(v1, vm))),
                        vaddq_f32(exp_neon::<true>(vsubq_f32(v2, vm)), exp_neon::<true>(vsubq_f32(v3, vm))),
                    )
                };
                st.sum_exp[i] += unsafe { vaddvq_f32(e) };
            }
        } else {
            if panel_max <= old_thresh || panel_max.is_nan() { return; }
            if panel_max > old_max {
                let mut vals = [0.0f32; 16];
                unsafe {
                    vst1q_f32(vals.as_mut_ptr(), v0);
                    vst1q_f32(vals.as_mut_ptr().add(4), v1);
                    vst1q_f32(vals.as_mut_ptr().add(8), v2);
                    vst1q_f32(vals.as_mut_ptr().add(12), v3);
                }
                // Strict equality on ascending lanes keeps the lowest-class tie-break of the scalar path.
                let mut arg = 0u32;
                for (l, &val) in vals.iter().enumerate() {
                    if val == panel_max { arg = (n0 + l) as u32; break; }
                }
                if st.sum_exp[i] > 0.0 { st.sum_exp[i] *= (old_max - panel_max).exp(); }
                (st.max[i], st.thresh[i], st.argmax[i]) = (panel_max, panel_max - 24.0, arg);
            }
            let vm = unsafe { vdupq_n_f32(st.max[i]) };
            let e = unsafe {
                vaddq_f32(
                    vaddq_f32(exp_neon::<true>(vsubq_f32(v0, vm)), exp_neon::<true>(vsubq_f32(v1, vm))),
                    vaddq_f32(exp_neon::<true>(vsubq_f32(v2, vm)), exp_neon::<true>(vsubq_f32(v3, vm))),
                )
            };
            st.sum_exp[i] += unsafe { vaddvq_f32(e) };
        }
    }

    /// Panel-outer zero-logit CTC tile for `aarch64` NEON & `wasm32` SIMD128 (streams `w_ctc` once per `MC_CTC` rows).
    #[inline(never)] #[allow(clippy::too_many_arguments)]
    pub(super) unsafe fn ctc_tile(a_ptr: *const f32, w_ctc: &PackedB, bias: &[f32], rm: usize, is_line_start: &[bool], cls_out: &mut [u32], prob_out: &mut [f32], allowed_mask: Option<&[u16]>) {
        debug_assert!(rm <= MC_CTC_MAX);
        let (c_dict, k, mut tile) = (w_ctc.n, w_ctc.k, std::mem::MaybeUninit::<AccTile>::uninit());
        let tile_ptr = tile.as_mut_ptr() as *mut f32;
        let mut st = CtcState::new();
        let Some(mask) = allowed_mask else {
            for pb in 0..c_dict.div_ceil(16) {
                let (n0, n_len, bp) = (pb * 16, (c_dict - pb * 16).min(16), w_ctc.panel_ptr(pb, 0));
                #[cfg(target_arch = "aarch64")]
                let bias_v: Option<[V4; 4]> = (n_len == 16).then(|| unsafe {
                    let p = bias.as_ptr().add(n0);
                    [load(p), load(p.add(4)), load(p.add(8)), load(p.add(12))]
                });
                let mut r = 0usize;
                while r < rm {
                    let r_len = (rm - r).min(4);
                    let a_r = unsafe { a_ptr.add(r * k) };
                    unsafe { ukernel_rows_dispatch(r_len, 16, 16, a_r, k, bp, k, tile_ptr, false) };
                    for dr in 0..r_len {
                        let i = r + dr;
                        let src = unsafe { tile_ptr.add(dr * 16) };
                        #[cfg(target_arch = "aarch64")]
                        if let Some(bv) = bias_v {
                            unsafe { ctc_update_row_16_neon(src, i, n0, bv, 0, false, &mut st) };
                            continue;
                        }
                        let row = unsafe { std::slice::from_raw_parts(src, n_len) };
                        let (mut panel_max, mut panel_arg) = (f32::NEG_INFINITY, 0u32);
                        let mut vals = [0.0f32; 16];
                        for l in 0..n_len {
                            let v = row[l] + bias[n0 + l];
                            vals[l] = v;
                            if v > panel_max { (panel_max, panel_arg) = (v, (n0 + l) as u32); }
                        }
                        if panel_max <= st.thresh[i] { continue; }
                        if panel_max > st.max[i] {
                            if st.sum_exp[i] > 0.0 { st.sum_exp[i] *= (st.max[i] - panel_max).exp(); }
                            (st.max[i], st.thresh[i], st.argmax[i]) = (panel_max, panel_max - 24.0, panel_arg);
                        }
                        let m = st.max[i];
                        let mut acc = 0.0f32;
                        for &v in &vals[..n_len] { acc += (v - m).exp(); }
                        st.sum_exp[i] += acc;
                    }
                    r += r_len;
                }
            }
            st.write_output(rm, is_line_start, cls_out, prob_out, false);
            return;
        };
        debug_assert!(mask.len() == c_dict.div_ceil(16));
        for (pb, &pm) in mask.iter().enumerate() {
            let (n0, n_len, bp) = (pb * 16, (c_dict - pb * 16).min(16), w_ctc.panel_ptr(pb, 0));
            #[cfg(target_arch = "aarch64")]
            let bias_v: Option<[V4; 4]> = (n_len == 16).then(|| unsafe {
                let p = bias.as_ptr().add(n0);
                [load(p), load(p.add(4)), load(p.add(8)), load(p.add(12))]
            });
            let mut r = 0usize;
            while r < rm {
                let r_len = (rm - r).min(4);
                let a_r = unsafe { a_ptr.add(r * k) };
                unsafe { ukernel_rows_dispatch(r_len, 16, 16, a_r, k, bp, k, tile_ptr, false) };
                for dr in 0..r_len {
                    let i = r + dr;
                    let src = unsafe { tile_ptr.add(dr * 16) };
                    #[cfg(target_arch = "aarch64")]
                    if let Some(bv) = bias_v {
                        unsafe { ctc_update_row_16_neon(src, i, n0, bv, pm, true, &mut st) };
                        continue;
                    }
                    let row = unsafe { std::slice::from_raw_parts(src, n_len) };
                    let mut panel_max = f32::NEG_INFINITY;
                    let mut vals = [0.0f32; 16];
                    for l in 0..n_len {
                        let v = row[l] + bias[n0 + l];
                        vals[l] = v;
                        if v > panel_max { panel_max = v; }
                    }
                    if pm != 0 {
                        let (mut a_max, mut a_arg) = (st.allowed_max[i], st.argmax[i]);
                        for (l, &val) in vals.iter().enumerate().take(n_len) {
                            if (pm >> l) & 1 != 0 && val > a_max { (a_max, a_arg) = (val, (n0 + l) as u32); }
                        }
                        (st.allowed_max[i], st.argmax[i]) = (a_max, a_arg);
                    }
                    if panel_max > st.thresh[i] {
                        if panel_max > st.max[i] {
                            if st.sum_exp[i] > 0.0 { st.sum_exp[i] *= (st.max[i] - panel_max).exp(); }
                            (st.max[i], st.thresh[i]) = (panel_max, panel_max - 24.0);
                        }
                        let m = st.max[i];
                        let mut acc = 0.0f32;
                        for &v in &vals[..n_len] { acc += (v - m).exp(); }
                        st.sum_exp[i] += acc;
                    }
                    st.allowed_thresh[i] = st.thresh[i].min(st.allowed_max[i]);
                }
                r += r_len;
            }
        }
        st.write_output(rm, is_line_start, cls_out, prob_out, true);
    }
}

// ---------- Zero-Logit Page-Wide Blocked CTC GEMM + Online Softmax ----------

/// Compute greedy CTC `(class, prob)` across ALL timesteps of a page in ONE page-wide GEMM:
/// processes up to `MC_CTC = 96` rows per parallel task with zero logit buffer allocation.
#[allow(clippy::too_many_arguments)]
pub(super) fn ctc_argmax_cond_softmax(
    pool: &EnginePool, hidden: &[f32], w_ctc: &PackedB, bias: &[f32], total_t: usize,
    is_line_start: &[bool], allowed_mask: Option<&[u16]>, out_classes: &mut [u32], out_probs: &mut [f32],
    scratch: &mut [ThreadScratch], cancel: &crate::CancelToken,
) {
    if total_t == 0 { return; }
    let (c_dict, nt) = (w_ctc.n, pool.num_threads());
    assert!(w_ctc.panel == PanelWidth::N16 && w_ctc.k > 0 && hidden.len() >= total_t * w_ctc.k);
    assert!(bias.len() == c_dict && is_line_start.len() == total_t && out_classes.len() == total_t && out_probs.len() == total_t);
    assert!(allowed_mask.is_none_or(|m| m.len() == c_dict.div_ceil(16)));
    let mc_ctc = if total_t >= nt * MC_CTC_MAX { MC_CTC_MAX } else { (total_t.div_ceil(nt).div_ceil(6) * 6).clamp(6, MC_CTC_MAX) };
    let (cls_addr, prob_addr) = (out_classes.as_mut_ptr() as usize, out_probs.as_mut_ptr() as usize);
    pool.par_for_with(scratch, total_t.div_ceil(mc_ctc), |sc, ti| {
        if cancel.is_cancelled() { return; }
        let (m0, rm) = (ti * mc_ctc, (total_t - ti * mc_ctc).min(mc_ctc));
        let (a_ptr, starts) = (hidden[m0 * w_ctc.k..].as_ptr(), &is_line_start[m0..m0 + rm]);
        let (cls_out, prob_out) = unsafe { (std::slice::from_raw_parts_mut((cls_addr as *mut u32).add(m0), rm), std::slice::from_raw_parts_mut((prob_addr as *mut f32).add(m0), rm)) };
        #[cfg(any(target_arch = "aarch64", all(target_arch = "wasm32", target_feature = "simd128")))]
        {
            let _ = sc;
            unsafe { simd4::ctc_tile(a_ptr, w_ctc, bias, rm, starts, cls_out, prob_out, allowed_mask) };
        }
        #[cfg(not(any(target_arch = "aarch64", all(target_arch = "wasm32", target_feature = "simd128"))))]
        {
            #[cfg(target_arch = "x86_64")]
            if has_avx2_fma() { unsafe { avx2::ctc_tile(a_ptr, w_ctc, bias, rm, starts, cls_out, prob_out, allowed_mask) }; return; }
            unsafe { ctc_tile_scalar(a_ptr, w_ctc, bias, rm, sc.buf_a.acquire(c_dict).as_mut_ptr(), starts, cls_out, prob_out, allowed_mask) };
        }
    });
}

/// Portable scalar oracle & non-SIMD fallback for CTC tile decoding (uses only a single `[C_dict]` row buffer).
#[cfg(any(test, not(any(target_arch = "aarch64", all(target_arch = "wasm32", target_feature = "simd128")))))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub(super) unsafe fn ctc_tile_scalar(
    a_ptr: *const f32, w_ctc: &PackedB, bias: &[f32], rm: usize, row_buf: *mut f32,
    is_line_start: &[bool], cls_out: &mut [u32], prob_out: &mut [f32], allowed_mask: Option<&[u16]>,
) {
    let (c_dict, k) = (w_ctc.n, w_ctc.k);
    assert!(allowed_mask.is_none_or(|m| m.len() == c_dict.div_ceil(16)));
    for r in 0..rm {
        let sl = [KSlice { a: unsafe { a_ptr.add(r * k) }, k_off: 0, k_len: k }];
        unsafe { gemm_packed_multi_k_scalar(&sl, k, w_ctc, row_buf, c_dict, 1, Epilogue::bias_act(Some(bias), Activation::None)) };
        let row = unsafe { std::slice::from_raw_parts(row_buf, c_dict) };
        let (best_c, prob) = if let Some(mask) = allowed_mask {
            let (mut max_all, mut best_allowed, mut best_c) = (f32::NEG_INFINITY, f32::NEG_INFINITY, 0usize);
            for (i, &v) in row.iter().enumerate() {
                if v > max_all { max_all = v; }
                if (mask[i / 16] >> (i % 16)) & 1 != 0 && v > best_allowed { (best_allowed, best_c) = (v, i); }
            }
            let prob = if best_allowed.is_finite() && max_all.is_finite() {
                let sum = row.iter().map(|&v| (v - max_all).exp()).sum::<f32>();
                if sum > 0.0 { (best_allowed - max_all).exp() / sum } else { 0.0 }
            } else {
                0.0
            };
            (best_c, prob)
        } else {
            let (best_c, best_v) = row.iter().enumerate().fold((0usize, f32::NEG_INFINITY), |a, (i, &v)| if v > a.1 { (i, v) } else { a });
            let prob = 1.0 / row.iter().map(|&v| (v - best_v).exp()).sum::<f32>();
            (best_c, prob)
        };
        cls_out[r] = best_c as u32;
        prob_out[r] = if best_c != 0 && (r == 0 || is_line_start[r] || best_c as u32 != cls_out[r - 1]) { prob } else { 0.0 };
    }
}
