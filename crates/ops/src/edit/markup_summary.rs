//! Markup list rows, CSV export and a multi-page PDF summary of a document's annotations.

use super::PageGeom;
use super::annots::{Markup, Shape, standard_code};
use super::fonts::{StandardFont, write_standard_font};
use super::{EditDoc, blank, stamp};
use crate::pdf::{Dict, Obj, Ref, SaveMode, SaveOptions};
use crate::util::decode_text;
use kurbo::Point;
use reader_core::Result;
use reader_core::measure::{
    AnnotStatus, MeasureKind, Unit, format_area, format_length, format_volume,
};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fmt::Write as _;

/// One annotation in the document's markup list.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct MarkupRow {
    pub page: usize,
    pub annot_index: usize,
    pub annot: Ref,
    pub subtype: String,
    pub kind: String,
    pub is_measurement: bool,
    pub measure_kind: Option<MeasureKind>,
    pub calibrated: bool,
    pub subject: String,
    pub label: String,
    pub contents: String,
    pub display_value: String,
    pub display_value_ascii: String,
    pub numeric_value: Option<f64>,
    pub unit: Option<Unit>,
    pub area: Option<f64>,
    pub volume: Option<f64>,
    pub count: Option<u32>,
    pub author: String,
    pub status: AnnotStatus,
    pub color: [f64; 3],
    pub color_hex: String,
    pub modified: String,
    pub rect: [f64; 4],
    pub editable: bool,
}

fn raw_text(doc: &EditDoc, d: &Dict, key: &[u8]) -> Option<String> {
    match doc.dget(d, key)? {
        Obj::Str(s) => Some(decode_text(&s)),
        _ => None,
    }
}

fn raw_numbers(doc: &EditDoc, o: &Obj) -> Vec<f64> {
    match doc.resolve(o) {
        Obj::Array(a) => a.iter().filter_map(|x| doc.resolve(x).as_f64()).collect(),
        _ => Vec::new(),
    }
}

