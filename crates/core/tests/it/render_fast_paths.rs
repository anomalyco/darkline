//! Regression tests for generic rendering fast paths: scaled JPEG IDCT (and its
//! colour-key `/Mask` and `/SMask /Matte` guards), parallel ICC/CMYK conversion,
//! parallel grid-fitted image reduction, 8-bit-quantized shading gradients,
//! cross-page decoded-image cache isolation, and deterministic lazy system-font
//! lookups.

use reader_core::{CancelToken, Document, PageTheme, RenderRequest};

fn build_pdf(objects: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n%\xE2\xE3\xCF\xD3\n".to_vec();
    let mut offsets = Vec::with_capacity(objects.len());
    for (i, body) in objects.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(body);
        out.extend_from_slice(b"\nendobj\n");
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes(),
    );
    out
}

fn stream_obj(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

fn encode_rgb_jpeg(w: u16, h: u16, rgb: &[u8]) -> Vec<u8> {
    let mut buf = Vec::new();
    let enc = jpeg_encoder::Encoder::new(&mut buf, 95);
    enc.encode(rgb, w, h, jpeg_encoder::ColorType::Rgb).expect("encode jpeg");
    buf
}

fn single_image_pdf(page_w: u32, page_h: u32, img_obj: Vec<u8>, extra_objs: Vec<Vec<u8>>) -> Vec<u8> {
    let content = format!("q {page_w} 0 0 {page_h} 0 0 cm /Im0 Do Q");
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {page_w} {page_h}] \
             /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream_obj("", content.as_bytes()),
        img_obj,
    ];
    objs.extend(extra_objs);
    build_pdf(&objs)
}

#[test]
fn scaled_jpeg_idct_matches_full_decode_across_factors() {
    let (w, h) = (256u16, 256u16);
    let mut rgb = Vec::with_capacity(usize::from(w) * usize::from(h) * 3);
    for y in 0..h {
        for x in 0..w {
            rgb.push((x & 255) as u8);
            rgb.push((y & 255) as u8);
            rgb.push(((x ^ y) & 127) as u8 + 64);
        }
    }
    let jpg = encode_rgb_jpeg(w, h, &rgb);
    let pdf = single_image_pdf(
        256,
        256,
        stream_obj("/Type /XObject /Subtype /Image /Width 256 /Height 256 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode", &jpg),
        vec![],
    );
    let doc = Document::from_bytes(pdf, None).unwrap();
    let full = doc.render(&RenderRequest::page_f64(0, 1.0).threads(1), &CancelToken::new()).unwrap();
    // Exercise 1/2, 1/4, and 1/8 scaled IDCT.
    for (scale, denom) in [(0.5, 2usize), (0.25, 4), (0.125, 8)] {
        let small = doc.render(&RenderRequest::page_f64(0, scale).threads(4), &CancelToken::new()).unwrap();
        let small_1t = doc.render(&RenderRequest::page_f64(0, scale).threads(1), &CancelToken::new()).unwrap();
        assert_eq!(small.data, small_1t.data, "scaled JPEG {denom}x must be deterministic across threads");
        let sw = small.width as usize;
        let sh = small.height as usize;
        let mut err = 0u64;
        for y in 0..sh {
            for x in 0..sw {
                let mut sum = [0u32; 3];
                for dy in 0..denom {
                    for dx in 0..denom {
                        let i = ((y * denom + dy) * full.width as usize + (x * denom + dx)) * 4;
                        for (c, total) in sum.iter_mut().enumerate() {
                            *total += u32::from(full.data[i + c]);
                        }
                    }
                }
                let si = (y * sw + x) * 4;
                let area = (denom * denom) as u32;
                for (c, total) in sum.iter().enumerate() {
                    err += u64::from(small.data[si + c].abs_diff((*total / area) as u8));
                }
            }
        }
        let mae = err as f64 / (sw * sh * 3) as f64;
        assert!(mae < 4.0, "1/{denom} scaled JPEG MAE too high: {mae:.2}");
    }
}

