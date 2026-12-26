//! End-to-end integration tests for `reader-win-shell` (single test binary per crate).

use std::io::{self, Cursor, Read};
use std::sync::Arc;
use std::time::Duration;

use reader_win_shell::limits::{
    MAX_DPI, MAX_INITIAL_RESERVE, MAX_THUMBNAIL_SIDE, MAX_ZOOM, MIN_DPI, MIN_ZOOM,
};
use reader_win_shell::registry::{
    APPID_PREVHOST_64, CLSID_PREVIEW_HANDLER, CLSID_PREVIEW_HANDLER_U128, CLSID_THUMBNAIL_PROVIDER,
    CLSID_THUMBNAIL_PROVIDER_U128, IID_PREVIEW_HANDLER, IID_THUMBNAIL_PROVIDER, MemoryRegistry,
    PDF_DOC_ICON_RESOURCE_ID, PREVIEW_HANDLERS_KEY, RegistryStore, ShellRegistration, clsid_key,
    default_icon_value, pdf_shellex_key, progid_shellex_key, register_shell_handlers,
    unregister_shell_handlers,
};
use reader_win_shell::{
    AlphaKind, CancelToken, PreviewAction, PreviewOptions, PreviewSession, PreviewStatus, ShellError,
    ThumbnailOptions, ToolbarButton, ZoomMode, fit_within, read_bounded, read_bounded_io,
    render_thumbnail, rgba_to_bgra_premultiplied, run_with_deadline,
};

/// Minimal valid PDF builder from 1-based object bodies.
fn build_pdf(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let mut offsets = Vec::with_capacity(objs.len());
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes(),
    );
    out
}

/// Single-page PDF whose top half is `top_rgb` and bottom half is `bot_rgb` (in PDF user space,
/// y=0 is bottom, so `y in [h/2, h]` is the visual top half when `/Rotate 0`).
fn two_tone_pdf(w: u32, h: u32, extra_page_dict: &str, top_rgb: (f32, f32, f32), bot_rgb: (f32, f32, f32)) -> Vec<u8> {
    let half = h / 2;
    let stream = format!(
        "{} {} {} rg 0 0 {w} {half} re f\n{} {} {} rg 0 {half} {w} {} re f\n",
        bot_rgb.0, bot_rgb.1, bot_rgb.2, top_rgb.0, top_rgb.1, top_rgb.2, h - half
    );
    build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] {extra_page_dict} /Contents 4 0 R >>"),
        format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()),
    ])
}

/// Multi-page PDF where each page is filled with a solid RGB color.
fn multi_page_pdf(pages: &[(u32, u32, (f32, f32, f32))]) -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        String::new(), // placeholder for /Pages
    ];
    let mut kids = Vec::new();
    for &(w, h, (r, g, b)) in pages {
        let page_id = objs.len() + 1;
        let content_id = page_id + 1;
        kids.push(format!("{page_id} 0 R"));
        let stream = format!("{r} {g} {b} rg 0 0 {w} {h} re f\n");
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Contents {content_id} 0 R >>"
        ));
        objs.push(format!("<< /Length {} >>\nstream\n{stream}endstream", stream.len()));
    }
    objs[1] = format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), kids.len());
    build_pdf(&objs)
}

/// Minimal PDF with a standard RC4 `/Encrypt` dictionary requiring a non-empty user password.
fn encrypted_pdf() -> Vec<u8> {
    let mut out = b"%PDF-1.4\n".to_vec();
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>",
        "<< /Filter /Standard /V 1 /R 2 /O <000102030405060708090A0B0C0D0E0F101112131415161718191A1B1C1D1E1F> /U <FFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFFF> /P -4 >>",
    ];
    let mut offsets = Vec::new();
    for (i, body) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{body}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(b"xref\n0 5\n0000000000 65535 f \n");
    for off in offsets {
        out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
    }
    out.extend_from_slice(
        format!(
            "trailer\n<< /Size 5 /Root 1 0 R /Encrypt 4 0 R /ID [<0102030405060708090A0B0C0D0E0F10> <0102030405060708090A0B0C0D0E0F10>] >>\nstartxref\n{xref}\n%%EOF\n"
        )
        .as_bytes(),
    );
    out
}

