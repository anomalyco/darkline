//! `print`: the print-ready PDF a print job sends, written to a file (-o) or sent silently to a
//! printer (--printer / --default-printer), and `printers`: what printers the system knows about.

use crate::Global;
use crate::cmd::edit::open;
use crate::input::{Input, parse_pages};
use reader_core::CancelToken;
use reader_ops::convert::{self, ConvertOptions};
use crate::out::{Fail, emit, line, print_json, schema};
use crate::write::{WriteReport, Written, report};
use clap::{ArgGroup, Args, ValueEnum};
use reader_ops::edit::EditDoc;
use reader_ops::print::spool::{self, ColorMode, Duplex, PrinterInfo, PrinterTarget, SpoolError, SpoolErrorKind, SpoolOptions};
use reader_ops::print::{self, PageSet, PrintOptions, Scale, Sheet, Subset};
use serde::Serialize;
use std::path::Path;

const ENCRYPTED_WARNING: &str = "the input is encrypted and the print job isn't: a print system can't open a password-protected file";

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum PageSetArg {
    Odd,
    Even,
}

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq, Eq)]
pub enum DuplexArg {
    Simplex,
    Long,
    Short,
}

impl From<DuplexArg> for Duplex {
    fn from(d: DuplexArg) -> Self {
        match d {
            DuplexArg::Simplex => Duplex::Simplex,
            DuplexArg::Long => Duplex::Long,
            DuplexArg::Short => Duplex::Short,
        }
    }
}

#[derive(Args, Debug)]
#[command(group(ArgGroup::new("dest").required(true)))]
pub struct PrintArgs {
    /// The PDFs to print (several print to one printer in order).
    #[arg(value_name = "FILE", required = true, num_args = 1..)]
    pub files: Vec<String>,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
    /// Pages, in the order given (`1-3,7`, `5-`, `last`; default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    /// Only this page (1-based), as a dialog's "current page".
    #[arg(long, value_name = "N", conflicts_with = "pages")]
    pub current: Option<usize>,
    /// Every other page of those chosen: the 1st, 3rd … (odd) or the 2nd, 4th … (even).
    #[arg(long, value_enum)]
    pub page_set: Option<PageSetArg>,
    /// Last page first.
    #[arg(long)]
    pub reverse: bool,
    /// Leave out comments and markups (notes, highlights, drawings); form values and stamps still print.
    #[arg(long)]
    pub no_markups: bool,
    /// Lay pages out on this paper: a4, a3, a5, b5, letter, legal, tabloid, or WxH in points.
    /// Without it every page keeps its own size.
    #[arg(long, value_name = "PAPER")]
    pub paper: Option<String>,
    /// The paper turned landscape.
    #[arg(long)]
    pub landscape: bool,
    /// The margins the printer can't print in, points: one for all, or left,top,right,bottom.
    #[arg(long, value_name = "PT")]
    pub margins: Option<String>,
    /// shrink (pages larger than the paper shrink; the default), fit, actual, or a percentage (`80%`).
    #[arg(long, value_name = "SCALE")]
    pub scale: Option<String>,
    /// Don't turn landscape pages to fit portrait paper (and the reverse).
    #[arg(long)]
    pub no_auto_rotate: bool,
    /// Print every page as an image, at this resolution (default 300 dpi).
    #[arg(long, value_name = "DPI", num_args = 0..=1, default_missing_value = "300")]
    pub as_image: Option<f32>,
    /// The job's file; `-` writes it to stdout.
    #[arg(short, long, value_name = "PATH", group = "dest")]
    pub output: Option<String>,
    /// Send the job to this printer instead of writing a file.
    #[arg(long, value_name = "NAME", group = "dest")]
    pub printer: Option<String>,
    /// Send the job to the system's default printer instead of writing a file.
    #[arg(long, group = "dest")]
    pub default_printer: bool,
    /// Copies to print (default 1).
    #[arg(long, value_name = "N", conflicts_with = "output")]
    pub copies: Option<u16>,
    /// Two-sided printing: simplex, long or short edge.
    #[arg(long, value_enum, conflicts_with = "output")]
    pub duplex: Option<DuplexArg>,
    /// The tray to print from: a name or a numeric slot id (e.g. 258 or Tray1).
    #[arg(long, value_name = "TRAY", conflicts_with = "output")]
    pub tray: Option<String>,
    /// Print in black and white.
    #[arg(long, conflicts_with_all = ["output", "color"])]
    pub monochrome: bool,
    /// Print in colour.
    #[arg(long, conflicts_with_all = ["output", "monochrome"])]
    pub color: bool,
}

