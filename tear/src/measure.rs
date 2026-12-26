//! Measurement scales and take-off: page scale viewports set from presets and calibrations,
//! cleared again, length, perimeter, area and count annotations added on rotated and cropped
//! pages, deleted, undone and redone, and saved copies written both whole and appended and
//! reopened to read back every page scale, geometry, annotation, take-off row and parsed CSV
//! row. The test keeps what a person expects the document to be (page by page: its scale and its
//! measurements, in the unit each was added in) and checks the live document and every reopened
//! save against it after every step.
//!
//! --plant-bug: a saved copy loses its pages' scale viewports when it is reopened, so every page
//! comes back uncalibrated. By --bug-name, "measure-recalc-skipped": setting or clearing a page's
//! scale leaves its measurement annotations on the old scale and label; "measure-undo-stale-vp":
//! undoing a scale edit brings the old annotations back but leaves the page's newer scale
//! viewport in place.

use crate::common;
use reader_core::measure::{MeasureData, MeasureKind, PRESETS, Scale, Unit};
use reader_ops::Bytes;
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::measure;
use reader_ops::edit::{self as edit, EditDoc, Op, PageGeom, SaveMode, SaveOptions};
use reader_ops::pdf::Obj;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::sync::Arc;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

/// Planted in this host, not in production: a saved copy loses its scale viewports.
const BUG: &str = "measure-scale-not-persisted";
/// Planted in this host: changing a scale leaves measurement annotations unrecalculated.
const BUG_RECALC: &str = "measure-recalc-skipped";
/// Planted in this host: undo restores the annotations but keeps the newer scale viewport.
const BUG_UNDO: &str = "measure-undo-stale-vp";
const HOST: &str = "measure";
const DATE: &str = "D:20261224000000Z";
const SUBJECTS: [&str; 4] = ["Door", "Window", "Outlet", "Door, \"Main\""];
const CSV_HEADER: &str = "Page,Type,Subject,Label,Value,Unit,Area,Volume,Count,Author,Status,Color,Comments";
const UNIT_COUNT: usize = 8;
/// Unit names in reader-core's Unit::ALL order.
const UNIT_NAMES: [&str; UNIT_COUNT] = ["pt", "in", "ft", "ft-in", "mm", "cm", "m", "yd"];
const AREA_UNITS: [&str; UNIT_COUNT] = ["pt^2", "in^2", "ft^2", "ft^2", "mm^2", "cm^2", "m^2", "yd^2"];
const VOLUME_UNITS: [&str; UNIT_COUNT] = ["pt^3", "in^3", "ft^3", "ft^3", "mm^3", "cm^3", "m^3", "yd^3"];
const CAL_PT: [f64; 3] = [50.0, 100.0, 120.0];
const CAL_REAL: [f64; 3] = [4.0, 10.0, 25.0];
const LENGTH_STEPS: [(f64, f64); 4] = [(30.0, 40.0), (60.0, 0.0), (0.0, 25.0), (24.0, 18.0)];
const PERIM_STEPS: [(f64, f64); 4] = [(50.0, 30.0), (70.0, 20.0), (40.0, 45.0), (60.0, 25.0)];
const AREA_STEPS: [(f64, f64, f64); 4] = [(40.0, 30.0, 0.0), (60.0, 45.0, 8.0), (80.0, 50.0, 12.0), (25.0, 25.0, 4.0)];
/// Short labels carrying commas and quotes so CSV escaping is exercised in every save while
/// their on-page pills stay inside the smallest page.
const LABELS: [&str; 4] = ["A,B", "C\"D", "E,F", "G,H"];

#[derive(Clone, Copy, Debug)]
struct PageSpec {
    media: [f64; 4],
    crop: Option<[f64; 4]>,
    rotate: i32,
}

/// Four pages: every quarter turn, a cropped first page and a cropped last page with a non-zero
/// crop origin. Every shape the test adds stays inside the smallest displayed page.
const PAGE_SPECS: [PageSpec; 4] = [
    PageSpec { media: [0.0, 0.0, 420.0, 520.0], crop: Some([18.0, 12.0, 402.0, 508.0]), rotate: 0 },
    PageSpec { media: [0.0, 0.0, 380.0, 520.0], crop: None, rotate: 90 },
    PageSpec { media: [0.0, 0.0, 420.0, 480.0], crop: None, rotate: 180 },
    PageSpec { media: [0.0, 0.0, 612.0, 792.0], crop: Some([36.0, 24.0, 576.0, 768.0]), rotate: 270 },
];

fn hundredths(v: f64) -> i64 {
    (v * 100.0).round() as i64
}

fn fixture_pdf() -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count {} >>", PAGE_SPECS.len()),
    ];
    for spec in PAGE_SPECS {
        let m = spec.media;
        let crop = match spec.crop {
            Some(c) => format!(" /CropBox [{} {} {} {}]", c[0], c[1], c[2], c[3]),
            None => String::new(),
        };
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [{} {} {} {}]{crop} /Rotate {} /Resources << >> >>",
            m[0], m[1], m[2], m[3], spec.rotate
        ));
    }
    common::pdf(&objs)
}

fn geom_obs(g: &PageGeom) -> GeomObs {
    let (w, h) = g.size();
    GeomObs {
        size: [hundredths(w), hundredths(h)],
        rotate: g.rotate,
        crop: g.crop.map(hundredths),
    }
}

fn expected_geoms() -> Vec<GeomObs> {
    PAGE_SPECS
        .iter()
        .map(|spec| {
            let m = spec.media;
            let c = spec.crop.unwrap_or(m);
            let mut v = [c[0].max(m[0]), c[1].max(m[1]), c[2].min(m[2]), c[3].min(m[3])];
            if v[2] - v[0] < 1.0 || v[3] - v[1] < 1.0 {
                v = m;
            }
            let (w, h) = (v[2] - v[0], v[3] - v[1]);
            let rot = spec.rotate.rem_euclid(360) / 90 * 90;
            let size = if rot % 180 == 90 {
                [hundredths(h), hundredths(w)]
            } else {
                [hundredths(w), hundredths(h)]
            };
            GeomObs { size, rotate: rot, crop: c.map(hundredths) }
        })
        .collect()
}

/// Every page's displayed size from `geom` must equal the fixture's own geometry.
fn check_geoms(tag: &str, expected: &[GeomObs], observed: &[GeomObs]) -> Result<(), Failure> {
    expect_eq!(&format!("{tag}-page-count"), observed.len(), expected.len());
    for (p, (e, o)) in expected.iter().zip(observed.iter()).enumerate() {
        if o != e {
            return Err(Failure::assert(
                &format!("{tag}-page-geometry"),
                format!("page {p}: geometry {o:?} != expected {e:?}"),
            ));
        }
    }
    Ok(())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Kind {
    Length,
    Perimeter,
    Area,
    Count,
}

impl Kind {
    fn label(self) -> &'static str {
        match self {
            Kind::Length => "length",
            Kind::Perimeter => "perimeter",
            Kind::Area => "area",
            Kind::Count => "count",
        }
    }
}

