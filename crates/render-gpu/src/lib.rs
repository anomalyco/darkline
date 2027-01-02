//! `reader-render-gpu`: an optional GPU page renderer.
//!
//! It replays the core's display lists ([`reader_core::display`]) into a vello scene and
//! rasterises it on the GPU with wgpu. The CPU renderer stays the default; this crate depends
//! on the core and wgpu only, so the CLI, the desktop app and a mobile app can all use it.
//!
//! - [`PageScene`]: a page encoded once at a scale. Paths stay vectors (glyphs as outlines), so
//!   one scene draws sharp at any zoom; images keep the resolution they were decoded at.
//!   Pages the core can't record (soft masks, pattern stencils) are rendered by the CPU
//!   renderer into an image instead ([`PageScene::fallback`]).
//! - [`Renderer`]: draws placed scenes into a wgpu texture the host owns (Rgba8Unorm with
//!   storage binding, see [`target_texture`]); the host samples or blits it into its own pass.
//!
//! Coordinates: a placement maps page space (points, top-left origin) to target pixels.

mod encode;
mod present;
mod selftest;

pub use present::{Clip, Presenter};
pub use selftest::{SELF_TEST_SIZE, verify_self_test_pixels};

use encode::{Encoder, Images};
use reader_core::display::ListOptions;
use reader_core::display::vello_cpu::kurbo::{Affine, Rect};
use reader_core::display::vello_cpu::peniko::{self, Color, Fill, ImageAlphaType, ImageBrush, ImageData, ImageFormat};
use reader_core::{Bitmap, CancelToken, Document, Error, ErrorKind, PageTheme, RenderRequest, Result};
use std::sync::Arc;

pub use wgpu;

/// Load a pipeline cache saved by an earlier run (`bytes`: what `PipelineCache::get_data` gave
/// it, which the caller has checked is intact and this build's own, as the desktop's cache file
/// is; a stale one makes the device compile from source), or start an empty one. `None` when the
/// device has no pipeline caches.
pub fn pipeline_cache(device: &wgpu::Device, bytes: Option<&[u8]>) -> Option<wgpu::PipelineCache> {
    if !device.features().contains(wgpu::Features::PIPELINE_CACHE) {
        return None;
    }
    // SAFETY: the bytes come from `PipelineCache::get_data` of an earlier run; wgpu requires
    // they not be forged, and `fallback: true` makes the device ignore data it can't use.
    Some(unsafe { device.create_pipeline_cache(&wgpu::PipelineCacheDescriptor { label: Some("reader-render-gpu"), data: bytes, fallback: true }) })
}

/// The host's wgpu device and queue.
#[derive(Clone)]
pub struct Gpu {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    /// The adapter's name, for logs.
    pub adapter: String,
}

/// A page encoded for the GPU at one scale. `Send`: build it on a worker thread.
pub struct PageScene {
    scene: vello::Scene,
    photos: Vec<Rect>,
    page: usize,
    theme: PageTheme,
    scale: f32,
    /// The page in points.
    size: (f32, f32),
    fallback: Option<&'static str>,
    bytes: usize,
    dropped: usize,
}

impl PageScene {
    /// Encode `page` from its display list at `scale` (device pixels per point; it decides
    /// glyph hinting and image resolution, not sharpness). A page that has no list is
    /// rendered whole by the CPU renderer at `scale` and kept as an image.
    pub fn build(doc: &Document, page: usize, scale: f32) -> Result<Self> {
        Self::build_with(doc, page, scale, ListOptions::default())
    }

    /// [`PageScene::build`] with list options: `vector_glyphs: false` draws glyphs from the
    /// CPU renderer's bitmaps, identical to its output at `scale` but soft at other scales.
    pub fn build_with(doc: &Document, page: usize, scale: f32, opts: ListOptions) -> Result<Self> {
        let size = doc.page_size(page)?;
        if let Some(list) = doc.display_list(page, scale, opts) {
            return Ok(Self::from_list(&list, page, (size.w, size.h)));
        }
        let req = RenderRequest { theme: opts.theme, annotations: opts.annotations, no_zoom: opts.no_zoom, ..RenderRequest::page(page, scale) };
        let bmp = doc.render(&req, &CancelToken::new())?;
        let mut s = Self::from_bitmap_themed(&bmp, scale, opts.theme);
        s.page = page;
        s.size = (size.w, size.h);
        s.fallback = Some("the page has no display list (soft masks or pattern stencils)");
        Ok(s)
    }

    /// Encode a list the caller got from [`Document::display_list`] (`size`: the page in
    /// points). Hosts that keep CPU tiles for pages without a list use this instead of
    /// [`PageScene::build`].
    pub fn from_list(list: &reader_core::display::PageList, page: usize, size: (f32, f32)) -> Self {
        let (w, h) = list.size();
        let bounds = Rect::new(0.0, 0.0, w as f64, h as f64);
        let mut scene = vello::Scene::new();
        let mut images = Images::default();
        let mut enc = Encoder::new(&mut scene, &mut images, Affine::IDENTITY, bounds, list.theme());
        list.replay(&mut enc, None);
        let dropped = enc.dropped;
        let bytes = scene_bytes(&scene) + images.bytes + std::mem::size_of_val(images.regions.as_slice());
        Self { scene, photos: images.regions, page, theme: list.theme(), scale: list.scale(), size, fallback: None, bytes, dropped }
    }

    /// Image bounds from the display list, mapped to the current page slot.
    pub fn photo_regions(&self, slot: [f32; 4]) -> [[f32; 4]; 10] {
        let mut regions = [[0.; 4]; 10];
        let scale = slot[2] / (self.size.0 * self.scale);
        for (region, r) in regions.iter_mut().zip(&self.photos) {
            *region = [slot[0] + r.x0 as f32 * scale, slot[1] + r.y0 as f32 * scale,
                       slot[0] + r.x1 as f32 * scale, slot[1] + r.y1 as f32 * scale];
        }
        regions
    }

