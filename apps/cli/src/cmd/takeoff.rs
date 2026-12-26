//! Measurement tools: `takeoff` (the measurement annotations as a table or CSV, and a markup
//! summary PDF), `scale` (show, set by ratio or two-point calibration, or clear per-page drawing
//! scales) and `measure` (add length, perimeter, area and count measurements, and set their review
//! status).

use crate::Global;
use crate::cmd::edit::{EditFiles, edit_each, edit_each_saved, open};
use crate::input::{Input, parse_pages};
use crate::out::{Fail, emit, line, print_json, schema};
use clap::{Args, Subcommand};
use reader_core::measure::{AnnotStatus, MeasureData, MeasureKind, Scale, Unit};
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::markup_summary;
use reader_ops::edit::measure::{self, TakeoffRow};
use reader_ops::edit::{Op, OpResult, SaveOptions};
use reader_ops::pdf::Ref;
use schemars::JsonSchema;
use serde::Serialize;
use std::cell::Cell;

fn page_of(n: usize, page: usize) -> Result<usize, Fail> {
    page.checked_sub(1).filter(|p| *p < n).ok_or_else(|| Fail::usage(format!("page {page} is not in the document ({n} pages)")))
}

fn parse_unit(s: Option<&str>) -> Result<Option<Unit>, Fail> {
    match s {
        None => Ok(None),
        Some(u) => Unit::parse(u)
            .map(Some)
            .ok_or_else(|| Fail::usage(format!("--unit `{u}` is not pt, in, ft, ft-in, mm, cm, m or yd"))),
    }
}

fn parse_status(s: &str) -> Result<AnnotStatus, Fail> {
    AnnotStatus::parse(s)
        .ok_or_else(|| Fail::usage(format!("--status `{s}` is not none, accepted, rejected, completed or cancelled")))
}

fn parse_points(s: &str, what: &str) -> Result<Vec<[f64; 2]>, Fail> {
    let bad = || Fail::usage(format!("{what} `{s}` is not a list of x,y points separated by ;"));
    let mut out = Vec::new();
    for part in s.split(';').map(str::trim).filter(|p| !p.is_empty()) {
        let nums: Vec<f64> = part.split(',').map(|p| p.trim().parse::<f64>()).collect::<Result<_, _>>().map_err(|_| bad())?;
        if nums.len() != 2 || nums.iter().any(|v| !v.is_finite()) {
            return Err(bad());
        }
        out.push([nums[0], nums[1]]);
    }
    if out.is_empty() {
        return Err(Fail::usage(format!("{what} needs at least one x,y point")));
    }
    Ok(out)
}

fn parse_kind(s: &str) -> Result<MeasureKind, Fail> {
    MeasureKind::parse(s)
        .ok_or_else(|| Fail::usage(format!("--kind `{s}` is not length, perimeter, area or count")))
}

fn measure_shape(kind: MeasureKind, pts: &[[f64; 2]]) -> Result<Shape, Fail> {
    match kind {
        MeasureKind::Length => {
            if pts.len() != 2 {
                return Err(Fail::usage("--points takes two x,y points for a length: x,y;x,y"));
            }
            Ok(Shape::Line { from: pts[0], to: pts[1], start_end: LineEnding::None, end_end: LineEnding::None })
        }
        MeasureKind::Perimeter => {
            if pts.len() < 2 {
                return Err(Fail::usage("--points takes two or more x,y points for a perimeter"));
            }
            Ok(Shape::PolyLine(pts.to_vec()))
        }
        MeasureKind::Area => {
            if pts.len() < 3 {
                return Err(Fail::usage("--points takes three or more x,y points for an area"));
            }
            Ok(Shape::Polygon(pts.to_vec()))
        }
        MeasureKind::Count => {
            let [x, y] = pts[0];
            Ok(Shape::Circle([x - 1.0, y - 1.0, x + 1.0, y + 1.0]))
        }
    }
}

