use crate::Global;
use crate::input::Common;
use crate::out::{Fail, emit, par_stream, print_json, r2, rect, schema};
use schemars::JsonSchema;
use clap::{Args, ValueEnum};
use reader_core::{CancelToken, Document, ErrorKind, OcrCache, OcrEngine, OcrPage, OcrParams};
use serde::Serialize;

/// When `text` and `search` recognise text in images.
#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum OcrMode {
    /// Only the PDF's own text.
    Off,
    /// Also recognise scanned pages and large images that have no text.
    Auto,
    /// Recognise every selected page as an image (drops nothing the PDF already has).
    Force,
}

/// Recognition options shared by `ocr`, `text` and `search`.
#[derive(Args, Clone, Debug)]
pub struct OcrOpts {
    /// Language hints, BCP-47 (`en`, `de`, `ja`, `ar`); repeat or comma-separate. Default: automatic.
    #[arg(long, value_delimiter = ',')]
    pub lang: Vec<String>,
    /// Faster, less accurate recognition.
    #[arg(long)]
    pub fast: bool,
    /// Render resolution for recognition.
    #[arg(long, default_value_t = 300.0)]
    pub dpi: f32,
    /// PP-OCR model directory (default: $READER_OCR_MODELS or ~/.cache/reader-ocr/models).
    #[arg(long)]
    pub models: Option<std::path::PathBuf>,
    /// Force an engine: `vision` (Apple platforms), `windows` (Windows' own) or `paddle` (PP-OCR, needs models).
    #[arg(long)]
    pub engine: Option<String>,
    /// Recognise again instead of reading results the app or an earlier run stored (they are
    /// kept in the app's cache folder, keyed by the file's content, the engine and the settings).
    #[arg(long)]
    pub no_cache: bool,
}

impl OcrOpts {
    pub fn engine(&self) -> Result<OcrEngine, Fail> {
        if let Some(m) = &self.models {
            crate::confine::read(&m.to_string_lossy())?;
        }
        let installed = || std::env::var_os("READER_OCR_MODELS").is_none().then(installed_models).flatten();
        let models = self.models.clone().or_else(installed);
        Ok(OcrEngine::platform_default(models.as_deref(), self.lang.clone(), self.fast).map_err(Fail::from)?.with_engine(self.engine.clone()))
    }
}

/// The models the Windows installer adds when asked (`ocr-models` beside `bin`, where the CLI is).
fn installed_models() -> Option<std::path::PathBuf> {
    let dir = std::env::current_exe().ok()?.parent()?.parent()?.join("ocr-models");
    dir.is_dir().then_some(dir)
}