fn format_guid_u128(v: u128) -> String {
    let d1 = (v >> 96) as u32;
    let d2 = ((v >> 80) & 0xFFFF) as u16;
    let d3 = ((v >> 64) & 0xFFFF) as u16;
    let d4 = ((v >> 48) & 0xFFFF) as u16;
    let d5 = v & 0xFFFF_FFFF_FFFF;
    format!("{{{d1:08X}-{d2:04X}-{d3:04X}-{d4:04X}-{d5:012X}}}")
}

#[test]
fn clsid_strings_and_u128_constants_match() {
    assert_eq!(format_guid_u128(CLSID_THUMBNAIL_PROVIDER_U128), CLSID_THUMBNAIL_PROVIDER);
    assert_eq!(format_guid_u128(CLSID_PREVIEW_HANDLER_U128), CLSID_PREVIEW_HANDLER);
    assert_ne!(CLSID_THUMBNAIL_PROVIDER, CLSID_PREVIEW_HANDLER);
    assert_eq!(PDF_DOC_ICON_RESOURCE_ID, 2);
    assert_eq!(
        default_icon_value(r"C:\Users\u\AppData\Local\Programs\Reader\reader-desktop.exe"),
        r#""C:\Users\u\AppData\Local\Programs\Reader\reader-desktop.exe",-2"#
    );
}

#[test]
fn fallback_pdf_doc_ico_contains_valid_png_sizes() {
    let ico_path = std::path::Path::new(env!("CARGO_MANIFEST_DIR"))
        .join("../../apps/desktop/assets/icon/pdf-doc.ico");
    let data = std::fs::read(&ico_path).expect("read pdf-doc.ico");
    assert!(data.len() >= 6);
    assert_eq!(u16::from_le_bytes([data[0], data[1]]), 0, "reserved");
    assert_eq!(u16::from_le_bytes([data[2], data[3]]), 1, "ICO type");
    let count = u16::from_le_bytes([data[4], data[5]]) as usize;
    let expected_sizes = [16u32, 20, 24, 32, 36, 48, 64, 128, 256];
    assert_eq!(count, expected_sizes.len());
    assert!(data.len() >= 6 + 16 * count);

    for (i, &sz) in expected_sizes.iter().enumerate() {
        let at = 6 + 16 * i;
        let w = if data[at] == 0 { 256 } else { u32::from(data[at]) };
        let h = if data[at + 1] == 0 { 256 } else { u32::from(data[at + 1]) };
        let bpp = u16::from_le_bytes([data[at + 6], data[at + 7]]);
        let len = u32::from_le_bytes(data[at + 8..at + 12].try_into().unwrap()) as usize;
        let off = u32::from_le_bytes(data[at + 12..at + 16].try_into().unwrap()) as usize;
        assert_eq!((w, h, bpp), (sz, sz, 32));
        let png = &data[off..off + len];
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n", "entry {sz} is PNG");
        assert_eq!(&png[12..16], b"IHDR");
        let pw = u32::from_be_bytes(png[16..20].try_into().unwrap());
        let ph = u32::from_be_bytes(png[20..24].try_into().unwrap());
        assert_eq!((pw, ph), (sz, sz));
        assert_eq!(png[24], 8, "8-bit depth");
        assert_eq!(png[25], 6, "RGBA color type");
    }
}

