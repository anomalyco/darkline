//! Structural page queries and table extraction for plugins.
//!
//! Everything here is page-space geometry: PDF points, origin at the top-left of the displayed
//! page, y down. Public rectangles are `[x, y, width, height]`. The JSON is kept small and
//! precomputed (issues, flattened vertices, numbers) so sandboxed scripts can index it without
//! walking PDF structures or doing geometry themselves, and bounded to the plugin protocol's
//! context budget.

use crate::inspect::{image_dpi, page_user_unit, round_dpi, transform_has_area};
use crate::util::{decode_text, r2};
use hayro_interpret::font::{Glyph, GlyphRun};
use hayro_interpret::hayro_cmap::BfString;
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::hayro_syntax::object::{
    Array, Dict, MaybeRef, Name, Object, ObjectIdentifier, Rect as PdfRect, String as PdfString,
};
use hayro_interpret::hayro_syntax::xref::XRef;
use hayro_interpret::util::TransformExt;
use hayro_interpret::{
    BlendMode, ClipPath, Context, Device, DrawMode, DrawProps, Image, ImageDrawProps, InterpreterCache,
    InterpreterSettings, Paint, SoftMask, interpret_page,
};
use kurbo::{Affine, BezPath, PathEl, Rect as KRect, Shape};
use reader_core::Document;
use serde_json::{Value, json};
use std::collections::{BTreeSet, HashSet};

const MAX_PATHS: usize = 512;
const MAX_VERTICES: usize = 2048;
const MAX_FILLS: usize = 20_000;
const MAX_IMAGES: usize = 256;
const MAX_TAGS: usize = 64;
const MAX_ISSUES: usize = 64;
const MAX_CALLS: u64 = 1_500_000;
/// Virtual byte budgets matching the plugin protocol's accounting (24 bytes per number, 2 per
/// container, string bytes as written). The protocol's whole context is 32 KiB; leaving room
/// for the context's other sections keeps dense pages deliverable, not truncated to nothing.
const QUERY_BUDGET: usize = 18 * 1024;
const TABLE_BUDGET: usize = 4 * 1024;
/// Images below this effective resolution are reported as low-dpi issues.
const LOW_DPI: f64 = 150.0;

/// The text layer also contains widget appearances, including fields marked NoExport.
/// Treat all widgets as separate from page text; only the field query can return values.
/// If a malformed or oversized annotation list cannot be covered, withhold the text.
pub fn widget_regions(doc: &Document, page: usize) -> Option<Vec<reader_core::Rect>> {
    if doc.form_fields(page) == 0 {
        return Some(Vec::new());
    }
    let pdf = doc.engine_pdf()?;
    let p = pdf.pages().get(page)?.detached();
    let t = p.initial_transform(true).to_kurbo();
    let annots = p.raw().get::<Array<'_>>(b"Annots")?;
    let mut regions = Vec::new();
    for d in annots.iter::<Dict<'_>>().take(1024) {
        if d.get::<Name<'_>>(b"Subtype").is_some_and(|n| n.as_str() == "Widget") {
            let [x0, y0, x1, y1] = annot_rect(&d, t)?;
            regions.push(reader_core::Rect::new(x0, y0, x1, y1));
        }
    }
    (regions.len() == doc.form_fields(page)).then_some(regions)
}

/// A structural report of one page (0-based index).
pub fn page(doc: &Document, page: usize) -> Value {
    let empty = || {
        json!({
            "words": [],
            "fonts": [],
            "colors": [],
            "paths": [],
            "fields": [],
            "tags": [],
            "boxes": [],
            "images": [],
            "issues": [],
            "vertices": [],
        })
    };
    let Some(pdf) = doc.engine_pdf() else {
        return empty();
    };
    if page >= pdf.pages().len() {
        return empty();
    }

    let words = page_words(doc, page);
    let mut collected = collect_page(doc, &pdf, page);

    // Structure roles for this page, appended to the marked-content tags seen in the stream.
    collect_structure_tags(&pdf, page, &mut collected.tags);
    if collected.tags.len() > MAX_TAGS {
        collected.tags.truncate(MAX_TAGS);
    }

    let fields = page_fields_and_link_issues(&pdf, page, &mut collected.issues);

    let paths: Vec<Vec<[f32; 2]>> = collected.paths;
    let images: Vec<Value> = collected
        .images
        .into_iter()
        .map(|img| json!({ "rect": rect_xywh(img.rect), "dpi": img.dpi }))
        .collect();
    let issues: Vec<Value> = collected
        .issues
        .into_iter()
        .map(|i| json!({ "rect": rect_xywh(i.rect), "message": i.message }))
        .collect();
    let colors: Vec<u32> = collected.colors.into_iter().collect();

    build_query(QueryData {
        words,
        fonts: collected.fonts,
        colors,
        paths,
        fields,
        tags: collected.tags,
        boxes: page_boxes(&pdf, page),
        images,
        issues,
        vertices: collected.vertices,
    })
}

/// Detect a table on one page (0-based): its rows as text cells, numeric values in row-major
/// order, and a caption label.
pub fn table(doc: &Document, page: usize) -> Value {
    let empty = || json!({ "rows": [], "values": [], "label": "" });
    let Some(regions) = widget_regions(doc, page) else {
        return empty();
    };
    let Ok((tp, content)) = doc.styled_page(page) else {
        return empty();
    };

    // Bound the candidate grid before building the intersection graph, not just
    // the exported JSON. Dense CAD pages may have millions of parallel rulings.
    if tp.words.len() > 8192 || tp.lines.len() > 2048 {
        return empty();
    }
    let mut words = Vec::new();
    let mut buf = String::new();
    for w in &tp.words {
        if regions.iter().any(|r| r.intersects(&w.bbox)) {
            continue;
        }
        buf.clear();
        tp.text_range_into(&mut buf, w.chars.clone());
        let text = buf.trim();
        if text.is_empty() {
            continue;
        }
        let b = w.bbox;
        words.push(TWord {
            text: text.to_string(),
            x0: b.x0 as f64,
            y0: b.y0 as f64,
            x1: b.x1 as f64,
            y1: b.y1 as f64,
        });
    }

    let mut lines = Vec::new();
    for line in &tp.lines {
        if regions.iter().any(|r| r.intersects(&line.bbox)) {
            continue;
        }
        let mut ws = Vec::new();
        for wi in line.words.clone() {
            let Some(w) = tp.words.get(wi) else { continue };
            buf.clear();
            tp.text_range_into(&mut buf, w.chars.clone());
            let text = buf.trim();
            if text.is_empty() {
                continue;
            }
            let b = w.bbox;
            ws.push(TWord {
                text: text.to_string(),
                x0: b.x0 as f64,
                y0: b.y0 as f64,
                x1: b.x1 as f64,
                y1: b.y1 as f64,
            });
        }
        if ws.is_empty() {
            continue;
        }
        ws.sort_by(|a, b| a.x0.total_cmp(&b.x0));
        let b = line.bbox;
        let text = ws.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
        lines.push(TLine {
            words: ws,
            x0: b.x0 as f64,
            y0: b.y0 as f64,
            x1: b.x1 as f64,
            y1: b.y1 as f64,
            text,
        });
    }

    let mut hit = detect_ruled_table(&words, &content.rules);
    if hit.is_none() {
        hit = detect_aligned_table(&lines);
    }
    let Some(hit) = hit else {
        return empty();
    };
    let label = find_caption(&lines, hit.x0, hit.y0, hit.x1, hit.y1);
    pack_table(hit.rows, label)
}