fn color_of(s: Option<&str>) -> Result<[f64; 3], Fail> {
    let Some(c) = s else { return Ok([0.85, 0.15, 0.1]) };
    let c = crate::cmd::render::parse_color(c)?;
    Ok([c[0] as f64 / 255.0, c[1] as f64 / 255.0, c[2] as f64 / 255.0])
}

// ---- takeoff ----

#[derive(Args, Debug)]
pub struct TakeoffArgs {
    /// The PDF file.
    pub file: String,
    /// Write the take-off table to this CSV file (or `-` for standard output).
    #[arg(long, value_name = "PATH")]
    pub csv: Option<String>,
    /// Write a formatted markup summary PDF of every top-level markup to this file (or `-` for
    /// standard output), as the app's Markup summary export does.
    #[arg(long, value_name = "PATH")]
    pub summary_pdf: Option<String>,
    /// Write every top-level markup (not only measurements) when writing CSV (--csv or the table
    /// on standard output).
    #[arg(long)]
    pub all_markups: bool,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
}

/// `reader.takeoff/1`
#[derive(Serialize, JsonSchema)]
pub struct TakeoffDoc {
    pub schema: String,
    pub file: String,
    pub count: usize,
    pub rows: Vec<TakeoffRow>,
}

pub fn takeoff(a: &TakeoffArgs, g: &Global) -> Result<(), Fail> {
    if g.json && a.csv.as_deref() == Some("-") {
        return Err(Fail::usage("--csv - and --json both write to standard output"));
    }
    if a.summary_pdf.as_deref() == Some("-") && (g.json || a.csv.as_deref() == Some("-")) {
        return Err(Fail::usage("--summary-pdf - can't share standard output with --json or --csv -"));
    }
    for out in [&a.csv, &a.summary_pdf].into_iter().flatten() {
        if out.as_str() != "-" {
            crate::write::check_not_input(out, std::slice::from_ref(&a.file))?;
        }
    }
    let input = Input::open(&a.file, a.password.get()?)?;
    let doc = open(&input, a.password.get()?)?;
    let rows = measure::extract_takeoff(&doc).map_err(Fail::from)?;
    let all_markups = if a.all_markups || a.summary_pdf.is_some() {
        Some(markup_summary::extract_all_markups(&doc).map_err(Fail::from)?)
    } else {
        None
    };
    let csv_text = if a.all_markups {
        markup_summary::write_markups_csv(all_markups.as_deref().unwrap_or(&[]))
    } else {
        measure::write_takeoff_csv(&rows)
    };
    if let Some(out) = &a.csv {
        crate::write::write_file(out, csv_text.as_bytes())?;
    }
    if let Some(out) = &a.summary_pdf {
        let bytes = markup_summary::export_markup_summary_pdf(all_markups.as_deref().unwrap_or(&[]), &input.name).map_err(Fail::from)?;
        crate::write::write_file(out, &bytes)?;
    }
    if g.json {
        let doc = TakeoffDoc { schema: schema("takeoff"), file: input.name.clone(), count: rows.len(), rows };
        print_json(&doc)
    } else if a.csv.is_none() && a.summary_pdf.as_deref() != Some("-") {
        emit(csv_text.as_bytes())
    } else {
        Ok(())
    }
}

// ---- scale ----

#[derive(Args, Debug)]
pub struct ScaleArgs {
    #[command(subcommand)]
    pub action: ScaleAction,
}

#[derive(Subcommand, Debug)]
pub enum ScaleAction {
    /// Show the drawing scale of pages.
    Show(ScaleShowArgs),
    /// Set the drawing scale of pages from a ratio, preset, or two-point calibration.
    Set(ScaleSetArgs),
    /// Clear the drawing scale of pages.
    Clear(ScaleClearArgs),
}

#[derive(Args, Debug)]
pub struct ScaleShowArgs {
    /// The PDF file.
    pub file: String,
    /// Pages, 1-based: `1-5,9`, `3-`, `-2`, `last`, `odd`, `even`, `all` (default).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
    #[command(flatten)]
    pub password: crate::secret::PasswordArgs,
}

