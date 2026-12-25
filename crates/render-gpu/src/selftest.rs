//! End-to-end GPU page renderer + presenter self-test.
//!
//! Renders a deterministic 64x64 vector test scene through the exact `Renderer::render_complete`
//! compute path (paper fill, isolated page layer, solid filled rect, cubic Bezier curve, nested
//! semi-transparent layer, and diagonal anti-aliased stroke), then immediately composites it
//! through `Presenter::prepare` + `Presenter::draw` into a render-attachment texture cleared to
//! white — with no intermediate readback of the target texture in between — so both the Vello
//! compute stages and the direct UAV -> SRV transition + Presenter shader are verified before the
//! app ever switches off CPU tiles.

use crate::{Clip, Gpu, PageScene, Placement, Presenter, Renderer, TARGET_FORMAT, WATCHDOG, scene_bytes, target_texture};
use reader_core::display::vello_cpu::kurbo::{Affine, BezPath, Rect, Stroke};
use reader_core::display::vello_cpu::peniko::{BlendMode, Color, Fill};
use reader_core::{Error, ErrorKind, PageTheme, Result};
use std::sync::Arc;
use std::sync::atomic::{AtomicU8, Ordering};

/// Width and height of the self-test target in pixels. `64 * 4 = 256` bytes per row matches
/// `wgpu::COPY_BYTES_PER_ROW_ALIGNMENT` exactly with zero row padding.
pub const SELF_TEST_SIZE: u32 = 64;

const ROW_BYTES: u32 = SELF_TEST_SIZE * 4;
const IMAGE_BYTES: u64 = ROW_BYTES as u64 * SELF_TEST_SIZE as u64;

fn fail(msg: impl Into<String>) -> Error {
    Error::new(ErrorKind::Render, format!("GPU page self-test failed: {}", msg.into()))
}

/// Build the deterministic 64x64 vector test scene exercising:
/// 1. Solid dark filled rectangle at `(6..26, 6..26)` (`#101010`),
/// 2. Closed cubic Bezier curve centered at `(46, 18)` radius `10` (`#122850`),
/// 3. Nested semi-transparent layer (`alpha = 0.5`) at `(10..34, 32..54)` (`#148cdc`),
/// 4. Diagonal stroked line `(38, 56) -> (58, 34)` width `2.5` (`#801818`),
/// 5. Clear white paper corners (`(2, 2)` and `(58, 58)`).
pub(crate) fn self_test_scene() -> PageScene {
    let mut scene = vello::Scene::new();

    // 1. Solid dark filled rectangle.
    scene.fill(
        Fill::NonZero,
        Affine::IDENTITY,
        Color::from_rgba8(16, 16, 16, 255),
        None,
        &Rect::new(6.0, 6.0, 26.0, 26.0),
    );

    // 2. Closed cubic Bezier circle-like path centered at (46, 18), radius 10.
    let (cx, cy, r) = (46.0, 18.0, 10.0);
    let k = 0.552_284_75 * r;
    let mut blob = BezPath::new();
    blob.move_to((cx + r, cy));
    blob.curve_to((cx + r, cy + k), (cx + k, cy + r), (cx, cy + r));
    blob.curve_to((cx - k, cy + r), (cx - r, cy + k), (cx - r, cy));
    blob.curve_to((cx - r, cy - k), (cx - k, cy - r), (cx, cy - r));
    blob.curve_to((cx + k, cy - r), (cx + r, cy - k), (cx + r, cy));
    blob.close_path();
    scene.fill(Fill::NonZero, Affine::IDENTITY, Color::from_rgba8(18, 40, 80, 255), None, &blob);

    // 3. Nested semi-transparent isolated layer (exercises clip/blend_stack in fine.wgsl).
    let layer_rect = Rect::new(10.0, 32.0, 34.0, 54.0);
    scene.push_layer(Fill::NonZero, BlendMode::default(), 0.5, Affine::IDENTITY, &layer_rect);
    scene.fill(Fill::NonZero, Affine::IDENTITY, Color::from_rgba8(20, 140, 220, 255), None, &layer_rect);
    scene.pop_layer();

    // 4. Diagonal anti-aliased stroke.
    let mut diag = BezPath::new();
    diag.move_to((38.0, 56.0));
    diag.line_to((58.0, 34.0));
    scene.stroke(
        &Stroke::new(2.5),
        Affine::IDENTITY,
        Color::from_rgba8(128, 24, 24, 255),
        None,
        &diag,
    );

    let bytes = scene_bytes(&scene);
    PageScene {
        scene,
        photos: Vec::new(),
        page: 0,
        theme: PageTheme::Original,
        scale: 1.0,
        size: (SELF_TEST_SIZE as f32, SELF_TEST_SIZE as f32),
        fallback: None,
        bytes,
        dropped: 0,
    }
}

