//! A fill whose parts overlap inside pixels was drawn as dark as the sum of their coverages:
//! 333,334 thin triangles crossing a page in one path came out with coverage `min(1, area)`
//! instead of their union's. A pixel half covered by thousands of copies of one shape is half
//! covered.

use reader_core::{Bitmap, CancelToken, Document, RenderRequest};

fn pdf(content: &str) -> Vec<u8> {
    pdf_page(content, 40, 20)
}

fn pdf_page(content: &str, width: u32, height: u32) -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {width} {height}] /Contents 4 0 R >>"),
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
fn overlapping_parts_cover_their_union() {
    // One path: 4096 copies of a rectangle over the left half of pixel column 10, nonzero and
    // even-odd (an even count of copies winds to nothing in even-odd).
    let copies = "10 0 0.5 20 re ".repeat(4096);
    let doc = Document::from_bytes(pdf(&format!("0 g {copies}f")), None).unwrap();
    let page = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    let at = |x: u32, y: u32| page.data[((y * page.width + x) * 4) as usize];
    for y in [2, 10, 17] {
        assert!(at(10, y).abs_diff(128) <= 4, "half covered: {} at y {y}", at(10, y));
        assert_eq!(at(9, y), 255);
        assert_eq!(at(11, y), 255);
    }
    let doc = Document::from_bytes(pdf(&format!("0 g {copies}f*")), None).unwrap();
    let page = doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    assert_eq!(page.data[(10 * page.width + 10) as usize * 4], 255);
}

fn render(content: &str, threads: u16) -> Bitmap {
    let doc = Document::from_bytes(pdf(content), None).unwrap();
    doc.render(&RenderRequest::page(0, 1.0).threads(threads), &CancelToken::new()).unwrap()
}

fn px(page: &Bitmap, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * page.width + x) * 4) as usize;
    [page.data[i], page.data[i + 1], page.data[i + 2]]
}

#[test]
fn large_clip_and_fill_preserves_clip() {
    let rects = "5 2 10 16 re ".repeat(4096);
    let page = render(&format!("0 g {rects}W f 1 0 0 rg 0 0 40 20 re f"), 0);
    assert_eq!(px(&page, 10, 10), [255, 0, 0]);
    assert_eq!(px(&page, 2, 10), [255, 255, 255]);
    assert_eq!(px(&page, 30, 10), [255, 255, 255]);

    let rects = "5 2 10 16 re ".repeat(4097);
    let page = render(&format!("0 g {rects}W* f* 1 0 0 rg 0 0 40 20 re f"), 0);
    assert_eq!(px(&page, 10, 10), [255, 0, 0]);
    assert_eq!(px(&page, 2, 10), [255, 255, 255]);
    assert_eq!(px(&page, 30, 10), [255, 255, 255]);
}

#[test]
fn large_fill_and_stroke_preserves_path_for_stroke() {
    let rects = "10 5 10 10 re ".repeat(4096);
    let page = render(&format!("0 g 0 1 0 RG 4 w {rects}B"), 0);
    assert_eq!(px(&page, 15, 10), [0, 0, 0]);
    assert_eq!(px(&page, 9, 10), [0, 255, 0]);
    assert_eq!(px(&page, 21, 10), [0, 255, 0]);
}

#[test]
fn large_plain_fill_resets_path_state_for_next_draw() {
    let rects = "2 2 18 16 re ".repeat(4096);
    let page = render(
        &format!("0 g {rects}f 20 2 l f 0 0 1 rg 28 5 6 10 re f"),
        0,
    );
    assert_eq!(px(&page, 10, 10), [0, 0, 0]);
    assert_eq!(px(&page, 24, 10), [255, 255, 255]);
    assert_eq!(px(&page, 30, 10), [0, 0, 255]);
}