#[derive(Args, Debug)]
pub struct ScaleSetArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// A drawing ratio or preset: `1:100`, `1/4" = 1'-0"`, `metric-1-100`, `arch-1-4`.
    #[arg(long, value_name = "SPEC")]
    pub ratio: Option<String>,
    /// With --distance: the measured paper distance in points.
    #[arg(long, value_name = "PT")]
    pub pts: Option<f64>,
    /// With --pts: the real-world distance the paper distance stands for.
    #[arg(long, value_name = "DIST")]
    pub distance: Option<f64>,
    /// The unit: pt, in, ft, ft-in, mm, cm, m or yd.
    #[arg(long, value_name = "UNIT")]
    pub unit: Option<String>,
    /// Pages, 1-based: `1-5,9`, `3-`, `-2`, `last`, `odd`, `even`, `all` (default).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
}

#[derive(Args, Debug)]
pub struct ScaleClearArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// Pages, 1-based: `1-5,9`, `3-`, `-2`, `last`, `odd`, `even`, `all` (default).
    #[arg(short, long, default_value = "all")]
    pub pages: String,
}

#[derive(Serialize, JsonSchema)]
pub struct ScalePageDoc {
    /// From 1.
    pub page: usize,
    pub calibrated: bool,
    pub ratio: Option<String>,
    pub unit: Option<String>,
    pub units_per_pt: Option<f64>,
}

/// `reader.scale/1`
#[derive(Serialize, JsonSchema)]
pub struct ScaleDoc {
    pub schema: String,
    pub file: String,
    pub pages: Vec<ScalePageDoc>,
}

pub fn scale(a: &ScaleArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        ScaleAction::Show(a) => scale_show(a, g),
        ScaleAction::Set(a) => scale_set(a, g),
        ScaleAction::Clear(a) => scale_clear(a, g),
    }
}

fn scale_show(a: &ScaleShowArgs, g: &Global) -> Result<(), Fail> {
    let input = Input::open(&a.file, a.password.get()?)?;
    let doc = open(&input, a.password.get()?)?;
    let pages = parse_pages(&a.pages, doc.page_count(), false)?;
    let rows: Vec<ScalePageDoc> = pages
        .iter()
        .map(|&page| {
            let s = measure::page_scale(&doc, page);
            ScalePageDoc {
                page: page + 1,
                calibrated: s.is_some(),
                ratio: s.as_ref().map(Scale::display_label),
                unit: s.as_ref().map(|s| s.unit.as_str().to_string()),
                units_per_pt: s.as_ref().map(|s| s.units_per_pt),
            }
        })
        .collect();
    if g.json {
        return print_json(&ScaleDoc { schema: schema("scale"), file: input.name.clone(), pages: rows });
    }
    for p in &rows {
        match (&p.ratio, &p.unit) {
            (Some(ratio), Some(unit)) => line(format!("page {}: {ratio} ({unit})", p.page))?,
            (Some(ratio), None) => line(format!("page {}: {ratio}", p.page))?,
            _ => line(format!("page {}: uncalibrated", p.page))?,
        }
    }
    Ok(())
}

