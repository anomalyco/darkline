//! Security regression guards for `reader-export` bounds (T14-001..T14-004).

use reader_core::{Backend, Bitmap, CancelToken, DocInfo, Document, OutlineItem, PageContent, Point, Quad, Rasterizer, RawGlyph, Rect, RenderRequest, Result, Size, Transform};
use reader_export::{Format, Options, Pass, TextMode, export, flow, layout};

struct SyntheticBackend {
    pages: usize,
    size: Size,
    content: PageContent,
}

impl Backend for SyntheticBackend {
    fn name(&self) -> &'static str {
        "synthetic-export-bounds"
    }
    fn page_count(&self) -> usize {
        self.pages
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
    let doc = Document::from_backend(Box::new(SyntheticBackend { pages: 1, size: Size { w: span + 20.0, h: span + 20.0 }, content }));
    let cancel = CancelToken::new();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let ops = pass.scan_ops() + f.scan_ops();
    // Deterministic work bound: crossing union-find is ~360k pairs per pass (<= 1M total),
    // whereas an uncapped anchor/cells scan does ~4.3e8 checks per pass.
    assert!(ops > 0 && ops < 1_000_000, "dense 600x600 crossing rule mesh ran {ops} scan ops; lattice grid must stay capped");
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
    let doc = Document::from_backend(Box::new(SyntheticBackend { pages: 1, size: Size { w: 612.0, h: 792.0 }, content }));
    let cancel = CancelToken::new();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let ops = pass.scan_ops() + f.scan_ops();
    // Deterministic work bound: rejected before allocating/scanning the 4e7-bin coverage bitmap.
    assert!(ops < 1_000, "hybrid table with wide coordinates ran {ops} scan ops");
    assert!(!f.blocks.iter().any(|b| matches!(b.block, reader_export::Block::Table { method: reader_export::TableMethod::Hybrid, .. })), "unbounded-coordinate region must not build a hybrid coverage table");
}

fn digit_lines_doc(pages: usize, lines_per_page: usize, paths: usize) -> Document {
    let mut glyphs = Vec::with_capacity(lines_per_page);
    for i in 0..lines_per_page {
        let y = 10.0 + (i as f32) * 20.0;
        glyphs.push(glyph("1", 20.0, y, 26.0, y + 10.0, 10.0));
    }
    let content = PageContent { glyphs, paths, ..Default::default() };
    Document::from_backend(Box::new(SyntheticBackend { pages, size: Size { w: 612.0, h: (lines_per_page as f32) * 20.0 + 40.0 }, content }))
}

