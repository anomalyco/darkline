//! Draws a [`RenderTarget`](crate::RenderTarget)'s texture into a render pass the host
//! owns, cut to a rounded rectangle (Rune's pass is the host's; a 3D scene cannot add
//! its own pass inside it).
//!
//! The source is `Rgba8Unorm` and already display-encoded, so a non-sRGB surface takes
//! the bytes as they are and an sRGB surface gets them linearised first
//! ([`Presenter::prepare_for`] decides from the pass's format). The output is
//! premultiplied, which is what the host's premultiplied blend and the page presenter
//! both expect.

use std::collections::HashMap;
use wgpu::util::DeviceExt;

const SHADER: &str = include_str!("blit.wgsl");

/// Uniform stride; dynamic offsets are 256-byte aligned.
const STRIDE: u64 = 256;
/// A draw's uniform: five `vec4`s.
const UNIFORM_SIZE: u64 = 80;

/// The rounded rectangle a draw is cut to, in pixels of the pass's target: `rect` as
/// `[x0, y0, x1, y1]`, `radii` top left, top right, bottom right, bottom left.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clip {
    /// The rectangle.
    pub rect: [f32; 4],
    /// The four corner radii.
    pub radii: [f32; 4],
}

impl Clip {
    /// No cut.
    pub const NONE: Clip = Clip {
        rect: [-1.0e7, -1.0e7, 1.0e7, 1.0e7],
        radii: [0.0; 4],
    };
}

/// Draws rectangles of one rendered texture into a host pass.
pub struct Presenter {
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    uniforms: Option<(wgpu::Buffer, usize)>,
    bind: Option<wgpu::BindGroup>,
}

impl Presenter {
    /// Build the shader, layout and a uniform buffer sized for one draw.
    pub fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("render-3d present"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: true,
                        min_binding_size: wgpu::BufferSize::new(UNIFORM_SIZE),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: false },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("render-3d present"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("render-3d present"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        Self {
            layout,
            pipeline_layout,
            shader,
            pipelines: HashMap::new(),
            uniforms: None,
            bind: None,
        }
    }

    /// Whether a pass target of `format` needs linear light: an sRGB surface decodes
    /// on write, so the presenter encodes for it; any other format takes the encoded
    /// bytes unchanged.
    pub fn needs_linear(format: wgpu::TextureFormat) -> bool {
        format.is_srgb()
    }

    /// Set up the next draws: `src` is the rendered texture; `rects` are where each
    /// draw lands, in pixels of the pass's `target`, each with the rounded rectangle
    /// it is cut to; `origin` is `src`'s offset in the target's pixels; `linear`
    /// encodes to linear light (see [`Self::needs_linear`]).
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        src: &wgpu::TextureView,
        rects: &[([f32; 4], Clip)],
        target: (u32, u32),
        origin: [f32; 2],
        linear: bool,
    ) {
        let n = rects.len().max(1);
        let mut data = vec![0u8; n * STRIDE as usize];
        for (i, (rect, clip)) in rects.iter().enumerate() {
            let (c, k) = (clip.rect, clip.radii);
            let uniform: [f32; 20] = [
                rect[0],
                rect[1],
                rect[2],
                rect[3],
                target.0 as f32,
                target.1 as f32,
                origin[0],
                origin[1],
                if linear { 1.0 } else { 0.0 },
                0.0,
                0.0,
                0.0,
                c[0],
                c[1],
                c[2],
                c[3],
                k[0],
                k[1],
                k[2],
                k[3],
            ];
            let at = i * STRIDE as usize;
            data[at..at + UNIFORM_SIZE as usize].copy_from_slice(bytemuck::cast_slice(&uniform));
        }
        match &self.uniforms {
            Some((buffer, capacity)) if *capacity >= n => queue.write_buffer(buffer, 0, &data),
            _ => {
                let buffer = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("render-3d present"),
                    contents: &data,
                    usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                });
                self.uniforms = Some((buffer, n));
            }
        }
        let (buffer, _) = self.uniforms.as_ref().expect("just created");
        self.bind = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("render-3d present"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer,
                        offset: 0,
                        size: wgpu::BufferSize::new(UNIFORM_SIZE),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(src),
                },
            ],
        }));
    }

    /// The same as [`Self::prepare`], taking the pass target's format so the
    /// linear/sRGB decision cannot be made the wrong way round.
    #[allow(clippy::too_many_arguments)]
    pub fn prepare_for(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        src: &wgpu::TextureView,
        rects: &[([f32; 4], Clip)],
        target: (u32, u32),
        origin: [f32; 2],
        format: wgpu::TextureFormat,
    ) {
        self.prepare(
            device,
            queue,
            src,
            rects,
            target,
            origin,
            Self::needs_linear(format),
        );
    }

    /// Draw prepared rectangle `i` into `pass` (whose target has `format`).
    pub fn draw(
        &mut self,
        device: &wgpu::Device,
        pass: &mut wgpu::RenderPass<'_>,
        format: wgpu::TextureFormat,
        i: usize,
    ) {
        let Some(bind) = &self.bind else {
            return;
        };
        let layout = &self.pipeline_layout;
        let shader = &self.shader;
        let pipeline = self.pipelines.entry(format).or_insert_with(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("render-3d present"),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleStrip,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[(i as u64 * STRIDE) as u32]);
        pass.draw(0..4, 0..1);
    }
}
