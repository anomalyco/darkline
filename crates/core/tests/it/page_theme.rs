//! Page theme (sepia/sage/custom/dark) colour, image and helper contracts.

use reader_core::{
    Bitmap, CancelToken, Document, PageAppearance, PagePreset, PageTheme, RenderRequest,
    contrast_ratio, format_contrast_floor, format_hex_rgb, improve_ink_contrast,
    is_hex_draft_valid, parse_hex_rgb, parse_hex_rgb_exact, relative_luminance,
};

const PAGE_W: u32 = 280;
const PAGE_H: u32 = 220;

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

fn photo_bytes() -> Vec<u8> {
    let mut data = Vec::with_capacity(8 * 8 * 3);
    for r in 0..8 {
        for c in 0..8 {
            let px: [u8; 3] = if r < 4 && c < 4 {
                [255, 0, 0]
            } else if r < 4 {
                [0, 0, 255]
            } else if c < 4 {
                [0, 255, 0]
            } else if r >= 6 && c >= 6 {
                [15, 15, 15]
            } else {
                [230, 180, 150]
            };
            data.extend_from_slice(&px);
        }
    }
    data
}

fn page_pdf() -> Vec<u8> {
    let content = b"0 0 0 rg 10 10 30 25 re f\n        0.972549 0.972549 0.972549 rg 60 150 70 50 re f\n        0 0 0 rg BT /F1 24 Tf 60 100 Td (Hello) Tj ET\n        q 48 0 0 48 180 140 cm /Im0 Do Q\n        0 0 0 rg q 20 0 0 20 240 20 cm /ImMask Do Q";
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {PAGE_W} {PAGE_H}]              /Resources << /XObject << /Im0 5 0 R /ImMask 6 0 R >> /Font << /F1 7 0 R >> >>              /Contents 4 0 R >>"
        )
        .into_bytes(),
        stream_obj("", content),
        stream_obj(
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceRGB /BitsPerComponent 8",
            &photo_bytes(),
        ),
        stream_obj(
            "/Type /XObject /Subtype /Image /Width 8 /Height 8 /ImageMask true /BitsPerComponent 1",
            // PDF image masks paint sample value 0 with the current fill colour and leave
            // value 1 transparent (ISO 32000-1 8.9.6.2), so 0x00 bytes paint a solid stencil.
            &[0x00; 8],
        ),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ];
    build_pdf(&objs)
}

fn render(doc: &Document, theme: PageTheme) -> Bitmap {
    let mut req = RenderRequest::page_f64(0, 1.0).threads(1);
    req.theme = theme;
    doc.render(&req, &CancelToken::new()).unwrap()
}

fn pixel(bm: &Bitmap, col: usize, row: usize) -> [u8; 4] {
    let i = (row * bm.width as usize + col) * 4;
    [bm.data[i], bm.data[i + 1], bm.data[i + 2], bm.data[i + 3]]
}

fn rgb(bm: &Bitmap, col: usize, row: usize) -> [u8; 3] {
    let p = pixel(bm, col, row);
    [p[0], p[1], p[2]]
}

fn rgb_diff(a: [u8; 3], b: [u8; 3]) -> u32 {
    u32::from(a[0].abs_diff(b[0])) + u32::from(a[1].abs_diff(b[1])) + u32::from(a[2].abs_diff(b[2]))
}

fn sum(p: [u8; 3]) -> u32 {
    u32::from(p[0]) + u32::from(p[1]) + u32::from(p[2])
}

fn find_pixel(bm: &Bitmap, x0: usize, y0: usize, x1: usize, y1: usize, target: [u8; 3]) -> (usize, usize) {
    let mut best = (x0, y0);
    let mut best_d = u32::MAX;
    for y in y0..y1 {
        for x in x0..x1 {
            let d = rgb_diff(rgb(bm, x, y), target);
            if d < best_d {
                best_d = d;
                best = (x, y);
            }
        }
    }
    assert!(best_d <= 6, "no pixel near {target:?} in image region, closest {best:?} distance {best_d}");
    best
}

fn region_min_pixel(bm: &Bitmap, x0: usize, y0: usize, x1: usize, y1: usize) -> (usize, usize, [u8; 3]) {
    let mut best = (x0, y0);
    let mut best_p = rgb(bm, x0, y0);
    for y in y0..y1 {
        for x in x0..x1 {
            let p = rgb(bm, x, y);
            if sum(p) < sum(best_p) {
                best = (x, y);
                best_p = p;
            }
        }
    }
    (best.0, best.1, best_p)
}