fn scale_set(a: &ScaleSetArgs, g: &Global) -> Result<(), Fail> {
    let unit = parse_unit(a.unit.as_deref())?;
    if a.ratio.is_some() && (a.pts.is_some() || a.distance.is_some()) {
        return Err(Fail::usage("give either --ratio, or --pts and --distance with --unit"));
    }
    let scale = if let Some(spec) = &a.ratio {
        let mut s = Scale::parse_ratio(spec)
            .ok_or_else(|| Fail::usage(format!("--ratio `{spec}` is not a ratio or preset (for example 1:100 or 1/4\" = 1'-0\")")))?;
        if let Some(u) = unit {
            s.units_per_pt *= s.unit.points_per_unit() / u.points_per_unit();
            s.unit = u;
        }
        s
    } else {
        let (Some(pts), Some(distance)) = (a.pts, a.distance) else {
            return Err(Fail::usage("say the scale: --ratio SPEC, or --pts PT --distance DIST --unit UNIT"));
        };
        let unit = unit.unwrap_or_default();
        Scale::from_calibration(pts, distance, unit)
            .ok_or_else(|| Fail::usage("--pts and --distance must be positive numbers, with --unit pt, in, ft, ft-in, mm, cm, m or yd"))?
    };
    if !scale.is_valid() {
        return Err(Fail::usage("the drawing scale is not valid"));
    }
    edit_each("scale set", &a.files, g, |_, doc| {
        let pages = parse_pages(&a.pages, doc.page_count(), false)?;
        let updated = match doc.apply(Op::SetPageScale { pages: pages.clone(), scale: Some(scale.clone()), date: annots::stamp().1 }).map_err(Fail::from)? {
            OpResult::Count(n) => n,
            _ => 0,
        };
        let details = serde_json::json!({
            "pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
            "updated": updated,
            "ratio": scale.display_label(),
            "unit": scale.unit.as_str(),
            "units_per_pt": scale.units_per_pt,
        });
        Ok((SaveOptions::default(), details, vec![]))
    })
}

fn scale_clear(a: &ScaleClearArgs, g: &Global) -> Result<(), Fail> {
    edit_each("scale clear", &a.files, g, |_, doc| {
        let pages = parse_pages(&a.pages, doc.page_count(), false)?;
        let updated = match doc.apply(Op::SetPageScale { pages: pages.clone(), scale: None, date: annots::stamp().1 }).map_err(Fail::from)? {
            OpResult::Count(n) => n,
            _ => 0,
        };
        let details = serde_json::json!({
            "pages": pages.iter().map(|p| p + 1).collect::<Vec<_>>(),
            "updated": updated,
        });
        Ok((SaveOptions::default(), details, vec![]))
    })
}

// ---- measure ----

#[derive(Args, Debug)]
pub struct MeasureArgs {
    #[command(subcommand)]
    pub action: MeasureAction,
}

#[derive(Subcommand, Debug)]
pub enum MeasureAction {
    /// Add a measurement annotation: a length, perimeter, area or count.
    Add(MeasureAddArgs),
    /// Set the review status of a measurement annotation.
    Status(MeasureStatusArgs),
}

#[derive(Args, Debug)]
pub struct MeasureAddArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// What it measures: length, perimeter, area or count.
    #[arg(long, value_name = "KIND")]
    pub kind: String,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// Points in page space: `x,y;x,y...`.
    #[arg(long, value_name = "POINTS")]
    pub points: String,
    /// The subject (`/Subj`), grouping count measurements.
    #[arg(long)]
    pub subject: Option<String>,
    /// Its label.
    #[arg(long)]
    pub label: Option<String>,
    /// Depth for an area's volume, in the scale's unit.
    #[arg(long)]
    pub depth: Option<f64>,
    /// Unit for an uncalibrated measurement: pt, in, ft, ft-in, mm, cm, m or yd.
    #[arg(long, value_name = "UNIT")]
    pub unit: Option<String>,
    /// Its colour: a name or #rrggbb.
    #[arg(long)]
    pub color: Option<String>,
    /// Review status: none, accepted, rejected, completed or cancelled.
    #[arg(long)]
    pub status: Option<String>,
    /// The author (`/T`).
    #[arg(long)]
    pub author: Option<String>,
}

#[derive(Args, Debug)]
pub struct MeasureStatusArgs {
    #[command(flatten)]
    pub files: EditFiles,
    /// The page (1-based).
    #[arg(short, long)]
    pub page: usize,
    /// The annotation's 0-based index on the page (as takeoff's `annot_index`).
    #[arg(long)]
    pub index: usize,
    /// Review status: none, accepted, rejected, completed or cancelled.
    #[arg(long)]
    pub status: String,
}

pub fn measure(a: &MeasureArgs, g: &Global) -> Result<(), Fail> {
    match &a.action {
        MeasureAction::Add(a) => measure_add(a, g),
        MeasureAction::Status(a) => measure_status(a, g),
    }
}

