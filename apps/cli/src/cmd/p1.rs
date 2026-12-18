//! Page-layout and archival tools: impose N-up and booklets, expand margins, find and remove
//! watermarks, write headers and footers, convert to greyscale, and check or write PDF/A-2b.

use crate::Global;
use crate::cmd::edit::{EditFiles, edit_each, edit_each_with, open, page_size, stem, target};
use crate::input::{Input, expand};
use crate::out::{Fail, line, print_json, schema};
use crate::write::{WriteReport, Written, report, write_file};
use clap::{Args, ValueEnum};
use reader_core::CancelToken;
use reader_ops::edit::impose::{ImposeLayout, ImposeSpec, NUpOrder};
use reader_ops::edit::pdfa::PdfAPreflight;
use reader_ops::edit::watermarks::WatermarkItem;
use reader_ops::edit::{self, Anchor, HeaderFooterSlot, HeaderFooterSpec, Op, OpResult, SaveOptions, StampFont, StampSpec};
use schemars::JsonSchema;
use serde::Serialize;

fn non_negative(v: f64, what: &str) -> Result<f64, Fail> {
    if v.is_finite() && v >= 0.0 {
        Ok(v)
    } else {
        Err(Fail::usage(format!("{what} must be a finite number, 0 or more")))
    }
}

fn sheet_size(s: &str, landscape: bool) -> Result<[f64; 2], Fail> {
    let [w, h] = page_size(s).map_err(|_| Fail::usage(format!("--sheet `{s}` is not a paper name (a4, letter...) or WxH (210x297mm)")))?;
    Ok(if landscape { [h, w] } else { [w, h] })
}

fn one_based(pages: &[usize]) -> Vec<usize> {
    pages.iter().map(|p| p + 1).collect()
}

// ---- n-up ----

#[derive(Clone, Copy, Debug, ValueEnum, PartialEq)]
pub enum OrderArg {
    /// Left to right, then down.
    Row,
    /// Top to bottom, then across.
    Col,
    /// Right to left, then down.
    Rtl,
}

impl OrderArg {
    fn into_order(self) -> NUpOrder {
        match self {
            OrderArg::Row => NUpOrder::RowLtr,
            OrderArg::Col => NUpOrder::ColLtr,
            OrderArg::Rtl => NUpOrder::RowRtl,
        }
    }

    fn as_str(self) -> &'static str {
        match self {
            OrderArg::Row => "row",
            OrderArg::Col => "col",
            OrderArg::Rtl => "rtl",
        }
    }
}

#[derive(Args, Debug)]
pub struct NupArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Pages per sheet: 2, 4, 6, 9 or 16.
    #[arg(long, default_value_t = 4)]
    pub per_sheet: u8,
    /// Sheet size: a paper name (a4, letter, a3...) or WxH with a unit.
    #[arg(long, default_value = "a4")]
    pub sheet: String,
    /// Turn the sheet landscape.
    #[arg(long)]
    pub landscape: bool,
    /// Placement order: row, col or rtl.
    #[arg(long, value_enum, default_value_t = OrderArg::Row)]
    pub order: OrderArg,
    /// Space between cells, points.
    #[arg(long, default_value_t = 12.0)]
    pub gutter: f64,
    /// Space around the grid, points.
    #[arg(long, default_value_t = 24.0)]
    pub margin: f64,
    /// Don't turn source pages sideways to fill a cell better.
    #[arg(long)]
    pub no_auto_rotate: bool,
    /// Pages to impose, in order (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
}