fn page_words(doc: &Document, page: usize) -> Vec<Value> {
    let Ok(tp) = doc.text_page(page) else { return vec![] };
    let Some(regions) = widget_regions(doc, page) else {
        return vec![];
    };
    let mut buf = String::new();
    tp.words
        .iter()
        .filter(|w| !regions.iter().any(|r| r.intersects(&w.bbox)))
        .filter_map(|w| {
            buf.clear();
            tp.text_range_into(&mut buf, w.chars.clone());
            let text = buf.trim();
            if text.is_empty() {
                return None;
            }
            let r = w.bbox;
            Some(json!({
                "text": text,
                "rect": rect_xywh4(r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64),
            }))
        })
        .take(1024)
        .collect()
}

struct Budget {
    used: usize,
    max: usize,
}

impl Budget {
    fn remaining(&self) -> usize {
        self.max.saturating_sub(self.used)
    }
    fn fits(&self, cost: usize) -> bool {
        self.used.checked_add(cost).is_some_and(|n| n <= self.max)
    }
    fn take(&mut self, cost: usize) -> bool {
        if self.fits(cost) {
            self.used += cost;
            true
        } else {
            false
        }
    }
}

/// Virtual bytes as the plugin protocol counts context JSON: 24 per number, 2 per array or
/// object, string bytes as written, keys by their length.
fn json_cost(v: &Value) -> usize {
    match v {
        Value::Null | Value::Bool(_) => 4,
        Value::Number(_) => 24,
        Value::String(s) => s.len(),
        Value::Array(a) => 2 + a.iter().map(json_cost).sum::<usize>(),
        Value::Object(m) => 2 + m.iter().map(|(k, v)| k.len() + json_cost(v)).sum::<usize>(),
    }
}

struct QueryData {
    words: Vec<Value>,
    fonts: Vec<String>,
    colors: Vec<u32>,
    paths: Vec<Vec<[f32; 2]>>,
    fields: Vec<Value>,
    tags: Vec<String>,
    boxes: Vec<Value>,
    images: Vec<Value>,
    issues: Vec<Value>,
    vertices: Vec<[f32; 2]>,
}

fn take_items(items: Vec<Value>, cap: usize, limit: usize, budget: &mut Budget) -> Vec<Value> {
    let mut out = Vec::new();
    for item in items.into_iter().take(cap) {
        let cost = json_cost(&item);
        if budget.used.saturating_add(cost) > limit || !budget.fits(cost) {
            break;
        }
        budget.used += cost;
        out.push(item);
    }
    out
}

fn build_query(data: QueryData) -> Value {
    const KEYS: [&str; 10] = [
        "words", "fonts", "colors", "paths", "fields", "tags", "boxes", "images", "issues", "vertices",
    ];
    let base = 2 + KEYS.iter().map(|k| k.len()).sum::<usize>() + KEYS.len() * 2;
    let mut budget = Budget {
        used: base,
        max: QUERY_BUDGET,
    };

    let QueryData {
        words,
        fonts,
        colors,
        paths,
        fields,
        tags,
        boxes,
        images,
        issues,
        vertices,
    } = data;

    let issues = take_items(issues, 24, QUERY_BUDGET, &mut budget);
    let fields = take_items(fields, 16, QUERY_BUDGET, &mut budget);
    let images = take_items(images, 16, QUERY_BUDGET, &mut budget);
    let boxes = take_items(boxes, 8, QUERY_BUDGET, &mut budget);
    let font_values: Vec<Value> = fonts.into_iter().take(16).map(Value::String).collect();
    let fonts = take_items(font_values, 16, QUERY_BUDGET, &mut budget);
    let color_values: Vec<Value> = colors.into_iter().take(32).map(|c| json!(c)).collect();
    let colors = take_items(color_values, 32, QUERY_BUDGET, &mut budget);
    let tag_values: Vec<Value> = tags.into_iter().take(16).map(Value::String).collect();
    let tags = take_items(tag_values, 16, QUERY_BUDGET, &mut budget);

    let path_values: Vec<Value> = paths
        .into_iter()
        .filter(|vertices| !vertices.is_empty())
        .map(|vertices| {
            let pts: Vec<Value> = vertices.into_iter().map(|p| json!([p[0], p[1]])).collect();
            json!({ "vertices": pts })
        })
        .collect();
    let vertex_values: Vec<Value> = vertices.into_iter().take(1024).map(|p| json!([p[0], p[1]])).collect();

    let has_words = !words.is_empty();
    let has_paths = !path_values.is_empty();
    let has_vertices = !vertex_values.is_empty();
    let rem = budget.remaining();
    let reserve = if (has_paths || has_vertices) && has_words {
        rem * 40 / 100
    } else {
        0
    };
    let words_limit = budget.used + (rem - reserve);
    let words = take_items(words, 1024, words_limit, &mut budget);

    let rem = budget.remaining();
    let reserve_vertices = if has_paths && has_vertices { rem * 40 / 100 } else { 0 };
    let paths_limit = budget.used + (rem - reserve_vertices);
    let paths = take_items(path_values, MAX_PATHS, paths_limit, &mut budget);
    let vertices = take_items(vertex_values, 1024, budget.max, &mut budget);

    json!({
        "words": words,
        "fonts": fonts,
        "colors": colors,
        "paths": paths,
        "fields": fields,
        "tags": tags,
        "boxes": boxes,
        "images": images,
        "issues": issues,
        "vertices": vertices,
    })
}

fn truncate_bytes(s: &str, max: usize) -> String {
    let mut out = String::new();
    for c in s.chars() {
        if out.len() + c.len_utf8() > max {
            break;
        }
        out.push(c);
    }
    out
}

