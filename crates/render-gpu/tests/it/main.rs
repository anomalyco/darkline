use reader_core::display::{
    ListOptions,
    vello_cpu::{
        kurbo::{Affine, Rect},
        peniko::Color,
    },
};
use reader_core::{Bitmap, Document, PageTheme, Transform};
use reader_render_gpu::{Clip, Gpu, PageScene, Placement, Presenter, Renderer, TARGET_FORMAT, target_texture, wgpu};
use rune_core::task::block_on;

fn pixels(gpu: &Gpu, texture: &wgpu::Texture) -> Vec<u8> {
    let buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: 64 * 64 * 4,
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo {
            buffer: &buf,
            layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(256), rows_per_image: None },
        },
        texture.size(),
    );
    gpu.queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.unwrap());
    gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    slice.get_mapped_range().unwrap().to_vec()
}

/// PDF with coloured artwork plus a top-level Screen-blended highlight over text-like bars,
/// so the test checks both split-pane clipping and Screen highlight isolation over paper.
fn test_pdf() -> Document {
    // Keep page corner (12, 12) in top-down space (PDF y=52) clear paper, put red art in the
    // middle and a top-level Screen-blended highlight across PDF y=26..38 (top-down y=26..38).
    let stream = b"1 0 0 rg 16 16 24 10 re f\n\
                   0.1 0.1 0.1 rg 16 28 32 8 re f\n\
                   /GS1 gs 0.9 0.8 0.1 rg 16 26 32 12 re f\n";
    let pdf = format!(
        "%PDF-1.4\n\
1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n\
2 0 obj << /Type /Pages /Count 1 /Kids [3 0 R] >> endobj\n\
3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /ExtGState << /GS1 << /Type /ExtGState /BM /Screen /ca 0.5 >> >> >> /Contents 4 0 R >> endobj\n\
4 0 obj << /Length {} >> stream\n{}endstream\nendobj\n\
trailer << /Root 1 0 R /Size 5 >>\n\
%%EOF",
        stream.len(),
        std::str::from_utf8(stream).unwrap(),
    );
    Document::from_bytes(pdf.into_bytes(), None).unwrap()
}

/// Clamp a page quad to the same rounded integer clip partition as `PageCompositor`, and composite
/// every slot through `Presenter` into an offscreen render-pass target over a bright magenta clear
/// colour so any cross-pane bleed or fractional seam leak fails immediately.
fn present_all(
    gpu: &Gpu,
    presenter: &mut Presenter,
    src_view: &wgpu::TextureView,
    dst: &wgpu::Texture,
    dst_view: &wgpu::TextureView,
    slots: &[([f32; 4], [f32; 4])],
) -> Vec<u8> {
    let rects: Vec<([f32; 4], Clip)> = slots
        .iter()
        .map(|&(r, c)| {
            let clip_px = c.map(f32::round);
            let x0 = r[0].max(clip_px[0]);
            let y0 = r[1].max(clip_px[1]);
            let x1 = (r[0] + r[2]).min(clip_px[2]).max(x0);
            let y1 = (r[1] + r[3]).min(clip_px[3]).max(y0);
            ([x0, y0, x1, y1], Clip { rect: clip_px, radii: [0.0; 4] })
        })
        .collect();
    presenter.prepare(&gpu.device, &gpu.queue, src_view, &rects, (64, 64), [0.0, 0.0], false);
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("present-split-test"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: dst_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations {
                    load: wgpu::LoadOp::Clear(wgpu::Color { r: 1.0, g: 0.0, b: 1.0, a: 1.0 }),
                    store: wgpu::StoreOp::Store,
                },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        for (i, &(_, c)) in slots.iter().enumerate() {
            // Simulate Rune's slot_scissor (floor/ceil expansion on fractional clips).
            let sx = c[0].floor().clamp(0.0, 64.0) as u32;
            let sy = c[1].floor().clamp(0.0, 64.0) as u32;
            let sx1 = c[2].ceil().clamp(0.0, 64.0) as u32;
            let sy1 = c[3].ceil().clamp(0.0, 64.0) as u32;
            if sx1 > sx && sy1 > sy {
                pass.set_scissor_rect(sx, sy, sx1 - sx, sy1 - sy);
                presenter.draw(&gpu.device, &mut pass, TARGET_FORMAT, i);
            }
        }
    }
    gpu.queue.submit([enc.finish()]);
    pixels(gpu, dst)
}

