//! The device-bound half: pipelines, layouts, the sampler and the render loop.

use reader_3d::{LightingScheme, Material, RenderMode, Topology, Viewer3D};

use crate::scene::{BOX_EDGE_COUNT, BOX_FACE_COUNT, GpuScene};
use crate::target::{RenderTarget, clamp_samples};
use crate::uniforms::{DRAW_SIZE, DRAW_STRIDE, DrawUniforms, FrameUniforms, Style};

/// What the renderer needs from a device: no optional feature at all. Every backend
/// this ships on (Metal, Vulkan, DX12, WebGPU, WebGL2) supports that, and a browser
/// cannot be asked for more anyway (`Compositor::features` is the same empty set).
pub const REQUIRED_FEATURES: wgpu::Features = wgpu::Features::empty();

/// Bytes per vertex: `reader-3d`'s `Vertex3D`, 36 with no padding.
pub const VERTEX_STRIDE: u64 = 36;

/// `Vertex3D`'s four attributes.
pub const VERTEX_ATTRIBUTES: [wgpu::VertexAttribute; 4] =
    wgpu::vertex_attr_array![0 => Float32x3, 1 => Float32x3, 2 => Float32x2, 3 => Unorm8x4];

const VERTEX_LAYOUT: wgpu::VertexBufferLayout<'static> = wgpu::VertexBufferLayout {
    array_stride: VERTEX_STRIDE,
    step_mode: wgpu::VertexStepMode::Vertex,
    attributes: &VERTEX_ATTRIBUTES,
};

/// The depth nudge outlines get, in clip-space z per `w`: about one 24-bit depth step
/// at a 1:1000 near/far ratio, enough to keep a wire off the face it traces.
const OUTLINE_BIAS: f32 = 1.0e-4;

/// `ShadedIllustration` lifts the shaded colour by this much, the mode's whole point.
const ILLUSTRATION_LIFT: f32 = 0.35;

/// Which pipeline a draw uses. The five come from two shader entry points.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Pipeline {
    /// Depth write, no blend.
    Opaque,
    /// Depth test, no depth write, premultiplied blend.
    Transparent,
    /// Depth only, for `HiddenWireframe`'s hidden-line removal.
    DepthOnly,
    /// Line list over the depth buffer.
    Lines,
    /// Point list over the depth buffer.
    Points,
}

/// What a draw indexes.
#[derive(Clone, Copy, PartialEq, Eq)]
enum Source {
    Triangles,
    Lines,
    Points,
    /// A node's edges.
    Edges,
    /// A node's crease (silhouette) edges.
    Creases,
    BoxEdges,
    BoxFaces,
}

/// One indexed draw and its uniform slot.
#[derive(Clone, Copy)]
struct Command {
    pipeline: Pipeline,
    source: Source,
    first: u32,
    count: u32,
    slot: u32,
    texture: Option<u32>,
}

/// The 1x1 white texture that stands in for a material with no image.
struct Fallback {
    /// Kept for its lifetime; the bind group holds the view.
    _texture: wgpu::Texture,
    bind: wgpu::BindGroup,
}

/// Every device-bound thing a 3D viewport needs. No `Device`, no `Queue`: they are
/// borrowed per call, so a lost device takes the pipelines with it and nothing here
/// can keep the old one alive.
pub struct Renderer3D {
    frame_layout: wgpu::BindGroupLayout,
    draw_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    white: Option<Fallback>,
    opaque: wgpu::RenderPipeline,
    transparent: wgpu::RenderPipeline,
    depth_only: wgpu::RenderPipeline,
    lines: wgpu::RenderPipeline,
    points: wgpu::RenderPipeline,
    samples: u32,
    style: Style,
}

