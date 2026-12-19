//! `reader-ink-gpu`: the GPU rasteriser for animated ink frames.
//!
//! A frame is deposited as capsules into an `Rgba8Unorm` heightfield with max blending, then a
//! fullscreen pass samples that field and runs the selected material. The output is straight
//! RGBA sRGB in `Rgba8Unorm`: the bytes can be copied for export, uploaded as a texture, or
//! blitted by the host. No feature beyond `wgpu::Features::empty()` is used. The WebGL2 adapter translates the same shaders.

pub mod readback;

use bytemuck::{Pod, Zeroable};
use reader_ink::{Frame, Material};

const LOGICAL_W: f32 = 448.0;
const FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const SEGMENT_STRIDE: u64 = 32;
const CLEAR: wgpu::Color = wgpu::Color {
    r: 0.0,
    g: 0.0,
    b: 0.0,
    a: 0.0,
};

/// Field, material entries and shared helpers, concatenated into one module so every material
/// sees the same `field`, `noise`, `hash` and `pixel`.
const PRESENT_WGSL: &str = concat!(
    include_str!("field.wgsl"),
    "\n",
    include_str!("blood.wgsl"),
    "\n",
    include_str!("watercolor.wgsl"),
    "\n",
    include_str!("fountain.wgsl"),
    "\n",
    include_str!("ballpoint.wgsl"),
    "\n",
    include_str!("present.wgsl"),
);

/// Per-instance segment, matching `reader_ink::Segment`: `a` and `b` are `[x, y, radius, fresh]`.
const SEGMENT_ATTRIBUTES: [wgpu::VertexAttribute; 2] =
    wgpu::vertex_attr_array![0 => Float32x4, 1 => Float32x4];
