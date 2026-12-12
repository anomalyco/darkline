use crate::Global;
use crate::input::Common;
use crate::out::{Fail, emit, par_map, print_json, r2, rect, schema};
use schemars::JsonSchema;
use clap::{Args, ValueEnum};
use reader_core::{CancelToken, Document, OcrCache, OcrEngine, OcrPage, OcrParams};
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
    let engine = opts.engine()?;
    let params = OcrParams { force: mode == OcrMode::Force, dpi: opts.dpi };
    // The desktop app's cache folder: its id is spelled in one place (AGENTS.md, "Naming").
    let cache = if opts.no_cache { None } else { OcrCache::default_dir(crate::brand::BUNDLE_ID).map(|d| OcrCache::new(d, OcrCache::DEFAULT_MAX_BYTES)) };
    par_map(pages, 4, |&p| doc.recognize_cached(p, &engine, params, cache.as_ref(), &CancelToken::new()).map(Some).map_err(Fail::from))
        .into_iter()
        .collect()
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