fn photo_matches(a: &Bitmap, b: &Bitmap) -> bool {
    for y in 33..79 {
        for x in 181..227 {
            if rgb(a, x, y) != rgb(b, x, y) {
                return false;
            }
        }
    }
    true
}

fn assert_photo_inverted(bm: &Bitmap, orig: &Bitmap, red: (usize, usize), skin: (usize, usize), dark: (usize, usize), label: &str) {
    let inv_red = rgb(bm, red.0, red.1);
    assert!(inv_red[0] > inv_red[1] && inv_red[0] > inv_red[2], "{label}: red hue shifted to {inv_red:?}");
    let orig_skin = rgb(orig, skin.0, skin.1);
    let inv_skin = rgb(bm, skin.0, skin.1);
    assert!(sum(orig_skin) > 500, "{label}: fixture skin pixel not bright: {orig_skin:?}");
    assert!(sum(inv_skin) + 100 < sum(orig_skin), "{label}: bright pixel did not darken: {inv_skin:?} vs {orig_skin:?}");
    let orig_dark = rgb(orig, dark.0, dark.1);
    let inv_dark = rgb(bm, dark.0, dark.1);
    assert!(sum(orig_dark) < 100, "{label}: fixture dark pixel not dark: {orig_dark:?}");
    assert!(sum(inv_dark) > sum(orig_dark) + 300, "{label}: dark pixel did not brighten: {inv_dark:?}");
}

#[test]
fn night_keeps_colour_photos_and_adapts_ink_and_stencil() {
    let doc = Document::from_bytes(page_pdf(), None).unwrap();
    let orig = render(&doc, PageTheme::Original);
    let night = render(&doc, PageTheme::Night);
    assert_eq!(pixel(&orig, 5, 5), [255, 255, 255, 255]);
    assert_eq!(pixel(&night, 5, 5), [24, 24, 26, 255]);
    let rect = rgb(&night, 25, 197);
    assert!(rect.iter().all(|&c| c > 190), "Night rect not light: {rect:?}");
    assert!(rgb_diff(rect, [0xD8, 0xD8, 0xDA]) <= 2, "Night rect {rect:?} vs DARK_INK");
    let stencil = rgb(&night, 250, 190);
    assert!(stencil.iter().all(|&c| c > 190), "Night stencil not light: {stencil:?}");
    assert!(rgb_diff(stencil, [0xD8, 0xD8, 0xDA]) <= 2, "Night stencil {stencil:?} vs DARK_INK");

    let (tx, ty, tpx) = region_min_pixel(&orig, 58, 90, 160, 130);
    assert!(sum(tpx) < 40, "text glyph in Original not black: {tpx:?}");
    let night_text = rgb(&night, tx, ty);
    assert!(night_text.iter().all(|&c| c > 190), "Night text at ({tx},{ty}): {night_text:?} (original {tpx:?})");

    assert!(photo_matches(&orig, &night), "Night changed colour photo pixels");
}

#[test]
fn night_inverted_inverts_photo_lightness_but_keeps_hue() {
    let doc = Document::from_bytes(page_pdf(), None).unwrap();
    let orig = render(&doc, PageTheme::Original);
    let inverted = render(&doc, PageTheme::NightInverted);
    assert_eq!(pixel(&inverted, 5, 5), [24, 24, 26, 255]);
    let rect = rgb(&inverted, 25, 197);
    assert!(rect.iter().all(|&c| c > 190), "NightInverted rect not light: {rect:?}");
    let stencil = rgb(&inverted, 250, 190);
    assert!(stencil.iter().all(|&c| c > 190), "NightInverted stencil not light: {stencil:?}");

    let red = find_pixel(&orig, 178, 30, 232, 84, [255, 0, 0]);
    let skin = find_pixel(&orig, 178, 30, 232, 84, [230, 180, 150]);
    let dark = find_pixel(&orig, 178, 30, 232, 84, [15, 15, 15]);
    assert_photo_inverted(&inverted, &orig, red, skin, dark, "NightInverted");
    assert!(!photo_matches(&orig, &inverted), "NightInverted left photo unchanged");

    // The other bright colour quadrants keep their hues too.
    let blue = find_pixel(&orig, 178, 30, 232, 84, [0, 0, 255]);
    let inv_blue = rgb(&inverted, blue.0, blue.1);
    assert!(inv_blue[2] > inv_blue[0] && inv_blue[2] > inv_blue[1], "blue hue shifted to {inv_blue:?}");
    let green = find_pixel(&orig, 178, 30, 232, 84, [0, 255, 0]);
    let inv_green = rgb(&inverted, green.0, green.1);
    assert!(inv_green[1] > inv_green[0] && inv_green[1] > inv_green[2], "green hue shifted to {inv_green:?}");
}