pub fn nup(a: &NupArgs, g: &Global) -> Result<(), Fail> {
    if !matches!(a.per_sheet, 2 | 4 | 6 | 9 | 16) {
        return Err(Fail::usage("--per-sheet must be 2, 4, 6, 9 or 16"));
    }
    let sheet = sheet_size(&a.sheet, a.landscape)?;
    let gutter = non_negative(a.gutter, "--gutter")?;
    let margin = non_negative(a.margin, "--margin")?;
    edit_each("nup", &a.files, g, |_, doc| {
        let pages = crate::input::parse_pages(&a.pages, doc.page_count(), false)?;
        let spec = ImposeSpec {
            pages: Some(pages.clone()),
            layout: ImposeLayout::NUp { per_sheet: a.per_sheet, order: a.order.into_order(), auto_rotate: !a.no_auto_rotate },
            sheet,
            gutter,
            margin,
        };
        let sheets = match doc.apply(Op::Impose { spec }).map_err(Fail::from)? {
            OpResult::Count(n) => n,
            _ => 0,
        };
        let details = serde_json::json!({
            "layout": "nup",
            "per_sheet": a.per_sheet,
            "order": a.order.as_str(),
            "sheet": sheet,
            "gutter": gutter,
            "margin": margin,
            "auto_rotate": !a.no_auto_rotate,
            "pages": one_based(&pages),
            "sheets": sheets,
        });
        Ok((SaveOptions::default(), details, vec![]))
    })
}

// ---- booklet ----

#[derive(Args, Debug)]
pub struct BookletArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Sheet size: a paper name (a4, letter, a3...) or WxH with a unit.
    #[arg(long, default_value = "a4")]
    pub sheet: String,
    /// Right-to-left binding.
    #[arg(long)]
    pub rtl: bool,
    /// Space between the two pages on a side, points.
    #[arg(long, default_value_t = 12.0)]
    pub gutter: f64,
    /// Space around the pages, points.
    #[arg(long, default_value_t = 24.0)]
    pub margin: f64,
    /// Pages to impose, in order (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
}

pub fn booklet(a: &BookletArgs, g: &Global) -> Result<(), Fail> {
    let sheet = sheet_size(&a.sheet, false)?;
    let gutter = non_negative(a.gutter, "--gutter")?;
    let margin = non_negative(a.margin, "--margin")?;
    edit_each("booklet", &a.files, g, |_, doc| {
        let pages = crate::input::parse_pages(&a.pages, doc.page_count(), false)?;
        let spec = ImposeSpec { pages: Some(pages.clone()), layout: ImposeLayout::Booklet { rtl_binding: a.rtl }, sheet, gutter, margin };
        let sheets = match doc.apply(Op::Impose { spec }).map_err(Fail::from)? {
            OpResult::Count(n) => n,
            _ => 0,
        };
        let details = serde_json::json!({
            "layout": "booklet",
            "rtl": a.rtl,
            "sheet": sheet,
            "gutter": gutter,
            "margin": margin,
            "pages": one_based(&pages),
            "sheets": sheets,
        });
        Ok((SaveOptions::default(), details, vec![]))
    })
}

// ---- margins ----

#[derive(Args, Debug)]
pub struct MarginsArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Space added above each page, points.
    #[arg(long)]
    pub top: Option<f64>,
    /// Space added on the right of each page, points.
    #[arg(long)]
    pub right: Option<f64>,
    /// Space added below each page, points.
    #[arg(long)]
    pub bottom: Option<f64>,
    /// Space added on the left of each page, points.
    #[arg(long)]
    pub left: Option<f64>,
    /// Space added on all four sides, points (individual flags override it).
    #[arg(long)]
    pub all: Option<f64>,
    /// Keep the content centred in the expanded page instead of anchored bottom-left.
    #[arg(long)]
    pub centre: bool,
    /// Pages to expand (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
}

pub fn margins(a: &MarginsArgs, g: &Global) -> Result<(), Fail> {
    if a.all.is_none() && a.top.is_none() && a.right.is_none() && a.bottom.is_none() && a.left.is_none() {
        return Err(Fail::usage("say how much margin to add: --all, or --top/--right/--bottom/--left"));
    }
    let all = non_negative(a.all.unwrap_or(0.0), "--all")?;
    let top = non_negative(a.top.unwrap_or(all), "--top")?;
    let right = non_negative(a.right.unwrap_or(all), "--right")?;
    let bottom = non_negative(a.bottom.unwrap_or(all), "--bottom")?;
    let left = non_negative(a.left.unwrap_or(all), "--left")?;
    edit_each("margins", &a.files, g, |_, doc| {
        let pages = crate::input::parse_pages(&a.pages, doc.page_count(), false)?;
        doc.apply(Op::ExpandPages { pages: pages.clone(), add: [top, right, bottom, left], centre: a.centre }).map_err(Fail::from)?;
        let details = serde_json::json!({
            "pages": one_based(&pages),
            "add": [top, right, bottom, left],
            "centre": a.centre,
        });
        Ok((SaveOptions::default(), details, vec![]))
    })
}