fn pack_table(rows: Vec<Vec<String>>, label: String) -> Value {
    // Object, keys and array overheads, including one comparable series for a chart.
    let mut budget = Budget {
        used: 52,
        max: TABLE_BUDGET,
    };
    let label = truncate_bytes(&label, 160.min(budget.remaining()));
    budget.used += label.len();

    // Never plot adjacent cells with unrelated units as if they were one series.
    let mut series = Vec::new();
    let mut heading = String::new();
    let mut labels = Vec::new();
    for column in 0..24 {
        let samples: Vec<f64> = rows
            .iter()
            .take(32)
            .filter_map(|row| row.get(column).and_then(|v| parse_number(v)))
            .collect();
        if samples.len() >= 2 {
            if let Some(title) = rows.first().and_then(|row| row.get(column))
                && parse_number(title).is_none()
            {
                heading = truncate_bytes(title, 24);
            }
            for (index, row) in rows
                .iter()
                .take(32)
                .filter(|row| row.get(column).and_then(|v| parse_number(v)).is_some())
                .enumerate()
            {
                let key = row.first().map(|v| v.trim()).unwrap_or("");
                let label = if column != 0 && !key.is_empty() && key.is_ascii() {
                    truncate_bytes(key, 11)
                } else {
                    (index + 1).to_string()
                };
                budget.used += label.len();
                labels.push(label);
            }
            series = samples;
            budget.used += heading.len() + 24 * series.len();
            break;
        }
    }
    // Use the first five categories consistently for the bounded chart preview.
    let peak = series.iter().take(5).copied().fold(0.0f64, f64::max);
    let ratios: Vec<_> = series
        .iter()
        .take(5)
        .map(|v| if peak > 0. { v.max(0.) / peak } else { 0. })
        .collect();
    budget.used += 24 * ratios.len();
    let mut kept_rows: Vec<Vec<String>> = Vec::new();
    for row in rows.into_iter().take(32) {
        let row_start = budget.used;
        if !budget.take(2) {
            break;
        }
        let mut kept_cells = Vec::new();
        for cell in row.into_iter().take(24) {
            let cell = truncate_bytes(&cell, 256);
            if !budget.take(cell.len()) {
                break;
            }
            kept_cells.push(cell);
        }
        if kept_cells.is_empty() {
            budget.used = row_start;
            break;
        }
        kept_rows.push(kept_cells);
    }

    let mut values = Vec::new();
    'rows: for row in &kept_rows {
        for cell in row {
            if values.len() >= 256 {
                break 'rows;
            }
            if let Some(v) = parse_number(cell) {
                if !budget.take(24) {
                    break 'rows;
                }
                values.push(json!(v));
            }
        }
    }

    json!({
        "rows": kept_rows,
        "values": values,
        "series": series,
        "labels": labels,
        "ratios": ratios,
        "heading": heading,
        "label": label,
    })
}

struct Issue {
    rect: [f32; 4],
    message: String,
}

struct ImageOut {
    rect: [f32; 4],
    dpi: f64,
}

#[derive(Default)]
struct Collected {
    user_unit: f64,
    paths: Vec<Vec<[f32; 2]>>,
    vertices: Vec<[f32; 2]>,
    colors: BTreeSet<u32>,
    fonts: Vec<String>,
    tags: Vec<String>,
    images: Vec<ImageOut>,
    issues: Vec<Issue>,
    /// Opaque-ish fills seen so far, in draw order (page-space bounds, RGBA8).
    fills: Vec<(KRect, [u8; 4])>,
    calls: u64,
    /// Set at the call bound; later device callbacks are cheap no-ops (no unwinding, which
    /// aborts on wasm32's panic=abort).
    stopped: bool,
}

impl Collected {
    fn charge(&mut self) -> bool {
        if self.stopped {
            return false;
        }
        self.calls += 1;
        if self.calls > MAX_CALLS {
            self.stopped = true;
            return false;
        }
        true
    }
}

fn paint_rgba(paint: &Paint<'_>) -> Option<[u8; 4]> {
    match paint {
        Paint::Color(c) => Some(c.to_rgba().to_rgba8()),
        Paint::Pattern(_) => None,
    }
}

fn pack_rgb(c: [u8; 4]) -> u32 {
    ((c[0] as u32) << 16) | ((c[1] as u32) << 8) | (c[2] as u32)
}

fn is_white(c: [u8; 4]) -> bool {
    c[0] >= 235 && c[1] >= 235 && c[2] >= 235
}

fn round4(x0: f64, y0: f64, x1: f64, y1: f64) -> [f32; 4] {
    [r2(x0), r2(y0), r2(x1), r2(y1)]
}

/// Internal `[x0,y0,x1,y1]` to a public `[x,y,width,height]` rect.
fn rect_xywh(r: [f32; 4]) -> [f32; 4] {
    rect_xywh4(r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64)
}

fn rect_xywh4(x0: f64, y0: f64, x1: f64, y1: f64) -> [f32; 4] {
    [r2(x0), r2(y0), r2((x1 - x0).max(0.0)), r2((y1 - y0).max(0.0))]
}

fn base_name(dict: &Dict<'_>) -> String {
    let name = dict
        .get::<Name<'_>>(b"BaseFont")
        .map(|n| n.as_str().to_string())
        .unwrap_or_default();
    match name.split_once('+') {
        Some((tag, rest)) if tag.len() == 6 && tag.chars().all(|c| c.is_ascii_uppercase()) => rest.to_string(),
        _ => name,
    }
}

impl<'a> Device<'a> for Collected {
    fn draw_path(&mut self, path: &BezPath, props: DrawProps<'a>, mode: &DrawMode) {
        if !self.charge() {
            return;
        }
        let color = paint_rgba(&props.paint);
        if let Some(c) = color {
            self.colors.insert(pack_rgb(c));
        }
        let t = props.transform;
        let mut verts: Vec<[f32; 2]> = Vec::new();
        let point = |p: kurbo::Point| -> [f32; 2] {
            let q = t * p;
            [r2(q.x), r2(q.y)]
        };
        for el in path.elements() {
            match *el {
                PathEl::MoveTo(p) => verts.push(point(p)),
                PathEl::LineTo(p) => verts.push(point(p)),
                PathEl::QuadTo(c, p) => {
                    verts.push(point(c));
                    verts.push(point(p));
                }
                PathEl::CurveTo(c1, c2, p) => {
                    verts.push(point(c1));
                    verts.push(point(c2));
                    verts.push(point(p));
                }
                PathEl::ClosePath => {
                    if let (Some(first), Some(last)) = (verts.first().copied(), verts.last().copied())
                        && first != last
                    {
                        verts.push(first);
                    }
                }
            }
        }
        if verts.len() >= 2 && self.paths.len() < MAX_PATHS && self.vertices.len() + verts.len() <= MAX_VERTICES {
            self.vertices.extend(verts.iter().copied());
            self.paths.push(verts);
        }
        let filled = matches!(mode, DrawMode::Fill(_) | DrawMode::FillAndStroke(..));
        if filled
            && let Some(c) = color
            && c[3] > 0
        {
            let shape = t * path.clone();
            let b = shape.bounding_box();
            if b.width() > 0.0 && b.height() > 0.0 && self.fills.len() < MAX_FILLS {
                self.fills.push((b, c));
            }
        }
    }