#[test]
fn bgra32_packing_swaps_channels_premultiplies_and_validates() {
    // Opaque 2x2: top-left red, top-right green, bottom-left blue, bottom-right white.
    let rgba = [
        255, 0, 0, 255, 0, 255, 0, 255,
        0, 0, 255, 255, 255, 255, 255, 255,
    ];
    let dib = rgba_to_bgra_premultiplied(2, 2, &rgba).unwrap();
    assert_eq!(dib.width, 2);
    assert_eq!(dib.height, 2);
    assert_eq!(dib.stride, 8);
    assert_eq!(dib.dib_bi_height(), -2);
    assert_eq!(dib.alpha, AlphaKind::Opaque);
    assert_eq!(dib.pixel(0, 0), Some([0, 0, 255, 255]));
    assert_eq!(dib.pixel(1, 0), Some([0, 255, 0, 255]));
    assert_eq!(dib.pixel(0, 1), Some([255, 0, 0, 255]));
    assert_eq!(dib.pixel(1, 1), Some([255, 255, 255, 255]));
    assert_eq!(dib.pixel(2, 0), None);

    // Exhaustive premultiplication invariant: for every (c, a), output channel <= a.
    let mut all = Vec::with_capacity(256 * 256 * 4);
    for a in 0u8..=255 {
        for c in 0u8..=255 {
            all.extend_from_slice(&[c, 255 - c, c / 2, a]);
        }
    }
    let premul = rgba_to_bgra_premultiplied(256, 256, &all).unwrap();
    assert_eq!(premul.alpha, AlphaKind::Premultiplied);
    for px in premul.data.as_chunks::<4>().0 {
        let [b, g, r, a] = *px;
        assert!(b <= a && g <= a && r <= a, "unpremultiplied pixel: {px:?}");
    }
    assert_eq!(premul.pixel(255, 0), Some([0, 0, 0, 0]));
    assert_eq!(premul.pixel(255, 128), Some([64, 0, 128, 128]));

    // Validation errors.
    assert!(matches!(rgba_to_bgra_premultiplied(0, 1, &[]), Err(ShellError::InvalidArgument(_))));
    assert!(matches!(rgba_to_bgra_premultiplied(1, 0, &[]), Err(ShellError::InvalidArgument(_))));
    assert!(matches!(rgba_to_bgra_premultiplied(2, 2, &[0; 12]), Err(ShellError::InvalidArgument(_))));
    assert!(matches!(rgba_to_bgra_premultiplied(i32::MAX as u32 + 1, 1, &[]), Err(ShellError::InvalidArgument(_))));
}

#[test]
fn fit_within_preserves_aspect_and_rejects_bad_inputs() {
    let (w, h, _) = fit_within(200.0, 400.0, 256, 256, 256 * 256).unwrap();
    assert_eq!((w, h), (128, 256));

    let (w, h, _) = fit_within(400.0, 200.0, 256, 256, 256 * 256).unwrap();
    assert_eq!((w, h), (256, 128));

    // Pixel budget tighter than side cap.
    let (w, h, _) = fit_within(100.0, 100.0, 1000, 1000, 10_000).unwrap();
    assert!(w <= 100 && h <= 100 && u64::from(w) * u64::from(h) <= 10_000);

    // Extreme aspect ratios stay strictly within bounds.
    for (pw, ph) in [(100_000.0, 1.0), (1.0, 100_000.0), (0.001, 1000.0), (1e20, 1.0)] {
        let (w, h, s) = fit_within(pw, ph, 256, 256, 100).unwrap();
        assert!((1..=256).contains(&w) && (1..=256).contains(&h), "{pw}x{ph} -> {w}x{h}");
        assert!(u64::from(w) * u64::from(h) <= 100, "{pw}x{ph} -> {w}x{h}");
        assert!(s.is_finite() && s > 0.0);
    }

    for (pw, ph) in [(0.0, 100.0), (-5.0, 100.0), (f32::NAN, 100.0), (100.0, f32::INFINITY)] {
        assert!(fit_within(pw, ph, 256, 256, 65536).is_err());
    }
    assert!(fit_within(100.0, 100.0, 0, 256, 65536).is_err());
    assert!(fit_within(100.0, 100.0, 256, 256, 0).is_err());
}