// ---- watermarks ----

#[derive(Args, Debug)]
pub struct WatermarksArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Remove these watermark ids (comma-separated), or all.
    #[arg(long, value_name = "IDS|ALL")]
    pub remove: Option<String>,
}

/// `reader.watermarks/1`
#[derive(Serialize, JsonSchema)]
pub struct WatermarkDoc {
    schema: String,
    file: String,
    watermarks: Vec<WatermarkItem>,
}

pub fn watermarks(a: &WatermarksArgs, g: &Global) -> Result<(), Fail> {
    let pw = a.files.password.get()?;
    if let Some(sel) = &a.remove {
        return edit_each_with("watermarks", &a.files, g, |_, doc| {
            let ids: Vec<String> = if sel.trim().eq_ignore_ascii_case("all") {
                let cancel = CancelToken::new();
                edit::watermarks::scan_watermarks(doc, &cancel).map_err(Fail::from)?.into_iter().map(|w| w.id).collect()
            } else {
                let ids: Vec<String> = sel.split(',').map(str::trim).filter(|s| !s.is_empty()).map(String::from).collect();
                if ids.is_empty() {
                    return Err(Fail::usage("--remove takes watermark ids or `all`"));
                }
                ids
            };
            let removed = match doc.apply(Op::RemoveWatermarks { ids: ids.clone() }).map_err(Fail::from)? {
                OpResult::Count(n) => n,
                _ => 0,
            };
            let details = serde_json::json!({ "removed": removed, "ids": ids });
            let summary = format!("removed {removed} watermark item{}", if removed == 1 { "" } else { "s" });
            Ok((SaveOptions::default(), details, vec![], Some(summary)))
        });
    }
    crate::input::each_file(&a.files.files, pw, g.json, |input| {
        let doc = open(input, pw)?;
        let cancel = CancelToken::new();
        let items = edit::watermarks::scan_watermarks(&doc, &cancel).map_err(Fail::from)?;
        let report = WatermarkDoc { schema: schema("watermarks"), file: input.name.clone(), watermarks: items };
        if g.json {
            return print_json(&report);
        }
        line(format!("file:       {}", report.file))?;
        if report.watermarks.is_empty() {
            line("watermarks: none")?;
        } else {
            line(format!("watermarks: {}", report.watermarks.len()))?;
            for item in &report.watermarks {
                let kind = serde_json::to_value(item.kind).ok().and_then(|v| v.as_str().map(String::from)).unwrap_or_else(|| format!("{:?}", item.kind));
                let pages: Vec<String> = item.pages.iter().map(|p| p.to_string()).collect();
                line(format!("  {:<32} {:<18} {:<24} {} occurrence(s) on page(s) {}", item.id, kind, item.label, item.occurrences, pages.join(",")))?;
            }
        }
        Ok(())
    })
}

// ---- header-footer ----

#[derive(Args, Debug)]
pub struct HeaderFooterArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Text at the top left; macros {page}, {pages}, {date}, {title}, {file} expand.
    #[arg(long)]
    pub top_left: Option<String>,
    /// Text at the top centre.
    #[arg(long)]
    pub top_center: Option<String>,
    /// Text at the top right.
    #[arg(long)]
    pub top_right: Option<String>,
    /// Text at the bottom left.
    #[arg(long)]
    pub bottom_left: Option<String>,
    /// Text at the bottom centre.
    #[arg(long)]
    pub bottom_center: Option<String>,
    /// Text at the bottom right.
    #[arg(long)]
    pub bottom_right: Option<String>,
    /// The date `{date}` expands to (default today, YYYY-MM-DD).
    #[arg(long)]
    pub date: Option<String>,
    /// Font size in points.
    #[arg(long, default_value_t = 9.0)]
    pub size: f64,
    /// Distance from the page edge, points.
    #[arg(long, default_value_t = 36.0)]
    pub margin: f64,
    /// 0 (invisible) to 1 (opaque).
    #[arg(long, default_value_t = 1.0)]
    pub opacity: f64,
    /// Leave page 1 without headers and footers.
    #[arg(long)]
    pub skip_first: bool,
    /// Pages to change (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
}