/// Recognise `pages` of `doc` (in parallel, up to four at a time) so its text includes OCR words.
pub fn prepare(doc: &Document, pages: &[usize], mode: OcrMode, opts: &OcrOpts) -> Result<Vec<Option<std::sync::Arc<OcrPage>>>, Fail> {
    if mode == OcrMode::Off {
        return Ok(vec![None; pages.len()]);
    }
    if let Some(m) = &opts.models {
        crate::confine::read(&m.to_string_lossy())?;
    }
    // Load the OCR engine on the first page that actually needs recognition: in Auto mode,
    // native-text pages have no ocr_regions and would otherwise pay PP-OCR model load (or fail
    // when models are absent), hash the file, write empty cache entries and evict cached text.
    let engine = std::sync::OnceLock::<Result<OcrEngine, Fail>>::new();
    let first_err = std::sync::OnceLock::<Fail>::new();
    let cancel = CancelToken::new();
    let fail_fast = |e: Fail| {
        first_err.get_or_init(|| e.clone());
        cancel.cancel();
        e
    };
    let get_engine = || engine.get_or_init(|| opts.engine()).as_ref().map_err(|e| fail_fast(e.clone()));
    let params = OcrParams { force: mode == OcrMode::Force, dpi: opts.dpi };
    // The desktop app's cache folder: its id is spelled in one place (AGENTS.md, "Naming").
    let cache = if opts.no_cache { None } else { OcrCache::default_dir(crate::brand::BUNDLE_ID).map(|d| OcrCache::new(d, OcrCache::DEFAULT_MAX_BYTES)) };
    let empty = std::sync::Arc::new(OcrPage::default());
    let mut out = Vec::with_capacity(pages.len());
    let mut err: Option<Fail> = None;
    par_stream(
        pages,
        4,
        |&p| {
            if let Some(e) = first_err.get() {
                return Err(e.clone());
            }
            if mode == OcrMode::Auto {
                if let Some(done) = doc.ocr_page(p) {
                    return Ok(Some(done));
                }
                if doc.ocr_regions(p)?.is_empty() {
                    return Ok(Some(empty.clone()));
                }
            }
            let engine = get_engine()?;
            doc.recognize_cached(p, engine, params, cache.as_ref(), &cancel).map(Some).map_err(|e| {
                if e.kind == ErrorKind::Cancelled
                    && let Some(first) = first_err.get()
                {
                    return first.clone();
                }
                fail_fast(Fail::from(e))
            })
        },
        |_, r| match r {
            Ok(page) => {
                out.push(page);
                true
            }
            Err(e) => {
                fail_fast(e.clone());
                err = Some(e);
                false
            }
        },
    );
    match err {
        Some(e) => Err(e),
        None => Ok(out),
    }
}

#[derive(Args, Debug)]
pub struct OcrArgs {
    #[command(flatten)]
    pub common: Common,
    #[command(flatten)]
    pub opts: OcrOpts,
    /// Recognise every selected page, even pages with their own text and no large images.
    #[arg(long)]
    pub force: bool,
}

#[derive(Serialize, JsonSchema)]
struct Word {
    text: String,
    quad: [[f32; 2]; 4],
    confidence: f32,
}

#[derive(Serialize, JsonSchema)]
struct Line {
    text: String,
    bbox: [f32; 4],
    block: u32,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    rtl: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    hyphenated: bool,
    words: Vec<Word>,
}

#[derive(Serialize, JsonSchema)]
struct Region {
    rect: [f32; 4],
    whole_page: bool,
}

#[derive(Serialize, JsonSchema)]
pub struct PageOcr {
    schema: String,
    file: String,
    page: usize,
    width: f32,
    height: f32,
    engine: String,
    ms: f32,
    regions: Vec<Region>,
    word_count: usize,
    text: String,
    lines: Vec<Line>,
}

fn plain(o: &OcrPage) -> String {
    let mut s = String::new();
    let mut prev: Option<(u32, bool)> = None;
    for l in &o.lines {
        match prev {
            Some((_, true)) => {
                if s.ends_with('-') {
                    s.pop();
                }
            }
            Some(_) => s.push('\n'),
            None => {}
        }
        s.push_str(&l.text());
        prev = Some((l.block, l.hyphenated));
    }
    s
}

