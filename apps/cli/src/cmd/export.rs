//! Export: a PDF as Markdown, plain text, Word or Excel (`reader-export`), with a report.

use crate::Global;
use crate::input::{Common, parse_pages};
use crate::out::{Fail, emit, line, print_json, schema};
use crate::write::{InputPaths, write_file};
use clap::{Args, ValueEnum};
use reader_core::CancelToken;
use reader_export::{Format, Options, Report, Sheets, Tables, TextMode};
use schemars::JsonSchema;
use serde::Serialize;
use std::path::Path;

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Serialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum To {
    /// Markdown: CommonMark with GFM tables and footnotes.
    Md,
    /// Plain text.
    Txt,
    /// Word (.docx): flowing text with Word's own heading styles, lists, tables, footnotes and
    /// links; figures drawn from the page.
    Docx,
    /// Excel (.xlsx): the tables as worksheets (see --sheets), numbers as numbers, codes and dates
    /// kept as text; with no tables, the paragraphs, one a row.
    Xlsx,
    /// The blocks for reading, each with where it is on the pages, figures and tables as regions
    /// (`reader.flow/1`, what the apps' reader_flow returns). Pages are a run (`--pages 5-9`).
    Json,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum ImagesMode {
    /// Leave figures' images out (their captions stay).
    None,
    /// Save them in a folder beside the output (`NAME_images/`) and link them.
    Dir,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum TextModeArg {
    /// Reading order, a line per paragraph, blank lines between; running heads and feet left out.
    Paragraphs,
    /// The page's lines as they are, broken words joined.
    Lines,
    /// The page's layout kept with spaces.
    Layout,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum PageBreaks {
    None,
    /// A form feed between pages.
    Ff,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum SheetsArg {
    /// A sheet per table; a table running on over the next page is one.
    Table,
    /// A sheet per page, its tables one under another.
    Page,
    /// One sheet, every table one under another.
    Document,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum TablesArg {
    /// Ruled, between horizontal rules, and aligned text.
    Auto,
    /// Ruled tables and tables between horizontal rules only.
    Lattice,
    /// Tables from text alignment only.
    Stream,
    None,
}

#[derive(Args, Debug)]
pub struct ExportArgs {
    #[command(flatten)]
    pub common: Common,
    /// What to write.
    #[arg(long, value_enum)]
    pub to: To,
    /// Output file (stdout without it); with several inputs, a folder for `NAME.md`, `NAME.txt`,
    /// `NAME.docx` or `NAME.xlsx`.
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<String>,
    /// Figures' images (Markdown): `dir` by default when writing a file, `none` to stdout.
    #[arg(long, value_enum)]
    pub images: Option<ImagesMode>,
    /// The folder for images, instead of `NAME_images` beside the output.
    #[arg(long, value_name = "DIR")]
    pub images_dir: Option<String>,
    /// `<!-- page N -->` before each page (Markdown).
    #[arg(long)]
    pub page_markers: bool,
    /// YAML front matter from the document's metadata (Markdown).
    #[arg(long)]
    pub front_matter: bool,
    /// How plain text is laid out.
    #[arg(long, value_enum, default_value_t = TextModeArg::Paragraphs)]
    pub text_mode: TextModeArg,
    /// Between pages in plain text.
    #[arg(long, value_enum, default_value_t = PageBreaks::None)]
    pub page_breaks: PageBreaks,
    /// Keep running heads, feet and page numbers.
    #[arg(long)]
    pub keep_furniture: bool,
    /// Which tables to look for.
    #[arg(long, value_enum, default_value_t = TablesArg::Auto)]
    pub tables: TablesArg,
    /// Which tables an Excel sheet holds.
    #[arg(long, value_enum, default_value_t = SheetsArg::Table)]
    pub sheets: SheetsArg,
    /// Recognise text in scanned pages and images first: `off`, `auto` or `force`.
    #[arg(long, value_enum, default_value_t = crate::cmd::ocr::OcrMode::Off)]
    pub ocr: crate::cmd::ocr::OcrMode,
    #[command(flatten)]
    pub ocr_opts: crate::cmd::ocr::OcrOpts,
}

/// `reader.export/1`, one per input.
#[derive(Serialize, JsonSchema)]
pub struct ExportDoc {
    schema: String,
    file: String,
    to: To,
    /// The file written; absent when the output went to stdout or is in `content`.
    #[serde(skip_serializing_if = "Option::is_none")]
    output: Option<String>,
    /// The exported text, when `--json` is given without `-o`.
    #[serde(skip_serializing_if = "Option::is_none")]
    content: Option<String>,
    #[serde(flatten)]
    report: Report,
    /// Images that couldn't be saved, and similar.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    warnings: Vec<String>,
}

pub fn options(a: &ExportArgs) -> Options {
    Options {
        format: match a.to {
            To::Md => Format::Markdown,
            To::Docx => Format::Docx,
            To::Xlsx => Format::Xlsx,
            To::Txt | To::Json => Format::Text,
        },
        text_mode: match a.text_mode {
            TextModeArg::Paragraphs => TextMode::Paragraphs,
            TextModeArg::Lines => TextMode::Lines,
            TextModeArg::Layout => TextMode::Layout,
        },
        page_breaks: a.page_breaks == PageBreaks::Ff,
        page_markers: a.page_markers,
        front_matter: a.front_matter,
        keep_furniture: a.keep_furniture,
        tables: match a.tables {
            TablesArg::Auto => Tables::Auto,
            TablesArg::Lattice => Tables::Lattice,
            TablesArg::Stream => Tables::Stream,
            TablesArg::None => Tables::None,
        },
        sheets: match a.sheets {
            SheetsArg::Table => Sheets::Table,
            SheetsArg::Page => Sheets::Page,
            SheetsArg::Document => Sheets::Document,
        },
        threads: 0,
    }
}

fn stem(name: &str) -> String {
    if name == "-" {
        return "stdin".into();
    }
    Path::new(name).file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_else(|| "document".into())
}

pub fn run(a: &ExportArgs, g: &Global) -> Result<(), Fail> {
    let files = a.common.inputs()?;
    let inputs = InputPaths::new(&files);
    let many = files.len() > 1;
    let mut opts = options(a);
    opts.threads = g.threads;
    let ext = match a.to {
        To::Md => "md",
        To::Txt => "txt",
        To::Docx => "docx",
        To::Xlsx => "xlsx",
        To::Json => "json",
    };
    let destination = |o: &str, name: &str| Path::new(o).join(format!("{}.{ext}", stem(name))).to_string_lossy().into_owned();
    if let Some(o) = &a.output {
        inputs.check_export(o)?;
        if many {
            if !Path::new(o).is_dir() {
                return Err(Fail::usage(format!("{o}: with several inputs, -o names a folder")).hint("create it first"));
            }
            for name in &files {
                inputs.check_export(&destination(o, name))?;
            }
            crate::write::OutputPaths::check_stems(&files, stem)?;
        }
    }
    if matches!(a.to, To::Docx | To::Xlsx) && g.json && a.output.is_none() {
        return Err(Fail::usage(format!("--to {ext} with --json writes a file")).hint(format!("add -o NAME.{ext}")));
    }
    let mut first = true;
    crate::input::each_input(&files, a.common.password.get()?, g.json, |input| {
        let doc_ref = input.doc_for_ocr(a.ocr)?;
        let settled = crate::input::settle_ref(&doc_ref)?;
        let doc = settled.as_ref().unwrap_or(&*doc_ref);
        let pages = parse_pages(&a.common.pages, doc.page_count(), false)?;
        crate::cmd::ocr::prepare(doc, &pages, a.ocr, &a.ocr_opts)?;
        let out_path = a.output.as_ref().map(|o| if many { destination(o, &input.name) } else { o.clone() }).filter(|o| o != "-");
        if a.to == To::Json {
            return flow(doc, &pages, opts.tables, out_path.as_deref());
        }
        // Images: beside the output file, or where --images-dir says. Only PDFs have the figure
        // inspector; a non-PDF's default skips images, while an explicit --images dir is refused.
        let want_images = a.to == To::Md
            && a.images.unwrap_or(if out_path.is_some() { ImagesMode::Dir } else { ImagesMode::None }) == ImagesMode::Dir
            && (doc.is_pdf() || a.images.is_some() || a.images_dir.is_some());
        let dir = match (&a.images_dir, &out_path) {
            (Some(d), _) => d.clone(),
            (None, Some(o)) => Path::new(o).with_file_name(format!("{}_images", stem(o))).to_string_lossy().into_owned(),
            (None, None) => format!("{}_images", stem(&input.name)),
        };
        if want_images {
            inputs.check_export(&dir)?;
        }
        let insp = if want_images { Some(input.inspector()?) } else { None };
        let files = insp.map(|i| {
            use reader_export::files::ImageFiles;
            let files = match &out_path {
                Some(o) => ImageFiles::for_output(i, Path::new(&dir), Path::new(o)),
                None => ImageFiles::new(i, &dir, &dir),
            };
            files.with_blocked(inputs.paths().clone())
        });
        let mut bytes: Vec<u8> = Vec::new();
        let report = reader_export::export(doc, &pages, &opts, files.as_ref().map(|f| f as &dyn reader_export::ImageWriter), &CancelToken::new(), &mut bytes).map_err(Fail::from)?;
        if let Some(path) = files.as_ref().and_then(reader_export::files::ImageFiles::refused) {
            return Err(Fail::new("would_overwrite_input", 2, format!("{} is an input file", path.display())).hint("choose a different output path"));
        }
        let mut warnings = files.map(|f| f.errors()).unwrap_or_default();
        if a.to == To::Xlsx && report.tables.is_empty() {
            warnings.push("no tables found: the sheet holds the paragraphs, one a row".into());
        }
        match &out_path {
            Some(p) => write_file(p, &bytes)?,
            None if !g.json => {
                if many {
                    line(format!("{}==> {} <==", if first { "" } else { "\n" }, input.name))?;
                }
                emit(&bytes)?;
            }
            None => {}
        }
        first = false;
        if g.json {
            let content = out_path.is_none().then(|| String::from_utf8_lossy(&bytes).into_owned());
            print_json(&ExportDoc { schema: schema("export"), file: input.name.clone(), to: a.to, output: out_path.clone(), content, report, warnings })?;
        } else if let Some(p) = &out_path {
            for w in &warnings {
                eprintln!("{}: {w}", input.name);
            }
            eprintln!("{}: {} pages, {} headings, {} tables, {} images -> {p} ({:.0} ms)", input.name, report.pages.len(), report.blocks.headings, report.blocks.tables, report.images.len(), report.ms);
        }
        Ok(())
    })
}

/// `--to json`: the pages flowed (`reader.flow/1`), the document measured from a sample of its
/// pages as the apps' reader_flow does, so a window gives what the apps get.
fn flow(doc: &reader_core::Document, pages: &[usize], tables: Tables, out: Option<&str>) -> Result<(), Fail> {
    if pages.windows(2).any(|w| w[1] != w[0] + 1) {
        return Err(Fail::usage("--to json takes a run of pages (--pages 5-9)"));
    }
    let cancel = CancelToken::new();
    let pass = reader_export::Pass::sample(doc, &cancel).map_err(Fail::from)?;
    let f = reader_export::flow_with_tables(doc, pages, &pass, tables, &cancel).map_err(Fail::from)?;
    let mut bytes = serde_json::to_vec(&f.to_json()).map_err(|e| Fail::io(e.to_string()))?;
    bytes.push(b'\n');
    match out {
        Some(p) => write_file(p, &bytes),
        None => emit(&bytes),
    }
}

/// `text --format markdown`: the export pipeline, with page markers, no images.
pub fn markdown_pages(doc: &reader_core::Document, pages: &[usize], threads: usize) -> Result<(), Fail> {
    let opts = Options { page_markers: true, threads, ..Options::default() };
    let mut bytes = Vec::new();
    reader_export::export(doc, pages, &opts, None, &CancelToken::new(), &mut bytes).map_err(Fail::from)?;
    emit(&bytes)
}
