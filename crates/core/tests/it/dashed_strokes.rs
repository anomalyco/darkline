//! Strokes of dashes too fine to draw are drawn solid at the dashes' mean coverage. Drawn one by
//! one, two of them meeting inside a pixel each left the other's part of it uncovered, so a page
//! of abutting hatched bands came out striped with light seams. A pixel half covered by each of
//! two such strokes is as dark as one they both cover; one stroke over another composites.

use reader_core::{CancelToken, Document, RenderRequest};

fn pdf(content: &str) -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 40 20] /Contents 4 0 R >>".to_string(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

#[test]
fn abutting_fine_dashes_leave_no_seam() {
    // Black bands 4 pt wide, half inked: from y 6.5 to 10.5 and from 10.5 to 14.5 (pixel row 9
    // holds the seam, half of it each band's), then a third over the second.
    let dashed = "[0.001 0.001] 0 d 4 w";
    let doc = Document::from_bytes(pdf(&format!("0 G {dashed} 0 8.5 m 40 8.5 l S 0 12.5 m 40 12.5 l S")), None).unwrap();
    let page = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let at = |x: u32, y: u32| page.data[((y * page.width + x) * 4) as usize];
    for x in [3, 20, 36] {
        let inside = at(x, 7);
        assert!(inside.abs_diff(128) <= 1, "half inked: {inside}");
        assert!(at(x, 9).abs_diff(inside) <= 1, "seam {} against {inside}", at(x, 9));
        assert!(at(x, 11).abs_diff(inside) <= 1);
    }
    let doc = Document::from_bytes(pdf(&format!("0 G {dashed} 0 8.5 m 40 8.5 l S 0 8.5 m 40 8.5 l S")), None).unwrap();
    let page = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    // Half over half: a quarter left.
    assert!(page.data[((11 * page.width + 20) * 4) as usize].abs_diff(64) <= 1);
}

#[test]
fn very_long_dashed_subpaths_reset_phase_and_cycle_odd_arrays() {
    let content = "\
        0 G 2 w 0 J
        [2 1 1] 6 d -500008 6 m -8 6 l 0 6 m 40 6 l S
        [4 4] 2 d -800009 13 m -8 13 l 0 13 m 40 13 l S";
    let doc = Document::from_bytes(pdf(content), None).unwrap();
    let page = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let gray = |x: u32, y: u32| page.data[(((page.height - 1 - y) * page.width + x) * 4) as usize];
    for (x, want) in [(0, 0), (1, 255), (2, 0), (3, 0), (4, 255), (5, 0), (6, 255), (7, 255)] {
        assert_eq!(gray(x, 6), want, "odd dash cycle at x {x}");
    }
    for (x, want) in [(0, 0), (1, 0), (2, 255), (3, 255), (4, 255), (5, 255), (6, 0), (7, 0)] {
        assert_eq!(gray(x, 13), want, "dash reset at x {x}");
    }
}

#[test]
fn fine_dashed_strokes_keep_unquantized_device_rgb_before_blending() {
    // 0.0019 * 255 = 0.4845 rounds to 0 as u8; blended at 50% duty over white (255),
    // exact is (0.5 * 0.4845 + 0.5 * 255) = 127.742 -> 128, and with 100.49/255 = 0.394078
    // at 50% duty over 255: exact is 177.745 -> 178, while u8-rounded 100 gives 177.5.
    // With 100.49/255 at 0.8 duty over white: exact = 0.8*100.49 + 0.2*255 = 131.392 -> 131;
    // with 100.51/255 at 0.8 duty: exact = 131.408 -> 131, whereas u8-rounded 101 gives
    // 0.8*101 + 51 = 131.8 -> 132.
    let content = "0.394157 0.394157 0.394157 RG [0.0008 0.0002] 0 d 20 w 0 10 m 40 10 l S";
    let doc = Document::from_bytes(pdf(content), None).unwrap();
    let page = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let r = page.data[((10 * page.width + 20) * 4) as usize];
    assert_eq!(r, 131, "expected unquantized blend 131, got {r}");
}

#[test]
fn fine_dashed_strokes_after_opaque_cover_fill_round_once() {
    // An opaque solid fill covering the active clip restores the known uniform
    // backdrop so subsequent subpixel-dashed strokes blend in float and round once.
    // c = 1.4/255 = 0.00549, duty a = 0.3005 over white (255):
    //   single-rounded: 1.4 * 0.3005 + 255 * 0.6995 = 178.793 -> 179.
    //   double-rounded premul RGBA8: a_u8 = round(76.63) = 77, r_u8 = round(0.42) = 0,
    //     0 + (255 - 77) = 178.
    let content = "q 0 0 40 20 re W n 1 1 1 rg 0 0 40 20 re f 0.00549 0.00549 0.00549 RG [0.0003005 0.0006995] 0 d 20 w 0 10 m 40 10 l S Q";
    let doc = Document::from_bytes(pdf(content), None).unwrap();
    let page = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let r = page.data[((10 * page.width + 20) * 4) as usize];
    assert_eq!(r, 179, "expected single-rounded blend 179, got {r}");
}
