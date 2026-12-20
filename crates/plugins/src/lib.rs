//! Local tools are reducers, not extensions of the document's JavaScript world. An embedder
//! grants a particular package capabilities, supplies a bounded snapshot and paints a retained
//! response. There is no handle back to the embedder, the document or the window's GPU device.
#![forbid(unsafe_code)]

mod manifest;
mod protocol;
mod reference;

pub use manifest::*;
pub use protocol::*;
pub use reference::{bundled, handwriting_tables, is_bundled, page_lens};

#[cfg(feature = "engine")]
mod canvas;
#[cfg(feature = "engine")]
mod engine;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
mod gpu;
#[cfg(all(feature = "gpu", not(target_arch = "wasm32")))]
pub use gpu::retire_gpu_workers;
#[cfg(feature = "engine")]
mod shader;
#[cfg(feature = "engine")]
pub use engine::Engine;

#[cfg(all(feature = "engine", not(target_arch = "wasm32")))]
mod native;
#[cfg(target_arch = "wasm32")]
mod web;

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
mod instance;
#[cfg(any(feature = "engine", target_arch = "wasm32"))]
pub use instance::Instance;

#[derive(Debug, Clone, Copy, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum Fault {
    Package,
    Denied,
    Limit,
    Script,
    Shader,
    Protocol,
    Unavailable,
}

impl std::fmt::Display for Fault {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{self:?}")
    }
}

impl std::error::Error for Fault {}

#[cfg(any(feature = "engine", target_arch = "wasm32"))]
pub fn authorize(package: &Package, grants: &[Capability]) -> Result<(), Fault> {
    package.validate()?;
    let requested = &package.manifest.capabilities;
    if grants.len() != requested.len() || requested.iter().any(|c| !grants.contains(c)) {
        return Err(Fault::Denied);
    }
    Ok(())
}
