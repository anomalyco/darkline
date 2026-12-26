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

#[test]
fn subpixel_curved_stroke_preserves_coverage() {
    // ISO 32000-1 §8.5.3.2: a subpixel-width curved stroke must preserve its
    // geometric coverage rather than losing ink when left and right offset
    // curves are flattened independently at device-space tolerance.
    let mut content = String::from("0.2 w 0 0 0 RG 1 j\n");
    for i in 0..100 {
        let x = 100 + i * 8;
        content.push_str(&format!("{x} 500 m {} 540 {} 540 {} 500 c\n", x + 1, x + 3, x + 4));
    }
    content.push_str("S\n");
    let doc = Document::from_bytes(pdf_page(&content, 1000, 1000), None).unwrap();
    let mean_ink = |side: u32| -> f64 {
        let scale = f64::from(side) / 1000.0;
        let bm = doc.render(&RenderRequest::page_f64(0, scale).threads(1), &CancelToken::new()).unwrap();
        let sum: u64 = bm.data.as_chunks::<4>().0.iter().map(|p| u64::from(255 - p[0])).sum();
        sum as f64 / (f64::from(bm.width) * f64::from(bm.height))
    };
    // Each loop has arc length ~60.3 pt, width 0.2 pt -> 100 * 60.3 * 0.2 / 1e6 * 255 ~= 0.308.
    let expected = 0.308;
    for side in [64u32, 128, 256] {
        let ink = mean_ink(side);
        assert!(
            (ink - expected).abs() < expected * 0.15,
            "at {side}px expected mean ink ~{expected:.3}, got {ink:.4}"
        );
    }
}

#[test]
fn streamed_overlapping_opaque_subpixel_marks_cover_union() {
    // ISO 32000-1 §8.1: repeated opaque marks of the same color at the same
    // subpixel location cover their geometric union, not 1 - (1 - a)^n.
    // Pad past 8 MiB with off-page zero-length strokes to enter the sequential
    // streaming pass.
    let pad = "100 100 m 100 100 l S\n";
    let mut content = String::with_capacity(8_600_000);
    content.push_str("0 0 0 RG 0 0 0 rg 0.4 w 1 J 1 j\n");
    for _ in 0..200 {
        // Round-cap zero-length dot at (2.5, 5.5), r = 0.2 px -> area ~0.126.
        content.push_str("2.5 5.5 m 2.5 5.5 l S\n");
    }
    for _ in 0..200 {
        // Tiny round-cap segment at (5.5, 5.5), r = 0.2 px, len = 0.01 px.
        content.push_str("5.495 5.5 m 5.505 5.5 l S\n");
    }
    for _ in 0..200 {
        // Tiny filled square [8.25, 8.5] x [5.25, 5.5] -> area 0.0625.
        content.push_str("8.25 5.25 0.25 0.25 re f\n");
    }
    // Single isolated round-cap dot at (11.5, 5.5), r = 0.2 px -> area ~0.126 (~223).
    content.push_str("11.5 5.5 m 11.5 5.5 l S\n");
    // Minimum-threshold dot at a half-pixel lattice corner (13.5, 5.5), r = 0.0625 px:
    // must not fall between samples and vanish (area ~0.0123, ~252).
    content.push_str("0.125 w 13.5 5.5 m 13.5 5.5 l S\n");
    // Grid-aligned butt-cap segment of width 0.125 px and length 0.5 px at y = 5.5:
    // exact area 0.0625 (~239); half-open edges must not double-count.
    content.push_str("0 J 0.125 w 14.25 5.5 m 14.75 5.5 l S\n");
    content.push_str("1 J 0.4 w\n");
    for _ in 0..380_000 {
        content.push_str(pad);
    }
    let path = std::env::temp_dir().join(format!("reader_subpixel_union_{}.pdf", std::process::id()));
    std::fs::write(&path, pdf_page(&content, 16, 16)).unwrap();
    let doc = Document::open(&path).unwrap();
    let t1 = doc.render(&RenderRequest::page(0, 1.0).threads(1), &CancelToken::new()).unwrap();
    let t4 = doc.render(&RenderRequest::page(0, 1.0).threads(4), &CancelToken::new()).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(t1.data, t4.data, "1 vs 4 threads must be bit-identical");
    // PDF y=5.5 on a 16-pt page maps to pixel row 10 (16 - 5.5 = 10.5).
    let dot = px(&t1, 2, 10)[0];
    let seg = px(&t1, 5, 10)[0];
    let sq = px(&t1, 8, 10)[0];
    let single = px(&t1, 11, 10)[0];
    let tiny = px(&t1, 13, 10)[0];
    let butt = px(&t1, 14, 10)[0];
    assert!((218..=228).contains(&dot), "overlapping dots wrong: {dot} (want ~223)");
    assert!((218..=228).contains(&seg), "overlapping short segments wrong: {seg} (want ~223)");
    assert!((236..=242).contains(&sq), "overlapping tiny squares wrong: {sq} (want ~239)");
    assert!((218..=228).contains(&single), "single isolated dot wrong: {single} (want ~223)");
    assert!((249..=253).contains(&tiny), "r=0.0625 dot vanished or wrong: {tiny} (want ~252)");
    assert!((236..=242).contains(&butt), "grid-aligned butt segment wrong: {butt} (want ~239)");
}

#[test]
fn repeated_subpixel_curved_stroke_matches_across_reuse_and_threads() {
    // Stroking the exact same subpixel-width curved path 6 times (translated
    // across the page) exercises the cached stroke-outline reuse path; every
    // copy must match the uncached expansion and stay deterministic across
    // thread counts.
    let mut content = String::from("0.2 w 0 0 0 RG 1 j\n");
    for row in 0..6 {
        let ty = 100 + row * 140;
        content.push_str(&format!("q 1 0 0 1 0 {ty} cm "));
        for i in 0..50 {
            let x = 100 + i * 16;
            content.push_str(&format!("{x} 0 m {} 40 {} 40 {} 0 c ", x + 1, x + 3, x + 4));
        }
        content.push_str("S Q\n");
    }
    let doc = Document::from_bytes(pdf_page(&content, 1000, 1000), None).unwrap();
    let t1 = doc.render(&RenderRequest::page_f64(0, 0.128).threads(1), &CancelToken::new()).unwrap();
    let t4 = doc.render(&RenderRequest::page_f64(0, 0.128).threads(4), &CancelToken::new()).unwrap();
    assert_eq!(t1.data, t4.data, "1 vs 4 threads diverged on repeated thin curved stroke");
    // 6 * 50 loops * ~60.3 pt * 0.2 pt / 1e6 * 255 ~= 0.923.
    let sum: u64 = t1.data.as_chunks::<4>().0.iter().map(|p| u64::from(255 - p[0])).sum();
    let ink = sum as f64 / (f64::from(t1.width) * f64::from(t1.height));
    assert!((ink - 0.923).abs() < 0.923 * 0.15, "expected mean ink ~0.923, got {ink:.4}");
}