/// T14-003: Export line-joining, axis-figure and furniture scans must stay O(N) over thousands of
/// separate digit-only lines and respect cancellation inside a single page.
#[test]
fn t14_003_many_digit_lines_avoid_quadratic_stall_and_honor_cancel() {
    let run = |pages: usize, n: usize, paths: usize| {
        let doc = digit_lines_doc(pages, n, paths);
        let cancel = CancelToken::new();
        let page_ids: Vec<usize> = (0..pages).collect();
        let pass = Pass::sample(&doc, &cancel).unwrap();
        let f = flow(&doc, &page_ids, &pass, &cancel).unwrap();
        (doc, pass, f)
    };

    // Single page: scaling 4x (2,000 -> 8,000 lines) must scale ~linearly (~4x), not quadratically
    // (~16x) and must never trip the per-page 500k work cap (which exceeds 64 ops/line at n=2,000).
    let (n_small, n_large) = (2_000usize, 8_000usize);
    let (_, pass_s, f_s) = run(1, n_small, 0);
    let (doc_l, pass_l, f_l) = run(1, n_large, 0);
    let ops_s = pass_s.scan_ops() + f_s.scan_ops();
    let ops_l = pass_l.scan_ops() + f_l.scan_ops();
    assert!(ops_s > 0 && ops_s <= n_small * 64, "1p {n_small} digit lines ran {ops_s} scan ops (expected linear <= {})", n_small * 64);
    assert!(ops_l <= n_large * 64, "1p {n_large} digit lines ran {ops_l} scan ops (expected linear <= {})", n_large * 64);
    assert!(ops_l <= ops_s * 6, "1p 4x growth ({n_small} -> {n_large}) scaled {:.2}x ({ops_s} -> {ops_l}); expected linear ~4x, not quadratic ~16x", ops_l as f64 / ops_s as f64);
    assert!(f_l.blocks.len() > n_large / 2, "separated digit lines must remain extracted (got {} blocks)", f_l.blocks.len());

    // Vector paths present (exercises page::axis_figures numeric run grouping).
    let (_, pass_ps, f_ps) = run(1, 1_000, 1);
    let (_, pass_pl, f_pl) = run(1, 4_000, 1);
    let ops_ps = pass_ps.scan_ops() + f_ps.scan_ops();
    let ops_pl = pass_pl.scan_ops() + f_pl.scan_ops();
    assert!(ops_ps > 0 && ops_ps <= 1_000 * 64, "paths=1 1k lines ran {ops_ps} scan ops");
    assert!(ops_pl <= 4_000 * 64 && ops_pl <= ops_ps * 6, "paths=1 4x growth scaled {:.2}x ({ops_ps} -> {ops_pl})", ops_pl as f64 / ops_ps as f64);

    // Multi-page (3 pages >= furniture `need` threshold): exercises indexed furniture/shapes queries.
    let (_, pass_ms, f_ms) = run(3, 500, 0);
    let (_, pass_ml, f_ml) = run(3, 2_000, 0);
    let ops_ms = pass_ms.scan_ops() + f_ms.scan_ops();
    let ops_ml = pass_ml.scan_ops() + f_ml.scan_ops();
    assert!(ops_ms > 0 && ops_ms <= 3 * 500 * 96, "3p 500 lines/page ran {ops_ms} scan ops");
    assert!(ops_ml <= 3 * 2_000 * 96 && ops_ml <= ops_ms * 6, "3p 4x growth scaled {:.2}x ({ops_ms} -> {ops_ml})", ops_ml as f64 / ops_ms as f64);

    // Pre-cancelled token must abort both Pass::sample and flow immediately.
    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert_eq!(Pass::sample(&doc_l, &cancelled).err().map(|e| e.kind), Some(reader_core::ErrorKind::Cancelled));
    assert_eq!(flow(&doc_l, &[0], &pass_l, &cancelled).unwrap_err().kind, reader_core::ErrorKind::Cancelled);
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
    let doc = Document::from_backend(Box::new(SyntheticBackend { pages: 1, size: Size { w: 612.0, h: 792.0 }, content }));
    let tp = doc.text_page(0).unwrap();
    let out = layout(&tp);
    assert!(out.len() < 16_384, "layout() padded to {} bytes from an extreme x coordinate", out.len());
    assert!(out.contains('A') && out.contains('B'), "both glyphs should remain present: {out:?}");

    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options { format: Format::Text, text_mode: TextMode::Layout, ..Default::default() }, None, &cancel, &mut buf).unwrap();
    assert!(buf.len() < 16_384, "export(TextMode::Layout) padded to {} bytes", buf.len());
}

fn ruled_hybrid_doc(rows: usize) -> Document {
    let pitch = 14.0_f32;
    let mut rules = Vec::with_capacity(rows + 1);
    let mut glyphs = Vec::with_capacity(rows * 4);
    for r in 0..=rows {
        let y = 20.0 + pitch * r as f32;
        rules.push(Rect::new(40.0, y, 520.0, y + 0.5));
        if r < rows {
            let gy = y + 2.0;
            let label = if r == 0 { "Item".to_string() } else { format!("Row{r}") };
            let c1 = if r == 0 { "2024".to_string() } else { format!("{}", r * 10 + 1) };
            let c2 = if r == 0 { "2023".to_string() } else { format!("{}", r * 10 + 2) };
            let c3 = if r == 0 { "Total".to_string() } else { format!("{}", r * 20 + 3) };
            glyphs.push(glyph(&label, 44.0, gy, 96.0, gy + 8.0, 8.0));
            glyphs.push(glyph(&c1, 220.0, gy, 250.0, gy + 8.0, 8.0));
            glyphs.push(glyph(&c2, 340.0, gy, 370.0, gy + 8.0, 8.0));
            glyphs.push(glyph(&c3, 460.0, gy, 495.0, gy + 8.0, 8.0));
        }
    }
    let content = PageContent { glyphs, rules, ..Default::default() };
    Document::from_backend(Box::new(SyntheticBackend {
        pages: 1,
        size: Size { w: 612.0, h: 40.0 + pitch * (rows + 1) as f32 },
        content,
    }))
}