#[test]
fn split_pages_share_a_target_without_painting_each_other() {
    if std::env::var_os("READER_TEST_GPU").is_none() {
        return;
    }
    rune_render_core::register_wgsl_compiler();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = block_on(adapter.request_device(&Default::default())).unwrap();
    let gpu = Gpu { device, queue, adapter: adapter.get_info().name };
    let mut renderer = Renderer::new(&gpu.device).unwrap();
    let mut presenter = Presenter::new(&gpu.device);
    let target = target_texture(&gpu.device, 64, 64);
    let view = target.create_view(&Default::default());
    let composite = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("composite-dst"),
        size: wgpu::Extent3d { width: 64, height: 64, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TARGET_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let composite_view = composite.create_view(&Default::default());

    let doc = test_pdf();
    let page = |theme| PageScene::build_with(&doc, 0, 1.0, ListOptions { theme, ..Default::default() }).unwrap();
    let light = page(PageTheme::Original);
    let night = page(PageTheme::Night);
    let mut draw = |pages: &[Placement<'_>]| {
        renderer.render_complete(&gpu, &view, 64, 64, Color::TRANSPARENT, pages).unwrap();
        pixels(&gpu, &target)
    };

    // Zoomed 2x page covering the entire 64x64 target in both panes.
    let transform = Affine::translate((-24.0, -24.0)) * Affine::scale(2.0);
    let page_rect = [-24.0f32, -24.0, 128.0, 128.0];
    let left_base = Placement { scene: &light, transform, clip: None };
    let right_base = Placement { scene: &night, transform, clip: None };
    let a = draw(&[left_base]);
    let b = draw(&[right_base]);
    assert_eq!(a[..4], PageTheme::Original.paper());
    assert_eq!(b[..4], PageTheme::Night.paper());
    // Artwork pixels must differ from bare paper so clipping is tested over real content.
    assert_ne!(a[..4], a[4 * (32 * 64 + 32)..4 * (32 * 64 + 32) + 4]);

    // Side-by-side and stacked splits across integer and fractional divider edges, both draw orders,
    // verifying BOTH the shared target texture AND the final Presenter composite pass.
    for stacked in [false, true] {
        for edge in [32.0, 31.25, 31.5, 31.75] {
            let (first, second) = if stacked {
                (Rect::new(0.0, 0.0, 64.0, edge), Rect::new(0.0, edge, 64.0, 64.0))
            } else {
                (Rect::new(0.0, 0.0, edge, 64.0), Rect::new(edge, 0.0, 64.0, 64.0))
            };
            let first_arr = [first.x0 as f32, first.y0 as f32, first.x1 as f32, first.y1 as f32];
            let second_arr = [second.x0 as f32, second.y0 as f32, second.x1 as f32, second.y1 as f32];
            let left = Placement { clip: Some(first), ..left_base };
            let right = Placement { clip: Some(second), ..right_base };
            for (pages, slots) in [
                ([right, left], [(page_rect, second_arr), (page_rect, first_arr)]),
                ([left, right], [(page_rect, first_arr), (page_rect, second_arr)]),
            ] {
                let result = draw(&pages);
                let presented = present_all(&gpu, &mut presenter, &view, &composite, &composite_view, &slots);
                for (stage, img) in [("target", &result), ("presented", &presented)] {
                    let wrong = img
                        .as_chunks::<4>()
                        .0
                        .iter()
                        .enumerate()
                        .filter(|(i, pixel)| {
                            let pos = if stacked { i / 64 } else { i % 64 };
                            let expected = if pos < edge.round() as usize { &a } else { &b };
                            pixel.as_slice() != &expected[i * 4..i * 4 + 4]
                        })
                        .count();
                    assert_eq!(wrong, 0, "stage={stage} stacked={stacked} edge={edge}");
                }
            }
        }
    }

    // 90-degree rotation at fractional coordinates must not double anti-alias its outer edge,
    // both unclipped and with a containing viewport clip (cos(PI/2) is ~6e-17, not exact 0.0).
    let rot90 = Affine::translate((42.5, 10.5)) * Affine::rotate(std::f64::consts::FRAC_PI_2) * Affine::scale(0.5);
    for clip in [None, Some(Rect::new(0.0, 0.0, 64.0, 64.0))] {
        let rot90_img = draw(&[Placement { scene: &light, transform: rot90, clip }]);
        let edge_alpha = rot90_img[4 * (20 * 64 + 10) + 3];
        assert!((115..=140).contains(&edge_alpha), "clip={clip:?}: expected single-pass ~50% AA alpha, got {edge_alpha}");
    }

    // Oblique rotated placement must stay strictly inside its clip rect.
    let rotated = Placement {
        scene: &night,
        transform: Affine::translate((32.0, 32.0)) * Affine::rotate(0.4) * Affine::translate((-32.0, -32.0)),
        clip: Some(Rect::new(32.0, 0.0, 64.0, 64.0)),
    };
    let rot_out = draw(&[rotated]);
    let leaked_left = rot_out
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(i, pixel)| (i % 64) < 32 && **pixel != [0, 0, 0, 0])
        .count();
    assert_eq!(leaked_left, 0, "rotated placement bled into clipped-out half");
    let painted_right = rot_out
        .as_chunks::<4>()
        .0
        .iter()
        .enumerate()
        .filter(|(i, pixel)| (i % 64) >= 32 && **pixel != [0, 0, 0, 0])
        .count();
    assert!(painted_right > 0, "rotated placement should paint inside its clip");

    // Empty, inverted, off-screen, and NaN clips must be skipped without painting a pixel.
    for clip in [
        Rect::new(1.0, 0.0, 1.0, 64.0),
        Rect::new(12.0, 0.0, 5.0, 64.0),
        Rect::new(-20.0, -20.0, -1.0, -1.0),
        Rect::new(64.0, 0.0, 128.0, 64.0),
        Rect::new(f64::NAN, 0.0, 64.0, 64.0),
    ] {
        let hidden = Placement { clip: Some(clip), ..right_base };
        assert_eq!(draw(&[left_base, hidden]), a);
        assert!(draw(&[hidden]).iter().all(|&v| v == 0));
    }
}

/// A 64 x 64 page drawing `content` with `resources`; `extra` are objects 5 on.
fn page_pdf(resources: &str, content: &str, extra: &[&str]) -> Document {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << {resources} >> /Contents 4 0 R >>"),
        format!("<< /Length {} >> stream\n{content}\nendstream", content.len()),
    ];
    objs.extend(extra.iter().map(|o| o.to_string()));
    let mut pdf = String::from("%PDF-1.7\n");
    for (i, o) in objs.iter().enumerate() {
        pdf += &format!("{} 0 obj {o} endobj\n", i + 1);
    }
    pdf += &format!("trailer << /Root 1 0 R /Size {} >>\n%%EOF", objs.len() + 1);
    Document::from_bytes(pdf.into_bytes(), None).unwrap()
}

/// A form XObject the size of the page, a transparency group with these `/I` and `/K`.
fn group(isolated: bool, knockout: bool, resources: &str, content: &str) -> String {
    format!(
        "<< /Type /XObject /Subtype /Form /BBox [0 0 64 64] /Resources << {resources} >> /Group << /S /Transparency /I {isolated} /K {knockout} >> /Length {} >> stream\n{content}\nendstream",
        content.len()
    )
}