#[test]
fn sepia_sage_and_custom_themes_adapt_paper_ink_offwhite_and_photos() {
    let doc = Document::from_bytes(page_pdf(), None).unwrap();
    let orig = render(&doc, PageTheme::Original);
    let orig_offwhite = rgb(&orig, 95, 45);
    assert!(rgb_diff(orig_offwhite, [248, 248, 248]) <= 2, "fixture off-white box is {orig_offwhite:?}");

    let red = find_pixel(&orig, 178, 30, 232, 84, [255, 0, 0]);
    let skin = find_pixel(&orig, 178, 30, 232, 84, [230, 180, 150]);
    let dark = find_pixel(&orig, 178, 30, 232, 84, [15, 15, 15]);

    let light_custom = PageTheme::custom(PageTheme::DEFAULT_CUSTOM_PAPER, PageTheme::DEFAULT_CUSTOM_INK, false);
    let dark_keep = PageTheme::custom([0x1F, 0x1C, 0x18], [0xE6, 0xDF, 0xD3], true);
    let dark_invert = PageTheme::custom([0x1F, 0x1C, 0x18], [0xE6, 0xDF, 0xD3], false);
    assert!(dark_keep.keep_images());
    assert!(!dark_invert.keep_images());
    assert!(light_custom.keep_images());
    assert!(PageTheme::Sepia.keep_images());

    for (theme, invert) in [
        (PageTheme::Sepia, false),
        (PageTheme::Sage, false),
        (light_custom, false),
        (dark_keep, false),
        (dark_invert, true),
    ] {
        let bm = render(&doc, theme);
        let paper = theme.paper();
        assert_eq!(pixel(&bm, 5, 5), paper, "{theme:?}: paper");
        let ink = theme.ink_color();
        assert!(rgb_diff(rgb(&bm, 25, 197), [ink[0], ink[1], ink[2]]) <= 2, "{theme:?}: vector ink {:?} vs {ink:?}", rgb(&bm, 25, 197));
        assert!(
            rgb_diff(rgb(&bm, 250, 190), [ink[0], ink[1], ink[2]]) <= 2,
            "{theme:?}: stencil ink {:?} vs {ink:?}",
            rgb(&bm, 250, 190)
        );
        let off = rgb(&bm, 95, 45);
        assert_ne!(off, [248, 248, 248], "{theme:?}: off-white box stayed glowing");
        let paper_rgb = [paper[0], paper[1], paper[2]];
        assert!(rgb_diff(off, paper_rgb) <= 48, "{theme:?}: off-white {off:?} too far from paper {paper_rgb:?}");
        if invert {
            assert_photo_inverted(&bm, &orig, red, skin, dark, &format!("{theme:?}"));
            assert!(!photo_matches(&orig, &bm), "{theme:?}: photo did not invert");
        } else {
            assert!(photo_matches(&orig, &bm), "{theme:?}: colour photo changed");
        }
    }
}

#[test]
fn monochrome_scan_adapts_across_themes() {
    let mut gray = vec![255u8; 64 * 64];
    for y in 0..64 {
        for x in 20..30 {
            gray[y * 64 + x] = 0;
        }
    }
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 64] /Resources << /XObject << /Im0 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        stream_obj("", b"q 64 0 0 64 0 0 cm /Im0 Do Q"),
        stream_obj(
            "/Type /XObject /Subtype /Image /Width 64 /Height 64 /ColorSpace /DeviceGray /BitsPerComponent 8",
            &gray,
        ),
    ];
    let doc = Document::from_bytes(build_pdf(&objs), None).unwrap();
    let orig = render(&doc, PageTheme::Original);
    assert_eq!(rgb(&orig, 5, 32), [255, 255, 255]);
    assert_eq!(rgb(&orig, 25, 32), [0, 0, 0]);

    let light_custom = PageTheme::custom(PageTheme::DEFAULT_CUSTOM_PAPER, PageTheme::DEFAULT_CUSTOM_INK, true);
    let dark_keep = PageTheme::custom([0x1F, 0x1C, 0x18], [0xE6, 0xDF, 0xD3], true);
    let dark_invert = PageTheme::custom([0x1F, 0x1C, 0x18], [0xE6, 0xDF, 0xD3], false);
    for theme in [
        PageTheme::Night,
        PageTheme::NightInverted,
        PageTheme::Sepia,
        PageTheme::Sage,
        light_custom,
        dark_keep,
        dark_invert,
    ] {
        let bm = render(&doc, theme);
        let paper = theme.paper();
        let ink = theme.ink_color();
        assert!(
            rgb_diff(rgb(&bm, 5, 32), [paper[0], paper[1], paper[2]]) <= 2,
            "{theme:?}: scan paper {:?} vs {paper:?}",
            rgb(&bm, 5, 32)
        );
        assert!(
            rgb_diff(rgb(&bm, 25, 32), [ink[0], ink[1], ink[2]]) <= 2,
            "{theme:?}: scan ink {:?} vs {ink:?}",
            rgb(&bm, 25, 32)
        );
    }
}