    fn push_clip_path(&mut self, _clip: &ClipPath) {}
    fn push_transparency_group(&mut self, _opacity: f32, _mask: Option<SoftMask<'a>>, _blend: BlendMode) {}
    fn pop_clip(&mut self) {}
    fn pop_transparency_group(&mut self) {}

    fn draw_glyph_run(&mut self, run: &GlyphRun<'_, 'a>, props: DrawProps<'a>, mode: &DrawMode) {
        if !self.charge() {
            return;
        }
        let color = paint_rgba(&props.paint);
        if let Some(c) = color {
            self.colors.insert(pack_rgb(c));
        }
        if let Some(dict) = run.font_dict() {
            let name = base_name(dict);
            if !name.is_empty() && !self.fonts.contains(&name) {
                self.fonts.push(name);
            }
        }
        let base = props.transform;
        let mut text = String::new();
        let mut bbox: Option<KRect> = None;
        for g in run.glyphs() {
            match g.as_unicode() {
                Some(BfString::Char(c)) => text.push(c),
                Some(BfString::String(s)) => text.push_str(&s),
                None => {}
            }
            let fit = match &**g {
                Glyph::Outline(o) => o.fit(),
                Glyph::Type3(_) => Affine::IDENTITY,
            };
            let t = base
                * g.transform()
                * if fit.determinant().abs() > 1e-9 {
                    fit.inverse()
                } else {
                    Affine::IDENTITY
                };
            let advance = match &**g {
                Glyph::Outline(o) => o.advance_width(),
                Glyph::Type3(t3) => t3.advance_width(),
            }
            .filter(|a| a.is_finite() && *a > 0.0)
            .unwrap_or(500.0) as f64;
            let p = |x: f64, y: f64| -> (f64, f64) {
                let q = t * kurbo::Point::new(x, y);
                (q.x, q.y)
            };
            let corners = [p(0.0, 880.0), p(advance, 880.0), p(advance, -220.0), p(0.0, -220.0)];
            let mut x0 = f64::INFINITY;
            let mut y0 = f64::INFINITY;
            let mut x1 = f64::NEG_INFINITY;
            let mut y1 = f64::NEG_INFINITY;
            for (x, y) in corners {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x);
                y1 = y1.max(y);
            }
            if x0.is_finite() && y0.is_finite() && x1 > x0 && y1 > y0 {
                let r = KRect::new(x0, y0, x1, y1);
                bbox = Some(match bbox {
                    Some(prev) => prev.union(r),
                    None => r,
                });
            }
        }
        let invisible = matches!(mode, DrawMode::Invisible);
        if !invisible
            && !text.trim().is_empty()
            && let (Some(c), Some(b)) = (color, bbox)
            && c[3] > 0
            && is_white(c)
        {
            let center = b.center();
            let bg = self
                .fills
                .iter()
                .rev()
                .find(|(r, fill)| fill[3] >= 32 && r.contains(center))
                .map(|(_, fill)| *fill);
            if bg.is_none_or(is_white) && self.issues.len() < MAX_ISSUES {
                self.issues.push(Issue {
                    rect: round4(b.x0, b.y0, b.x1, b.y1),
                    message: "White text on white background".to_string(),
                });
            }
        }
    }

    fn draw_image(&mut self, image: Image<'a, '_>, props: ImageDrawProps<'a>) {
        if !self.charge() {
            return;
        }
        let (w, h) = (image.width(), image.height());
        let t = props.transform;
        let p = |x: f64, y: f64| -> (f64, f64) {
            let q = t * kurbo::Point::new(x, y);
            (q.x, q.y)
        };
        let corners = [p(0.0, 0.0), p(w as f64, 0.0), p(w as f64, h as f64), p(0.0, h as f64)];
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for (x, y) in corners {
            x0 = x0.min(x);
            y0 = y0.min(y);
            x1 = x1.max(x);
            y1 = y1.max(y);
        }
        let [dpi_x, dpi_y] = image_dpi(t, self.user_unit);
        let dpi = match (dpi_x > 0.0, dpi_y > 0.0) {
            (true, true) => dpi_x.min(dpi_y),
            (true, false) => dpi_x,
            (false, true) => dpi_y,
            (false, false) => 0.0,
        };
        if transform_has_area(t)
            && x0.is_finite()
            && y0.is_finite()
            && x1.is_finite()
            && y1.is_finite()
            && x1 > x0
            && y1 > y0
            && self.images.len() < MAX_IMAGES
        {
            let rect = round4(x0, y0, x1, y1);
            let dpi = round_dpi(dpi);
            self.images.push(ImageOut { rect, dpi });
            if dpi > 0.0 && dpi < LOW_DPI && self.issues.len() < MAX_ISSUES {
                let label = if dpi < 0.01 { format!("{dpi:.2e}") } else { format!("{dpi}") };
                self.issues.push(Issue {
                    rect,
                    message: format!("Low resolution image: {label} dpi (below {LOW_DPI:.0} dpi)"),
                });
            }
        }
    }

    fn begin_marked_content(&mut self, tag: &[u8], _properties: Option<&Dict<'_>>) {
        if self.stopped {
            return;
        }
        let tag = String::from_utf8_lossy(tag).into_owned();
        if !tag.is_empty() && !self.tags.contains(&tag) && self.tags.len() < MAX_TAGS {
            self.tags.push(tag);
        }
    }
}

fn collect_page(doc: &Document, pdf: &Pdf, page: usize) -> Collected {
    let Some(p) = pdf.pages().get(page) else {
        return Collected::default();
    };
    let p = p.detached();
    let (w, h) = p.render_dimensions();
    let page_rect = KRect::new(0.0, 0.0, w as f64, h as f64);
    let cache = InterpreterCache::new();
    let mut settings = InterpreterSettings::default();
    if let Some(vis) = doc.engine_ocg_visibility() {
        settings.ocg_visibility = Some(vis);
    }
    let mut ctx = Context::new(
        p.initial_transform(true).to_kurbo(),
        page_rect,
        &cache,
        p.xref(),
        settings,
    );
    let mut dev = Collected { user_unit: page_user_unit(&p), ..Default::default() };
    let _ = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| interpret_page(&p, &mut ctx, &mut dev)));
    dev
}