    /// The page's size in points.
    pub fn size(&self) -> (f32, f32) {
        self.size
    }

    /// A page the CPU drew: `bmp` covers the whole page at `scale`, in `theme`.
    pub fn from_bitmap_themed(bitmap: &Bitmap, scale: f32, theme: PageTheme) -> Self {
        let (w, h) = (bitmap.width, bitmap.height);
        let bytes = bitmap.data.len();
        let image = ImageData {
            data: peniko::Blob::new(Arc::new(bitmap.data.clone())),
            format: ImageFormat::Rgba8,
            alpha_type: ImageAlphaType::Alpha,
            width: w,
            height: h,
        };
        let mut scene = vello::Scene::new();
        let brush = peniko::Brush::Image(ImageBrush::new(image));
        scene.fill(Fill::NonZero, Affine::IDENTITY, &brush, None, &Rect::new(0.0, 0.0, w as f64, h as f64));
        let size = if scale > 0.0 { (w as f32 / scale, h as f32 / scale) } else { (w as f32, h as f32) };
        Self { scene, photos: vec![Rect::new(0., 0., w as f64, h as f64)], page: 0, theme, scale, size, fallback: Some("drawn by the CPU renderer"), bytes, dropped: 0 }
    }

    /// A page the CPU drew: `bmp` covers the whole page at `scale`.
    pub fn from_bitmap(page: usize, scale: f32, size: (f32, f32), bmp: Bitmap) -> Self {
        let mut s = Self::from_bitmap_themed(&bmp, scale, PageTheme::Original);
        s.page = page;
        s.size = size;
        s
    }

    pub fn page(&self) -> usize {
        self.page
    }
    pub fn theme(&self) -> PageTheme {
        self.theme
    }
    pub fn scale(&self) -> f32 {
        self.scale
    }
    /// Why the CPU drew this page, if it did.
    pub fn fallback(&self) -> Option<&'static str> {
        self.fallback
    }
    /// Estimated CPU memory the encoding retains, including image pixmaps deduplicated within
    /// the scene (the core's display list is dropped, but the scene keeps them alive).
    pub fn bytes(&self) -> usize {
        self.bytes
    }
    /// Path segments in the encoding (what the GPU's work buffers scale with).
    pub fn segments(&self) -> u32 {
        self.scene.encoding().n_path_segments
    }
    /// Drawing operations the GPU path couldn't do and left out.
    pub fn dropped(&self) -> usize {
        self.dropped
    }
}

fn scene_bytes(scene: &vello::Scene) -> usize {
    let e = scene.encoding();
    let r = &e.resources;
    std::mem::size_of_val(e.path_tags.as_slice())
        + std::mem::size_of_val(e.path_data.as_slice())
        + std::mem::size_of_val(e.draw_tags.as_slice())
        + std::mem::size_of_val(e.draw_data.as_slice())
        + std::mem::size_of_val(e.transforms.as_slice())
        + std::mem::size_of_val(e.styles.as_slice())
        + std::mem::size_of_val(r.patches.as_slice())
        + std::mem::size_of_val(r.color_stops.as_slice())
        + std::mem::size_of_val(r.glyphs.as_slice())
        + std::mem::size_of_val(r.glyph_runs.as_slice())
        + std::mem::size_of_val(r.normalized_coords.as_slice())
}

/// A scene placed in the target.
#[derive(Clone, Copy)]
pub struct Placement<'a> {
    pub scene: &'a PageScene,
    /// Page space (points) to target pixels.
    pub transform: Affine,
    /// Optional clip rectangle in target pixels (for example a split pane's or embedded widget's
    /// viewport). Shared fractional edges round to the same pixel boundary so adjacent clips
    /// partition the target without overlap or double anti-aliasing.
    pub clip: Option<Rect>,
}

impl Placement<'_> {
    /// Where the whole page lands in the target, in pixels, before clipping.
    pub fn bounds(&self) -> Rect {
        self.transform.transform_rect_bbox(Rect::new(0.0, 0.0, self.scene.size.0 as f64, self.scene.size.1 as f64))
    }

    /// Returns `(visible, clip, bounds)` in target pixels when any part of the placement is visible.
    fn visible(&self, width: u32, height: u32) -> Option<(Rect, Rect, Rect)> {
        if width == 0 || height == 0 || !self.scene.scale.is_finite() || self.scene.scale <= 0.0 || !self.transform.as_coeffs().iter().all(|v| v.is_finite()) {
            return None;
        }
        let bounds = self.bounds();
        if !(bounds.x0.is_finite() && bounds.y0.is_finite() && bounds.x1.is_finite() && bounds.y1.is_finite()) {
            return None;
        }
        let target = Rect::new(0.0, 0.0, width as f64, height as f64);
        let clip = match self.clip {
            Some(c) => {
                if !(c.x1 > c.x0 && c.y1 > c.y0) {
                    return None;
                }
                target.intersect(c.round())
            }
            None => target,
        };
        let visible = bounds.intersect(clip);
        (visible.width() > 0.0 && visible.height() > 0.0).then_some((visible, clip, bounds))
    }
}

/// The texture format and usages [`Renderer::render`] needs.
pub const TARGET_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;

