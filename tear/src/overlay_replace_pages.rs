//! Comparing revised pages over old ones: a blended overlay keeps shared ink neutral, marks
//! old-only ink red and new-only ink blue on light and dark paper, paper stays paper, modes show
//! only their side, and an alignment offset brings a shifted feature back onto itself. Exported
//! overlay PDFs reopen and render every page of the longer document. Replacing pages is driven
//! as a randomized stateful model: revised pages match a labeled base by label or index, carry
//! annotations (length, perimeter, area, count, notes, highlights), links and page scales across
//! revised page sizes, rotations and crop boxes, survive a save and reload, and undo and redo
//! restore exact document facts.
//!
//! --plant-bug makes replacing pages drop the preserved annotations. By --bug-name,
//! `overlay-shared-ink-tinted`: shared ink in the overlay drifts toward a hue;
//! `replace-pages-undo-broken`: undo leaves the revised pages in place.

use crate::common;
use reader_core::compare::overlay::{OverlayMode, OverlayOptions, align_offset_from_points, composite_overlay};
use reader_core::measure::{MeasureData, MeasureKind, Scale};
use reader_core::{Bitmap, CancelToken, Document, RenderRequest, Transform};
use reader_ops::Bytes;
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::links::{self, DestFit, LinkSpec, LinkTarget};
use reader_ops::edit::measure;
use reader_ops::edit::overlay::export_overlay_pdf;
use reader_ops::edit::replace_pages::{self, MatchMode, plan_replace_pages};
use reader_ops::edit::{self, EditDoc, Op, PageGeom, SaveMode, SaveOptions};
use serde::{Deserialize, Serialize};
use std::sync::Arc;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Test, TestInfo, World, expect_eq};

/// Planted in this host: replacing pages copies the revised pages without their annotations.
const BUG: &str = "replace-pages-drops-annotations";
/// Planted in this host: shared ink in the overlay is tinted instead of staying neutral.
const BUG_OVERLAY: &str = "overlay-shared-ink-tinted";
/// Planted in this host: undo does not take the page replacement back.
const BUG_UNDO: &str = "replace-pages-undo-broken";
const HOST: &str = "overlay-replace-pages";
const DATE: &str = "D:20261224000000Z";
/// The light palette's shared ink is charcoal (27, 29, 32): its widest channel gap is 5. A tinted
/// bug moves it by tens.
const NEUTRAL_SPREAD: i32 = 5;

const OPACITIES: [f32; 5] = [1.0, 1.0, 0.55, 0.25, 0.0];
const SCALES: [f32; 3] = [1.0, 2.0, 0.5];
const SHIFTS: [i32; 6] = [-6, -4, -2, 2, 4, 6];
const DPIS: [f32; 3] = [36.0, 54.0, 72.0];
const MASKS: [u8; 5] = [0b0001, 0b0011, 0b0101, 0b1001, 0b1111];
const ADD_RECTS: [[i64; 4]; 3] = [[20, 20, 80, 36], [100, 60, 160, 76], [220, 30, 280, 46]];

fn ensure(name: &str, ok: bool, message: impl Into<String>) -> Result<(), Failure> {
    if ok {
        Ok(())
    } else {
        Err(Failure::assert(name, message))
    }
}

fn mix(mut z: u64) -> u64 {
    z = z.wrapping_add(0x9E37_79B9_7F4A_7C15);
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}

// ---- Overlay -----------------------------------------------------------------------------------

fn ink_canvas(w: u32, h: u32, rects: &[(u32, u32, u32, u32)]) -> Bitmap {
    let mut data = vec![255u8; (w as usize) * (h as usize) * 4];
    for &(x0, y0, x1, y1) in rects {
        for y in y0..y1 {
            for x in x0..x1 {
                let i = ((y * w + x) * 4) as usize;
                data[i] = 0;
                data[i + 1] = 0;
                data[i + 2] = 0;
                data[i + 3] = 255;
            }
        }
    }
    Bitmap { width: w, height: h, data, page_to_pixel: Transform::IDENTITY, truncated: false, provisional: false }
}

fn pixel(b: &Bitmap, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * b.width + x) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

fn spread(px: [u8; 3]) -> i32 {
    let lo = px.iter().copied().min().unwrap_or(0);
    let hi = px.iter().copied().max().unwrap_or(0);
    i32::from(hi) - i32::from(lo)
}

fn tint_shared_ink(out: &mut Bitmap, dark: bool) {
    for px in out.data.as_chunks_mut::<4>().0 {
        let (r, g, b) = (i32::from(px[0]), i32::from(px[1]), i32::from(px[2]));
        let gap = spread([px[0], px[1], px[2]]);
        let sum = r + g + b;
        let shared = gap <= NEUTRAL_SPREAD && if dark { sum > 600 } else { sum < 200 };
        if shared {
            px[0] = (r + 30).clamp(0, 255) as u8;
            px[1] = g.clamp(0, 255) as u8;
            px[2] = (b - 30).clamp(0, 255) as u8;
        }
    }
}

fn composite_for_test(a: Option<&Bitmap>, b: Option<&Bitmap>, scale: f32, opts: &OverlayOptions, bug_overlay: bool) -> Bitmap {
    let mut out = composite_overlay(a, b, scale, opts);
    if bug_overlay {
        tint_shared_ink(&mut out, opts.dark);
    }
    out
}

fn palette(dark: bool) -> ([f32; 3], [f32; 3], [f32; 3], [f32; 3]) {
    if dark {
        ([24.0, 24.0, 26.0], [228.0, 228.0, 231.0], [229.0, 72.0, 77.0], [59.0, 158.0, 255.0])
    } else {
        ([255.0, 255.0, 255.0], [27.0, 29.0, 32.0], [217.0, 56.0, 58.0], [29.0, 111.0, 214.0])
    }
}

fn blend(paper: [f32; 3], ink: [f32; 3], opacity: f32) -> [f32; 3] {
    let o = opacity.clamp(0.0, 1.0);
    [
        (paper[0] * (1.0 - o) + ink[0] * o).round(),
        (paper[1] * (1.0 - o) + ink[1] * o).round(),
        (paper[2] * (1.0 - o) + ink[2] * o).round(),
    ]
}

fn close_color(got: [u8; 3], want: [f32; 3], tol: i32) -> bool {
    got.iter()
        .zip(want.iter())
        .all(|(&g, &w)| (i32::from(g) - w.round() as i32).abs() <= tol)
}

fn mode_of(idx: u8) -> OverlayMode {
    match idx % 3 {
        0 => OverlayMode::Both,
        1 => OverlayMode::Old,
        _ => OverlayMode::New,
    }
}