fn page_boxes(pdf: &Pdf, page: usize) -> Vec<Value> {
    let Some(p) = pdf.pages().get(page) else { return vec![] };
    let p = p.detached();
    let t = p.initial_transform(true).to_kurbo();
    let conv = |r: PdfRect| -> Value {
        let mut x0 = f64::INFINITY;
        let mut y0 = f64::INFINITY;
        let mut x1 = f64::NEG_INFINITY;
        let mut y1 = f64::NEG_INFINITY;
        for (x, y) in [(r.x0, r.y0), (r.x1, r.y0), (r.x1, r.y1), (r.x0, r.y1)] {
            let q = t * kurbo::Point::new(x, y);
            x0 = x0.min(q.x);
            y0 = y0.min(q.y);
            x1 = x1.max(q.x);
            y1 = y1.max(q.y);
        }
        json!(rect_xywh4(x0, y0, x1, y1))
    };
    let mut out = vec![
        json!({ "name": "media", "rect": conv(p.media_box()) }),
        json!({ "name": "crop", "rect": conv(p.crop_box()) }),
    ];
    let raw = p.raw();
    let extra: [(&str, &[u8]); 3] = [("trim", b"TrimBox"), ("bleed", b"BleedBox"), ("art", b"ArtBox")];
    for (name, key) in extra {
        if let Some(r) = raw.get::<PdfRect>(key) {
            out.push(json!({ "name": name, "rect": conv(r) }));
        }
    }
    out
}

fn collect_structure_tags(pdf: &Pdf, page: usize, tags: &mut Vec<String>) {
    let Some(current_page) = pdf.pages().get(page).and_then(|p| p.raw().obj_id()) else {
        return;
    };
    let xref = pdf.xref();
    let Some(root) = xref.get::<Dict<'_>>(xref.root_id()) else {
        return;
    };
    let Some(tree) = root.get::<Dict<'_>>(b"StructTreeRoot") else {
        return;
    };
    let mut seen = HashSet::new();
    let mut budget = 50_000usize;
    if let Some(k) = tree.get_raw::<Object<'_>>(b"K") {
        walk_struct(xref, k, current_page, false, &mut seen, 0, &mut budget, tags);
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_struct<'a>(
    xref: &'a XRef,
    m: MaybeRef<Object<'a>>,
    current_page: ObjectIdentifier,
    inherited: bool,
    seen: &mut HashSet<ObjectIdentifier>,
    depth: usize,
    budget: &mut usize,
    tags: &mut Vec<String>,
) {
    if depth > 64 || *budget == 0 {
        return;
    }
    *budget -= 1;
    let obj = match m {
        MaybeRef::Ref(r) => {
            let id = ObjectIdentifier::from(r);
            if !seen.insert(id) {
                return;
            }
            match xref.get::<Object<'a>>(id) {
                Some(o) => o,
                None => return,
            }
        }
        MaybeRef::NotRef(o) => o,
    };
    match obj {
        Object::Dict(d) => {
            let on_page = match d.get_ref(b"Pg") {
                Some(r) => ObjectIdentifier::from(r) == current_page,
                None => inherited,
            };
            if on_page
                && let Some(role) = d.get::<Name<'_>>(b"S").map(|n| n.as_str().to_string())
                && tags.len() < MAX_TAGS
                && !tags.contains(&role)
            {
                tags.push(role);
            }
            if let Some(k) = d.get_raw::<Object<'a>>(b"K") {
                walk_struct(xref, k, current_page, on_page, seen, depth + 1, budget, tags);
            }
        }
        Object::Array(a) => {
            for item in a.raw_iter() {
                if *budget == 0 {
                    break;
                }
                walk_struct(xref, item, current_page, inherited, seen, depth + 1, budget, tags);
            }
        }
        _ => {}
    }
}

fn page_fields_and_link_issues(pdf: &Pdf, page: usize, issues: &mut Vec<Issue>) -> Vec<Value> {
    let Some(p) = pdf.pages().get(page) else {
        return vec![];
    };
    let p = p.detached();
    let t = p.initial_transform(true).to_kurbo();
    let Some(annots) = p.raw().get::<Array<'_>>(b"Annots") else {
        return vec![];
    };
    let xref = pdf.xref();
    let mut fields = Vec::new();
    let mut seen_fields = HashSet::new();
    let mut destinations = None;
    for m in annots.raw_iter().take(1024) {
        let d = match m {
            MaybeRef::Ref(r) => match xref.get::<Dict<'_>>(ObjectIdentifier::from(r)) {
                Some(d) => d,
                None => continue,
            },
            MaybeRef::NotRef(Object::Dict(d)) => d,
            _ => continue,
        };
        let subtype = d.get::<Name<'_>>(b"Subtype").map(|n| n.as_str().to_string());
        match subtype.as_deref() {
            Some("Widget") => {
                if fields.len() >= 128 {
                    continue;
                }
                let Some((key, field)) = widget_field(&d, t) else {
                    continue;
                };
                if seen_fields.insert(key) {
                    fields.push(field);
                }
            }
            Some("Link") => {
                if issues.len() >= MAX_ISSUES {
                    continue;
                }
                if let Some(issue) = missing_link_issue(pdf, &d, t, &mut destinations) {
                    issues.push(issue);
                }
            }
            _ => {}
        }
    }
    fields
}

