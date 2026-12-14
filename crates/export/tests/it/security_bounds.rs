//! Security regression guards for `reader-export` bounds (T14-001..T14-004).

use reader_core::{Backend, Bitmap, CancelToken, DocInfo, Document, OutlineItem, PageContent, Point, Quad, Rasterizer, RawGlyph, Rect, RenderRequest, Result, Size, Transform};
use reader_export::{Format, Options, Pass, TextMode, export, flow, layout};
use std::time::Instant;

struct SyntheticBackend {
    size: Size,
    content: PageContent,
}

impl Backend for SyntheticBackend {
    fn name(&self) -> &'static str {
        "synthetic-export-bounds"
    }
    fn page_count(&self) -> usize {
        1
    }
    fn page_size(&self, _page: usize) -> Result<Size> {
        Ok(self.size)
    }
    fn info(&self) -> DocInfo {
        DocInfo::default()
    }
    fn outline(&self) -> Vec<OutlineItem> {
        Vec::new()
    }
    fn content(&self, _page: usize) -> Result<PageContent> {
        Ok(self.content.clone())
    }
    fn content_styled(&self, _page: usize) -> Result<PageContent> {
        Ok(self.content.clone())
    }
    fn rasterizer(&self) -> &dyn Rasterizer {
        self
    }
}

impl Rasterizer for SyntheticBackend {
    fn render(&self, req: &RenderRequest, _cancel: &CancelToken) -> Result<Bitmap> {
        let (w, h) = ((64.0 * req.scale) as u32, (64.0 * req.scale) as u32);
        Ok(Bitmap { width: w.max(1), height: h.max(1), data: vec![255; (w.max(1) * h.max(1) * 4) as usize], page_to_pixel: Transform::scale(req.scale), truncated: false, provisional: false })
    }
}

fn glyph(text: &str, x0: f32, y0: f32, x1: f32, y1: f32, size: f32) -> RawGlyph {
    RawGlyph {
        text: text.into(),
        quad: Quad { points: [Point::new(x0, y0), Point::new(x1, y0), Point::new(x1, y1), Point::new(x0, y1)] },
        size,
        ..Default::default()
    }
}

/// T14-001: Lattice table detection must cap the derived grid cell count and stay fast on a dense
/// crossing rule mesh instead of allocating an `nr * nc` grid and running quadratic/cubic scans.
#[test]
fn t14_001_lattice_dense_crossing_grid_is_bounded() {
    // 600 horizontal x 600 vertical crossing rules = 360,000 cells (> 100,000 cap).
    // Without the fix, anchor + cells allocate ~14 MB and v_drawn/h_drawn scan ~600 rules per cell
    // (~4.3e8 float checks -> multi-second stall); with a 10k x 10k PDF it allocates ~4 GB.
    let n = 600usize;
    let span = (n as f32) * 4.0 + 10.0;
    let mut rules = Vec::with_capacity(n * 2);
    for i in 0..n {
        let pos = 10.0 + (i as f32) * 4.0;
        rules.push(Rect::new(10.0, pos, span, pos + 0.5));
        rules.push(Rect::new(pos, 10.0, pos + 0.5, span));
    }
    let content = PageContent {
        glyphs: vec![
            glyph("A", 11.0, 11.0, 13.0, 13.5, 8.0),
            glyph("B", 15.0, 15.0, 17.0, 17.5, 8.0),
        ],
        rules,
        ..Default::default()
    };
    let doc = Document::from_backend(Box::new(SyntheticBackend { size: Size { w: span + 20.0, h: span + 20.0 }, content }));
    let cancel = CancelToken::new();
    let t0 = Instant::now();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let elapsed = t0.elapsed();
    assert!(elapsed.as_secs_f64() < 0.5, "dense 600x600 crossing rule mesh took {elapsed:?}; lattice grid must be capped");
    // The oversized 360k-cell mesh is rejected as a lattice table; text still extracts.
    assert!(!f.blocks.iter().any(|b| matches!(b.block, reader_export::Block::Table { method: reader_export::TableMethod::Lattice, .. })), "oversized crossing mesh must not emit a lattice table");
}