fn check_overlay(bug_overlay: bool) -> Result<(), Failure> {
    for dark in [false, true] {
        // Shared ink in the top-left, old-only ink below it, new-only ink to the right, bare paper
        // in the bottom-right.
        let a = ink_canvas(40, 40, &[(4, 4, 16, 16), (4, 24, 16, 36)]);
        let b = ink_canvas(40, 40, &[(4, 4, 16, 16), (24, 4, 36, 16)]);
        let opts = OverlayOptions { dark, ..Default::default() };
        let out = composite_for_test(Some(&a), Some(&b), 1.0, &opts, bug_overlay);
        let shared = pixel(&out, 10, 10);
        ensure(
            "overlay-shared-ink-neutral",
            spread(shared) <= NEUTRAL_SPREAD,
            format!("dark={dark}: shared ink {shared:?} spread {}", spread(shared)),
        )?;
        let sum = i32::from(shared[0]) + i32::from(shared[1]) + i32::from(shared[2]);
        ensure(
            "overlay-shared-ink-charcoal",
            if dark { sum > 600 } else { sum < 300 },
            format!("dark={dark}: shared ink {shared:?} lum {sum}"),
        )?;
        let old_only = pixel(&out, 10, 30);
        ensure(
            "overlay-old-ink-red",
            i32::from(old_only[0]) > i32::from(old_only[2]) + 20,
            format!("dark={dark}: old-only ink {old_only:?}"),
        )?;
        let new_only = pixel(&out, 30, 10);
        ensure(
            "overlay-new-ink-blue",
            i32::from(new_only[2]) > i32::from(new_only[0]) + 20,
            format!("dark={dark}: new-only ink {new_only:?}"),
        )?;
        let paper = pixel(&out, 30, 30);
        let want = if dark { [24u8, 24, 26] } else { [255u8, 255, 255] };
        ensure("overlay-paper", paper == want, format!("dark={dark}: paper {paper:?} != {want:?}"))?;

        let old = composite_for_test(Some(&a), Some(&b), 1.0, &OverlayOptions { mode: OverlayMode::Old, dark, ..Default::default() }, bug_overlay);
        let old_shared = pixel(&old, 10, 10);
        ensure(
            "overlay-old-mode-shared",
            i32::from(old_shared[0]) > i32::from(old_shared[2]) + 20,
            format!("dark={dark}: old mode shared {old_shared:?}"),
        )?;
        let hidden_new = pixel(&old, 30, 10);
        let paper_want = if dark { [24u8, 24, 26] } else { [255u8, 255, 255] };
        ensure(
            "overlay-old-mode-hides-new",
            hidden_new == paper_want,
            format!("dark={dark}: old mode new-only {hidden_new:?} != {paper_want:?}"),
        )?;
        let new = composite_for_test(Some(&a), Some(&b), 1.0, &OverlayOptions { mode: OverlayMode::New, dark, ..Default::default() }, bug_overlay);
        let new_shared = pixel(&new, 10, 10);
        ensure(
            "overlay-new-mode-shared",
            i32::from(new_shared[2]) > i32::from(new_shared[0]) + 20,
            format!("dark={dark}: new mode shared {new_shared:?}"),
        )?;
        let hidden_old = pixel(&new, 10, 30);
        ensure(
            "overlay-new-mode-hides-old",
            hidden_old == paper_want,
            format!("dark={dark}: new mode old-only {hidden_old:?} != {paper_want:?}"),
        )?;
    }

    // The new page's feature sits 3 points right and 2 points up of the old one. At scale 2 that
    // is +6 and -4 pixels: the offset from the two matching points brings them back together.
    let a = ink_canvas(40, 40, &[(6, 6, 14, 14)]);
    let b = ink_canvas(40, 40, &[(12, 2, 20, 10)]);
    let offset = align_offset_from_points([10.0, 10.0], [13.0, 8.0]);
    ensure(
        "overlay-align-offset",
        (offset.0 + 3.0).abs() < 1e-5 && (offset.1 - 2.0).abs() < 1e-5,
        format!("offset {offset:?}"),
    )?;
    for dark in [false, true] {
        let opts = OverlayOptions { dark, offset_x_pt: offset.0, offset_y_pt: offset.1, ..Default::default() };
        let out = composite_for_test(Some(&a), Some(&b), 2.0, &opts, bug_overlay);
        let aligned = pixel(&out, 10, 10);
        ensure(
            "overlay-aligned-neutral",
            spread(aligned) <= NEUTRAL_SPREAD,
            format!("dark={dark}: aligned point {aligned:?} spread {}", spread(aligned)),
        )?;
        let raw = composite_for_test(Some(&a), Some(&b), 2.0, &OverlayOptions { dark, ..Default::default() }, bug_overlay);
        let shifted = pixel(&raw, 10, 10);
        ensure(
            "overlay-before-align-red",
            i32::from(shifted[0]) > i32::from(shifted[2]) + 20,
            format!("dark={dark}: unaligned point {shifted:?}"),
        )?;
    }
    Ok(())
}

fn check_overlay_case(
    bug_overlay: bool,
    mode_idx: u8,
    opacity_a_idx: u8,
    opacity_b_idx: u8,
    dark: bool,
    scale_idx: u8,
    shift_x_idx: u8,
    shift_y_idx: u8,
) -> Result<(), Failure> {
    let mode = mode_of(mode_idx);
    let oa = OPACITIES[opacity_a_idx as usize % OPACITIES.len()];
    let ob = OPACITIES[opacity_b_idx as usize % OPACITIES.len()];
    let scale = SCALES[scale_idx as usize % SCALES.len()];
    let sx = SHIFTS[shift_x_idx as usize % SHIFTS.len()];
    let sy = SHIFTS[shift_y_idx as usize % SHIFTS.len()];
    let (paper, ink, red, blue) = palette(dark);

    const W: u32 = 48;
    let a = ink_canvas(W, W, &[(10, 10, 18, 18), (10, 30, 18, 38)]);
    let b0 = ink_canvas(W, W, &[(10, 10, 18, 18), (30, 30, 38, 38)]);
    let (u, v) = (sx as i32, sy as i32);
    let b1 = ink_canvas(
        W,
        W,
        &[
            ((10 + u) as u32, (10 + v) as u32, (18 + u) as u32, (18 + v) as u32),
            ((30 + u) as u32, (30 + v) as u32, (38 + u) as u32, (38 + v) as u32),
        ],
    );

    let old_pt = [14.0, 14.0];
    let new_pt = [14.0 + f64::from(sx) / f64::from(scale), 14.0 + f64::from(sy) / f64::from(scale)];
    let offset = align_offset_from_points(old_pt, new_pt);
    let want_off = (-f32::from(sx as i16) / scale, -f32::from(sy as i16) / scale);
    ensure(
        "overlay-case-align-offset",
        (offset.0 - want_off.0).abs() < 1e-4 && (offset.1 - want_off.1).abs() < 1e-4,
        format!("shift ({sx},{sy}) scale {scale}: offset {offset:?} != {want_off:?}"),
    )?;

    let opts = OverlayOptions {
        mode,
        opacity_a: oa,
        opacity_b: ob,
        offset_x_pt: 0.0,
        offset_y_pt: 0.0,
        dark,
    };
    let reference = composite_for_test(Some(&a), Some(&b0), scale, &opts, bug_overlay);
    let aligned_opts = OverlayOptions { offset_x_pt: offset.0, offset_y_pt: offset.1, ..opts };
    let aligned = composite_for_test(Some(&a), Some(&b1), scale, &aligned_opts, bug_overlay);

    ensure(
        "overlay-case-size",
        reference.width == W && reference.height == W && aligned.width == W && aligned.height == W,
        format!("size {}x{} aligned {}x{}", reference.width, reference.height, aligned.width, aligned.height),
    )?;
    ensure(
        "overlay-case-opaque",
        reference.data.len() == (W * W * 4) as usize
            && reference.data.as_chunks::<4>().0.iter().all(|px| px[3] == 255)
            && aligned.data.as_chunks::<4>().0.iter().all(|px| px[3] == 255),
        "overlay output is not opaque RGBA",
    )?;
    ensure(
        "overlay-case-alignment-matches",
        aligned.data == reference.data,
        format!("shift ({sx},{sy}) scale {scale} mode {mode:?}: aligned overlay differs from unshifted reference"),
    )?;

    let paper_px = pixel(&reference, 44, 2);
    ensure(
        "overlay-case-paper",
        close_color(paper_px, paper, 0),
        format!("mode {mode:?} dark {dark}: paper {paper_px:?} != {paper:?}"),
    )?;

    let shared = pixel(&reference, 14, 14);
    let old_only = pixel(&reference, 14, 34);
    let new_only = pixel(&reference, 34, 34);
    match mode {
        OverlayMode::Both => {
            if oa == 0.0 && ob == 0.0 {
                ensure("overlay-case-shared-zero", close_color(shared, paper, 0), format!("both zero: {shared:?} != {paper:?}"))?;
            } else if oa == 0.0 {
                ensure("overlay-case-shared-new", close_color(shared, blend(paper, blue, ob), 2), format!("old zero: {shared:?}"))?;
            } else if ob == 0.0 {
                ensure("overlay-case-shared-old", close_color(shared, blend(paper, red, oa), 2), format!("new zero: {shared:?}"))?;
            } else if oa == ob {
                // With the same opacity on both sides there is no excess on either side: shared
                // ink blends from paper straight to neutral ink, never drifting toward red or
                // blue.
                let want = blend(paper, ink, oa);
                ensure(
                    "overlay-case-shared-neutral",
                    spread(shared) <= NEUTRAL_SPREAD,
                    format!("dark {dark} opacity {oa}: shared ink {shared:?} spread {}", spread(shared)),
                )?;
                ensure(
                    "overlay-case-shared-ink",
                    close_color(shared, want, 2),
                    format!("dark {dark} opacity {oa}: shared ink {shared:?} != {want:?}"),
                )?;
            }
            let old_want = blend(paper, red, oa);
            ensure(
                "overlay-case-old-only",
                close_color(old_only, old_want, 2),
                format!("mode {mode:?} oa {oa}: old-only {old_only:?} != {old_want:?}"),
            )?;
            let new_want = blend(paper, blue, ob);
            ensure(
                "overlay-case-new-only",
                close_color(new_only, new_want, 2),
                format!("mode {mode:?} ob {ob}: new-only {new_only:?} != {new_want:?}"),
            )?;
        }
        OverlayMode::Old => {
            let red_want = blend(paper, red, oa);
            ensure(
                "overlay-case-old-mode-shared",
                close_color(shared, red_want, 2),
                format!("old mode shared {shared:?} != {red_want:?}"),
            )?;
            ensure(
                "overlay-case-old-mode-old-only",
                close_color(old_only, red_want, 2),
                format!("old mode old-only {old_only:?} != {red_want:?}"),
            )?;
            ensure(
                "overlay-case-old-mode-new-only",
                close_color(new_only, paper, 0),
                format!("old mode new-only {new_only:?} != {paper:?}"),
            )?;
        }
        OverlayMode::New => {
            let blue_want = blend(paper, blue, ob);
            ensure(
                "overlay-case-new-mode-shared",
                close_color(shared, blue_want, 2),
                format!("new mode shared {shared:?} != {blue_want:?}"),
            )?;
            ensure(
                "overlay-case-new-mode-new-only",
                close_color(new_only, blue_want, 2),
                format!("new mode new-only {new_only:?} != {blue_want:?}"),
            )?;
            ensure(
                "overlay-case-new-mode-old-only",
                close_color(old_only, paper, 0),
                format!("new mode old-only {old_only:?} != {paper:?}"),
            )?;
        }
    }
    Ok(())
}

