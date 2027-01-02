//! H07: DOCX and XLSX binary exports propagate `failed_pages` into `Report`. Plain text
//! page reading keeps its output and errors deterministic across thread counts and formats.

use reader_core::{Backend, Bitmap, CancelToken, DocInfo, Document, Error, ErrorKind, OutlineItem, PageContent, Point, Quad, Rasterizer, RawGlyph, RenderRequest, Result, Size, Transform};
use reader_export::{Format, Options, TextMode};

#[cfg(any(feature = "docx", feature = "xlsx"))]
struct PartialFailBackend;

#[cfg(any(feature = "docx", feature = "xlsx"))]
impl Backend for PartialFailBackend {
    fn name(&self) -> &'static str {
        "partial-fail"
    }
    fn page_count(&self) -> usize {
        2
    }
    fn page_size(&self, page: usize) -> Result<Size> {
        if page == 1 {
            return Err(Error::new(ErrorKind::Unsupported, "synthetic page 2 failure"));
        }
        Ok(Size { w: 612.0, h: 792.0 })
    }
    fn info(&self) -> DocInfo {
        DocInfo::default()
    }
    fn outline(&self) -> Vec<OutlineItem> {
        Vec::new()
    }
    fn content(&self, page: usize) -> Result<PageContent> {
        if page == 1 {
            return Err(Error::new(ErrorKind::Unsupported, "synthetic page 2 failure"));
        }
        Ok(PageContent::default())
    }
    fn rasterizer(&self) -> &dyn Rasterizer {
        self
    }
}

#[cfg(any(feature = "docx", feature = "xlsx"))]
impl Rasterizer for PartialFailBackend {
    fn render(&self, req: &RenderRequest, _cancel: &CancelToken) -> Result<Bitmap> {
        let (w, h) = ((64.0 * req.scale) as u32, (64.0 * req.scale) as u32);
        Ok(Bitmap { width: w.max(1), height: h.max(1), data: vec![255; (w.max(1) * h.max(1) * 4) as usize], page_to_pixel: Transform::scale(req.scale), truncated: false, provisional: false })
    }
}

#[cfg(any(feature = "docx", feature = "xlsx"))]
#[test]
fn docx_and_xlsx_exports_propagate_failed_pages() {
    let doc = Document::from_backend(Box::new(PartialFailBackend));
    let cancel = CancelToken::new();

    #[cfg(feature = "docx")]
    {
        let mut out = Vec::new();
        let report = reader_export::export(&doc, &[0, 1], &Options { format: Format::Docx, ..Default::default() }, None, &cancel, &mut out).unwrap();
        assert_eq!(report.failed_pages, vec![2], "DOCX export must report failed page 2");
        assert!(!out.is_empty());
    }

    #[cfg(feature = "xlsx")]
    {
        let mut out = Vec::new();
        let report = reader_export::export(&doc, &[0, 1], &Options { format: Format::Xlsx, ..Default::default() }, None, &cancel, &mut out).unwrap();
        assert_eq!(report.failed_pages, vec![2], "XLSX export must report failed page 2");
        assert!(!out.is_empty());
    }
}

struct PagesBackend {
    pages: usize,
    cancel_on: Option<(usize, CancelToken)>,
}

impl PagesBackend {
    fn new(pages: usize) -> Self {
        Self { pages, cancel_on: None }
    }
}

impl Backend for PagesBackend {
    fn name(&self) -> &'static str {
        "synthetic-export-pages"
    }
    fn page_count(&self) -> usize {
        self.pages
    }
    fn page_size(&self, page: usize) -> Result<Size> {
        if page >= self.pages {
            return Err(Error::page(page, self.pages));
        }
        Ok(Size { w: 612.0, h: 792.0 })
    }
    fn info(&self) -> DocInfo {
        DocInfo::default()
    }
    fn outline(&self) -> Vec<OutlineItem> {
        Vec::new()
    }
    fn content(&self, page: usize) -> Result<PageContent> {
        if page >= self.pages {
            return Err(Error::page(page, self.pages));
        }
        if let Some((at, token)) = &self.cancel_on
            && page == *at
        {
            token.cancel();
        }
        if page == 3 && self.pages > 4 {
            return Ok(PageContent::default());
        }
        let glyphs = vec![
            glyph(&format!("Page {} heading", page + 1), 72.0, 700.0, 260.0, 714.0, 12.0),
            glyph(&format!("Body line {} of the page", page + 1), 72.0 + (page % 4) as f32 * 18.0, 680.0, 320.0, 692.0, 10.0),
            glyph("closing words here", 72.0, 660.0, 240.0, 672.0, 10.0),
        ];
        Ok(PageContent { glyphs, ..Default::default() })
    }
    fn rasterizer(&self) -> &dyn Rasterizer {
        self
    }
}

