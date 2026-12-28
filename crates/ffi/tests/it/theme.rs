//! Themed page rendering and the page-theme helper calls: READER_PAGE_THEME_* bits are the
//! single source of truth for paper, ink, darkness, contrast and ink correction.

use super::{open, pdf};
use reader::*;
use std::ptr;

fn custom(paper: u32, ink: u32, invert: bool) -> u64 {
    READER_PAGE_THEME_CUSTOM
        | if invert { READER_PAGE_THEME_INVERT_IMAGES } else { 0 }
        | (u64::from(paper) << 8)
        | (u64::from(ink) << 32)
}

fn pixel(px: &[u8], x: usize, y: usize, stride: usize) -> u32 {
    let i = y * stride + x * 4;
    (u32::from(px[i]) << 16) | (u32::from(px[i + 1]) << 8) | u32::from(px[i + 2])
}

#[test]
fn themed_renders_and_theme_helpers_follow_the_page_theme_bits() {
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 4 4] >>".into(),
    ]);
    let (s, d) = open(&bytes);
    assert_eq!(s, ReaderStatus::Ok);
    const W: usize = 8;
    const STRIDE: usize = W * 4;
    let mut px = vec![0u8; W * W * 4];
    let render = |flags: u32, theme: u64, px: &mut [u8]| {
        assert_eq!(
            unsafe { reader_render_themed(d, 0, 1.0, 0, 0, 8, 8, px.as_mut_ptr(), STRIDE, px.len(), ptr::null(), READER_RENDER_RGBX | flags, theme, ptr::null_mut()) },
            ReaderStatus::Ok
        );
    };
    let cases = [
        (READER_PAGE_THEME_SEPIA, 0x00F6EEDB),
        (READER_PAGE_THEME_SAGE, 0x00E3ECE3),
        (READER_PAGE_THEME_DARK, 0x0018181A),
        (READER_PAGE_THEME_DARK | READER_PAGE_THEME_INVERT_IMAGES, 0x0018181A),
        (custom(0x00FAF4E8, 0x003B3026, false), 0x00FAF4E8),
    ];
    for (theme, paper) in cases {
        px.fill(0);
        render(0, theme, &mut px);
        // Inside the page and past its edge, in either direction, all paper.
        assert_eq!(pixel(&px, 1, 1, STRIDE), paper, "theme {theme}");
        assert_eq!(pixel(&px, 7, 1, STRIDE), paper, "past edge x, theme {theme}");
        assert_eq!(pixel(&px, 1, 7, STRIDE), paper, "past edge y, theme {theme}");
        assert_eq!(pixel(&px, 7, 7, STRIDE), paper, "past edge, theme {theme}");
        assert_eq!(px[7 * STRIDE + 7 * 4 + 3], 255, "opaque past edge, theme {theme}");
    }
    // READER_RENDER_DARK_PAGES in flags is ignored when theme bits say original.
    px.fill(0);
    render(READER_RENDER_DARK_PAGES, READER_PAGE_THEME_ORIGINAL, &mut px);
    assert_eq!(pixel(&px, 1, 1, STRIDE), 0x00FFFFFF);
    assert_eq!(pixel(&px, 7, 7, STRIDE), 0x00FFFFFF);
    unsafe { reader_close(d) };

    assert_eq!(reader_page_theme_paper(READER_PAGE_THEME_ORIGINAL), 0x00FFFFFF);
    assert_eq!(reader_page_theme_ink(READER_PAGE_THEME_ORIGINAL), 0x00000000);
    assert_eq!(reader_page_theme_paper(READER_PAGE_THEME_SEPIA), 0x00F6EEDB);
    assert_eq!(reader_page_theme_ink(READER_PAGE_THEME_SEPIA), 0x003C2F1D);
    assert_eq!(reader_page_theme_paper(READER_PAGE_THEME_SAGE), 0x00E3ECE3);
    assert_eq!(reader_page_theme_ink(READER_PAGE_THEME_SAGE), 0x001F2E24);
    assert_eq!(reader_page_theme_paper(READER_PAGE_THEME_DARK), 0x0018181A);
    assert_eq!(reader_page_theme_ink(READER_PAGE_THEME_DARK), 0x00D8D8DA);
    assert_eq!(reader_page_theme_paper(custom(0x00FAF4E8, 0x003B3026, false)), 0x00FAF4E8);
    assert_eq!(reader_page_theme_ink(custom(0x00FAF4E8, 0x003B3026, false)), 0x003B3026);

    assert_eq!(reader_page_theme_is_dark(READER_PAGE_THEME_ORIGINAL), 0);
    assert_eq!(reader_page_theme_is_dark(READER_PAGE_THEME_SEPIA), 0);
    assert_eq!(reader_page_theme_is_dark(READER_PAGE_THEME_SAGE), 0);
    assert_eq!(reader_page_theme_is_dark(READER_PAGE_THEME_DARK), 1);
    assert_eq!(reader_page_theme_is_dark(READER_PAGE_THEME_DARK | READER_PAGE_THEME_INVERT_IMAGES), 1);
    assert_eq!(reader_page_theme_is_dark(custom(0x00FAF4E8, 0x003B3026, false)), 0);
    assert_eq!(reader_page_theme_is_dark(custom(0x0018181A, 0x00D8D8DA, true)), 1);

    let c = reader_page_theme_contrast(0x00FFFFFF, 0x00000000);
    assert!((c - 21.0).abs() < 1e-4, "{c}");
    let cream = reader_page_theme_contrast(0x00FAF4E8, 0x003B3026);
    assert!((7.0..13.0).contains(&cream), "{cream}");
    let improved = reader_page_theme_improve_ink(0x00FFFFFF, 0x00CCCCCC);
    assert_eq!(improved & 0xFF000000, 0);
    assert!(reader_page_theme_contrast(0x00FFFFFF, improved) >= 7.0, "{improved:#08x}");
    let mid = reader_page_theme_improve_ink(0x00777777, 0x00888888);
    assert_eq!(mid & 0xFF000000, 0);
    assert!(reader_page_theme_contrast(0x00777777, mid) >= 4.5, "{mid:#08x}");
}