// ---- Exported overlay PDF ----------------------------------------------------------------------

fn drawing_pdf(pages: &[(f64, f64, &str)]) -> Vec<u8> {
    let n = pages.len();
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", i + 3)).collect();
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")),
    ];
    for (i, (w, h, _)) in pages.iter().enumerate() {
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Resources << >> /Contents {} 0 R >>",
            3 + n + i
        ));
    }
    for (_, _, content) in pages {
        objs.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
    }
    common::pdf(&objs)
}

fn overlay_pair(variant: u8) -> (Vec<u8>, Vec<u8>) {
    let old_p0 = (120.0, 90.0, "0 g 15 25 30 30 re f");
    let new_p0 = (120.0, 90.0, "0 g 65 25 30 30 re f");
    let p1 = (100.0, 80.0, "0 g 10 10 25 25 re f");
    let extra = (110.0, 70.0, "0 g 20 20 30 20 re f");
    let two = drawing_pdf(&[old_p0, p1]);
    let three = drawing_pdf(&[new_p0, p1, extra]);
    if variant % 2 == 0 {
        (two, three)
    } else {
        (three, two)
    }
}

fn check_export_overlay(
    variant: u8,
    dpi_idx: u8,
    mode_idx: u8,
    opacity_a_idx: u8,
    opacity_b_idx: u8,
    dark: bool,
) -> Result<(), Failure> {
    let (a_bytes, b_bytes) = overlay_pair(variant);
    let a = Document::from_bytes(a_bytes, None).map_err(|e| Failure::assert("overlay-open-a", e.to_string()))?;
    let b = Document::from_bytes(b_bytes, None).map_err(|e| Failure::assert("overlay-open-b", e.to_string()))?;
    let opts = OverlayOptions {
        mode: mode_of(mode_idx),
        opacity_a: OPACITIES[opacity_a_idx as usize % OPACITIES.len()],
        opacity_b: OPACITIES[opacity_b_idx as usize % OPACITIES.len()],
        offset_x_pt: 0.0,
        offset_y_pt: 0.0,
        dark,
    };
    let dpi = DPIS[dpi_idx as usize % DPIS.len()];
    let bytes = export_overlay_pdf(&a, &b, dpi, &opts, "old.pdf", "new.pdf")
        .map_err(|e| Failure::assert("overlay-export", e.to_string()))?;
    ensure(
        "overlay-export-pdf-header",
        bytes.starts_with(b"%PDF-"),
        "the exported overlay does not start with a PDF header",
    )?;
    let reopened = Document::from_bytes(bytes, None).map_err(|e| Failure::assert("overlay-reopen", e.to_string()))?;
    let expected = a.page_count().max(b.page_count());
    ensure(
        "overlay-export-page-count",
        reopened.page_count() == expected && expected >= 2,
        format!("exported pages {} != expected {expected}", reopened.page_count()),
    )?;
    let cancel = CancelToken::new();
    for p in 0..reopened.page_count() {
        let bmp = reopened
            .render(&RenderRequest::page(p, 1.0), &cancel)
            .map_err(|e| Failure::assert("overlay-render", format!("page {p}: {e}")))?;
        ensure(
            "overlay-export-bitmap-size",
            bmp.width > 0 && bmp.height > 0 && bmp.data.len() == (bmp.width as usize) * (bmp.height as usize) * 4,
            format!("page {p}: bitmap {}x{} has {} bytes", bmp.width, bmp.height, bmp.data.len()),
        )?;
        let mut first: Option<[u8; 3]> = None;
        let mut varied = false;
        let mut non_empty = false;
        for px in bmp.data.as_chunks::<4>().0 {
            let rgb = [px[0], px[1], px[2]];
            if first.is_none() {
                first = Some(rgb);
            } else if first != Some(rgb) {
                varied = true;
            }
            if px[3] > 0 && rgb != [0, 0, 0] {
                non_empty = true;
            }
        }
        ensure("overlay-export-rendered-content", varied && non_empty, format!("page {p}: rendered pixels are empty or uniform"))?;
    }
    Ok(())
}

// ---- Fixture PDFs and model facts --------------------------------------------------------------

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum RevKind {
    Label,
    Index,
}

#[derive(Clone, Copy, Debug)]
struct RevPageMeta {
    label: &'static str,
    media: [f64; 4],
    crop: [f64; 4],
    rotate: i32,
}