fn widget_field<'a>(d: &Dict<'a>, t: Affine) -> Option<(String, Value)> {
    let mut chain: Vec<Dict<'a>> = Vec::new();
    let mut current = Some(d.clone());
    let mut seen = HashSet::new();
    while let Some(c) = current {
        if chain.len() >= 32 {
            break;
        }
        if let Some(id) = c.obj_id()
            && !seen.insert(id)
        {
            break;
        }
        chain.push(c.clone());
        current = c.get::<Dict<'a>>(b"Parent");
    }
    if chain.is_empty() {
        return None;
    }
    // A separate widget is not a field dictionary. Its stray field keys must not shadow the
    // terminal field's type or value. A merged child field has its own partial name.
    let field_chain = if chain.len() > 1 && !d.contains_key(b"T") { &chain[1..] } else { &chain[..] };
    let root_key = chain
        .last()
        .and_then(|c| c.obj_id())
        .map(|id| format!("{} {}", id.obj_number, id.gen_number));
    let mut parts = Vec::new();
    for c in field_chain.iter().rev() {
        if let Some(s) = c.get::<PdfString<'a>>(b"T") {
            let part = decode_text(&s);
            if !part.is_empty() {
                parts.push(part);
            }
        }
    }
    let name = parts.join(".");
    let ff = field_chain.iter().find_map(|c| c.get::<i32>(b"Ff")).unwrap_or(0);
    let ft = field_chain
        .iter()
        .find_map(|c| c.get::<Name<'a>>(b"FT"))
        .map(|n| n.as_str().to_string())
        .unwrap_or_default();
    let kind = match ft.as_str() {
        "Tx" => "text",
        "Btn" if ff & (1 << 16) != 0 => "button",
        "Btn" if ff & (1 << 15) != 0 => "radio",
        "Btn" => "checkbox",
        "Ch" if ff & (1 << 17) != 0 => "combo",
        "Ch" => "list",
        "Sig" => "signature",
        _ => "unknown",
    };
    // Malformed child dictionaries can also invent a /T or change /FT. Restrictions anywhere
    // in the field chain still withhold the value from plugins.
    let restricted = chain.iter().any(|c| {
        c.get::<i32>(b"Ff").is_some_and(|f| f & ((1 << 13) | 4) != 0)
            || c.get::<Name<'a>>(b"FT").is_some_and(|n| n.as_str() == "Sig")
    });
    let value = if restricted {
        Value::Null
    } else {
        field_chain
            .iter()
            .find_map(|c| c.get::<Object<'a>>(b"V"))
            .and_then(pdf_value)
            .unwrap_or(Value::Null)
    };
    let rect = annot_rect(d, t)?;
    let key = root_key.unwrap_or_else(|| format!("name:{name}"));
    Some((
        key,
        json!({
            "name": name,
            "type": kind,
            "value": value,
            "rect": rect_xywh(rect),
        }),
    ))
}

fn pdf_value(o: Object<'_>) -> Option<Value> {
    match o {
        Object::String(s) => Some(Value::String(decode_text(&s))),
        Object::Name(n) => Some(Value::String(String::from_utf8_lossy(n.as_ref()).into_owned())),
        Object::Array(a) => Some(Value::Array(
            a.iter::<Object<'_>>()
                .take(32)
                .filter(|item| !matches!(item, Object::Array(_)))
                .filter_map(pdf_value)
                .collect(),
        )),
        Object::Number(n) => Some(json!(n.as_f64())),
        Object::Boolean(b) => Some(Value::Bool(b)),
        _ => None,
    }
}

fn annot_rect<'a>(d: &Dict<'a>, t: Affine) -> Option<[f32; 4]> {
    let a = d.get::<Array<'a>>(b"Rect")?;
    let v: Vec<f64> = a.iter::<f64>().take(4).collect();
    if v.len() < 4 || !v.iter().all(|n| n.is_finite()) {
        return None;
    }
    let r = [v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])];
    let mut x0 = f64::INFINITY;
    let mut y0 = f64::INFINITY;
    let mut x1 = f64::NEG_INFINITY;
    let mut y1 = f64::NEG_INFINITY;
    for (x, y) in [(r[0], r[1]), (r[2], r[1]), (r[2], r[3]), (r[0], r[3])] {
        let q = t * kurbo::Point::new(x, y);
        x0 = x0.min(q.x);
        y0 = y0.min(q.y);
        x1 = x1.max(q.x);
        y1 = y1.max(q.y);
    }
    Some(round4(x0, y0, x1, y1))
}

fn missing_link_issue<'a>(pdf: &'a Pdf, d: &Dict<'a>, t: Affine, destinations: &mut Option<Destinations<'a>>) -> Option<Issue> {
    // There is nowhere to report an issue without a rectangle. Do not resolve its target.
    let rect = annot_rect(d, t)?;
    let (dest, name) = if let Some(o) = d.get::<Object<'a>>(b"Dest") {
        let name = dest_name(&o);
        (Some(o), name)
    } else {
        let a = d.get::<Dict<'a>>(b"A")?;
        if a.get::<Name<'a>>(b"S").is_none_or(|s| s.as_str() != "GoTo") {
            return None;
        }
        let dest = a.get::<Object<'a>>(b"D");
        let name = dest.as_ref().and_then(dest_name);
        (dest, name)
    };
    if dest.as_ref().is_some_and(|o| destinations.get_or_insert_with(|| Destinations::new(pdf)).resolves(o, 0)) {
        return None;
    }
    let message = match name {
        Some(name) => format!(
            "Missing reference: link destination {} not found",
            truncate_bytes(&name, 64)
        ),
        None => "Missing reference: link destination not found".to_string(),
    };
    Some(Issue { rect, message })
}

fn dest_name(o: &Object<'_>) -> Option<String> {
    match o {
        Object::Name(n) => Some(String::from_utf8_lossy(n.as_ref()).into_owned()),
        Object::String(s) => Some(decode_text(s)),
        _ => None,
    }
}

// One work budget for all links on the page, including destination aliases and name pairs.
// Keep the parsed dictionaries too: even a direct lookup must not reparse a large /Dests map
// for each annotation.
struct Destinations<'a> {
    pdf: &'a Pdf,
    xref: &'a XRef,
    legacy: Option<Dict<'a>>,
    tree: Option<Dict<'a>>,
    remaining: usize,
}