#[test]
fn jpeg_with_matte_smask_and_color_key_stays_aligned_when_downscaled() {
    let (w, h) = (64u16, 64u16);
    // Solid red premultiplied over black matte with half-alpha Flate/raw SMask.
    let rgb = [128u8, 0, 0].repeat(usize::from(w) * usize::from(h));
    let jpg = encode_rgb_jpeg(w, h, &rgb);
    let mask = vec![128u8; usize::from(w) * usize::from(h)];
    let pdf = single_image_pdf(
        64,
        64,
        stream_obj("/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /SMask 6 0 R", &jpg),
        vec![stream_obj("/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 8 /Matte [0 0 0]", &mask)],
    );
    let doc = Document::from_bytes(pdf, None).unwrap();
    let bm = doc.render(&RenderRequest::page_f64(0, 0.25).threads(1), &CancelToken::new()).unwrap();
    let mid = ((bm.height as usize / 2) * bm.width as usize + bm.width as usize / 2) * 4;
    // Un-premultiplied red (~255,0,0) at alpha 0.5 over white -> (~255, ~127, ~127).
    assert!(bm.data[mid] > 235 && (105..=150).contains(&bm.data[mid + 1]), "unexpected matte pixel: {:?}", &bm.data[mid..mid + 4]);

    // 2 px alternating red/white stripes encoded as 4:4:4 JPEG with a white
    // colour-key /Mask over a blue backdrop, downscaled 4x. Without the
    // full-resolution guard, 1/4 scaled IDCT averages red and white into pink
    // before masking, leaving the white stripes opaque (~[254, 80, 79]) instead
    // of keying them out to show blue (~[127, 0, 127]).
    let mut stripes = Vec::with_capacity(usize::from(w) * usize::from(h) * 3);
    for _y in 0..h {
        for x in 0..w {
            if (x / 2) % 2 == 0 {
                stripes.extend_from_slice(&[255, 0, 0]);
            } else {
                stripes.extend_from_slice(&[255, 255, 255]);
            }
        }
    }
    let mut sjpg = Vec::new();
    let mut enc = jpeg_encoder::Encoder::new(&mut sjpg, 100);
    enc.set_sampling_factor(jpeg_encoder::SamplingFactor::F_1_1);
    enc.encode(&stripes, w, h, jpeg_encoder::ColorType::Rgb).expect("encode striped jpeg");
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        stream_obj("", b"0 0 1 rg 0 0 64 64 re f q 64 0 0 64 0 0 cm /Im0 Do Q"),
        stream_obj(
            "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /DCTDecode /Mask [200 255 200 255 200 255]",
            &sjpg,
        ),
    ];
    let doc = Document::from_bytes(build_pdf(&objs), None).unwrap();
    let bm = doc.render(&RenderRequest::page_f64(0, 0.25).threads(1), &CancelToken::new()).unwrap();
    let mid = ((bm.height as usize / 2) * bm.width as usize + bm.width as usize / 2) * 4;
    let px = &bm.data[mid..mid + 3];
    assert!(
        (95..=165).contains(&px[0]) && px[1] < 35 && (95..=165).contains(&px[2]),
        "colour-keyed downscaled JPEG did not preserve masked stripes: {px:?}"
    );
}