fn label_for(page: usize, kind: Kind) -> String {
    match kind {
        Kind::Length => LABELS[page % LABELS.len()].to_string(),
        Kind::Perimeter => LABELS[(page + 1) % LABELS.len()].to_string(),
        Kind::Area => LABELS[(page + 2) % LABELS.len()].to_string(),
        Kind::Count => String::new(),
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ScaleM {
    pub units_per_pt: f64,
    pub unit_idx: usize,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct AnnotM {
    pub kind: Kind,
    pub scale: Option<ScaleM>,
    pub unit_idx: usize,
    pub depth: Option<f64>,
    pub subject: String,
    pub label: String,
    pub count_index: Option<u32>,
    pub dx: f64,
    pub dy: f64,
    pub w: f64,
    pub h: f64,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct PageM {
    pub scale: Option<ScaleM>,
    pub annots: Vec<AnnotM>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Snap {
    pub pages: Vec<PageM>,
    #[serde(default)]
    pub rewrite: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct State {
    pub pages: Vec<PageM>,
    #[serde(default)]
    pub rewrite: bool,
    pub undo: Vec<Snap>,
    pub redo: Vec<Snap>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    SetScale { pages: Vec<usize>, preset_idx: usize },
    Calibrate { page: usize, pt_dist: f64, real_dist: f64, unit_idx: usize },
    ClearScale { page: usize },
    AddLength { page: usize, dx: f64, dy: f64 },
    AddPerimeter { page: usize, w: f64, h: f64 },
    AddArea { page: usize, w: f64, h: f64, depth: f64 },
    AddCount { page: usize, subject_idx: usize },
    DeleteLast,
    ScaleRoundtrip { page: usize, preset_idx: usize },
    Undo,
    Redo,
    SaveReload,
    SaveReloadDefault,
    SaveReloadIncremental,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Done,
    Reloaded { shown: Shown, mode: String },
    Refused(String),
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct ScaleObs {
    pub units_per_pt: f64,
    pub unit: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct AnnotObs {
    pub kind: String,
    pub scale: Option<ScaleObs>,
    pub unit: String,
    pub depth: Option<f64>,
    pub subject: String,
    pub label: String,
    pub count_index: Option<u32>,
    pub rect: [i64; 4],
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct RowObs {
    pub page: usize,
    pub annot_index: usize,
    pub kind: String,
    pub subject: String,
    pub label: String,
    pub value: Option<f64>,
    pub unit: String,
    pub area: Option<f64>,
    pub area_unit: String,
    pub volume: Option<f64>,
    pub volume_unit: String,
    pub count: Option<u32>,
    pub calibrated: bool,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct CsvRow {
    pub page: usize,
    pub kind: String,
    pub subject: String,
    pub label: String,
    pub value: Option<f64>,
    pub unit: String,
    pub area: Option<f64>,
    pub volume: Option<f64>,
    pub count: Option<u32>,
    pub author: String,
    pub status: String,
    pub color: String,
    pub comments: String,
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq, Eq)]
pub struct GeomObs {
    pub size: [i64; 2],
    pub rotate: i32,
    pub crop: [i64; 4],
}

#[derive(Clone, Debug, Serialize, Deserialize, Default, PartialEq)]
pub struct Shown {
    pub geoms: Vec<GeomObs>,
    pub scales: Vec<Option<ScaleObs>>,
    pub annots: Vec<Vec<AnnotObs>>,
    pub rows: Vec<RowObs>,
    pub csv_header: String,
    pub csv_rows: usize,
    pub csv_data: Vec<CsvRow>,
    pub can_undo: bool,
    pub can_redo: bool,
    pub history: usize,
}

fn unit_at(idx: usize) -> Unit {
    Unit::ALL[idx % Unit::ALL.len()]
}

fn unit_index(unit: Unit) -> usize {
    Unit::ALL.iter().position(|u| *u == unit).unwrap_or(1)
}

fn default_unit_idx() -> usize {
    unit_index(Unit::In)
}

/// Points in one unit, as the uncalibrated 1:1 page scale is defined by the core.
fn unit_points(idx: usize) -> f64 {
    match unit_at(idx) {
        Unit::Pt => 1.0,
        Unit::In => 72.0,
        Unit::Ft | Unit::FtIn => 864.0,
        Unit::Mm => 72.0 / 25.4,
        Unit::Cm => 72.0 / 2.54,
        Unit::M => 72.0 / 0.0254,
        Unit::Yd => 2592.0,
    }
}

fn preset_scale(idx: usize) -> ScaleM {
    let p = &PRESETS[idx % PRESETS.len()];
    ScaleM { units_per_pt: p.units_per_pt, unit_idx: unit_index(p.unit) }
}

fn calib_scale(pt_dist: f64, real_dist: f64, unit_idx: usize) -> ScaleM {
    ScaleM { units_per_pt: real_dist / pt_dist, unit_idx: unit_idx % UNIT_COUNT }
}

fn same_scale(a: Option<&ScaleM>, b: Option<&ScaleM>) -> bool {
    match (a, b) {
        (None, None) => true,
        (Some(a), Some(b)) => a.unit_idx == b.unit_idx && a.units_per_pt.to_bits() == b.units_per_pt.to_bits(),
        _ => false,
    }
}

fn apply_scale(page: &mut PageM, scale: Option<ScaleM>) {
    page.scale = scale.clone();
    for a in &mut page.annots {
        a.scale = scale.clone();
        if let Some(s) = &scale {
            if s.unit_idx != a.unit_idx
                && let Some(d) = a.depth.as_mut()
            {
                *d *= unit_points(a.unit_idx) / unit_points(s.unit_idx);
            }
            a.unit_idx = s.unit_idx;
        }
    }
}

fn model_next_count_index(state: &State, subject: &str) -> u32 {
    let want = subject.trim();
    let mut max = 0u32;
    for page in &state.pages {
        for a in &page.annots {
            if a.kind == Kind::Count && a.subject.trim().eq_ignore_ascii_case(want) {
                max = max.max(a.count_index.unwrap_or(1));
            }
        }
    }
    max.saturating_add(1)
}

/// The raw length of a perimeter (a three-point open polyline: width, then height).
fn perimeter_length(w: f64, h: f64) -> f64 {
    w + h
}

fn expected_rows(state: &State) -> Vec<RowObs> {
    let mut out = Vec::new();
    for (p, page) in state.pages.iter().enumerate() {
        for (i, a) in page.annots.iter().enumerate() {
            let eff = a.scale.as_ref().or(page.scale.as_ref());
            let calibrated = eff.is_some();
            let unit_idx = eff.map_or(a.unit_idx, |s| s.unit_idx);
            let upp = eff.map_or(1.0 / unit_points(unit_idx), |s| s.units_per_pt);
            let (value, unit, area, area_unit, volume, volume_unit, count) = match a.kind {
                Kind::Length => {
                    let len = a.dx.hypot(a.dy) * upp;
                    (
                        Some(len),
                        UNIT_NAMES[unit_idx].to_string(),
                        None,
                        AREA_UNITS[unit_idx].to_string(),
                        None,
                        VOLUME_UNITS[unit_idx].to_string(),
                        None,
                    )
                }
                Kind::Perimeter => {
                    let len = perimeter_length(a.w, a.h) * upp;
                    (
                        Some(len),
                        UNIT_NAMES[unit_idx].to_string(),
                        None,
                        AREA_UNITS[unit_idx].to_string(),
                        None,
                        VOLUME_UNITS[unit_idx].to_string(),
                        None,
                    )
                }
                Kind::Area => {
                    let ar = a.w * a.h * upp * upp;
                    let vol = a.depth.map(|d| ar * d);
                    (
                        Some(ar),
                        AREA_UNITS[unit_idx].to_string(),
                        Some(ar),
                        AREA_UNITS[unit_idx].to_string(),
                        vol,
                        VOLUME_UNITS[unit_idx].to_string(),
                        None,
                    )
                }
                Kind::Count => {
                    let n = a.count_index.unwrap_or(1);
                    (
                        Some(n as f64),
                        String::new(),
                        None,
                        AREA_UNITS[unit_idx].to_string(),
                        None,
                        VOLUME_UNITS[unit_idx].to_string(),
                        Some(n),
                    )
                }
            };
            out.push(RowObs {
                page: p + 1,
                annot_index: i,
                kind: a.kind.label().to_string(),
                subject: a.subject.clone(),
                label: a.label.clone(),
                value,
                unit,
                area,
                area_unit,
                volume,
                volume_unit,
                count,
                calibrated,
            });
        }
    }
    out
}

fn close(expected: f64, observed: f64, rel: f64) -> bool {
    if !expected.is_finite() || !observed.is_finite() {
        return expected == observed;
    }
    let scale = expected.abs().max(observed.abs()).max(1.0);
    (observed - expected).abs() <= rel * scale
}

fn check_scale(name: &str, p: usize, expected: Option<&ScaleM>, observed: Option<&ScaleObs>) -> Result<(), Failure> {
    match (expected, observed) {
        (None, None) => Ok(()),
        (Some(e), Some(o)) => {
            let unit = UNIT_NAMES[e.unit_idx];
            if o.unit != unit {
                return Err(Failure::assert(name, format!("page {p}: unit {} != {unit}", o.unit)));
            }
            if !close(e.units_per_pt, o.units_per_pt, 1e-5) {
                return Err(Failure::assert(
                    name,
                    format!("page {p}: scale {} per pt != {} per pt", o.units_per_pt, e.units_per_pt),
                ));
            }
            Ok(())
        }
        (Some(e), None) => Err(Failure::assert(name, format!("page {p}: no scale, expected {} per pt", e.units_per_pt))),
        (None, Some(o)) => Err(Failure::assert(
            name,
            format!("page {p}: scale {} {} per pt, expected none", o.units_per_pt, o.unit),
        )),
    }
}

fn check_annotation(tag: &str, p: usize, i: usize, e: &AnnotM, o: &AnnotObs) -> Result<(), Failure> {
    let name = format!("{tag}-annotation");
    let name = name.as_str();
    let at = format!("page {p} annotation {i}");
    if o.kind != e.kind.label() {
        return Err(Failure::assert(name, format!("{at}: kind {} != {}", o.kind, e.kind.label())));
    }
    if o.subject != e.subject {
        return Err(Failure::assert(name, format!("{at}: subject {:?} != {:?}", o.subject, e.subject)));
    }
    if o.label != e.label {
        return Err(Failure::assert(name, format!("{at}: label {:?} != {:?}", o.label, e.label)));
    }
    if o.count_index != e.count_index {
        return Err(Failure::assert(
            name,
            format!("{at}: count index {:?} != {:?}", o.count_index, e.count_index),
        ));
    }
    let unit = UNIT_NAMES[e.unit_idx];
    if o.unit != unit {
        return Err(Failure::assert(name, format!("{at}: unit {} != {unit}", o.unit)));
    }
    check_scale(name, p, e.scale.as_ref(), o.scale.as_ref())?;
    match (e.depth, o.depth) {
        (None, None) => {}
        (Some(ed), Some(od)) if close(ed, od, 1e-4) => {}
        (ed, od) => return Err(Failure::assert(name, format!("{at}: depth {:?} != {:?}", od, ed))),
    }
    Ok(())
}

fn row_fail(name: &str, at: &str, what: &str, expected: &str, observed: &str) -> Failure {
    Failure::assert(name, format!("{at} {what}: {observed} != {expected}"))
}

fn check_opt_number(name: &str, at: &str, what: &str, expected: Option<f64>, observed: Option<f64>) -> Result<(), Failure> {
    match (expected, observed) {
        (None, None) => Ok(()),
        (Some(e), Some(o)) if close(e, o, 1e-4) => Ok(()),
        (e, o) => Err(row_fail(name, at, what, &format!("{e:?}"), &format!("{o:?}"))),
    }
}

fn check_row(tag: &str, idx: usize, e: &RowObs, o: &RowObs) -> Result<(), Failure> {
    let name = format!("{tag}-takeoff-row");
    let name = name.as_str();
    let at = format!("row {idx} (page {})", e.page);
    if o.page != e.page {
        return Err(row_fail(name, &at, "page", &e.page.to_string(), &o.page.to_string()));
    }
    if o.annot_index != e.annot_index {
        return Err(row_fail(
            name,
            &at,
            "annotation index",
            &e.annot_index.to_string(),
            &o.annot_index.to_string(),
        ));
    }
    if o.kind != e.kind {
        return Err(row_fail(name, &at, "kind", &e.kind, &o.kind));
    }
    if o.subject != e.subject {
        return Err(row_fail(name, &at, "subject", &e.subject, &o.subject));
    }
    if o.label != e.label {
        return Err(row_fail(name, &at, "label", &e.label, &o.label));
    }
    if o.unit != e.unit {
        return Err(row_fail(name, &at, "unit", &e.unit, &o.unit));
    }
    if o.area_unit != e.area_unit {
        return Err(row_fail(name, &at, "area unit", &e.area_unit, &o.area_unit));
    }
    if o.volume_unit != e.volume_unit {
        return Err(row_fail(name, &at, "volume unit", &e.volume_unit, &o.volume_unit));
    }
    if o.count != e.count {
        return Err(row_fail(name, &at, "count", &format!("{:?}", e.count), &format!("{:?}", o.count)));
    }
    if o.calibrated != e.calibrated {
        return Err(row_fail(name, &at, "calibrated", &e.calibrated.to_string(), &o.calibrated.to_string()));
    }
    check_opt_number(name, &at, "value", e.value, o.value)?;
    check_opt_number(name, &at, "area", e.area, o.area)?;
    check_opt_number(name, &at, "volume", e.volume, o.volume)?;
    Ok(())
}

fn csv_close(expected: Option<f64>, observed: Option<f64>) -> bool {
    match (expected, observed) {
        (None, None) => true,
        (Some(e), Some(o)) if e.is_finite() && o.is_finite() => (e - o).abs() <= 0.0015,
        _ => false,
    }
}

fn check_csv_row(idx: usize, e: &RowObs, o: &CsvRow) -> Result<(), Failure> {
    let at = format!("CSV row {idx} (page {})", e.page);
    if o.page != e.page {
        return Err(row_fail("csv-row", &at, "page", &e.page.to_string(), &o.page.to_string()));
    }
    if o.kind != e.kind {
        return Err(row_fail("csv-row", &at, "type", &e.kind, &o.kind));
    }
    if o.subject != e.subject {
        return Err(row_fail("csv-row", &at, "subject", &e.subject, &o.subject));
    }
    if o.label != e.label {
        return Err(row_fail("csv-row", &at, "label", &e.label, &o.label));
    }
    if o.unit != e.unit {
        return Err(row_fail("csv-row", &at, "unit", &e.unit, &o.unit));
    }
    if o.count != e.count {
        return Err(row_fail("csv-row", &at, "count", &format!("{:?}", e.count), &format!("{:?}", o.count)));
    }
    if !csv_close(e.value, o.value) {
        return Err(row_fail("csv-row", &at, "value", &format!("{:?}", e.value), &format!("{:?}", o.value)));
    }
    if !csv_close(e.area, o.area) {
        return Err(row_fail("csv-row", &at, "area", &format!("{:?}", e.area), &format!("{:?}", o.area)));
    }
    if !csv_close(e.volume, o.volume) {
        return Err(row_fail("csv-row", &at, "volume", &format!("{:?}", e.volume), &format!("{:?}", o.volume)));
    }
    Ok(())
}

fn check_model(state: &State, shown: &Shown, tag: &str) -> Result<(), Failure> {
    let geoms = expected_geoms();
    check_geoms(tag, &geoms, &shown.geoms)?;
    expect_eq!(&format!("{tag}-scale-pages"), shown.scales.len(), state.pages.len());
    expect_eq!(&format!("{tag}-annot-pages"), shown.annots.len(), state.pages.len());
    for (p, page) in state.pages.iter().enumerate() {
        let expected_scale = page.scale.as_ref();
        let observed_scale = shown.scales.get(p).and_then(|s| s.as_ref());
        check_scale(&format!("{tag}-page-scale"), p, expected_scale, observed_scale)?;
        let observed_here = shown.annots.get(p).map(Vec::as_slice).unwrap_or(&[]);
        if observed_here.len() != page.annots.len() {
            return Err(Failure::assert(
                format!("{tag}-annot-count"),
                format!("page {p}: {} annotations != {}", observed_here.len(), page.annots.len()),
            ));
        }
        let page_size = geoms.get(p).map(|g| g.size).unwrap_or([100_000, 100_000]);
        for (i, (e, o)) in page.annots.iter().zip(observed_here.iter()).enumerate() {
            check_annotation(tag, p, i, e, o)?;
            let inside =
                o.rect[0] >= -100 && o.rect[1] >= -100 && o.rect[2] <= page_size[0] + 100 && o.rect[3] <= page_size[1] + 100;
            if !inside {
                return Err(Failure::assert(
                    format!("{tag}-annot-in-bounds"),
                    format!("page {p} annotation {i} rect {:?} outside displayed size {page_size:?}", o.rect),
                ));
            }
        }
    }
    let expected_rows = expected_rows(state);
    expect_eq!(&format!("{tag}-takeoff-rows"), shown.rows.len(), expected_rows.len());
    for (i, (e, o)) in expected_rows.iter().zip(shown.rows.iter()).enumerate() {
        check_row(tag, i, e, o)?;
    }
    expect_eq!(&format!("{tag}-csv-header"), shown.csv_header, CSV_HEADER);
    expect_eq!(&format!("{tag}-csv-rows"), shown.csv_rows, expected_rows.len());
    expect_eq!(&format!("{tag}-csv-parsed-rows"), shown.csv_data.len(), expected_rows.len());
    for (i, (e, o)) in expected_rows.iter().zip(shown.csv_data.iter()).enumerate() {
        check_csv_row(i, e, o)?;
    }
    expect_eq!(&format!("{tag}-history"), shown.history, state.undo.len());
    expect_eq!(&format!("{tag}-can-undo"), shown.can_undo, !state.undo.is_empty());
    expect_eq!(&format!("{tag}-can-redo"), shown.can_redo, !state.redo.is_empty());
    Ok(())
}

/// The CSV header and the number of data rows, counting newlines inside quoted fields as part of
/// their row.
fn csv_parts(csv: &str) -> (String, usize) {
    let header = csv.split('\n').next().unwrap_or_default().to_string();
    let mut quoted = false;
    let mut rows = 0usize;
    for ch in csv.chars() {
        match ch {
            '"' => quoted = !quoted,
            '\n' if !quoted => rows += 1,
            _ => {}
        }
    }
    (header, rows.saturating_sub(1))
}

/// RFC 4180 records: quoted fields keep commas, quotes (`""`) and newlines.
fn parse_csv_records(csv: &str) -> Result<Vec<Vec<String>>, String> {
    let mut records = Vec::new();
    let mut record = Vec::new();
    let mut field = String::new();
    let mut chars = csv.chars().peekable();
    let mut quoted = false;
    let mut any = false;
    while let Some(ch) = chars.next() {
        any = true;
        if quoted {
            if ch == '"' {
                if chars.peek() == Some(&'"') {
                    chars.next();
                    field.push('"');
                } else {
                    quoted = false;
                }
            } else {
                field.push(ch);
            }
            continue;
        }
        match ch {
            '"' if field.is_empty() => quoted = true,
            ',' => {
                record.push(std::mem::take(&mut field));
            }
            '\n' => {
                record.push(std::mem::take(&mut field));
                records.push(std::mem::take(&mut record));
                any = false;
            }
            '\r' if chars.peek() == Some(&'\n') => {}
            _ => field.push(ch),
        }
    }
    if quoted {
        return Err("the CSV has an unclosed quoted field".into());
    }
    if any || !field.is_empty() || !record.is_empty() {
        record.push(field);
        records.push(record);
    }
    Ok(records)
}

fn parse_opt_f64(s: &str) -> Result<Option<f64>, String> {
    if s.is_empty() {
        return Ok(None);
    }
    s.parse::<f64>().map(Some).map_err(|e| format!("number {s:?}: {e}"))
}

fn parse_csv(csv: &str) -> Result<(Vec<String>, Vec<CsvRow>), String> {
    let mut records = parse_csv_records(csv)?;
    if records.is_empty() {
        return Err("the CSV has no header".into());
    }
    let header = records.remove(0);
    let want_header: Vec<&str> = CSV_HEADER.split(',').collect();
    if header.len() != want_header.len() || header.iter().zip(want_header.iter()).any(|(a, b)| a != b) {
        return Err(format!("CSV header {header:?} != {want_header:?}"));
    }
    let mut rows = Vec::with_capacity(records.len());
    for (i, r) in records.into_iter().enumerate() {
        if r.len() != 13 {
            return Err(format!("CSV row {} has {} fields, expected 13", i + 1, r.len()));
        }
        let [page_s, kind, subject, label, value_s, unit, area_s, volume_s, count_s, author, status, color, comments] =
            <[String; 13]>::try_from(r).map_err(|r: Vec<String>| format!("CSV row {} field count {}", i + 1, r.len()))?;
        let page = page_s.parse::<usize>().map_err(|e| format!("CSV row {} page: {e}", i + 1))?;
        let value = parse_opt_f64(&value_s).map_err(|e| format!("CSV row {} value: {e}", i + 1))?;
        let area = parse_opt_f64(&area_s).map_err(|e| format!("CSV row {} area: {e}", i + 1))?;
        let volume = parse_opt_f64(&volume_s).map_err(|e| format!("CSV row {} volume: {e}", i + 1))?;
        let count = if count_s.is_empty() {
            None
        } else {
            Some(count_s.parse::<u32>().map_err(|e| format!("CSV row {} count: {e}", i + 1))?)
        };
        rows.push(CsvRow { page, kind, subject, label, value, unit, area, volume, count, author, status, color, comments });
    }
    Ok((header, rows))
}

fn shown_of(doc: &EditDoc) -> Result<Shown, Failure> {
    let page_count = doc.page_count();
    let mut geoms = Vec::with_capacity(page_count);
    let mut scales = Vec::with_capacity(page_count);
    let mut per_page = Vec::with_capacity(page_count);
    for p in 0..page_count {
        let pr = doc.page(p).map_err(|e| Failure::assert("page", e.to_string()))?;
        geoms.push(geom_obs(&PageGeom::of(doc, pr)));
        let scale = measure::page_scale(doc, p).map(|s| ScaleObs {
            units_per_pt: s.units_per_pt,
            unit: s.unit.as_str().to_string(),
        });
        scales.push(scale);
        let list = annots::list(doc, p).map_err(|e| Failure::assert("list-annots", e.to_string()))?;
        let mut here = Vec::new();
        for a in list {
            let Some(m) = a.markup else { continue };
            let Some(md) = m.measure.as_ref() else { continue };
            here.push(AnnotObs {
                kind: md.kind.as_str().to_string(),
                scale: md.scale.as_ref().map(|s| ScaleObs {
                    units_per_pt: s.units_per_pt,
                    unit: s.unit.as_str().to_string(),
                }),
                unit: md.unit.as_str().to_string(),
                depth: md.depth,
                subject: m.subject.clone().unwrap_or_default(),
                label: md.label.clone().unwrap_or_default(),
                count_index: md.count_index,
                rect: a.rect.map(hundredths),
            });
        }
        per_page.push(here);
    }
    let raw_rows = measure::extract_takeoff(doc).map_err(|e| Failure::assert("takeoff", e.to_string()))?;
    let csv = measure::write_takeoff_csv(&raw_rows);
    let (csv_header, csv_rows) = csv_parts(&csv);
    let (parsed_header, csv_data) =
        parse_csv(&csv).map_err(|e| Failure::assert("csv-parse", e))?;
    if parsed_header.join(",") != csv_header {
        return Err(Failure::assert("csv-header", format!("parsed header {parsed_header:?} != {csv_header:?}")));
    }
    let rows = raw_rows
        .into_iter()
        .map(|r| RowObs {
            page: r.page,
            annot_index: r.annot_index,
            kind: r.kind,
            subject: r.subject,
            label: r.label,
            value: r.value,
            unit: r.unit,
            area: r.area,
            area_unit: r.area_unit,
            volume: r.volume,
            volume_unit: r.volume_unit,
            count: r.count,
            calibrated: r.calibrated,
        })
        .collect();
    Ok(Shown {
        geoms,
        scales,
        annots: per_page,
        rows,
        csv_header,
        csv_rows,
        csv_data,
        can_undo: doc.can_undo(),
        can_redo: doc.can_redo(),
        history: doc.history().len(),
    })
}

pub struct Session {
    doc: EditDoc,
    scale_bug: bool,
    recalc_bug: bool,
    undo_bug: bool,
    calls: usize,
}

fn apply_set_scale(app: &mut Session, pages: Vec<usize>, scale: Option<Scale>) -> Result<(), Failure> {
    let old = if app.recalc_bug {
        let mut kept = Vec::new();
        for &p in &pages {
            let list = annots::list(&app.doc, p).map_err(|e| Failure::assert("list-annots", e.to_string()))?;
            for a in list {
                if let Some(m) = a.markup
                    && m.measure.is_some()
                {
                    kept.push((p, a.annot, m));
                }
            }
        }
        kept
    } else {
        Vec::new()
    };
    app.doc
        .apply(Op::SetPageScale { pages, scale, date: DATE.into() })
        .map_err(|e| Failure::assert("page-scale", e.to_string()))?;
    for (p, annot, m) in old {
        annots::edit(&mut app.doc, p, annot, &m, DATE).map_err(|e| Failure::assert("recalc-skip", e.to_string()))?;
    }
    Ok(())
}

fn measure_markup(shape: Shape, md: MeasureData, page_scale: Option<&Scale>) -> Markup {
    let contents = measure::label_lines(&shape, &md, page_scale, true).join("\n");
    Markup {
        shape,
        color: [0.15, 0.35, 0.85],
        opacity: 1.0,
        width: 1.5,
        contents: Some(contents),
        measure: Some(md),
        ..Markup::default()
    }
}

fn apply_add(app: &mut Session, page: usize, markup: Markup) -> Result<(), Failure> {
    let id = format!("m{}", app.calls);
    app.doc
        .apply(Op::AddMarkup { page, markup, id, date: DATE.into() })
        .map_err(|e| Failure::assert("add-markup", e.to_string()))?;
    Ok(())
}

fn shape_inside(app: &Session, page: usize, points: &[[f64; 2]]) -> Result<(), Failure> {
    let pr = app.doc.page(page).map_err(|e| Failure::assert("shape-page", e.to_string()))?;
    let (w, h) = PageGeom::of(&app.doc, pr).size();
    let ok = points
        .iter()
        .all(|p| p[0].is_finite() && p[1].is_finite() && p[0] >= 0.0 && p[1] >= 0.0 && p[0] <= w && p[1] <= h);
    if ok {
        Ok(())
    } else {
        Err(Failure::assert(
            "shape-in-bounds",
            format!("page {page}: shape {points:?} outside displayed page {w} x {h}"),
        ))
    }
}

fn vp_repr(doc: &EditDoc, page: usize) -> Result<Option<String>, Failure> {
    let pr = doc.page(page).map_err(|e| Failure::assert("vp-page", e.to_string()))?;
    let pd = doc.get_dict(pr).unwrap_or_default();
    match pd.get(b"VP") {
        Some(vp) => serde_json::to_string(vp)
            .map(Some)
            .map_err(|e| Failure::assert("vp-repr", e.to_string())),
        None => Ok(None),
    }
}

fn undo_with_bug(app: &mut Session) -> Result<(), Failure> {
    let saved: Vec<(usize, Option<Obj>)> = if app.undo_bug {
        let mut v = Vec::new();
        for p in 0..app.doc.page_count() {
            let pr = app.doc.page(p).map_err(|e| Failure::assert("undo-page", e.to_string()))?;
            let pd = app.doc.get_dict(pr).unwrap_or_default();
            v.push((p, pd.get(b"VP").cloned()));
        }
        v
    } else {
        Vec::new()
    };
    app.doc.undo().map_err(|e| Failure::assert("undo", e.to_string()))?;
    for (p, vp) in saved {
        let pr = app.doc.page(p).map_err(|e| Failure::assert("undo-page", e.to_string()))?;
        let mut pd = app.doc.get_dict(pr).unwrap_or_default();
        match vp {
            Some(v) => pd.set("VP", v),
            None => {
                pd.remove(b"VP");
            }
        }
        app.doc.set(pr, Obj::Dict(pd));
    }
    Ok(())
}

fn same_document_view(a: &Shown, b: &Shown) -> bool {
    a.geoms == b.geoms
        && a.scales == b.scales
        && a.annots == b.annots
        && a.rows == b.rows
        && a.csv_header == b.csv_header
        && a.csv_rows == b.csv_rows
        && a.csv_data == b.csv_data
}

fn check_mid_scale(shown: &Shown, page: usize, expected: &ScaleM) -> Result<(), Failure> {
    check_scale("scale-roundtrip-recalc", page, Some(expected), shown.scales.get(page).and_then(|s| s.as_ref()))?;
    for (i, a) in shown.annots.get(page).map(Vec::as_slice).unwrap_or(&[]).iter().enumerate() {
        check_scale(&format!("scale-roundtrip-annot-{i}"), page, Some(expected), a.scale.as_ref())?;
    }
    Ok(())
}

pub struct MeasureHost;

impl Host for MeasureHost {
    type App = Session;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Session, Failure> {
        let bytes = Bytes::Owned(fixture_pdf());
        let doc = edit::open(Arc::new(bytes), None, None).map_err(|e| Failure::assert("open", e.to_string()))?;
        let bug = |name: &str| ctx.bug.as_deref() == Some(name);
        Ok(Session {
            doc,
            scale_bug: bug(BUG),
            recalc_bug: bug(BUG_RECALC),
            undo_bug: bug(BUG_UNDO),
            calls: 0,
        })
    }

    fn act(&self, app: &mut Session, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.calls += 1;
        match action {
            Action::SetScale { pages, preset_idx } => {
                let scale = Scale::from_preset(&PRESETS[preset_idx % PRESETS.len()]);
                apply_set_scale(app, pages, Some(scale))?;
            }
            Action::Calibrate { page, pt_dist, real_dist, unit_idx } => {
                let unit = Unit::ALL[unit_idx % Unit::ALL.len()];
                let scale = Scale::from_calibration(pt_dist, real_dist, unit)
                    .ok_or_else(|| Failure::assert("calibrate", "the calibration is not valid"))?;
                apply_set_scale(app, vec![page], Some(scale))?;
            }
            Action::ClearScale { page } => {
                apply_set_scale(app, vec![page], None)?;
            }
            Action::AddLength { page, dx, dy } => {
                let from = [140.0, 120.0];
                let to = [140.0 + dx, 120.0 + dy];
                shape_inside(app, page, &[from, to])?;
                let ps = measure::page_scale(&app.doc, page);
                let unit = ps.as_ref().map(|s| s.unit).unwrap_or_default();
                let label = label_for(page, Kind::Length);
                let shape = Shape::Line {
                    from,
                    to,
                    start_end: LineEnding::None,
                    end_end: LineEnding::None,
                };
                let md = MeasureData {
                    kind: MeasureKind::Length,
                    scale: ps.clone(),
                    unit,
                    depth: None,
                    label: if label.is_empty() { None } else { Some(label) },
                    count_index: None,
                };
                let markup = measure_markup(shape, md, ps.as_ref());
                apply_add(app, page, markup)?;
            }
            Action::AddPerimeter { page, w, h } => {
                let pts = vec![[140.0, 180.0], [140.0 + w, 180.0], [140.0 + w, 180.0 + h]];
                shape_inside(app, page, &pts)?;
                let ps = measure::page_scale(&app.doc, page);
                let unit = ps.as_ref().map(|s| s.unit).unwrap_or_default();
                let label = label_for(page, Kind::Perimeter);
                let shape = Shape::PolyLine(pts);
                let md = MeasureData {
                    kind: MeasureKind::Perimeter,
                    scale: ps.clone(),
                    unit,
                    depth: None,
                    label: if label.is_empty() { None } else { Some(label) },
                    count_index: None,
                };
                let markup = measure_markup(shape, md, ps.as_ref());
                apply_add(app, page, markup)?;
            }
            Action::AddArea { page, w, h, depth } => {
                let pts = vec![[140.0, 150.0], [140.0 + w, 150.0], [140.0 + w, 150.0 + h], [140.0, 150.0 + h]];
                shape_inside(app, page, &pts)?;
                let ps = measure::page_scale(&app.doc, page);
                let unit = ps.as_ref().map(|s| s.unit).unwrap_or_default();
                let label = label_for(page, Kind::Area);
                let shape = Shape::Polygon(pts);
                let depth = if depth.is_finite() && depth > 0.0 { Some(depth) } else { None };
                let md = MeasureData {
                    kind: MeasureKind::Area,
                    scale: ps.clone(),
                    unit,
                    depth,
                    label: if label.is_empty() { None } else { Some(label) },
                    count_index: None,
                };
                let markup = measure_markup(shape, md, ps.as_ref());
                apply_add(app, page, markup)?;
            }
            Action::AddCount { page, subject_idx } => {
                let subject = SUBJECTS[subject_idx % SUBJECTS.len()];
                let square = [[50.0, 80.0], [70.0, 80.0], [70.0, 100.0], [50.0, 100.0]];
                shape_inside(app, page, &square)?;
                let count_index = measure::next_count_index(&app.doc, subject);
                let ps = measure::page_scale(&app.doc, page);
                let unit = ps.as_ref().map(|s| s.unit).unwrap_or_default();
                let shape = Shape::Square([50.0, 80.0, 70.0, 100.0]);
                let md = MeasureData {
                    kind: MeasureKind::Count,
                    scale: ps.clone(),
                    unit,
                    depth: None,
                    label: None,
                    count_index: Some(count_index),
                };
                let mut markup = measure_markup(shape, md, ps.as_ref());
                markup.subject = Some(subject.to_string());
                apply_add(app, page, markup)?;
            }
            Action::DeleteLast => {
                let mut found = None;
                for page in (0..app.doc.page_count()).rev() {
                    let list = annots::list(&app.doc, page).map_err(|e| Failure::assert("list-annots", e.to_string()))?;
                    if let Some(a) = list
                        .into_iter()
                        .rev()
                        .find(|a| a.markup.as_ref().is_some_and(|m| m.measure.is_some()))
                    {
                        found = Some((page, a.annot));
                        break;
                    }
                }
                let Some((page, annot)) = found else {
                    return Err(Failure::assert("delete-last", "there is no measurement annotation to delete"));
                };
                app.doc
                    .apply(Op::DeleteAnnots { items: vec![(page, annot)] })
                    .map_err(|e| Failure::assert("delete-last", e.to_string()))?;
            }
            Action::ScaleRoundtrip { page, preset_idx } => {
                let scale = Scale::from_preset(&PRESETS[preset_idx % PRESETS.len()]);
                let before_vp = vp_repr(&app.doc, page)?;
                let before = shown_of(&app.doc)?;
                apply_set_scale(app, vec![page], Some(scale))?;
                let expected = preset_scale(preset_idx);
                let mid_vp = vp_repr(&app.doc, page)?;
                let mid = shown_of(&app.doc)?;
                if mid_vp.is_none() {
                    return Err(Failure::assert("scale-roundtrip-vp", "set-page-scale left no /VP"));
                }
                check_mid_scale(&mid, page, &expected)?;
                undo_with_bug(app)?;
                let undone_vp = vp_repr(&app.doc, page)?;
                let undone = shown_of(&app.doc)?;
                if undone_vp != before_vp {
                    return Err(Failure::assert(
                        "scale-undo-vp",
                        format!("undo restored /VP {undone_vp:?}, expected {before_vp:?}"),
                    ));
                }
                if !same_document_view(&undone, &before) {
                    return Err(Failure::assert("scale-undo-values", "undo did not restore the pre-scale values"));
                }
                app.doc.redo().map_err(|e| Failure::assert("redo", e.to_string()))?;
                let redone_vp = vp_repr(&app.doc, page)?;
                let redone = shown_of(&app.doc)?;
                if redone_vp != mid_vp {
                    return Err(Failure::assert(
                        "scale-redo-vp",
                        format!("redo wrote /VP {redone_vp:?}, expected {mid_vp:?}"),
                    ));
                }
                if !same_document_view(&redone, &mid) {
                    return Err(Failure::assert("scale-redo-values", "redo did not restore the scaled values"));
                }
            }
            Action::Undo => {
                undo_with_bug(app)?;
            }
            Action::Redo => {
                app.doc.redo().map_err(|e| Failure::assert("redo", e.to_string()))?;
            }
            Action::SaveReload | Action::SaveReloadDefault | Action::SaveReloadIncremental => {
                let (mode, new_file, expect_mode) = match action {
                    Action::SaveReload => (SaveMode::Rewrite, true, Some("rewrite")),
                    Action::SaveReloadDefault => (SaveMode::Auto, false, None),
                    Action::SaveReloadIncremental => (SaveMode::Incremental, false, Some("incremental")),
                    _ => (SaveMode::Rewrite, true, Some("rewrite")),
                };
                let mut bytes = Vec::new();
                let report = match app
                    .doc
                    .save_to(&mut bytes, &SaveOptions { mode, new_file, ..Default::default() })
                {
                    Ok(r) => r,
                    Err(e) => {
                        if matches!(mode, SaveMode::Incremental) && e.message.contains("can't append an update") {
                            return Ok(Reply::Refused(e.message));
                        }
                        return Err(Failure::assert("to-bytes", e.message));
                    }
                };
                if let Some(want) = expect_mode
                    && report.mode != want
                {
                    return Err(Failure::assert("save-mode", format!("save mode {} != {want}", report.mode)));
                }
                let mut again =
                    edit::open(Arc::new(Bytes::Owned(bytes)), None, None).map_err(|e| Failure::assert("reopen", e.to_string()))?;
                if app.scale_bug {
                    for p in 0..again.page_count() {
                        let pr = again.page(p).map_err(|e| Failure::assert("reload-page", e.to_string()))?;
                        let mut pd = again.get_dict(pr).unwrap_or_default();
                        pd.remove(b"VP");
                        again.set(pr, Obj::Dict(pd));
                    }
                }
                let shown = shown_of(&again)?;
                expect_eq!("csv-header", shown.csv_header, CSV_HEADER);
                expect_eq!("csv-rows", shown.csv_rows, shown.rows.len());
                app.doc = again;
                return Ok(Reply::Reloaded { shown, mode: report.mode });
            }
        }
        Ok(Reply::Done)
    }

    fn observe(&self, app: &Session, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        Some(shown_of(&app.doc).map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }
}

pub struct MeasureTest;

impl Test for MeasureTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "measure".into(),
            description: Some(
                "Measurement page scales, calibration, length, perimeter, area and volume and count annotations on rotated and cropped pages, deletion, undo and redo, exact viewport restoration, and saved copies read back with their take-off table and parsed CSV rows".into(),
            ),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, MeasureHost)
    }

    fn state(&self) -> State {
        State {
            pages: PAGE_SPECS.iter().map(|_| PageM { scale: None, annots: Vec::new() }).collect(),
            rewrite: false,
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let mut c = Vec::new();
        let n = s.pages.len();
        let presets = PRESETS.len();
        let units = Unit::ALL.len();
        let base = w.seed.wrapping_add(w.step as u64);
        let has_annots = s.pages.iter().any(|p| !p.annots.is_empty());
        let scale_weight = if has_annots { 3 } else { 2 };
        for (i, page) in s.pages.iter().enumerate() {
            let sel = base.wrapping_add(i as u64) as usize;
            let preset = sel % presets;
            c.push(Choice::exact(Action::SetScale { pages: vec![i], preset_idx: preset }).weight(scale_weight));
            let pair = vec![i, (i + 2) % n];
            c.push(Choice::exact(Action::SetScale { pages: pair, preset_idx: (sel + 3) % presets }).weight(1));
            c.push(Choice::exact(Action::ScaleRoundtrip { page: i, preset_idx: (sel + 5) % presets }).weight(2));
            c.push(
                Choice::exact(Action::Calibrate {
                    page: i,
                    pt_dist: CAL_PT[sel % CAL_PT.len()],
                    real_dist: CAL_REAL[(sel + 1) % CAL_REAL.len()],
                    unit_idx: (sel + 2) % units,
                })
                .weight(scale_weight),
            );
            if page.scale.is_some() {
                c.push(Choice::exact(Action::ClearScale { page: i }).weight(1));
            }
            let (dx, dy) = LENGTH_STEPS[sel % LENGTH_STEPS.len()];
            c.push(Choice::exact(Action::AddLength { page: i, dx, dy }).weight(2));
            let (pw, ph) = PERIM_STEPS[sel % PERIM_STEPS.len()];
            c.push(Choice::exact(Action::AddPerimeter { page: i, w: pw, h: ph }).weight(2));
            let (aw, ah, ad) = AREA_STEPS[(sel + 1) % AREA_STEPS.len()];
            c.push(Choice::exact(Action::AddArea { page: i, w: aw, h: ah, depth: ad }).weight(2));
            c.push(Choice::exact(Action::AddCount { page: i, subject_idx: (sel + 2) % SUBJECTS.len() }).weight(2));
        }
        let all: Vec<usize> = (0..n).collect();
        let all_preset = (base.wrapping_add(4) % presets as u64) as usize;
        c.push(Choice::exact(Action::SetScale { pages: all, preset_idx: all_preset }).weight(1));
        if has_annots {
            c.push(Choice::exact(Action::DeleteLast).weight(1));
        }
        if !s.undo.is_empty() {
            let reverts_scale = s.undo.last().is_some_and(|snap| {
                snap.pages
                    .iter()
                    .zip(s.pages.iter())
                    .any(|(before, now)| !same_scale(before.scale.as_ref(), now.scale.as_ref()))
            });
            c.push(Choice::exact(Action::Undo).weight(if reverts_scale { 8 } else { 5 }));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(4));
        }
        let has_scale = s.pages.iter().any(|p| p.scale.is_some());
        c.push(Choice::exact(Action::SaveReload).weight(if has_scale { 5 } else { 1 }));
        c.push(Choice::exact(Action::SaveReloadDefault).weight(2));
        if !s.rewrite {
            c.push(Choice::exact(Action::SaveReloadIncremental).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let s = &mut *w.state;
        let before = s.pages.clone();
        let before_rewrite = s.rewrite;
        let mut edited = true;
        match &action {
            Action::SetScale { pages, preset_idx } => {
                let scale = preset_scale(*preset_idx);
                for &p in pages {
                    apply_scale(&mut s.pages[p], Some(scale.clone()));
                }
            }
            Action::Calibrate { page, pt_dist, real_dist, unit_idx } => {
                if !pt_dist.is_finite() || !real_dist.is_finite() || *pt_dist <= 0.0 || *real_dist <= 0.0 {
                    return Err(Failure::assert("calibrate", "the calibration is not valid"));
                }
                apply_scale(&mut s.pages[*page], Some(calib_scale(*pt_dist, *real_dist, *unit_idx)));
            }
            Action::ClearScale { page } => {
                apply_scale(&mut s.pages[*page], None);
            }
            Action::ScaleRoundtrip { page, preset_idx } => {
                let scale = preset_scale(*preset_idx);
                apply_scale(&mut s.pages[*page], Some(scale));
            }
            Action::AddLength { page, dx, dy } => {
                let p = &s.pages[*page];
                let unit_idx = p.scale.as_ref().map_or(default_unit_idx(), |sc| sc.unit_idx);
                let scale = p.scale.clone();
                s.pages[*page].annots.push(AnnotM {
                    kind: Kind::Length,
                    scale,
                    unit_idx,
                    depth: None,
                    subject: String::new(),
                    label: label_for(*page, Kind::Length),
                    count_index: None,
                    dx: *dx,
                    dy: *dy,
                    w: 0.0,
                    h: 0.0,
                });
            }
            Action::AddPerimeter { page, w, h } => {
                let p = &s.pages[*page];
                let unit_idx = p.scale.as_ref().map_or(default_unit_idx(), |sc| sc.unit_idx);
                let scale = p.scale.clone();
                s.pages[*page].annots.push(AnnotM {
                    kind: Kind::Perimeter,
                    scale,
                    unit_idx,
                    depth: None,
                    subject: String::new(),
                    label: label_for(*page, Kind::Perimeter),
                    count_index: None,
                    dx: 0.0,
                    dy: 0.0,
                    w: *w,
                    h: *h,
                });
            }
            Action::AddArea { page, w, h, depth } => {
                let p = &s.pages[*page];
                let unit_idx = p.scale.as_ref().map_or(default_unit_idx(), |sc| sc.unit_idx);
                let scale = p.scale.clone();
                let depth = if depth.is_finite() && *depth > 0.0 { Some(*depth) } else { None };
                s.pages[*page].annots.push(AnnotM {
                    kind: Kind::Area,
                    scale,
                    unit_idx,
                    depth,
                    subject: String::new(),
                    label: label_for(*page, Kind::Area),
                    count_index: None,
                    dx: 0.0,
                    dy: 0.0,
                    w: *w,
                    h: *h,
                });
            }
            Action::AddCount { page, subject_idx } => {
                let subject = SUBJECTS[subject_idx % SUBJECTS.len()];
                let count_index = model_next_count_index(s, subject);
                let p = &s.pages[*page];
                let unit_idx = p.scale.as_ref().map_or(default_unit_idx(), |sc| sc.unit_idx);
                let scale = p.scale.clone();
                s.pages[*page].annots.push(AnnotM {
                    kind: Kind::Count,
                    scale,
                    unit_idx,
                    depth: None,
                    subject: subject.to_string(),
                    label: String::new(),
                    count_index: Some(count_index),
                    dx: 0.0,
                    dy: 0.0,
                    w: 0.0,
                    h: 0.0,
                });
            }
            Action::DeleteLast => {
                let mut found = false;
                for page in s.pages.iter_mut().rev() {
                    if !page.annots.is_empty() {
                        page.annots.pop();
                        found = true;
                        break;
                    }
                }
                if !found {
                    return Err(Failure::assert("delete-last", "there is no measurement annotation to delete"));
                }
                // Removing an annotation removes data: the saved copy has to be rewritten whole.
                s.rewrite = true;
            }
            Action::Undo => {
                edited = false;
                let prev = s.undo.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                let now = Snap {
                    pages: std::mem::replace(&mut s.pages, prev.pages),
                    rewrite: std::mem::replace(&mut s.rewrite, prev.rewrite),
                };
                s.redo.push(now);
            }
            Action::Redo => {
                edited = false;
                let next = s.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                let now = Snap {
                    pages: std::mem::replace(&mut s.pages, next.pages),
                    rewrite: std::mem::replace(&mut s.rewrite, next.rewrite),
                };
                s.undo.push(now);
            }
            Action::SaveReload | Action::SaveReloadDefault | Action::SaveReloadIncremental => {
                edited = false;
                s.undo.clear();
                s.redo.clear();
                s.rewrite = false;
            }
        }
        if edited {
            s.undo.push(Snap { pages: before, rewrite: before_rewrite });
            s.redo.clear();
        }
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let action = sent.decode::<Action>()?;
        let reply: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        match (action, reply) {
            (Action::SaveReload, Reply::Reloaded { shown, mode }) => {
                expect_eq!("save-mode", mode, "rewrite");
                check_model(&*w.state, &shown, "reload")
            }
            (Action::SaveReloadIncremental, Reply::Reloaded { shown, mode }) => {
                expect_eq!("save-mode", mode, "incremental");
                check_model(&*w.state, &shown, "reload")
            }
            (Action::SaveReloadDefault, Reply::Reloaded { shown, mode }) => {
                ensure_save_mode(&mode)?;
                check_model(&*w.state, &shown, "reload")
            }
            (Action::SaveReload | Action::SaveReloadDefault | Action::SaveReloadIncremental, Reply::Refused(why)) => {
                Err(Failure::assert("save-refused", why))
            }
            (_, Reply::Reloaded { .. }) => Err(Failure::assert("reply", "unexpected reload readback")),
            (_, Reply::Refused(why)) => Err(Failure::assert("refused", why)),
            (_, Reply::Done) => Ok(()),
        }
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let shown: Result<Shown, String> =
            serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let shown = shown.map_err(|e| Failure::assert("read-measure", e))?;
        check_model(s, &shown, "live")
    }
}

fn ensure_save_mode(mode: &str) -> Result<(), Failure> {
    if mode == "rewrite" || mode == "incremental" {
        Ok(())
    } else {
        Err(Failure::assert("save-mode", format!("unexpected save mode {mode}")))
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(MeasureTest)]
}