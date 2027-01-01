//! Text: plain, layout-preserving, Markdown (headings, lists, paragraphs, tables as best effort),
//! JSON and hOCR; words and characters with boxes.

use crate::Global;
use crate::input::Common;
use crate::out::{Fail, emit, line, par_stream, print_json, quad, r2, rect, schema};
use clap::{Args, ValueEnum};
use reader_core::{HiddenBy, Rect, TextPage, TextSource};
use reader_export::layout;
use schemars::JsonSchema;
use serde::Serialize;
use std::sync::Arc;

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum Format {
    /// Text in reading order, broken words joined; pages separated by a form feed.
    Plain,
    /// Markdown through the export pipeline (`export --to md`), with `<!-- page N -->` before each page.
    Markdown,
    /// JSON Lines, one `reader.text/1` record per page (same as --json).
    Json,
    /// hOCR (HTML with line and word boxes, in points).
    Hocr,
}

#[derive(Clone, Copy, ValueEnum, PartialEq, Debug)]
pub enum Detail {
    /// Just the text.
    Plain,
    /// Lines with bounding boxes.
    Lines,
    /// Lines and words with bounding boxes and quads.
    Words,
}

#[derive(Args, Debug)]
pub struct TextArgs {
    #[command(flatten)]
    pub common: Common,
    /// Output format (`--json` is the same as `--format json`).
    #[arg(long, short = 'f', value_enum, default_value_t = Format::Plain)]
    pub format: Format,
    /// Keep the page's layout: columns and indentation by spaces, vertical gaps by blank lines.
    #[arg(long)]
    pub layout: bool,
    /// How much geometry JSON includes.
    #[arg(long, value_enum, default_value_t = Detail::Plain)]
    pub detail: Detail,
    /// Recognise text in scanned pages and images: `off`, `auto` (pages and images without
    /// text) or `force` (every page).
    #[arg(long, value_enum, default_value_t = crate::cmd::ocr::OcrMode::Off)]
    pub ocr: crate::cmd::ocr::OcrMode,
    #[command(flatten)]
    pub ocr_opts: crate::cmd::ocr::OcrOpts,
}

#[derive(Serialize, JsonSchema)]
struct Word {
    text: String,
    bbox: [f32; 4],
    quad: [[f32; 2]; 4],
}

#[derive(Serialize, JsonSchema)]
struct Line {
    text: String,
    bbox: [f32; 4],
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    rtl: bool,
    /// Recognised by OCR rather than drawn as text.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    ocr: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    words: Option<Vec<Word>>,
}

#[derive(Serialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Source {
    /// The PDF's own text.
    Pdf,
    /// Recognised from the page image.
    Ocr,
    /// PDF text plus OCR words for image regions without text.
    Mixed,
    /// Text from a non-PDF document format.
    Document,
}

impl From<TextSource> for Source {
    fn from(s: TextSource) -> Self {
        match s {
            TextSource::Pdf => Source::Pdf,
            TextSource::Ocr => Source::Ocr,
            TextSource::Mixed => Source::Mixed,
            TextSource::Document => Source::Document,
        }
    }
}

/// `reader.text/1`, one per page.
#[derive(Serialize, JsonSchema)]
pub struct PageText {
    schema: String,
    file: String,
    page: usize,
    width: f32,
    height: f32,
    source: Source,
    text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    lines: Option<Vec<Line>>,
}

pub fn word_quad(tp: &TextPage, w: &reader_core::TextWord, rtl: bool) -> reader_core::Quad {
    let first = tp.chars[w.chars.start].quad.points;
    let last = tp.chars[w.chars.end - 1].quad.points;
    reader_core::Quad { points: if rtl { [last[0], first[1], first[2], last[3]] } else { [first[0], last[1], last[2], first[3]] } }
}

fn page_json(file: &str, tp: &TextPage, detail: Detail, text: String) -> PageText {
    let lines = (detail != Detail::Plain).then(|| {
        tp.lines
            .iter()
            .map(|l| Line {
                text: tp.text_range(l.chars.clone()),
                bbox: rect(&l.bbox),
                rtl: l.rtl,
                ocr: l.ocr,
                words: (detail == Detail::Words).then(|| tp.words[l.words.clone()].iter().map(|w| Word { text: tp.text_range(w.chars.clone()), bbox: rect(&w.bbox), quad: quad(&word_quad(tp, w, l.rtl)) }).collect()),
            })
            .collect()
    });
    PageText { schema: schema("text"), file: file.to_string(), page: tp.page + 1, width: r2(tp.size.w), height: r2(tp.size.h), source: tp.source.into(), text, lines }
}