/// A PDF is printed as it is; a convertible format becomes print-ready pages first.
fn open_for_print(input: &Input, password: Option<&str>) -> Result<EditDoc, Fail> {
    let raw = input.bytes.as_ref().as_ref();
    if !reader_core::format::has_pdf_header(raw) && reader_core::FormatRegistry::global().probe_bytes(raw, Some(&input.name)).is_some() {
        let doc = input.doc()?;
        if !doc.is_pdf() && doc.capabilities().can_convert_to_pdf() {
            let (ed, _) = convert::to_edit_doc(doc, &ConvertOptions::for_print(None), &CancelToken::new()).map_err(|e| Fail::from(e).file(&input.name))?;
            return Ok(ed);
        }
    }
    open(input, password)
}

fn parse_margins(m: &str) -> Result<[f64; 4], Fail> {
    let v: Vec<f64> = m
        .split(',')
        .map(|x| x.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .map_err(|_| Fail::usage("--margins takes points: one number, or left,top,right,bottom"))?;
    let margins = match v[..] {
        [m] => [m; 4],
        [l, t, r, b] => [l, t, r, b],
        _ => return Err(Fail::usage("--margins takes one number or four")),
    };
    if margins.iter().any(|v| !v.is_finite() || *v < 0.0) {
        return Err(Fail::usage("--margins must be finite, non-negative numbers of points"));
    }
    Ok(margins)
}

fn parse_scale(scale: &str) -> Result<Scale, Fail> {
    match scale.to_ascii_lowercase().as_str() {
        "shrink" => Ok(Scale::Shrink),
        "fit" => Ok(Scale::Fit),
        "actual" => Ok(Scale::Actual),
        _ => {
            let p = scale
                .trim_end_matches('%')
                .parse::<f64>()
                .ok()
                .filter(|p| p.is_finite() && *p > 0.0)
                .ok_or_else(|| Fail::usage(format!("--scale `{scale}` is not shrink, fit, actual or a percentage")))?;
            Ok(Scale::Percent(p))
        }
    }
}

fn paper_size(paper: &str) -> Result<(f64, f64), Fail> {
    if let Some(s) = Sheet::paper(paper) {
        return Ok(s);
    }
    let v: Vec<f64> = paper
        .split(['x', 'X'])
        .map(|x| x.trim().parse::<f64>())
        .collect::<Result<_, _>>()
        .map_err(|_| Fail::usage(format!("--paper `{paper}` is not a paper name or WxH in points")))?;
    match v[..] {
        [w, h] if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 => Ok((w, h)),
        _ => Err(Fail::usage("--paper takes a name or WxH in points")),
    }
}

fn sheet(a: &PrintArgs) -> Result<Option<Sheet>, Fail> {
    let Some(paper) = &a.paper else { return Ok(None) };
    let (w, h) = paper_size(paper)?;
    let (w, h) = if a.landscape { (w.max(h), w.min(h)) } else { (w, h) };
    let mut s = Sheet::new(w, h);
    if let Some(m) = &a.margins {
        s.margins = parse_margins(m)?;
    }
    s.scale = parse_scale(a.scale.as_deref().unwrap_or("shrink"))?;
    s.auto_rotate = !a.no_auto_rotate;
    Ok(Some(s))
}

fn selected_pages(a: &PrintArgs, n: usize) -> Result<Vec<usize>, Fail> {
    let set = PageSet {
        pages: Some(parse_pages(&a.pages, n, true)?),
        current: match a.current {
            Some(c) if c == 0 || c > n => return Err(Fail::from(reader_core::Error::page(c.saturating_sub(1), n))),
            c => c.map(|c| c - 1),
        },
        subset: match a.page_set {
            Some(PageSetArg::Odd) => Subset::Odd,
            Some(PageSetArg::Even) => Subset::Even,
            None => Subset::All,
        },
        reverse: a.reverse,
    };
    let pages = print::select(n, &set);
    if pages.is_empty() {
        return Err(Fail::usage("those options select no pages"));
    }
    Ok(pages)
}

fn spool_fail(e: SpoolError) -> Fail {
    match e.kind {
        SpoolErrorKind::InvalidOption => Fail::usage(e.message),
        SpoolErrorKind::NotFound => Fail::new("printer_not_found", 6, e.message).hint(format!("run `{} printers` to list installed printers", crate::out::BIN)),
        SpoolErrorKind::NoDefaultPrinter => Fail::new("no_default_printer", 6, e.message).hint(format!("pass --printer NAME; run `{} printers` to list installed printers", crate::out::BIN)),
        SpoolErrorKind::Unavailable => Fail::new("print_unavailable", 6, e.message),
        SpoolErrorKind::Cancelled => Fail::new("cancelled", 6, e.message),
        SpoolErrorKind::Unsupported => Fail::new("unsupported", 6, e.message),
        SpoolErrorKind::IncompleteRender => Fail::new("render_failed", 6, e.message),
        SpoolErrorKind::Failed => Fail::new("print_failed", 6, e.message),
    }
}

/// `reader.print-job/1`
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct PrintJobDoc {
    pub schema: String,
    pub printer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    pub pages: usize,
    pub copies: u16,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub duplex: Option<Duplex>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub tray: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub color: Option<ColorMode>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paper: Option<String>,
    pub jobs: Vec<PrintJobEntry>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct PrintJobEntry {
    pub file: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub job_id: Option<String>,
    pub pages: usize,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub warnings: Vec<String>,
}

pub fn run(a: &PrintArgs, g: &Global) -> Result<(), Fail> {
    if let Some(output) = &a.output {
        return run_output(a, output, g);
    }
    run_printer(a, g)
}

fn run_output(a: &PrintArgs, output: &str, g: &Global) -> Result<(), Fail> {
    if a.files.len() != 1 {
        return Err(Fail::usage("-o/--output takes one input file; pass --printer or --default-printer to print several"));
    }
    if a.paper.is_none() && (a.landscape || a.margins.is_some() || a.no_auto_rotate || a.scale.is_some()) {
        return Err(Fail::usage("--landscape, --margins, --scale and --no-auto-rotate require --paper when writing with -o"));
    }
    let file = &a.files[0];
    let sheet = sheet(a)?;
    let input = Input::open(file, a.password.get()?)?;
    let doc = open_for_print(&input, a.password.get()?)?;
    let n = doc.page_count();
    let pages = selected_pages(a, n)?;
    let o = PrintOptions { pages, markups: !a.no_markups, sheet, as_image: a.as_image, drawn_by_us: false };
    let stdout = output == "-";
    crate::confine::write(output)?;
    // Temporary files are made new, this user's only, under random names (security audit H-6).
    let target = if stdout { reader_core::private::create_in(&std::env::temp_dir(), "reader-print-", ".pdf").map_err(Fail::write)?.0 } else { Path::new(output).to_path_buf() };
    let (tmp, _) = reader_ops::pdf::durable::create_beside(&target, "print").map_err(Fail::write)?;
    let r = print::print_document(&doc, &o, &tmp).map_err(|e| Fail::from(e).file(file));
    let r = r.and_then(|r| {
        reader_core::Document::open(&tmp).map_err(|e| Fail::new("write_failed", 6, format!("the job doesn't re-open: {}", e.message)).hint("this is a bug; please report it with the input file"))?;
        reader_ops::pdf::durable::replace(&tmp, &target).map_err(Fail::write)?;
        Ok(r)
    });
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    let r = r?;
    if stdout {
        let b = std::fs::read(&target).map_err(Fail::write);
        let _ = std::fs::remove_file(&target);
        emit(&b?)?;
    }
    let mut w = WriteReport::new("print", vec![file.clone()], false);
    w.outputs.push(Written {
        path: output.to_string(),
        bytes: r.bytes,
        pages: r.pages,
        source_pages: Some(o.pages.iter().map(|p| p + 1).collect()),
        mode: Some("rewrite".into()),
        reason: Some("a print job: only its pages, flattened".into()),
        signatures: None,
    });
    w.warnings = r.warnings.clone();
    // A job is for the print system, which can't take a password: unlike the writing commands'
    // copies it isn't encrypted (only one the document allows printing is made), and says so.
    if doc.source_count() > 0 && doc.source(0).trailer.encrypted {
        w.warnings.push(ENCRYPTED_WARNING.into());
    }
    w.details = serde_json::to_value(&r).unwrap_or_default();
    report(w, g.json)
}

fn run_printer(a: &PrintArgs, g: &Global) -> Result<(), Fail> {
    let target = match &a.printer {
        Some(name) => PrinterTarget::Named(name.clone()),
        None => PrinterTarget::Default,
    };
    let scale = parse_scale(a.scale.as_deref().unwrap_or("shrink"))?;
    let margins = a.margins.as_deref().map(parse_margins).transpose()?;
    let color = if a.monochrome {
        Some(ColorMode::Monochrome)
    } else if a.color {
        Some(ColorMode::Color)
    } else {
        None
    };
    let base = SpoolOptions {
        printer: target,
        title: String::new(),
        copies: a.copies.unwrap_or(1),
        duplex: a.duplex.map(Duplex::from),
        tray: a.tray.clone(),
        color,
        paper: a.paper.clone(),
        landscape: a.landscape,
        scale,
        auto_rotate: !a.no_auto_rotate,
        margins,
    };
    base.validate().map_err(spool_fail)?;
    if matches!(base.printer, PrinterTarget::Default) && spool::default_printer().map_err(spool_fail)?.is_none() {
        return Err(spool_fail(SpoolError::no_default_printer("no default printer is set")));
    }
    if a.files.len() > 1 && a.files.iter().filter(|f| f.as_str() == "-").count() > 1 {
        return Err(Fail::usage("standard input can only be read once: give `-` as one file"));
    }
    let single = a.files.len() == 1;
    let mut entries: Vec<PrintJobEntry> = Vec::with_capacity(a.files.len());
    let mut succeeded = 0usize;
    let mut failed_count = 0usize;
    let mut first_fail: Option<Fail> = None;
    let mut total_pages = 0usize;
    let mut printer_name = String::new();
    let mut copies = base.copies;
    let mut duplex = base.duplex;
    let mut tray = base.tray.clone();
    let mut color = base.color;
    let mut paper = base.paper.clone();
    for file in &a.files {
        let pw = a.password.get()?;
        let prepared = (|| -> Result<(EditDoc, PrintOptions, bool), Fail> {
            let input = Input::open(file, pw)?;
            let doc = open_for_print(&input, pw)?;
            let n = doc.page_count();
            let pages = selected_pages(a, n)?;
            let encrypted = doc.source_count() > 0 && doc.source(0).trailer.encrypted;
            let opts = PrintOptions { pages, markups: !a.no_markups, sheet: None, as_image: a.as_image, drawn_by_us: false };
            Ok((doc, opts, encrypted))
        })();
        let (doc, opts, encrypted) = match prepared {
            Ok(v) => v,
            Err(f) => {
                if single {
                    return Err(f);
                }
                entries.push(PrintJobEntry { file: file.clone(), job_id: None, pages: 0, error: Some(f.message.clone()), warnings: vec![] });
                failed_count += 1;
                first_fail.get_or_insert(f);
                continue;
            }
        };
        let title = if file == "-" {
            "Document".to_string()
        } else {
            Path::new(file).file_name().and_then(|n| n.to_str()).map(spool::sanitize_title).unwrap_or_else(|| "Document".to_string())
        };
        let file_opts = SpoolOptions { title, ..base.clone() };
        match spool::submit_document(&doc, &opts, &file_opts) {
            Ok((receipt, report)) => {
                let mut warnings = report.warnings;
                if encrypted {
                    warnings.push(ENCRYPTED_WARNING.into());
                }
                printer_name = receipt.printer.clone();
                copies = receipt.copies;
                duplex = receipt.duplex;
                tray = receipt.tray.clone();
                color = receipt.color;
                paper = receipt.paper.clone();
                total_pages += receipt.pages;
                succeeded += 1;
                entries.push(PrintJobEntry { file: file.clone(), job_id: Some(receipt.job_id), pages: receipt.pages, error: None, warnings });
            }
            Err(e) => {
                let kind = e.kind;
                let f = spool_fail(e);
                if single {
                    return Err(f);
                }
                if succeeded == 0 && matches!(kind, SpoolErrorKind::NotFound | SpoolErrorKind::NoDefaultPrinter | SpoolErrorKind::Unavailable | SpoolErrorKind::InvalidOption) {
                    return Err(f);
                }
                entries.push(PrintJobEntry { file: file.clone(), job_id: None, pages: 0, error: Some(f.message.clone()), warnings: vec![] });
                failed_count += 1;
                first_fail.get_or_insert(f);
            }
        }
    }
    let warnings: Vec<String> = entries.iter().flat_map(|e| e.warnings.iter().cloned()).collect();
    let doc = PrintJobDoc {
        schema: schema("print-job"),
        printer: printer_name,
        job_id: if single { entries.first().and_then(|e| e.job_id.clone()) } else { None },
        pages: total_pages,
        copies,
        duplex,
        tray,
        color,
        paper,
        jobs: entries,
        warnings,
    };
    if g.json {
        if failed_count == 0 || succeeded > 0 {
            print_json(&doc)?;
        }
    } else {
        for e in &doc.jobs {
            if let Some(err) = &e.error {
                line(format!("failed {}: {}", e.file, err))?;
            } else if let Some(job_id) = &e.job_id {
                line(format!(
                    "submitted {} to {} (job {}, {}, {})",
                    e.file,
                    doc.printer,
                    job_id,
                    plural(e.pages, "page", "pages"),
                    plural(doc.copies as usize, "copy", "copies"),
                ))?;
            }
        }
    }
    if failed_count > 0 {
        if succeeded == 0
            && let Some(f) = first_fail
        {
            return Err(f);
        }
        return Err(Fail::new("print_failed", 6, format!("{failed_count} of {} files failed to print", a.files.len())));
    }
    Ok(())
}

fn plural(n: usize, one: &str, many: &str) -> String {
    format!("{n} {}", if n == 1 { one } else { many })
}

#[derive(Args, Debug, Default)]
pub struct PrintersArgs {}

/// `reader.printers/1`
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct PrintersDoc {
    pub schema: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
    pub printers: Vec<PrinterInfo>,
}

pub fn printers(_a: &PrintersArgs, g: &Global) -> Result<(), Fail> {
    let printers = spool::list_printers().map_err(spool_fail)?;
    let default = printers.iter().find(|p| p.is_default).map(|p| p.name.clone());
    if g.json {
        return print_json(&PrintersDoc { schema: schema("printers"), default, printers });
    }
    if printers.is_empty() {
        return line("No printers found.");
    }
    let rows: Vec<(String, String, String, String)> = printers
        .iter()
        .map(|p| {
            let def = if p.is_default { "*" } else { " " };
            let papers = if p.papers.is_empty() { "-".to_string() } else { p.papers.iter().map(|x| x.name.clone()).collect::<Vec<_>>().join(", ") };
            let trays = if p.trays.is_empty() {
                "-".to_string()
            } else {
                p.trays
                    .iter()
                    .map(|t| match t.id {
                        Some(id) => format!("{} ({id})", t.name),
                        None => t.name.clone(),
                    })
                    .collect::<Vec<_>>()
                    .join(", ")
            };
            (def.to_string(), p.name.clone(), papers, trays)
        })
        .collect();
    let w_def = "DEFAULT".len().max(rows.iter().map(|r| r.0.chars().count()).max().unwrap_or(0));
    let w_name = "PRINTER".len().max(rows.iter().map(|r| r.1.chars().count()).max().unwrap_or(0));
    let w_papers = "PAPERS".len().max(rows.iter().map(|r| r.2.chars().count()).max().unwrap_or(0));
    line(format!("{}  {}  {}  {}", pad("DEFAULT", w_def), pad("PRINTER", w_name), pad("PAPERS", w_papers), "TRAYS"))?;
    for (def, name, papers, trays) in rows {
        line(format!("{}  {}  {}  {}", pad(&def, w_def), pad(&name, w_name), pad(&papers, w_papers), trays))?;
    }
    Ok(())
}

fn pad(s: &str, width: usize) -> String {
    let n = s.chars().count();
    let mut out = String::with_capacity(s.len() + width.saturating_sub(n));
    out.push_str(s);
    for _ in n..width {
        out.push(' ');
    }
    out
}
