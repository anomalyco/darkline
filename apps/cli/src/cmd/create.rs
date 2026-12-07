//! `create`: a brand-new PDF from scratch, its pages blank and a size asked for. Nothing is read;
//! the result is written as every writing command writes (atomically, checked by re-opening it).

use crate::Global;
use crate::cmd::edit::save_doc;
use crate::out::Fail;
use crate::write::{WriteOpts, WriteReport, report};
use clap::Args;
use reader_ops::edit::{self, SaveOptions};

#[derive(Args, Debug)]
pub struct CreateArgs {
    /// The PDF to write (`-` for stdout).
    #[arg(short, long, value_name = "PATH")]
    pub output: String,
    /// How many pages.
    #[arg(long, default_value_t = 1)]
    pub pages: usize,
    /// `a4`, `letter`, `legal`, `a3`, `a5`, or `WxH` in points.
    #[arg(long, default_value = "letter")]
    pub size: String,
    /// Swap the page's width and height.
    #[arg(long)]
    pub landscape: bool,
    /// Do the work and report what would be written, but write nothing.
    #[arg(long)]
    pub dry_run: bool,
}

/// A page size by name, or `WxH` in points.
pub fn page_size(s: &str) -> Result<[f64; 2], Fail> {
    Ok(match s.to_ascii_lowercase().as_str() {
        "a3" => [841.89, 1190.55],
        "a4" => [595.28, 841.89],
        "a5" => [419.53, 595.28],
        "letter" => [612.0, 792.0],
        "legal" => [612.0, 1008.0],
        other => {
            let v: Vec<f64> = other
                .split(['x', 'X'])
                .map(|n| n.trim().parse::<f64>())
                .collect::<Result<_, _>>()
                .map_err(|_| Fail::usage(format!("--size `{s}` is not a4, letter, legal, a3, a5 or WxH in points")))?;
            match v[..] {
                [w, h] if w > 0.0 && h > 0.0 => [w, h],
                _ => return Err(Fail::usage("--size WxH needs two positive numbers")),
            }
        }
    })
}

pub fn create(a: &CreateArgs, g: &Global) -> Result<(), Fail> {
    if a.pages == 0 {
        return Err(Fail::usage("--pages needs at least one page"));
    }
    let [w, h] = page_size(&a.size)?;
    let (w, h) = if a.landscape { (h, w) } else { (w, h) };
    let doc = edit::new_blank(a.pages, [w, h]).map_err(Fail::from)?;
    crate::confine::write(&a.output)?;
    let w_opts = WriteOpts { dry_run: a.dry_run, ..Default::default() };
    let written = save_doc(&doc, &a.output, false, &w_opts, SaveOptions { object_streams: Some(true), ..Default::default() }, a.pages)?;
    let mut rep = WriteReport::new("create", Vec::new(), a.dry_run);
    rep.outputs.push(written);
    rep.details = serde_json::json!({"pages": a.pages, "size": [w, h]});
    report(rep, g.json)
}