impl Renderer3D {
    /// Build the pipelines for `msaa` samples a pixel: 4 when the device guarantees it
    /// for both attachments, 1 otherwise (a WebGL2 driver that refuses 4x depth lands
    /// here, and so does a software adapter).
    pub fn new(device: &wgpu::Device, msaa: u32) -> Self {
        let samples = clamp_samples(device, msaa);
        let frame_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("render-3d frame"),
            entries: &[uniform_entry(false)],
        });
        let draw_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("render-3d draw"),
            entries: &[uniform_entry(true)],
        });
        let texture_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("render-3d texture"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("render-3d"),
            bind_group_layouts: &[
                Some(&frame_layout),
                Some(&draw_layout),
                Some(&texture_layout),
            ],
            immediate_size: 0,
        });
        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("render-3d"),
            source: wgpu::ShaderSource::Wgsl(include_str!("shader.wgsl").into()),
        });
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("render-3d"),
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Linear,
            lod_min_clamp: 0.0,
            lod_max_clamp: 1.0,
            compare: None,
            anisotropy_clamp: 1,
            border_color: None,
        });
        let opaque = pipeline(
            device,
            &pipeline_layout,
            &shader,
            samples,
            PipelineSpec {
                label: "render-3d opaque",
                topology: wgpu::PrimitiveTopology::TriangleList,
                fragment: "fs_surface",
                depth_write: true,
                blend: None,
                mask: wgpu::ColorWrites::ALL,
            },
        );
        let transparent = pipeline(
            device,
            &pipeline_layout,
            &shader,
            samples,
            PipelineSpec {
                label: "render-3d transparent",
                topology: wgpu::PrimitiveTopology::TriangleList,
                fragment: "fs_surface",
                depth_write: false,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                mask: wgpu::ColorWrites::ALL,
            },
        );
        // Colour writes are masked but the fragment stage still runs, so a
        // cross-section discard removes the geometry's depth too.
        let depth_only = pipeline(
            device,
            &pipeline_layout,
            &shader,
            samples,
            PipelineSpec {
                label: "render-3d depth only",
                topology: wgpu::PrimitiveTopology::TriangleList,
                fragment: "fs_surface",
                depth_write: true,
                blend: None,
                mask: wgpu::ColorWrites::empty(),
            },
        );
        let lines = pipeline(
            device,
            &pipeline_layout,
            &shader,
            samples,
            PipelineSpec {
                label: "render-3d lines",
                topology: wgpu::PrimitiveTopology::LineList,
                fragment: "fs_line",
                depth_write: false,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                mask: wgpu::ColorWrites::ALL,
            },
        );
        let points = pipeline(
            device,
            &pipeline_layout,
            &shader,
            samples,
            PipelineSpec {
                label: "render-3d points",
                topology: wgpu::PrimitiveTopology::PointList,
                fragment: "fs_line",
                depth_write: false,
                blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                mask: wgpu::ColorWrites::ALL,
            },
        );
        Self {
            frame_layout,
            draw_layout,
            texture_layout,
            sampler,
            white: None,
            opaque,
            transparent,
            depth_only,
            lines,
            points,
            samples,
            style: Style::default(),
        }
    }

    /// The sample count the pipelines were built for.
    pub fn samples(&self) -> u32 {
        self.samples
    }

    /// The `/AC`, `/FC` and `/O` values the next frames draw with.
    pub fn style(&self) -> &Style {
        &self.style
    }

    /// Replace `/AC`, `/FC` and `/O`.
    pub fn set_style(&mut self, style: Style) {
        self.style = style;
    }

    /// Upload `scene` for this device. Buffers are written once; textures upload on
    /// their first draw.
    pub fn upload_scene(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        scene: &reader_3d::Scene,
    ) -> GpuScene {
        GpuScene::upload(device, queue, scene, &self.frame_layout, &self.draw_layout)
    }

    /// Render `scene` for `viewer` into `target`, inside the host's encoder.
    ///
    /// Resizes `target` first (clamped), then clears to `/BG` (or, for a view that names
    /// none, the target's ground when it has one: `RenderTarget::set_ground`) and draws every
    /// mode's faces, edges and points, transparent batches back to front.
    ///
    /// Transparent sorting is per node, the order `Viewer3D::draw_batches` gives: a
    /// per-triangle order would need a CPU pass over every triangle each frame, and a
    /// translucent mesh inside a mesh is the case it would fix.
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        encoder: &mut wgpu::CommandEncoder,
        target: &mut RenderTarget,
        scene: &mut GpuScene,
        viewer: &mut Viewer3D,
    ) {
        target.ensure(device, self.samples);
        let size = target.size();
        viewer.set_viewport(f64::from(size.0), f64::from(size.1));

        let frame = FrameUniforms::new(viewer, &self.style);
        queue.write_buffer(&scene.frame, 0, bytemuck::bytes_of(&frame));

        let model = viewer.scene().clone();
        for material in &model.materials {
            if let Some(texture) = material.texture {
                scene.ensure_texture(
                    device,
                    queue,
                    viewer,
                    &self.texture_layout,
                    &self.sampler,
                    texture,
                );
            }
        }

        let mode = viewer.render_mode();
        let batches = viewer.draw_batches();
        let unlit = viewer.lighting() == LightingScheme::None || mode == RenderMode::Illustration;
        let transparent = mode.transparent();
        let mut draws: Vec<DrawUniforms> = Vec::new();
        let mut commands: Vec<Command> = Vec::new();

        if mode == RenderMode::HiddenWireframe {
            for batch in &batches {
                if batch.topology != Topology::Triangles || batch.index_count == 0 {
                    continue;
                }
                let draw = DrawUniforms {
                    model: batch.model_rel.to_cols_f32(),
                    ..DrawUniforms::default()
                };
                push(
                    &mut draws,
                    &mut commands,
                    draw,
                    Pipeline::DepthOnly,
                    Source::Triangles,
                    batch.first_index,
                    batch.index_count,
                    None,
                );
            }
        }

        if mode.faces() && !mode.bounding_boxes() {
            let target = if transparent {
                Pipeline::Transparent
            } else {
                Pipeline::Opaque
            };
            for batch in &batches {
                if batch.topology != Topology::Triangles || batch.index_count == 0 {
                    continue;
                }
                let material = batch
                    .material
                    .and_then(|index| model.materials.get(index as usize));
                let mut draw = surface(batch.model_rel, material, batch.opacity, unlit, mode);
                // The opaque pipeline doesn't blend: a face's own alpha (a material's opacity,
                // a texture's) would be written as is and let the page under the viewport
                // through the solid model. Opaque modes draw it whole, as `raster` does.
                if target == Pipeline::Opaque {
                    draw.mode[1] = 1.0;
                }
                push(
                    &mut draws,
                    &mut commands,
                    draw,
                    target,
                    Source::Triangles,
                    batch.first_index,
                    batch.index_count,
                    material.and_then(|material| material.texture),
                );
            }
        }

        if mode.bounding_boxes() {
            if mode.faces() {
                let mut drawn = vec![false; model.nodes.len()];
                for batch in &batches {
                    let node = batch.node as usize;
                    if drawn.get(node).copied().unwrap_or(true) {
                        continue;
                    }
                    if let Some(flag) = drawn.get_mut(node) {
                        *flag = true;
                    }
                    let Some(info) = scene.nodes.get(node) else {
                        continue;
                    };
                    let draw = DrawUniforms {
                        model: batch.model_rel.mul(&info.box_model).to_cols_f32(),
                        diffuse: self.style.face_color,
                        mode: [0.0; 4],
                        ..DrawUniforms::default()
                    };
                    push(
                        &mut draws,
                        &mut commands,
                        draw,
                        Pipeline::Transparent,
                        Source::BoxFaces,
                        0,
                        BOX_FACE_COUNT,
                        None,
                    );
                }
            }
            if mode.edges() {
                let mut drawn = vec![false; model.nodes.len()];
                for batch in &batches {
                    let node = batch.node as usize;
                    if drawn.get(node).copied().unwrap_or(true) {
                        continue;
                    }
                    if let Some(flag) = drawn.get_mut(node) {
                        *flag = true;
                    }
                    let Some(info) = scene.nodes.get(node) else {
                        continue;
                    };
                    let draw = DrawUniforms {
                        model: batch.model_rel.mul(&info.box_model).to_cols_f32(),
                        mode: [0.0; 4],
                        ..DrawUniforms::default()
                    };
                    push(
                        &mut draws,
                        &mut commands,
                        draw,
                        Pipeline::Lines,
                        Source::BoxEdges,
                        0,
                        BOX_EDGE_COUNT,
                        None,
                    );
                }
            }
        }

        if !mode.bounding_boxes() {
            // The artwork's own line sets (U3D Line resources), whatever the /RM mode.
            for batch in &batches {
                if batch.topology != Topology::Lines || batch.index_count == 0 {
                    continue;
                }
                let draw = DrawUniforms {
                    model: batch.model_rel.to_cols_f32(),
                    mode: [0.0; 4],
                    ..DrawUniforms::default()
                };
                push(
                    &mut draws,
                    &mut commands,
                    draw,
                    Pipeline::Lines,
                    Source::Lines,
                    batch.first_index,
                    batch.index_count,
                    None,
                );
            }
        }

        if mode.edges() && !mode.bounding_boxes() {
            let crease = matches!(
                mode,
                RenderMode::Illustration
                    | RenderMode::SolidOutline
                    | RenderMode::ShadedIllustration
            );
            let shaded = mode == RenderMode::ShadedWireframe;
            let bias = if matches!(
                mode,
                RenderMode::SolidWireframe
                    | RenderMode::HiddenWireframe
                    | RenderMode::Illustration
                    | RenderMode::SolidOutline
                    | RenderMode::ShadedIllustration
            ) {
                OUTLINE_BIAS
            } else {
                0.0
            };
            let mut drawn = vec![false; model.nodes.len()];
            for batch in &batches {
                let node = batch.node as usize;
                if batch.topology != Topology::Triangles || drawn.get(node).copied().unwrap_or(true)
                {
                    continue;
                }
                if let Some(flag) = drawn.get_mut(node) {
                    *flag = true;
                }
                let Some(info) = scene.nodes.get(node) else {
                    continue;
                };
                let (source, first, count) = if crease {
                    (Source::Creases, info.crease_first, info.crease_count)
                } else {
                    (Source::Edges, info.edge_first, info.edge_count)
                };
                if count == 0 {
                    continue;
                }
                let draw = DrawUniforms {
                    model: batch.model_rel.to_cols_f32(),
                    mode: [
                        if shaded { 1.0 } else { 0.0 },
                        if shaded { 1.0 } else { 0.0 },
                        bias,
                        0.0,
                    ],
                    ..DrawUniforms::default()
                };
                push(
                    &mut draws,
                    &mut commands,
                    draw,
                    Pipeline::Lines,
                    source,
                    first,
                    count,
                    None,
                );
            }
        }

        if mode.points() {
            let shaded = mode == RenderMode::ShadedVertices;
            for batch in &batches {
                if batch.topology != Topology::Points || batch.index_count == 0 {
                    continue;
                }
                let material = batch
                    .material
                    .and_then(|index| model.materials.get(index as usize));
                let diffuse = material.map_or([0.7, 0.7, 0.7, 1.0], |material| {
                    [
                        material.diffuse[0],
                        material.diffuse[1],
                        material.diffuse[2],
                        batch.opacity,
                    ]
                });
                let draw = DrawUniforms {
                    model: batch.model_rel.to_cols_f32(),
                    diffuse,
                    mode: [if shaded { 1.0 } else { 0.0 }, 1.0, 0.0, 0.0],
                    ..DrawUniforms::default()
                };
                push(
                    &mut draws,
                    &mut commands,
                    draw,
                    Pipeline::Points,
                    Source::Points,
                    batch.first_index,
                    batch.index_count,
                    None,
                );
            }
        }

        scene.ensure_draws(device, &self.draw_layout, draws.len() as u32);
        if !draws.is_empty() {
            let mut data = vec![0u8; draws.len() * DRAW_STRIDE as usize];
            for (i, draw) in draws.iter().enumerate() {
                let at = i * DRAW_STRIDE as usize;
                data[at..at + DRAW_SIZE].copy_from_slice(bytemuck::bytes_of(draw));
            }
            queue.write_buffer(&scene.draws, 0, &data);
        }

        if self.white.is_none() {
            self.white = Some(white_texture(device, queue, &self.texture_layout));
        }
        let white = &self.white.as_ref().expect("just created").bind;

        let background = viewer.background();
        let clear = match target.ground().filter(|_| !viewer.background_is_set()) {
            Some(g) => wgpu::Color { r: f64::from(g[0]), g: f64::from(g[1]), b: f64::from(g[2]), a: f64::from(g[3]) },
            None => wgpu::Color {
                r: encode(background[0]),
                g: encode(background[1]),
                b: encode(background[2]),
                a: f64::from(viewer.background_alpha()),
            },
        };
        let (color, resolve) = target.color_attachment();
        let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("render-3d"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: color,
                depth_slice: None,
                resolve_target: resolve,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(clear),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                view: target.depth_view(),
                depth_ops: Some(wgpu::Operations {
                    load: wgpu::LoadOp::Clear(1.0),
                    store: wgpu::StoreOp::Store,
                }),
                stencil_ops: None,
            }),
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        pass.set_bind_group(0, &scene.frame_bind, &[]);
        pass.set_vertex_buffer(0, scene.vertices.slice(..));

        let mut current: Option<Pipeline> = None;
        let mut current_texture: Option<Option<u32>> = None;
        let mut bound_box = false;
        for command in &commands {
            if command.count == 0 {
                continue;
            }
            let wants_box = matches!(command.source, Source::BoxEdges | Source::BoxFaces);
            if wants_box != bound_box {
                let vb = if wants_box { &scene.box_vertices } else { &scene.vertices };
                pass.set_vertex_buffer(0, vb.slice(..));
                bound_box = wants_box;
            }
            if current != Some(command.pipeline) {
                pass.set_pipeline(self.pipeline(command.pipeline));
                current = Some(command.pipeline);
            }
            if current_texture != Some(command.texture) {
                let bind = scene.texture_bind(command.texture).unwrap_or(white);
                pass.set_bind_group(2, bind, &[]);
                current_texture = Some(command.texture);
            }
            let buffer = match command.source {
                Source::Triangles => &scene.triangles,
                Source::Lines => &scene.lines,
                Source::Points => &scene.points,
                Source::Edges => &scene.edges,
                Source::Creases => &scene.creases,
                Source::BoxEdges => &scene.box_edges,
                Source::BoxFaces => &scene.box_faces,
            };
            pass.set_index_buffer(buffer.slice(..), wgpu::IndexFormat::Uint32);
            let offset = (u64::from(command.slot) * DRAW_STRIDE) as u32;
            pass.set_bind_group(1, &scene.draw_bind, &[offset]);
            pass.draw_indexed(command.first..command.first + command.count, 0, 0..1);
        }
    }

    fn pipeline(&self, pipeline: Pipeline) -> &wgpu::RenderPipeline {
        match pipeline {
            Pipeline::Opaque => &self.opaque,
            Pipeline::Transparent => &self.transparent,
            Pipeline::DepthOnly => &self.depth_only,
            Pipeline::Lines => &self.lines,
            Pipeline::Points => &self.points,
        }
    }
}