/// T14-002: Hybrid table detection must reject extreme/non-finite coordinate spans instead of
/// sizing the coverage bitmap from unbounded coordinates.
#[test]
fn t14_002_hybrid_unbounded_coordinate_span_is_bounded() {
    // Two identical-endpoint horizontal rules spanning x in [0, 2e7] with two words on separate
    // lines at x=10 and x=2e7. Without the fix, columns() computes n = 4e7 and allocates ~360 MB
    // (at 1e9 it aborts with a 16 GB allocation).
    let far = 20_000_000.0f32;
    let content = PageContent {
        glyphs: vec![
            glyph("A", 10.0, 20.0, 18.0, 30.0, 10.0),
            glyph("B", far - 10.0, 20.0, far - 2.0, 30.0, 10.0),
            glyph("C", 10.0, 40.0, 18.0, 50.0, 10.0),
            glyph("D", far - 10.0, 40.0, far - 2.0, 50.0, 10.0),
        ],
        rules: vec![
            Rect::new(0.0, 10.0, far, 11.0),
            Rect::new(0.0, 60.0, far, 61.0),
        ],
        ..Default::default()
    };
    let doc = Document::from_backend(Box::new(SyntheticBackend { size: Size { w: 612.0, h: 792.0 }, content }));
    let cancel = CancelToken::new();
    let t0 = Instant::now();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let elapsed = t0.elapsed();
    assert!(elapsed.as_secs_f64() < 0.5, "hybrid table with wide coordinates took {elapsed:?}");
    assert!(!f.blocks.iter().any(|b| matches!(b.block, reader_export::Block::Table { method: reader_export::TableMethod::Hybrid, .. })), "unbounded-coordinate region must not build a hybrid coverage table");
}

/// T14-003: Export line-joining heuristics must bound quadratic scans over thousands of separate
/// digit-only lines and respect cancellation inside a single page.
#[test]
fn t14_003_many_digit_lines_avoid_quadratic_stall_and_honor_cancel() {
    // 8,000 independent single-digit lines at the same x with separated baselines.
    // Without the fix, both the footnote-mark scan and the piece-joining scan do ~6.4e7 checks
    // each (plus Pass::sample runs the page once and flow runs it again).
    let n = 8_000usize;
    let mut glyphs = Vec::with_capacity(n);
    for i in 0..n {
        let y = 10.0 + (i as f32) * 20.0;
        glyphs.push(glyph("1", 20.0, y, 26.0, y + 10.0, 10.0));
    }
    let content = PageContent { glyphs, ..Default::default() };
    let doc = Document::from_backend(Box::new(SyntheticBackend { size: Size { w: 612.0, h: (n as f32) * 20.0 + 40.0 }, content }));

    let cancel = CancelToken::new();
    let t0 = Instant::now();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let _f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let elapsed = t0.elapsed();
    assert!(elapsed.as_secs_f64() < 0.5, "8,000 separated digit lines took {elapsed:?}; line-joining must not run uncapped quadratic scans");

    // Pre-cancelled token must abort inside page::read immediately.
    let cancelled = CancelToken::new();
    cancelled.cancel();
    let err = flow(&doc, &[0], &pass, &cancelled).unwrap_err();
    assert_eq!(err.kind, reader_core::ErrorKind::Cancelled);
}

/// T14-004: Layout text export must clamp column padding so an extreme glyph x coordinate cannot
/// allocate a gigabyte string of spaces.
#[test]
fn t14_004_layout_text_clamps_extreme_column_padding() {
    let content = PageContent {
        glyphs: vec![
            glyph("A", 10.0, 20.0, 16.0, 30.0, 10.0),
            glyph("B", 5_000_000.0, 20.0, 5_000_006.0, 30.0, 10.0),
        ],
        ..Default::default()
    };
    let doc = Document::from_backend(Box::new(SyntheticBackend { size: Size { w: 612.0, h: 792.0 }, content }));
    let tp = doc.text_page(0).unwrap();
    let out = layout(&tp);
    assert!(out.len() < 16_384, "layout() padded to {} bytes from an extreme x coordinate", out.len());
    assert!(out.contains('A') && out.contains('B'), "both glyphs should remain present: {out:?}");

    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options { format: Format::Text, text_mode: TextMode::Layout, ..Default::default() }, None, &cancel, &mut buf).unwrap();
    assert!(buf.len() < 16_384, "export(TextMode::Layout) padded to {} bytes", buf.len());
}