#[test]
fn read_bounded_enforces_limits_hints_and_cancellation() {
    let cancel = CancelToken::new();

    // Exact fit succeeds; one byte over fails.
    let data = vec![0xABu8; 1024];
    assert_eq!(read_bounded_io(&mut Cursor::new(&data), Some(1024), 1024, &cancel).unwrap(), data);
    assert_eq!(
        read_bounded_io(&mut Cursor::new(&data), None, 1023, &cancel),
        Err(ShellError::TooLarge { limit: 1023 })
    );

    // Oversized hint fails without calling read_chunk once.
    let mut calls = 0usize;
    let err = read_bounded(|_| { calls += 1; Ok(0) }, Some(1025), 1024, &cancel);
    assert_eq!(err, Err(ShellError::TooLarge { limit: 1024 }));
    assert_eq!(calls, 0);

    // Lying large hint (within limit) caps eager capacity at MAX_INITIAL_RESERVE.
    let mut done = false;
    let small = read_bounded(
        |buf| {
            if done { return Ok(0); }
            done = true;
            buf[0] = b'%';
            Ok(1)
        },
        Some(64 * 1024 * 1024),
        64 * 1024 * 1024,
        &cancel,
    )
    .unwrap();
    assert_eq!(small, b"%");
    assert!(small.capacity() <= MAX_INITIAL_RESERVE * 2);

    // Empty stream.
    assert_eq!(read_bounded_io(&mut Cursor::new(b""), Some(0), 64, &cancel), Err(ShellError::Empty));
    // Zero limit.
    assert_eq!(read_bounded_io(&mut Cursor::new(b"a"), None, 0, &cancel), Err(ShellError::TooLarge { limit: 0 }));
    // Buggy stream claiming more bytes than buffer length.
    assert!(matches!(read_bounded(|buf| Ok(buf.len() + 1), None, 64, &cancel), Err(ShellError::Io(_))));

    // Cancellation mid-stream.
    let mid = CancelToken::new();
    let mid_clone = mid.clone();
    let err = read_bounded(
        |buf| {
            buf[0] = 1;
            mid_clone.cancel();
            Ok(1)
        },
        None,
        1024,
        &mid,
    );
    assert_eq!(err, Err(ShellError::Cancelled));

    // Interrupted read retries cleanly.
    struct InterruptOnce(bool, &'static [u8]);
    impl Read for InterruptOnce {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if !self.0 {
                self.0 = true;
                return Err(io::Error::new(io::ErrorKind::Interrupted, "retry"));
            }
            let n = self.1.len().min(buf.len());
            buf[..n].copy_from_slice(&self.1[..n]);
            self.1 = &self.1[n..];
            Ok(n)
        }
    }
    let mut r = InterruptOnce(false, b"hello");
    assert_eq!(read_bounded_io(&mut r, None, 16, &cancel).unwrap(), b"hello");
}

#[test]
fn run_with_deadline_handles_timeout_cancel_and_panic() {
    let parent = CancelToken::new();
    assert_eq!(run_with_deadline(Duration::from_secs(1), &parent, |_| Ok(42)), Ok(42));
    assert_eq!(run_with_deadline::<()>(Duration::ZERO, &parent, |_| Ok(())), Err(ShellError::TimedOut));
    assert!(!parent.is_cancelled(), "zero timeout must not cancel parent");

    // Panic is contained.
    let panicked = run_with_deadline::<()>(Duration::from_secs(1), &parent, |_| panic!("boom"));
    assert_eq!(panicked, Err(ShellError::Panicked));

    // Pre-cancelled parent.
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert_eq!(run_with_deadline::<()>(Duration::from_secs(1), &cancelled, |_| Ok(())), Err(ShellError::Cancelled));
}

