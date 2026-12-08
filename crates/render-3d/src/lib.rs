//! The 3D viewport renderer: one `wgpu` device's pipelines for a `reader-3d` scene,
//! drawn offscreen so the host composites it wherever it likes.
//!
//! The renderer is written for Rune's `Compositor<App>` on desktop (Metal, Vulkan,
//! DX12) and in the browser (`wasm32` WebGPU, and WebGL2 through the same wgpu GL
//! backend): it needs [`REQUIRED_FEATURES`], which is no optional feature at all.
//!
//! Three rules shape the API:
//!
//! * No device, no queue, no surface is ever stored. Every call takes them by
//!   reference, so a lost D3D12 device takes its pipelines and buffers with it and
//!   the replacement device rebuilds from nothing (the compositor's `release_gpu`).
//! * The target is offscreen. Rune's own pass has no depth attachment and no
//!   resolve (`draw_target_range_with`), so the scene renders into a [`RenderTarget`]
//!   inside the host's encoder and the host blits the result with a [`Presenter`].
//! * Every GPU allocation is reachable from [`RenderTarget::bytes`] and
//!   [`GpuScene::bytes`], so a viewport's memory is bounded and visible.
//!
//! ```text
//! let mut renderer = Renderer3D::new(&device, 4);      // pipelines, layouts, sampler
//! let mut gpu = renderer.upload_scene(&device, &queue, &scene);  // once per activation
//! let mut target = RenderTarget::new(&device, width, height, renderer.samples());
//! renderer.render(&device, &queue, &mut encoder, &mut target, &mut gpu, &mut viewer);
//! presenter.prepare_for(&device, &queue, target.view(), &[..], size, origin, format);
//! presenter.draw(&device, &mut pass, format, 0);       // inside the host's pass
//! ```

#![forbid(unsafe_code)]

pub mod present;
mod renderer;
mod scene;
mod target;
mod uniforms;

/// The scene IR this renders (re-exported so a host needs one import).
pub use reader_3d;

pub use present::{Clip, Presenter};
pub use renderer::{REQUIRED_FEATURES, Renderer3D, VERTEX_ATTRIBUTES, VERTEX_STRIDE};
pub use scene::GpuScene;
pub use target::RenderTarget;
pub use uniforms::{
    DRAW_SIZE, DRAW_STRIDE, DrawUniforms, FRAME_SIZE, FrameUniforms, GpuLight, Style,
};