/// A page's display list replayed by vello draws what the CPU draws: knockout groups (#463),
/// a Multiply in a non-isolated group (blended with what's under it) and a text clip that clips
/// everything away (#465), which the GPU draws from the list's layers and clips.
#[test]
fn knockout_groups_and_empty_text_clips_draw_as_on_the_cpu() {
    if std::env::var_os("READER_TEST_GPU").is_none() {
        return;
    }
    rune_render_core::register_wgsl_compiler();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = block_on(adapter.request_device(&Default::default())).unwrap();
    let gpu = Gpu { device, queue, adapter: adapter.get_info().name };
    let mut renderer = Renderer::new(&gpu.device).unwrap();
    let target = target_texture(&gpu.device, 64, 64);
    let view = target.create_view(&Default::default());

    let nested = group(true, true, "/ExtGState << /Half << /ca 0.5 >> >>", "/Half gs 0 0 1 rg 24 8 32 48 re f");
    let knockout = page_pdf(
        "/XObject << /G 5 0 R >>",
        "/G Do",
        &[&group(true, true, "/XObject << /C 6 0 R >>", "1 0 0 rg 8 8 32 48 re f /C Do"), &nested],
    );
    // The same in a group smaller than the page, the blue inside a clip of its own: a clip on the
    // GPU is a layer of its own.
    let clipped = page_pdf(
        "/XObject << /G 5 0 R >>",
        "/G Do",
        &[&group(true, true, "/ExtGState << /Half << /ca 0.5 >> >>", "1 0 0 rg 8 8 32 48 re f q 20 4 40 56 re W n /Half gs 0 0 1 rg 24 8 32 48 re f Q")
            .replace("/BBox [0 0 64 64]", "/BBox [2 2 62 62]")],
    );
    let multiply = page_pdf(
        "/XObject << /G 5 0 R >>",
        "1 1 0 rg 0 0 64 64 re f /G Do",
        &[&group(false, false, "/ExtGState << /M << /BM /Multiply >> >>", "/M gs 0 1 1 rg 16 16 32 32 re f")],
    );
    let clip = page_pdf(
        "/Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >>",
        "BT /F1 40 Tf 7 Tr 8 20 Td (  ) Tj ET 1 0 0 rg 0 0 64 64 re f",
        &[],
    );
    // Red alone, the overlap (only the half-opaque blue), blue alone; the multiplied square, the
    // yellow; anywhere on the clipped page.
    const LIGHT_BLUE: [u8; 3] = [127, 127, 255];
    for (name, doc, points) in [
        ("knockout", &knockout, &[(12, 32, [255, 0, 0]), (32, 32, LIGHT_BLUE), (52, 32, LIGHT_BLUE)][..]),
        ("clipped knockout", &clipped, &[(12, 32, [255, 0, 0]), (32, 32, LIGHT_BLUE), (52, 32, LIGHT_BLUE)]),
        ("multiply", &multiply, &[(32, 32, [0, 255, 0]), (4, 4, [255, 255, 0])]),
        ("text clip", &clip, &[(32, 32, [255; 3]), (4, 60, [255; 3])]),
    ] {
        assert!(doc.display_list(0, 1.0, ListOptions::default()).is_some(), "{name}: recorded");
        let cpu = doc.render(&reader_core::RenderRequest::page(0, 1.0), &reader_core::CancelToken::new()).unwrap();
        let scene = PageScene::build_with(doc, 0, 1.0, ListOptions::default()).unwrap();
        renderer.render_complete(&gpu, &view, 64, 64, Color::TRANSPARENT, &[Placement { scene: &scene, transform: Affine::IDENTITY, clip: None }]).unwrap();
        let gpu_px = pixels(&gpu, &target);
        for &(x, y, want) in points {
            let i = (y * 64 + x) * 4;
            let (g, c) = (&gpu_px[i..i + 3], &cpu.data[i..i + 3]);
            let near = |px: &[u8]| px.iter().zip(want).all(|(p, w)| p.abs_diff(w) <= 3);
            assert!(near(g) && near(c), "{name} at ({x}, {y}): GPU {g:?}, CPU {c:?}, want {want:?}");
        }
    }
}
/// A `width` x `height` RGBA readback of `texture`.
fn readback(gpu: &Gpu, texture: &wgpu::Texture, width: u32, height: u32) -> Vec<u8> {
    let row = (width * 4).div_ceil(256) * 256;
    let buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label: None,
        size: u64::from(row * height),
        usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
        mapped_at_creation: false,
    });
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    enc.copy_texture_to_buffer(
        texture.as_image_copy(),
        wgpu::TexelCopyBufferInfo { buffer: &buf, layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None } },
        texture.size(),
    );
    gpu.queue.submit([enc.finish()]);
    let slice = buf.slice(..);
    slice.map_async(wgpu::MapMode::Read, |r| r.unwrap());
    gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
    let mapped = slice.get_mapped_range().unwrap();
    mapped.chunks(row as usize).flat_map(|r| &r[..(width * 4) as usize]).copied().collect()
}

/// Gray-48 images placed edge to edge at x = 4 + 13.3 i (#642): vello antialiased each one's edges,
/// so a join inside a pixel let paper show through (59 to 100 on gray 48), and with each image
/// clipped to its own rectangle the clip's edge again (up to 164). And a luminosity mask whose
/// group has no /CS fades rather than drawing solid (#643; the GPU draws such a page from the CPU's
/// bitmap).
#[test]
fn touching_images_meet_and_a_mask_without_a_colour_space_fades() {
    if std::env::var_os("READER_TEST_GPU").is_none() {
        return;
    }
    rune_render_core::register_wgsl_compiler();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = block_on(adapter.request_device(&Default::default())).unwrap();
    let gpu = Gpu { device, queue, adapter: adapter.get_info().name };
    let mut renderer = Renderer::new(&gpu.device).unwrap();
    let mut draw = |doc: &Document, scale: f32, list: bool| {
        let scene = PageScene::build_with(doc, 0, scale, ListOptions::default()).unwrap();
        assert_eq!(scene.fallback().is_none(), list);
        let size = (64.0 * scale).ceil() as u32;
        let target = target_texture(&gpu.device, size, size);
        let view = target.create_view(&Default::default());
        let placement = Placement { scene: &scene, transform: Affine::scale(f64::from(scale)), clip: None };
        renderer.render_complete(&gpu, &view, size, size, Color::WHITE, &[placement]).unwrap();
        (readback(&gpu, &target, size, size), size as usize)
    };

    for side in [64, 2] {
        let image = format!(
            "<< /Type /XObject /Subtype /Image /Width {side} /Height {side} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >> stream\n{}>\nendstream",
            side * side * 2 + 1,
            "30".repeat(side * side)
        );
        let content: String = (0..4)
            .map(|i| {
                let x = 4.0 + 13.3 * f64::from(i);
                format!("q 13.3 0 0 24 {x:.1} 36 cm /I Do Q q {x:.1} 4 13.3 24 re W n 13.3 0 0 24 {x:.1} 4 cm /I Do Q\n")
            })
            .collect();
        let doc = page_pdf("/XObject << /I 5 0 R >>", &content, &[&image]);
        for scale in [1.0f32, 1.3333, 1.64, 2.58] {
            let (px, width) = draw(&doc, scale, true);
            let s = f64::from(scale);
            let mut lightest = 0;
            for (top, bottom) in [(4.0, 28.0), (36.0, 60.0)] {
                for y in (top * s).ceil() as usize + 1..(bottom * s).floor() as usize - 1 {
                    for x in (4.0 * s).ceil() as usize + 1..(57.2 * s).floor() as usize - 1 {
                        lightest = lightest.max(px[4 * (y * width + x)]);
                    }
                }
            }
            assert!(lightest <= 49, "{side} px images at {scale}x: a join shows {lightest}");
        }
    }

    let fade = "<< /Type /XObject /Subtype /Form /BBox [0 0 64 64] /Group << /S /Transparency >> /Resources << /Shading << /S << /ShadingType 2 /ColorSpace /DeviceGray /Coords [4 0 60 0] /Function << /FunctionType 2 /Domain [0 1] /C0 [0] /C1 [1] /N 1 >> >> >> >> /Length 5 >> stream\n/S sh\nendstream";
    let doc = page_pdf("/ExtGState << /M << /SMask << /Type /Mask /S /Luminosity /G 5 0 R >> >> >>", "/M gs 1 0 0 rg 4 20 56 24 re f", &[fade]);
    let (px, width) = draw(&doc, 1.0, false);
    let at = |x: usize| &px[4 * (32 * width + x)..][..3];
    assert!(at(32).iter().zip([255, 127, 127]).all(|(g, w)| g.abs_diff(w) <= 4), "half way: {:?}", at(32));
    assert!(at(8)[1] > 200 && at(56)[1] < 40, "fades: {:?} .. {:?}", at(8), at(56));
}