const SEGMENTS: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: SEGMENT_STRIDE,
    step_mode: wgpu::VertexStepMode::Instance,
    attributes: &SEGMENT_ATTRIBUTES,
};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct DepositParams {
    /// x: logical size of one output pixel; the rest pads the `vec4f`.
    pixel: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct ViewParams {
    /// x: pixel footprint, yz: pad-space grain offset for this take.
    pixel: [f32; 4],
    /// Straight sRGB ink colour, alpha unused.
    color: [f32; 4],
}

struct Surface {
    width: u32,
    height: u32,
    texture: wgpu::Texture,
    view: wgpu::TextureView,
}

/// Builds ink frames on a wgpu device. Holds the pipelines, cached targets and the segment
/// buffer; a frame of the same size reuses every allocation.
pub struct Renderer {
    view_layout: wgpu::BindGroupLayout,
    deposit_pipeline: wgpu::RenderPipeline,
    pipelines: [wgpu::RenderPipeline; 4],
    deposit_params: wgpu::Buffer,
    view_params: wgpu::Buffer,
    deposit_bind: wgpu::BindGroup,
    sampler: wgpu::Sampler,
    instances: wgpu::Buffer,
    instances_cap: usize,
    /// Heightfield target and the bind group that samples it and `view_params`.
    field: Option<(Surface, wgpu::BindGroup)>,
    out: Option<Surface>,
}

impl Renderer {
    pub fn new(device: &wgpu::Device) -> Self {
        let deposit_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ink deposit"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: wgpu::BufferSize::new(16),
                },
                count: None,
            }],
        });
        let view_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ink view"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: wgpu::BufferSize::new(32),
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });

        let deposit_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("ink deposit"),
                bind_group_layouts: &[Some(&deposit_layout)],
                immediate_size: 0,
            });
        let view_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("ink view"),
            bind_group_layouts: &[Some(&view_layout)],
            immediate_size: 0,
        });

        let deposit_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ink deposit"),
            source: wgpu::ShaderSource::Wgsl(include_str!("deposit.wgsl").into()),
        });
        let present_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ink present"),
            source: wgpu::ShaderSource::Wgsl(PRESENT_WGSL.into()),
        });

        let blend = wgpu::BlendComponent {
            src_factor: wgpu::BlendFactor::One,
            dst_factor: wgpu::BlendFactor::One,
            operation: wgpu::BlendOperation::Max,
        };
        let deposit_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("ink deposit"),
            layout: Some(&deposit_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &deposit_shader,
                entry_point: Some("vs_deposit"),
                compilation_options: Default::default(),
                buffers: &[Some(SEGMENTS)],
            },
            fragment: Some(wgpu::FragmentState {
                module: &deposit_shader,
                entry_point: Some("fs_deposit"),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: FORMAT,
                    blend: Some(wgpu::BlendState {
                        color: blend,
                        alpha: blend,
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleStrip,
                cull_mode: None,
                ..Default::default()
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview_mask: None,
            cache: None,
        });

        let pipeline = |entry: &'static str| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some(entry),
                layout: Some(&view_pipeline_layout),
                vertex: wgpu::VertexState {
                    module: &present_shader,
                    entry_point: Some("vs_present"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &present_shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format: FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    cull_mode: None,
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: wgpu::MultisampleState::default(),
                multiview_mask: None,
                cache: None,
            })
        };
        let pipelines = [
            pipeline("fs_blood"),
            pipeline("fs_watercolor"),
            pipeline("fs_fountain"),
            pipeline("fs_ballpoint"),
        ];

        let uniform = |label: &'static str, size: u64| {
            device.create_buffer(&wgpu::BufferDescriptor {
                label: Some(label),
                size,
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            })
        };
        let deposit_params = uniform("ink deposit params", 16);
        let view_params = uniform("ink view params", 32);
        let deposit_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ink deposit"),
            layout: &deposit_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: deposit_params.as_entire_binding(),
            }],
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("ink field"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            lod_min_clamp: 0.0,
            lod_max_clamp: 0.0,
            compare: None,
            anisotropy_clamp: 1,
            border_color: None,
        });
        let instances = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ink segments"),
            size: 256 * SEGMENT_STRIDE,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        Self {
            view_layout,
            deposit_pipeline,
            pipelines,
            deposit_params,
            view_params,
            deposit_bind,
            sampler,
            instances,
            instances_cap: 256,
            field: None,
            out: None,
        }
    }

    /// Encode one frame at `width` x `height` into a fresh or reused `Rgba8Unorm` texture.
    /// The returned texture has `TEXTURE_BINDING` and `COPY_SRC`; its texels are straight RGBA
    /// sRGB. The texture stays valid until the next call at a different size.
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &Frame,
        width: u32,
        height: u32,
    ) -> &wgpu::Texture {
        self.encode(device, queue, encoder, frame, [width, height], None);
        &self.out.as_ref().expect("ink output allocated").texture
    }

    /// Paint directly into a transparent premultiplied browser surface.
    pub fn present(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        frame: &Frame,
        view: &wgpu::TextureView,
        size: [u32; 2],
    ) {
        let mut encoder = device.create_command_encoder(&Default::default());
        self.encode(device, queue, &mut encoder, frame, size, Some(view));
        queue.submit([encoder.finish()]);
    }

    fn encode(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        frame: &Frame,
        size: [u32; 2],
        target: Option<&wgpu::TextureView>,
    ) {
        let [w, h] = size.map(|n| n.max(1));
        let pixel = LOGICAL_W / w as f32;
        let deposit = DepositParams {
            pixel: [pixel, 0.0, 0.0, 0.0],
        };
        let view = ViewParams {
            pixel: [
                pixel,
                (frame.seed & 255) as f32,
                ((frame.seed >> 8) & 255) as f32,
                u8::from(target.is_some()) as f32,
            ],
            color: [frame.color[0], frame.color[1], frame.color[2], 1.0],
        };
        queue.write_buffer(&self.deposit_params, 0, bytemuck::bytes_of(&deposit));
        queue.write_buffer(&self.view_params, 0, bytemuck::bytes_of(&view));

        let extent = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let stale = |surface: Option<&Surface>| {
            surface
                .as_ref()
                .is_none_or(|s| s.width != w || s.height != h)
        };

        if stale(self.field.as_ref().map(|(surface, _)| surface)) {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("ink field"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            });
            let field_view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("ink view"),
                layout: &self.view_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: self.view_params.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&field_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&self.sampler),
                    },
                ],
            });
            self.field = Some((
                Surface {
                    width: w,
                    height: h,
                    texture,
                    view: field_view,
                },
                bind,
            ));
        }
        if target.is_none() && stale(self.out.as_ref()) {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("ink output"),
                size: extent,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                    | wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::COPY_SRC,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            self.out = Some(Surface {
                width: w,
                height: h,
                texture,
                view,
            });
        }

        let segments = &frame.segments;
        let count = segments.len();
        if count > self.instances_cap {
            let cap = count.next_power_of_two();
            self.instances = device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("ink segments"),
                size: (cap as u64) * SEGMENT_STRIDE,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.instances_cap = cap;
        }
        if count > 0 {
            let bytes: &[u8] = bytemuck::cast_slice(segments);
            queue.write_buffer(&self.instances, 0, bytes);
        }

        let (field, field_bind) = self.field.as_ref().expect("ink field target allocated");
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ink deposit"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &field.view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(CLEAR),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            if count > 0 {
                pass.set_pipeline(&self.deposit_pipeline);
                pass.set_bind_group(0, &self.deposit_bind, &[]);
                pass.set_vertex_buffer(0, self.instances.slice(..));
                pass.draw(0..4, 0..count as u32);
            }
        }

        let pipeline = match frame.material {
            Material::Blood => &self.pipelines[0],
            Material::Watercolor => &self.pipelines[1],
            Material::Fountain => &self.pipelines[2],
            Material::Ballpoint => &self.pipelines[3],
        };
        let view = target.unwrap_or_else(|| &self.out.as_ref().expect("ink output allocated").view);
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("ink present"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view,
                    depth_slice: None,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(CLEAR),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // The clear still covers the whole pad, including the previous
            // keystroke. Shade only the wet footprint plus shadow/bleed taps.
            if count != 0 {
                let mut left = f32::INFINITY;
                let mut top = f32::INFINITY;
                let mut right = f32::NEG_INFINITY;
                let mut bottom = f32::NEG_INFINITY;
                for [x, y, r, _] in segments.iter().flat_map(|s| [s.a, s.b]) {
                    left = left.min(x - r);
                    top = top.min(y - r);
                    right = right.max(x + r);
                    bottom = bottom.max(y + r);
                }
                let pad = 2. + 2. * pixel;
                let x0 = (((left - pad) / pixel) as u32).min(w);
                let y0 = (((top - pad) / pixel) as u32).min(h);
                let x1 = (((right + pad) / pixel).ceil() as u32).min(w);
                let y1 = (((bottom + pad) / pixel).ceil() as u32).min(h);
                if x1 > x0 && y1 > y0 {
                    pass.set_scissor_rect(x0, y0, x1 - x0, y1 - y0);
                    pass.set_pipeline(pipeline);
                    pass.set_bind_group(0, field_bind, &[]);
                    pass.draw(0..3, 0..1);
                }
            }
        }
    }
}