const REV_LABEL: [RevPageMeta; 4] = [
    RevPageMeta { label: "a-102", media: [0.0, 0.0, 420.0, 360.0], crop: [0.0, 0.0, 420.0, 360.0], rotate: 90 },
    RevPageMeta { label: "a-101", media: [0.0, 0.0, 612.0, 792.0], crop: [36.0, 24.0, 576.0, 768.0], rotate: 180 },
    RevPageMeta { label: "a-103", media: [0.0, 0.0, 400.0, 300.0], crop: [0.0, 0.0, 400.0, 300.0], rotate: 0 },
    RevPageMeta { label: "a-104", media: [0.0, 0.0, 500.0, 400.0], crop: [0.0, 0.0, 500.0, 400.0], rotate: 270 },
];

const REV_INDEX: [RevPageMeta; 3] = [
    RevPageMeta { label: "X-201", media: [0.0, 0.0, 400.0, 300.0], crop: [0.0, 0.0, 400.0, 300.0], rotate: 0 },
    RevPageMeta { label: "X-202", media: [0.0, 0.0, 500.0, 400.0], crop: [20.0, 10.0, 480.0, 390.0], rotate: 180 },
    RevPageMeta { label: "X-203", media: [0.0, 0.0, 612.0, 792.0], crop: [36.0, 24.0, 576.0, 768.0], rotate: 270 },
];

fn rev_meta(kind: RevKind) -> &'static [RevPageMeta] {
    match kind {
        RevKind::Label => &REV_LABEL,
        RevKind::Index => &REV_INDEX,
    }
}

fn pages_pdf(sizes: &[(f64, f64)], rotations: &[i32], labels: Option<&str>) -> Vec<u8> {
    let label_obj = if labels.is_some() { Some(sizes.len() + 3) } else { None };
    let catalog = match label_obj {
        Some(r) => format!("<< /Type /Catalog /Pages 2 0 R /PageLabels {r} 0 R >>"),
        None => "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
    };
    let kids: Vec<String> = (0..sizes.len()).map(|i| format!("{} 0 R", i + 3)).collect();
    let mut objs = vec![catalog, format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), sizes.len())];
    for (i, &(w, h)) in sizes.iter().enumerate() {
        let rot = rotations.get(i).copied().unwrap_or(0);
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} {h}] /Rotate {rot} /Resources << >> >>"
        ));
    }
    if let Some(nums) = labels {
        objs.push(format!("<< /Nums [{nums}] >>"));
    }
    common::pdf(&objs)
}

fn revised_pdf(meta: &[RevPageMeta]) -> Vec<u8> {
    let n = meta.len();
    let label_obj = n + 3;
    let kids: Vec<String> = (0..n).map(|i| format!("{} 0 R", i + 3)).collect();
    let mut objs = vec![
        format!("<< /Type /Catalog /Pages 2 0 R /PageLabels {label_obj} 0 R >>"),
        format!("<< /Type /Pages /Kids [{}] /Count {n} >>", kids.join(" ")),
    ];
    for m in meta {
        let media = m.media;
        let crop = m.crop;
        let crop_key = if crop != media {
            format!(" /CropBox [{} {} {} {}]", crop[0], crop[1], crop[2], crop[3])
        } else {
            String::new()
        };
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [{} {} {} {}]{crop_key} /Rotate {} /Resources << >> >>",
            media[0], media[1], media[2], media[3], m.rotate
        ));
    }
    let nums: Vec<String> = meta.iter().enumerate().map(|(i, m)| format!("{i} << /P ({}) >>", m.label)).collect();
    objs.push(format!("<< /Nums [{}] >>", nums.join(" ")));
    common::pdf(&objs)
}

fn open_bytes(bytes: Vec<u8>) -> Result<EditDoc, Failure> {
    edit::open(Arc::new(Bytes::Owned(bytes)), None, None).map_err(|e| Failure::assert("open", e.to_string()))
}

fn save_bytes(doc: &EditDoc) -> Result<Vec<u8>, Failure> {
    doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, new_file: true, ..Default::default() })
        .map_err(|e| Failure::assert("save", e.to_string()))
}

fn add_markup(doc: &mut EditDoc, page: usize, markup: Markup, id: &str) -> Result<(), Failure> {
    doc.apply(Op::AddMarkup { page, markup, id: id.into(), date: DATE.into() })
        .map(|_| ())
        .map_err(|e| Failure::assert("base-markup", e.to_string()))
}

fn add_link(doc: &mut EditDoc, page: usize, rect: [f64; 4], target: LinkTarget) -> Result<(), Failure> {
    doc.apply(Op::AddLink { page, spec: LinkSpec::new(rect, target) })
        .map(|_| ())
        .map_err(|e| Failure::assert("base-link", e.to_string()))
}