fn header_footer_slots(a: &HeaderFooterArgs) -> Result<Vec<HeaderFooterSlot>, Fail> {
    let mut slots = Vec::new();
    for (text, anchor) in [
        (&a.top_left, Anchor::TopLeft),
        (&a.top_center, Anchor::Top),
        (&a.top_right, Anchor::TopRight),
        (&a.bottom_left, Anchor::BottomLeft),
        (&a.bottom_center, Anchor::Bottom),
        (&a.bottom_right, Anchor::BottomRight),
    ] {
        if let Some(text) = text
            && !text.is_empty()
        {
            slots.push(HeaderFooterSlot { anchor, text: text.clone() });
        }
    }
    if slots.is_empty() {
        return Err(Fail::usage("give text for at least one slot: --top-left, --top-center, --top-right, --bottom-left, --bottom-center or --bottom-right"));
    }
    Ok(slots)
}

pub fn header_footer(a: &HeaderFooterArgs, g: &Global) -> Result<(), Fail> {
    let slots = header_footer_slots(a)?;
    if !(a.size.is_finite() && a.size > 0.0) {
        return Err(Fail::usage("--size must be a finite number greater than 0"));
    }
    let margin = non_negative(a.margin, "--margin")?;
    if !a.opacity.is_finite() || !(0.0..=1.0).contains(&a.opacity) {
        return Err(Fail::usage("--opacity must be between 0 and 1"));
    }
    let date = a.date.clone().unwrap_or_else(edit::stamps::today);
    edit_each_with("header-footer", &a.files, g, |input, doc| {
        let pages = crate::input::parse_pages(&a.pages, doc.page_count(), false)?;
        let spec = HeaderFooterSpec {
            slots: slots.clone(),
            spec: StampSpec {
                font: StampFont::Helvetica,
                size: a.size,
                color: [0.0, 0.0, 0.0],
                opacity: a.opacity,
                rotate: 0.0,
                anchor: Anchor::TopLeft,
                margin,
                offset: (0.0, 0.0),
                under: false,
                face: None,
                origin: None,
                invisible: false,
                letter_spacing: 0.0,
                ocg: None,
                artifact_subtype: None,
            },
            date: date.clone(),
            file: stem(&input.name),
            title: edit::get_metadata(doc, false).title.unwrap_or_default(),
            skip_first: a.skip_first,
            pages: Some(pages),
        };
        let placed = match doc.apply(Op::HeaderFooter { spec }).map_err(Fail::from)? {
            OpResult::Count(n) => n,
            _ => 0,
        };
        let details = serde_json::json!({ "placed": placed, "slots": slots.len(), "skip_first": a.skip_first, "date": date });
        let summary = format!("placed {placed} header/footer item{}", if placed == 1 { "" } else { "s" });
        Ok((SaveOptions::default(), details, vec![], Some(summary)))
    })
}

// ---- greyscale ----

#[derive(Args, Debug)]
pub struct GreyscaleArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Leave annotations and markup in colour.
    #[arg(long)]
    pub no_markup: bool,
    /// Pages to convert (default all).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
}

pub fn greyscale(a: &GreyscaleArgs, g: &Global) -> Result<(), Fail> {
    edit_each_with("greyscale", &a.files, g, |_, doc| {
        let pages = crate::input::parse_pages(&a.pages, doc.page_count(), false)?;
        let include_markup = !a.no_markup;
        let changed = match doc.apply(Op::Greyscale { pages: Some(pages.clone()), include_markup }).map_err(Fail::from)? {
            OpResult::Count(n) => n,
            _ => 0,
        };
        let details = serde_json::json!({ "pages": one_based(&pages), "include_markup": include_markup, "changed": changed });
        let summary = format!("converted {changed} page{} to greyscale", if changed == 1 { "" } else { "s" });
        Ok((SaveOptions::default(), details, vec![], Some(summary)))
    })
}