// ---- hOCR ----

fn esc(s: &str) -> String {
    s.replace('&', "&amp;").replace('<', "&lt;").replace('>', "&gt;").replace('"', "&quot;")
}

fn bbox(r: &Rect) -> String {
    format!("bbox {} {} {} {}", r.x0.floor().max(0.0) as i64, r.y0.floor().max(0.0) as i64, r.x1.ceil() as i64, r.y1.ceil() as i64)
}

fn hocr_page(file: &str, tp: &TextPage, p: usize) -> String {
    let mut s = format!("<div class=\"ocr_page\" id=\"page_{p}\" title=\"image &quot;{}&quot;; bbox 0 0 {} {}; ppageno {}\">\n", esc(file), tp.size.w.round() as i64, tp.size.h.round() as i64, tp.page);
    let mut text = String::new();
    for (li, l) in tp.lines.iter().enumerate() {
        if l.chars.is_empty() {
            continue;
        }
        let dir = if l.rtl { " dir=\"rtl\"" } else { "" };
        s.push_str(&format!(" <span class=\"ocr_line\" id=\"line_{p}_{}\" title=\"{}\"{dir}>", li + 1, bbox(&l.bbox)));
        for (wi, w) in tp.words[l.words.clone()].iter().enumerate() {
            if wi > 0 {
                s.push(' ');
            }
            text.clear();
            tp.text_range_into(&mut text, w.chars.clone());
            s.push_str(&format!("<span class=\"ocrx_word\" id=\"word_{p}_{}_{}\" title=\"{}\">{}</span>", li + 1, wi + 1, bbox(&w.bbox), esc(&text)));
        }
        s.push_str("</span>\n");
    }
    s.push_str("</div>\n");
    s
}

const HOCR_HEAD: &str = "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE html PUBLIC \"-//W3C//DTD XHTML 1.0 Transitional//EN\" \"http://www.w3.org/TR/xhtml1/DTD/xhtml1-transitional.dtd\">\n<html xmlns=\"http://www.w3.org/1999/xhtml\" xml:lang=\"en\" lang=\"en\">\n<head>\n<title></title>\n<meta http-equiv=\"Content-Type\" content=\"text/html;charset=utf-8\"/>\n<meta name=\"ocr-system\" content=\"reader\"/>\n<meta name=\"ocr-capabilities\" content=\"ocr_page ocr_line ocrx_word\"/>\n</head>\n<body>\n";

// ---- Commands ----

/// Text pages of `input` in order, handed to `f` as each is ready (built in parallel).
pub fn stream_pages(doc: &reader_core::Document, pages: &[usize], threads: usize, mut f: impl FnMut(usize, Arc<TextPage>) -> Result<(), Fail>) -> Result<(), Fail> {
    let mut err = None;
    par_stream(pages, threads, |&p| doc.text_page(p).map_err(Fail::from), |i, r| {
        match r.and_then(|tp| f(i, tp)) {
            Ok(()) => true,
            Err(e) => {
                err = Some(e);
                false
            }
        }
    });
    err.map_or(Ok(()), Err)
}

pub fn run(a: &TextArgs, g: &Global) -> Result<(), Fail> {
    let format = if g.json { Format::Json } else { a.format };
    let files = a.common.inputs()?;
    let many = files.len() > 1;
    if format == Format::Hocr {
        emit(HOCR_HEAD.as_bytes())?;
    }
    let mut first_file = true;
    let mut hocr_pages = 0;
    let process = |input: &crate::input::Input| {
        let doc_ref = input.doc_for_ocr(a.ocr)?;
        let settled = crate::input::settle_ref(&doc_ref)?;
        let doc = settled.as_ref().unwrap_or(&*doc_ref);
        let pages = crate::input::parse_pages(&a.common.pages, doc.page_count(), false)?;
        crate::cmd::ocr::prepare(doc, &pages, a.ocr, &a.ocr_opts)?;
        if many && matches!(format, Format::Plain | Format::Markdown) {
            line(format!("{}==> {} <==", if first_file { "" } else { "\n" }, input.name))?;
        }
        first_file = false;
        if format == Format::Markdown {
            return crate::cmd::export::markdown_pages(doc, &pages, g.threads);
        }
        // The document's words, for the hyphens at lines' ends (plain text only).
        let vocab = if format == Format::Plain && !a.layout { reader_export::Vocabulary::sample(doc) } else { reader_export::Vocabulary::default() };
        stream_pages(doc, &pages, g.threads, |i, tp| match format {
            Format::Json => {
                let text = if a.layout { layout(&tp) } else { tp.text() };
                print_json(&page_json(&input.name, &tp, a.detail, text))
            }
            Format::Plain => {
                let mut s = if i > 0 { "\x0c".to_string() } else { String::new() };
                s.push_str(&if a.layout { layout(&tp) } else { reader_export::lines_text(&tp, &vocab) });
                line(s)
            }
            Format::Markdown => Ok(()),
            Format::Hocr => {
                // All inputs share one HTML document. Keep ppageno local to the source PDF.
                hocr_pages += 1;
                let id = if many { hocr_pages } else { tp.page + 1 };
                emit(hocr_page(&input.name, &tp, id).as_bytes())
            }
        })
    };
    let r = a.common.password.get().and_then(|password| crate::input::each_input(&files, password, g.json, process));
    if format == Format::Hocr {
        emit(b"</body>\n</html>\n")?;
    }
    r
}

