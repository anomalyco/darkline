//! Convert: a document of any supported format to a PDF copy (PDFs as a clean rewrite, other
//! formats as rendered pages with text, links, outline and metadata).

use crate::Global;
use crate::input::{Input, parse_pages};
use crate::out::{Fail, line, note, print_json, schema};
use crate::secret::PasswordArgs;
use crate::write::check_not_input;
use clap::Args;
use reader_core::{CancelToken, Document, PaginationState, ReflowOptions};
use reader_ops::convert::{ConvertOptions, ConvertReport};
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Args, Debug)]
pub struct ConvertArgs {
    /// The document to convert (a PDF or a supported format).
    pub file: String,
    /// Output PDF; `-` writes it to stdout.
    #[arg(short, long, value_name = "PATH")]
    pub output: String,
    /// Pages, 1-based: `1-5,9`, `3-`, `last`, `odd`, `even`, `all` (default).
    #[arg(short, long, value_name = "PAGES")]
    pub pages: Option<String>,
    /// Resolution for pages rendered from a non-PDF format (default 150).
    #[arg(long, default_value_t = 150.0)]
    pub dpi: f32,
    /// Page size for reflowable documents: `a4`, `a5`, `letter`, or WxH in points.
    #[arg(long, value_name = "SIZE")]
    pub page_size: Option<String>,
    /// Font size in points for reflowable documents.
    #[arg(long, value_name = "PT")]
    pub font_size: Option<f32>,
    /// Don't add an invisible searchable text layer to rendered pages.
    #[arg(long)]
    pub no_text_layer: bool,
    /// Leave out the outline.
    #[arg(long)]
    pub no_outline: bool,
    /// Leave out links.
    #[arg(long)]
    pub no_links: bool,
    /// Leave out document metadata.
    #[arg(long)]
    pub no_metadata: bool,
    #[command(flatten)]
    pub password: PasswordArgs,
}

/// `reader.convert/1`
#[derive(Serialize, JsonSchema)]
pub struct ConvertDoc {
    schema: String,
    file: String,
    output: String,
    pages: usize,
    bytes: u64,
    text_pages: usize,
    words: usize,
    links: usize,
    outline_items: usize,
}

fn page_size(spec: &str) -> Result<(f32, f32), Fail> {
    if let Some((w, h)) = reader_ops::print::Sheet::paper(spec) {
        return Ok((w as f32, h as f32));
    }
    let bad = || Fail::usage(format!("--page-size `{spec}` is not a paper name (a4, a5, letter) or WxH in points"));
    let (w, h) = spec.trim().split_once(['x', 'X']).ok_or_else(bad)?;
    match (w.trim().parse::<f32>(), h.trim().parse::<f32>()) {
        (Ok(w), Ok(h)) if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 => Ok((w, h)),
        _ => Err(bad()),
    }
}

/// Lay out a reflowable document with the requested paper/font, or settle provisional pagination
/// so page numbers refer to the pages this conversion will produce.
fn laid_out(doc: &Document, a: &ConvertArgs, cancel: &CancelToken) -> Result<Option<Document>, Fail> {
    if doc.capabilities().is_reflowable() && (a.page_size.is_some() || a.font_size.is_some()) {
        let mut r: ReflowOptions = doc.reflow_options().cloned().unwrap_or_default();
        if let Some(ps) = &a.page_size {
            let (w, h) = page_size(ps)?;
            r.page_width_pt = w;
            r.page_height_pt = h;
        }
        if let Some(fs) = a.font_size {
            if !fs.is_finite() || fs <= 0.0 {
                return Err(Fail::usage("--font-size must be a positive number of points"));
            }
            r.font_size_pt = fs;
        }
        r.eager = true;
        return doc.reflow(&r, cancel).map(Some).map_err(Fail::from);
    }
    if matches!(doc.pagination_state(), PaginationState::Provisional { .. }) {
        return doc.settle_pagination(cancel).map_err(Fail::from);
    }
    Ok(None)
}

pub fn run(a: &ConvertArgs, g: &Global) -> Result<(), Fail> {
    let input = Input::open(&a.file, a.password.get()?)?;
    check_not_input(&a.output, std::slice::from_ref(&a.file))?;
    let cancel = CancelToken::new();
    let doc = input.doc()?;
    let laid = laid_out(doc, a, &cancel)?;
    let view = laid.as_ref().unwrap_or(doc);
    let pages = match &a.pages {
        Some(spec) => Some(parse_pages(spec, view.page_count(), false)?),
        None => None,
    };
    let opts = ConvertOptions {
        pages,
        dpi: a.dpi,
        reflow: None,
        text_layer: !a.no_text_layer,
        outline: !a.no_outline,
        links: !a.no_links,
        metadata: !a.no_metadata,
    };
    let report: ConvertReport = crate::write::write_stream(&a.output, |out| {
        reader_ops::convert::to_pdf_writer(view, &opts, &cancel, out).map_err(Fail::from)
    })?;
    let doc_json = ConvertDoc {
        schema: schema("convert"),
        file: input.name.clone(),
        output: a.output.clone(),
        pages: report.pages,
        bytes: report.bytes,
        text_pages: report.text_pages,
        words: report.words,
        links: report.links,
        outline_items: report.outline_items,
    };
    let summary = format!("wrote {} ({} pages, {} bytes)", a.output, report.pages, report.bytes);
    if g.json {
        if a.output == "-" {
            note(serde_json::to_string(&doc_json).unwrap_or_default());
        } else {
            print_json(&doc_json)?;
        }
    } else if a.output == "-" {
        note(summary);
    } else {
        line(summary)?;
    }
    Ok(())
}