pub fn run(a: &OcrArgs, g: &Global) -> Result<(), Fail> {
    a.common.each(g.json, |input| {
        let mode = if a.force { OcrMode::Force } else { OcrMode::Auto };
        let doc = input.doc_for_ocr(mode)?;
        let pages = a.common.pages(input)?;
        let results = prepare(&doc, &pages, mode, &a.opts)?;
        for (i, (&p, o)) in pages.iter().zip(results).enumerate() {
            let o = o.expect("auto or force");
            let size = doc.page_size(p)?;
            if g.json {
                let q = |q: &reader_core::Quad| q.points.map(|p| [r2(p.x), r2(p.y)]);
                print_json(&PageOcr {
                    schema: schema("ocr"),
                    file: input.name.clone(),
                    page: p + 1,
                    width: r2(size.w),
                    height: r2(size.h),
                    engine: o.engine.clone(),
                    ms: r2(o.ms),
                    regions: o.regions.iter().map(|g| Region { rect: rect(&g.rect), whole_page: g.whole_page }).collect(),
                    word_count: o.word_count(),
                    text: plain(&o),
                    lines: o
                        .lines
                        .iter()
                        .map(|l| Line {
                            text: l.text(),
                            bbox: rect(&l.bbox()),
                            block: l.block,
                            rtl: l.rtl,
                            hyphenated: l.hyphenated,
                            words: l.words.iter().map(|w| Word { text: w.text.clone(), quad: q(&w.quad), confidence: (w.confidence * 1000.0).round() / 1000.0 }).collect(),
                        })
                        .collect(),
                })?;
            } else {
                let mut s = if i > 0 { "\x0c".to_string() } else { String::new() };
                s.push_str(&plain(&o));
                s.push('\n');
                emit(s.as_bytes())?;
            }
        }
        Ok(())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scan_then_text_pdf(trailing_pages: usize) -> Vec<u8> {
        let mut objects: Vec<Vec<u8>> = Vec::new();
        // 1: Catalog, 2: Pages, 3: shared image XObject (1x1 black pixel drawn over 200x200)
        objects.push(b"<< /Type /Catalog /Pages 2 0 R >>".to_vec());
        let first_page_obj = 4usize;
        let kids: String = (0..=trailing_pages).map(|i| format!("{} 0 R", first_page_obj + i * 2)).collect::<Vec<_>>().join(" ");
        objects.push(format!("<< /Type /Pages /Kids [{kids}] /Count {} >>", trailing_pages + 1).into_bytes());
        let img = b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\x00\nendstream";
        objects.push(img.to_vec());
        // Page 0: full-page image, no text (triggers OCR in Auto mode).
        objects.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents {} 0 R /Resources << /XObject << /Im0 3 0 R >> >> >>", first_page_obj + 1).into_bytes());
        let draw = b"q 200 0 0 200 0 0 cm /Im0 Do Q";
        objects.push(format!("<< /Length {} >>\nstream\n{}\nendstream", draw.len(), std::str::from_utf8(draw).unwrap()).into_bytes());
        // Pages 1..=trailing_pages: native-text pages.
        let txt = b"BT /F1 12 Tf 20 100 Td (Hello native page) Tj ET";
        let txt_stream = format!("<< /Length {} >>\nstream\n{}\nendstream", txt.len(), std::str::from_utf8(txt).unwrap());
        for i in 1..=trailing_pages {
            let content_id = first_page_obj + i * 2 + 1;
            objects.push(
                format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents {content_id} 0 R /Resources << /Font << /F1 << /Type /Font /Subtype /Type1 /BaseFont /Helvetica >> >> >> >>")
                    .into_bytes(),
            );
            objects.push(txt_stream.as_bytes().to_vec());
        }
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        for (i, body) in objects.iter().enumerate() {
            offsets.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(body);
            out.extend_from_slice(b"\nendobj\n");
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objects.len() + 1).as_bytes());
        for o in offsets.iter().skip(1) {
            out.extend_from_slice(format!("{o:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objects.len() + 1).as_bytes());
        out
    }

    #[test]
    fn prepare_stops_interpreting_pages_after_engine_failure() {
        let dir = std::env::temp_dir().join(format!("reader-ocr-shortcircuit-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let doc = Document::from_bytes(scan_then_text_pdf(31), None).unwrap();
        let pages: Vec<usize> = (0..doc.page_count()).collect();
        let opts = OcrOpts { lang: Vec::new(), fast: false, dpi: 72.0, models: Some(dir.clone()), engine: Some("paddle".into()), no_cache: true };
        let err = prepare(&doc, &pages, OcrMode::Auto, &opts).unwrap_err();
        assert_eq!(err.exit, 6, "expected missing-engine exit 6, got {err:?}");
        // par_stream's window is 16 for 4 workers, so pages at and past index 16 are never
        // dispatched once page 0 fails.
        assert!(doc.ocr_regions_known(31).is_none(), "trailing pages must not be interpreted after engine failure");
        let _ = std::fs::remove_dir_all(&dir);
    }
}