#[derive(Args, Debug)]
pub struct WordsArgs {
    #[command(flatten)]
    pub common: Common,
    /// Recognise text in scanned pages and images first: `off`, `auto` or `force`.
    #[arg(long, value_enum, default_value_t = crate::cmd::ocr::OcrMode::Off)]
    pub ocr: crate::cmd::ocr::OcrMode,
    #[command(flatten)]
    pub ocr_opts: crate::cmd::ocr::OcrOpts,
}

#[derive(Serialize, JsonSchema)]
struct WordBox {
    text: String,
    bbox: [f32; 4],
    quad: [[f32; 2]; 4],
    /// Index of the line (in reading order) on the page, from 0.
    line: usize,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    rtl: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    ocr: bool,
}

/// `reader.words/1`, one per page.
#[derive(Serialize, JsonSchema)]
pub struct PageWords {
    schema: String,
    file: String,
    page: usize,
    width: f32,
    height: f32,
    words: Vec<WordBox>,
}

pub fn words(a: &WordsArgs, g: &Global) -> Result<(), Fail> {
    a.common.each(g.json, |input| {
        let doc_ref = input.doc_for_ocr(a.ocr)?;
        let settled = crate::input::settle_ref(&doc_ref)?;
        let doc = settled.as_ref().unwrap_or(&*doc_ref);
        let pages = crate::input::parse_pages(&a.common.pages, doc.page_count(), false)?;
        crate::cmd::ocr::prepare(doc, &pages, a.ocr, &a.ocr_opts)?;
        if !g.json {
            line("page\tx0\ty0\tx1\ty1\tline\ttext")?;
        }
        stream_pages(doc, &pages, g.threads, |_, tp| {
            let mut words = Vec::new();
            for (li, l) in tp.lines.iter().enumerate() {
                for w in &tp.words[l.words.clone()] {
                    words.push(WordBox { text: tp.text_range(w.chars.clone()), bbox: rect(&w.bbox), quad: quad(&word_quad(&tp, w, l.rtl)), line: li, rtl: l.rtl, ocr: l.ocr });
                }
            }
            if g.json {
                return print_json(&PageWords { schema: schema("words"), file: input.name.clone(), page: tp.page + 1, width: r2(tp.size.w), height: r2(tp.size.h), words });
            }
            let mut s = String::new();
            for w in &words {
                s.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\n", tp.page + 1, w.bbox[0], w.bbox[1], w.bbox[2], w.bbox[3], w.line, w.text));
            }
            emit(s.as_bytes())
        })
    })
}

#[derive(Args, Debug)]
pub struct CharsArgs {
    #[command(flatten)]
    pub common: Common,
    /// Include the synthetic spaces inserted between words.
    #[arg(long)]
    pub spaces: bool,
}

#[derive(Serialize, JsonSchema)]
struct CharBox {
    c: String,
    bbox: [f32; 4],
    quad: [[f32; 2]; 4],
    /// Font size in points.
    size: f32,
    /// A space inserted between words (not drawn).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    synthetic: bool,
}

/// `reader.chars/1`, one per page.
#[derive(Serialize, JsonSchema)]
pub struct PageChars {
    schema: String,
    file: String,
    page: usize,
    width: f32,
    height: f32,
    chars: Vec<CharBox>,
}