/// One bind group layout entry for a uniform block.
fn uniform_entry(dynamic: bool) -> wgpu::BindGroupLayoutEntry {
    wgpu::BindGroupLayoutEntry {
        binding: 0,
        visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
        ty: wgpu::BindingType::Buffer {
            ty: wgpu::BufferBindingType::Uniform,
            has_dynamic_offset: dynamic,
            min_binding_size: wgpu::BufferSize::new(if dynamic {
                DRAW_SIZE as u64
            } else {
                crate::uniforms::FRAME_SIZE as u64
            }),
        },
        count: None,
    }
}

struct PipelineSpec {
    label: &'static str,
    topology: wgpu::PrimitiveTopology,
    fragment: &'static str,
    depth_write: bool,
    blend: Option<wgpu::BlendState>,
    mask: wgpu::ColorWrites,
}

fn pipeline(
    device: &wgpu::Device,
    layout: &wgpu::PipelineLayout,
    shader: &wgpu::ShaderModule,
    samples: u32,
    spec: PipelineSpec,
) -> wgpu::RenderPipeline {
    device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
        label: Some(spec.label),
        layout: Some(layout),
        vertex: wgpu::VertexState {
            module: shader,
            entry_point: Some("vs_main"),
            compilation_options: Default::default(),
            buffers: &[Some(VERTEX_LAYOUT)],
        },
        fragment: Some(wgpu::FragmentState {
            module: shader,
            entry_point: Some(spec.fragment),
            compilation_options: Default::default(),
            targets: &[Some(wgpu::ColorTargetState {
                format: RenderTarget::COLOR_FORMAT,
                blend: spec.blend,
                write_mask: spec.mask,
            })],
        }),
        primitive: wgpu::PrimitiveState {
            topology: spec.topology,
            // Exported shells are open and their winding is not trustworthy.
            cull_mode: None,
            ..Default::default()
        },
        depth_stencil: Some(wgpu::DepthStencilState {
            format: RenderTarget::DEPTH_FORMAT,
            depth_write_enabled: Some(spec.depth_write),
            depth_compare: Some(wgpu::CompareFunction::LessEqual),
            stencil: wgpu::StencilState::default(),
            bias: wgpu::DepthBiasState::default(),
        }),
        multisample: wgpu::MultisampleState {
            count: samples,
            mask: !0,
            alpha_to_coverage_enabled: false,
        },
        multiview_mask: None,
        cache: None,
    })
}