fn raw_rect(doc: &EditDoc, d: &Dict) -> Option<[f64; 4]> {
    let v = raw_numbers(doc, d.get(b"Rect")?);
    (v.len() >= 4).then(|| [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
}

fn channel(x: f64) -> f64 {
    if x.is_finite() { x.clamp(0.0, 1.0) } else { 0.0 }
}

fn raw_color(doc: &EditDoc, d: &Dict) -> Option<[f64; 3]> {
    let v: Vec<f64> = raw_numbers(doc, d.get(b"C")?)
        .into_iter()
        .map(channel)
        .collect();
    match v.as_slice() {
        [g] => Some([*g, *g, *g]),
        [r, g, b] => Some([*r, *g, *b]),
        [c, m, y, k] => Some([
            (1.0 - *c) * (1.0 - *k),
            (1.0 - *m) * (1.0 - *k),
            (1.0 - *y) * (1.0 - *k),
        ]),
        _ => None,
    }
}

fn hex_color(c: [f64; 3]) -> String {
    format!(
        "#{:02X}{:02X}{:02X}",
        (c[0].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[1].clamp(0.0, 1.0) * 255.0).round() as u8,
        (c[2].clamp(0.0, 1.0) * 255.0).round() as u8
    )
}

fn to_page_rect(g: &PageGeom, r: [f64; 4]) -> [f64; 4] {
    let t = g.to_page();
    let ps = [(r[0], r[1]), (r[2], r[1]), (r[0], r[3]), (r[2], r[3])]
        .map(|(x, y)| t * Point::new(x, y));
    let xs = ps.map(|p| p.x);
    let ys = ps.map(|p| p.y);
    [
        xs.into_iter().fold(f64::INFINITY, f64::min),
        ys.into_iter().fold(f64::INFINITY, f64::min),
        xs.into_iter().fold(f64::NEG_INFINITY, f64::max),
        ys.into_iter().fold(f64::NEG_INFINITY, f64::max),
    ]
}

fn format_modified(raw: &str) -> String {
    let t = raw.trim();
    let stripped = t.strip_prefix("D:").unwrap_or(t);
    let digits: String = stripped.chars().take_while(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 12 {
        format!(
            "{}-{}-{} {}:{}",
            &digits[0..4],
            &digits[4..6],
            &digits[6..8],
            &digits[8..10],
            &digits[10..12]
        )
    } else if digits.len() >= 8 {
        format!("{}-{}-{}", &digits[0..4], &digits[4..6], &digits[6..8])
    } else {
        t.to_string()
    }
}

fn measurement_kind_label(kind: MeasureKind) -> &'static str {
    match kind {
        MeasureKind::Length => "Length",
        MeasureKind::Perimeter => "Perimeter",
        MeasureKind::Area => "Area",
        MeasureKind::Count => "Count",
    }
}

fn kind_label(subtype: &str, markup: Option<&Markup>, measure: Option<MeasureKind>) -> String {
    if let Some(kind) = measure {
        return measurement_kind_label(kind).to_string();
    }
    let mapped = if let Some(m) = markup {
        Some(match &m.shape {
            Shape::Highlight(_) => "Highlight",
            Shape::Underline(_) => "Underline",
            Shape::StrikeOut(_) => "StrikeOut",
            Shape::Squiggly(_) => "Squiggly",
            Shape::Note(_) => "Note",
            Shape::Ink(_) | Shape::PressureInk(_) => "Ink",
            Shape::Square(_) => "Rectangle",
            Shape::Arrow(..) => "Arrow",
            Shape::Line { .. } => "Line",
            Shape::FreeText { .. } => "FreeText",
            Shape::Circle(_) => "Circle",
            Shape::Polygon(_) => "Polygon",
            Shape::PolyLine(_) => "PolyLine",
            Shape::Caret(_) => "Caret",
        })
    } else {
        None
    };
    if let Some(kind) = mapped {
        return kind.to_string();
    }
    match subtype {
        "Text" => "Note".to_string(),
        "Square" => "Rectangle".to_string(),
        other => other.to_string(),
    }
}

/// Collect every markup annotation of doc, including stamps and foreign annotations.
pub fn extract_all_markups(doc: &EditDoc) -> Result<Vec<MarkupRow>> {
    let mut rows = Vec::new();
    for page in 0..doc.page_count() {
        let pr = doc.page(page)?;
        let geom = PageGeom::of(doc, pr);
        let Some(pd) = doc.get_dict(pr) else { continue };
        let Some(Obj::Array(items)) = doc.dget(&pd, b"Annots") else { continue };
        // The editable markup comes from annots::markup_of through annots::list; the raw
        // /Annots walk keeps original indices and covers entries the editor cannot edit.
        let mut editable: HashMap<Ref, Markup> = super::annots::list(doc, page)?
            .into_iter()
            .filter_map(|a| a.markup.map(|m| (a.annot, m)))
            .collect();
        let scale = super::measure::page_scale(doc, page);
        for (annot_index, item) in items.iter().enumerate() {
            let Some(annot) = item.as_ref() else { continue };
            let Some(dict) = doc.get_dict(annot) else { continue };
            let subtype = dict
                .name(b"Subtype")
                .map(|n| String::from_utf8_lossy(n).into_owned())
                .unwrap_or_default();
            if matches!(subtype.as_str(), "Popup" | "Link" | "Widget") {
                continue;
            }
            if super::measure::is_reply_or_state(&dict) {
                continue;
            }
            let markup = editable.remove(&annot);
            let subject = markup
                .as_ref()
                .and_then(|m| m.subject.clone())
                .or_else(|| raw_text(doc, &dict, b"Subj"))
                .unwrap_or_default();
            let label = markup
                .as_ref()
                .and_then(|m| m.measure.as_ref())
                .and_then(|md| md.label.clone())
                .unwrap_or_default();
            let contents = markup
                .as_ref()
                .and_then(|m| m.contents.clone())
                .or_else(|| raw_text(doc, &dict, b"Contents"))
                .unwrap_or_default();
            let author = markup
                .as_ref()
                .and_then(|m| m.author.clone())
                .or_else(|| raw_text(doc, &dict, b"T"))
                .unwrap_or_default();
            let status = markup
                .as_ref()
                .map_or_else(|| super::measure::status_of(doc, &dict), |m| m.status);
            let color = markup
                .as_ref()
                .map_or_else(|| raw_color(doc, &dict).unwrap_or([0.0; 3]), |m| m.color);
            let modified = raw_text(doc, &dict, b"M")
                .map(|s| format_modified(&s))
                .unwrap_or_default();
            let rect = raw_rect(doc, &dict)
                .map(|r| to_page_rect(&geom, r))
                .or_else(|| markup.as_ref().map(super::annots::bounds))
                .unwrap_or([0.0; 4]);

            let mut is_measurement = false;
            let mut measure_kind = None;
            let mut calibrated = false;
            let mut numeric_value = None;
            let mut unit = None;
            let mut area = None;
            let mut volume = None;
            let mut count = None;
            let mut display_value = String::new();
            let mut display_value_ascii = String::new();

            if let Some(m) = markup.as_ref()
                && let Some(md) = m.measure.as_ref()
            {
                is_measurement = true;
                measure_kind = Some(md.kind);
                let computed = super::measure::compute(&m.shape, md, scale.as_ref());
                calibrated = computed.calibrated;
                numeric_value = match md.kind {
                    MeasureKind::Length | MeasureKind::Perimeter => computed.length,
                    MeasureKind::Area => computed.area,
                    MeasureKind::Count => computed.count.map(f64::from),
                }
                .filter(|v| v.is_finite());
                unit = (md.kind != MeasureKind::Count).then_some(computed.unit);
                area = computed.area.filter(|v| v.is_finite());
                volume = computed.volume.filter(|v| v.is_finite());
                count = if md.kind == MeasureKind::Count {
                    computed.count
                } else {
                    None
                };
                let mut plain = md.clone();
                plain.label = None;
                let lines = super::measure::label_lines(&m.shape, &plain, scale.as_ref(), false);
                let lines_ascii = super::measure::label_lines(&m.shape, &plain, scale.as_ref(), true);
                display_value = lines.join(" / ");
                display_value_ascii = lines_ascii.join(" / ");
            }

            let kind = kind_label(&subtype, markup.as_ref(), measure_kind);
            rows.push(MarkupRow {
                page,
                annot_index,
                annot,
                subtype,
                kind,
                is_measurement,
                measure_kind,
                calibrated,
                subject,
                label,
                contents,
                display_value,
                display_value_ascii,
                numeric_value,
                unit,
                area,
                volume,
                count,
                author,
                status,
                color_hex: hex_color(color),
                color,
                modified,
                rect,
                editable: markup.is_some(),
            });
        }
    }
    Ok(rows)
}

fn csv_number(v: Option<f64>) -> String {
    match v.filter(|x| x.is_finite()) {
        Some(x) => {
            let s = format!("{x:.3}");
            let s = s.trim_end_matches('0').trim_end_matches('.');
            if s.is_empty() || s == "-0" {
                "0".to_string()
            } else {
                s.to_string()
            }
        }
        None => String::new(),
    }
}

/// The markups as RFC 4180 CSV with 1-based page numbers and plain decimal numerics.
pub fn write_markups_csv(rows: &[MarkupRow]) -> String {
    let mut out = String::from(
        "Page,Type,Subject,Label,Value,Unit,Area,Volume,Count,Author,Status,Color,Comments\n",
    );
    for row in rows {
        let value = if row.display_value_ascii.is_empty() {
            &row.display_value
        } else {
            &row.display_value_ascii
        };
        let unit = row
            .unit
            .map(|u| super::measure::csv_escape(u.as_str(), false))
            .unwrap_or_default();
        let fields = [
            (row.page + 1).to_string(),
            super::measure::csv_escape(&row.kind, true),
            super::measure::csv_escape(&row.subject, true),
            super::measure::csv_escape(&row.label, true),
            super::measure::csv_escape(value, true),
            unit,
            csv_number(row.area),
            csv_number(row.volume),
            row.count.map(|c| c.to_string()).unwrap_or_default(),
            super::measure::csv_escape(&row.author, true),
            super::measure::csv_escape(row.status.as_pdf_str(), false),
            super::measure::csv_escape(&row.color_hex, false),
            super::measure::csv_escape(&row.contents, true),
        ];
        out.push_str(&fields.join(","));
        out.push('\n');
    }
    out
}

/// Sums of calibrated measurements, grouped by unit.
#[derive(Clone, Debug, Default)]
pub struct Totals {
    pub lengths: Vec<(Unit, f64)>,
    pub areas: Vec<(Unit, f64)>,
    pub volumes: Vec<(Unit, f64)>,
    pub counts: u32,
    pub unscaled: usize,
}

fn add_total(list: &mut Vec<(Unit, f64)>, unit: Unit, value: f64) {
    if !value.is_finite() {
        return;
    }
    if let Some((_, sum)) = list.iter_mut().find(|(u, _)| *u == unit) {
        *sum += value;
    } else {
        list.push((unit, value));
    }
}

fn sort_totals(list: &mut [(Unit, f64)]) {
    list.sort_by_key(|(u, _)| Unit::ALL.iter().position(|x| x == u).unwrap_or(usize::MAX));
}

/// Sum calibrated measurements only; unscaled measurements are counted, never mixed in.
pub fn summarize(rows: &[MarkupRow]) -> Totals {
    let mut totals = Totals::default();
    for row in rows {
        if !row.is_measurement {
            continue;
        }
        if !row.calibrated {
            totals.unscaled += 1;
            continue;
        }
        match row.measure_kind {
            Some(MeasureKind::Length | MeasureKind::Perimeter) => {
                if let (Some(unit), Some(value)) = (row.unit, row.numeric_value) {
                    add_total(&mut totals.lengths, unit, value);
                }
            }
            Some(MeasureKind::Area) => {
                if let Some(unit) = row.unit {
                    if let Some(value) = row.area.or(row.numeric_value) {
                        add_total(&mut totals.areas, unit, value);
                    }
                    if let Some(value) = row.volume {
                        add_total(&mut totals.volumes, unit, value);
                    }
                }
            }
            Some(MeasureKind::Count) if row.count.is_some() => {
                totals.counts = totals.counts.saturating_add(1);
            }
            Some(MeasureKind::Count) | None => {}
        }
    }
    sort_totals(&mut totals.lengths);
    sort_totals(&mut totals.areas);
    sort_totals(&mut totals.volumes);
    totals
}

const PAGE_W: f64 = 792.0;
const PAGE_H: f64 = 612.0;
const MARGIN: f64 = 36.0;
const TABLE_W: f64 = PAGE_W - 2.0 * MARGIN;
const COLUMNS: [(&str, f64, f64); 8] = [
    ("Page", 36.0, 32.0),
    ("Type", 68.0, 78.0),
    ("Subject", 146.0, 128.0),
    ("Label", 274.0, 112.0),
    ("Value", 386.0, 108.0),
    ("Author", 494.0, 92.0),
    ("Status", 586.0, 74.0),
    ("Modified", 660.0, 96.0),
];
const TITLE_BASELINE: f64 = 32.0;
const RULE_TOP: f64 = 44.0;
const HEADER_TOP: f64 = 54.0;
const HEADER_H: f64 = 20.0;
const ROWS_TOP: f64 = 74.0;
const ROW_H: f64 = 20.0;
const MAX_ROWS: usize = 22;
const FOOTER_TOP: f64 = 538.0;
const FOOTER_H: f64 = 42.0;
const PAGE_FOOTER_BASELINE: f64 = 596.0;

const INK: [f64; 3] = [0.10, 0.12, 0.15];
const MUTED: [f64; 3] = [0.38, 0.41, 0.46];
const HEADER_BG: [f64; 3] = [0.16, 0.20, 0.27];
const HEADER_FG: [f64; 3] = [1.0, 1.0, 1.0];
const STRIPE: [f64; 3] = [0.95, 0.96, 0.97];
const RULE: [f64; 3] = [0.78, 0.80, 0.83];
const FOOTER_BG: [f64; 3] = [0.94, 0.95, 0.97];

struct TextSpec {
    font: &'static str,
    size: f64,
    color: [f64; 3],
}

fn spec(bold: bool, size: f64, color: [f64; 3]) -> TextSpec {
    TextSpec {
        font: if bold { "F2" } else { "F1" },
        size,
        color,
    }
}

fn ascii_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\u{2018}' | '\u{2019}' | '\u{2032}' | '\u{00B4}' => out.push('\''),
            '\u{201C}' | '\u{201D}' | '\u{2033}' | '\u{201F}' => out.push('"'),
            '\u{2013}' | '\u{2014}' | '\u{2212}' => out.push('-'),
            '\u{00B7}' | '\u{2022}' => out.push('*'),
            '\u{2026}' => out.push_str("..."),
            '\u{00A0}' => out.push(' '),
            c if c.is_control() => out.push(' '),
            c if standard_code(StandardFont::Helvetica, c).is_some() => out.push(c),
            _ => out.push('?'),
        }
    }
    collapse_spaces(&out)
}