/// The base: three pages labeled A-101 to A-103 with different page scales, each carrying
/// highlight, note, measurement (length, perimeter, area and count across the pages) and link
/// annotations.
fn base_pdf() -> Result<Vec<u8>, Failure> {
    let raw = pages_pdf(&[(400.0, 300.0); 3], &[0, 0, 0], Some("0 << /S /D /P (A-) /St 101 >>"));
    let mut doc = open_bytes(raw)?;
    let ratio_labels = ["1:50", "1:100", "1:200"];
    let mut scales = Vec::new();
    for (page, ratio) in ratio_labels.iter().enumerate() {
        let scale = Scale::parse_ratio(ratio).ok_or_else(|| Failure::assert("scale", format!("{ratio} should parse")))?;
        doc.apply(Op::SetPageScale { pages: vec![page], scale: Some(scale.clone()), date: DATE.into() })
            .map_err(|e| Failure::assert("base-scale", e.to_string()))?;
        scales.push(scale);
    }

    let length_md = |scale: &Scale, label: &str| MeasureData {
        kind: MeasureKind::Length,
        scale: Some(scale.clone()),
        unit: scale.unit,
        depth: None,
        label: Some(label.into()),
        count_index: None,
    };
    let perimeter_md = |scale: &Scale, label: &str| MeasureData {
        kind: MeasureKind::Perimeter,
        scale: Some(scale.clone()),
        unit: scale.unit,
        depth: None,
        label: Some(label.into()),
        count_index: None,
    };
    let area_md = |scale: &Scale, label: &str| MeasureData {
        kind: MeasureKind::Area,
        scale: Some(scale.clone()),
        unit: scale.unit,
        depth: Some(8.0),
        label: Some(label.into()),
        count_index: None,
    };
    let count_md = |scale: &Scale, label: &str, index: u32| MeasureData {
        kind: MeasureKind::Count,
        scale: Some(scale.clone()),
        unit: scale.unit,
        depth: None,
        label: Some(label.into()),
        count_index: Some(index),
    };

    add_markup(
        &mut doc,
        0,
        Markup {
            shape: Shape::Highlight(vec![[20.0, 20.0, 140.0, 40.0]]),
            color: [1.0, 0.9, 0.2],
            opacity: 0.4,
            width: 1.0,
            contents: Some("Base highlight one".into()),
            ..Markup::default()
        },
        "base-h1",
    )?;
    add_markup(
        &mut doc,
        0,
        Markup {
            shape: Shape::Note([250.0, 20.0]),
            color: [1.0, 0.8, 0.1],
            opacity: 1.0,
            width: 1.0,
            contents: Some("Base note one".into()),
            author: Some("tester".into()),
            ..Markup::default()
        },
        "base-n1",
    )?;
    add_markup(
        &mut doc,
        0,
        Markup {
            shape: Shape::Line {
                from: [40.0, 90.0],
                to: [160.0, 90.0],
                start_end: LineEnding::None,
                end_end: LineEnding::None,
            },
            color: [0.1, 0.2, 0.6],
            opacity: 1.0,
            width: 1.5,
            contents: Some("Wall".into()),
            subject: Some("Wall".into()),
            measure: Some(length_md(&scales[0], "Wall")),
            ..Markup::default()
        },
        "base-m1",
    )?;
    add_markup(
        &mut doc,
        0,
        Markup {
            shape: Shape::PolyLine(vec![[40.0, 130.0], [140.0, 130.0], [140.0, 180.0]]),
            color: [0.2, 0.5, 0.4],
            opacity: 1.0,
            width: 1.5,
            contents: Some("Path".into()),
            subject: Some("Path".into()),
            measure: Some(perimeter_md(&scales[0], "Path")),
            ..Markup::default()
        },
        "base-p1",
    )?;
    add_link(&mut doc, 0, [180.0, 220.0, 260.0, 240.0], LinkTarget::GoTo { page: 1, fit: DestFit::Fit })?;

    add_markup(
        &mut doc,
        1,
        Markup {
            shape: Shape::Highlight(vec![[30.0, 30.0, 130.0, 50.0]]),
            color: [1.0, 0.9, 0.2],
            opacity: 0.4,
            width: 1.0,
            contents: Some("Base highlight two".into()),
            ..Markup::default()
        },
        "base-h2",
    )?;
    add_markup(
        &mut doc,
        1,
        Markup {
            shape: Shape::Note([260.0, 30.0]),
            color: [1.0, 0.8, 0.1],
            opacity: 1.0,
            width: 1.0,
            contents: Some("Base note two".into()),
            author: Some("tester".into()),
            ..Markup::default()
        },
        "base-n2",
    )?;
    add_markup(
        &mut doc,
        1,
        Markup {
            shape: Shape::Polygon(vec![[40.0, 80.0], [160.0, 80.0], [160.0, 160.0], [40.0, 160.0]]),
            color: [0.3, 0.2, 0.7],
            opacity: 1.0,
            width: 1.0,
            contents: Some("Room".into()),
            subject: Some("Room".into()),
            measure: Some(area_md(&scales[1], "Room")),
            ..Markup::default()
        },
        "base-a2",
    )?;
    add_markup(
        &mut doc,
        1,
        Markup {
            shape: Shape::Circle([50.0, 200.0, 70.0, 220.0]),
            color: [0.1, 0.5, 0.3],
            opacity: 1.0,
            width: 1.5,
            contents: Some("Door 1".into()),
            subject: Some("Door".into()),
            measure: Some(count_md(&scales[1], "Door", 1)),
            ..Markup::default()
        },
        "base-c2",
    )?;
    add_link(&mut doc, 1, [180.0, 220.0, 260.0, 240.0], LinkTarget::Uri("https://example.invalid/base".into()))?;

    add_markup(
        &mut doc,
        2,
        Markup {
            shape: Shape::Note([250.0, 40.0]),
            color: [1.0, 0.8, 0.1],
            opacity: 1.0,
            width: 1.0,
            contents: Some("Base note three".into()),
            author: Some("tester".into()),
            ..Markup::default()
        },
        "base-n3",
    )?;
    add_markup(
        &mut doc,
        2,
        Markup {
            shape: Shape::Highlight(vec![[30.0, 30.0, 130.0, 50.0]]),
            color: [1.0, 0.7, 0.2],
            opacity: 0.4,
            width: 1.0,
            contents: Some("Base highlight three".into()),
            ..Markup::default()
        },
        "base-h3",
    )?;
    add_markup(
        &mut doc,
        2,
        Markup {
            shape: Shape::Line {
                from: [60.0, 80.0],
                to: [200.0, 80.0],
                start_end: LineEnding::None,
                end_end: LineEnding::None,
            },
            color: [0.6, 0.2, 0.1],
            opacity: 1.0,
            width: 1.5,
            contents: Some("Beam".into()),
            subject: Some("Beam".into()),
            measure: Some(length_md(&scales[2], "Beam")),
            ..Markup::default()
        },
        "base-m3",
    )?;
    add_markup(
        &mut doc,
        2,
        Markup {
            shape: Shape::Circle([60.0, 190.0, 80.0, 210.0]),
            color: [0.1, 0.5, 0.3],
            opacity: 1.0,
            width: 1.5,
            contents: Some("Outlet 1".into()),
            subject: Some("Outlet".into()),
            measure: Some(count_md(&scales[2], "Outlet", 1)),
            ..Markup::default()
        },
        "base-c3",
    )?;
    add_link(&mut doc, 2, [180.0, 220.0, 260.0, 240.0], LinkTarget::GoTo { page: 0, fit: DestFit::Fit })?;

    save_bytes(&doc)
}

