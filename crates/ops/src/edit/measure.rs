//! Measurement scale (page viewport calibration), measurement geometry and formatting,
//! review states, and take-off extraction/CSV export.

use super::annots::{Markup, Shape};
use super::{EditDoc, PageGeom, rect_obj, rect_of};
use crate::pdf::{Dict, Obj, Ref};
use crate::util::{decode_text, encode_text, invalid};
use reader_core::Result;
use reader_core::measure::{
    AnnotStatus, MeasureData, MeasureKind, PRESETS, Scale, Unit, format_area, format_length, format_volume,
    polygon_area, polygon_perimeter, polyline_length, segment_length,
};
use serde::{Deserialize, Serialize};

/// The name of the scale viewport written in a page's `/VP` array.
pub const VIEWPORT_NAME: &str = "Page Scale";

fn number_format(c: f64, places: u32, unit: &str) -> Dict {
    // ISO 32000-1 Table 263: /F /D selects decimal display; /D is the rounding precision (10^places).
    let mut nf = Dict::new();
    nf.set("Type", Obj::name(b"NumberFormat"));
    nf.set("C", Obj::Real(c));
    nf.set("F", Obj::name(b"D"));
    nf.set("D", Obj::Int(10_i64.pow(places)));
    nf.set("U", Obj::Str(encode_text(unit)));
    nf
}

/// A rectilinear measure dictionary (ISO 32000-1 Tables 261–262) for `scale`, optionally with a
/// volume format when `depth` is positive.
pub fn measure_dict(scale: &Scale, depth: Option<f64>, unit: Unit) -> Dict {
    let c = scale.units_per_pt;
    // ISO 32000-1 Table 262: /X[0]/C converts from default user space (pt) to the /X unit, while
    // /D[0]/C converts from the leading /X unit and /A[0]/C from the leading /X unit squared
    // (repeating `c` in /D or `c * c` in /A would apply the scale twice in conforming readers).
    let to_unit = if unit == scale.unit { 1.0 } else { scale.unit.points_per_unit() / unit.points_per_unit() };
    let mut d = Dict::new();
    d.set("Type", Obj::name(b"Measure"));
    d.set("Subtype", Obj::name(b"RL"));
    let ratio = if scale.ratio_label.is_empty() { scale.display_label() } else { scale.ratio_label.clone() };
    d.set("R", Obj::Str(encode_text(&ratio)));
    d.set("X", Obj::Array(vec![Obj::Dict(number_format(c, 2, scale.unit.pdf_label()))]));
    d.set("D", Obj::Array(vec![Obj::Dict(number_format(to_unit, 2, unit.pdf_label()))]));
    d.set("A", Obj::Array(vec![Obj::Dict(number_format(to_unit * to_unit, 2, unit.area_ascii()))]));
    if depth.is_some_and(|v| v.is_finite() && v > 0.0) {
        d.set("V", Obj::Array(vec![Obj::Dict(number_format(to_unit * to_unit * to_unit, 3, unit.volume_ascii()))]));
    }
    // Store exact shortest IEEE-754 string alongside /C (which the writer formats to 6 decimals).
    d.set("ReaderScale", Obj::Str(c.to_string().into_bytes()));
    if scale.unit == Unit::FtIn {
        d.set("ReaderUnit", Obj::Name(scale.unit.as_str().as_bytes().to_vec()));
    }
    d
}

fn first_format(doc: &EditDoc, d: &Dict, key: &[u8]) -> Option<Dict> {
    let value = doc.dget(d, key)?;
    match value {
        Obj::Array(a) => {
            let first = a.first()?;
            doc.resolve(first).as_dict().cloned()
        }
        Obj::Dict(nf) => Some(nf),
        _ => None,
    }
}

fn pdf_text(doc: &EditDoc, d: &Dict, key: &[u8]) -> Option<String> {
    match doc.dget(d, key)? {
        Obj::Str(s) => Some(decode_text(&s)),
        Obj::Name(n) => Some(String::from_utf8_lossy(&n).into_owned()),
        _ => None,
    }
}

fn parse_unit_label(s: &str) -> Option<Unit> {
    let t = s.trim();
    if let Some(u) = Unit::parse(t) {
        return Some(u);
    }
    for suffix in ["^2", "^3", "\u{00b2}", "\u{00b3}"] {
        if let Some(base) = t.strip_suffix(suffix)
            && let Some(u) = Unit::parse(base)
        {
            return Some(u);
        }
    }
    None
}