fn collapse_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut last_space = false;
    for c in s.chars() {
        if c == ' ' {
            if !last_space {
                out.push(' ');
            }
            last_space = true;
        } else {
            out.push(c);
            last_space = false;
        }
    }
    out.trim().to_string()
}

/// Escape WinAnsi text for a PDF literal string, keeping the stream ASCII.
fn pdf_ascii_escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in ascii_text(s).chars() {
        let code = standard_code(StandardFont::Helvetica, c).unwrap_or(b'?');
        match code {
            b'\\' => out.push_str("\\\\"),
            b'(' => out.push_str("\\("),
            b')' => out.push_str("\\)"),
            0x20..=0x7E => out.push(code as char),
            _ => {
                let _ = write!(out, "\\{code:03o}");
            }
        }
    }
    out
}

fn char_width(c: u8, bold: bool) -> f64 {
    let font = if bold { StandardFont::HelveticaBold } else { StandardFont::Helvetica };
    let w = font.width(c);
    if w > 0.0 { w } else { 556.0 }
}

fn text_width(text: &str, size: f64, bold: bool) -> f64 {
    text.chars()
        .map(|c| char_width(standard_code(StandardFont::Helvetica, c).unwrap_or(b'?'), bold))
        .sum::<f64>() * size
        / 1000.0
}