/// A black image with /Interpolate true whose soft mask (a ring and five bars 1.6 mask pixels
/// thick) has none was enlarged smoothly and its mask with nearest-neighbour, drawing some mask rows
/// twice (#660). Drawn 30 x 20 pt at x 1.3 and 33.3 (the right one's mask with /Interpolate true)
/// at 1.25x and 1.875x: both pictures alike, each bar 0.8 pt thick.
#[test]
fn a_soft_mask_without_interpolate_is_smoothed_with_its_image() {
    if std::env::var_os("READER_TEST_GPU").is_none() {
        return;
    }
    rune_render_core::register_wgsl_compiler();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = block_on(adapter.request_device(&Default::default())).unwrap();
    let gpu = Gpu { device, queue, adapter: adapter.get_info().name };
    let mut renderer = Renderer::new(&gpu.device).unwrap();

    let mut mask = String::new();
    for y in 0..40 {
        for x in 0..60 {
            let mut covered = 0;
            for j in 0..8 {
                for i in 0..8 {
                    let (u, v) = (f64::from(x) + (f64::from(i) + 0.5) / 8.0, f64::from(y) + (f64::from(j) + 0.5) / 8.0);
                    let r = (u - 18.0).hypot(v - 20.0);
                    if (12.0..15.0).contains(&r) || (u > 38.0 && u < 58.0 && v > 4.0 && v < 36.0 && (v - 4.0) % 7.0 < 1.6) {
                        covered += 1;
                    }
                }
            }
            mask += &format!("{:02x}", (covered * 255 + 32) / 64);
        }
    }
    let mask = |extra: &str| format!("<< /Type /XObject /Subtype /Image /Width 60 /Height 40 /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode {extra} /Length {} >> stream\n{mask}>\nendstream", mask.len() + 1);
    for side in [60, 6, 600] {
        let (w, h) = (side, side * 2 / 3);
        let image = |smask: u32| format!("<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode /Interpolate true /SMask {smask} 0 R /Length {} >> stream\n{}>\nendstream", w * h * 2 + 1, "00".repeat(w * h));
        let doc = page_pdf(
            "/XObject << /A 5 0 R /B 6 0 R >>",
            "q 30 0 0 20 1.3 22 cm /A Do Q q 30 0 0 20 33.3 22 cm /B Do Q",
            &[&image(7), &image(8), &mask(""), &mask("/Interpolate true")],
        );
        for scale in [2.5f32, 3.75] {
            let scene = PageScene::build_with(&doc, 0, scale, ListOptions::default()).unwrap();
            assert!(scene.fallback().is_none(), "drawn from the display list");
            let size = (64.0 * scale).ceil() as u32;
            let target = target_texture(&gpu.device, size, size);
            let view = target.create_view(&Default::default());
            let placement = Placement { scene: &scene, transform: Affine::scale(f64::from(scale)), clip: None };
            renderer.render_complete(&gpu, &view, size, size, Color::WHITE, &[placement]).unwrap();
            let px = readback(&gpu, &target, size, size);
            let s = f64::from(scale);
            let gray = |x: usize, y: usize| px[4 * (y * size as usize + x)];
            // The pictures, top-down y 22..42, 32 pt apart.
            let offset = (32.0 * s) as usize;
            let mut most = 0;
            for y in (22.0 * s) as usize..(42.0 * s) as usize {
                for x in (1.3 * s) as usize..(31.3 * s) as usize + 1 {
                    most = most.max(gray(x, y).abs_diff(gray(x + offset, y)));
                }
            }
            assert!(most <= 2, "{side} px image at {scale}x: the pictures differ by {most}");
            for k in 0..5 {
                let top = 22.0 + 0.5 * (4.0 + 7.0 * f64::from(k));
                let x = (25.3 * s) as usize;
                let ink: f64 = (((top - 1.2) * s) as usize..((top + 2.0) * s) as usize).map(|y| f64::from(255 - gray(x, y)) / 255.0).sum();
                let thick = ink / s;
                assert!((0.76..0.88).contains(&thick), "{side} px image at {scale}x: bar {k} is {thick:.2} pt");
            }
        }
    }
}