/// Read the scale from a rectilinear measure dictionary.
pub fn parse_measure_dict(doc: &EditDoc, d: &Dict) -> Option<Scale> {
    if let Some(sub) = doc.dget(d, b"Subtype")
        && !sub.as_name().is_some_and(|n| n == b"RL")
    {
        return None;
    }
    let ratio = pdf_text(doc, d, b"R").filter(|r| !r.is_empty());
    let parsed = (|| -> Option<Scale> {
        // Only /X converts from default user space (pt); /D is relative to /X (ISO 32000-1 Table 262).
        let nf = first_format(doc, d, b"X")?;
        let reader_c = pdf_text(doc, d, b"ReaderScale")
            .and_then(|s| s.parse::<f64>().ok())
            .filter(|v| v.is_finite() && *v > 0.0);
        let field_c = match nf.get(b"C") {
            Some(Obj::Null) | None => None,
            Some(_) => Some(doc.dget(&nf, b"C").and_then(|o| o.as_f64()).unwrap_or(f64::NAN)),
        };
        let c = match (reader_c, field_c) {
            (Some(r), Some(cf)) if cf.is_finite() && cf > 0.0 && (r - cf).abs() <= 1e-5 * cf.abs().max(1.0) => r,
            (_, Some(cf)) if cf.is_finite() && cf > 0.0 => cf,
            (Some(r), None) => r,
            _ => return None,
        };
        if !c.is_finite() || c <= 0.0 {
            return None;
        }
        let unit_text = pdf_text(doc, d, b"ReaderUnit").or_else(|| pdf_text(doc, &nf, b"U"))?;
        let unit = parse_unit_label(&unit_text)?;
        let ratio_label = ratio.clone().or_else(|| {
            PRESETS
                .iter()
                .find(|p| p.unit == unit && (p.units_per_pt - c).abs() <= p.units_per_pt.abs() * 1e-6)
                .map(|p| p.label.to_string())
        }).unwrap_or_else(|| unit.as_str().to_string());
        let scale = Scale { units_per_pt: c, unit, ratio_label };
        scale.is_valid().then_some(scale)
    })();
    if parsed.is_some() {
        return parsed;
    }
    let r = ratio?;
    let scale = Scale::parse_ratio(&r)?;
    scale.is_valid().then_some(scale)
}

fn viewport_scale(doc: &EditDoc, value: &Obj) -> Option<Scale> {
    let obj = doc.resolve(value);
    let vp = obj.as_dict()?;
    let measure = doc.dget(vp, b"Measure")?;
    let m = measure.as_dict()?;
    if let Some(sub) = doc.dget(m, b"Subtype") {
        let name = sub.as_name()?;
        if name != b"RL" {
            return None;
        }
    }
    parse_measure_dict(doc, m)
}

fn viewport_named(doc: &EditDoc, value: &Obj) -> bool {
    let obj = doc.resolve(value);
    let Some(vp) = obj.as_dict() else { return false };
    pdf_text(doc, vp, b"Name").is_some_and(|n| n == VIEWPORT_NAME)
}

/// The page's calibrated scale, from its first rectilinear or named scale viewport.
pub fn page_scale(doc: &EditDoc, page: usize) -> Option<Scale> {
    let pr = doc.page(page).ok()?;
    let pd = doc.get_dict(pr)?;
    let vp = doc.dget(&pd, b"VP")?;
    let arr = vp.as_array()?;
    for v in arr {
        if viewport_named(doc, v)
            && let Some(scale) = viewport_scale(doc, v)
        {
            return Some(scale);
        }
    }
    arr.iter().find_map(|v| viewport_scale(doc, v))
}

fn is_scale_viewport(doc: &EditDoc, value: &Obj, visible: [f64; 4]) -> bool {
    if viewport_named(doc, value) {
        return true;
    }
    let obj = doc.resolve(value);
    let Some(vp) = obj.as_dict() else { return false };
    let Some(measure) = doc.dget(vp, b"Measure") else { return false };
    let Some(m) = measure.as_dict() else { return false };
    let rectilinear = match doc.dget(m, b"Subtype") {
        Some(sub) => sub.as_name() == Some(b"RL"),
        None => true,
    };
    rectilinear
        && doc
            .dget(vp, b"BBox")
            .and_then(|b| rect_of(doc, &b))
            .is_some_and(|b| (0..4).all(|i| (b[i] - visible[i]).abs() <= 1.0))
}

