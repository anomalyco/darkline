//! Draws regions of a rendered texture into a render pass the host owns (the GPU renderer
//! itself works in compute and can't draw inside someone else's pass).

use std::collections::HashMap;
use wgpu::util::DeviceExt;

// Fuse a vetted lens into the existing copy: no full-window intermediate or extra pass.
const LENS: &str = include_str!("../../plugins/examples/reading-lens/lens.wgsl");

// Keep vertex and fragment modules separate so the vertex shader never pulls in fragment-only
// texture helpers (like `textureDimensions`) when lowered to DX12 HLSL `vs_5_1`.
const VS_SHADER: &str = r#"
struct U { rect: vec4<f32>, dst: vec4<f32>, flags: vec4<f32>, clip: vec4<f32>, radii: vec4<f32>, images: array<vec4<f32>, 10>, scale: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;

@vertex fn vs(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    let c = vec2<f32>(f32(i & 1u), f32(i >> 1u));
    let p = mix(u.rect.xy, u.rect.zw, c);
    return vec4<f32>(p.x / u.dst.x * 2.0 - 1.0, 1.0 - p.y / u.dst.y * 2.0, 0.0, 1.0);
}
"#;

const FS_SHADER: &str = r#"
// rect: where the draw lands (target pixels); dst: the target size, then the target's origin in src;
// flags.x: 1 to encode linear light; clip: the rounded rectangle it's cut to (x0 y0 x1 y1, target
// pixels) with corner radii (top left, top right, bottom right, bottom left).
struct U { rect: vec4<f32>, dst: vec4<f32>, flags: vec4<f32>, clip: vec4<f32>, radii: vec4<f32>, images: array<vec4<f32>, 10>, scale: vec4<f32> };
@group(0) @binding(0) var<uniform> u: U;
@group(0) @binding(1) var src: texture_2d<f32>;

fn to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

// How much of the pixel centred at p the clip covers: its rounded rectangle's signed distance,
// anti-aliased over a pixel, as the host's own shapes are.
fn clip_cover(p: vec2<f32>) -> f32 {
    let half = (u.clip.zw - u.clip.xy) * 0.5;
    let q = p - (u.clip.xy + half);
    let r = abs(select(select(u.radii.x, u.radii.y, q.x > 0.0), select(u.radii.w, u.radii.z, q.x > 0.0), q.y > 0.0));
    let d = abs(q) - half + vec2<f32>(r);
    return clamp(0.5 - (length(max(d, vec2<f32>(0.0))) + min(max(d.x, d.y), 0.0) - r), 0.0, 1.0);
}

@fragment fn fs(@builtin(position) pos: vec4<f32>) -> @location(0) vec4<f32> {
    let dim = vec2<i32>(textureDimensions(src));
    let xy = clamp(vec2<i32>(floor(pos.xy + u.dst.zw)), vec2<i32>(0), dim - 1);
    let c = textureLoad(src, xy, 0);
    var color = c.rgb;
    if u.flags.y > 0.0 {
        var photo = false;
        for (var i = 0; i < 10; i++) {
            let box = u.images[i];
            if box.z == box.x { break; }
            if all(pos.xy >= box.xy) && all(pos.xy < box.zw) { photo = true; break; }
        }
        if !photo { color = lens(color, pos.xy / u.scale.x, u.flags.zw, u.flags.y); }
    }
    let rgb = select(color, to_linear(color), u.flags.x > 0.5);
    let a = c.a * clip_cover(pos.xy);
    return vec4<f32>(rgb * a, a);
}
"#;

/// Uniform stride (dynamic offsets are 256-byte aligned).
const STRIDE: u64 = 256;

/// Copies rectangles of a texture (`TARGET_FORMAT`, one texel per target pixel) into a
/// render pass, premultiplied, encoding to linear light when the target expects it.
pub struct Presenter {
    lens: [f32; 4],
    regions: Vec<[[f32; 4]; 10]>,
    layout: wgpu::BindGroupLayout,
    pipeline_layout: wgpu::PipelineLayout,
    vs_shader: wgpu::ShaderModule,
    fs_shader: wgpu::ShaderModule,
    pipelines: HashMap<wgpu::TextureFormat, wgpu::RenderPipeline>,
    uniforms: Option<(wgpu::Buffer, usize)>,
    bind: Option<wgpu::BindGroup>,
}

impl Presenter {
    pub fn new(device: &wgpu::Device) -> Self {
        let layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("present"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer { ty: wgpu::BufferBindingType::Uniform, has_dynamic_offset: true, min_binding_size: wgpu::BufferSize::new(256) },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture { sample_type: wgpu::TextureSampleType::Float { filterable: false }, view_dimension: wgpu::TextureViewDimension::D2, multisampled: false },
                    count: None,
                },
            ],
        });
        let pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor { label: Some("present"), bind_group_layouts: &[Some(&layout)], immediate_size: 0 });
        let vs_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("present-vs"), source: wgpu::ShaderSource::Wgsl(VS_SHADER.into()) });
        let fs_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor { label: Some("present-fs"), source: wgpu::ShaderSource::Wgsl(format!("{LENS}\n{FS_SHADER}").into()) });
        Self { lens: [0.; 4], regions: Vec::new(), layout, pipeline_layout, vs_shader, fs_shader, pipelines: HashMap::new(), uniforms: None, bind: None }
    }

    /// Pre-compile and cache the render pipeline for `format`.
    pub fn ensure_pipeline(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) {
        let _ = self.pipeline_for(device, format);
    }

    fn pipeline_for(&mut self, device: &wgpu::Device, format: wgpu::TextureFormat) -> &wgpu::RenderPipeline {
        let pipeline_layout = &self.pipeline_layout;
        let vs_shader = &self.vs_shader;
        let fs_shader = &self.fs_shader;
        self.pipelines.entry(format).or_insert_with(|| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("present"),
                layout: Some(pipeline_layout),
                vertex: wgpu::VertexState { module: vs_shader, entry_point: Some("vs"), compilation_options: Default::default(), buffers: &[] },
                fragment: Some(wgpu::FragmentState {
                    module: fs_shader,
                    entry_point: Some("fs"),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState { format, blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING), write_mask: wgpu::ColorWrites::ALL })],
                }),
                primitive: wgpu::PrimitiveState { topology: wgpu::PrimitiveTopology::TriangleStrip, ..Default::default() },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        })
    }

    #[allow(clippy::too_many_arguments)]
    fn write_slot(&self, dst_slice: &mut [u8], r: [f32; 4], clip: Clip, target: (u32, u32), origin: [f32; 2], linear: bool, slot_index: usize, region_shift: [f32; 2]) {
        let (c, k) = (clip.rect, clip.radii);
        let scale = self.lens[3].max(0.1);
        let u: [f32; 20] = [
            r[0], r[1], r[2], r[3],
            target.0 as f32, target.1 as f32, origin[0], origin[1],
            if linear { 1.0 } else { 0.0 }, self.lens[0], self.lens[1] - region_shift[0] / scale, self.lens[2] - region_shift[1] / scale,
            c[0], c[1], c[2], c[3],
            k[0], k[1], k[2], k[3],
        ];
        dst_slice[..80].copy_from_slice(as_bytes(&u));
        // Always populate scale.x with a non-zero floor so `pos.xy / u.scale.x` can never
        // divide by zero even when `regions` has no entry for `slot_index`.
        dst_slice[240..244].copy_from_slice(&scale.to_ne_bytes());
        if let Some(regions) = self.regions.get(slot_index) {
            let shifted = regions.map(|b| {
                if b[2] == b[0] {
                    b
                } else {
                    [b[0] - region_shift[0], b[1] - region_shift[1], b[2] - region_shift[0], b[3] - region_shift[1]]
                }
            });
            for (dst, value) in dst_slice[80..240].as_chunks_mut::<4>().0.iter_mut().zip(shifted.iter().flatten()) {
                dst.copy_from_slice(&value.to_ne_bytes());
            }
        }
    }

    /// Release the currently bound source texture view (used after offscreen self-tests so
    /// temporary test textures are not retained).
    pub(crate) fn clear_bind(&mut self) {
        self.bind = None;
    }

    /// Set per-frame lens state. No image data or page bytes cross the plugin boundary.
    pub fn set_lens(&mut self, lens: [f32; 4], regions: impl Iterator<Item = [[f32; 4]; 10]>) -> bool {
        let changed = lens != self.lens;
        self.lens = lens;
        self.regions.clear();
        if lens[0] != 0. {
            self.regions.extend(regions);
        }
        changed
    }

    /// Set up the next draws: `src` is the rendered texture; `rects` are where each draw
    /// lands, in pixels of the pass's target (`target`), each with the rounded rectangle it's
    /// cut to (`Clip`); `origin` is the target's offset in `src`'s pixels; `linear` encodes
    /// to linear light (an sRGB-format target).
    #[allow(clippy::too_many_arguments)]
    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, src: &wgpu::TextureView, rects: &[([f32; 4], Clip)], target: (u32, u32), origin: [f32; 2], linear: bool) {
        let n = rects.len().max(1);
        let mut data = vec![0u8; n * STRIDE as usize];
        for (i, &(r, clip)) in rects.iter().enumerate() {
            let offset = i * STRIDE as usize;
            self.write_slot(&mut data[offset..offset + STRIDE as usize], r, clip, target, origin, linear, i, [0.0, 0.0]);
        }
        match &self.uniforms {
            Some((buf, cap)) if *cap >= n => queue.write_buffer(buf, 0, &data),
            _ => {
                let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some("present"), contents: &data, usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST });
                self.uniforms = Some((buf, n));
            }
        }
        let (buf, _) = self.uniforms.as_ref().unwrap();
        self.bind = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("present"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: buf, offset: 0, size: wgpu::BufferSize::new(256) }) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(src) },
            ],
        }));
    }

    /// Draw prepared rectangle `i` into `pass` (whose target has `format`).
    pub fn draw(&mut self, device: &wgpu::Device, pass: &mut wgpu::RenderPass<'_>, format: wgpu::TextureFormat, i: usize) {
        if self.bind.is_none() {
            return;
        }
        let _ = self.pipeline_for(device, format);
        let pipeline = &self.pipelines[&format];
        let bind = self.bind.as_ref().unwrap();
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, bind, &[(i as u64 * STRIDE) as u32]);
        pass.draw(0..4, 0..1);
    }

    /// Draw one slot into an isolated render-pass layer whose coordinate origin is `layer_origin`
    /// in window pixels and whose target dimensions are `target`. Uses a dedicated uniform buffer
    /// so it never collides with the main-pass uniform buffer prepared via [`Self::prepare`].
    #[allow(clippy::too_many_arguments)]
    pub fn draw_isolated(
        &mut self,
        device: &wgpu::Device,
        pass: &mut wgpu::RenderPass<'_>,
        src: &wgpu::TextureView,
        format: wgpu::TextureFormat,
        rect: [f32; 4],
        clip: Clip,
        target: (u32, u32),
        src_origin: [f32; 2],
        layer_origin: [f32; 2],
        linear: bool,
        slot_index: usize,
    ) {
        let mut data = [0u8; STRIDE as usize];
        self.write_slot(&mut data, rect, clip, target, src_origin, linear, slot_index, layer_origin);
        let buf = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("present-layer"),
            contents: &data,
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("present-layer"),
            layout: &self.layout,
            entries: &[
                wgpu::BindGroupEntry { binding: 0, resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding { buffer: &buf, offset: 0, size: wgpu::BufferSize::new(256) }) },
                wgpu::BindGroupEntry { binding: 1, resource: wgpu::BindingResource::TextureView(src) },
            ],
        });
        let _ = self.pipeline_for(device, format);
        let pipeline = &self.pipelines[&format];
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &bind, &[0]);
        pass.draw(0..4, 0..1);
    }
}

fn as_bytes(v: &[f32; 20]) -> &[u8] {
    // SAFETY: f32 has no padding or invalid bit patterns; the slice covers exactly the array.
    unsafe { std::slice::from_raw_parts(v.as_ptr() as *const u8, 80) }
}

/// The rounded rectangle a draw is cut to, in pixels of the pass's target: `rect` as
/// `[x0, y0, x1, y1]`, `radii` top left, top right, bottom right, bottom left. Rectangular
/// cuts are the host's scissor; this is for the rounded corners a scissor can't make.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Clip {
    pub rect: [f32; 4],
    pub radii: [f32; 4],
}

impl Clip {
    /// No cut.
    pub const NONE: Clip = Clip { rect: [-1.0e7, -1.0e7, 1.0e7, 1.0e7], radii: [0.0; 4] };
}