#[test]
fn light_tinted_pages_keep_text_links_and_headings_readable() {
    let light_custom = PageTheme::custom([0xE8, 0xEE, 0xF4], [0x1F, 0x29, 0x33], true);
    for theme in [PageTheme::Sepia, PageTheme::Sage, light_custom] {
        let p = theme.paper();
        let paper = [p[0], p[1], p[2]];
        let rgb3 = |rgba: [u8; 4]| [rgba[0], rgba[1], rgba[2]];
        let caption = rgb3(theme.ink([97, 102, 107, 255], true));
        let link = rgb3(theme.ink([20, 92, 199, 255], true));
        let heading = rgb3(theme.ink([20, 25, 30, 255], true));
        let caption_ratio = contrast_ratio(paper, caption);
        let link_ratio = contrast_ratio(paper, link);
        let heading_ratio = contrast_ratio(paper, heading);
        assert!(caption_ratio >= 4.5, "{theme:?}: caption {caption:?} contrast {caption_ratio}");
        assert!(link_ratio >= 4.5, "{theme:?}: link {link:?} contrast {link_ratio}");
        assert!(heading_ratio >= 8.5, "{theme:?}: heading {heading:?} contrast {heading_ratio}");
    }
}

#[test]
fn page_theme_bits_round_trip() {
    assert_eq!(PageTheme::Original.to_bits(), 0);
    assert_eq!(PageTheme::Night.to_bits(), 1);
    assert_eq!(PageTheme::NightInverted.to_bits(), 9);
    assert_eq!(PageTheme::Sepia.to_bits(), 2);
    assert_eq!(PageTheme::Sage.to_bits(), 3);

    let light_custom = PageTheme::custom(PageTheme::DEFAULT_CUSTOM_PAPER, PageTheme::DEFAULT_CUSTOM_INK, false);
    assert_eq!(
        light_custom,
        PageTheme::Custom {
            paper: PageTheme::DEFAULT_CUSTOM_PAPER,
            ink: PageTheme::DEFAULT_CUSTOM_INK,
            invert_images: false,
        }
    );
    assert_eq!(PageTheme::custom(PageTheme::DEFAULT_CUSTOM_PAPER, PageTheme::DEFAULT_CUSTOM_INK, true), light_custom);

    let dark_keep = PageTheme::custom([0x1F, 0x1C, 0x18], [0xE6, 0xDF, 0xD3], true);
    let dark_invert = PageTheme::custom([0x1F, 0x1C, 0x18], [0xE6, 0xDF, 0xD3], false);
    assert_eq!(dark_keep.to_bits() & 8, 0);
    assert_eq!(dark_invert.to_bits() & 8, 8);

    for theme in [
        PageTheme::Original,
        PageTheme::Sepia,
        PageTheme::Sage,
        PageTheme::Night,
        PageTheme::NightInverted,
        light_custom,
        dark_keep,
        dark_invert,
    ] {
        assert_eq!(PageTheme::from_bits(theme.to_bits()), theme, "round trip {theme:?}");
    }
    assert_eq!(PageTheme::from_bits(7), PageTheme::Original);

    let paper = PageTheme::DEFAULT_CUSTOM_PAPER;
    let ink = PageTheme::DEFAULT_CUSTOM_INK;
    let pbits = ((u64::from(paper[0]) << 16) | (u64::from(paper[1]) << 8) | u64::from(paper[2])) << 8;
    let ibits = ((u64::from(ink[0]) << 16) | (u64::from(ink[1]) << 8) | u64::from(ink[2])) << 32;
    let decoded = PageTheme::from_bits(4 | 8 | pbits | ibits);
    assert_eq!(decoded, light_custom, "light Custom must force invert_images = false");
    assert_eq!(PageTheme::Night.with_keep_images(false), PageTheme::NightInverted);
    assert_eq!(PageTheme::NightInverted.with_keep_images(true), PageTheme::Night);
    assert_eq!(dark_invert.with_keep_images(true), dark_keep);
}