impl<'a> Destinations<'a> {
    fn new(pdf: &'a Pdf) -> Self {
        let xref = pdf.xref();
        let cat = xref.get::<Dict<'a>>(xref.root_id());
        let legacy = cat.as_ref().and_then(|c| c.get::<Dict<'a>>(b"Dests"));
        let tree = cat.and_then(|c| c.get::<Dict<'a>>(b"Names"))
            .and_then(|n| n.get::<Dict<'a>>(b"Dests"));
        Self { pdf, xref, legacy, tree, remaining: 10_000 }
    }

    fn charge(&mut self) -> bool {
        if self.remaining == 0 {
            return false;
        }
        self.remaining -= 1;
        true
    }

    fn resolves(&mut self, o: &Object<'_>, depth: usize) -> bool {
        if depth > 4 || !self.charge() {
            return false;
        }
        match o {
            Object::Array(a) => {
                match a.raw_iter().next() {
                    Some(MaybeRef::Ref(r)) => self.xref.get::<Dict<'_>>(ObjectIdentifier::from(r))
                        .and_then(|d| d.get::<Name<'_>>(b"Type").map(|n| n.as_str() == "Page"))
                        .unwrap_or(false),
                    Some(MaybeRef::NotRef(Object::Number(n))) => (n.as_f64().max(0.0) as usize) < self.pdf.pages().len(),
                    Some(MaybeRef::NotRef(Object::Dict(d))) => d.get::<Name<'_>>(b"Type").is_some_and(|n| n.as_str() == "Page"),
                    _ => false,
                }
            }
            Object::Dict(d) => d.get::<Object<'_>>(b"D").is_some_and(|inner| self.resolves(&inner, depth + 1)),
            Object::Name(n) => self.named(n.as_ref(), depth + 1),
            Object::String(s) => self.named(s.as_bytes(), depth + 1),
            _ => false,
        }
    }

    fn named(&mut self, key: &[u8], depth: usize) -> bool {
        if depth > 4 || !self.charge() {
            return false;
        }
        if let Some(tree) = self.tree.clone()
            && self.name_tree_has(&tree, key, depth, &mut HashSet::new())
        {
            return true;
        }
        // Dict::entries() sorts every key. A name destination is an indexed lookup, not a scan.
        self.legacy.as_ref().and_then(|d| d.get::<Object<'a>>(key))
            .is_some_and(|o| self.resolves(&o, depth + 1))
    }

    fn name_tree_has(&mut self, node: &Dict<'a>, key: &[u8], depth: usize, seen: &mut HashSet<ObjectIdentifier>) -> bool {
        if depth > 32 || !self.charge() {
            return false;
        }
        if let Some(id) = node.obj_id()
            && !seen.insert(id)
        {
            return false;
        }
        if let Some(names) = node.get::<Array<'a>>(b"Names") {
            let mut it = names.raw_iter();
            while self.charge() {
                let (Some(k), Some(v)) = (it.next(), it.next()) else { break };
                let Some(k) = (match k {
                    MaybeRef::Ref(r) => self.xref.get::<Object<'a>>(ObjectIdentifier::from(r)),
                    MaybeRef::NotRef(o) => Some(o),
                }) else { continue };
                let matches = match &k {
                    Object::String(s) => s.as_bytes() == key,
                    Object::Name(n) => n.as_ref() == key,
                    _ => false,
                };
                if matches {
                    let o = match v {
                        MaybeRef::Ref(r) => self.xref.get::<Object<'a>>(ObjectIdentifier::from(r)),
                        MaybeRef::NotRef(o) => Some(o),
                    };
                    if o.is_some_and(|o| self.resolves(&o, depth + 1)) {
                        return true;
                    }
                }
            }
        }
        if self.remaining > 0
            && let Some(kids) = node.get::<Array<'a>>(b"Kids")
        {
            let mut it = kids.raw_iter();
            while self.charge() {
                let Some(kid) = it.next() else { break };
                let kid = match kid {
                    MaybeRef::Ref(r) => self.xref.get::<Dict<'a>>(ObjectIdentifier::from(r)),
                    MaybeRef::NotRef(Object::Dict(d)) => Some(d),
                    _ => None,
                };
                if kid.is_some_and(|d| self.name_tree_has(&d, key, depth + 1, seen)) {
                    return true;
                }
            }
        }
        false
    }
}

#[derive(Clone)]
struct TWord {
    text: String,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
}

impl TWord {
    fn cx(&self) -> f64 {
        (self.x0 + self.x1) * 0.5
    }
    fn cy(&self) -> f64 {
        (self.y0 + self.y1) * 0.5
    }
}

#[derive(Clone)]
struct TLine {
    words: Vec<TWord>,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    text: String,
}

struct TableHit {
    rows: Vec<Vec<String>>,
    x0: f64,
    y0: f64,
    x1: f64,
    y1: f64,
    score: usize,
}

fn merge_segs(mut segs: Vec<(f64, f64, f64)>, tol: f64) -> Vec<(f64, f64, f64)> {
    segs.sort_by(|a, b| a.0.total_cmp(&b.0).then(a.1.total_cmp(&b.1)));
    let mut out: Vec<(f64, f64, f64)> = Vec::new();
    for (fixed, lo, hi) in segs {
        if let Some(last) = out.last_mut()
            && (last.0 - fixed).abs() <= tol
            && lo <= last.2 + tol
            && hi >= last.1 - tol
        {
            last.1 = last.1.min(lo);
            last.2 = last.2.max(hi);
            continue;
        }
        out.push((fixed, lo, hi));
    }
    out
}

fn detect_ruled_table(words: &[TWord], rules: &[reader_core::Rect]) -> Option<TableHit> {
    let mut h_raw = Vec::new();
    let mut v_raw = Vec::new();
    for r in rules.iter().take(1024) {
        let x0 = r.x0 as f64;
        let y0 = r.y0 as f64;
        let x1 = r.x1 as f64;
        let y1 = r.y1 as f64;
        let w = x1 - x0;
        let h = y1 - y0;
        if w <= 0.0 || h <= 0.0 {
            continue;
        }
        if w >= h && w >= 4.0 {
            h_raw.push(((y0 + y1) * 0.5, x0, x1));
        } else if h > w && h >= 4.0 {
            v_raw.push(((x0 + x1) * 0.5, y0, y1));
        }
    }
    let hs = merge_segs(h_raw, 1.5);
    let vs = merge_segs(v_raw, 1.5);
    if hs.len() < 2 || vs.len() < 2 {
        return None;
    }
    let n = hs.len() + vs.len();
    let mut adj: Vec<Vec<usize>> = vec![Vec::new(); n];
    for (i, h) in hs.iter().enumerate() {
        for (j, v) in vs.iter().enumerate() {
            if v.0 >= h.1 - 2.0 && v.0 <= h.2 + 2.0 && h.0 >= v.1 - 2.0 && h.0 <= v.2 + 2.0 {
                let k = hs.len() + j;
                adj[i].push(k);
                adj[k].push(i);
            }
        }
    }
    let mut seen = vec![false; n];
    let mut best: Option<TableHit> = None;
    let mut cells_left = 1536usize;
    for start in 0..n {
        if seen[start] {
            continue;
        }
        let mut stack = vec![start];
        seen[start] = true;
        let mut his = Vec::new();
        let mut vjs = Vec::new();
        while let Some(u) = stack.pop() {
            if u < hs.len() {
                his.push(u);
            } else {
                vjs.push(u - hs.len());
            }
            for &v in &adj[u] {
                if !seen[v] {
                    seen[v] = true;
                    stack.push(v);
                }
            }
        }
        if his.len() < 2 || vjs.len() < 2 {
            continue;
        }
        let mut ys: Vec<f64> = his.iter().map(|&k| hs[k].0).collect();
        let mut xs: Vec<f64> = vjs.iter().map(|&k| vs[k].0).collect();
        ys.sort_by(|a, b| a.total_cmp(b));
        xs.sort_by(|a, b| a.total_cmp(b));
        ys.dedup_by(|a, b| (*a - *b).abs() <= 1.5);
        xs.dedup_by(|a, b| (*a - *b).abs() <= 1.5);
        if ys.len() < 3 || xs.len() < 3 {
            continue;
        }
        let rows_n = ys.len() - 1;
        let cols_n = xs.len() - 1;
        if rows_n < 2 || cols_n < 2 || rows_n * cols_n > cells_left {
            continue;
        }
        cells_left -= rows_n * cols_n;
        let mut rows: Vec<Vec<String>> = Vec::new();
        let mut nonempty = 0usize;
        for r in 0..rows_n {
            let mut row = Vec::new();
            for c in 0..cols_n {
                let (cx0, cy0, cx1, cy1) = (xs[c], ys[r], xs[c + 1], ys[r + 1]);
                let mut cell_words: Vec<&TWord> = words
                    .iter()
                    .filter(|w| {
                        let (wx, wy) = (w.cx(), w.cy());
                        wx >= cx0 - 0.5 && wx <= cx1 + 0.5 && wy >= cy0 - 0.5 && wy <= cy1 + 0.5
                    })
                    .collect();
                cell_words.sort_by(|a, b| a.cy().total_cmp(&b.cy()).then(a.x0.total_cmp(&b.x0)));
                let text = cell_words.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" ");
                if !text.trim().is_empty() {
                    nonempty += 1;
                }
                row.push(text);
            }
            rows.push(row);
        }
        if nonempty < 2 {
            continue;
        }
        rows.retain(|r| r.iter().any(|c| !c.trim().is_empty()));
        if rows.len() < 2 {
            continue;
        }
        let cols = rows.iter().map(|r| r.len()).max().unwrap_or(0);
        let mut keep = vec![false; cols];
        for row in &rows {
            for (c, cell) in row.iter().enumerate() {
                if !cell.trim().is_empty() {
                    keep[c] = true;
                }
            }
        }
        if keep.iter().any(|k| !*k) {
            let mut trimmed = Vec::new();
            for row in &rows {
                let mut rr = Vec::new();
                for (c, cell) in row.iter().enumerate() {
                    if keep.get(c).copied().unwrap_or(false) {
                        rr.push(cell.clone());
                    }
                }
                trimmed.push(rr);
            }
            rows = trimmed;
        }
        let hit = TableHit {
            rows,
            x0: xs[0],
            y0: ys[0],
            x1: xs[xs.len() - 1],
            y1: ys[ys.len() - 1],
            score: nonempty,
        };
        if best.as_ref().is_none_or(|b| hit.score > b.score) {
            best = Some(hit);
        }
    }
    best
}

struct Cand {
    y0: f64,
    y1: f64,
    x0: f64,
    x1: f64,
    cells: Vec<String>,
}

fn detect_aligned_table(lines: &[TLine]) -> Option<TableHit> {
    let mut cands = Vec::new();
    for line in lines {
        if line.words.len() < 2 {
            continue;
        }
        let h = (line.y1 - line.y0).max(1.0);
        let threshold = (h * 0.9).max(8.0);
        let mut cells: Vec<Vec<&TWord>> = Vec::new();
        for w in &line.words {
            if let Some(cell) = cells.last_mut() {
                let prev = cell.last().copied().unwrap();
                if w.x0 - prev.x1 >= threshold {
                    cells.push(vec![w]);
                } else {
                    cell.push(w);
                }
            } else {
                cells.push(vec![w]);
            }
        }
        if cells.len() < 2 {
            continue;
        }
        let cell_texts: Vec<String> = cells
            .iter()
            .map(|c| c.iter().map(|w| w.text.as_str()).collect::<Vec<_>>().join(" "))
            .collect();
        cands.push(Cand {
            y0: line.y0,
            y1: line.y1,
            x0: line.x0,
            x1: line.x1,
            cells: cell_texts,
        });
    }
    if cands.len() < 2 {
        return None;
    }
    cands.sort_by(|a, b| a.y0.total_cmp(&b.y0));
    let mut groups: Vec<Vec<Cand>> = Vec::new();
    for c in cands {
        let mut pending = Some(c);
        if let Some(group) = groups.last_mut() {
            let join = pending.as_ref().zip(group.last()).is_some_and(|(c, prev)| {
                let gap = c.y0 - prev.y1;
                let h = (c.y1 - c.y0).max(prev.y1 - prev.y0).max(1.0);
                gap <= h * 2.5 && gap >= -h
            });
            if join && let Some(c) = pending.take() {
                group.push(c);
            }
        }
        if let Some(c) = pending {
            groups.push(vec![c]);
        }
    }
    let mut best: Option<TableHit> = None;
    for group in groups {
        if group.len() < 2 {
            continue;
        }
        let mut numeric = 0usize;
        let mut nonempty = 0usize;
        for row in &group {
            for cell in &row.cells {
                if !cell.trim().is_empty() {
                    nonempty += 1;
                    if parse_number(cell).is_some() {
                        numeric += 1;
                    }
                }
            }
        }
        // A fallback without rules needs at least one number, else a two-column layout reads as a table.
        if numeric == 0 || nonempty < 4 {
            continue;
        }
        let rows: Vec<Vec<String>> = group.iter().map(|c| c.cells.clone()).collect();
        let x0 = group.iter().map(|c| c.x0).fold(f64::INFINITY, f64::min);
        let x1 = group.iter().map(|c| c.x1).fold(f64::NEG_INFINITY, f64::max);
        let y0 = group[0].y0;
        let y1 = group[group.len() - 1].y1;
        let hit = TableHit {
            rows,
            x0,
            y0,
            x1,
            y1,
            score: nonempty,
        };
        if best.as_ref().is_none_or(|b| hit.score > b.score) {
            best = Some(hit);
        }
    }
    best
}

fn parse_number(s: &str) -> Option<f64> {
    let mut t = s.trim();
    if t.is_empty() {
        return None;
    }
    let mut negative = false;
    if t.starts_with('(') && t.ends_with(')') && t.len() >= 2 {
        negative = true;
        t = &t[1..t.len() - 1];
    }
    let mut cleaned = String::new();
    for ch in t.chars() {
        match ch {
            ',' | ' ' | '\u{a0}' | '$' | '€' | '£' | '¥' => {}
            '\u{2212}' => cleaned.push('-'),
            c => cleaned.push(c),
        }
    }
    let cleaned = cleaned.trim().trim_end_matches('%').trim();
    if cleaned.is_empty() {
        return None;
    }
    let v: f64 = cleaned.parse().ok()?;
    if !v.is_finite() {
        return None;
    }
    Some(if negative { -v } else { v })
}

fn find_caption(lines: &[TLine], x0: f64, y0: f64, x1: f64, y1: f64) -> String {
    let mut best: Option<(f64, &TLine)> = None;
    let mut nearest: Option<(f64, &TLine)> = None;
    for l in lines {
        if l.x1 < x0 || l.x0 > x1 {
            continue;
        }
        let above = l.y1 <= y0 + 6.0 && y0 - l.y1 <= 55.0;
        let below = l.y0 >= y1 - 6.0 && l.y0 - y1 <= 35.0;
        if above || below {
            let dist = if above { y0 - l.y1 } else { l.y0 - y1 };
            let lower = l.text.to_ascii_lowercase();
            let named = lower.starts_with("table")
                || lower.starts_with("tab.")
                || lower.starts_with("tabel")
                || lower.starts_with("tabela")
                || lower.contains("table ");
            if named && best.as_ref().is_none_or(|(d, _)| dist < *d) {
                best = Some((dist, l));
            }
            if above && l.text.trim().len() <= 80 && nearest.as_ref().is_none_or(|(d, _)| dist < *d) {
                nearest = Some((dist, l));
            }
        }
    }
    if let Some((_, l)) = best {
        return l.text.trim().to_string();
    }
    if let Some((_, l)) = nearest {
        let t = l.text.trim();
        if !t.is_empty() && !t.ends_with('.') {
            return t.to_string();
        }
    }
    "Table".to_string()
}
