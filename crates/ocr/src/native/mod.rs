//! Native NHWC pure-Rust fused SIMD + inline ASM inference engine for PP-OCRv6 models.
//! Unrecognized ONNX graphs transparently fall back to `rten`.

mod blocks;
mod conv;
mod det;
mod gemm;
mod math;
mod onnx;
mod pool;
mod rec;

#[cfg(test)]
mod checkasm;

pub(crate) use det::{try_load_det, DetArena, DetSize, NativeDetModel};
pub(crate) use pool::{par_or_single, physical_cores, EnginePool};
pub(crate) use rec::{try_load_rec, NativeRecModel, RecArena, RecBatchPlan};