impl Rasterizer for PagesBackend {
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

fn export_text(doc: &Document, pages: &[usize], mode: TextMode, page_breaks: bool, threads: usize, cancel: &CancelToken) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    reader_export::export(doc, pages, &Options { format: Format::Text, text_mode: mode, page_breaks, threads, ..Default::default() }, None, cancel, &mut out)?;
    Ok(out)
}

fn expected_text(doc: &Document, pages: &[usize], mode: TextMode, page_breaks: bool, cancel: &CancelToken) -> String {
    let sep = if page_breaks { "\n\x0c" } else { "\n\n" };
    let page_texts: Vec<String> = pages
        .iter()
        .map(|&p| {
            let mut s = String::from_utf8(export_text(doc, &[p], mode, page_breaks, 1, cancel).unwrap()).unwrap();
            assert!(s.ends_with('\n'), "single-page export must end with a newline");
            s.pop();
            s
        })
        .collect();
    let mut out = page_texts.join(sep);
    out.push('\n');
    out
}

#[test]
fn plain_text_threads_are_deterministic_and_keep_page_separators() {
    let doc = Document::from_backend(Box::new(PagesBackend::new(6)));
    let cancel = CancelToken::new();
    let all = [0usize, 1, 2, 3, 4, 5];
    for mode in [TextMode::Lines, TextMode::Layout] {
        for page_breaks in [false, true] {
            let one = export_text(&doc, &all, mode, page_breaks, 1, &cancel).unwrap();
            let four = export_text(&doc, &all, mode, page_breaks, 4, &cancel).unwrap();
            assert_eq!(four, one, "threads changed {mode:?} output with page_breaks={page_breaks}");
            let expected = expected_text(&doc, &all, mode, page_breaks, &cancel);
            let sep = if page_breaks { "\n\x0c" } else { "\n\n" };
            assert_eq!(String::from_utf8(one).unwrap(), expected, "page order or separator wrong for {mode:?} page_breaks={page_breaks}");
            let page_texts: Vec<String> = expected.strip_suffix('\n').unwrap().split(sep).map(str::to_owned).collect();
            assert_eq!(page_texts.len(), all.len(), "one piece per page at the exact separator");
            assert!(page_texts[3].is_empty(), "fixture page 4 must be empty");
            assert!(page_texts.iter().enumerate().all(|(i, t)| i == 3 || !t.is_empty()), "other fixture pages must have text");
            assert_eq!(expected.matches(sep).count(), all.len() - 1, "exact separator between every page");
        }
    }
}

#[test]
fn plain_text_order_matches_requested_pages_across_threads() {
    let doc = Document::from_backend(Box::new(PagesBackend::new(6)));
    let cancel = CancelToken::new();
    let cases: [&[usize]; 3] = [&[], &[1, 1, 0, 1], &[3, 0, 2, 1]];
    for pages in cases {
        for mode in [TextMode::Lines, TextMode::Layout] {
            let one = export_text(&doc, pages, mode, false, 1, &cancel).unwrap();
            let four = export_text(&doc, pages, mode, false, 4, &cancel).unwrap();
            assert_eq!(four, one, "threads changed output for pages {pages:?} in {mode:?}");
            assert_eq!(String::from_utf8(four).unwrap(), expected_text(&doc, pages, mode, false, &cancel), "page selection/order wrong for pages {pages:?} in {mode:?}");
        }
    }
    assert_eq!(export_text(&doc, &[], TextMode::Lines, false, 4, &cancel).unwrap(), &b"\n"[..]);
}

#[test]
fn cancelled_export_with_failing_page_is_cancelled() {
    let doc = Document::from_backend(Box::new(PagesBackend::new(6)));
    let cancel = CancelToken::new();
    cancel.cancel();
    for threads in [1usize, 4] {
        let err = export_text(&doc, &[999, 0, 1, 2], TextMode::Lines, false, threads, &cancel).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled, "pre-cancelled export with failing page (threads={threads})");
    }
    for threads in [1usize, 4] {
        let cancel = CancelToken::new();
        let doc = Document::from_backend(Box::new(PagesBackend { pages: 6, cancel_on: Some((0, cancel.clone())) }));
        let err = export_text(&doc, &[0, 999, 1], TextMode::Layout, false, threads, &cancel).unwrap_err();
        assert_eq!(err.kind, ErrorKind::Cancelled, "export cancelled during page 0 (threads={threads})");
    }
}