/// A 400 x 300 white image with a 4-pixel black frame (1.00 pt at 100 x 75 pt), placed four times
/// at integer and fractional point origins (#667): all 16 sides stay evenly ~1.00 pt at 100%,
/// 164% and 258% on the GPU as on the CPU.
#[test]
fn image_edge_frame_thickness_stays_even_at_fractional_placements() {
    if std::env::var_os("READER_TEST_GPU").is_none() {
        return;
    }
    rune_render_core::register_wgsl_compiler();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = block_on(adapter.request_device(&Default::default())).unwrap();
    let gpu = Gpu { device, queue, adapter: adapter.get_info().name };
    let mut renderer = Renderer::new(&gpu.device).unwrap();

    let (w, h, f) = (400usize, 300usize, 4usize);
    let mut hex = String::new();
    let push_run = |hex: &mut String, mut n: usize, val: &str| {
        while n > 0 {
            let chunk = n.min(128);
            let code = if chunk == 1 { 0 } else { 257 - chunk };
            hex.push_str(&format!("{code:02x}{val}"));
            n -= chunk;
        }
    };
    for y in 0..h {
        if y < f || y >= h - f {
            push_run(&mut hex, w, "00");
        } else {
            push_run(&mut hex, f, "00");
            push_run(&mut hex, w - 2 * f, "ff");
            push_run(&mut hex, f, "00");
        }
    }
    hex.push_str("80>");
    let at = [(20.0, 120.0), (140.25, 120.25), (20.5, 20.5), (140.9, 20.9)];
    let body: String = at.iter().map(|(x, y)| format!("q 100 0 0 75 {x} {y} cm /I Do Q\n")).collect();
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 260 215] /Contents 4 0 R /Resources << /XObject << /I 5 0 R >> >> >>".to_string(),
        format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()),
        format!("<< /Type /XObject /Subtype /Image /Width {w} /Height {h} /BitsPerComponent 8 /ColorSpace /DeviceGray /Filter [/ASCIIHexDecode /RunLengthDecode] /Length {} >>\nstream\n{hex}\nendstream", hex.len()),
    ];
    let mut out = String::from("%PDF-1.7\n");
    let mut offsets = Vec::with_capacity(objs.len());
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.push_str(&format!("{} 0 obj\n{o}\nendobj\n", i + 1));
    }
    let xref = out.len();
    out.push_str(&format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1));
    for off in offsets {
        out.push_str(&format!("{off:010} 00000 n \n"));
    }
    out.push_str(&format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1));
    let doc = Document::from_bytes(out.into_bytes(), None).unwrap();

    for scale in [1.0f32, 1.64, 2.58] {
        let scene = PageScene::build_with(&doc, 0, scale, ListOptions::default()).unwrap();
        assert!(scene.fallback().is_none(), "drawn from the display list at {scale}x");
        let width = (260.0 * scale).ceil() as u32;
        let height = (215.0 * scale).ceil() as u32;
        let target = target_texture(&gpu.device, width, height);
        let view = target.create_view(&Default::default());
        let placement = Placement { scene: &scene, transform: Affine::scale(f64::from(scale)), clip: None };
        renderer.render_complete(&gpu, &view, width, height, Color::WHITE, &[placement]).unwrap();
        let px = readback(&gpu, &target, width, height);
        let s = f64::from(scale);
        let gray = |x: usize, y: usize| f64::from(255 - px[4 * (y * width as usize + x)]) / 255.0;
        let pad = (6.0 * s).ceil() as isize;
        for (i, &(x_pt, y_pdf)) in at.iter().enumerate() {
            let top_pt = 215.0 - (y_pdf + 75.0);
            let bot_pt = 215.0 - y_pdf;
            let mid_x = ((x_pt + 50.0) * s).round() as usize;
            let mid_y = ((top_pt + 37.5) * s).round() as usize;
            for (side, center, vertical) in [
                ("top", top_pt * s, true),
                ("bottom", bot_pt * s, true),
                ("left", x_pt * s, false),
                ("right", (x_pt + 100.0) * s, false),
            ] {
                let c = center.round() as isize;
                let limit = if vertical { height } else { width } as isize;
                let lo = (c - pad).max(0) as usize;
                let hi = (c + pad).min(limit - 1) as usize;
                let ink: f64 = (lo..=hi).map(|p| if vertical { gray(mid_x, p) } else { gray(p, mid_y) }).sum();
                let thick = ink / s;
                assert!(
                    (0.95..=1.08).contains(&thick),
                    "GPU at {scale}x rect {i} {side}: {thick:.3} pt (expected ~1.00 pt)"
                );
            }
        }
    }
}

/// Synthetic pixel-verifier checks (CPU-only, runs by default): proves the GPU self-test rejects
/// all-white (blank page), all-black, all-transparent, missing Presenter blit, channel-swapped,
/// missing nested layer, and missing anti-aliasing outputs.
#[test]
fn self_test_verifier_rejects_blank_corrupted_or_unpresented_output() {
    use reader_render_gpu::{SELF_TEST_SIZE, verify_self_test_pixels};

    let n = (SELF_TEST_SIZE * SELF_TEST_SIZE * 4) as usize;
    let mut good = vec![255u8; n];
    let set = |buf: &mut [u8], x: u32, y: u32, rgba: [u8; 4]| {
        let i = ((y * SELF_TEST_SIZE + x) * 4) as usize;
        buf[i..i + 4].copy_from_slice(&rgba);
    };
    // 1. Solid dark rect (6..26, 6..26).
    for y in 6..26 {
        for x in 6..26 {
            set(&mut good, x, y, [16, 16, 16, 255]);
        }
    }
    // 2. Curved navy blob centered at (46, 18), radius 10.
    for y in 8..29 {
        for x in 36..57 {
            let dx = x as f32 - 46.0;
            let dy = y as f32 - 18.0;
            if dx * dx + dy * dy <= 9.5 * 9.5 {
                set(&mut good, x, y, [18, 40, 80, 255]);
            }
        }
    }
    // 3. Nested 50% blue layer over white paper (10..34, 32..54).
    for y in 32..54 {
        for x in 10..34 {
            set(&mut good, x, y, [138, 198, 238, 255]);
        }
    }
    // 4. Diagonal stroke (38, 56) -> (58, 34) with core and AA edge pixels.
    for y in 32..58 {
        for x in 36..60 {
            // Signed distance to segment (38, 56) -> (58, 34).
            let (ax, ay, bx, by) = (38.0f32, 56.0f32, 58.0f32, 34.0f32);
            let (px, py) = (x as f32 + 0.5, y as f32 + 0.5);
            let (vx, vy) = (bx - ax, by - ay);
            let t = (((px - ax) * vx + (py - ay) * vy) / (vx * vx + vy * vy)).clamp(0.0, 1.0);
            let d = (px - (ax + t * vx)).hypot(py - (ay + t * vy));
            let cov = (1.25 - d + 0.5).clamp(0.0, 1.0);
            if cov > 0.0 {
                let blend = |fg: f32| (fg * cov + 255.0 * (1.0 - cov)).round() as u8;
                set(&mut good, x, y, [blend(128.0), blend(24.0), blend(24.0), 255]);
            }
        }
    }

    assert!(verify_self_test_pixels(&good, &good, SELF_TEST_SIZE, SELF_TEST_SIZE).is_ok(), "valid synthetic image must pass");

    let all_white = vec![255u8; n];
    assert!(verify_self_test_pixels(&all_white, &all_white, SELF_TEST_SIZE, SELF_TEST_SIZE).is_err(), "all-white must fail");

    let mut all_black = vec![0u8; n];
    for px in all_black.as_chunks_mut::<4>().0 {
        px[3] = 255;
    }
    assert!(verify_self_test_pixels(&all_black, &all_black, SELF_TEST_SIZE, SELF_TEST_SIZE).is_err(), "all-black must fail");

    let all_transparent = vec![0u8; n];
    assert!(verify_self_test_pixels(&all_transparent, &all_transparent, SELF_TEST_SIZE, SELF_TEST_SIZE).is_err(), "all-transparent must fail");

    // Target rendered properly, but Presenter left white background untouched.
    assert!(verify_self_test_pixels(&good, &all_white, SELF_TEST_SIZE, SELF_TEST_SIZE).is_err(), "unpresented white output must fail");

    // Channel swap (BGRA not converted to RGBA).
    let mut swapped = good.clone();
    for px in swapped.as_chunks_mut::<4>().0 {
        px.swap(0, 2);
    }
    assert!(verify_self_test_pixels(&good, &swapped, SELF_TEST_SIZE, SELF_TEST_SIZE).is_err(), "swapped R/B channels must fail");

    // Missing nested layer (e.g. broken blend_stack).
    let mut no_layer = good.clone();
    for y in 32..54 {
        for x in 10..34 {
            set(&mut no_layer, x, y, [255, 255, 255, 255]);
        }
    }
    assert!(verify_self_test_pixels(&no_layer, &no_layer, SELF_TEST_SIZE, SELF_TEST_SIZE).is_err(), "missing nested layer must fail");

    // Hard-aliased stroke with zero intermediate AA pixels.
    let mut no_aa = good.clone();
    for y in 32..58 {
        for x in 36..60 {
            let i = ((y * SELF_TEST_SIZE + x) * 4) as usize;
            if no_aa[i + 1] > 45 && no_aa[i + 1] < 235 {
                set(&mut no_aa, x, y, [255, 255, 255, 255]);
            }
        }
    }
    assert!(verify_self_test_pixels(&no_aa, &no_aa, SELF_TEST_SIZE, SELF_TEST_SIZE).is_err(), "missing anti-aliasing must fail");
}