/// Evenly spaced multi-rule hybrid tables must scale linearly in scan_ops rather than rescanning
/// all prior rows at every rule, and must honor cancellation.
#[test]
fn t14_005_hybrid_many_rules_stay_linear_and_honor_cancel() {
    let run = |rows: usize| {
        let doc = ruled_hybrid_doc(rows);
        let cancel = CancelToken::new();
        let pass = Pass::sample(&doc, &cancel).unwrap();
        let f = flow(&doc, &[0], &pass, &cancel).unwrap();
        (doc, pass, f)
    };
    let (_, pass_s, f_s) = run(100);
    let (doc_l, pass_l, f_l) = run(400);
    let ops_s = pass_s.scan_ops() + f_s.scan_ops();
    let ops_l = pass_l.scan_ops() + f_l.scan_ops();
    assert!(ops_s > 0, "expected non-zero scan ops");
    assert!(
        ops_l <= ops_s * 6,
        "4x ruled hybrid rows (100 -> 400) scaled {:.2}x ({ops_s} -> {ops_l}); expected linear ~4x, not quadratic ~16x",
        ops_l as f64 / ops_s as f64
    );
    let table_rows = f_l.blocks.iter().find_map(|b| match &b.block {
        reader_export::Block::Table { rows, method: reader_export::TableMethod::Hybrid, .. } => Some(rows.len()),
        _ => None,
    });
    assert_eq!(table_rows, Some(400), "all 400 hybrid rows must be preserved");

    let cancelled = CancelToken::new();
    cancelled.cancel();
    assert_eq!(flow(&doc_l, &[0], &pass_l, &cancelled).unwrap_err().kind, reader_core::ErrorKind::Cancelled);
}

fn blanks_doc(size: Size, content: PageContent) -> Document {
    Document::from_backend(Box::new(SyntheticBackend { pages: 1, size, content }))
}

/// `blanks` rejects non-finite and non-positive page sizes instead of feeding them to the ruler
/// and answer geometry.
#[test]
fn blanks_rejects_non_finite_and_non_positive_page_sizes() {
    let content = PageContent {
        glyphs: vec![glyph("☐", 100.0, 100.0, 110.0, 110.0, 10.0)],
        ..Default::default()
    };
    for size in [
        Size { w: f32::NAN, h: 792.0 },
        Size { w: 0.0, h: 792.0 },
        Size { w: -10.0, h: 792.0 },
        Size { w: f32::INFINITY, h: 792.0 },
        Size { w: 612.0, h: f32::NAN },
        Size { w: 612.0, h: 0.0 },
        Size { w: 612.0, h: -10.0 },
        Size { w: 612.0, h: f32::INFINITY },
    ] {
        let doc = blanks_doc(size, content.clone());
        let cancel = CancelToken::new();
        let got = reader_export::blanks(&doc, 0, &cancel).unwrap_or_else(|e| panic!("size {size:?}: {e}"));
        assert!(got.is_empty(), "size {size:?} produced {} blanks: {got:?}", got.len());
    }
}

/// A continuous run of alternating letters and box glyphs is one word with far more characters
/// than a form page holds: `blanks` must bound it by the page's character count, not its word
/// count, and return no boxes.
#[test]
fn blanks_bounds_a_single_dense_box_glyph_run() {
    let pairs = 50_000usize;
    let mut glyphs = Vec::with_capacity(pairs * 2);
    let mut x = 10.0f32;
    for _ in 0..pairs {
        glyphs.push(glyph("a", x, 20.0, x + 5.0, 30.0, 10.0));
        glyphs.push(glyph("☐", x + 5.0, 20.0, x + 10.0, 30.0, 10.0));
        x += 10.0;
    }
    let content = PageContent { glyphs, ..Default::default() };
    let doc = blanks_doc(Size { w: x + 20.0, h: 100.0 }, content);
    let tp = doc.styled_page(0).unwrap().0;
    assert!(tp.words.len() <= 20_001, "the run must not already be rejected by its word count: {} words", tp.words.len());
    assert!(tp.chars.len() >= pairs * 2, "the run reached only {} characters", tp.chars.len());
    let got = reader_export::blanks(&doc, 0, &CancelToken::new()).unwrap();
    assert!(got.is_empty(), "a dense box-glyph run produced {} blanks", got.len());
}