#[test]
fn parallel_cmyk_icc_conversion_is_bit_identical() {
    // 600 * 500 = 300_000 pixels, above the 262_144-pixel parallel ICC threshold.
    let (w, h) = (600usize, 500usize);
    let mut cmyk = Vec::with_capacity(w * h * 4);
    for y in 0..h {
        for x in 0..w {
            cmyk.extend_from_slice(&[(x & 255) as u8, (y & 255) as u8, ((x + y) & 255) as u8, ((x * 3) & 127) as u8]);
        }
    }
    let pdf = single_image_pdf(
        w as u32,
        h as u32,
        stream_obj(&format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceCMYK /BitsPerComponent 8"), &cmyk),
        vec![],
    );
    let doc = Document::from_bytes(pdf, None).unwrap();
    let r1 = doc.render(&RenderRequest::page_f64(0, 1.0).threads(1), &CancelToken::new()).unwrap();
    let r4 = doc.render(&RenderRequest::page_f64(0, 1.0).threads(4), &CancelToken::new()).unwrap();
    let r8 = doc.render(&RenderRequest::page_f64(0, 1.0).threads(8), &CancelToken::new()).unwrap();
    assert_eq!(r1.data, r4.data);
    assert_eq!(r1.data, r8.data);
}

#[test]
fn parallel_grid_reduction_is_bit_identical_for_luma_rgb_and_alpha() {
    // 1100 * 950 = 1_045_000 pixels -> both 0.95 (~943k) and 0.72 (~542k) exceed
    // the 524_288-pixel parallel reduction threshold.
    let (w, h) = (1100usize, 950usize);
    let gray: Vec<u8> = (0..w * h).map(|i| ((i * 37 + (i / w) * 13) & 255) as u8).collect();
    let alpha: Vec<u8> = (0..w * h).map(|i| ((i * 17) & 255) as u8).collect();
    let pdf = single_image_pdf(
        w as u32,
        h as u32,
        stream_obj(&format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8 /SMask 6 0 R"), &gray),
        vec![stream_obj(&format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 8"), &alpha)],
    );
    let doc = Document::from_bytes(pdf, None).unwrap();
    for theme in [PageTheme::Original, PageTheme::Night] {
        for scale in [0.95, 0.72] {
            let mut req1 = RenderRequest::page_f64(0, scale).threads(1);
            req1.theme = theme;
            let mut req8 = RenderRequest::page_f64(0, scale).threads(8);
            req8.theme = theme;
            let r1 = doc.render(&req1, &CancelToken::new()).unwrap();
            let r8 = doc.render(&req8, &CancelToken::new()).unwrap();
            assert_eq!(r1.data, r8.data, "mismatch for theme={theme:?} scale={scale}");
        }
    }
}

#[test]
fn cmyk_axial_gradient_renders_smoothly_and_deterministically() {
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 40] /Resources << /Shading << /Sh0 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        stream_obj("", b"/Sh0 sh"),
        b"<< /ShadingType 2 /ColorSpace /DeviceCMYK /Coords [0 0 200 0] /Function 6 0 R /Extend [true true] >>".to_vec(),
        b"<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [1 0 0 0] /N 1 >>".to_vec(),
    ];
    let doc = Document::from_bytes(build_pdf(&objs), None).unwrap();
    let r1 = doc.render(&RenderRequest::page_f64(0, 1.0).threads(1), &CancelToken::new()).unwrap();
    let r8 = doc.render(&RenderRequest::page_f64(0, 1.0).threads(8), &CancelToken::new()).unwrap();
    assert_eq!(r1.data, r8.data);
    let left = &r1.data[20 * 200 * 4..][..3];
    let right = &r1.data[(20 * 200 + 199) * 4..][..3];
    assert!(left[0] > 240 && right[0] < 80 && right[2] > 150, "left={left:?} right={right:?}");

    // Non-linear /N 3 CMYK ramp: at t = 0.5, cyan is 0.125 (much lighter than
    // a linear 0.5 ramp), catching overly coarse stop subdivision tolerances.
    let nl_objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 40] /Resources << /Shading << /Sh0 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        stream_obj("", b"/Sh0 sh"),
        b"<< /ShadingType 2 /ColorSpace /DeviceCMYK /Coords [0 0 200 0] /Function 6 0 R /Extend [true true] >>".to_vec(),
        b"<< /FunctionType 2 /Domain [0 1] /C0 [0 0 0 0] /C1 [1 0 0 0] /N 3 >>".to_vec(),
    ];
    let nl_doc = Document::from_bytes(build_pdf(&nl_objs), None).unwrap();
    let nl = nl_doc.render(&RenderRequest::page_f64(0, 1.0).threads(1), &CancelToken::new()).unwrap();
    let lin_mid = r1.data[(20 * 200 + 100) * 4];
    let nl_mid = nl.data[(20 * 200 + 100) * 4];
    let lin_q = r1.data[(20 * 200 + 25) * 4];
    assert!(
        nl_mid.abs_diff(lin_q) <= 4 && nl_mid > lin_mid + 40,
        "non-linear /N 3 CMYK gradient midpoint drifted: nl_mid={nl_mid} expected~{lin_q} lin_mid={lin_mid}"
    );
    // Also check off-midpoint positions (t = 0.625 -> 0.244, t = 0.75 -> 0.422)
    // so a single midpoint split cannot mask a coarse subdivision tolerance.
    for (nx, lx) in [(125usize, 49usize), (150, 84)] {
        let got = nl.data[(20 * 200 + nx) * 4];
        let want = r1.data[(20 * 200 + lx) * 4];
        assert!(got.abs_diff(want) <= 6, "non-linear /N 3 CMYK gradient at x={nx}: got={got} expected~{want}");
    }
}