#[test]
fn dense_fill_multithreaded_matches_single_threaded() {
    // 32x512 page: 1024 subscanlines. Each of 2100 triangles has two edges spanning
    // y = 0..512, so 2100 * 2 * 1024 = 4,300,800 > 1 << 22 crossings, and 8400 path
    // elements exceed EXACT_ELEMENTS, so .threads(4) runs multi-threaded paint_exact.
    let mut path = String::new();
    for i in 0..2100 {
        let a = 1.0 + (i % 29) as f64;
        let b = 1.0 + ((i + 1) % 29) as f64;
        let c = 1.0 + ((i * 7 + 3) % 29) as f64;
        path.push_str(&format!("{a} 0 m {b} 0 l {c} 512 l h "));
    }
    for paint in ["f", "f*"] {
        let content = format!("0 g {path}{paint}");
        let page = |threads: u16| {
            let doc = Document::from_bytes(pdf_page(&content, 32, 512), None).unwrap();
            doc.render(&RenderRequest::page(0, 1.0).threads(threads), &CancelToken::new()).unwrap()
        };
        let single = page(1);
        let multi = page(4);
        assert_eq!((single.width, single.height), (32, 512));
        assert!(single.data.iter().any(|&v| v < 255), "dense fill rendered blank");
        assert_eq!(single.data, multi.data);
    }
}

#[test]
fn large_zero_crossing_fill_is_blank() {
    let mut path = String::new();
    for i in 0..4096 {
        match i % 3 {
            0 => path.push_str("5 10 m 25 10 l h "),             // horizontal
            1 => path.push_str("-100 -100 m -50 -50 l h "),      // out of bounds
            _ => path.push_str("5 5 m 25 5 l h "),               // zero height
        }
    }
    let page = render(&format!("0 g {path}f"), 0);
    assert!(page.data.iter().all(|&v| v == 255), "zero-crossing fill was not blank");
}

#[test]
fn dense_fill_with_non_dyadic_slopes_is_thread_invariant() {
    // Non-dyadic slopes spanning many rows previously drifted across worker band splits
    // when active edge steps were truncated to f32 and accumulated incrementally.
    let mut path = String::new();
    for i in 0..2100 {
        let a = 0.137 + ((i * 13) % 29) as f64 * 0.973;
        let b = a + 0.031;
        let c = 0.419 + ((i * 7 + 5) % 29) as f64 * 0.911;
        path.push_str(&format!("{a:.6} 0.1 m {b:.6} 0.1 l {c:.6} 511.7 l h "));
    }
    let content = format!("0 g {path}f");
    let render_t = |threads: u16| {
        let doc = Document::from_bytes(pdf_page(&content, 32, 512), None).unwrap();
        doc.render(&RenderRequest::page(0, 1.0).threads(threads), &CancelToken::new()).unwrap()
    };
    let t1 = render_t(1);
    let t4 = render_t(4);
    let t8 = render_t(8);
    assert_eq!(t1.data, t4.data, "1 vs 4 threads diverged");
    assert_eq!(t1.data, t8.data, "1 vs 8 threads diverged");
}

#[test]
fn streamed_thin_bevel_rect_strokes_match_single_threaded() {
    // File-backed stream > 8 MiB of real operators exercises the sequential stroke_bytes
    // path (a multi-megabyte comment aborts streaming). Integer-aligned and subpixel 2x2
    // bevel-stroked rects placed past the first flush must preserve +-w/2 edge spread.
    let pad = "100 100 1 1 re\n";
    let content = format!(
        "0 G 2 j 0.25 w\n{}3 3 5 5 re 12.2 12.2 0.8 0.8 re 20.2 20.2 0.3 0.3 re\n{}S\n",
        pad.repeat(2000),
        pad.repeat(600_000),
    );
    let path = std::env::temp_dir().join(format!("reader_thin_bevel_{}.pdf", std::process::id()));
    std::fs::write(&path, pdf_page(&content, 32, 32)).unwrap();
    let doc = Document::open(&path).unwrap();
    let t1 = doc.render(&RenderRequest::page(0, 1.0).threads(1), &CancelToken::new()).unwrap();
    let t8 = doc.render(&RenderRequest::page(0, 1.0).threads(8), &CancelToken::new()).unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(t1.data.iter().any(|&v| v < 255), "bevel stroke rendered blank");
    let max_diff = t1.data.iter().zip(&t8.data).map(|(&a, &b)| a.abs_diff(b)).max().unwrap_or(0);
    assert!(max_diff <= 1, "1 vs 8 threads differed by {max_diff}");
}