/// Format used for the readback present target. Supports the four standard 8-bit swapchain
/// formats directly; exotic formats (e.g. `Rgba16Float`) pre-warm their pipeline and verify pixel
/// output through `TARGET_FORMAT`.
fn present_readback_format(surface_format: wgpu::TextureFormat) -> (wgpu::TextureFormat, bool) {
    match surface_format {
        wgpu::TextureFormat::Rgba8Unorm => (surface_format, false),
        wgpu::TextureFormat::Rgba8UnormSrgb => (surface_format, false),
        wgpu::TextureFormat::Bgra8Unorm => (surface_format, true),
        wgpu::TextureFormat::Bgra8UnormSrgb => (surface_format, true),
        _ => (TARGET_FORMAT, false),
    }
}

fn pixel(buf: &[u8], width: u32, x: u32, y: u32) -> [u8; 4] {
    let i = ((y * width + x) * 4) as usize;
    [buf[i], buf[i + 1], buf[i + 2], buf[i + 3]]
}

/// Verify pixel invariants on `target_rgba` (from Vello) and `presented_rgba` (from `Presenter`,
/// normalized to RGBA8) for the deterministic 64x64 self-test scene.
pub fn verify_self_test_pixels(target_rgba: &[u8], presented_rgba: &[u8], width: u32, height: u32) -> Result<()> {
    let expected_len = (width as usize)
        .checked_mul(height as usize)
        .and_then(|n| n.checked_mul(4))
        .ok_or_else(|| fail("dimensions overflow"))?;
    if width != SELF_TEST_SIZE || height != SELF_TEST_SIZE {
        return Err(fail(format!("expected {SELF_TEST_SIZE}x{SELF_TEST_SIZE}, got {width}x{height}")));
    }
    if target_rgba.len() != expected_len || presented_rgba.len() != expected_len {
        return Err(fail(format!(
            "unexpected buffer sizes: target={}, presented={}, expected={expected_len}",
            target_rgba.len(),
            presented_rgba.len()
        )));
    }

    for (stage, img) in [("target", target_rgba), ("presented", presented_rgba)] {
        // 1. Paper corners must be opaque white.
        for (x, y) in [(2, 2), (58, 58)] {
            let p = pixel(img, width, x, y);
            if !(p[0] >= 248 && p[1] >= 248 && p[2] >= 248 && p[3] >= 250) {
                return Err(fail(format!("{stage} paper pixel at ({x},{y}) was {p:?}, expected white")));
            }
        }

        // 2. Solid dark filled rect interior must be genuinely dark and opaque.
        let dark = pixel(img, width, 16, 16);
        if !(dark[0] <= 24 && dark[1] <= 24 && dark[2] <= 24 && dark[3] >= 250) {
            return Err(fail(format!("{stage} dark rect pixel at (16,16) was {dark:?}, expected dark fill")));
        }

        // 3. Cubic Bezier curve interior must be deep navy (also catches R/B channel swaps).
        let curve = pixel(img, width, 46, 18);
        if !(curve[0] <= 32 && curve[1] <= 54 && (64..=96).contains(&curve[2]) && curve[2] >= curve[0].saturating_add(40) && curve[3] >= 250) {
            return Err(fail(format!("{stage} Bezier curve pixel at (46,18) was {curve:?}, expected dark navy")));
        }

        // 4. Nested 50% alpha layer over white paper (~[138, 198, 238, 255]).
        let blend = pixel(img, width, 22, 43);
        if !((118..=158).contains(&blend[0])
            && (178..=218).contains(&blend[1])
            && (218..=254).contains(&blend[2])
            && blend[2] >= blend[0].saturating_add(70)
            && blend[3] >= 250)
        {
            return Err(fail(format!("{stage} semi-transparent layer pixel at (22,43) was {blend:?}, expected blended blue")));
        }

        // 5. Diagonal stroke must produce both dark crimson core pixels and anti-aliased edge pixels.
        let mut core_pixels = 0u32;
        let mut aa_pixels = 0u32;
        for y in 32..58 {
            for x in 36..60 {
                let p = pixel(img, width, x, y);
                if p[3] < 250 {
                    return Err(fail(format!("{stage} stroke region pixel at ({x},{y}) had low alpha {p:?}")));
                }
                if p[0] >= 100 && p[1] <= 80 && p[2] <= 80 && p[0] >= p[2].saturating_add(40) {
                    core_pixels += 1;
                } else if p[0] >= p[1].saturating_add(15) && p[1] > 45 && p[1] < 235 {
                    aa_pixels += 1;
                }
            }
        }
        if core_pixels < 15 || aa_pixels < 10 {
            return Err(fail(format!(
                "{stage} diagonal stroke check failed: core_pixels={core_pixels} (need >=15), aa_pixels={aa_pixels} (need >=10)"
            )));
        }
    }

    // 6. Presented output must match Vello's target texture (allows <= 4 LSB for sRGB round-trip).
    let mut max_diff = 0u8;
    let mut worst_at = (0u32, 0u32);
    for y in 0..height {
        for x in 0..width {
            let a = pixel(target_rgba, width, x, y);
            let b = pixel(presented_rgba, width, x, y);
            let d = a.into_iter().zip(b).map(|(u, v)| u.abs_diff(v)).max().unwrap_or(0);
            if d > max_diff {
                max_diff = d;
                worst_at = (x, y);
            }
        }
    }
    if max_diff > 4 {
        let a = pixel(target_rgba, width, worst_at.0, worst_at.1);
        let b = pixel(presented_rgba, width, worst_at.0, worst_at.1);
        return Err(fail(format!(
            "presenter output diverged from target at ({},{}): target={a:?}, presented={b:?}, max_diff={max_diff}",
            worst_at.0, worst_at.1
        )));
    }

    Ok(())
}