fn fit_text(s: &str, size: f64, bold: bool, max_w: f64) -> String {
    let plain = ascii_text(s);
    if max_w <= 0.0 {
        return String::new();
    }
    if text_width(&plain, size, bold) <= max_w {
        return plain;
    }
    let ell = "...";
    let ell_w = text_width(ell, size, bold);
    if ell_w > max_w {
        return String::new();
    }
    let mut out = String::new();
    let mut width = 0.0;
    for c in plain.chars() {
        let code = standard_code(StandardFont::Helvetica, c).unwrap_or(b'?');
        let cw = char_width(code, bold) * size / 1000.0;
        if width + cw + ell_w > max_w {
            break;
        }
        out.push(c);
        width += cw;
    }
    out.push_str(ell);
    out
}

fn fill_rect(out: &mut String, x: f64, top: f64, w: f64, h: f64, color: [f64; 3]) {
    let y = PAGE_H - top - h;
    let _ = writeln!(
        out,
        "{:.3} {:.3} {:.3} rg {:.3} {:.3} {:.3} {:.3} re f",
        color[0], color[1], color[2], x, y, w, h
    );
}

fn stroke_line(out: &mut String, x0: f64, top0: f64, x1: f64, top1: f64, color: [f64; 3]) {
    let y0 = PAGE_H - top0;
    let y1 = PAGE_H - top1;
    let _ = writeln!(
        out,
        "{:.3} {:.3} {:.3} RG 0.75 w {:.3} {:.3} m {:.3} {:.3} l S",
        color[0], color[1], color[2], x0, y0, x1, y1
    );
}