fn measure_add(a: &MeasureAddArgs, g: &Global) -> Result<(), Fail> {
    let kind = parse_kind(&a.kind)?;
    let pts = parse_points(&a.points, "--points")?;
    let shape = measure_shape(kind, &pts)?;
    let color = color_of(a.color.as_deref())?;
    let status = match &a.status {
        Some(s) => parse_status(s)?,
        None => AnnotStatus::None,
    };
    let unit_arg = parse_unit(a.unit.as_deref())?;
    if let Some(d) = a.depth
        && (!d.is_finite() || d < 0.0)
    {
        return Err(Fail::usage("--depth must be zero or a positive number"));
    }
    let new_ref: Cell<Option<Ref>> = Cell::new(None);
    edit_each_saved(
        "measure add",
        &a.files,
        g,
        |_, doc| {
            let page = page_of(doc.page_count(), a.page)?;
            if unit_arg.is_some() && measure::page_scale(doc, page).is_some() {
                return Err(Fail::usage("--unit is only for uncalibrated pages; omit it to use the page scale or change the page scale first"));
            }
            let (page_scale, scale, unit) = match unit_arg {
                Some(u) => (None, None, u),
                None => match measure::page_scale(doc, page) {
                    Some(s) => {
                        let u = s.unit;
                        (Some(s.clone()), Some(s), u)
                    }
                    None => (None, None, Unit::In),
                },
            };
            let subject = a.subject.clone();
            let count_index = if kind == MeasureKind::Count {
                Some(measure::next_count_index(doc, subject.as_deref().unwrap_or("")))
            } else {
                None
            };
            let md = MeasureData {
                kind,
                scale,
                unit,
                depth: a.depth,
                label: a.label.clone(),
                count_index,
            };
            let contents = measure::label_lines(&shape, &md, page_scale.as_ref(), true).join("\n");
            let markup = Markup {
                shape: shape.clone(),
                color,
                opacity: 1.0,
                width: 2.0,
                contents: (!contents.is_empty()).then_some(contents),
                author: a.author.clone(),
                subject,
                measure: Some(md),
                status,
                ..Markup::default()
            };
            let (id, date) = annots::stamp();
            let OpResult::Annot(r) = doc.apply(Op::AddMarkup { page, markup: markup.clone(), id, date }).map_err(Fail::from)? else {
                return Err(Fail::usage("not an annotation"));
            };
            new_ref.set(Some(r));
            let rect = annots::bounds(&markup).map(|v| (v * 100.0).round() / 100.0);
            Ok((SaveOptions::default(), serde_json::json!({"page": a.page, "kind": kind.as_str(), "rect": rect}), vec![]))
        },
        |saved, details| {
            if let Some(r) = new_ref.take() {
                let (num, gn) = saved.saved_ref(r);
                details["id"] = serde_json::json!(format!("{num} {gn}"));
            }
        },
    )
}

fn measure_status(a: &MeasureStatusArgs, g: &Global) -> Result<(), Fail> {
    let status = parse_status(&a.status)?;
    edit_each("measure status", &a.files, g, |_, doc| {
        let page = page_of(doc.page_count(), a.page)?;
        let list = annots::list(doc, page).map_err(Fail::from)?;
        let entry = list
            .get(a.index)
            .ok_or_else(|| Fail::usage(format!("page {} has no annotation at index {}", a.page, a.index)))?;
        if entry.markup.is_none() {
            return Err(Fail::usage(format!(
                "the annotation at index {} on page {} isn't a markup (it is {})",
                a.index, a.page, entry.subtype
            )));
        }
        let date = annots::stamp().1;
        doc.apply(Op::SetAnnotMeta { page, annot: entry.annot, status: Some(status), subject: None, contents: None, date }).map_err(Fail::from)?;
        let details = serde_json::json!({"page": a.page, "index": a.index, "status": status.as_pdf_str()});
        Ok((SaveOptions::default(), details, vec![]))
    })
}
