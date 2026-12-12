//! H07: DOCX and XLSX binary exports propagate `failed_pages` into `Report`.

use reader_core::{Backend, Bitmap, CancelToken, DocInfo, Document, Error, ErrorKind, OutlineItem, PageContent, Rasterizer, RenderRequest, Result, Size, Transform};
use reader_export::{Format, Options};

struct PartialFailBackend;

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

impl Rasterizer for PartialFailBackend {
    fn render(&self, req: &RenderRequest, _cancel: &CancelToken) -> Result<Bitmap> {
        let (w, h) = ((64.0 * req.scale) as u32, (64.0 * req.scale) as u32);
        Ok(Bitmap { width: w.max(1), height: h.max(1), data: vec![255; (w.max(1) * h.max(1) * 4) as usize], page_to_pixel: Transform::scale(req.scale), truncated: false, provisional: false })
    }
}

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