#[test]
fn shared_image_with_page_resource_colorspace_does_not_bleed_across_pages() {
    let _caches = crate::limits::shared_caches();
    // Both pages reference the same indirect image 6 0 R whose /ColorSpace is /CS0,
    // resolved to different /Indexed palettes in each page's /Resources.
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R 3 0 R 4 0 R] /Count 4 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 16 16] /Resources << /ColorSpace << /CS0 [/Indexed /DeviceRGB 0 <FF0000>] >> /XObject << /Im0 6 0 R >> >> /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 16 16] /Resources << /ColorSpace << /CS0 [/Indexed /DeviceRGB 0 <0000FF>] >> /XObject << /Im0 6 0 R >> >> /Contents 5 0 R >>".to_vec(),
        stream_obj("", b"q 16 0 0 16 0 0 cm /Im0 Do Q"),
        stream_obj("/Type /XObject /Subtype /Image /Width 2 /Height 2 /ColorSpace /CS0 /BitsPerComponent 8", &[0, 0, 0, 0]),
    ];
    let doc = Document::from_bytes(build_pdf(&objs), None).unwrap();
    for p in 0..4 {
        let bm = doc.render(&RenderRequest::page_f64(p, 1.0).threads(1), &CancelToken::new()).unwrap();
        let px = &bm.data[(8 * 16 + 8) * 4..][..3];
        if p % 2 == 0 {
            assert_eq!(px, &[255, 0, 0], "page {p} should be red");
        } else {
            assert_eq!(px, &[0, 0, 255], "page {p} should be blue");
        }
    }
    reader_core::trim_caches(true);
}

#[cfg(feature = "system-fonts")]
#[test]
fn lazy_system_font_lookup_is_consistent_before_and_after_full_init() {
    let queries = [
        ("Arial", false, false),
        ("Arial", true, true),
        ("Liberation Sans", false, false),
        ("Times New Roman", true, false),
        ("NoSuchFontFamily99999", false, false),
    ];
    let before: Vec<_> = queries
        .iter()
        .map(|&(name, b, i)| reader_core::fonts::family(name, b, i).map(|(d, idx)| (d.as_ref().as_ref().len(), idx)))
        .collect();
    // Force full fontique collection initialization via `canonical_family`.
    let _ = reader_core::fonts::canonical_family("NoSuchFontFamily99999");
    let after: Vec<_> = queries
        .iter()
        .map(|&(name, b, i)| reader_core::fonts::family(name, b, i).map(|(d, idx)| (d.as_ref().as_ref().len(), idx)))
        .collect();
    assert_eq!(before, after);
    assert_eq!(before[4], None);
}

fn batch_direct_pdf(batched: bool) -> Vec<u8> {
    // Nine distinct nested clip paths push the sequential pass past its mask depth, so it
    // declines and the page stays on the batched path. When `batched` is true the stream is
    // padded past the 8 MB threshold (as a comment) so `Batch::for_page` activates and the
    // delegated draws run through `run_in_batch_direct`. When `batched` is false the stream
    // is identical without the padding comment, so the page renders on the standard command
    // path (no batch, no `run_in_batch_direct`).
    let mut content = String::new();
    for i in 0..9 {
        let x = i as f64 * 0.25;
        content.push_str(&format!(
            "q {x:.2} {x:.2} m {:.2} {:.2} l {:.2} {:.2} l h W n ",
            102.0 - x,
            x + 1.0,
            x + 2.0,
            66.0 - x
        ));
    }
    for _ in 0..9 {
        content.push_str("Q ");
    }
    // Opaque rect fills are consumed by Batch itself and establish non-paper batch pixels.
    content.push_str("0.2 0.6 0.2 rg 5 5 40 35 re f 0.8 0.2 0.1 rg 60 10 33 40 re f ");
    // Each clipped draw opens and closes its own clip so the unbatched command-path reference
    // matches per-delegation clip replay (both run_in_batch and run_in_batch_direct replay the
    // clip stack around each delegated draw individually).
    content.push_str("q 3 10 m 98 8 l 40 62 l h W n /Pattern cs /P1 scn 0 0 103 67 re f Q ");
    content.push_str("q 3 10 m 98 8 l 40 62 l h W n 0.9 0 0.9 RG 3 w 8 18 m 50 40 l 90 20 l S Q ");
    content.push_str("q 3 10 m 98 8 l 40 62 l h W n /G50 gs 0.1 0.9 0.8 rg 15 12 60 30 re f Q ");
    content.push_str("q /G50 gs 0 0.8 0.1 rg 70 56 m 100 58 l 100 64 l 70 64 l h f Q ");
    content.push_str("q /G50 gs 0 0 0.9 RG 2.5 w 10 3 m 35 3 l S Q ");
    if batched {
        content.push_str(&format!("\n%{}", "x".repeat(8_000_000)));
    }
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 103 67] /Resources << /Pattern << /P1 7 0 R >> /ExtGState << /G50 8 0 R >> >> /Contents 4 0 R >>".to_vec(),
        stream_obj("", content.as_bytes()),
        b"<< /FunctionType 2 /Domain [0 1] /C0 [0.1 0.2 0.8] /C1 [0.9 0.8 0.1] /N 1 >>".to_vec(),
        b"<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [0 0 103 0] /Function 5 0 R /Extend [true true] >>".to_vec(),
        b"<< /Type /Pattern /PatternType 2 /Shading 6 0 R >>".to_vec(),
        b"<< /Type /ExtGState /ca 0.5 /CA 0.5 >>".to_vec(),
    ];
    build_pdf(&objs)
}