/// Set or clear the page scale on `pages`, recalculating every measurement annotation on them.
/// Returns the number of measurement annotations refreshed.
pub fn set_page_scale(doc: &mut EditDoc, pages: &[usize], scale: Option<&Scale>) -> Result<usize> {
    let (_, date) = super::annots::stamp();
    set_page_scale_at(doc, pages, scale, &date)
}

/// Set or clear the page scale at an operation's date; an empty date becomes a fixed epoch date.
pub fn set_page_scale_at(doc: &mut EditDoc, pages: &[usize], scale: Option<&Scale>, date: &str) -> Result<usize> {
    if let Some(s) = scale
        && !s.is_valid()
    {
        return Err(invalid("the page scale is not valid"));
    }
    let date = if date.trim().is_empty() { "D:19700101000000Z" } else { date };
    let mut updated = 0usize;
    for &page in pages {
        let pr = doc.page(page)?;
        let mut pd = doc.get_dict(pr).ok_or_else(|| invalid("page object missing"))?;
        let list = match pd.get(b"VP") {
            Some(Obj::Ref(r)) => doc.get(*r).and_then(|o| o.as_array().cloned()).unwrap_or_default(),
            Some(Obj::Array(a)) => a.clone(),
            _ => Vec::new(),
        };
        let geom = PageGeom::of(doc, pr);
        let visible = geom.visible();
        let mut out: Vec<Obj> = Vec::new();
        let mut placed = false;
        for entry in list {
            if !is_scale_viewport(doc, &entry, visible) {
                out.push(entry);
                continue;
            }
            let Some(s) = scale else { continue };
            if placed {
                continue;
            }
            let mut vp = doc.resolve(&entry).as_dict().cloned().unwrap_or_default();
            vp.set("Type", Obj::name(b"Viewport"));
            vp.set("Name", Obj::Str(encode_text(VIEWPORT_NAME)));
            vp.set("BBox", rect_obj(visible));
            vp.set("Measure", Obj::Dict(measure_dict(s, None, s.unit)));
            out.push(Obj::Dict(vp));
            placed = true;
        }
        if let Some(s) = scale
            && !placed
        {
            let mut vp = Dict::new();
            vp.set("Type", Obj::name(b"Viewport"));
            vp.set("BBox", rect_obj(geom.visible()));
            vp.set("Name", Obj::Str(encode_text(VIEWPORT_NAME)));
            vp.set("Measure", Obj::Dict(measure_dict(s, None, s.unit)));
            out.insert(0, Obj::Dict(vp));
        }
        // Replace the page's /VP entry instead of writing through a shared indirect array.
        if out.is_empty() {
            pd.remove(b"VP");
        } else {
            pd.set("VP", Obj::Array(out));
        }
        doc.set(pr, Obj::Dict(pd));

        let mut list = super::annots::list(doc, page)?;
        for a in &mut list {
            let Some(m) = &mut a.markup else { continue };
            let Some(md) = &mut m.measure else { continue };
            md.scale = scale.cloned();
            if let Some(s) = scale {
                if s.unit != md.unit
                    && let Some(depth) = md.depth.as_mut()
                {
                    *depth *= md.unit.points_per_unit() / s.unit.points_per_unit();
                }
                md.unit = s.unit;
            }
            let text = display_text(m, scale);
            m.contents = Some(text);
            super::annots::edit(doc, page, a.annot, m, date)?;
            updated += 1;
        }
    }
    Ok(updated)
}

fn display_text(m: &Markup, page_scale: Option<&Scale>) -> String {
    let Some(md) = m.measure.as_ref() else { return String::new() };
    label_lines(&m.shape, md, page_scale, true).join("\n")
}

/// The next count index for annotations with `subject`, case-insensitively trimmed.
pub fn next_count_index(doc: &EditDoc, subject: &str) -> u32 {
    let want = subject.trim();
    let mut max = 0u32;
    for page in 0..doc.page_count() {
        let Ok(list) = super::annots::list(doc, page) else { continue };
        for a in list {
            let Some(m) = a.markup else { continue };
            let Some(md) = m.measure else { continue };
            if md.kind != MeasureKind::Count {
                continue;
            }
            let subj = m.subject.as_deref().unwrap_or("").trim();
            if subj.eq_ignore_ascii_case(want) {
                max = max.max(md.count_index.unwrap_or(1));
            }
        }
    }
    max.saturating_add(1)
}