#[test]
fn thumbnail_orientation_colors_rotation_crop_and_errors() {
    let cancel = CancelToken::new();
    let opts = ThumbnailOptions::default();

    // Portrait 200x400: top half RED, bottom half BLUE -> verify top-down BGRA32!
    let portrait = two_tone_pdf(200, 400, "", (1.0, 0.0, 0.0), (0.0, 0.0, 1.0));
    let dib = render_thumbnail(portrait, 200, &opts, &cancel).unwrap();
    assert_eq!((dib.width, dib.height), (100, 200));
    assert_eq!(dib.stride, 400);
    assert_eq!(dib.dib_bi_height(), -200);
    assert_eq!(dib.alpha, AlphaKind::Opaque);
    let top = dib.pixel(50, 25).unwrap();
    let bot = dib.pixel(50, 175).unwrap();
    assert!(top[2] > 220 && top[0] < 20 && top[1] < 20 && top[3] == 255, "expected red BGRA at top, got {top:?}");
    assert!(bot[0] > 220 && bot[2] < 20 && bot[1] < 20 && bot[3] == 255, "expected blue BGRA at bottom, got {bot:?}");

    // Landscape 400x200.
    let landscape = two_tone_pdf(400, 200, "", (0.0, 1.0, 0.0), (1.0, 0.0, 0.0));
    let dib = render_thumbnail(landscape, 200, &opts, &cancel).unwrap();
    assert_eq!((dib.width, dib.height), (200, 100));

    // Rotated 90 and 270 degrees turn portrait 200x400 into landscape.
    for rot in [90, 270] {
        let rotated = two_tone_pdf(200, 400, &format!("/Rotate {rot}"), (1.0, 0.0, 0.0), (0.0, 0.0, 1.0));
        let dib = render_thumbnail(rotated, 200, &opts, &cancel).unwrap();
        assert_eq!((dib.width, dib.height), (200, 100), "rotate {rot}");
    }

    // CropBox turns a 600x600 MediaBox into a 300x150 (2:1) landscape thumbnail.
    let cropped = two_tone_pdf(600, 600, "/CropBox [0 0 300 150]", (1.0, 0.0, 0.0), (0.0, 0.0, 1.0));
    let dib = render_thumbnail(cropped, 200, &opts, &cancel).unwrap();
    assert_eq!((dib.width, dib.height), (200, 100));

    // Huge cx is clamped to opts.max_side (and never exceeds MAX_THUMBNAIL_SIDE).
    let small_opts = ThumbnailOptions { max_side: 64, max_pixels: 64 * 64, timeout: Duration::from_secs(5) };
    let sq = two_tone_pdf(100, 100, "", (1.0, 0.0, 0.0), (0.0, 0.0, 1.0));
    let dib = render_thumbnail(sq.clone(), u32::MAX, &small_opts, &cancel).unwrap();
    assert_eq!((dib.width, dib.height), (64, 64));
    assert!(dib.width <= MAX_THUMBNAIL_SIDE);

    // cx == 0, empty, corrupt, zero-page, encrypted, cancelled.
    assert!(matches!(render_thumbnail(sq.clone(), 0, &opts, &cancel), Err(ShellError::InvalidArgument(_))));
    assert_eq!(render_thumbnail(Vec::new(), 128, &opts, &cancel), Err(ShellError::Empty));
    assert!(matches!(render_thumbnail(b"not a pdf at all".to_vec(), 128, &opts, &cancel), Err(ShellError::InvalidPdf(_))));
    assert!(matches!(render_thumbnail(b"%PDF-1.7\ntruncated".to_vec(), 128, &opts, &cancel), Err(ShellError::InvalidPdf(_))));
    let zero_pages = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [] /Count 0 >>".into(),
    ]);
    assert!(matches!(
        render_thumbnail(zero_pages, 128, &opts, &cancel),
        Err(ShellError::NoPages | ShellError::InvalidPdf(_))
    ));
    assert_eq!(render_thumbnail(encrypted_pdf(), 128, &opts, &cancel), Err(ShellError::Encrypted));

    let c = CancelToken::new();
    c.cancel();
    assert_eq!(render_thumbnail(sq, 128, &opts, &c), Err(ShellError::Cancelled));

    // Hostile extreme MediaBox stays bounded and never panics.
    let hostile = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 999999999 1] >>".into(),
    ]);
    if let Ok(d) = render_thumbnail(hostile, 128, &opts, &cancel) {
        assert!(d.width <= 128 && d.height <= 128 && d.width >= 1 && d.height >= 1);
    }
}