/// Box glyphs too small to be a tick, and glyphs with non-finite geometry, are not check boxes; a
/// normal 10 pt box glyph still is.
#[test]
fn blanks_filters_tiny_and_non_finite_box_glyphs() {
    let tiny = PageContent {
        glyphs: vec![glyph("☐", 100.0, 100.0, 100.005, 100.005, 0.005), glyph("☐", 200.0, 100.0, 210.0, 110.0, 10.0)],
        ..Default::default()
    };
    let huge = PageContent {
        glyphs: vec![
            glyph("☐", 200.0, 400.0, 210.0, 410.0, 10.0),
            glyph("☐", 300.0, 100.0, f32::INFINITY, 110.0, 10.0),
        ],
        ..Default::default()
    };
    let nan = PageContent {
        glyphs: vec![
            glyph("☐", 200.0, 400.0, 210.0, 410.0, 10.0),
            RawGlyph {
                text: "☐".into(),
                quad: Quad { points: [Point::new(f32::NAN, 200.0), Point::new(310.0, 200.0), Point::new(310.0, 210.0), Point::new(f32::NAN, 210.0)] },
                size: 10.0,
                ..Default::default()
            },
        ],
        ..Default::default()
    };
    for (what, content, normal) in [("tiny", tiny, (200.0, 100.0)), ("infinite", huge, (200.0, 400.0)), ("NaN", nan, (200.0, 400.0))] {
        let doc = blanks_doc(Size { w: 612.0, h: 792.0 }, content);
        let got = reader_export::blanks(&doc, 0, &CancelToken::new()).unwrap();
        assert_eq!(got.len(), 1, "{what}: only the normal tick belongs: {got:?}");
        assert_eq!(got[0].kind, reader_export::BlankKind::Checkbox);
        assert!((got[0].rect.x0 - normal.0).abs() < 0.5 && (got[0].rect.y0 - normal.1).abs() < 0.5, "{what}: {:?}", got[0].rect);
    }
}

/// Duplicate collinear rule segments covering a fifth of a box's top must not add up past 100%
/// and close a box that isn't drawn.
#[test]
fn blanks_does_not_sum_overlapping_rules_into_a_closed_box() {
    let mut rules = vec![
        Rect::new(100.0, 200.0, 200.0, 201.0),
        Rect::new(100.0, 100.0, 101.0, 200.0),
        Rect::new(200.0, 100.0, 201.0, 200.0),
    ];
    for _ in 0..10 {
        rules.push(Rect::new(100.0, 100.0, 120.0, 101.0));
    }
    let doc = blanks_doc(Size { w: 612.0, h: 792.0 }, PageContent { rules, ..Default::default() });
    let got = reader_export::blanks(&doc, 0, &CancelToken::new()).unwrap();
    let area = |a: &Rect, b: &Rect| (a.x1.min(b.x1) - a.x0.max(b.x0)).max(0.0) * (a.y1.min(b.y1) - a.y0.max(b.y0)).max(0.0);
    let box_rect = Rect::new(100.0, 100.0, 200.0, 200.0);
    assert!(!got.iter().any(|b| area(&b.rect, &box_rect) > 0.3 * box_rect.area()), "duplicate short rules fabricated a box: {got:?}");
}

