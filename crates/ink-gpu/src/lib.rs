//! The handwriting package's registration and adapter to the host's two-pass ABI.
//! The drawing and its wetness simulation own the packed endpoint stream.
use reader_ink::Frame;
pub use reader_plugin_gpu::readback;

pub static GRAPH: reader_plugin_gpu::Graph = reader_plugin_gpu::Graph {
    deposit: include_str!("../../plugins/examples/handwriting/deposit.wgsl"),
    material: include_str!("../../plugins/examples/handwriting/material.wgsl"),
    entries: &["fs_blood", "fs_watercolor", "fs_fountain", "fs_ballpoint"],
};

pub fn bind(frame: &Frame, clock: [f32; 3]) -> reader_plugin_gpu::Frame<'_> {
    reader_plugin_gpu::Frame {
        segments: bytemuck::cast_slice(&frame.segments),
        material: frame.material as usize,
        seed: frame.seed,
        color: frame.color,
        clock,
    }
}

// Browser and headless callers drive the same graph as the window compositor.
pub struct Renderer(reader_plugin_gpu::Renderer);

impl std::ops::Deref for Renderer {
    type Target = reader_plugin_gpu::Renderer;
    fn deref(&self) -> &Self::Target {
        &self.0
    }
}

impl Renderer {
    pub fn new(device: &wgpu::Device) -> Self {
        Self(reader_plugin_gpu::Renderer::new(device, &GRAPH))
    }

    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &Frame,
        width: u32,
        height: u32,
    ) -> &wgpu::Texture {
        self.0
            .render(device, queue, encoder, &bind(frame, [0.; 3]), width, height)
    }

    pub fn present(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &Frame,
        view: &wgpu::TextureView,
        size: [u32; 2],
    ) {
        self.0
            .present(device, queue, &bind(frame, [0.; 3]), view, size);
    }
}