/// Real GPU end-to-end self-test across all four standard 8-bit swapchain formats, plus isolated
/// layer presentation (`Presenter::draw_isolated`). Opt-in via `READER_TEST_GPU=1`.
#[test]
fn gpu_self_test_passes_across_standard_surface_formats() {
    if std::env::var_os("READER_TEST_GPU").is_none() {
        return;
    }
    rune_render_core::register_wgsl_compiler();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = block_on(adapter.request_device(&Default::default())).unwrap();
    let gpu = Gpu { device, queue, adapter: adapter.get_info().name };
    let mut renderer = Renderer::new(&gpu.device).unwrap();
    let mut presenter = Presenter::new(&gpu.device);
    let initial_work_bytes = renderer.work_bytes();

    for fmt in [
        wgpu::TextureFormat::Rgba8Unorm,
        wgpu::TextureFormat::Rgba8UnormSrgb,
        wgpu::TextureFormat::Bgra8Unorm,
        wgpu::TextureFormat::Bgra8UnormSrgb,
    ] {
        renderer.self_test(&gpu, &mut presenter, fmt).unwrap_or_else(|e| panic!("self_test failed for {fmt:?}: {e}"));
        assert_eq!(renderer.work_bytes(), initial_work_bytes, "64x64 self_test must not shrink initial work-buffer sizes for {fmt:?}");
    }

    // Verify isolated-layer presentation with non-zero layer origin matches direct target pixels.
    let doc = test_pdf();
    let scene = PageScene::build_with(&doc, 0, 1.0, ListOptions::default()).unwrap();
    let target = target_texture(&gpu.device, 64, 64);
    let target_view = target.create_view(&Default::default());
    renderer
        .render_complete(&gpu, &target_view, 64, 64, Color::TRANSPARENT, &[Placement { scene: &scene, transform: Affine::IDENTITY, clip: None }])
        .unwrap();

    // Layer covers window pixels [16..48, 12..44] (32x32 target, origin [16, 12]).
    let layer = gpu.device.create_texture(&wgpu::TextureDescriptor {
        label: Some("isolated-layer-dst"),
        size: wgpu::Extent3d { width: 32, height: 32, depth_or_array_layers: 1 },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: TARGET_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_SRC,
        view_formats: &[],
    });
    let layer_view = layer.create_view(&Default::default());
    let mut enc = gpu.device.create_command_encoder(&Default::default());
    {
        let mut pass = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
            label: Some("isolated-layer-test"),
            color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                view: &layer_view,
                depth_slice: None,
                resolve_target: None,
                ops: wgpu::Operations { load: wgpu::LoadOp::Clear(wgpu::Color::WHITE), store: wgpu::StoreOp::Store },
            })],
            depth_stencil_attachment: None,
            timestamp_writes: None,
            occlusion_query_set: None,
            multiview_mask: None,
        });
        presenter.draw_isolated(
            &gpu.device,
            &mut pass,
            &target_view,
            TARGET_FORMAT,
            [-16.0, -12.0, 48.0, 52.0],
            Clip::NONE,
            (32, 32),
            [16.0, 12.0],
            [16.0, 12.0],
            false,
            0,
        );
    }
    gpu.queue.submit([enc.finish()]);
    let layer_px = readback(&gpu, &layer, 32, 32);
    let target_px = pixels(&gpu, &target);
    let mut mismatches = 0usize;
    for y in 0..32usize {
        for x in 0..32usize {
            let l = &layer_px[(y * 32 + x) * 4..(y * 32 + x) * 4 + 4];
            let t = &target_px[((y + 12) * 64 + (x + 16)) * 4..((y + 12) * 64 + (x + 16)) * 4 + 4];
            if l != t {
                mismatches += 1;
            }
        }
    }
    assert_eq!(mismatches, 0, "draw_isolated must match window target pixels at non-zero layer origin");
}