pub fn chars(a: &CharsArgs, g: &Global) -> Result<(), Fail> {
    a.common.each(g.json, |input| {
        let base = input.doc()?;
        let settled = crate::input::settle_ref(base)?;
        let doc = settled.as_ref().unwrap_or(base);
        let pages = crate::input::parse_pages(&a.common.pages, doc.page_count(), false)?;
        if !g.json {
            line("page\tx0\ty0\tx1\ty1\tsize\tchar")?;
        }
        stream_pages(doc, &pages, g.threads, |_, tp| {
            let chars: Vec<CharBox> = tp
                .chars
                .iter()
                .filter(|c| a.spaces || !c.synthetic)
                .map(|c| CharBox { c: c.c.to_string(), bbox: rect(&c.quad.bbox()), quad: quad(&c.quad), size: r2(c.size), synthetic: c.synthetic })
                .collect();
            if g.json {
                return print_json(&PageChars { schema: schema("chars"), file: input.name.clone(), page: tp.page + 1, width: r2(tp.size.w), height: r2(tp.size.h), chars });
            }
            let mut s = String::new();
            for c in &chars {
                s.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\n", tp.page + 1, c.bbox[0], c.bbox[1], c.bbox[2], c.bbox[3], c.size, c.c));
            }
            emit(s.as_bytes())
        })
    })
}

#[derive(Args, Debug)]
pub struct HiddenArgs {
    #[command(flatten)]
    pub common: Common,
}

#[derive(Serialize, JsonSchema, Clone, Copy)]
#[serde(rename_all = "snake_case")]
enum Reason {
    /// Outside the clip in force, or outside the page.
    Clipped,
    /// Under an opaque fill drawn after it.
    PaintedOver,
    /// In a layer that is off.
    LayerOff,
    /// Drawn in the invisible render mode, as the text layer of a scan is.
    Invisible,
}

impl Reason {
    fn of(by: HiddenBy) -> (Self, &'static str) {
        match by {
            HiddenBy::Clip => (Reason::Clipped, "clipped"),
            HiddenBy::Fill => (Reason::PaintedOver, "painted_over"),
            HiddenBy::Layer => (Reason::LayerOff, "layer_off"),
            HiddenBy::RenderMode => (Reason::Invisible, "invisible"),
        }
    }
}

#[derive(Serialize, JsonSchema)]
struct HiddenLine {
    text: String,
    bbox: [f32; 4],
    reason: Reason,
}

/// `reader.hidden/1`, one per page.
#[derive(Serialize, JsonSchema)]
pub struct PageHidden {
    schema: String,
    file: String,
    page: usize,
    width: f32,
    height: f32,
    lines: Vec<HiddenLine>,
}

pub fn hidden(a: &HiddenArgs, g: &Global) -> Result<(), Fail> {
    a.common.each(g.json, |input| {
        let base = input.doc()?;
        let settled = crate::input::settle_ref(base)?;
        let doc = settled.as_ref().unwrap_or(base);
        let pages = crate::input::parse_pages(&a.common.pages, doc.page_count(), false)?;
        if !g.json {
            line("page\tx0\ty0\tx1\ty1\treason\ttext")?;
        }
        let mut err = None;
        par_stream(&pages, g.threads, |&p| doc.hidden_text(p).and_then(|h| Ok((p, doc.page_size(p)?, h))).map_err(Fail::from), |_, r| {
            let written = r.and_then(|(p, size, hidden)| {
                if g.json {
                    let lines = hidden.iter().flat_map(|(by, tp)| tp.lines.iter().map(|l| HiddenLine { text: tp.text_range(l.chars.clone()), bbox: rect(&l.bbox), reason: Reason::of(*by).0 })).collect();
                    return print_json(&PageHidden { schema: schema("hidden"), file: input.name.clone(), page: p + 1, width: r2(size.w), height: r2(size.h), lines });
                }
                let mut s = String::new();
                let mut text = String::new();
                for (by, tp) in &hidden {
                    for l in &tp.lines {
                        let b = rect(&l.bbox);
                        text.clear();
                        tp.text_range_into(&mut text, l.chars.clone());
                        s.push_str(&format!("{}\t{}\t{}\t{}\t{}\t{}\t{}\n", p + 1, b[0], b[1], b[2], b[3], Reason::of(*by).1, text));
                    }
                }
                emit(s.as_bytes())
            });
            err = written.err();
            err.is_none()
        });
        err.map_or(Ok(()), Err)
    })
}