// ---- Document facts ---------------------------------------------------------------------------

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct ScaleFact {
    units: i64,
    unit: String,
    ratio: String,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct MeasureFact {
    kind: String,
    label: Option<String>,
    unit: String,
    scale: Option<ScaleFact>,
    value: Option<i64>,
    volume: Option<i64>,
    count: Option<u32>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct AnnotFact {
    subtype: String,
    rect: [i64; 4],
    contents: Option<String>,
    subject: Option<String>,
    measure: Option<MeasureFact>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct LinkFact {
    kind: String,
    page: Option<usize>,
    uri: Option<String>,
    dest: Option<String>,
    rect: [i64; 4],
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct PageFact {
    media: [i64; 4],
    crop: [i64; 4],
    size: [i64; 2],
    rot: i32,
    annots: Vec<AnnotFact>,
    links: Vec<LinkFact>,
    scale: Option<ScaleFact>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
struct Facts {
    pages: Vec<PageFact>,
    labels: Vec<String>,
}

fn hundredths(v: f64) -> i64 {
    (v * 100.0).round() as i64
}

fn scale_fact(s: &Scale) -> ScaleFact {
    ScaleFact {
        units: (s.units_per_pt * 10_000.0).round() as i64,
        unit: s.unit.as_str().to_string(),
        ratio: s.ratio_label.clone(),
    }
}

fn facts(doc: &EditDoc) -> Result<Facts, Failure> {
    let mut pages = Vec::with_capacity(doc.page_count());
    for page in 0..doc.page_count() {
        let pr = doc.page(page).map_err(|e| Failure::assert("page", e.to_string()))?;
        let geom = PageGeom::of(doc, pr);
        let (w, h) = geom.size();
        let page_scale = measure::page_scale(doc, page);
        let mut annots_out = Vec::new();
        for pa in annots::list(doc, page).map_err(|e| Failure::assert("annots", e.to_string()))? {
            let markup = pa.markup.as_ref();
            let contents = markup.and_then(|m| m.contents.clone());
            let subject = markup.and_then(|m| m.subject.clone());
            let measure_fact = match markup {
                Some(m) => m.measure.as_ref().map(|md| {
                    let computed = measure::compute(&m.shape, md, page_scale.as_ref());
                    MeasureFact {
                        kind: md.kind.as_str().to_string(),
                        label: md.label.clone(),
                        unit: computed.unit.as_str().to_string(),
                        scale: md.scale.as_ref().map(scale_fact),
                        value: computed.length.or(computed.area).map(|v| (v * 1000.0).round() as i64),
                        volume: computed.volume.map(|v| (v * 1000.0).round() as i64),
                        count: computed.count,
                    }
                }),
                None => None,
            };
            let rect = pa.rect.map(hundredths);
            annots_out.push(AnnotFact { subtype: pa.subtype, rect, contents, subject, measure: measure_fact });
        }
        let links_out: Vec<LinkFact> = links::list(doc, page)
            .map_err(|e| Failure::assert("links", e.to_string()))?
            .into_iter()
            .map(|l| LinkFact {
                kind: l.kind,
                page: l.page,
                uri: l.uri,
                dest: l.dest,
                rect: l.rect.map(hundredths),
            })
            .collect();
        pages.push(PageFact {
            media: geom.media.map(hundredths),
            crop: geom.crop.map(hundredths),
            size: [hundredths(w), hundredths(h)],
            rot: geom.rotate,
            annots: annots_out,
            links: links_out,
            scale: page_scale.as_ref().map(scale_fact),
        });
    }
    Ok(Facts { pages, labels: replace_pages::page_labels_from_doc(doc) })
}

fn check_base(f: &Facts) -> Result<(), Failure> {
    ensure(
        "base-labels",
        f.labels == vec!["A-101".to_string(), "A-102".to_string(), "A-103".to_string()],
        format!("base labels {:?}", f.labels),
    )?;
    ensure("base-page-count", f.pages.len() == 3, format!("base pages {}", f.pages.len()))?;
    let mut kinds = std::collections::BTreeSet::new();
    let mut subtypes = std::collections::BTreeSet::new();
    for (i, page) in f.pages.iter().enumerate() {
        ensure(
            "base-geometry",
            page.size == [40_000, 30_000]
                && page.rot == 0
                && page.media == [0, 0, 40_000, 30_000]
                && page.crop == [0, 0, 40_000, 30_000],
            format!("base page {i}: geometry {page:?}"),
        )?;
        ensure(
            "base-annot-count",
            page.annots.len() == 5,
            format!("base page {i}: annotations {}", page.annots.len()),
        )?;
        ensure(
            "base-link-count",
            page.links.len() == 1 && page.links[0].rect.iter().all(|_| true),
            format!("base page {i}: links {:?}", page.links),
        )?;
        ensure("base-scale", page.scale.is_some(), format!("base page {i}: no page scale"))?;
        for a in &page.annots {
            subtypes.insert(a.subtype.clone());
            if let Some(m) = &a.measure {
                kinds.insert(m.kind.clone());
            }
            ensure(
                "base-annot-in-bounds",
                a.rect[0] >= 0 && a.rect[1] >= 0 && a.rect[2] <= page.size[0] + 10 && a.rect[3] <= page.size[1] + 10,
                format!("base page {i}: annotation {:?} outside {:?}", a.rect, page.size),
            )?;
        }
    }
    ensure(
        "base-measure-kinds",
        ["length", "perimeter", "area", "count"].iter().all(|k| kinds.contains(*k)),
        format!("base measurement kinds {kinds:?}"),
    )?;
    ensure(
        "base-subtypes",
        ["Text", "Highlight", "Link"].iter().all(|s| subtypes.contains(*s)),
        format!("base annotation subtypes {subtypes:?}"),
    )?;
    Ok(())
}

fn base_model() -> Facts {
    let bytes = base_pdf().unwrap_or_else(|e| panic!("base fixture: {}", e.message));
    let doc = open_bytes(bytes).unwrap_or_else(|e| panic!("base opens: {}", e.message));
    let f = facts(&doc).unwrap_or_else(|e| panic!("base facts: {}", e.message));
    if let Err(e) = check_base(&f) {
        panic!("base structure: {}", e.message);
    }
    f
}

fn page_from_meta(m: &RevPageMeta) -> PageFact {
    let media = m.media;
    let c = m.crop;
    let mut v = [c[0].max(media[0]), c[1].max(media[1]), c[2].min(media[2]), c[3].min(media[3])];
    if v[2] - v[0] < 1.0 || v[3] - v[1] < 1.0 {
        v = media;
    }
    let (w, h) = (v[2] - v[0], v[3] - v[1]);
    let rot = m.rotate.rem_euclid(360) / 90 * 90;
    let size = if rot % 180 == 90 {
        [hundredths(h), hundredths(w)]
    } else {
        [hundredths(w), hundredths(h)]
    };
    PageFact {
        media: media.map(hundredths),
        crop: c.map(hundredths),
        size,
        rot,
        annots: Vec::new(),
        links: Vec::new(),
        scale: None,
    }
}

fn rev_labels(kind: RevKind) -> Vec<String> {
    rev_meta(kind).iter().map(|m| m.label.to_string()).collect()
}

fn expected_replace_facts(
    cur: &Facts,
    mode: MatchMode,
    kind: RevKind,
    mask: u8,
    append_unmatched: bool,
) -> Result<Facts, Failure> {
    let meta = rev_meta(kind);
    let labels = rev_labels(kind);
    let rev_count = meta.len();
    let base_count = cur.pages.len();
    let mut rev_used = vec![false; rev_count];
    let mut pairs: Vec<(usize, usize)> = Vec::new();
    for i in 0..base_count {
        let matched = match mode {
            MatchMode::Index => (i < rev_count).then_some(i),
            MatchMode::Label => {
                let key = cur
                    .labels
                    .get(i)
                    .cloned()
                    .unwrap_or_else(|| (i + 1).to_string())
                    .trim()
                    .to_lowercase();
                (0..rev_count).find(|&j| !rev_used[j] && labels[j].trim().to_lowercase() == key)
            }
        };
        if let Some(j) = matched {
            if !rev_used[j] {
                rev_used[j] = true;
                pairs.push((i, j));
            }
        }
    }
    let mappings: Vec<(usize, usize)> = pairs
        .iter()
        .enumerate()
        .filter(|(k, _)| *k < 8 && (mask & (1u8 << *k)) != 0)
        .map(|(_, p)| *p)
        .collect();
    let mut out = cur.clone();
    for &(base_idx, rev_idx) in &mappings {
        let old = &cur.pages[base_idx];
        let fresh = page_from_meta(&meta[rev_idx]);
        out.pages[base_idx] = PageFact {
            media: fresh.media,
            crop: fresh.crop,
            size: fresh.size,
            rot: fresh.rot,
            annots: old.annots.clone(),
            links: old.links.clone(),
            scale: old.scale.clone(),
        };
    }
    if append_unmatched {
        let used: std::collections::BTreeSet<usize> = mappings.iter().map(|&(_, j)| j).collect();
        for r in 0..rev_count {
            if used.contains(&r) {
                continue;
            }
            out.pages.push(page_from_meta(&meta[r]));
            out.labels.push(labels[r].clone());
        }
    }
    Ok(out)
}

fn added_annot(slot: u8) -> AnnotFact {
    let idx = slot as usize % ADD_RECTS.len();
    let r = ADD_RECTS[idx];
    AnnotFact {
        subtype: "Highlight".into(),
        rect: [(r[0] - 1) * 100, (r[1] - 1) * 100, (r[2] + 1) * 100, (r[3] + 1) * 100],
        contents: Some(format!("Added {idx}")),
        subject: None,
        measure: None,
    }
}

// ---- Plan invariants ---------------------------------------------------------------------------

fn check_plan_label() -> Result<(), Failure> {
    let base = open_bytes(base_pdf()?)?;
    ensure(
        "plan-base-labels",
        replace_pages::page_labels_from_doc(&base) == vec!["A-101".to_string(), "A-102".to_string(), "A-103".to_string()],
        format!("base labels {:?}", replace_pages::page_labels_from_doc(&base)),
    )?;
    let plan = plan_replace_pages(&base, Arc::new(Bytes::Owned(revised_pdf(&REV_LABEL))), MatchMode::Label)
        .map_err(|e| Failure::assert("plan-label", e.to_string()))?;
    ensure("plan-label-rows", plan.rows.len() == 3, format!("rows {}", plan.rows.len()))?;
    let got: Vec<(String, Option<usize>, Option<String>, usize, bool)> = plan
        .rows
        .iter()
        .map(|r| (r.base_label.clone(), r.revised_page, r.revised_label.clone(), r.markup_count, r.size_differs))
        .collect();
    let want = vec![
        ("A-101".to_string(), Some(1), Some("a-101".to_string()), 5, true),
        ("A-102".to_string(), Some(0), Some("a-102".to_string()), 5, true),
        ("A-103".to_string(), Some(2), Some("a-103".to_string()), 5, false),
    ];
    ensure("plan-label-rows-map", got == want, format!("label plan {got:?} != {want:?}"))?;
    ensure("plan-label-matched", plan.matched_count == 3, format!("matched {}", plan.matched_count))?;
    ensure("plan-label-kept", plan.total_markups_kept == 15, format!("kept {}", plan.total_markups_kept))?;
    ensure(
        "plan-label-unmatched",
        plan.unmatched_revised == vec![(3, "a-104".to_string())],
        format!("unmatched {:?}", plan.unmatched_revised),
    )?;
    Ok(())
}

fn check_plan_index() -> Result<(), Failure> {
    let base = open_bytes(base_pdf()?)?;
    let plan = plan_replace_pages(&base, Arc::new(Bytes::Owned(revised_pdf(&REV_INDEX))), MatchMode::Index)
        .map_err(|e| Failure::assert("plan-index", e.to_string()))?;
    ensure("plan-index-rows", plan.rows.len() == 3, format!("rows {}", plan.rows.len()))?;
    let got: Vec<(String, Option<usize>, Option<String>, usize, bool)> = plan
        .rows
        .iter()
        .map(|r| (r.base_label.clone(), r.revised_page, r.revised_label.clone(), r.markup_count, r.size_differs))
        .collect();
    let want = vec![
        ("A-101".to_string(), Some(0), Some("X-201".to_string()), 5, false),
        ("A-102".to_string(), Some(1), Some("X-202".to_string()), 5, true),
        ("A-103".to_string(), Some(2), Some("X-203".to_string()), 5, true),
    ];
    ensure("plan-index-rows-map", got == want, format!("index plan {got:?} != {want:?}"))?;
    ensure("plan-index-matched", plan.matched_count == 3, format!("matched {}", plan.matched_count))?;
    ensure("plan-index-kept", plan.total_markups_kept == 15, format!("kept {}", plan.total_markups_kept))?;
    ensure("plan-index-unmatched", plan.unmatched_revised.is_empty(), format!("unmatched {:?}", plan.unmatched_revised))?;
    Ok(())
}

// ---- Host -------------------------------------------------------------------------------------

pub struct App {
    base: Vec<u8>,
    rev_label: Vec<u8>,
    rev_index: Vec<u8>,
    doc: EditDoc,
    calls: usize,
    drop_annotations: bool,
    overlay_bug: bool,
    undo_bug: bool,
}

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Action {
    CheckOverlay,
    OverlayCase {
        mode_idx: u8,
        opacity_a_idx: u8,
        opacity_b_idx: u8,
        dark: bool,
        scale_idx: u8,
        shift_x_idx: u8,
        shift_y_idx: u8,
    },
    ExportOverlay {
        variant: u8,
        dpi_idx: u8,
        mode_idx: u8,
        opacity_a_idx: u8,
        opacity_b_idx: u8,
        dark: bool,
    },
    PlanLabel,
    PlanIndex,
    ReplacePages { mode: MatchMode, kind: RevKind, mask: u8, append_unmatched: bool },
    AddMarkup { page: usize, slot: u8 },
    Undo,
    Redo,
    SaveReload,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Shown {
    facts: Facts,
    can_undo: bool,
    can_redo: bool,
    history: usize,
}

fn add_source(doc: &mut EditDoc, revised: &[u8]) -> Result<usize, Failure> {
    let index = u16::try_from(doc.source_count()).map_err(|_| Failure::assert("source-index", "too many sources"))?;
    let src = edit::source(Arc::new(Bytes::Owned(revised.to_vec())), None, None, index)
        .map_err(|e| Failure::assert("replace-source", e.to_string()))?;
    Ok(doc.add_source(Arc::new(src)))
}

fn apply_replace(
    doc: &mut EditDoc,
    revised: &[u8],
    mode: MatchMode,
    mask: u8,
    append_unmatched: bool,
    id: &str,
    drop_annotations: bool,
) -> Result<(), Failure> {
    let plan = plan_replace_pages(doc, Arc::new(Bytes::Owned(revised.to_vec())), mode)
        .map_err(|e| Failure::assert("replace-plan", e.to_string()))?;
    let pairs: Vec<(usize, usize)> = plan.rows.iter().filter_map(|r| r.revised_page.map(|j| (r.base_page, j))).collect();
    let mappings: Vec<(usize, usize)> = pairs
        .iter()
        .enumerate()
        .filter(|(k, _)| *k < 8 && (mask & (1u8 << *k)) != 0)
        .map(|(_, p)| *p)
        .collect();
    let source = add_source(doc, revised)?;
    doc.apply(Op::ReplacePages { source, mappings, append_unmatched, id: id.into(), date: DATE.into() })
        .map_err(|e| Failure::assert("replace-apply", e.to_string()))?;
    if drop_annotations {
        let mut items = Vec::new();
        for page in 0..doc.page_count() {
            for pa in annots::list(doc, page).map_err(|e| Failure::assert("replace-list", e.to_string()))? {
                items.push((page, pa.annot));
            }
        }
        annots::delete(doc, &items).map_err(|e| Failure::assert("replace-drop", e.to_string()))?;
    }
    Ok(())
}

pub struct OverlayReplaceHost;

impl Host for OverlayReplaceHost {
    type App = App;
    type Action = Action;
    type Reply = ();
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<App, Failure> {
        let base = base_pdf()?;
        let base_doc = open_bytes(base.clone())?;
        let base_facts = facts(&base_doc)?;
        check_base(&base_facts)?;
        let rev_label = revised_pdf(&REV_LABEL);
        let rev_index = revised_pdf(&REV_INDEX);
        let bug = ctx.bug.as_deref();
        Ok(App {
            base,
            rev_label,
            rev_index,
            doc: base_doc,
            calls: 0,
            drop_annotations: bug == Some(BUG),
            overlay_bug: bug == Some(BUG_OVERLAY),
            undo_bug: bug == Some(BUG_UNDO),
        })
    }

    fn act(&self, app: &mut App, action: Action, _ctx: &HostCtx) -> Result<(), Failure> {
        app.calls += 1;
        match action {
            Action::CheckOverlay => check_overlay(app.overlay_bug)?,
            Action::OverlayCase {
                mode_idx,
                opacity_a_idx,
                opacity_b_idx,
                dark,
                scale_idx,
                shift_x_idx,
                shift_y_idx,
            } => check_overlay_case(
                app.overlay_bug,
                mode_idx,
                opacity_a_idx,
                opacity_b_idx,
                dark,
                scale_idx,
                shift_x_idx,
                shift_y_idx,
            )?,
            Action::ExportOverlay { variant, dpi_idx, mode_idx, opacity_a_idx, opacity_b_idx, dark } => {
                check_export_overlay(variant, dpi_idx, mode_idx, opacity_a_idx, opacity_b_idx, dark)?
            }
            Action::PlanLabel => check_plan_label()?,
            Action::PlanIndex => check_plan_index()?,
            Action::ReplacePages { mode, kind, mask, append_unmatched } => {
                let revised = match kind {
                    RevKind::Label => app.rev_label.clone(),
                    RevKind::Index => app.rev_index.clone(),
                };
                apply_replace(
                    &mut app.doc,
                    &revised,
                    mode,
                    mask,
                    append_unmatched,
                    &format!("replace-{}", app.calls),
                    app.drop_annotations,
                )?;
            }
            Action::AddMarkup { page, slot } => {
                let idx = slot as usize % ADD_RECTS.len();
                let r = ADD_RECTS[idx];
                let markup = Markup {
                    shape: Shape::Highlight(vec![[r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64]]),
                    color: [1.0, 0.85, 0.2],
                    opacity: 0.4,
                    width: 1.0,
                    contents: Some(format!("Added {idx}")),
                    ..Markup::default()
                };
                app.doc
                    .apply(Op::AddMarkup { page, markup, id: format!("added-{}", app.calls), date: DATE.into() })
                    .map_err(|e| Failure::assert("add-markup", e.to_string()))?;
            }
            Action::Undo => {
                if !app.undo_bug {
                    app.doc.undo().map_err(|e| Failure::assert("undo", e.to_string()))?;
                }
            }
            Action::Redo => {
                app.doc.redo().map_err(|e| Failure::assert("redo", e.to_string()))?;
            }
            Action::SaveReload => {
                let bytes = save_bytes(&app.doc)?;
                let again = open_bytes(bytes)?;
                app.doc = again;
            }
        }
        Ok(())
    }

    fn observe(&self, app: &App, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| -> Result<Shown, String> {
            let facts = facts(&app.doc).map_err(|f| format!("{}: {}", f.name.unwrap_or_default(), f.message))?;
            Ok(Shown { facts, can_undo: app.doc.can_undo(), can_redo: app.doc.can_redo(), history: app.doc.history().len() })
        })();
        Some(shown)
    }
}

// ---- Tear test --------------------------------------------------------------------------------

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Model {
    pub facts: Facts,
    pub undo: Vec<Facts>,
    pub redo: Vec<Facts>,
}

pub struct OverlayReplaceTest;

impl Test for OverlayReplaceTest {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "overlay-replace-pages".into(),
            description: Some(
                "Overlay blending across modes, opacities, paper themes and alignment offsets, exported overlay PDFs reopened and rendered, and randomized stateful page replacement by label and index with partial mappings, appended pages, revised rotations and crop boxes, preserved annotations, measurements, links and page scales, save/reload, undo and redo".into(),
            ),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, OverlayReplaceHost)
    }

    fn state(&self) -> Model {
        Model { facts: base_model(), undo: Vec::new(), redo: Vec::new() }
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let mut c = Vec::new();
        let base = mix(w.seed.wrapping_mul(0x9E37_79B9_7F4A_7C15).wrapping_add(w.step as u64));
        c.push(Choice::exact(Action::CheckOverlay).weight(8));
        for k in 0..2u64 {
            let x = mix(base.wrapping_add(k.wrapping_mul(0x1234_5678_9ABC_DEF1)));
            c.push(
                Choice::exact(Action::OverlayCase {
                    mode_idx: (x % 3) as u8,
                    opacity_a_idx: ((x >> 3) % OPACITIES.len() as u64) as u8,
                    opacity_b_idx: ((x >> 7) % OPACITIES.len() as u64) as u8,
                    dark: (x >> 11) & 1 == 0,
                    scale_idx: ((x >> 13) % SCALES.len() as u64) as u8,
                    shift_x_idx: ((x >> 17) % SHIFTS.len() as u64) as u8,
                    shift_y_idx: ((x >> 21) % SHIFTS.len() as u64) as u8,
                })
                .weight(4),
            );
        }
        let y = mix(base.wrapping_add(0x51A7_2B3C_4D5E_6F70));
        c.push(
            Choice::exact(Action::ExportOverlay {
                variant: (y & 1) as u8,
                dpi_idx: ((y >> 2) % DPIS.len() as u64) as u8,
                mode_idx: ((y >> 5) % 3) as u8,
                opacity_a_idx: ((y >> 8) % OPACITIES.len() as u64) as u8,
                opacity_b_idx: ((y >> 12) % OPACITIES.len() as u64) as u8,
                dark: (y >> 16) & 1 == 0,
            })
            .weight(2),
        );
        c.push(Choice::exact(Action::PlanLabel).weight(1));
        c.push(Choice::exact(Action::PlanIndex).weight(1));

        let modes = [(MatchMode::Label, RevKind::Label), (MatchMode::Index, RevKind::Index), (MatchMode::Index, RevKind::Label)];
        for (mi, &(mode, kind)) in modes.iter().enumerate() {
            let sel = mix(base.wrapping_add(0x2468_ACE0 + mi as u64 * 17));
            let mask = MASKS[sel as usize % MASKS.len()];
            let append = (sel >> 5) & 1 == 0;
            c.push(Choice::exact(Action::ReplacePages { mode, kind, mask, append_unmatched: append }).weight(5));
            let mask2 = MASKS[(sel as usize + 2) % MASKS.len()];
            c.push(
                Choice::exact(Action::ReplacePages { mode, kind, mask: mask2, append_unmatched: !append })
                    .weight(3),
            );
        }
        let pages = s.facts.pages.len().max(1);
        for k in 0..2u64 {
            let x = mix(base.wrapping_add(0x1357_9BDF + k * 29));
            let page = (x as usize) % pages;
            let slot = ((x >> 9) % ADD_RECTS.len() as u64) as u8;
            c.push(Choice::exact(Action::AddMarkup { page, slot }).weight(4));
        }
        if !s.undo.is_empty() {
            c.push(Choice::exact(Action::Undo).weight(6));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(5));
        }
        c.push(Choice::exact(Action::SaveReload).weight(if s.redo.is_empty() { 3 } else { 5 }));
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        match &action {
            Action::ReplacePages { mode, kind, mask, append_unmatched } => {
                let next = expected_replace_facts(&s.facts, *mode, *kind, *mask, *append_unmatched)?;
                let before = std::mem::replace(&mut s.facts, next);
                s.undo.push(before);
                s.redo.clear();
            }
            Action::AddMarkup { page, slot } => {
                if *page >= s.facts.pages.len() {
                    return Err(Failure::assert("markup-page", format!("page {page} is out of range")));
                }
                let before = s.facts.clone();
                s.facts.pages[*page].annots.push(added_annot(*slot));
                s.undo.push(before);
                s.redo.clear();
            }
            Action::Undo => {
                let prev = s.undo.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                let now = std::mem::replace(&mut s.facts, prev);
                s.redo.push(now);
            }
            Action::Redo => {
                let next = s.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                let now = std::mem::replace(&mut s.facts, next);
                s.undo.push(now);
            }
            Action::SaveReload => {
                s.undo.clear();
                s.redo.clear();
            }
            _ => {}
        }
        w.send(HOST, action);
        Ok(())
    }

    fn check(&self, w: &World<'_, Model>) -> Result<(), Failure> {
        let raw = w.snapshot(HOST).cloned().unwrap_or_default();
        let shown: Result<Shown, String> =
            serde_json::from_value(raw).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let shown = shown.map_err(|e| Failure::assert("observe", e))?;
        let s = &*w.state;
        if shown.facts != s.facts {
            return Err(Failure::assert(
                "document-facts",
                format!("live {:?} != model {:?}", shown.facts, s.facts),
            ));
        }
        expect_eq!("can-undo", shown.can_undo, !s.undo.is_empty());
        expect_eq!("can-redo", shown.can_redo, !s.redo.is_empty());
        expect_eq!("history", shown.history, s.undo.len());
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(OverlayReplaceTest)]
}