/// Every Vello compute shader lowers to DX12 HLSL without a bare `-2147483648` literal, which
/// Windows FXC silently compiles to `0x7fffffff` (#920).
#[test]
fn vello_shaders_emit_fxc_safe_i32_min_in_hlsl() {
    let vello_shaders::Shaders {
        backdrop,
        backdrop_dyn,
        bbox_clear,
        binning,
        clip_leaf,
        clip_reduce,
        coarse,
        draw_leaf,
        draw_reduce,
        fine_area,
        fine_msaa8,
        fine_msaa16,
        flatten,
        path_count,
        path_count_setup,
        path_tiling,
        path_tiling_setup,
        pathtag_reduce,
        pathtag_reduce2,
        pathtag_scan1,
        pathtag_scan_large,
        pathtag_scan_small,
        tile_alloc,
    } = vello_shaders::SHADERS;

    let all = [
        backdrop,
        backdrop_dyn,
        bbox_clear,
        binning,
        clip_leaf,
        clip_reduce,
        coarse,
        draw_leaf,
        draw_reduce,
        fine_area,
        fine_msaa8,
        fine_msaa16,
        flatten,
        path_count,
        path_count_setup,
        path_tiling,
        path_tiling_setup,
        pathtag_reduce,
        pathtag_reduce2,
        pathtag_scan1,
        pathtag_scan_large,
        pathtag_scan_small,
        tile_alloc,
    ];

    let opts = rune_wgsl::HlslOptions::default();
    let mut bad = Vec::new();
    let mut bbox_hlsl = String::new();
    let mut clip_leaf_hlsl = String::new();
    for shader in &all {
        let out = rune_wgsl::compile_to_hlsl(&shader.wgsl.code, &opts)
            .unwrap_or_else(|e| panic!("{} failed to compile to HLSL: {e}", shader.name));
        for (line_no, line) in out.source.lines().enumerate() {
            let lower = line.to_ascii_lowercase();
            for needle in ["2147483648", "0x80000000"] {
                let mut rest = lower.as_str();
                while let Some(idx) = rest.find(needle) {
                    let after = &rest[idx + needle.len()..];
                    if !after.starts_with('u') {
                        bad.push(format!("{}:{}: {}", shader.name, line_no + 1, line.trim()));
                    }
                    rest = after;
                }
            }
        }
        if shader.name == "bbox_clear" {
            bbox_hlsl = out.source;
        } else if shader.name == "clip_leaf" {
            clip_leaf_hlsl = out.source;
        }
    }

    assert!(bad.is_empty(), "bare i32::MIN literal in emitted HLSL (FXC reads -2147483648 as 0x7fffffff):\n{}", bad.join("\n"));

    let has_safe_i32_min = |line: &str| {
        line.contains("(-2147483647 - 1)") || line.contains("((-2147483647) - 1)")
    };
    for offset in ["+ 8u", "+ 12u"] {
        let store = bbox_hlsl
            .lines()
            .find(|l| l.contains("path_bboxes.Store(") && l.contains(offset))
            .unwrap_or_else(|| panic!("missing bbox_clear store at {offset}:\n{bbox_hlsl}"));
        assert!(has_safe_i32_min(store), "bbox_clear store at {offset} must write i32::MIN safely, got: {store}");
    }
    let load_clip_path = clip_leaf_hlsl
        .split_once("int load_clip_path(")
        .map(|(_, rest)| rest.split("\n}").next().unwrap_or(rest))
        .unwrap_or_else(|| panic!("missing load_clip_path in clip_leaf HLSL:\n{clip_leaf_hlsl}"));
    assert!(
        load_clip_path.lines().any(|l| {
            matches!(l.trim(), "return (-2147483647 - 1);" | "return ((-2147483647) - 1);")
        }),
        "clip_leaf load_clip_path must return i32::MIN safely:\n{load_clip_path}"
    );
}

/// Every theme a page can be rendered in, including light and dark Custom with and without
/// image inversion.
fn theme_variants() -> [PageTheme; 9] {
    [
        PageTheme::Original,
        PageTheme::Sepia,
        PageTheme::Sage,
        PageTheme::Night,
        PageTheme::NightInverted,
        PageTheme::custom(PageTheme::DEFAULT_CUSTOM_PAPER, PageTheme::DEFAULT_CUSTOM_INK, true),
        PageTheme::custom(PageTheme::DEFAULT_CUSTOM_PAPER, PageTheme::DEFAULT_CUSTOM_INK, false),
        PageTheme::custom(PageTheme::DARK_PAPER, PageTheme::DARK_INK, true),
        PageTheme::custom(PageTheme::DARK_PAPER, PageTheme::DARK_INK, false),
    ]
}

/// A 64 x 64 page with white paper, a black vector rectangle, a four-colour RGB image
/// (red/green/blue/yellow) and a 1-bit `/ImageMask` stencil painted in black.
fn theme_pdf() -> Document {
    let photo = "<< /Type /XObject /Subtype /Image /Width 4 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length 25 >> stream\nFF000000FF000000FFFFFF00>\nendstream";
    let stencil = "<< /Type /XObject /Subtype /Image /Width 8 /Height 4 /ImageMask true /BitsPerComponent 1 /Filter /ASCIIHexDecode /Length 9 >> stream\n0F0F0F0F>\nendstream";
    let content = "0 0 0 rg 4 44 12 12 re f\n0 g\nq 16 0 0 16 4 24 cm /Im2 Do Q\nq 32 0 0 16 24 4 cm /Im1 Do Q";
    page_pdf("/XObject << /Im1 5 0 R /Im2 6 0 R >>", content, &[photo, stencil])
}

/// CPU-only: both constructors keep the theme they were given.
#[test]
fn page_scene_preserves_theme_for_every_variant() {
    let bmp = Bitmap {
        width: 2,
        height: 2,
        data: vec![255; 16],
        page_to_pixel: Transform::scale(1.0),
        truncated: false,
        provisional: false,
    };
    let doc = theme_pdf();
    for theme in theme_variants() {
        assert_eq!(PageScene::from_bitmap_themed(&bmp, 1.0, theme).theme(), theme);
        let scene = PageScene::build_with(&doc, 0, 1.0, ListOptions { theme, ..ListOptions::default() }).unwrap();
        assert!(scene.fallback().is_none(), "{theme:?}: built from the display list");
        assert_eq!(scene.theme(), theme);
    }
}