/// A measurement's computed values in its display unit.
#[derive(Clone, Debug, PartialEq)]
pub struct Computed {
    pub length: Option<f64>,
    pub area: Option<f64>,
    pub volume: Option<f64>,
    pub count: Option<u32>,
    pub unit: Unit,
    pub calibrated: bool,
}

fn raw_geometry(shape: &Shape) -> (Option<f64>, Option<f64>) {
    let ellipse_perimeter = |w: f64, h: f64| -> f64 {
        let (a, b) = (w / 2.0, h / 2.0);
        if a <= 0.0 || b <= 0.0 {
            return 0.0;
        }
        let t = ((a - b) / (a + b)).powi(2);
        std::f64::consts::PI * (a + b) * (1.0 + 3.0 * t / (10.0 + (4.0 - 3.0 * t).sqrt()))
    };
    match shape {
        Shape::Line { from, to, .. } => (Some(segment_length(*from, *to)), None),
        Shape::Arrow(a, b) => (Some(segment_length(*a, *b)), None),
        Shape::PolyLine(pts) => (Some(polyline_length(pts)), None),
        Shape::Polygon(pts) => (Some(polygon_perimeter(pts)), Some(polygon_area(pts).abs())),
        Shape::Ink(strokes) => {
            let len: f64 = strokes.iter().map(|s| polyline_length(s)).sum();
            (Some(len), None)
        }
        Shape::PressureInk(strokes) => {
            let len: f64 = strokes.iter().map(|s| {
                let pts: Vec<[f64; 2]> = s.iter().map(|p| [p[0], p[1]]).collect();
                polyline_length(&pts)
            }).sum();
            (Some(len), None)
        }
        Shape::Square(r) | Shape::Circle(r) => {
            let (w, h) = ((r[2] - r[0]).max(0.0), (r[3] - r[1]).max(0.0));
            let perim = if matches!(shape, Shape::Circle(_)) { ellipse_perimeter(w, h) } else { 2.0 * (w + h) };
            let area = if matches!(shape, Shape::Circle(_)) { std::f64::consts::PI * w * h / 4.0 } else { w * h };
            (Some(perim), Some(area))
        }
        _ => (None, None),
    }
}

/// Compute the length, area, volume and count of `shape` under `md` and the page scale.
pub fn compute(shape: &Shape, md: &MeasureData, page_scale: Option<&Scale>) -> Computed {
    let scale = md
        .scale
        .as_ref()
        .filter(|s| s.is_valid())
        .or_else(|| page_scale.filter(|s| s.is_valid()));
    let calibrated = scale.is_some();
    let unit = scale.map_or(md.unit, |s| s.unit);
    let scale = scale.cloned().unwrap_or_else(|| Scale::uncalibrated(unit));
    if md.kind == MeasureKind::Count {
        return Computed { length: None, area: None, volume: None, count: Some(md.count_index.unwrap_or(1)), unit, calibrated };
    }
    let (raw_len, raw_area) = raw_geometry(shape);
    let length = raw_len.map(|v| scale.length(v)).filter(|v| v.is_finite());
    let area = raw_area.map(|v| scale.area(v)).filter(|v| v.is_finite());
    let volume = area.and_then(|a| md.depth.filter(|d| d.is_finite() && *d > 0.0).map(|d| a * d)).filter(|v| v.is_finite());
    Computed { length, area, volume, count: None, unit, calibrated }
}

/// Concise on-page label lines for a measurement.
pub fn label_lines(shape: &Shape, md: &MeasureData, page_scale: Option<&Scale>, ascii: bool) -> Vec<String> {
    if md.kind == MeasureKind::Count {
        return vec![md.count_index.unwrap_or(1).to_string()];
    }
    let c = compute(shape, md, page_scale);
    let mut lines = Vec::new();
    match md.kind {
        MeasureKind::Length | MeasureKind::Perimeter => {
            if let Some(v) = c.length {
                lines.push(format_length(v, c.unit, ascii));
            }
        }
        MeasureKind::Area => {
            if let Some(v) = c.area {
                lines.push(format_area(v, c.unit, ascii));
            }
            if let Some(v) = c.volume {
                lines.push(format_volume(v, c.unit, ascii));
            }
        }
        MeasureKind::Count => {}
    }
    if let Some(label) = md.label.as_deref().filter(|l| !l.trim().is_empty()) {
        lines.insert(0, label.to_string());
    }
    lines
}

