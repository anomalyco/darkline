//! `print`: the print-ready PDF a print job sends, written to a file. The app hands the same file to the system's print path; here it is how printing
//! is checked without paper, and how a script prints (`lp job.pdf`).

use crate::Global;
use crate::cmd::edit::open;
use crate::input::{Input, parse_pages};
use crate::out::{Fail, emit};
use crate::write::{WriteReport, Written, report};
use clap::{Args, ValueEnum};
use reader_ops::print::{self, PageSet, PrintOptions, Scale, Sheet, Subset};
use std::path::Path;

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum PageSetArg {
    Odd,
    Even,
}

#[derive(Args, Debug)]
pub struct PrintArgs {
    /// The PDF to print.
    #[arg(value_name = "FILE")]
    pub file: String,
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
    #[arg(long, requires = "paper")]
    pub landscape: bool,
    /// The margins the printer can't print in, points: one for all, or left,top,right,bottom.
    #[arg(long, requires = "paper", value_name = "PT")]
    pub margins: Option<String>,
    /// shrink (pages larger than the paper shrink; the default), fit, actual, or a percentage (`80%`).
    #[arg(long, requires = "paper", default_value = "shrink")]
    pub scale: String,
    /// Don't turn landscape pages to fit portrait paper (and the reverse).
    #[arg(long, requires = "paper")]
    pub no_auto_rotate: bool,
    /// Print every page as an image, at this resolution (default 300 dpi).
    #[arg(long, value_name = "DPI", num_args = 0..=1, default_missing_value = "300")]
    pub as_image: Option<f32>,
    /// The job's file; `-` writes it to stdout.
    #[arg(short, long, value_name = "PATH", required = true)]
    pub output: String,
}

fn sheet(a: &PrintArgs) -> Result<Option<Sheet>, Fail> {
    let Some(paper) = &a.paper else { return Ok(None) };
    let (w, h) = match Sheet::paper(paper) {
        Some(s) => s,
        None => {
            let v: Vec<f64> = paper.split(['x', 'X']).map(|x| x.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| Fail::usage(format!("--paper `{paper}` is not a paper name or WxH in points")))?;
            match v[..] {
                [w, h] if w > 0.0 && h > 0.0 => (w, h),
                _ => return Err(Fail::usage("--paper takes a name or WxH in points")),
            }
        }
    };
    let (w, h) = if a.landscape { (w.max(h), w.min(h)) } else { (w, h) };
    let mut s = Sheet::new(w, h);
    if let Some(m) = &a.margins {
        let v: Vec<f64> = m.split(',').map(|x| x.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| Fail::usage("--margins takes points: one number, or left,top,right,bottom"))?;
        s.margins = match v[..] {
            [m] => [m; 4],
            [l, t, r, b] => [l, t, r, b],
            _ => return Err(Fail::usage("--margins takes one number or four")),
        };
    }
    s.scale = match a.scale.to_ascii_lowercase().as_str() {
        "shrink" => Scale::Shrink,
        "fit" => Scale::Fit,
        "actual" => Scale::Actual,
        p => Scale::Percent(p.trim_end_matches('%').parse::<f64>().ok().filter(|p| *p > 0.0).ok_or_else(|| Fail::usage(format!("--scale `{p}` is not shrink, fit, actual or a percentage")))?),
    };
    s.auto_rotate = !a.no_auto_rotate;
    Ok(Some(s))
}

pub fn run(a: &PrintArgs, g: &Global) -> Result<(), Fail> {
    let input = Input::open(&a.file, a.password.get()?)?;
    let doc = open(&input, a.password.get()?)?;
    let n = doc.page_count();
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
    let o = PrintOptions { pages: print::select(n, &set), markups: !a.no_markups, sheet: sheet(a)?, as_image: a.as_image, drawn_by_us: false };
    if o.pages.is_empty() {
        return Err(Fail::usage("those options select no pages"));
    }
    let stdout = a.output == "-";
    crate::confine::write(&a.output)?;
    // Temporary files are made new, this user's only, under random names (security audit H-6).
    let target = if stdout { reader_core::private::create_in(&std::env::temp_dir(), "reader-print-", ".pdf").map_err(Fail::write)?.0 } else { Path::new(&a.output).to_path_buf() };
    let (tmp, _) = reader_ops::pdf::durable::create_beside(&target, "print").map_err(Fail::write)?;
    let r = print::print_document(&doc, &o, &tmp).map_err(|e| Fail::from(e).file(&a.file));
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
    let mut w = WriteReport::new("print", vec![a.file.clone()], false);
    w.outputs.push(Written {
        path: a.output.clone(),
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
    if doc.source(0).trailer.encrypted {
        w.warnings.push("the input is encrypted and the print job isn't: a print system can't open a password-protected file".into());
    }
    w.details = serde_json::to_value(&r).unwrap_or_default();
    report(w, g.json)
}