#[test]
fn preview_session_navigation_zoom_dpi_cache_and_toolbar() {
    let cancel = CancelToken::new();
    let pdf = multi_page_pdf(&[
        (200, 300, (1.0, 0.0, 0.0)),
        (300, 200, (0.0, 1.0, 0.0)),
        (200, 200, (0.0, 0.0, 1.0)),
    ]);
    let mut s = PreviewSession::new(PreviewOptions {
        max_side: 1024,
        max_pixels: 1024 * 1024,
        timeout: Duration::from_secs(5),
    });
    assert_eq!(s.status(), &PreviewStatus::Empty);
    assert_eq!(s.render_current(&cancel).unwrap_err(), ShellError::NotInitialized);

    assert_eq!(s.load_bytes(pdf, &cancel).unwrap(), 3);
    assert_eq!(s.status(), &PreviewStatus::Ready);
    assert_eq!(s.page(), 0);
    s.set_viewport(400, 500);

    // Cache hit returns the exact same Arc.
    let b1 = s.render_current_shared(&cancel).unwrap();
    let b2 = s.render_current_shared(&cancel).unwrap();
    assert!(Arc::ptr_eq(&b1, &b2));
    let px0 = b1.pixel(b1.width / 2, b1.height / 2).unwrap();
    assert!(px0[2] > 220 && px0[0] < 20, "page 0 should be red BGRA, got {px0:?}");

    // Navigation and clamping.
    assert!(!s.prev_page());
    assert!(s.next_page());
    assert_eq!(s.page(), 1);
    let b_p1 = s.render_current_shared(&cancel).unwrap();
    assert!(!Arc::ptr_eq(&b1, &b_p1));
    let px1 = b_p1.pixel(b_p1.width / 2, b_p1.height / 2).unwrap();
    assert!(px1[1] > 220 && px1[2] < 20, "page 1 should be green BGRA, got {px1:?}");

    assert!(s.go_to_page(999));
    assert_eq!(s.page(), 2);
    assert!(!s.next_page());
    assert!(s.first_page());
    assert_eq!(s.page(), 0);
    assert!(s.last_page());
    assert_eq!(s.page(), 2);

    // DPI clamping and zoom bounds.
    s.set_dpi(1);
    assert_eq!(s.dpi(), MIN_DPI);
    s.set_dpi(9999);
    assert_eq!(s.dpi(), MAX_DPI);
    s.set_dpi(144);
    assert_eq!(s.dpi(), 144);

    assert!(!s.set_zoom_factor(f64::NAN));
    assert!(!s.set_zoom_factor(f64::INFINITY));
    assert!(!s.set_zoom_factor(-1.0));
    assert!(!s.set_zoom_factor(0.0));
    assert!(s.set_zoom_factor(100.0));
    assert_eq!(s.zoom_mode(), ZoomMode::Factor(MAX_ZOOM));
    assert!(s.set_zoom_factor(0.01));
    assert_eq!(s.zoom_mode(), ZoomMode::Factor(MIN_ZOOM));

    // Zoom in so page overflows viewport, then scroll and wheel-scroll.
    s.set_dpi(96);
    s.set_viewport(300, 300);
    s.set_zoom_factor(3.0);
    let layout = s.layout().unwrap();
    assert!(layout.max_scroll_y > 0);
    assert!(s.scroll_by(0, 50));
    assert_eq!(s.scroll().1, 50.min(layout.max_scroll_y));
    s.scroll_by(0, i32::MAX);
    assert_eq!(s.scroll().1, layout.max_scroll_y);

    // FitPage resets scroll; sub-detent touchpad deltas accumulate to 120 before stepping pages.
    assert!(s.apply(PreviewAction::FitPage));
    assert_eq!(s.scroll(), (0, 0));
    assert!(!s.wheel_scroll(40, false));
    assert_eq!(s.page(), 2);
    // Direction reversal clears accumulated remainder.
    assert!(!s.wheel_scroll(-40, false));
    assert!(!s.wheel_scroll(60, false));
    assert_eq!(s.page(), 2);
    assert!(s.wheel_scroll(60, false));
    assert_eq!(s.page(), 1);
    assert!(s.wheel_scroll(-120, false));
    assert_eq!(s.page(), 2);
    let before_zoom = s.effective_zoom();
    assert!(s.wheel_scroll(120, true));
    assert!(s.effective_zoom() >= before_zoom);

    // Toolbar buttons don't overlap and each center hit-tests back to itself.
    s.set_viewport(480, 400);
    let (buttons, label) = s.toolbar_buttons();
    assert_eq!(buttons.len(), 5);
    assert!(label.is_some());
    for (i, &(btn, r)) in buttons.iter().enumerate() {
        let cx = (r.left + r.right) / 2;
        let cy = (r.top + r.bottom) / 2;
        assert_eq!(s.toolbar_hit_test(cx, cy), Some(btn));
        for &(_, other) in &buttons[i + 1..] {
            assert!(r.right <= other.left || other.right <= r.left, "overlapping buttons: {r:?} vs {other:?}");
        }
    }
    assert!(s.apply_button(ToolbarButton::PrevPage));
    assert_eq!(s.page(), 1);

    // Encrypted error message and clean unload.
    assert_eq!(s.load_bytes(encrypted_pdf(), &cancel), Err(ShellError::Encrypted));
    assert!(s.error_message().is_some_and(|m| m.contains("password")));
    assert_eq!(s.page_count(), 0);
    s.unload();
    assert_eq!(s.status(), &PreviewStatus::Empty);
    assert!(s.error_message().is_none());
}