/// On-page label lines as a WinAnsi font draws them: ASCII primes, kept superscripts.
pub fn pdf_label_lines(shape: &Shape, md: &MeasureData, page_scale: Option<&Scale>) -> Vec<String> {
    label_lines(shape, md, page_scale, false)
        .into_iter()
        .map(|line| reader_core::measure::winansi_label(&line))
        .collect()
}

/// The review status stored on an annotation.
pub fn status_of(doc: &EditDoc, d: &Dict) -> AnnotStatus {
    if let Some(model) = pdf_text(doc, d, b"StateModel")
        && !model.trim().eq_ignore_ascii_case("Review")
    {
        return AnnotStatus::None;
    }
    pdf_text(doc, d, b"State").and_then(|s| AnnotStatus::parse(&s)).unwrap_or(AnnotStatus::None)
}

/// Write the review status onto an annotation dictionary, or remove it for `None`.
pub fn write_status(d: &mut Dict, status: AnnotStatus) {
    if status == AnnotStatus::None {
        let model = match d.get(b"StateModel") {
            Some(Obj::Str(s)) => Some(decode_text(s)),
            Some(Obj::Name(n)) => Some(String::from_utf8_lossy(n).into_owned()),
            _ => None,
        };
        if model.as_deref().is_some_and(|m| m.trim().eq_ignore_ascii_case("Review")) {
            d.remove(b"StateModel");
            d.remove(b"State");
        }
    } else {
        d.set("StateModel", Obj::Str(encode_text("Review")));
        d.set("State", Obj::Str(encode_text(status.as_pdf_str())));
    }
}

/// Whether an annotation is a reply or review-state child (it has `/IRT`).
pub fn is_reply_or_state(d: &Dict) -> bool {
    d.has(b"IRT")
}

/// One row of the take-off table.
#[derive(Clone, Debug, Serialize, Deserialize, schemars::JsonSchema)]
pub struct TakeoffRow {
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
    pub author: String,
    pub status: String,
    pub color: String,
    pub comments: String,
    pub modified: String,
}

fn hex_color(c: [f64; 3]) -> String {
    format!(
        "#{:02X}{:02X}{:02X}",
        (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * 255.0).round() as u8
    )
}

fn annotation_text(doc: &EditDoc, d: &Dict, key: &[u8]) -> Option<String> {
    match doc.dget(d, key)? {
        Obj::Str(s) => Some(decode_text(&s)),
        _ => None,
    }
}

/// Collect every measurement annotation in the document as a take-off row (1-based pages).
pub fn extract_takeoff(doc: &EditDoc) -> Result<Vec<TakeoffRow>> {
    let mut rows = Vec::new();
    for page in 0..doc.page_count() {
        let scale = page_scale(doc, page);
        let list = super::annots::list(doc, page)?;
        for (index, entry) in list.into_iter().enumerate() {
            let Some(m) = entry.markup else { continue };
            let Some(md) = m.measure.clone() else { continue };
            let Some(ad) = doc.get_dict(entry.annot) else { continue };
            if is_reply_or_state(&ad) {
                continue;
            }
            let c = compute(&m.shape, &md, scale.as_ref());
            let (value, unit_label) = match md.kind {
                MeasureKind::Length | MeasureKind::Perimeter => (c.length.filter(|v| v.is_finite()), c.unit.as_str().to_string()),
                MeasureKind::Area => (c.area.filter(|v| v.is_finite()), c.unit.area_ascii().to_string()),
                MeasureKind::Count => (c.count.map(|n| n as f64).filter(|v| v.is_finite()), String::new()),
            };
            let subject = m.subject.clone().or_else(|| annotation_text(doc, &ad, b"Subj")).unwrap_or_default();
            let author = m.author.clone().or_else(|| annotation_text(doc, &ad, b"T")).unwrap_or_default();
            let comments = m.contents.clone().or_else(|| annotation_text(doc, &ad, b"Contents")).unwrap_or_default();
            rows.push(TakeoffRow {
                page: page + 1,
                annot_index: index,
                kind: md.kind.as_str().to_string(),
                subject,
                label: md.label.clone().unwrap_or_default(),
                value,
                unit: unit_label,
                area: c.area.filter(|v| v.is_finite()),
                area_unit: c.unit.area_ascii().to_string(),
                volume: c.volume.filter(|v| v.is_finite()),
                volume_unit: c.unit.volume_ascii().to_string(),
                count: c.count,
                calibrated: c.calibrated,
                author,
                status: status_of(doc, &ad).as_pdf_str().to_string(),
                color: hex_color(m.color),
                comments,
                modified: annotation_text(doc, &ad, b"M").unwrap_or_default(),
            });
        }
    }
    Ok(rows)
}