// ---- pdfa ----

#[derive(Args, Debug)]
pub struct PdfaArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Report what stands in the way of PDF/A-2b without writing anything.
    #[arg(long, conflicts_with_all = ["output", "in_place"])]
    pub check: bool,
}

/// `reader.pdfa/1`
#[derive(Serialize, JsonSchema)]
pub struct PdfaDoc {
    schema: String,
    file: String,
    #[serde(flatten)]
    preflight: PdfAPreflight,
}

pub fn pdfa(a: &PdfaArgs, g: &Global) -> Result<(), Fail> {
    let pw = a.files.password.get()?;
    if a.check {
        return crate::input::each_file(&a.files.files, pw, g.json, |input| {
            let doc = open(input, pw)?;
            let pre = edit::pdfa::preflight(&doc);
            let report = PdfaDoc { schema: schema("pdfa"), file: input.name.clone(), preflight: pre };
            if g.json {
                return print_json(&report);
            }
            let p = &report.preflight;
            line(format!("file:        {}", report.file))?;
            line(format!("fonts:       {} ({} unembedded{})", p.total_fonts, p.unembedded_fonts.len(), if p.unembedded_fonts.is_empty() { String::new() } else { format!(": {}", p.unembedded_fonts.join(", ")) }))?;
            line(format!("scripts:     {}", p.scripts_count))?;
            line(format!("attachments: {}", p.attachments_count))?;
            line(format!("encrypted:   {}", p.encrypted))?;
            line(format!("signed:      {}", p.signed))?;
            line(format!("output intent: {}", p.has_output_intent))?;
            Ok(())
        });
    }
    if a.files.write.incremental {
        return Err(Fail::usage("pdfa writes the whole file: --incremental doesn't apply"));
    }
    let files = expand(&a.files.files)?;
    let many = files.len() > 1;
    let mut fails = crate::out::Failures::default();
    for name in &files {
        let r = (|| -> Result<(), Fail> {
            let input = Input::open(name, pw)?;
            let doc = open(&input, pw)?;
            let pages = doc.page_count();
            let pre = edit::pdfa::preflight(&doc);
            let (out, _in_place) = target(&a.files.write, name, &files, many)?;
            let (bytes, warnings) = edit::pdfa::save_pdfa_2b_bytes(&doc).map_err(Fail::from)?;
            let written = if a.files.write.dry_run {
                Written { path: out.clone(), bytes: bytes.len() as u64, pages, source_pages: None, mode: Some("rewrite".into()), reason: Some("pdfa".into()), signatures: None }
            } else if out == "-" {
                crate::out::emit(&bytes)?;
                Written { path: out.clone(), bytes: bytes.len() as u64, pages, source_pages: None, mode: Some("rewrite".into()), reason: Some("pdfa".into()), signatures: None }
            } else {
                write_file(&out, &bytes)?;
                let check = reader_core::Document::open(&out).map_err(|e| Fail::new("write_failed", 6, format!("the written PDF doesn't re-open: {}", e.message)).hint("this is a bug; please report it with the input file"))?;
                if check.page_count() != pages {
                    return Err(Fail::new("write_failed", 6, format!("the written PDF has {} pages, expected {pages}", check.page_count())));
                }
                Written { path: out.clone(), bytes: bytes.len() as u64, pages, source_pages: None, mode: Some("rewrite".into()), reason: Some("pdfa".into()), signatures: None }
            };
            let mut rep = WriteReport::new("pdfa", vec![name.clone()], a.files.write.dry_run);
            rep.outputs.push(written);
            rep.details = serde_json::json!({ "level": "2b", "preflight": pre });
            rep.warnings = warnings;
            report(rep, g.json)
        })();
        if let Err(err) = r {
            if !many {
                return Err(err);
            }
            fails.add(err.file(name), g.json);
        }
    }
    fails.finish()
}