fn fill_circle(out: &mut String, cx: f64, cy_top: f64, r: f64, color: [f64; 3]) {
    let cy = PAGE_H - cy_top;
    let k = 0.552_284_749_830_793_4 * r;
    let _ = writeln!(
        out,
        "{:.3} {:.3} {:.3} rg",
        channel(color[0]),
        channel(color[1]),
        channel(color[2])
    );
    let _ = writeln!(out, "{:.3} {:.3} m", cx - r, cy);
    let _ = writeln!(
        out,
        "{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c",
        cx - r,
        cy + k,
        cx - k,
        cy + r,
        cx,
        cy + r
    );
    let _ = writeln!(
        out,
        "{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c",
        cx + k,
        cy + r,
        cx + r,
        cy + k,
        cx + r,
        cy
    );
    let _ = writeln!(
        out,
        "{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c",
        cx + r,
        cy - k,
        cx + k,
        cy - r,
        cx,
        cy - r
    );
    let _ = writeln!(
        out,
        "{:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c",
        cx - k,
        cy - r,
        cx - r,
        cy - k,
        cx - r,
        cy
    );
    let _ = writeln!(out, "f");
    let _ = writeln!(
        out,
        "0.72 0.72 0.72 RG 0.35 w {:.3} {:.3} m {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c {:.3} {:.3} {:.3} {:.3} {:.3} {:.3} c h S",
        cx - r, cy,
        cx - r, cy + k, cx - k, cy + r, cx, cy + r,
        cx + k, cy + r, cx + r, cy + k, cx + r, cy,
        cx + r, cy - k, cx + k, cy - r, cx, cy - r,
        cx - k, cy - r, cx - r, cy - k, cx - r, cy
    );
}