#[test]
fn plain_text_reports_lowest_index_page_error_deterministically() {
    let doc = Document::from_backend(Box::new(PagesBackend::new(5)));
    let cancel = CancelToken::new();
    for (pages, want_page) in [(&[0usize, 50, 99, 1][..], 50usize), (&[0, 99, 50, 1][..], 99usize)] {
        let one = export_text(&doc, pages, TextMode::Lines, false, 1, &cancel).unwrap_err();
        assert_eq!(one.kind, ErrorKind::PageOutOfRange);
        assert_eq!(one, Error::page(want_page, 5), "serial export must report the first failing entry in page order");
        for _ in 0..8 {
            let four = export_text(&doc, pages, TextMode::Lines, false, 4, &cancel).unwrap_err();
            assert_eq!(four, one, "threads=4 must report the same lowest-index failure for pages {pages:?}");
        }
    }
}

struct TaggedCancelBackend {
    pages: usize,
    heading_calls: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

impl Backend for TaggedCancelBackend {
    fn name(&self) -> &'static str {
        "tagged-cancel"
    }
    fn page_count(&self) -> usize {
        self.pages
    }
    fn page_size(&self, _page: usize) -> Result<Size> {
        Ok(Size { w: 612.0, h: 792.0 })
    }
    fn info(&self) -> DocInfo {
        DocInfo::default()
    }
    fn outline(&self) -> Vec<OutlineItem> {
        Vec::new()
    }
    fn page_headings(&self, page: usize) -> Vec<reader_core::StructHeading> {
        self.heading_calls.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        vec![reader_core::StructHeading { level: 1, page: Some(page), mcids: vec![page as i32], text: Some(format!("Heading {}", page + 1)) }]
    }
    fn content(&self, page: usize) -> Result<PageContent> {
        let glyphs = vec![
            glyph(&format!("Section {} title", page + 1), 72.0, 700.0, 260.0, 714.0, 14.0),
            glyph(&format!("Body sentence for page {} with stable words.", page + 1), 72.0, 660.0, 420.0, 672.0, 10.0),
        ];
        Ok(PageContent { glyphs, ..Default::default() })
    }
    fn rasterizer(&self) -> &dyn Rasterizer {
        self
    }
}

impl Rasterizer for TaggedCancelBackend {
    fn render(&self, req: &RenderRequest, _cancel: &CancelToken) -> Result<Bitmap> {
        let (w, h) = ((64.0 * req.scale) as u32, (64.0 * req.scale) as u32);
        Ok(Bitmap { width: w.max(1), height: h.max(1), data: vec![255; (w.max(1) * h.max(1) * 4) as usize], page_to_pixel: Transform::scale(req.scale), truncated: false, provisional: false })
    }
}

#[test]
fn precancelled_convert_does_not_scan_tagged_headings() {
    let calls = std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let doc = Document::from_backend(Box::new(TaggedCancelBackend { pages: 40, heading_calls: calls.clone() }));
    let pages: Vec<usize> = (0..40).collect();
    let cancel = CancelToken::new();
    cancel.cancel();
    let err = reader_export::convert(&doc, &pages, &Options::default(), None, &cancel).unwrap_err();
    assert_eq!(err.kind, ErrorKind::Cancelled);
    assert_eq!(calls.load(std::sync::atomic::Ordering::Relaxed), 0, "pre-cancelled convert must not call page_headings");
}

#[test]
fn parallel_markdown_and_text_match_serial_above_sample_threshold() {
    let doc = Document::from_backend(Box::new(PagesBackend::new(28)));
    let pages: Vec<usize> = (0..28).collect();
    let cancel = CancelToken::new();
    for (format, text_mode) in [(Format::Markdown, TextMode::Paragraphs), (Format::Text, TextMode::Paragraphs)] {
        let mut serial = Vec::new();
        let r1 = reader_export::export(&doc, &pages, &Options { format, text_mode, page_markers: true, threads: 1, ..Default::default() }, None, &cancel, &mut serial).unwrap();
        for threads in [2usize, 4, 8, 0] {
            let mut par = Vec::new();
            let rn = reader_export::export(&doc, &pages, &Options { format, text_mode, page_markers: true, threads, ..Default::default() }, None, &cancel, &mut par).unwrap();
            assert_eq!(par, serial, "parallel export diverged for format={format:?} threads={threads}");
            assert_eq!(rn.furniture_lines, r1.furniture_lines);
            assert_eq!(rn.heading_source, r1.heading_source);
            assert_eq!(rn.pages, r1.pages);
            assert_eq!(rn.blocks.headings, r1.blocks.headings);
            assert_eq!(rn.blocks.paragraphs, r1.blocks.paragraphs);
            assert_eq!(rn.blocks.footnotes, r1.blocks.footnotes);
        }
    }
}