/// A right-to-left page is mirrored to find its labels and then reported at the left-to-right
/// coordinates, with Arabic labels, punctuation and boxes intact.
#[test]
fn blanks_finds_rtl_blanks_at_their_unmirrored_coordinates() {
    let content = PageContent {
        glyphs: vec![
            glyph("الاسم:", 500.0, 40.0, 580.0, 54.0, 12.0),
            glyph("________", 400.0, 40.0, 480.0, 54.0, 12.0),
            glyph("نعم", 460.0, 80.0, 500.0, 94.0, 12.0),
            glyph("☐", 520.0, 80.0, 532.0, 94.0, 12.0),
            glyph("هل توافق؟", 420.0, 120.0, 560.0, 136.0, 12.0),
            glyph("هل توافق؟", 100.0, 170.0, 230.0, 186.0, 12.0),
        ],
        rules: vec![
            Rect::new(300.0, 114.0, 390.0, 115.0),
            Rect::new(300.0, 135.0, 390.0, 136.0),
            Rect::new(300.0, 114.0, 301.0, 136.0),
            Rect::new(389.0, 114.0, 390.0, 136.0),
            Rect::new(100.0, 190.0, 400.0, 191.0),
        ],
        ..Default::default()
    };
    let doc = blanks_doc(Size { w: 612.0, h: 792.0 }, content);
    let got = reader_export::blanks(&doc, 0, &CancelToken::new()).unwrap();

    let run = got.iter().find(|b| b.kind == reader_export::BlankKind::Text && (b.rect.x0 - 400.0).abs() < 2.0).unwrap_or_else(|| panic!("no unwrapped underscore blank: {got:?}"));
    assert!((run.rect.x1 - 480.0).abs() < 2.0, "{:?}", run.rect);
    assert_eq!(run.label, "الاسم", "{run:?}");

    let tick = got.iter().find(|b| b.kind == reader_export::BlankKind::Checkbox).unwrap_or_else(|| panic!("no checkbox: {got:?}"));
    assert!((tick.rect.x0 - 520.0).abs() < 2.0 && (tick.rect.x1 - 532.0).abs() < 2.0, "{:?}", tick.rect);
    assert_eq!(tick.label, "نعم", "{tick:?}");

    let cell = got.iter().find(|b| b.kind == reader_export::BlankKind::Text && (b.rect.x0 - 301.0).abs() < 2.0 && (b.rect.y0 - 115.0).abs() < 2.0).unwrap_or_else(|| panic!("no box blank: {got:?}"));
    assert!(cell.label.contains("توافق"), "{cell:?}");

    let line = got.iter().find(|b| b.kind == reader_export::BlankKind::Text && (b.rect.x0 - 232.0).abs() < 2.0 && (b.rect.y0 - 176.0).abs() < 3.0).unwrap_or_else(|| panic!("Arabic question mark did not keep its rule blank: {got:?}"));
    assert!((line.rect.x1 - 400.0).abs() < 2.0, "{:?}", line.rect);
}

/// A pre-cancelled token stops `blanks` before it reads the page.
#[test]
fn blanks_honors_a_pre_cancelled_token() {
    let content = PageContent { glyphs: vec![glyph("☐", 100.0, 100.0, 110.0, 110.0, 10.0)], ..Default::default() };
    let doc = blanks_doc(Size { w: 612.0, h: 792.0 }, content);
    let cancel = CancelToken::new();
    cancel.cancel();
    assert_eq!(reader_export::blanks(&doc, 0, &cancel).unwrap_err().kind, reader_core::ErrorKind::Cancelled);
}

/// A box glyph drawn over a rule stays a check box; the rule's blank must not replace it.
#[test]
fn blanks_keeps_a_glyph_tick_that_overlaps_a_rule() {
    let content = PageContent {
        glyphs: vec![
            glyph("Yes", 44.0, 98.0, 78.0, 110.0, 12.0),
            glyph("☐", 100.0, 100.0, 112.0, 112.0, 12.0),
        ],
        rules: vec![Rect::new(80.0, 110.0, 200.0, 111.0)],
        ..Default::default()
    };
    let doc = blanks_doc(Size { w: 612.0, h: 792.0 }, content);
    let got = reader_export::blanks(&doc, 0, &CancelToken::new()).unwrap();
    let tick = got.iter().find(|b| b.kind == reader_export::BlankKind::Checkbox).unwrap_or_else(|| panic!("the glyph tick was dropped for the line: {got:?}"));
    assert!((tick.rect.x0 - 100.0).abs() < 2.0 && (tick.rect.y0 - 100.0).abs() < 2.0, "{:?}", tick.rect);
}