/// Run the full end-to-end GPU self-test on `renderer` and `presenter` for `surface_format`.
pub(crate) fn run(renderer: &mut Renderer, gpu: &Gpu, presenter: &mut Presenter, surface_format: wgpu::TextureFormat) -> Result<()> {
    if gpu.device.is_lost() {
        return Err(fail("GPU device lost before self-test"));
    }
    let errors_before = gpu.device.error_gen();

    let (present_format, swap_rb) = present_readback_format(surface_format);
    if present_format != surface_format {
        // Pre-compile the real window format's pipeline too so any shader/PSO failure is caught
        // before installing the renderer.
        presenter.ensure_pipeline(&gpu.device, surface_format);
    }

    let scene = self_test_scene();
    let target = target_texture(&gpu.device, SELF_TEST_SIZE, SELF_TEST_SIZE);
    let target_view = target.create_view(&Default::default());
    let placement = Placement { scene: &scene, transform: Affine::IDENTITY, clip: None };

    // Step 1: Render through the exact `render_complete` compute path.
    renderer.render_complete(gpu, &target_view, SELF_TEST_SIZE, SELF_TEST_SIZE, Color::TRANSPARENT, &[placement])?;

    // Step 2: Immediately present into a render-attachment texture cleared to WHITE with NO
    // intermediate readback of `target`, exercising the live UAV -> SRV transition and Presenter
    // pipeline/bind-group/dynamic-offset path.
    let presented = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("reader-render-gpu self-test presented"),
        size: wgpu::Extent3d { width: SELF_TEST_SIZE, height: SELF_TEST_SIZE, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: present_format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let presented_view = presented.create_view(&Default::default());
    let quad = [0.0, 0.0, SELF_TEST_SIZE as f32, SELF_TEST_SIZE as f32];
    presenter.prepare(
        &gpu.device,
        &gpu.queue,
        &target_view,
        &[(quad, Clip::NONE)],
        (SELF_TEST_SIZE, SELF_TEST_SIZE),
        [0.0, 0.0],
        present_format.is_srgb(),
    );

    let staging = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: Some("reader-render-gpu self-test readback"),
        size: IMAGE_BYTES * 2,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });

    let mut enc = gpu.device.create_command_encoder(&wgpu::CommandEncoderDescriptor { label: Some("reader-render-gpu self-test") });
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("reader-render-gpu self-test present"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &presented_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::WHITE), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        presenter.draw(&gpu.device, &mut pass, present_format, 0);
    }
    // Copy presented FIRST, then target, into the single staging buffer.
    enc.copy_texture_to_buffer(
        presented.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(ROW_BYTES), rows_per_image: None },
        },
        presented.size(),
    );
    enc.copy_texture_to_buffer(
        target.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &staging,
            layout: wgpu::TexelCopyBufferLayout { offset: IMAGE_BYTES, bytes_per_row: Some(ROW_BYTES), rows_per_image: None },
        },
        target.size(),
    );
    gpu.queue.submit([enc.finish()]);
    presenter.clear_bind();

    // Step 3: Bounded readback with watchdog timeout so a stuck driver never hangs startup.
    let status = Arc::new(AtomicU8::new(0));
    let flag = status.clone();
    let slice = staging.slice(..);
    slice.map_async(wgpu::MapMode::Read, move |r| {
        flag.store(if r.is_ok() { 1 } else { 2 }, Ordering::Release);
    });
    let deadline = std::time::Instant::now() + WATCHDOG;
    loop {
        let state = status.load(Ordering::Acquire);
        if state != 0 {
            break;
        }
        if gpu.device.is_lost() {
            staging.unmap();
            return Err(fail("GPU device lost during self-test"));
        }
        let Some(remaining) = deadline.checked_duration_since(std::time::Instant::now()) else {
            break;
        };
        let _ = gpu.device.poll(wgpu::PollType::Wait { submission_index: None, timeout: Some(remaining) });
    }
    match status.load(Ordering::Acquire) {
        1 => {}
        2 => {
            staging.unmap();
            return Err(fail("staging buffer map_async failed"));
        }
        _ => {
            staging.unmap();
            return Err(fail(format!("readback did not finish within {} s", WATCHDOG.as_secs())));
        }
    }

    let (mut presented_rgba, target_rgba) = {
        let mapped = slice.get_mapped_range().map_err(|e| fail(format!("mapped range error: {e}")))?;
        let split = IMAGE_BYTES as usize;
        (mapped[..split].to_vec(), mapped[split..split * 2].to_vec())
    };
    staging.unmap();

    if gpu.device.is_lost() {
        return Err(fail("GPU device lost during self-test"));
    }
    if gpu.device.error_gen() != errors_before {
        return Err(fail("GPU device reported validation or shader error during self-test"));
    }

    if swap_rb {
        for px in presented_rgba.as_chunks_mut::<4>().0 {
            px.swap(0, 2);
        }
    }

    verify_self_test_pixels(&target_rgba, &presented_rgba, SELF_TEST_SIZE, SELF_TEST_SIZE)
}