#[test]
fn registry_install_upgrade_uninstall_and_foreign_handler_preservation() {
    let mut reg = MemoryRegistry::new();
    let cfg_v1 = ShellRegistration {
        app_name: "Reader",
        bundle_id: "example.reader",
        progid: "example.reader.pdf",
        dll_path: r"C:\Users\u\AppData\Local\Programs\Reader\v1\reader-shell.dll",
    };
    let cfg_v2 = ShellRegistration {
        dll_path: r"C:\Users\u\AppData\Local\Programs\Reader\v2\reader-shell.dll",
        ..cfg_v1
    };

    // Validation.
    assert!(register_shell_handlers(&mut reg, &ShellRegistration { dll_path: " ", ..cfg_v1 }).is_err());
    assert!(register_shell_handlers(&mut reg, &ShellRegistration { bundle_id: "", ..cfg_v1 }).is_err());
    assert!(register_shell_handlers(&mut reg, &ShellRegistration { progid: "", ..cfg_v1 }).is_err());

    // Pre-existing foreign PreviewHandlers entry and prior HKCU .pdf preview handler A.
    let foreign_a = "{11111111-1111-1111-1111-111111111111}";
    let foreign_b = "{22222222-2222-2222-2222-222222222222}";
    reg.set_string(PREVIEW_HANDLERS_KEY, foreign_a, "Other Preview").unwrap();
    reg.set_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "", foreign_a).unwrap();
    // Unrelated extra value inside .pdf thumbnail ShellEx key must survive uninstall.
    reg.set_string(&pdf_shellex_key(IID_THUMBNAIL_PROVIDER), "KeepMe", "yes").unwrap();

    // Install v1.
    register_shell_handlers(&mut reg, &cfg_v1).unwrap();
    let tk = clsid_key(CLSID_THUMBNAIL_PROVIDER);
    let pk = clsid_key(CLSID_PREVIEW_HANDLER);
    assert_eq!(reg.get_u32(&tk, "DisableProcessIsolation"), Some(0));
    assert_eq!(reg.get_string(&format!(r"{tk}\InprocServer32"), "").unwrap().as_deref(), Some(cfg_v1.dll_path));
    assert_eq!(reg.get_string(&format!(r"{tk}\InprocServer32"), "ThreadingModel").unwrap().as_deref(), Some("Both"));
    assert_eq!(reg.get_u32(&pk, "DisableProcessIsolation"), Some(0));
    assert_eq!(reg.get_u32(&pk, "DisableLowILProcessIsolation"), Some(0));
    assert_eq!(reg.get_string(&pk, "AppID").unwrap().as_deref(), Some(APPID_PREVHOST_64));
    assert_eq!(reg.get_string(&format!(r"{pk}\InprocServer32"), "ThreadingModel").unwrap().as_deref(), Some("Apartment"));
    assert_eq!(reg.get_string(PREVIEW_HANDLERS_KEY, CLSID_PREVIEW_HANDLER).unwrap().as_deref(), Some("Reader PDF Preview Handler"));
    assert_eq!(reg.get_string(&pdf_shellex_key(IID_THUMBNAIL_PROVIDER), "").unwrap().as_deref(), Some(CLSID_THUMBNAIL_PROVIDER));
    assert_eq!(reg.get_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "").unwrap().as_deref(), Some(CLSID_PREVIEW_HANDLER));
    assert_eq!(reg.get_string(&progid_shellex_key(cfg_v1.progid, IID_THUMBNAIL_PROVIDER), "").unwrap().as_deref(), Some(CLSID_THUMBNAIL_PROVIDER));
    assert_eq!(reg.get_string(&progid_shellex_key(cfg_v1.progid, IID_PREVIEW_HANDLER), "").unwrap().as_deref(), Some(CLSID_PREVIEW_HANDLER));

    // Upgrade to v2 preserves backup of foreign_a and updates InprocServer32.
    register_shell_handlers(&mut reg, &cfg_v2).unwrap();
    assert_eq!(reg.get_string(&format!(r"{pk}\InprocServer32"), "").unwrap().as_deref(), Some(cfg_v2.dll_path));
    assert_eq!(reg.get_string(&cfg_v2.backup_key(), IID_PREVIEW_HANDLER).unwrap().as_deref(), Some(foreign_a));

    // Uninstall restores foreign_a for preview, removes our thumbnail default value while keeping
    // "KeepMe", removes our CLSIDs and PreviewHandlers entry, and preserves foreign_a's allowlist.
    assert!(unregister_shell_handlers(&mut reg, &cfg_v2).is_empty());
    assert!(!reg.has_key(&tk));
    assert!(!reg.has_key(&pk));
    assert!(!reg.has_key(&cfg_v2.backup_key()));
    assert_eq!(reg.get_string(PREVIEW_HANDLERS_KEY, CLSID_PREVIEW_HANDLER).unwrap(), None);
    assert_eq!(reg.get_string(PREVIEW_HANDLERS_KEY, foreign_a).unwrap().as_deref(), Some("Other Preview"));
    assert_eq!(reg.get_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "").unwrap().as_deref(), Some(foreign_a));
    assert_eq!(reg.get_string(&pdf_shellex_key(IID_THUMBNAIL_PROVIDER), "").unwrap(), None);
    assert_eq!(reg.get_string(&pdf_shellex_key(IID_THUMBNAIL_PROVIDER), "KeepMe").unwrap().as_deref(), Some("yes"));

    // Reinstall, then user switches preview handler to foreign_b: an upgrade MUST NOT steal it
    // back from foreign_b, and uninstall must keep foreign_b (not revert to foreign_a!).
    register_shell_handlers(&mut reg, &cfg_v1).unwrap();
    reg.set_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "", foreign_b).unwrap();
    register_shell_handlers(&mut reg, &cfg_v2).unwrap();
    assert_eq!(reg.get_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "").unwrap().as_deref(), Some(foreign_b));
    assert_eq!(reg.get_string(&cfg_v2.backup_key(), IID_PREVIEW_HANDLER).unwrap(), None);
    reg.remove_value(&pdf_shellex_key(IID_THUMBNAIL_PROVIDER), "KeepMe").unwrap();
    assert!(unregister_shell_handlers(&mut reg, &cfg_v2).is_empty());
    assert_eq!(reg.get_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "").unwrap().as_deref(), Some(foreign_b));
    assert!(!reg.has_key(&pdf_shellex_key(IID_THUMBNAIL_PROVIDER)));

    // Install over foreign_b, clear the value externally, upgrade, then uninstall: stale backup
    // of foreign_b must NOT be resurrected.
    register_shell_handlers(&mut reg, &cfg_v1).unwrap();
    reg.set_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "", "").unwrap();
    register_shell_handlers(&mut reg, &cfg_v2).unwrap();
    assert_eq!(reg.get_string(&cfg_v2.backup_key(), IID_PREVIEW_HANDLER).unwrap(), None);
    assert!(unregister_shell_handlers(&mut reg, &cfg_v2).is_empty());
    assert!(!reg.has_key(&pdf_shellex_key(IID_PREVIEW_HANDLER)));
    // Restore foreign_b to check idempotent second uninstall below.
    reg.set_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "", foreign_b).unwrap();

    // Idempotent second uninstall.
    assert!(unregister_shell_handlers(&mut reg, &cfg_v2).is_empty());
    assert_eq!(reg.get_string(&pdf_shellex_key(IID_PREVIEW_HANDLER), "").unwrap().as_deref(), Some(foreign_b));

    // Fresh uninstall on an empty registry creates no keys.
    let mut empty = MemoryRegistry::new();
    assert!(unregister_shell_handlers(&mut empty, &cfg_v1).is_empty());
    assert_eq!(empty.keys().count(), 0);
}

#[cfg(windows)]
#[test]
fn com_dll_exports_reject_null_and_unknown_clsid() {
    use std::ffi::c_void;
    use reader_win_shell::{DllCanUnloadNow, DllGetClassObject};
    use windows::Win32::Foundation::{CLASS_E_CLASSNOTAVAILABLE, E_INVALIDARG, E_POINTER, S_OK};
    use windows::core::GUID;

    let unknown = GUID::from_u128(0x00000000_0000_0000_0000_000000000001);
    let mut out: *mut c_void = std::ptr::dangling_mut();
    unsafe {
        assert_eq!(DllGetClassObject(&unknown, &unknown, std::ptr::null_mut()), E_POINTER);
        assert_eq!(DllGetClassObject(std::ptr::null(), &unknown, &mut out), E_INVALIDARG);
        assert!(out.is_null());
        out = std::ptr::dangling_mut();
        assert_eq!(DllGetClassObject(&unknown, &unknown, &mut out), CLASS_E_CLASSNOTAVAILABLE);
        assert!(out.is_null());
    }
    assert_eq!(DllCanUnloadNow(), S_OK);
}