/// Every theme draws the same picture on the GPU display-list path as on the CPU, and the
/// dark themes adapt vector ink and the stencil mask while Night preserves the photo and
/// NightInverted inverts it without changing which hue it is.
#[test]
fn page_themes_draw_the_same_on_the_gpu_and_cpu() {
    if std::env::var_os("READER_TEST_GPU").is_none() {
        return;
    }
    rune_render_core::register_wgsl_compiler();
    let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
    let adapter = block_on(instance.request_adapter(&Default::default())).unwrap();
    let (device, queue) = block_on(adapter.request_device(&Default::default())).unwrap();
    let gpu = Gpu { device, queue, adapter: adapter.get_info().name };
    let mut renderer = Renderer::new(&gpu.device).unwrap();
    let target = target_texture(&gpu.device, 64, 64);
    let view = target.create_view(&Default::default());
    let doc = theme_pdf();

    let px = |data: &[u8], x: usize, y: usize| {
        let i = 4 * (y * 64 + x);
        [data[i], data[i + 1], data[i + 2], data[i + 3]]
    };
    let lum = |p: [u8; 4]| 0.2126 * f32::from(p[0]) + 0.7152 * f32::from(p[1]) + 0.0722 * f32::from(p[2]);
    // Interior pixels away from anti-aliased edges: paper, vector rect, stencil set/clear halves
    // and the four photo cells (red, green, blue, yellow).
    let regions = [
        ("paper", 58..64, 0..6),
        ("rect", 6..14, 10..18),
        ("stencil set", 5..11, 26..38),
        ("stencil clear", 13..19, 26..38),
        ("red", 26..30, 46..58),
        ("green", 34..38, 46..58),
        ("blue", 42..46, 46..58),
        ("yellow", 50..54, 46..58),
    ];
    let cpu_of = |theme: PageTheme| {
        doc.render(
            &reader_core::RenderRequest { theme, ..reader_core::RenderRequest::page(0, 1.0) },
            &reader_core::CancelToken::new(),
        )
        .unwrap()
    };
    let original_cpu = cpu_of(PageTheme::Original);
    let orig_red = px(&original_cpu.data, 28, 52);
    let orig_stencil = px(&original_cpu.data, 8, 32);
    let orig_paper = px(&original_cpu.data, 60, 3);
    assert!(orig_stencil[..3].iter().all(|&v| v < 8), "original stencil mask is black, got {orig_stencil:?}");
    assert!(orig_paper[..3].iter().all(|&v| v > 247), "original paper is white, got {orig_paper:?}");

    for theme in theme_variants() {
        let cpu = cpu_of(theme);
        let scene = PageScene::build_with(&doc, 0, 1.0, ListOptions { theme, ..ListOptions::default() }).unwrap();
        assert!(scene.fallback().is_none(), "{theme:?}: must use the GPU display list, not CPU fallback");
        assert_eq!(scene.theme(), theme);
        renderer
            .render_complete(&gpu, &view, 64, 64, Color::TRANSPARENT, &[Placement { scene: &scene, transform: Affine::IDENTITY, clip: None }])
            .unwrap();
        let gpu_px = pixels(&gpu, &target);
        for (name, xs, ys) in &regions {
            for y in ys.start..ys.end {
                for x in xs.start..xs.end {
                    let c = px(&cpu.data, x, y);
                    let g = px(&gpu_px, x, y);
                    for ch in 0..4 {
                        assert!(
                            c[ch].abs_diff(g[ch]) <= 2,
                            "{theme:?} {name} at ({x},{y}) channel {ch}: CPU {c:?}, GPU {g:?}"
                        );
                    }
                }
            }
        }
        let paper = px(&cpu.data, 60, 3);
        let want = theme.paper();
        for ch in 0..3 {
            assert!(paper[ch].abs_diff(want[ch]) <= 2, "{theme:?} paper: {paper:?}, want {want:?}");
        }
        let rect = px(&cpu.data, 10, 14);
        let stencil = px(&cpu.data, 8, 32);
        let clear = px(&cpu.data, 16, 32);
        if theme.is_original() {
            assert!(rect[..3].iter().all(|&v| v < 8), "original rect is black: {rect:?}");
            assert!(stencil[..3].iter().all(|&v| v < 8), "original stencil is black: {stencil:?}");
        }
        if theme.is_dark() {
            assert!(lum(paper) < 80.0, "{theme:?}: dark paper, got {paper:?}");
            assert!(
                lum(stencil) > lum(paper) + 80.0,
                "{theme:?}: stencil mask inverts to light ink: {stencil:?} over {paper:?}"
            );
            assert!(stencil[..3].iter().all(|&v| v > 150), "{theme:?}: stencil light: {stencil:?}");
            assert!(clear[..3].iter().all(|&v| v < 80), "{theme:?}: stencil clear paper: {clear:?}");
        }
        if theme == PageTheme::Night || theme == PageTheme::custom(PageTheme::DARK_PAPER, PageTheme::DARK_INK, true) {
            for (name, x, want) in [
                ("red", 28, [255, 0, 0]),
                ("green", 36, [0, 255, 0]),
                ("blue", 44, [0, 0, 255]),
                ("yellow", 52, [255, 255, 0]),
            ] {
                let got = px(&cpu.data, x, 52);
                for ch in 0..3 {
                    assert!(got[ch].abs_diff(want[ch]) <= 3, "{theme:?} {name}: photo preserved, got {got:?}, want {want:?}");
                }
            }
        }
        if theme == PageTheme::NightInverted || theme == PageTheme::custom(PageTheme::DARK_PAPER, PageTheme::DARK_INK, false) {
            let red = px(&cpu.data, 28, 52);
            let green = px(&cpu.data, 36, 52);
            let blue = px(&cpu.data, 44, 52);
            let yellow = px(&cpu.data, 52, 52);
            assert!(
                u16::from(red[0]) > u16::from(red[1]) + 40 && u16::from(red[0]) > u16::from(red[2]) + 40,
                "{theme:?} red stays red-dominant: {red:?}"
            );
            assert!(
                u16::from(green[1]) > u16::from(green[0]) + 40 && u16::from(green[1]) > u16::from(green[2]) + 40,
                "{theme:?} green stays green-dominant: {green:?}"
            );
            assert!(
                u16::from(blue[2]) > u16::from(blue[0]) + 40 && u16::from(blue[2]) > u16::from(blue[1]) + 40,
                "{theme:?} blue stays blue-dominant: {blue:?}"
            );
            // Bright yellow inverts to a dark yellow, so its channel gap is smaller.
            assert!(
                u16::from(yellow[0]) > u16::from(yellow[2]) + 20 && u16::from(yellow[1]) > u16::from(yellow[2]) + 20,
                "{theme:?} yellow stays yellow-dominant: {yellow:?}"
            );
            assert!(
                red.iter().zip(orig_red).any(|(a, b)| a.abs_diff(b) > 10),
                "{theme:?}: photo red inverted from {orig_red:?}: {red:?}"
            );
        }
    }
}

/// CPU-only: embedded image pixmaps are counted in the scene's bytes, and a distinct image
/// XObject adds its own pixels (a repeated draw is only checked for the lower bound).
#[test]
fn page_scene_counts_embedded_image_bytes() {
    let side = 64usize;
    let image = format!(
        "<< /Type /XObject /Subtype /Image /Width {side} /Height {side} /ColorSpace /DeviceGray /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >> stream\n{}>\nendstream",
        side * side * 2 + 1,
        "80".repeat(side * side)
    );
    let draw = |name: &str| format!("q {side} 0 0 {side} 0 0 cm /{name} Do Q");
    let bytes = |doc: &Document| {
        let scene = PageScene::build_with(doc, 0, 1.0, ListOptions::default()).unwrap();
        assert!(scene.fallback().is_none(), "built from the display list");
        scene.bytes()
    };
    let one = page_pdf("/XObject << /Im1 5 0 R >>", &draw("Im1"), &[&image]);
    let repeated = page_pdf("/XObject << /Im1 5 0 R >>", &format!("{} {}", draw("Im1"), draw("Im1")), &[&image]);
    let two = page_pdf("/XObject << /Im1 5 0 R /Im2 6 0 R >>", &format!("{} {}", draw("Im1"), draw("Im2")), &[&image, &image]);
    let (one, repeated, two) = (bytes(&one), bytes(&repeated), bytes(&two));
    let pixels = side * side * 4;
    assert!(one >= pixels, "one embedded image: {one} bytes < {pixels}");
    assert!(repeated >= pixels, "repeated embedded image: {repeated} bytes < {pixels}");
    assert!(two >= one + pixels, "a distinct embedded image adds {pixels} bytes: {one} -> {two}");
}