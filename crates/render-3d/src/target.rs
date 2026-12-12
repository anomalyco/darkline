//! The offscreen target one 3D viewport renders into.
//!
//! A colour texture, a depth texture and (at 4x) a multisampled colour texture the
//! depth matches. The colour format is `Rgba8Unorm`, not its sRGB counterpart: the
//! shader encodes to sRGB itself, so the byte in the texture is the byte the host
//! blits, and `Presenter` decides whether the surface wants it linearised.

/// 2048 covers a retina tablet's viewport; the device's own limit can be lower
/// (WebGL2 guarantees 2048, WebGPU 8192) and is respected.
pub const MAX_DIMENSION: u32 = 2048;

/// A render target's textures. Dropping it frees every one of them, at once: no
/// texture is kept alive by a bind group the target does not own (the presenter's
/// bind group is rebuilt on every call).
pub struct RenderTarget {
    requested: (u32, u32),
    size: (u32, u32),
    samples: u32,
    color: wgpu::Texture,
    color_view: wgpu::TextureView,
    depth_view: wgpu::TextureView,
    msaa: Option<(wgpu::Texture, wgpu::TextureView)>,
    bytes: usize,
    /// The host's colour (in this target's encoding) for a view that names no `/BG`.
    ground: Option<[f32; 4]>,
}

impl RenderTarget {
    /// Colour format of the offscreen texture.
    pub const COLOR_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
    /// Depth format; no stencil, which keeps the attachment at 4 bytes a pixel.
    pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth24Plus;

    /// A target for `width` x `height` pixels at `samples` (1 or 4, clamped to what
    /// the device guarantees).
    pub fn new(device: &wgpu::Device, width: u32, height: u32, samples: u32) -> Self {
        let requested = (width.max(1), height.max(1));
        Self::allocate(device, clamp_size(device, requested), clamp_samples(device, samples), requested)
    }

    /// Clamped pixel size for a device whose 2D texture limit is `device_max`.
    pub fn clamped_size(device_max: u32, width: u32, height: u32) -> (u32, u32) {
        let max = device_max.clamp(1, MAX_DIMENSION);
        (width.clamp(1, max), height.clamp(1, max))
    }

    /// Ask for a new size. Nothing is allocated until the next `render`, so a layout
    /// pass can set it every frame without touching the GPU.
    pub fn set_size(&mut self, width: u32, height: u32) {
        self.requested = (width.max(1), height.max(1));
    }

    /// The host's own ground, in this target's encoding, for a view that names no `/BG` (a
    /// window's background where the viewer's white would be a slab of paper in a dark one);
    /// `None` keeps the white. Whether it changed: the pixels then need a render.
    pub fn set_ground(&mut self, ground: Option<[f32; 4]>) -> bool {
        let changed = self.ground != ground;
        self.ground = ground;
        changed
    }

    /// The ground `set_ground` gave, if any.
    pub fn ground(&self) -> Option<[f32; 4]> {
        self.ground
    }

    /// Reallocate if the requested size or the sample count changed. `render` calls
    /// this; a host that draws the target itself (a snapshot, a test) can too.
    pub fn ensure(&mut self, device: &wgpu::Device, samples: u32) {
        let samples = clamp_samples(device, samples);
        let size = clamp_size(device, self.requested);
        if samples == self.samples && size == self.size {
            return;
        }
        let ground = self.ground;
        *self = Self::allocate(device, size, samples, self.requested);
        self.ground = ground;
    }

    /// The pixel size the textures actually have.
    pub fn size(&self) -> (u32, u32) {
        self.size
    }

    /// The sample count the textures actually have.
    pub fn samples(&self) -> u32 {
        self.samples
    }

    /// The resolved, single-sample colour texture: what `Presenter` reads.
    pub fn texture(&self) -> &wgpu::Texture {
        &self.color
    }

    /// The resolved view a pass resolves into (or draws into at 1x).
    pub fn view(&self) -> &wgpu::TextureView {
        &self.color_view
    }

    /// The depth view.
    pub fn depth_view(&self) -> &wgpu::TextureView {
        &self.depth_view
    }

    /// The view a multisampled pass draws into, `None` at 1x.
    pub fn color_attachment(&self) -> (&wgpu::TextureView, Option<&wgpu::TextureView>) {
        match &self.msaa {
            Some((_, view)) => (view, Some(&self.color_view)),
            None => (&self.color_view, None),
        }
    }

    /// The exact GPU bytes held: colour, depth and, at 4x, the multisampled colour.
    pub fn bytes(&self) -> usize {
        self.bytes
    }

    fn allocate(
        device: &wgpu::Device,
        size: (u32, u32),
        samples: u32,
        requested: (u32, u32),
    ) -> Self {
        let extent = wgpu::Extent3d {
            width: size.0,
            height: size.1,
            depth_or_array_layers: 1,
        };
        let color = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("render-3d colour"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: Self::COLOR_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT
                | wgpu::TextureUsages::TEXTURE_BINDING
                | wgpu::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
        let depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("render-3d depth"),
            size: extent,
            mip_level_count: 1,
            sample_count: samples,
            dimension: wgpu::TextureDimension::D2,
            format: Self::DEPTH_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        });
        let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
        let msaa = (samples > 1).then(|| {
            let texture = device.create_texture(&wgpu::TextureDescriptor {
                label: Some("render-3d multisample"),
                size: extent,
                mip_level_count: 1,
                sample_count: samples,
                dimension: wgpu::TextureDimension::D2,
                format: Self::COLOR_FORMAT,
                usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
                view_formats: &[],
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
            (texture, view)
        });
        let pixels = u64::from(size.0) * u64::from(size.1);
        let planes = if samples > 1 { 3 } else { 2 };
        let bytes = (pixels * 4 * planes) as usize;
        Self {
            requested,
            size,
            samples,
            color,
            color_view,
            depth_view,
            msaa,
            bytes,
            ground: None,
        }
    }
}

/// Clamp a requested sample count to 1 or 4, and to what the device guarantees for
/// both formats. The guaranteed table is conservative (the adapter may support more)
/// and needs no adapter handle, so a renderer built from a `Device` alone can decide.
pub(crate) fn clamp_samples(device: &wgpu::Device, samples: u32) -> u32 {
    if samples < 2 {
        return 1;
    }
    let features = device.features();
    let color = RenderTarget::COLOR_FORMAT.guaranteed_format_features(features);
    let depth = RenderTarget::DEPTH_FORMAT.guaranteed_format_features(features);
    if color.flags.sample_count_supported(4) && depth.flags.sample_count_supported(4) {
        4
    } else {
        1
    }
}

/// The pixel size a target may have: at least 1, at most 2048 and the device's limit.
fn clamp_size(device: &wgpu::Device, size: (u32, u32)) -> (u32, u32) {
    RenderTarget::clamped_size(device.limits().max_texture_dimension_2d, size.0, size.1)
}