fn formula_start(c: char) -> bool {
    matches!(c, '=' | '+' | '-' | '@' | '\t' | '\r')
}

/// RFC 4180 CSV field escaping, optionally neutralizing spreadsheet formulas in text fields.
pub fn csv_escape(s: &str, neutralize_formula: bool) -> String {
    let mut value = s.to_string();
    if neutralize_formula {
        let first = s.chars().next();
        let trimmed = s.trim_start().chars().next();
        if first.is_some_and(formula_start) || trimmed.is_some_and(formula_start) {
            value.insert(0, '\'');
        }
    }
    if value.contains(['"', ',', '\n', '\r']) {
        format!("\"{}\"", value.replace('"', "\"\""))
    } else {
        value
    }
}

fn csv_number(v: Option<f64>) -> String {
    match v.filter(|x| x.is_finite()) {
        Some(x) => {
            let s = format!("{x:.3}");
            let s = s.trim_end_matches('0').trim_end_matches('.').to_string();
            if s == "-0" || s.is_empty() { "0".to_string() } else { s }
        }
        None => String::new(),
    }
}

/// The take-off table as RFC 4180 CSV, with numeric fields kept as plain decimal numbers.
pub fn write_takeoff_csv(rows: &[TakeoffRow]) -> String {
    let mut out = String::from("Page,Type,Subject,Label,Value,Unit,Area,Volume,Count,Author,Status,Color,Comments\n");
    for row in rows {
        let fields = [
            row.page.to_string(),
            csv_escape(&row.kind, false),
            csv_escape(&row.subject, true),
            csv_escape(&row.label, true),
            csv_number(row.value),
            csv_escape(&row.unit, false),
            csv_number(row.area),
            csv_number(row.volume),
            row.count.map(|c| c.to_string()).unwrap_or_default(),
            csv_escape(&row.author, true),
            csv_escape(&row.status, false),
            csv_escape(&row.color, false),
            csv_escape(&row.comments, true),
        ];
        out.push_str(&fields.join(","));
        out.push('\n');
    }
    out
}

/// Change metadata and review state on an annotation of `page`.
pub fn set_annot_meta(
    doc: &mut EditDoc,
    page: usize,
    annot: Ref,
    status: Option<AnnotStatus>,
    subject: Option<String>,
    contents: Option<String>,
    date: &str,
) -> Result<()> {
    doc.page(page)?;
    if !super::annots::refs(doc, page).contains(&annot) {
        return Err(invalid(format!("that annotation isn't on page {}", page + 1)));
    }
    let mut a = doc.get_dict(annot).ok_or_else(|| invalid("annotation object missing"))?;
    let subtype = match a.get(b"Subtype").map(|o| doc.resolve(o)) {
        Some(Obj::Name(n)) => String::from_utf8_lossy(&n).into_owned(),
        _ => String::new(),
    };
    if matches!(subtype.as_str(), "Widget" | "Link" | "Popup" | "PrinterMark" | "TrapNet" | "Watermark")
        || reader_core::media::is_media_subtype(&subtype)
    {
        return Err(invalid("that annotation can't be edited as a markup"));
    }
    if let Some(status) = status {
        write_status(&mut a, status);
    }
    if let Some(subject) = subject {
        if subject.trim().is_empty() {
            a.remove(b"Subj");
        } else {
            a.set("Subj", Obj::Str(encode_text(&subject)));
        }
    }
    if let Some(contents) = contents {
        if contents.is_empty() {
            a.remove(b"Contents");
        } else {
            a.set("Contents", Obj::Str(encode_text(&contents)));
        }
    }
    a.set("M", Obj::Str(super::annots::pdf_date(date).into_bytes()));
    doc.set(annot, Obj::Dict(a));
    Ok(())
}