fn draw_text(
    out: &mut String,
    spec: &TextSpec,
    x: f64,
    baseline_top: f64,
    clip: Option<[f64; 4]>,
    text: &str,
) {
    if text.is_empty() {
        return;
    }
    if let Some([cx, ctop, cw, ch]) = clip {
        let cy = PAGE_H - ctop - ch;
        let _ = writeln!(out, "q {cx:.3} {cy:.3} {cw:.3} {ch:.3} re W n");
    }
    let y = PAGE_H - baseline_top;
    let _ = writeln!(
        out,
        "BT /{} {:.2} Tf {:.3} {:.3} {:.3} rg 1 0 0 1 {:.3} {:.3} Tm ({}) Tj ET",
        spec.font,
        spec.size,
        spec.color[0],
        spec.color[1],
        spec.color[2],
        x,
        y,
        pdf_ascii_escape(text)
    );
    if clip.is_some() {
        let _ = writeln!(out, "Q");
    }
}

fn render_summary_page(
    rows: &[MarkupRow],
    totals: &Totals,
    title: &str,
    page_no: usize,
    page_total: usize,
    all_count: usize,
) -> String {
    let mut out = String::new();
    let title_text = if title.trim().is_empty() {
        "Markup summary"
    } else {
        title.trim()
    };
    let count_label = format!(
        "{all_count} markup{}",
        if all_count == 1 { "" } else { "s" }
    );
    let count_text = fit_text(&count_label, 9.0, false, 140.0);
    let count_w = text_width(&count_text, 9.0, false);
    let title_text = fit_text(title_text, 18.0, true, TABLE_W - count_w - 24.0);
    draw_text(
        &mut out,
        &spec(true, 18.0, INK),
        MARGIN,
        TITLE_BASELINE,
        None,
        &title_text,
    );
    draw_text(
        &mut out,
        &spec(false, 9.0, MUTED),
        PAGE_W - MARGIN - count_w,
        TITLE_BASELINE,
        None,
        &count_text,
    );
    stroke_line(&mut out, MARGIN, RULE_TOP, PAGE_W - MARGIN, RULE_TOP, RULE);

    fill_rect(&mut out, MARGIN, HEADER_TOP, TABLE_W, HEADER_H, HEADER_BG);
    for (name, x, w) in COLUMNS {
        let text = fit_text(name, 8.0, true, w - 8.0);
        draw_text(
            &mut out,
            &spec(true, 8.0, HEADER_FG),
            x + 4.0,
            HEADER_TOP + 13.5,
            Some([x, HEADER_TOP, w, HEADER_H]),
            &text,
        );
    }

    if rows.is_empty() {
        draw_text(
            &mut out,
            &spec(false, 10.0, MUTED),
            MARGIN + 4.0,
            ROWS_TOP + 24.0,
            None,
            "No markups in this document.",
        );
    }
    for (idx, row) in rows.iter().enumerate() {
        let top = ROWS_TOP + idx as f64 * ROW_H;
        if idx % 2 == 1 {
            fill_rect(&mut out, MARGIN, top, TABLE_W, ROW_H, STRIPE);
        }
        let baseline = top + 13.2;
        let value = if row.display_value_ascii.is_empty() {
            &row.display_value
        } else {
            &row.display_value_ascii
        };
        let values = [
            (row.page + 1).to_string(),
            row.kind.clone(),
            row.subject.clone(),
            row.label.clone(),
            value.to_string(),
            row.author.clone(),
            row.status.as_pdf_str().to_string(),
            row.modified.clone(),
        ];
        for (col, (cell, &(_, x, w))) in values.iter().zip(COLUMNS.iter()).enumerate() {
            let (text_x, max_w) = if col == 1 {
                fill_circle(&mut out, x + 7.2, top + ROW_H / 2.0, 3.0, row.color);
                (x + 14.0, w - 18.0)
            } else {
                (x + 4.0, w - 8.0)
            };
            let text = fit_text(cell, 8.5, false, max_w);
            draw_text(
                &mut out,
                &spec(false, 8.5, INK),
                text_x,
                baseline,
                Some([x, top, w, ROW_H]),
                &text,
            );
        }
    }

    fill_rect(&mut out, MARGIN, FOOTER_TOP, TABLE_W, FOOTER_H, FOOTER_BG);
    stroke_line(&mut out, MARGIN, FOOTER_TOP, PAGE_W - MARGIN, FOOTER_TOP, RULE);
    let mut parts: Vec<String> = Vec::new();
    for (unit, value) in &totals.lengths {
        parts.push(format!("Length {}", format_length(*value, *unit, true)));
    }
    for (unit, value) in &totals.areas {
        parts.push(format!("Area {}", format_area(*value, *unit, true)));
    }
    for (unit, value) in &totals.volumes {
        parts.push(format!("Volume {}", format_volume(*value, *unit, true)));
    }
    if totals.counts > 0 {
        parts.push(format!("Count {}", totals.counts));
    }
    let summary = if parts.is_empty() {
        if totals.unscaled > 0 {
            "No calibrated measurements".to_string()
        } else {
            "No measurements".to_string()
        }
    } else {
        parts.join("   ")
    };
    let prefix = "Totals: ";
    let prefix_w = text_width(prefix, 8.5, true);
    let body = fit_text(&summary, 8.5, false, TABLE_W - 12.0 - prefix_w);
    let clip = Some([MARGIN, FOOTER_TOP, TABLE_W, FOOTER_H]);
    draw_text(
        &mut out,
        &spec(true, 8.5, INK),
        MARGIN + 6.0,
        FOOTER_TOP + 17.0,
        clip,
        prefix,
    );
    draw_text(
        &mut out,
        &spec(false, 8.5, INK),
        MARGIN + 6.0 + prefix_w,
        FOOTER_TOP + 17.0,
        clip,
        &body,
    );
    if totals.unscaled > 0 {
        let note = format!(
            "{} measurement{} not to scale",
            totals.unscaled,
            if totals.unscaled == 1 { "" } else { "s" }
        );
        let note = fit_text(&note, 8.0, false, TABLE_W - 12.0);
        draw_text(
            &mut out,
            &spec(false, 8.0, MUTED),
            MARGIN + 6.0,
            FOOTER_TOP + 32.0,
            clip,
            &note,
        );
    }

    let page_label = format!("Page {page_no} of {page_total}");
    let page_w = text_width(&page_label, 8.0, false);
    draw_text(
        &mut out,
        &spec(false, 8.0, MUTED),
        PAGE_W - MARGIN - page_w,
        PAGE_FOOTER_BASELINE,
        None,
        &page_label,
    );
    let left = fit_text(&title_text, 8.0, false, TABLE_W - page_w - 20.0);
    draw_text(
        &mut out,
        &spec(false, 8.0, MUTED),
        MARGIN,
        PAGE_FOOTER_BASELINE,
        None,
        &left,
    );
    out
}