/// A 1x1 opaque white texture: the albedo multiplier for a material with no image.
fn white_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    layout: &wgpu::BindGroupLayout,
) -> Fallback {
    let size = wgpu::Extent3d {
        width: 1,
        height: 1,
        depth_or_array_layers: 1,
    };
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("render-3d white"),
        size,
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8UnormSrgb,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    queue.write_texture(
        wgpu::TexelCopyTextureInfo {
            texture: &texture,
            mip_level: 0,
            origin: wgpu::Origin3d::ZERO,
            aspect: wgpu::TextureAspect::All,
        },
        &[255, 255, 255, 255],
        wgpu::TexelCopyBufferLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        size,
    );
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("render-3d white"),
        ..Default::default()
    });
    let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("render-3d white"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(&sampler),
            },
        ],
    });
    Fallback {
        _texture: texture,
        bind,
    }
}

fn surface(
    model: reader_3d::Mat4,
    material: Option<&Material>,
    opacity: f32,
    unlit: bool,
    mode: RenderMode,
) -> DrawUniforms {
    let default = Material::default();
    let material = material.unwrap_or(&default);
    let lit = !unlit && !material.unlit;
    DrawUniforms {
        model: model.to_cols_f32(),
        diffuse: [
            material.diffuse[0],
            material.diffuse[1],
            material.diffuse[2],
            opacity.clamp(0.0, 1.0),
        ],
        specular: [
            material.specular[0],
            material.specular[1],
            material.specular[2],
            material.shininess.max(1.0),
        ],
        emissive: [
            material.emissive[0],
            material.emissive[1],
            material.emissive[2],
            if mode == RenderMode::ShadedIllustration {
                ILLUSTRATION_LIFT
            } else {
                0.0
            },
        ],
        mode: [if lit { 1.0 } else { 0.0 }, 0.0, 0.0, 0.0],
    }
}

#[allow(clippy::too_many_arguments)]
fn push(
    draws: &mut Vec<DrawUniforms>,
    commands: &mut Vec<Command>,
    draw: DrawUniforms,
    pipeline: Pipeline,
    source: Source,
    first: u32,
    count: u32,
    texture: Option<u32>,
) {
    commands.push(Command {
        pipeline,
        source,
        first,
        count,
        slot: draws.len() as u32,
        texture,
    });
    draws.push(draw);
}

/// Encode a 0..1 sRGB value for an `Rgba8Unorm` attachment (which stores display
/// bytes, not linear ones).
fn encode(value: f32) -> f64 {
    let value = f64::from(value.clamp(0.0, 1.0));
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}