pub fn target_texture(device: &wgpu::Device, width: u32, height: u32) -> wgpu::Texture {
    device.create_texture(&wgpu::TextureDescriptor {
        label: Some("reader-render-gpu target"),
        size: wgpu::Extent3d { width, height, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TARGET_FORMAT,
        usage: wgpu::TextureUsages::STORAGE_BINDING | wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    })
}

/// Draws placed page scenes. One per device; not `Sync`.
pub struct Renderer {
    vello: vello::Renderer,
    frame: vello::Scene,
    /// vello's GPU work buffers, grown when a frame runs out of room and shrunk when they stay
    /// mostly empty. (Upstream vello sizes them once, by hand; a USGS map needs several times
    /// that and draws blank; `vendor/vello.patch` lets the caller size them.)
    sizes: BumpAllocators,
    max_elems: u32,
    quiet_frames: u32,
    /// The most of each buffer frames used since the last trim.
    peak: BumpAllocators,
    /// The fixed part of the last frame's command list, in words.
    ptcl_fixed: u64,
    /// When the oldest frame the GPU hasn't reported on was submitted.
    submitted: Option<std::time::Instant>,
    frames: u64,
    /// The last frame would need more than `MAX_WORK_BYTES`: the next render fails.
    over: bool,
    /// The last frame ran out of room: its output is incomplete.
    failed: bool,
    /// The last submitted frame drew at least one visible page covering >= 1x1 device pixels, so a
    /// valid bump-allocator readback cannot be all zeros.
    expects_work: bool,
}

use vello::BumpAllocators;

/// Where the work buffers start: about 20 MB plus vello's 4 MB `blend_spill`, an eighth of
/// vello's hand-picked 161 MB, enough for text pages; maps grow them (to 160-300 MB).
const DEFAULT_SIZES: BumpAllocators = BumpAllocators { failed: 0, binning: 1 << 16, ptcl: 1 << 21, tile: 1 << 18, seg_counts: 1 << 18, segments: 1 << 18, blend: 1 << 20, lines: 1 << 18 };
/// What a settled view's buffers trim back to: an eighth of the start (keeping vello's 4 MB
/// `blend_spill` default so nested clips don't immediately retry). A heavier page grows them back.
const FLOOR: BumpAllocators = BumpAllocators { failed: 0, binning: 1 << 13, ptcl: 1 << 18, tile: 1 << 15, seg_counts: 1 << 15, segments: 1 << 15, blend: 1 << 20, lines: 1 << 15 };
const ZERO_SIZES: BumpAllocators = BumpAllocators { failed: 0, binning: 0, ptcl: 0, tile: 0, seg_counts: 0, segments: 0, blend: 0, lines: 0 };

fn size_key(b: &BumpAllocators) -> [u32; 7] {
    [b.lines, b.binning, b.tile, b.seg_counts, b.segments, b.ptcl, b.blend]
}

fn work_bytes_of(s: &BumpAllocators, ptcl_fixed: u64) -> u64 {
    let dynamic = s.lines as u64 * 24 + s.binning as u64 * 4 + s.tile as u64 * 8 + s.seg_counts as u64 * 8 + s.segments as u64 * 24 + s.ptcl as u64 * 4 + s.blend as u64 * 4;
    dynamic.saturating_add(ptcl_fixed.saturating_mul(4))
}

fn visible_tile_count(r: Rect) -> u64 {
    let x0 = (r.x0 / 16.0).floor().max(0.0);
    let y0 = (r.y0 / 16.0).floor().max(0.0);
    let x1 = (r.x1 / 16.0).ceil().max(x0);
    let y1 = (r.y1 / 16.0).ceil().max(y0);
    ((x1 - x0) as u64).saturating_mul((y1 - y0) as u64)
}

fn presize_sizes(sizes: &mut BumpAllocators, max_elems: u32, ptcl_fixed: u64, segments: u64, page_tiles: u64) {
    let before = *sizes;
    let max = max_elems as u64;
    for (size, k) in [(&mut sizes.lines, 3.0), (&mut sizes.seg_counts, 1.5), (&mut sizes.segments, 1.5), (&mut sizes.ptcl, 1.5), (&mut sizes.binning, 0.15)] {
        *size = ((segments as f64 * k) as u64).max(*size as u64).min(max) as u32;
    }
    let want_tiles = ((segments as f64 * 10.0) as u64).saturating_add(page_tiles.saturating_mul(3));
    sizes.tile = want_tiles.max(sizes.tile as u64).min(max) as u32;
    if work_bytes_of(sizes, ptcl_fixed) > MAX_WORK_BYTES {
        *sizes = before;
    }
}

fn bump_report_empty(used: &BumpAllocators) -> bool {
    used.failed == 0 && used.lines == 0 && used.binning == 0 && used.tile == 0
}

/// Fold the GPU's report on a frame into the work-buffer sizes. True when the frame fit.
fn account_sizes(sizes: &mut BumpAllocators, peak: &mut BumpAllocators, quiet_frames: &mut u32, over: &mut bool, max_elems: u32, ptcl_fixed: u64, used: BumpAllocators) -> bool {
    let before_growth = *sizes;
    let max = max_elems;
    let fit = used.failed == 0;
    if !fit {
        let pairs = [(&mut sizes.lines, used.lines), (&mut sizes.binning, used.binning), (&mut sizes.tile, used.tile), (&mut sizes.seg_counts, used.seg_counts), (&mut sizes.segments, used.segments), (&mut sizes.ptcl, used.ptcl)];
        // The GPU keeps counting past a full buffer, so an overflowing one learns its real
        // need; a stage that overflowed stops the ones after it counting, so those grow by
        // the same ratio meanwhile.
        let ratio = pairs.iter().map(|(size, used)| *used as f64 / (**size).max(1) as f64).fold(1.0f64, f64::max).clamp(2.0, 4.0);
        // Stages after the first overflow report nothing; size them from the line count with
        // generous ratios measured on maps and text (tiles ~2.1x lines, segments ~0.5x, command
        // list ~0.7x, bins ~0.03x), so a heavy page needs one retry instead of one per stage.
        let lines = used.lines as f64;
        for (size, used) in pairs {
            let want = if used as u64 * 4 >= *size as u64 * 3 {
                used as f64 * 1.5
            } else if used == 0 {
                *size as f64 * ratio
            } else {
                *size as f64
            };
            *size = (want as u64).max(*size as u64).min(max as u64) as u32;
        }
        let at_least = |size: &mut u32, k: f64, stage_used: u32| {
            if stage_used == 0 && lines > 0.0 {
                *size = ((lines * k) as u64).max(*size as u64).min(max as u64) as u32;
            }
        };
        at_least(&mut sizes.tile, 2.5, used.tile);
        at_least(&mut sizes.seg_counts, 0.6, used.seg_counts);
        at_least(&mut sizes.segments, 0.6, used.segments);
        at_least(&mut sizes.ptcl, 1.0, used.ptcl);
        at_least(&mut sizes.binning, 0.05, used.binning);
        // vello writes segments where path counting reserved seg_counts, without a bounds
        // check of its own: a smaller segments buffer corrupts the frame (or hangs the GPU).
        sizes.segments = sizes.segments.max(sizes.seg_counts);
        // `blend_spill` is only incremented for tiles with >4 nested clips/groups (`coarse.wgsl`),
        // so `used.blend == 0` is normal and must not grow on unrelated stage overflows. Each
        // element is a `u32` (4 bytes, 1/6 of a 24-byte line), so `max * 6` stays in one binding.
        let blend_cap = (max as u64 * 6).min((u32::MAX / 4) as u64);
        if used.blend as u64 * 4 >= sizes.blend as u64 * 3 {
            sizes.blend = ((used.blend as f64 * 1.5) as u64).max(sizes.blend as u64).min(blend_cap) as u32;
        }
        *quiet_frames = 0;
        let grew = size_key(sizes) != size_key(&before_growth);
        if !grew || work_bytes_of(sizes, ptcl_fixed) > MAX_WORK_BYTES {
            // Past the budget, or nothing could grow (e.g. clamped at the device binding limit):
            // send the page to the CPU instead of retrying forever or taking gigabytes of VRAM.
            *over = true;
            *sizes = before_growth;
        }
    } else {
        // Fitted: remember the peak, and once 60 frames in a row left at least half of some
        // buffer empty, trim every buffer to 2x its peak (not below the floor).
        for (p, u) in [(&mut peak.lines, used.lines), (&mut peak.binning, used.binning), (&mut peak.tile, used.tile), (&mut peak.seg_counts, used.seg_counts), (&mut peak.segments, used.segments), (&mut peak.ptcl, used.ptcl), (&mut peak.blend, used.blend)] {
            *p = (*p).max(u);
        }
        let pairs = [(sizes.lines, used.lines), (sizes.binning, used.binning), (sizes.tile, used.tile), (sizes.seg_counts, used.seg_counts), (sizes.segments, used.segments), (sizes.ptcl, used.ptcl)];
        let blend_roomy = sizes.blend > FLOOR.blend && (used.blend as u64) * 2 < sizes.blend as u64;
        let roomy = blend_roomy || pairs.iter().any(|&(size, used)| (used as u64) * 2 < size as u64 && size > FLOOR.lines.min(FLOOR.ptcl));
        *quiet_frames = if roomy { *quiet_frames + 1 } else { 0 };
        if *quiet_frames >= 60 {
            let p = *peak;
            for (size, pk, floor) in [
                (&mut sizes.lines, p.lines, FLOOR.lines),
                (&mut sizes.binning, p.binning, FLOOR.binning),
                (&mut sizes.tile, p.tile, FLOOR.tile),
                (&mut sizes.seg_counts, p.seg_counts, FLOOR.seg_counts),
                (&mut sizes.segments, p.segments, FLOOR.segments),
                (&mut sizes.ptcl, p.ptcl, FLOOR.ptcl),
                (&mut sizes.blend, p.blend, FLOOR.blend),
            ] {
                *size = pk.saturating_mul(2).max(floor).min(*size);
            }
            sizes.segments = sizes.segments.max(sizes.seg_counts);
            *peak = ZERO_SIZES;
            *quiet_frames = 0;
        }
    }
    fit
}
/// Words of command list vello reserves per tile (`PTCL_INITIAL_ALLOC` in its shaders).
const PTCL_INITIAL_ALLOC: u64 = 64;
/// Retries of a frame that ran out of room, when the caller waits for the result.
const RETRIES: usize = 12;

impl Renderer {
    pub fn new(device: &wgpu::Device) -> Result<Self> {
        Self::with_cache(device, None)
    }

    /// [`Renderer::new`], compiling the pipelines on several threads and through `cache` (a
    /// `wgpu::PipelineCache` loaded from an earlier run's [`PipelineCache::get_data`]; pass
    /// `None` when the device lacks `Features::PIPELINE_CACHE`). With a valid cache this takes
    /// milliseconds instead of a second or more.
    pub fn with_cache(device: &wgpu::Device, cache: Option<wgpu::PipelineCache>) -> Result<Self> {
        let vello = vello::Renderer::new(
            device,
            vello::RendererOptions {
                antialiasing_support: vello::AaSupport::area_only(),
                num_init_threads: None,
                pipeline_cache: cache,
                ..Default::default()
            },
        )
        .map_err(|e| Error::new(ErrorKind::Render, format!("GPU renderer: {e}")))?;
        // The largest element is 24 bytes (a line); stay inside one binding.
        let max_elems = (device.limits().max_storage_buffer_binding_size / 24).min(1 << 28) as u32;
        Ok(Self { vello, frame: vello::Scene::new(), sizes: DEFAULT_SIZES, max_elems, quiet_frames: 0, peak: ZERO_SIZES, ptcl_fixed: 0, submitted: None, frames: 0, over: false, failed: false, expects_work: false })
    }

    /// Fold the GPU's report on a frame into the buffer sizes. True when the frame fit.
    fn account(&mut self, used: BumpAllocators) -> bool {
        account_sizes(&mut self.sizes, &mut self.peak, &mut self.quiet_frames, &mut self.over, self.max_elems, self.ptcl_fixed, used)
    }

    /// Before drawing new scenes, raise the work buffers to what `segments` path segments and
    /// `page_tiles` visible 16x16 page tiles usually need (measured on maps and text: lines
    /// 1.7-2.8x segments, tiles 6-9.4x plus ~3 full-page tile passes for paper fill, isolated
    /// layer, and page clip), so a page's first frame doesn't retry. The trim after a complete
    /// frame takes back the excess.
    fn presize(&mut self, segments: u64, page_tiles: u64, ptcl_fixed: u64) {
        presize_sizes(&mut self.sizes, self.max_elems, ptcl_fixed, segments, page_tiles);
    }

    /// Size the work buffers at 1.5x what a complete frame used, and let go of the larger ones
    /// kept from before (a settled view keeps only what it needs; growing back costs a retry).
    fn trim_to(&mut self, used: BumpAllocators) {
        let s = &mut self.sizes;
        let before = *s;
        for (size, used, floor) in [
            (&mut s.lines, used.lines, FLOOR.lines),
            (&mut s.binning, used.binning, FLOOR.binning),
            (&mut s.tile, used.tile, FLOOR.tile),
            (&mut s.seg_counts, used.seg_counts, FLOOR.seg_counts),
            (&mut s.segments, used.segments, FLOOR.segments),
            (&mut s.ptcl, used.ptcl, FLOOR.ptcl),
            (&mut s.blend, used.blend, FLOOR.blend),
        ] {
            *size = used.saturating_mul(2).max(floor).min(*size);
        }
        // ptcl overflows leave the fine stage reading partial command lists: keep it roomy.
        s.ptcl = used.ptcl.saturating_mul(3).max(FLOOR.ptcl).min(before.ptcl).max(s.ptcl);
        s.segments = s.segments.max(s.seg_counts);
        if size_key(&self.sizes) != size_key(&before) {
            self.vello.free_pooled_buffers();
        }
    }

    /// Whether the last frame was complete: `Some(false)` when it ran out of room (draw it
    /// again; the buffers have grown). `None` while the GPU hasn't reported (`wait`: block
    /// until it has).
    pub fn last_frame_ok(&mut self, gpu: &Gpu, wait: bool) -> Option<bool> {
        let used = self.vello.bump_usage(&gpu.device, wait.then_some(WATCHDOG))?;
        self.submitted = None;
        let expects_work = std::mem::replace(&mut self.expects_work, false);
        if expects_work && bump_report_empty(&used) {
            self.failed = true;
            return Some(false);
        }
        let ok = self.account(used);
        if std::env::var_os("READER_GPU_DEBUG").is_some() {
            eprintln!("gpu work buffers: used {:?}\n  sizes now {:?}", used, self.sizes);
        }
        self.failed = !ok;
        Some(ok)
    }

    /// The last frame was submitted more than [`WATCHDOG`] ago and the GPU hasn't finished it:
    /// treat the device as unusable (draw with the CPU).
    pub fn stalled(&self) -> bool {
        self.submitted.is_some_and(|t| t.elapsed() > WATCHDOG)
    }

    /// Bytes of GPU work buffers the next frame will use.
    pub fn work_bytes(&self) -> u64 {
        work_bytes_of(&self.sizes, self.ptcl_fixed)
    }

    /// Draw `pages` over `background` into `target` (a view of a [`target_texture`] of
    /// `width` x `height`). Each page is clipped to its bounds (and optional [`Placement::clip`])
    /// and drawn on its theme's paper. Submits the work; it hasn't finished when this returns.
    pub fn render(&mut self, gpu: &Gpu, target: &wgpu::TextureView, width: u32, height: u32, background: Color, pages: &[Placement<'_>]) -> Result<()> {
        if self.over {
            self.over = false;
            return Err(too_big());
        }
        self.frame.reset();
        let mut expects_work = false;
        for p in pages {
            let Some((visible, clip, bounds)) = p.visible(width, height) else {
                continue;
            };
            expects_work |= visible.width() >= 1.0 && visible.height() >= 1.0;
            let [r, g, b, a] = p.scene.theme().paper();
            let paper = peniko::Brush::Solid(Color::from_rgba8(r, g, b, a));
            // Axis-aligned transforms (including 90°/270° rotations) map the page rectangle onto
            // `bounds` directly, so intersecting with `clip` needs only one clip rectangle. Only
            // an oblique or sheared placement that actually exceeds `clip` pushes an outer layer
            // clipped to integer-aligned `clip`, avoiding double anti-aliasing on page edges.
            let [a, b, c, d, _, _] = p.transform.as_coeffs();
            let scale_max = a.abs().max(b.abs()).max(c.abs()).max(d.abs());
            let eps = scale_max * 1e-12;
            let aligned = (b.abs() <= eps && c.abs() <= eps) || (a.abs() <= eps && d.abs() <= eps);
            let outer_clip = !aligned
                && p.clip.is_some()
                && (bounds.x0 < clip.x0 || bounds.y0 < clip.y0 || bounds.x1 > clip.x1 || bounds.y1 > clip.y1);
            let (transform, page) = if aligned {
                (Affine::IDENTITY, visible)
            } else {
                if outer_clip {
                    self.frame.push_layer(Fill::NonZero, peniko::BlendMode::default(), 1.0, Affine::IDENTITY, &clip);
                }
                (p.transform, Rect::new(0.0, 0.0, p.scene.size.0 as f64, p.scene.size.1 as f64))
            };
            // CPU TargetInit::Clear composites the page over isolated paper. Putting
            // paper inside the group instead adds it to every top-level Screen highlight.
            self.frame.fill(Fill::NonZero, transform, &paper, None, &page);
            self.frame.push_layer(Fill::NonZero, peniko::BlendMode::default(), 1.0, transform, &page);
            self.frame.append(&p.scene.scene, Some(p.transform * Affine::scale(1.0 / p.scene.scale as f64)));
            self.frame.pop_layer();
            if outer_clip {
                self.frame.pop_layer();
            }
        }
        // Learn from the previous frame first, if its report is in.
        self.last_frame_ok(gpu, false);
        if self.over {
            self.over = false;
            return Err(too_big());
        }
        let params = vello::RenderParams { base_color: background, width, height, antialiasing_method: vello::AaConfig::Area };
        // The command list starts with a fixed allocation per 16x16 tile of the target; the
        // GPU reports only the dynamic part, which is what `sizes.ptcl` tracks.
        let tiles = width.div_ceil(16) as u64 * height.div_ceil(16) as u64;
        let ptcl = (tiles * PTCL_INITIAL_ALLOC + self.sizes.ptcl as u64).min(self.max_elems as u64 * 6) as u32;
        let sizes = BumpAllocators { ptcl, ..self.sizes };
        self.ptcl_fixed = tiles * PTCL_INITIAL_ALLOC;
        self.frames += 1;
        if self.submitted.is_none() {
            self.submitted = Some(std::time::Instant::now());
        }
        self.vello
            .render_to_texture_sized(&gpu.device, &gpu.queue, &self.frame, target, &params, &sizes)
            .map_err(|e| Error::new(ErrorKind::Render, format!("GPU render: {e}")))?;
        self.expects_work = expects_work && self.frame.encoding().n_path_segments > 0;
        Ok(())
    }

    /// Give back the work buffers and the reusable frame scene; the next render allocates them
    /// again.
    pub fn free_work(&mut self) {
        self.vello.free_pooled_buffers();
        self.frame = vello::Scene::new();
    }

    /// Release cached GPU resources and the CPU-side reusable `frame` scene capacity. When
    /// `drop_atlas`, the image atlas is dropped too. Returns `true` only if GPU resources
    /// (pooled buffers or the image atlas) were dropped, matching `rune::Compositor::trim_caches`
    /// so the caller can decide whether to poll the GPU device; clearing `frame` alone does not
    /// report a drop. `sizes` stays: it costs no memory and lets a zoomed view draw again
    /// without an overflow retry while the buffers themselves are gone.
    pub fn trim_caches(&mut self, drop_atlas: bool) -> bool {
        let mut freed = self.vello.free_pooled_buffers();
        self.frame = vello::Scene::new();
        if drop_atlas {
            freed |= self.vello.free_image_atlas();
        }
        freed
    }

    /// Forget a superseded frame's pending bump readback and overflow flag so it cannot fail an
    /// unrelated page drawn later (for example after leaving page-grid view or switching tabs).
    pub fn discard_pending(&mut self) {
        self.over = false;
        self.failed = false;
        self.expects_work = false;
        self.submitted = None;
        self.vello.discard_pending_bump();
    }

    /// [`Renderer::render`], then wait for the GPU and draw again (with larger work
    /// buffers) until the frame is complete.
    pub fn render_complete(&mut self, gpu: &Gpu, target: &wgpu::TextureView, width: u32, height: u32, background: Color, pages: &[Placement<'_>]) -> Result<()> {
        self.discard_pending();
        let (mut segments, mut page_tiles) = (0u64, 0u64);
        for p in pages {
            if let Some((visible, _, _)) = p.visible(width, height) {
                segments = segments.saturating_add(p.scene.segments() as u64);
                page_tiles = page_tiles.saturating_add(visible_tile_count(visible));
            }
        }
        let ptcl_fixed = width.div_ceil(16) as u64 * height.div_ceil(16) as u64 * PTCL_INITIAL_ALLOC;
        self.presize(segments, page_tiles, ptcl_fixed);
        let mut last_empty = false;
        for _ in 0..RETRIES {
            self.render(gpu, target, width, height, background, pages)?;
            let used = self.vello.bump_usage(&gpu.device, Some(WATCHDOG));
            let Some(used) = used else {
                self.discard_pending();
                return Err(timed_out());
            };
            self.submitted = None;
            let expects_work = std::mem::replace(&mut self.expects_work, false);
            if std::env::var_os("READER_GPU_DEBUG").is_some() {
                eprintln!("gpu work buffers: used {used:?}\n  sizes were {:?}", self.sizes);
            }
            // Every visible >= 1x1 px page fills its paper rectangle, so a completed coarse pass
            // always records non-zero lines/bins/tiles. An all-zero report means the readback copy
            // did not land; retry instead of treating `failed == 0` as a finished frame.
            if expects_work && bump_report_empty(&used) {
                self.failed = true;
                last_empty = true;
                continue;
            }
            last_empty = false;
            if !self.account(used) {
                self.failed = true;
                if self.over {
                    self.over = false;
                    return Err(too_big());
                }
                continue;
            }
            self.failed = false;
            self.trim_to(used);
            return Ok(());
        }
        Err(if last_empty { empty_report() } else { too_big() })
    }

    /// Run an end-to-end 64x64 GPU self-test exercising Vello compute rasterisation (paper fill,
    /// solid rect, cubic Bezier path, nested semi-transparent layer, diagonal anti-aliased stroke)
    /// followed immediately by `Presenter` compositing onto a white-cleared render target of
    /// `surface_format` with no intermediate readback in between. Fails if any GPU validation
    /// error occurs or if either the rendered or presented pixels diverge from expected geometry.
    pub fn self_test(&mut self, gpu: &Gpu, presenter: &mut Presenter, surface_format: wgpu::TextureFormat) -> Result<()> {
        // The 64x64 self-test runs through `render_complete`, whose `trim_to` would shrink
        // `self.sizes` from `DEFAULT_SIZES` down to `FLOOR` (32k tiles) and force the first
        // high-DPI page render (~43k tiles at 2360x1720) to overflow `STAGE_TILE_ALLOC` and retry.
        let saved = (self.sizes, self.peak, self.quiet_frames, self.ptcl_fixed);
        let res = selftest::run(self, gpu, presenter, surface_format);
        self.discard_pending();
        (self.sizes, self.peak, self.quiet_frames, self.ptcl_fixed) = saved;
        self.free_work();
        res
    }
}

/// How long a frame may take on the GPU before the device counts as stuck. A frame takes
/// 1-40 ms; a stuck one would otherwise freeze the window (macOS resets the GPU only after
/// seconds), so the app draws with the CPU instead.
pub const WATCHDOG: std::time::Duration = std::time::Duration::from_secs(2);

/// Most GPU work-buffer memory a frame may take (the USGS map at full screen takes ~230 MB).
const MAX_WORK_BYTES: u64 = 1 << 30;

fn too_big() -> Error {
    Error::new(ErrorKind::Render, "the page needs more GPU memory than allowed (1 GB of work buffers)")
}

fn timed_out() -> Error {
    Error::new(ErrorKind::Render, format!("the GPU didn't finish a frame within {} s", WATCHDOG.as_secs()))
}

fn empty_report() -> Error {
    Error::new(ErrorKind::Render, "the GPU returned an empty work-buffer report")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn account_marks_over_when_overflow_cannot_grow() {
        let max = 1 << 20;
        let mut sizes = BumpAllocators { failed: 0, binning: max, ptcl: max, tile: max, seg_counts: max, segments: max, blend: max * 6, lines: max };
        let before = sizes;
        let mut peak = ZERO_SIZES;
        let mut quiet = 5;
        let mut over = false;
        let used = BumpAllocators { failed: 1, binning: max * 2, ptcl: max * 2, tile: max * 2, seg_counts: max * 2, segments: max * 2, blend: 0, lines: max * 2 };
        assert!(!account_sizes(&mut sizes, &mut peak, &mut quiet, &mut over, max, 0, used));
        assert!(over, "clamped overflow must mark over instead of looping forever");
        assert_eq!(size_key(&sizes), size_key(&before));
        assert_eq!(quiet, 0);

        // Overflow reported while every tracked stage is non-zero and well below 75%: nothing grows.
        let mut sizes = DEFAULT_SIZES;
        let mut over = false;
        let used = BumpAllocators { failed: 1, binning: 10, ptcl: 10, tile: 10, seg_counts: 10, segments: 10, blend: 10, lines: 10 };
        assert!(!account_sizes(&mut sizes, &mut peak, &mut quiet, &mut over, 1 << 24, 0, used));
        assert!(over, "unchanged sizes on failure must mark over");
        assert_eq!(size_key(&sizes), size_key(&DEFAULT_SIZES));
    }

    #[test]
    fn account_grows_and_trims_blend_spill_and_caps_at_limit() {
        let max = 1 << 20; // blend_cap = 6 * (1 << 20)
        let mut sizes = DEFAULT_SIZES;
        let mut peak = ZERO_SIZES;
        let mut quiet = 0;
        let mut over = false;
        let used = BumpAllocators { failed: 1, binning: 10, ptcl: 10, tile: 10, seg_counts: 10, segments: 10, blend: 1 << 21, lines: 10 };
        assert!(!account_sizes(&mut sizes, &mut peak, &mut quiet, &mut over, max, 0, used));
        assert!(!over, "blend_spill overflow below cap should grow and retry");
        assert!(sizes.blend > used.blend);
        assert_eq!(sizes.lines, DEFAULT_SIZES.lines);

        // Growing past blend_cap stops once clamped at blend_cap.
        sizes.blend = max * 6;
        let huge = BumpAllocators { blend: max * 8, ..used };
        assert!(!account_sizes(&mut sizes, &mut peak, &mut quiet, &mut over, max, 0, huge));
        assert!(over, "blend_spill overflow at binding cap must mark over");
        assert_eq!(sizes.blend, max * 6);

        // 60 quiet frames with no blend spill trim blend back to FLOOR.blend.
        let mut over = false;
        let calm = BumpAllocators { failed: 0, binning: 10, ptcl: 10, tile: 10, seg_counts: 10, segments: 10, blend: 0, lines: 10 };
        for _ in 0..60 {
            assert!(account_sizes(&mut sizes, &mut peak, &mut quiet, &mut over, max, 0, calm));
        }
        assert_eq!(sizes.blend, FLOOR.blend);

        // Exceeding MAX_WORK_BYTES marks over and reverts sizes.
        let mut sizes = DEFAULT_SIZES;
        let mut over = false;
        let over_budget = BumpAllocators { failed: 1, binning: 10, ptcl: 10, tile: 10, seg_counts: 10, segments: 10, blend: 1 << 29, lines: 10 };
        assert!(!account_sizes(&mut sizes, &mut peak, &mut quiet, &mut over, 1 << 28, 0, over_budget));
        assert!(over);
        assert_eq!(size_key(&sizes), size_key(&DEFAULT_SIZES));
    }

    #[test]
    fn presize_covers_sparse_high_dpi_page_tiles_and_empty_report_is_detected() {
        // A sparse 1-page PDF (844 segments) clipped to [40, 168, 2321, 1704] inside a 2360x1720
        // target uses ~43.5k tiles across paper fill, isolated layer, page clip, and glyphs.
        let mut sizes = FLOOR;
        let page_tiles = visible_tile_count(Rect::new(40.0, 168.0, 2321.0, 1704.0));
        assert_eq!(page_tiles, 144 * 97);
        presize_sizes(&mut sizes, 1 << 24, 0, 844, page_tiles);
        assert!(sizes.tile > 43_461, "expected tile presize > 43461, got {}", sizes.tile);

        // Exceeding MAX_WORK_BYTES leaves sizes unchanged.
        let mut capped = FLOOR;
        presize_sizes(&mut capped, 1 << 28, 0, 0, 1 << 27);
        assert_eq!(size_key(&capped), size_key(&FLOOR));

        assert!(bump_report_empty(&ZERO_SIZES));
        assert!(!bump_report_empty(&BumpAllocators { failed: 2, ..ZERO_SIZES }));
        assert!(!bump_report_empty(&BumpAllocators { lines: 4, ..ZERO_SIZES }));
        assert!(!bump_report_empty(&BumpAllocators { tile: 1, ..ZERO_SIZES }));
        assert!(!bump_report_empty(&BumpAllocators { binning: 1, ..ZERO_SIZES }));
    }

    /// Forces a `STAGE_TILE_ALLOC` overflow (so `path_tiling_setup` sets `indirect = (0, 1, 1)` and
    /// `ptcl[0] = !0`) on a top-clipped page and verifies the post-fine bump readback reports the
    /// overflow, grows `sizes.tile`, and retries to opaque inked pixels. Opt-in via `READER_TEST_GPU=1`.
    #[cfg(not(target_arch = "wasm32"))]
    #[test]
    fn tile_overflow_on_clipped_page_is_reported_and_retried_to_ink() {
        if std::env::var_os("READER_TEST_GPU").is_none() {
            return;
        }
        rune_render_core::register_wgsl_compiler();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
        let adapter = rune_core::task::block_on(instance.request_adapter(&Default::default())).unwrap();
        let (device, queue) = rune_core::task::block_on(adapter.request_device(&Default::default())).unwrap();
        let gpu = Gpu { device, queue, adapter: adapter.get_info().name };
        let mut renderer = Renderer::new(&gpu.device).unwrap();

        let scene = selftest::self_test_scene();
        let (w, h) = (256u32, 256u32);
        let target = target_texture(&gpu.device, w, h);
        let view = target.create_view(&Default::default());
        // Simulate a restored non-zero page_offset: page starts above the clip's top edge.
        let placement = Placement {
            scene: &scene,
            transform: Affine::translate((0.0, -12.0)) * Affine::scale(4.0),
            clip: Some(Rect::new(0.0, 16.0, w as f64, h as f64)),
        };

        // Force STAGE_TILE_ALLOC overflow on the first submission (16x16 grid needs >> 4 tiles).
        renderer.sizes.tile = 4;
        renderer.render(&gpu, &view, w, h, Color::TRANSPARENT, &[placement]).unwrap();
        assert_eq!(renderer.last_frame_ok(&gpu, true), Some(false), "overflow must not be masked by a zeroed bump readback");
        assert!(renderer.sizes.tile > 4, "tile buffer should grow after overflow, stayed {}", renderer.sizes.tile);

        // Also force `render_complete`'s own `STAGE_TILE_ALLOC` retry loop: each full-page rect
        // adds only 4 segments (+40 presized tiles) while occupying ~240 tiles on a 256x256 target,
        // so 10 stacked rects overflow the presized tile buffer on attempt 1 and must retry.
        let mut heavy = selftest::self_test_scene();
        for _ in 0..10 {
            heavy.scene.fill(Fill::NonZero, Affine::IDENTITY, Color::from_rgba8(20, 40, 80, 16), None, &Rect::new(0.0, 0.0, 64.0, 64.0));
        }
        let retry_placement = Placement { scene: &heavy, ..placement };
        renderer.sizes.tile = 4;
        let frames_before = renderer.frames;
        renderer.render_complete(&gpu, &view, w, h, Color::TRANSPARENT, &[retry_placement]).unwrap();
        assert!(renderer.frames >= frames_before + 2, "render_complete must retry after overflow (ran {} frame(s))", renderer.frames - frames_before);
        let bpr = w * 4;
        let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label: None,
            size: (bpr * h) as u64,
            usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
            mapped_at_creation: false,
        });
        let mut enc = gpu.device.create_command_encoder(&Default::default());
        enc.copy_texture_to_buffer(
            target.as_image_copy(),
            wgpu::TexelCopyBufferInfo { buffer: &staging, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(bpr), rows_per_image: None } },
            target.size(),
        );
        gpu.queue.submit([enc.finish()]);
        let slice = staging.slice(..);
        slice.map_async(wgpu::MapMode::Read, |r| r.unwrap());
        let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(WATCHDOG) });
        let data = slice.get_mapped_range().unwrap();
        let (mut opaque, mut non_white) = (0usize, 0usize);
        for y in 20..240usize {
            for x in 8..248usize {
                let i = y * bpr as usize + x * 4;
                if data[i + 3] == 255 {
                    opaque += 1;
                    if data[i] < 240 || data[i + 1] < 240 || data[i + 2] < 240 {
                        non_white += 1;
                    }
                }
            }
        }
        drop(data);
        staging.unmap();
        assert!(opaque > 40_000, "expected opaque rendered page inside clip, got {opaque}");
        assert!(non_white > 100, "expected rendered non-white ink inside clip, got {non_white}");
    }
}