/// A landscape Letter PDF summary of the markups: table rows, totals and page numbers.
pub fn export_markup_summary_pdf(rows: &[MarkupRow], title: &str) -> Result<Vec<u8>> {
    let ranges: Vec<(usize, usize)> = if rows.is_empty() {
        vec![(0, 0)]
    } else {
        let mut out = Vec::new();
        let mut start = 0;
        while start < rows.len() {
            let end = (start + MAX_ROWS).min(rows.len());
            out.push((start, end));
            start = end;
        }
        out
    };
    let totals = summarize(rows);
    let total_pages = ranges.len();
    let mut doc = EditDoc::blank();
    let pages_id = doc.add(Obj::Null);
    let font_regular = write_standard_font(&mut doc, StandardFont::Helvetica);
    let font_bold = write_standard_font(&mut doc, StandardFont::HelveticaBold);
    let mut page_refs = Vec::with_capacity(total_pages);
    for (page_index, &(start, end)) in ranges.iter().enumerate() {
        let content = render_summary_page(
            &rows[start..end],
            &totals,
            title,
            page_index + 1,
            total_pages,
            rows.len(),
        );
        let stream = stamp::new_stream(&mut doc, content.as_bytes());
        let page_ref = blank::blank_page(&mut doc, [PAGE_W, PAGE_H], Some(pages_id));
        let mut pd = doc.get_dict(page_ref).unwrap_or_default();
        let mut fonts = Dict::new();
        fonts.set("F1", font_regular);
        fonts.set("F2", font_bold);
        let mut resources = Dict::new();
        resources.set("Font", Obj::Dict(fonts));
        pd.set("Resources", Obj::Dict(resources));
        pd.set("Contents", stream);
        doc.set(page_ref, Obj::Dict(pd));
        page_refs.push(page_ref);
    }
    let kids: Vec<Obj> = page_refs.iter().copied().map(Obj::Ref).collect();
    let mut pages = Dict::new();
    pages.set("Type", Obj::name(b"Pages"));
    pages.set("Count", Obj::Int(kids.len() as i64));
    pages.set("Kids", Obj::Array(kids));
    doc.set(pages_id, Obj::Dict(pages));
    let mut catalog = Dict::new();
    catalog.set("Type", Obj::name(b"Catalog"));
    catalog.set("Pages", pages_id);
    let root = doc.add(Obj::Dict(catalog));
    doc.st.root = Some(root);
    doc.st.base_pages = Some(page_refs);
    doc.to_bytes(&SaveOptions {
        mode: SaveMode::Rewrite,
        ..Default::default()
    })
}
