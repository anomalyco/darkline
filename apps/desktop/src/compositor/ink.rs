//! Live ink on Rune's GPU pass.
//!
//! The ink renderer draws the pad-resolution preview into its own target each frame the signing dialog
//! is on screen; this blits it into the slot's pass, straight-alpha safe and in the pass's
//! colour encoding. On save it also renders the settled 1792x640 frame in its own submission
//! and hands that texture to the readback worker for a separate copy.

use crate::app::App;
use crate::edit::sign::graph::{self as sign, MARK_INK};
use reader_plugin_gpu::Renderer;
use rune::render::{CLIP_WGSL, EffectSite};
use rune::wgpu;
use std::collections::HashMap;

const EXPORT: [u32; 2] = [1792, 640];
const MARK_MASK: u32 = 0xFFFF_0000;
const UNIFORM_SIZE: u64 = 80;
const UNIFORM_STRIDE: u64 = 256;
const UNIFORM_SLOTS: u64 = 16;

/// The effect tag is a mark, optionally carrying low-bit identity like the page and 3D slots.
pub(super) fn is_ink_mark(mark: u32) -> bool {
    (mark & MARK_MASK) == (MARK_INK & MARK_MASK)
}

const SHADER: &str = r#"
struct InkBlit {
    rect: vec4<f32>,
    dst: vec4<f32>,
    clip: vec4<f32>,
    fade: vec4<u32>,
    flags: vec4<f32>,
};

@group(0) @binding(0) var<uniform> ink_blit: InkBlit;
@group(0) @binding(1) var ink_src: texture_2d<f32>;

@vertex
fn vs_ink(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let c = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let p = mix(ink_blit.rect.xy, ink_blit.rect.zw, c);
    return vec4<f32>(
        p.x / max(ink_blit.dst.x, 1.0) * 2.0 - 1.0,
        1.0 - p.y / max(ink_blit.dst.y, 1.0) * 2.0,
        0.0,
        1.0,
    );
}

fn ink_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(
        pow((c + vec3<f32>(0.055)) / vec3<f32>(1.055), vec3<f32>(2.4)),
        c / vec3<f32>(12.92),
        c <= vec3<f32>(0.04045),
    );
}

fn ink_to_srgb(c: vec3<f32>) -> vec3<f32> {
    return select(
        vec3<f32>(1.055) * pow(c, vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055),
        c * vec3<f32>(12.92),
        c <= vec3<f32>(0.0031308),
    );
}

// One straight RGBA sRGB texel as premultiplied linear colour and alpha.
fn ink_texel(xy: vec2<i32>, dim: vec2<i32>) -> vec4<f32> {
    let c = textureLoad(ink_src, clamp(xy, vec2<i32>(0), dim - vec2<i32>(1)), 0);
    let a = clamp(c.a, 0.0, 1.0);
    let rgb = ink_to_linear(clamp(c.rgb, vec3<f32>(0.0), vec3<f32>(1.0)));
    return vec4<f32>(rgb * a, a);
}

@fragment
fn fs_ink(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dim_i = vec2<i32>(textureDimensions(ink_src));
    let dim = vec2<f32>(dim_i);
    let size = max(ink_blit.rect.zw - ink_blit.rect.xy, vec2<f32>(1.0));
    let p = (pos.xy - ink_blit.rect.xy) / size * dim - vec2<f32>(0.5);
    let base = vec2<i32>(floor(p));
    let f = fract(p);
    // Filter premultiplied texels so transparent RGB never darkens an edge.
    let top = mix(ink_texel(base, dim_i), ink_texel(base + vec2<i32>(1, 0), dim_i), f.x);
    let bottom = mix(ink_texel(base + vec2<i32>(0, 1), dim_i), ink_texel(base + vec2<i32>(1, 1), dim_i), f.x);
    let pm = mix(top, bottom, f.y);
    let a = clamp(pm.a, 0.0, 1.0);
    var rgb = pm.rgb;
    // srgb_blend targets hold encoded premultiplied values; linear targets take linear light.
    if (ink_blit.flags.x > 0.5) {
        let straight = select(rgb / max(a, 1e-5), vec3<f32>(0.0), a <= 1e-5);
        rgb = ink_to_srgb(clamp(straight, vec3<f32>(0.0), vec3<f32>(1.0))) * a;
    }
    let cover = clip_alpha(pos.xy, ink_blit.clip, ink_blit.fade) * ink_blit.flags.y;
    return vec4<f32>(rgb * cover, a * cover);
}
"#;

/// Draws the preview texture into Rune's pass, premultiplied, in the pass's encoding.
struct Blitter {
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    shader: wgpu::ShaderModule,
    pipelines: HashMap<(wgpu::TextureFormat, bool), wgpu::RenderPipeline>,
    uniform: wgpu::Buffer,
    next_slot: u64,
}