#[test]
fn batched_direct_delegation_matches_backdrop_render() {
    // The 103x67 page has a >8 MB content stream, so `Batch::for_page` keeps the page's
    // pixels under `PageTheme::Original`; the nine initial clip pushes make the sequential
    // pass decline, leaving the batched path. The pattern gradient (non-solid paint),
    // clipped stroke (shaped clip), and /ca /CA 0.5 fill and stroke are all delegated out
    // of the batch, hitting `run_in_batch_direct`. The unpadded reference renders the exact
    // same operations without a batch (and `PageTheme::Night` stays on the command path,
    // verifying theme parity).
    let direct_doc = Document::from_bytes(batch_direct_pdf(true), None).unwrap();
    let reference_doc = Document::from_bytes(batch_direct_pdf(false), None).unwrap();
    for theme in [PageTheme::Original, PageTheme::Night] {
        let mut req = RenderRequest::page_f64(0, 1.0);
        req.theme = theme;
        let direct = direct_doc.render(&req, &CancelToken::new()).unwrap();
        let reference = reference_doc.render(&req, &CancelToken::new()).unwrap();
        assert_eq!((direct.width, direct.height), (103, 67), "theme {theme:?}");
        let diffs: Vec<_> = direct
            .data
            .as_chunks::<4>()
            .0
            .iter()
            .zip(reference.data.as_chunks::<4>().0.iter())
            .enumerate()
            .filter(|(_, (a, b))| a != b)
            .map(|(i, (a, b))| (i % 103, i / 103, *a, *b))
            .collect();
        assert!(diffs.is_empty(), "direct delegation differs for {theme:?} at {} px: {:?}", diffs.len(), &diffs[..diffs.len().min(10)]);
        let width = direct.width as usize;
        let px = |x: usize, y: usize| -> [u8; 4] {
            let i = (y * width + x) * 4;
            [direct.data[i], direct.data[i + 1], direct.data[i + 2], direct.data[i + 3]]
        };
        // Outside the diagonal clip and the alpha shapes, the pixel is the untouched paper.
        assert_eq!(px(100, 61), theme.paper(), "outside clip changed for {theme:?}");
        // Inside the clip the delegated gradient changed the pixel from the paper.
        let inside = px(55, 41);
        assert_ne!(inside, theme.paper(), "clipped gradient did not paint for {theme:?}");
        // The half-alpha fill and stroke changed their pixels from the paper.
        assert_ne!(px(95, 6), theme.paper(), "alpha fill did not paint for {theme:?}");
        assert_ne!(px(20, 63), theme.paper(), "alpha stroke did not paint for {theme:?}");
        let distinct = direct.data.as_chunks::<4>().0.iter().copied().collect::<std::collections::HashSet<_>>().len();
        assert!(distinct > 32, "theme {theme:?}: only {distinct} colors, expected gradient/AA/alpha variation");
        if theme == PageTheme::Original {
            assert_ne!(inside, [0, 0, 0, 255], "clipped gradient is black");
            // The clipped translucent stroke is blue over white, and the translucent fill is green.
            let blue = px(20, 63);
            assert!(blue[2] > blue[0] + 50, "alpha stroke not translucent blue: {blue:?}");
            let green = px(95, 6);
            assert!(green[1] > green[0] && green[1] > green[2], "alpha fill not translucent green: {green:?}");
            let stroke_present = (10..55).any(|y| {
                (10..95).any(|x| {
                    let p = px(x, y);
                    p[0] > 180 && p[2] > 180 && p[1] < 80
                })
            });
            assert!(stroke_present, "clipped magenta stroke is missing");
        }
    }
}