#[test]
fn hex_contrast_and_ink_helpers() {
    assert_eq!(parse_hex_rgb_exact("#F6E"), None);
    assert_eq!(parse_hex_rgb_exact("#F6EEDBFF"), None);
    assert_eq!(parse_hex_rgb_exact("#F6EEDB"), Some([0xF6, 0xEE, 0xDB]));
    assert_eq!(parse_hex_rgb_exact(" f6eedb "), Some([0xF6, 0xEE, 0xDB]));
    assert_eq!(parse_hex_rgb("#F6E"), Some([0xFF, 0x66, 0xEE]));
    assert_eq!(parse_hex_rgb("f6eedb"), Some([0xF6, 0xEE, 0xDB]));
    assert_eq!(parse_hex_rgb("#F6EEDBFF"), None);
    assert_eq!(parse_hex_rgb("#F6EE"), None);
    assert!(is_hex_draft_valid("#F6E"));
    assert!(is_hex_draft_valid("#"));
    assert!(!is_hex_draft_valid("#F6G"));
    assert!(!is_hex_draft_valid("#1234567"));
    assert_eq!(format_hex_rgb([0xF6, 0xEE, 0xDB]), "#F6EEDB");
    assert_eq!(format_contrast_floor(4.48), "4.4");
    assert_eq!(format_contrast_floor(1.0), "1.0");
    assert!((relative_luminance([255; 3]) - 1.0).abs() < 1e-5);
    assert!(relative_luminance([0; 3]).abs() < 1e-6);

    let papers = [[255, 255, 255], [0, 0, 0], PageTheme::SEPIA_PAPER, PageTheme::DARK_PAPER, [0x77, 0x77, 0x77]];
    for paper in papers {
        for ink in [[0x80, 0x80, 0x80], [0x90, 0x30, 0x30], PageTheme::DARK_PAPER] {
            let improved = improve_ink_contrast(paper, ink);
            let ratio = contrast_ratio(paper, improved);
            assert!(ratio >= 4.5 - 1e-4, "paper {paper:?} ink {ink:?} -> {improved:?} ratio {ratio}");
            let reachable = contrast_ratio(paper, [0, 0, 0]).max(contrast_ratio(paper, [255, 255, 255])) >= 7.0;
            if reachable {
                assert!(ratio >= 7.0 - 1e-4, "paper {paper:?} ink {ink:?} -> {improved:?} ratio {ratio} below 7");
            }
        }
    }
    let already = [0x18, 0x18, 0x1A];
    assert_eq!(improve_ink_contrast([255; 3], already), already);
    let mid_gray = improve_ink_contrast([0x77; 3], [0x88; 3]);
    assert!(contrast_ratio([0x77; 3], mid_gray) >= 4.5);
    let red_fixed = improve_ink_contrast([255; 3], [0xA0, 0x70, 0x70]);
    assert!(red_fixed[0] > red_fixed[1] && red_fixed[0] > red_fixed[2], "coloured ink hue lost: {red_fixed:?}");
    assert!(contrast_ratio([255; 3], red_fixed) >= 7.0);
}

#[test]
fn render_request_defaults_to_original_and_presets_resolve() {
    assert_eq!(RenderRequest::page(0, 1.0).theme, PageTheme::Original);
    assert_eq!(RenderRequest::page_f64(0, 1.0).theme, PageTheme::Original);
    assert_eq!(PagePreset::default(), PagePreset::Original);
    assert_eq!(PageAppearance::default(), PageAppearance::Original);
    assert_eq!(PagePreset::parse(" night "), Some(PagePreset::Dark));
    assert_eq!(PagePreset::parse("LIGHT"), Some(PagePreset::Original));
    assert_eq!(PageAppearance::parse("system"), Some(PageAppearance::FollowApp));
    assert_eq!(PageAppearance::Dark.resolve(false, PageTheme::DEFAULT_CUSTOM_PAPER, PageTheme::DEFAULT_CUSTOM_INK, true), PageTheme::Night);
    assert_eq!(PageAppearance::FollowApp.resolve(false, PageTheme::DEFAULT_CUSTOM_PAPER, PageTheme::DEFAULT_CUSTOM_INK, true), PageTheme::Original);
    assert_eq!(PageAppearance::Sepia.resolve(true, PageTheme::DEFAULT_CUSTOM_PAPER, PageTheme::DEFAULT_CUSTOM_INK, true), PageTheme::Sepia);
    assert_eq!(PagePreset::Custom.resolve([0x1F, 0x1C, 0x18], [0xE6, 0xDF, 0xD3], false).to_bits() & 8, 8);
}