impl Blitter {
    fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("ink blit"),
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
            label: Some("ink blit"),
            bind_group_layouts: &[Some(&layout)],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("ink blit"),
            source: wgpu::ShaderSource::Wgsl(format!("{CLIP_WGSL}\n{SHADER}").into()),
        });
        let uniform = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("ink blit"),
            size: UNIFORM_STRIDE * UNIFORM_SLOTS,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        Self {
            layout,
            pipeline_layout,
            shader,
            pipelines: HashMap::new(),
            uniform,
            next_slot: 0,
        }
    }

    fn begin_frame(&mut self) {
        self.next_slot = 0;
    }

    fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'_>,
        src: &wgpu::TextureView,
        site: &EffectSite<'_>,
    ) -> bool {
        let (ox, oy) = (site.origin[0], site.origin[1]);
        let r = site.instance.rect;
        let rect = [r[0] - ox, r[1] - oy, r[0] + r[2] - ox, r[1] + r[3] - oy];
        if rect[2] <= rect[0] || rect[3] <= rect[1] {
            return false;
        }
        let c = site.instance.clip;
        let clip = [c[0] - ox, c[1] - oy, c[2] - ox, c[3] - oy];
        let encoded: f32 = if site.srgb_blend { 1.0 } else { 0.0 };
        let opacity = if site.opacity.is_finite() {
            site.opacity.clamp(0.0, 1.0)
        } else {
            0.0
        };
        let [r0, r1, r2, r3] = rect;
        let [d0, d1] = [site.size[0] as f32, site.size[1] as f32];
        let [c0, c1, c2, c3] = clip;
        let [f0, f1, f2, f3] = site.instance.fade;
        let zero = 0.0f32.to_bits();
        let words: [u32; 20] = [
            r0.to_bits(),
            r1.to_bits(),
            r2.to_bits(),
            r3.to_bits(),
            d0.to_bits(),
            d1.to_bits(),
            zero,
            zero,
            c0.to_bits(),
            c1.to_bits(),
            c2.to_bits(),
            c3.to_bits(),
            f0,
            f1,
            f2,
            f3,
            encoded.to_bits(),
            opacity.to_bits(),
            zero,
            zero,
        ];
        let mut bytes = [0u8; UNIFORM_SIZE as usize];
        for (slot, word) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(words) {
            slot.copy_from_slice(&word.to_le_bytes());
        }
        let offset = self.next_slot * UNIFORM_STRIDE;
        self.next_slot = (self.next_slot + 1) % UNIFORM_SLOTS;
        queue.write_buffer(&self.uniform, offset, &bytes);
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("ink blit"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: &self.uniform,
                        offset: 0,
                        size: wgpu::BufferSize::new(UNIFORM_SIZE),
                    }),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(src),
                },
            ],
        });
        let format = site.format;
        let srgb = site.srgb_blend;
        let layout = &self.pipeline_layout;
        let shader = &self.shader;
        let pipeline = self.pipelines.entry((format, srgb)).or_insert_with(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("ink blit"),
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: shader,
                    entry_point: Some("vs_ink"),
                    compilation_options: Default::default(),
                    buffers: &[],
                },
                fragment: Some(wgpu::FragmentState {
                    module: shader,
                    entry_point: Some("fs_ink"),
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
        pass.set_bind_group(0, &bind, &[offset as u32]);
        pass.draw(0..4, 0..1);
        true
    }
}

/// Device-bound ink resources: dropped whole on release_gpu or a device change.
#[derive(Default)]
pub(super) struct Ink {
    preview: Option<Renderer>,
    graph: Option<&'static reader_plugin_gpu::Graph>,
    unit: u32,
    blit: Option<Blitter>,
    /// This frame's preview texture, sampled by the slot draw.
    source: Option<wgpu::TextureView>,
}

impl Ink {
    pub(super) fn release(&mut self) {
        self.preview = None;
        self.graph = None;
        self.blit = None;
        self.source = None;
    }

    /// Encode this frame's preview (and the settled export when saving) before Rune's pass.
    /// A present slot may reuse the settled texture between UI frames.
    pub(super) fn prepare(&mut self, f: &mut rune::Frame<'_, App>) -> Option<super::Overlay> {
        let Some(graph) = sign::active(&f.rt.state) else {
            self.release();
            return None;
        };
        if self.graph.is_none_or(|previous| !std::ptr::eq(graph, previous)) {
            self.release();
            self.graph = Some(graph);
        }
        let slot = f.rt.instances.iter().find(|i| {
            i.params[1] == rune::render::KIND_EFFECT
                && is_ink_mark(i.border[0] as u32 | ((i.border[1] as u32) << 16))
        })?;
        // Match the physical slot. A 1x pad otherwise shades four times as
        // many pixels as it presents. Keep an exact 14:5 aspect at fractional DPI.
        let unit = (slot.rect[2] / 14.).round().clamp(32., 64.) as u32;
        let (device, queue) = (f.device, f.queue);
        let blit = self.blit.get_or_insert_with(|| Blitter::new(device));
        blit.begin_frame();
        if self.source.is_some() && self.unit == unit && sign::ink_cached(&f.rt.state) {
            return Some(super::Overlay {
                draws: true,
                fresh: false,
            });
        }
        let (data, save) = sign::prepare_ink(&f.rt.state)?;
        let frame = data.frame();
        self.unit = unit;
        let renderer = self.preview.get_or_insert_with(|| Renderer::new(device, graph));
        let texture = if save {
            // Present the exported frame itself. A separate submission lets the
            // copy proceed before Rune submits the pass that samples the texture.
            let mut encoder = device.create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("ink export"),
            });
            let texture =
                renderer.render(device, queue, &mut encoder, &frame, EXPORT[0], EXPORT[1]);
            queue.submit([encoder.finish()]);
            reader_plugin_gpu::readback::capture(
                device,
                queue,
                texture,
                sign::finish_ink(&f.rt.state),
            );
            texture
        } else {
            renderer.render(device, queue, &mut *f.encoder, &frame, 14 * unit, 5 * unit)
        };
        self.source = Some(texture.create_view(&wgpu::TextureViewDescriptor::default()));
        Some(super::Overlay {
            draws: true,
            fresh: true,
        })
    }

    pub(super) fn draw(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        pass: &mut wgpu::RenderPass<'_>,
        site: &EffectSite<'_>,
    ) -> bool {
        if !is_ink_mark(site.mark) {
            return false;
        }
        let (Some(source), Some(blit)) = (self.source.as_ref(), self.blit.as_mut()) else {
            return false;
        };
        blit.draw(device, queue, pass, source, site)
    }
}
