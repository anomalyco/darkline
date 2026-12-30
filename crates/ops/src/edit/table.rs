//! Direct editing of existing PDF tables: read a page's table geometry into editable cells, replace
//! a cell's text, and add or remove rows, columns or the whole table.
//!
//! Coordinates in the public API are page space: points from the displayed page's top-left, y down
//! (the same transform the reader uses), so rotated and cropped pages behave like upright ones.
//! Edits rewrite only the page's content stream into one new stream object, added and set through
//! the document overlay so undo, redo and rollback work the same as every other operation.

#![allow(clippy::needless_range_loop, clippy::type_complexity)]

use super::content::{self, Operation};
use super::fonts::{self, Align, FontSpec, StandardFont};
use super::images::fmt;
use super::scripts::Setter;
use super::stamp::{add_resource, new_stream, win_ansi_code};
use super::text::{self, ColorOps, ColorSpace, Run, RunTrace};
use super::{EditDoc, PageGeom};
use crate::pdf::{Dict, Obj, Ref};
use crate::util::invalid;
use kurbo::{Affine, Point};
use reader_core::Result;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fmt::Write as _;
use std::rc::Rc;

const INCOMPLETE: &str = "This page's content can't be read to its end.";
const UNKNOWN_FONT: &str = "This text's font uses an encoding the editor can't read.";
const PATTERN: &str = "This table uses a pattern colour that can't be edited safely.";
const IN_FORM: &str = "This table is drawn inside a reusable form, so it can't be edited yet.";
const UNCLASSIFIED: &str = "This table holds drawings or images that can't be moved safely.";
const ANNOT_ROW: &str = "An annotation spans this row. Remove or move it first.";
const ANNOT_TABLE: &str = "This table has annotations on it. Remove or move them first.";
const CLIP_BELOW: &str = "Content below the table is clipped and can't be moved safely.";
const CLIP_CELL: &str = "This table's text is clipped to where it is and can't be moved safely.";
const RESTYLE: &str = "This table's text uses a font or style that can't be reflowed into a new column width.";
const SHARED_RUN: &str = "This cell shares a text run with a neighbouring cell, so it can't be edited safely.";
const SHARED_TABLE: &str = "This table has a text run spanning more than one cell, so it can't be changed structurally.";
const EMBEDDED_STYLE: &str = "This cell uses an embedded font or style that can't be reflowed safely.";
const SPAN_COLUMNS: &str = "Content below the table spans across columns and can't be moved safely.";

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TableKind {
    Lattice,
    Hybrid,
    Stream,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct TableSpan {
    pub row: usize,
    pub col: usize,
    pub rows: usize,
    pub cols: usize,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
pub struct TableGeomIn {
    /// Bounding box `[x0, y0, x1, y1]` in displayed page space (top-left origin, y down).
    pub rect: [f64; 4],
    /// Column edge x-coordinates in displayed page space, strictly increasing (`len == cols + 1`).
    pub xs: Vec<f64>,
    /// Row edge y-coordinates in displayed page space, strictly increasing (`len == rows + 1`).
    pub ys: Vec<f64>,
    #[serde(default)]
    pub spans: Vec<TableSpan>,
    pub kind: TableKind,
}

/// A logical table cell. JSON schema derives are omitted on this type and [`PageTable`] because
/// [`Align`] does not implement `JsonSchema`.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct Cell {
    pub row: usize,
    pub col: usize,
    pub rows: usize,
    pub cols: usize,
    /// Cell rectangle `[x0, y0, x1, y1]` in displayed page space.
    pub rect: [f64; 4],
    pub text: String,
    pub align: Align,
    /// Font size in page-space points.
    pub size: f64,
    /// Font name (without subset tag), e.g. `"Helvetica"`.
    pub font: String,
    /// Fill color RGB in `0.0..=1.0`.
    pub color: [f32; 3],
    /// Cell background fill RGB in `0.0..=1.0`, if any.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub bg: Option<[f32; 3]>,
    /// Measured left inset from `rect[0]` to the cell's text (page points).
    #[serde(default)]
    pub pad_left: f64,
    /// Measured right inset from the cell's text to `rect[2]` (page points).
    #[serde(default)]
    pub pad_right: f64,
    /// Measured top inset from `rect[1]` to the cell's first line (page points).
    #[serde(default)]
    pub pad_top: f64,
    /// First line's baseline in displayed page space, when the cell is non-empty.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub baseline: Option<f64>,
    /// Why this cell can't be edited, if so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
}

#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct PageTable {
    pub geom: TableGeomIn,
    /// One entry per logical cell (merged cells appear once at their top-left `(row, col)`),
    /// ordered row-major (top to bottom, left to right).
    pub cells: Vec<Cell>,
    pub rows: usize,
    pub cols: usize,
    /// Why structural row/column changes are unavailable, if so.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// Actual downward shift (page points) applied to page content below this table by the edit
    /// that produced it (`0.0` when nothing below moved, on deletes, and from `page_tables`).
    #[serde(default)]
    pub shifted_below: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum TableChange {
    AddRow { at: usize },
    DeleteRow { row: usize },
    AddColumn { at: usize },
    DeleteColumn { col: usize },
    DeleteTable,
}

// ---- validation and small geometry helpers ----

fn validate_geom(geom: &TableGeomIn) -> Result<(TableGeomIn, usize, usize)> {
    if geom.xs.len() < 2 || geom.ys.len() < 2 {
        return Err(invalid("A table needs at least one row and one column."));
    }
    if geom.xs.iter().chain(geom.ys.iter()).any(|v| !v.is_finite()) {
        return Err(invalid("The table's edges must be finite numbers."));
    }
    for w in geom.xs.windows(2) {
        if w[1] <= w[0] + 0.5 {
            return Err(invalid("The table's column edges must increase left to right."));
        }
    }
    for w in geom.ys.windows(2) {
        if w[1] <= w[0] + 0.5 {
            return Err(invalid("The table's row edges must increase top to bottom."));
        }
    }
    let cols = geom.xs.len() - 1;
    let rows = geom.ys.len() - 1;
    let mut covered = vec![vec![false; cols]; rows];
    let mut spans = Vec::with_capacity(geom.spans.len());
    for s in &geom.spans {
        if s.rows == 0 || s.cols == 0 {
            return Err(invalid("A merged cell must cover at least one row and column."));
        }
        let Some(r_end) = s.row.checked_add(s.rows) else {
            return Err(invalid("A merged cell reaches outside the table."));
        };
        let Some(c_end) = s.col.checked_add(s.cols) else {
            return Err(invalid("A merged cell reaches outside the table."));
        };
        if r_end > rows || c_end > cols {
            return Err(invalid("A merged cell reaches outside the table."));
        }
        for r in s.row..r_end {
            for c in s.col..c_end {
                if covered[r][c] {
                    return Err(invalid("The table's merged cells overlap."));
                }
                covered[r][c] = true;
            }
        }
        spans.push(*s);
    }
    let mut g = geom.clone();
    g.rect = [geom.xs[0], geom.ys[0], geom.xs[cols], geom.ys[rows]];
    g.spans = spans;
    Ok((g, rows, cols))
}

fn pad_x(size: f64) -> f64 {
    (0.35 * size).clamp(2.0, 6.0)
}

fn pad_y(size: f64) -> f64 {
    (0.25 * size).clamp(1.5, 4.0)
}

fn line_height(size: f64) -> f64 {
    size * 1.2
}

fn standard_code(font: StandardFont, c: char) -> Option<u8> {
    if font.own_encoding() {
        ('\u{20}'..='\u{ff}').contains(&c).then_some(c as u8)
    } else {
        win_ansi_code(c)
    }
}

fn standard_for_name(name: &str) -> StandardFont {
    if let Some(f) = StandardFont::from_name(name) {
        return f;
    }
    let lower = name.to_ascii_lowercase();
    let k = lower.rsplit('+').next().unwrap_or(&lower);
    let mono = ["courier", "mono", "consol", "menlo", "monaco", "code", "cmtt", "sftt"].iter().any(|w| k.contains(w));
    let sans = ["sans", "helvetica", "arial", "grotesk", "gothic", "verdana", "tahoma", "calibri", "segoe"]
        .iter()
        .any(|w| k.contains(w));
    let serif = !sans
        && [
            "times", "serif", "roman", "georgia", "cambria", "caladea", "garamond", "minion", "palatino", "book", "liberation",
        ]
        .iter()
        .any(|w| k.contains(w));
    let bold = ["bold", "black", "heavy", "semibold", "demi", "medium", "cmbx", "sfbx"].iter().any(|w| k.contains(w));
    let italic = ["italic", "oblique", "ital", "cmti", "cmsl", "sfti", "sfsl"].iter().any(|w| k.contains(w));
    if mono {
        return match (bold, italic) {
            (false, false) => StandardFont::Courier,
            (true, false) => StandardFont::CourierBold,
            (false, true) => StandardFont::CourierOblique,
            (true, true) => StandardFont::CourierBoldOblique,
        };
    }
    if serif {
        return match (bold, italic) {
            (false, false) => StandardFont::TimesRoman,
            (true, false) => StandardFont::TimesBold,
            (false, true) => StandardFont::TimesItalic,
            (true, true) => StandardFont::TimesBoldItalic,
        };
    }
    match (bold, italic) {
        (false, false) => StandardFont::Helvetica,
        (true, false) => StandardFont::HelveticaBold,
        (false, true) => StandardFont::HelveticaOblique,
        (true, true) => StandardFont::HelveticaBoldOblique,
    }
}

// ---- page content ----

struct PageContent {
    pid: Ref,
    geom: PageGeom,
    page_w: f64,
    page_h: f64,
    ops: Vec<Operation>,
    complete: bool,
    resources: Dict,
    resources_ref: Option<Ref>,
}

fn read_page_content(d: &EditDoc, page: usize) -> Result<PageContent> {
    let pid = d.page(page)?;
    let geom = PageGeom::of(d, pid);
    let (page_w, page_h) = geom.size();
    let pd = d.get_dict(pid).ok_or_else(|| invalid("the page object is missing"))?;
    let parts: Vec<Obj> = match pd.get(b"Contents").map(|c| d.resolve(c)) {
        Some(Obj::Array(a)) => a,
        Some(s @ Obj::Stream(_)) => vec![s],
        _ => Vec::new(),
    };
    let mut content = Vec::new();
    let mut decodable = true;
    for part in parts {
        if let Obj::Stream(s) = d.resolve(&part) {
            match d.stream_decoded(&s) {
                Some(bytes) => {
                    content.extend_from_slice(&bytes);
                    content.push(b'\n');
                }
                None => decodable = false,
            }
        }
    }
    let res_obj = d.inherited(pid, b"Resources");
    let resources_ref = res_obj.as_ref().and_then(Obj::as_ref);
    let resources = res_obj
        .map(|o| d.resolve(&o))
        .and_then(|o| o.as_dict().cloned())
        .unwrap_or_default();
    let (ops, _spans, parsed_complete) = content::parse_spans(&content);
    Ok(PageContent { pid, geom, page_w, page_h, ops, complete: decodable && parsed_complete, resources, resources_ref })
}

// ---- content walk: styles, rules, fills, paths, clips, text positions ----

#[derive(Clone)]
struct FormFontInfo {
    two_byte: bool,
    widths: HashMap<u32, f64>,
    default: f64,
    scale: f64,
    ascent: f64,
    descent: f64,
    x_min: f64,
    x_max: f64,
}

#[derive(Clone)]
struct TextState {
    /// Already-resolved font metrics from the stream that executed `Tf` (`Rc` so `q` is O(1)).
    font: Option<Rc<FormFontInfo>>,
    size: f64,
    tc: f64,
    tw: f64,
    th: f64,
    tl: f64,
    tr: i64,
    rise: f64,
}

impl Default for TextState {
    fn default() -> Self {
        TextState { font: None, size: 0.0, tc: 0.0, tw: 0.0, th: 1.0, tl: 0.0, tr: 0, rise: 0.0 }
    }
}

#[derive(Clone)]
struct GState {
    ctm: Affine,
    fill: [f32; 3],
    fill_cs: ColorSpace,
    fill_cs_op: Option<Operation>,
    fill_ops: ColorOps,
    stroke: [f32; 3],
    stroke_cs: ColorSpace,
    stroke_cs_op: Option<Operation>,
    stroke_ops: ColorOps,
    lw: f64,
    miter_limit: f64,
    text: TextState,
    clips: Vec<TableClip>,
}

impl GState {
    fn initial() -> GState {
        GState {
            ctm: Affine::IDENTITY,
            fill: [0.0; 3],
            fill_cs: ColorSpace::DeviceGray,
            fill_cs_op: None,
            fill_ops: ColorOps::Device(Operation::new("g", vec![Obj::Int(0)])),
            stroke: [0.0; 3],
            stroke_cs: ColorSpace::DeviceGray,
            stroke_cs_op: None,
            stroke_ops: ColorOps::Device(Operation::new("G", vec![Obj::Int(0)])),
            lw: 1.0,
            miter_limit: 10.0,
            text: TextState::default(),
            clips: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq)]
struct TableClip {
    block: Option<usize>,
    rect: Option<[f64; 4]>,
    exact: bool,
}

#[derive(Clone)]
struct QBlock {
    start: usize,
    end: Option<usize>,
    parent: Option<usize>,
    /// Page space to text/content space at the block's opening.
    m_before: Affine,
    in_bt: bool,
}

#[derive(Clone)]
struct OpCtx {
    blocks: Vec<usize>,
    clips: Vec<TableClip>,
    in_bt: bool,
    m: Affine,
}

impl Default for OpCtx {
    fn default() -> Self {
        OpCtx { blocks: Vec::new(), clips: Vec::new(), in_bt: false, m: Affine::IDENTITY }
    }
}

#[derive(Clone)]
struct Paint {
    rgb: [f64; 3],
    ops: ColorOps,
}

#[derive(Clone)]
struct Rule {
    h: bool,
    pos: f64,
    a: f64,
    b: f64,
    width: f64,
    paint: Paint,
    /// True for a stroked line, false for a thin filled rectangle rule.
    stroke: bool,
}

#[derive(Clone, Debug, PartialEq)]
struct EdgeStyle {
    width: f64,
    color: ColorOps,
}

fn edge_styles_match(a: &EdgeStyle, b: &EdgeStyle) -> bool {
    (a.width - b.width).abs() <= 0.01 && a.color == b.color
}

/// A fill colour's operators in their stroke forms (g -> G, rg -> RG, ...), for filled rules.
fn stroke_color_ops(ops: &ColorOps) -> ColorOps {
    fn conv(op: &Operation) -> Operation {
        let name = match op.operator.as_str() {
            "g" => "G",
            "rg" => "RG",
            "k" => "K",
            "cs" => "CS",
            "sc" => "SC",
            "scn" => "SCN",
            other => other,
        };
        Operation::new(name, op.operands.clone())
    }
    match ops {
        ColorOps::Device(o) => ColorOps::Device(conv(o)),
        ColorOps::Raw(v) => ColorOps::Raw(v.iter().map(conv).collect()),
        ColorOps::Pattern => ColorOps::Pattern,
        ColorOps::Unknown => ColorOps::Unknown,
    }
}

#[derive(Clone)]
struct FillRect {
    rect: [f64; 4],
    paint: Paint,
}

#[derive(Clone)]
struct ShapeSub {
    pts: Vec<Point>,
    closed: bool,
    curve: bool,
}

#[derive(Clone, Default)]
struct ShapeBuild {
    subs: Vec<ShapeSub>,
    clip: bool,
}

impl ShapeBuild {
    fn is_empty(&self) -> bool {
        self.subs.is_empty() && !self.clip
    }

    fn push(&mut self, op: &Operation, m: Affine) -> bool {
        let n = |i: usize| op.operands.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0);
        match op.operator.as_str() {
            "W" | "W*" => {
                self.clip = true;
                true
            }
            "m" => {
                let p = m * Point::new(n(0), n(1));
                self.subs.push(ShapeSub { pts: vec![p], closed: false, curve: false });
                true
            }
            "l" => {
                let p = m * Point::new(n(0), n(1));
                match self.subs.last_mut() {
                    Some(s) => s.pts.push(p),
                    None => self.subs.push(ShapeSub { pts: vec![p], closed: false, curve: false }),
                }
                true
            }
            "c" => {
                let p = m * Point::new(n(4), n(5));
                let c1 = m * Point::new(n(0), n(1));
                let c2 = m * Point::new(n(2), n(3));
                match self.subs.last_mut() {
                    Some(s) => {
                        s.pts.push(c1);
                        s.pts.push(c2);
                        s.pts.push(p);
                        s.curve = true;
                    }
                    None => self.subs.push(ShapeSub { pts: vec![c1, c2, p], closed: false, curve: true }),
                }
                true
            }
            "v" => {
                let p = m * Point::new(n(2), n(3));
                let c = m * Point::new(n(0), n(1));
                match self.subs.last_mut() {
                    Some(s) => {
                        s.pts.push(c);
                        s.pts.push(p);
                        s.curve = true;
                    }
                    None => self.subs.push(ShapeSub { pts: vec![c, p], closed: false, curve: true }),
                }
                true
            }
            "y" => {
                let p = m * Point::new(n(2), n(3));
                let c = m * Point::new(n(0), n(1));
                match self.subs.last_mut() {
                    Some(s) => {
                        s.pts.push(c);
                        s.pts.push(p);
                        s.curve = true;
                    }
                    None => self.subs.push(ShapeSub { pts: vec![c, p], closed: false, curve: true }),
                }
                true
            }
            "h" => {
                if let Some(s) = self.subs.last_mut() {
                    s.closed = true;
                }
                true
            }
            "re" => {
                let (x, y, w, h) = (n(0), n(1), n(2), n(3));
                let pts = [(x, y), (x + w, y), (x + w, y + h), (x, y + h)].map(|(px, py)| m * Point::new(px, py)).to_vec();
                self.subs.push(ShapeSub { pts, closed: true, curve: false });
                true
            }
            _ => false,
        }
    }

    fn bbox(&self) -> Option<[f64; 4]> {
        let pts: Vec<Point> = self.subs.iter().flat_map(|s| s.pts.iter().copied()).collect();
        (!pts.is_empty()).then(|| point_bbox(&pts))
    }

    fn clip_rect(&self) -> (Option<[f64; 4]>, bool) {
        let Some(bbox) = self.bbox() else { return (None, false) };
        let exact = self.subs.len() == 1 && !self.subs[0].curve && is_axis_rect(&self.subs[0], &self.subs[0].pts, bbox);
        (Some(bbox), exact)
    }
}

struct PathPaint {
    op: usize,
    bbox: [f64; 4],
    fills: bool,
    strokes: bool,
    closes: bool,
    fill: Paint,
    stroke: Paint,
    subs: Vec<ShapeSub>,
}

#[derive(Clone)]
struct ImagePaint {
    op: usize,
    bbox: [f64; 4],
}

#[derive(Clone)]
struct FormPaint {
    op: usize,
    /// Union of all painted mark boxes in this Form invocation.
    bbox: [f64; 4],
    /// Individual painted mark boxes in page space (clipped to the Form's `/BBox` and clips).
    marks: Vec<[f64; 4]>,
}

#[derive(Clone)]
struct ShadingPaint {
    op: usize,
    bbox: [f64; 4],
}

struct WalkData {
    rules: Vec<Rule>,
    fills: Vec<FillRect>,
    paths: Vec<PathPaint>,
    images: Vec<ImagePaint>,
    forms_painted: Vec<FormPaint>,
    shadings: Vec<ShadingPaint>,
    blocks: Vec<QBlock>,
    ctx: HashMap<usize, OpCtx>,
}

fn point_bbox(pts: &[Point]) -> [f64; 4] {
    [
        pts.iter().map(|p| p.x).fold(f64::INFINITY, f64::min),
        pts.iter().map(|p| p.y).fold(f64::INFINITY, f64::min),
        pts.iter().map(|p| p.x).fold(f64::NEG_INFINITY, f64::max),
        pts.iter().map(|p| p.y).fold(f64::NEG_INFINITY, f64::max),
    ]
}

fn is_axis_rect(sub: &ShapeSub, pts: &[Point], bbox: [f64; 4]) -> bool {
    if sub.curve {
        return false;
    }
    let corners_pts: &[Point] = if pts.len() == 4 {
        pts
    } else if pts.len() == 5 && (pts[4] - pts[0]).hypot() <= 0.75 {
        &pts[..4]
    } else {
        return false;
    };
    let tol = 0.75;
    let mut seen = [false; 4];
    for p in corners_pts {
        let ix = if (p.x - bbox[0]).abs() <= tol {
            0
        } else if (p.x - bbox[2]).abs() <= tol {
            1
        } else {
            return false;
        };
        let iy = if (p.y - bbox[1]).abs() <= tol {
            0
        } else if (p.y - bbox[3]).abs() <= tol {
            1
        } else {
            return false;
        };
        let k = if ix == 0 { 0 } else { 2 } + if iy == 0 { 0 } else { 1 };
        seen[k] = true;
    }
    seen.iter().all(|&b| b)
}

fn paint_of(rgb: [f32; 3], ops: ColorOps) -> Paint {
    Paint { rgb: [rgb[0] as f64, rgb[1] as f64, rgb[2] as f64], ops }
}

fn collect_shape(sb: &ShapeBuild, paint: &str, lw: f64, gs: &GState, walk: &mut WalkData) {
    let fills = matches!(paint, "f" | "F" | "f*" | "B" | "B*" | "b" | "b*");
    let strokes = matches!(paint, "S" | "s" | "B" | "B*" | "b" | "b*");
    let closes = matches!(paint, "s" | "b" | "b*");
    let fill_paint = paint_of(gs.fill, gs.fill_ops.clone());
    let stroke_paint = paint_of(gs.stroke, gs.stroke_ops.clone());
    for sub in &sb.subs {
        if sub.pts.is_empty() {
            continue;
        }
        let pts = &sub.pts;
        let bbox = point_bbox(pts);
        let (w, h) = (bbox[2] - bbox[0], bbox[3] - bbox[1]);
        let rect_like = is_axis_rect(sub, pts, bbox);
        let thin_fill = fills && rect_like && w.max(h) >= 4.0 && w.min(h) <= 3.5;
        if thin_fill {
            if w >= h {
                walk.rules.push(Rule {
                    h: true,
                    pos: (bbox[1] + bbox[3]) / 2.0,
                    a: bbox[0],
                    b: bbox[2],
                    width: h.max(0.05),
                    paint: fill_paint.clone(),
                    stroke: false,
                });
            } else {
                walk.rules.push(Rule {
                    h: false,
                    pos: (bbox[0] + bbox[2]) / 2.0,
                    a: bbox[1],
                    b: bbox[3],
                    width: w.max(0.05),
                    paint: fill_paint.clone(),
                    stroke: false,
                });
            }
        } else if fills && rect_like && w > 0.1 && h > 0.1 {
            walk.fills.push(FillRect { rect: bbox, paint: fill_paint.clone() });
        }
        if strokes && !thin_fill && !sub.curve {
            let mut segs: Vec<(Point, Point)> = pts.windows(2).map(|w| (w[0], w[1])).collect();
            if (sub.closed || closes) && pts.len() > 2 {
                segs.push((pts[pts.len() - 1], pts[0]));
            }
            for (p, q) in segs {
                let dx = (q.x - p.x).abs();
                let dy = (q.y - p.y).abs();
                if dy <= 0.75 && dx >= 4.0 {
                    walk.rules.push(Rule {
                        h: true,
                        pos: (p.y + q.y) / 2.0,
                        a: p.x.min(q.x),
                        b: p.x.max(q.x),
                        width: lw,
                        paint: stroke_paint.clone(),
                        stroke: true,
                    });
                } else if dx <= 0.75 && dy >= 4.0 {
                    walk.rules.push(Rule {
                        h: false,
                        pos: (p.x + q.x) / 2.0,
                        a: p.y.min(q.y),
                        b: p.y.max(q.y),
                        width: lw,
                        paint: stroke_paint.clone(),
                        stroke: true,
                    });
                }
            }
        }
    }
}

fn affine_of(ops: &[Obj]) -> Option<Affine> {
    if ops.len() != 6 {
        return None;
    }
    let mut v = [0.0f64; 6];
    for (i, o) in ops.iter().enumerate() {
        let x = o.as_f64()?;
        if !x.is_finite() {
            return None;
        }
        v[i] = x;
    }
    Some(Affine::new(v))
}

fn form_matrix(d: &EditDoc, dict: &Dict) -> Option<Affine> {
    let Some(raw) = d.dget(dict, b"Matrix") else {
        return Some(Affine::IDENTITY);
    };
    if matches!(raw, Obj::Null) {
        return Some(Affine::IDENTITY);
    }
    let a = raw.as_array()?;
    if a.len() != 6 {
        return None;
    }
    let mut v = [0.0f64; 6];
    for (i, o) in a.iter().enumerate() {
        let x = d.resolve(o).as_f64()?;
        if !x.is_finite() {
            return None;
        }
        v[i] = x;
    }
    Some(Affine::new(v))
}

fn strict_rect_of(d: &EditDoc, o: &Obj) -> Option<[f64; 4]> {
    let a = d.resolve(o);
    let arr = a.as_array()?;
    if arr.len() < 4 {
        return None;
    }
    let mut v = [0.0f64; 4];
    for i in 0..4 {
        let x = d.resolve(&arr[i]).as_f64()?;
        if !x.is_finite() {
            return None;
        }
        v[i] = x;
    }
    Some([v[0].min(v[2]), v[1].min(v[3]), v[0].max(v[2]), v[1].max(v[3])])
}

fn strict_point_bbox(pts: &[Point]) -> Option<[f64; 4]> {
    if pts.is_empty() {
        return None;
    }
    let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
    for p in pts {
        if !p.x.is_finite() || !p.y.is_finite() {
            return None;
        }
        b = [b[0].min(p.x), b[1].min(p.y), b[2].max(p.x), b[3].max(p.y)];
    }
    b.iter().all(|v| v.is_finite()).then_some(b)
}

fn intersect_rects(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    if !a.iter().all(|v| v.is_finite()) || !b.iter().all(|v| v.is_finite()) {
        return None;
    }
    let r = [a[0].max(b[0]), a[1].max(b[1]), a[2].min(b[2]), a[3].min(b[3])];
    (r[2] > r[0] && r[3] > r[1]).then_some(r)
}

fn rect_union(a: [f64; 4], b: [f64; 4]) -> [f64; 4] {
    [a[0].min(b[0]), a[1].min(b[1]), a[2].max(b[2]), a[3].max(b[3])]
}

fn stroke_pad(m: Affine, lw: f64, miter_limit: f64) -> Option<f64> {
    if !lw.is_finite() || !miter_limit.is_finite() {
        return None;
    }
    let c = m.as_coeffs();
    if !c.iter().all(|v| v.is_finite()) {
        return None;
    }
    // Frobenius norm bounds the largest singular value even under arbitrary shear.
    let scale = (c[0] * c[0] + c[1] * c[1] + c[2] * c[2] + c[3] * c[3]).sqrt().max(0.01);
    let factor = miter_limit.abs().max(std::f64::consts::SQRT_2);
    let pad = (lw.abs() * scale * 0.5 * factor).max(1.0) + 0.25;
    pad.is_finite().then_some(pad)
}

fn expand_rect(r: [f64; 4], pad: f64) -> Option<[f64; 4]> {
    if !pad.is_finite() {
        return None;
    }
    let out = [r[0] - pad, r[1] - pad, r[2] + pad, r[3] + pad];
    out.iter().all(|v| v.is_finite()).then_some(out)
}

fn unit_bbox(m: Affine) -> [f64; 4] {
    let pts = [Point::new(0.0, 0.0), Point::new(1.0, 0.0), Point::new(1.0, 1.0), Point::new(0.0, 1.0)].map(|p| m * p);
    point_bbox(&pts)
}

// ISO 32000-1 §8.10 Form XObject painted-bounds walker.
// Shared page-wide budgets and decoded/parsed caches bound total CPU and memory across all Form
// invocations so malicious recursive/diamond/bomb forms fail safe conservatively to `/BBox`.
const MAX_FORM_DEPTH: usize = 8;
const MAX_FORM_VISITS: usize = 256;
const MAX_FORM_OPS: usize = 50_000;
const MAX_FORM_STREAM_BYTES: usize = 1024 * 1024;
const MAX_FORM_MARKS: usize = 512;
const MAX_FORM_GSTATE_DEPTH: usize = 128;

#[derive(Clone, Copy, PartialEq, Eq)]
enum FormOutcome {
    Done,
    BudgetExceeded,
}

struct FormCache {
    ops_left: usize,
    visits_left: usize,
    streams: HashMap<Ref, Option<Rc<Vec<Operation>>>>,
    fonts: HashMap<Ref, Option<Rc<FormFontInfo>>>,
}

impl FormCache {
    fn new() -> Self {
        FormCache {
            ops_left: MAX_FORM_OPS,
            visits_left: MAX_FORM_VISITS,
            streams: HashMap::new(),
            fonts: HashMap::new(),
        }
    }

    fn form_ops(&mut self, d: &EditDoc, rf: Option<Ref>, st: &crate::pdf::StreamObj) -> Option<Rc<Vec<Operation>>> {
        if let Some(r) = rf
            && let Some(cached) = self.streams.get(&r)
        {
            return cached.clone();
        }
        let parsed = d.stream_decoded_bounded(st, MAX_FORM_STREAM_BYTES).and_then(|bytes| {
            let (ops, complete) = content::parse_complete(&bytes);
            complete.then(|| Rc::new(ops))
        });
        if let Some(r) = rf {
            self.streams.insert(r, parsed.clone());
        }
        parsed
    }

    fn resolve_font(&mut self, d: &EditDoc, fonts: &Dict, name: &[u8]) -> Option<Rc<FormFontInfo>> {
        let entry = fonts.get(name)?;
        if let Some(r) = entry.as_ref() {
            if let Some(cached) = self.fonts.get(&r) {
                return cached.clone();
            }
            let loaded = load_form_font_info(d, entry).map(Rc::new);
            self.fonts.insert(r, loaded.clone());
            loaded
        } else {
            load_form_font_info(d, entry).map(Rc::new)
        }
    }
}

struct FormMarks {
    active_refs: HashSet<Ref>,
    active_direct: HashSet<(Option<Ref>, Vec<u8>)>,
    active_direct_res: HashSet<Ref>,
    marks: Vec<[f64; 4]>,
    union: Option<[f64; 4]>,
    collapsed: bool,
}

impl FormMarks {
    fn new() -> Self {
        FormMarks {
            active_refs: HashSet::new(),
            active_direct: HashSet::new(),
            active_direct_res: HashSet::new(),
            marks: Vec::new(),
            union: None,
            collapsed: false,
        }
    }

    fn push_mark(&mut self, r: [f64; 4]) {
        if !r.iter().all(|v| v.is_finite()) || r[2] <= r[0] || r[3] <= r[1] {
            return;
        }
        let u = match self.union {
            Some(cur) => rect_union(cur, r),
            None => r,
        };
        self.union = Some(u);
        if self.collapsed {
            self.marks.clear();
            self.marks.push(u);
            return;
        }
        if self.marks.len() >= MAX_FORM_MARKS {
            self.collapsed = true;
            self.marks.clear();
            self.marks.push(u);
        } else {
            self.marks.push(r);
        }
    }
}

#[derive(Clone)]
struct FormGState {
    ctm: Affine,
    lw: f64,
    miter_limit: f64,
    text: TextState,
    clip: [f64; 4],
}

fn load_form_font_info(d: &EditDoc, entry: &Obj) -> Option<FormFontInfo> {
    let dict = d.resolve(entry).as_dict().cloned()?;
    let subtype = d.dget(&dict, b"Subtype").and_then(|o| o.as_name().map(|n| n.to_vec())).unwrap_or_default();
    if subtype == b"Type3" || subtype.is_empty() {
        return None;
    }
    let vertical = match d.dget(&dict, b"Encoding") {
        Some(Obj::Name(n)) => n.ends_with(b"-V"),
        Some(Obj::Stream(s)) => d.dget(&s.dict, b"WMode").and_then(|w| w.as_f64()) == Some(1.0),
        _ => false,
    };
    if vertical {
        return None;
    }
    let mut ascent = 1.0f64;
    let mut descent = -0.3f64;
    let mut x_min = -0.25f64;
    let mut x_max = 0.25f64;
    let apply_fd = |fd: &Dict, ascent: &mut f64, descent: &mut f64, x_min: &mut f64, x_max: &mut f64| {
        if let Some(a) = d.dget(fd, b"Ascent").and_then(|o| o.as_f64()).filter(|a| a.is_finite() && *a > 0.0) {
            *ascent = (*ascent).max(a / 1000.0);
        }
        if let Some(ds) = d.dget(fd, b"Descent").and_then(|o| o.as_f64()).filter(|ds| ds.is_finite() && *ds < 0.0) {
            *descent = (*descent).min(ds / 1000.0);
        }
        if let Some(bb) = d.dget(fd, b"FontBBox").and_then(|o| strict_rect_of(d, &o)) {
            *x_min = (*x_min).min(bb[0] / 1000.0);
            *x_max = (*x_max).max(bb[2] / 1000.0);
            *descent = (*descent).min(bb[1] / 1000.0);
            *ascent = (*ascent).max(bb[3] / 1000.0);
        }
    };
    if subtype == b"Type0" {
        let enc = d.dget(&dict, b"Encoding").and_then(|o| o.as_name().map(|n| n.to_vec())).unwrap_or_default();
        if enc != b"Identity-H" {
            return None;
        }
        let df = d
            .dget(&dict, b"DescendantFonts")
            .and_then(|a| a.as_array().and_then(|a| a.first().cloned()))
            .map(|x| d.resolve(&x))
            .and_then(|x| x.as_dict().cloned())?;
        // CIDFonts use `/DW` (ISO 32000-1 §9.7.4.3), never `/MissingWidth`.
        let default = d.dget(&df, b"DW").and_then(|o| o.as_f64()).filter(|v| v.is_finite()).unwrap_or(1000.0);
        if let Some(fd) = d.dget(&df, b"FontDescriptor").and_then(|o| o.as_dict().cloned()) {
            apply_fd(&fd, &mut ascent, &mut descent, &mut x_min, &mut x_max);
        }
        let mut widths = HashMap::new();
        if let Some(Obj::Array(w)) = d.dget(&df, b"W") {
            let w: Vec<Obj> = w.iter().map(|x| d.resolve(x)).collect();
            let mut i = 0;
            while i < w.len() {
                let c = w[i].as_f64().filter(|v| v.is_finite() && *v >= 0.0)?;
                match w.get(i + 1) {
                    Some(Obj::Array(ws)) => {
                        for (k, x) in ws.iter().enumerate() {
                            let val = d.resolve(x).as_f64().filter(|v| v.is_finite())?;
                            if let Some(code) = (c as u32).checked_add(k as u32) {
                                widths.insert(code, val);
                            }
                        }
                        i += 2;
                    }
                    Some(e) => {
                        let e = e.as_f64().filter(|v| v.is_finite() && *v >= c)?;
                        let val = w.get(i + 2).and_then(|x| x.as_f64()).filter(|v| v.is_finite())?;
                        for code in c as u32..=(e as u32).min((c as u32).saturating_add(65535)) {
                            widths.insert(code, val);
                        }
                        i += 3;
                    }
                    None => return None,
                }
            }
        }
        return Some(FormFontInfo { two_byte: true, widths, default, scale: 0.001, ascent, descent, x_min, x_max });
    }
    let fd = d.dget(&dict, b"FontDescriptor").and_then(|o| o.as_dict().cloned());
    let mut default = 500.0f64;
    let mut embedded = false;
    if let Some(ref fd) = fd {
        apply_fd(fd, &mut ascent, &mut descent, &mut x_min, &mut x_max);
        if let Some(m) = d.dget(fd, b"MissingWidth").and_then(|o| o.as_f64()).filter(|v| v.is_finite()) {
            default = m;
        }
        embedded = [b"FontFile".as_slice(), b"FontFile2", b"FontFile3"].iter().any(|k| d.dget(fd, k).is_some_and(|o| !matches!(o, Obj::Null)));
    }
    let mut widths = HashMap::new();
    match d.dget(&dict, b"Widths") {
        Some(Obj::Array(ws)) => {
            let first = d.dget(&dict, b"FirstChar").and_then(|o| o.as_f64()).filter(|v| v.is_finite() && *v >= 0.0).unwrap_or(0.0) as u32;
            for (k, x) in ws.iter().enumerate() {
                let val = d.resolve(x).as_f64().filter(|v| v.is_finite())?;
                if let Some(code) = first.checked_add(k as u32) {
                    widths.insert(code, val);
                }
            }
        }
        None | Some(Obj::Null) => {
            // Only fall back to built-in standard-14 WinAnsi widths when unembedded and using a
            // standard WinAnsi/default encoding without `/Differences`.
            if embedded {
                return None;
            }
            let enc_ok = match d.dget(&dict, b"Encoding") {
                None | Some(Obj::Null) => true,
                Some(Obj::Name(n)) => n == b"WinAnsiEncoding",
                _ => false,
            };
            if !enc_ok {
                return None;
            }
            let base = d.dget(&dict, b"BaseFont").and_then(|o| o.as_name().map(|n| n.to_vec())).unwrap_or_default();
            if base.contains(&b'+') || super::stamp::standard_width(&base, b'a').is_none() {
                return None;
            }
            for c in 0..=255u8 {
                widths.insert(c as u32, super::stamp::standard_width(&base, c).unwrap_or(556.0));
            }
        }
        _ => return None,
    }
    Some(FormFontInfo { two_byte: false, widths, default, scale: 0.001, ascent, descent, x_min, x_max })
}

#[derive(Default)]
struct FormPath {
    pts: Vec<Point>,
    has_current: bool,
    clip: bool,
}

impl FormPath {
    fn is_empty(&self) -> bool {
        self.pts.is_empty() && !self.clip
    }

    fn push(&mut self, op: &Operation, m: Affine) {
        let n = |i: usize| op.operands.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0);
        match op.operator.as_str() {
            "W" | "W*" => self.clip = true,
            "m" => {
                self.pts.push(m * Point::new(n(0), n(1)));
                self.has_current = true;
            }
            "l" if self.has_current => {
                self.pts.push(m * Point::new(n(0), n(1)));
            }
            "c" if self.has_current => {
                self.pts.push(m * Point::new(n(0), n(1)));
                self.pts.push(m * Point::new(n(2), n(3)));
                self.pts.push(m * Point::new(n(4), n(5)));
            }
            "v" | "y" if self.has_current => {
                self.pts.push(m * Point::new(n(0), n(1)));
                self.pts.push(m * Point::new(n(2), n(3)));
            }
            "re" => {
                let (x, y, w, h) = (n(0), n(1), n(2), n(3));
                for (px, py) in [(x, y), (x + w, y), (x + w, y + h), (x, y + h)] {
                    self.pts.push(m * Point::new(px, py));
                }
                self.has_current = true;
            }
            _ => {}
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn walk_form_xobject(
    d: &EditDoc,
    entry: &Obj,
    st: &crate::pdf::StreamObj,
    form_name: &[u8],
    parent_res: &Dict,
    parent_res_ref: Option<Ref>,
    to_page: Affine,
    page_rect: [f64; 4],
    parent_ctm: Affine,
    parent_lw: f64,
    parent_miter: f64,
    parent_text: &TextState,
    parent_clip: Option<[f64; 4]>,
    depth: usize,
    cache: &mut FormCache,
    ctx: &mut FormMarks,
) -> FormOutcome {
    let Some(bb) = d.dget(&st.dict, b"BBox").and_then(|x| strict_rect_of(d, &x)) else {
        if depth > 0
            && let Some(pc) = parent_clip
        {
            ctx.push_mark(pc);
        }
        return FormOutcome::Done;
    };
    let fm_opt = form_matrix(d, &st.dict);
    let fm = fm_opt.unwrap_or(Affine::IDENTITY);
    let form_ctm = parent_ctm * fm;
    let m = to_page * form_ctm;
    let pts = [(bb[0], bb[1]), (bb[2], bb[1]), (bb[0], bb[3]), (bb[2], bb[3])].map(|(x, y)| m * Point::new(x, y));
    let Some(form_box) = strict_point_bbox(&pts) else {
        ctx.push_mark(parent_clip.unwrap_or(page_rect));
        return FormOutcome::Done;
    };
    let clipped_box = match parent_clip {
        Some(pc) => match intersect_rects(form_box, pc) {
            Some(r) => r,
            None => return FormOutcome::Done,
        },
        None if form_box[2] > form_box[0] && form_box[3] > form_box[1] => form_box,
        None => return FormOutcome::Done,
    };
    if fm_opt.is_none() || depth >= MAX_FORM_DEPTH {
        ctx.push_mark(clipped_box);
        return FormOutcome::Done;
    }
    if cache.visits_left == 0 {
        ctx.push_mark(clipped_box);
        return FormOutcome::BudgetExceeded;
    }
    let rf = entry.as_ref();
    let dk = rf.is_none().then(|| (parent_res_ref, form_name.to_vec()));
    let owned_res;
    let (res, res_ref): (&Dict, Option<Ref>) = match d.dget(&st.dict, b"Resources").and_then(|o| o.as_dict().cloned()) {
        Some(r) => {
            owned_res = r;
            (&owned_res, st.dict.get(b"Resources").and_then(Obj::as_ref))
        }
        None => (parent_res, parent_res_ref),
    };
    let cycle = rf.is_some_and(|r| ctx.active_refs.contains(&r))
        || dk.as_ref().is_some_and(|k| ctx.active_direct.contains(k))
        || (rf.is_none() && res_ref.is_some_and(|rr| ctx.active_direct_res.contains(&rr)));
    if cycle {
        ctx.push_mark(clipped_box);
        return FormOutcome::Done;
    }
    let Some(ops) = cache.form_ops(d, rf, st) else {
        ctx.push_mark(clipped_box);
        return FormOutcome::Done;
    };
    if ops.len() > cache.ops_left {
        cache.ops_left = 0;
        ctx.push_mark(clipped_box);
        return FormOutcome::BudgetExceeded;
    }
    cache.ops_left -= ops.len();
    cache.visits_left -= 1;

    if let Some(r) = rf {
        ctx.active_refs.insert(r);
    }
    if let Some(ref k) = dk {
        ctx.active_direct.insert(k.clone());
    }
    let direct_res = if rf.is_none() { res_ref.filter(|rr| ctx.active_direct_res.insert(*rr)) } else { None };

    let xobjects = d.dget(res, b"XObject").and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    let fonts = d.dget(res, b"Font").and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    let ext_gstates = d.dget(res, b"ExtGState").and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    let mut gs = FormGState {
        ctm: form_ctm,
        lw: if parent_lw.is_finite() { parent_lw.abs() } else { 1.0 },
        miter_limit: if parent_miter.is_finite() && parent_miter > 0.0 { parent_miter } else { 10.0 },
        text: parent_text.clone(),
        clip: clipped_box,
    };
    let mut stack: Vec<FormGState> = Vec::new();
    let mut tm = Affine::IDENTITY;
    let mut tlm = Affine::IDENTITY;
    let mut tm_uncertain = false;
    let mut path = FormPath::default();
    let mut outcome = FormOutcome::Done;

    for op in ops.iter() {
        let name = op.operator.as_str();
        let o = op.operands.as_slice();
        let n = |k: usize| o.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
        if matches!(name, "m" | "l" | "c" | "v" | "y" | "h" | "re" | "W" | "W*") {
            path.push(op, to_page * gs.ctm);
            continue;
        }
        if matches!(name, "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n") {
            if !path.is_empty() {
                let sb = std::mem::take(&mut path);
                if name != "n" && !sb.pts.is_empty() {
                    match strict_point_bbox(&sb.pts) {
                        None => ctx.push_mark(gs.clip),
                        Some(mut bbox) => {
                            let strokes = matches!(name, "S" | "s" | "B" | "B*" | "b" | "b*");
                            let expanded = if strokes {
                                stroke_pad(to_page * gs.ctm, gs.lw, gs.miter_limit).and_then(|pad| expand_rect(bbox, pad))
                            } else if bbox[2] <= bbox[0] || bbox[3] <= bbox[1] {
                                // Degenerate zero-area filled paths render as hairline strokes.
                                expand_rect(bbox, 1.0)
                            } else {
                                Some(bbox)
                            };
                            match expanded {
                                None => ctx.push_mark(gs.clip),
                                Some(b) => {
                                    bbox = b;
                                    if let Some(clipped) = intersect_rects(bbox, gs.clip) {
                                        ctx.push_mark(clipped);
                                    }
                                }
                            }
                        }
                    }
                }
                if sb.clip
                    && !sb.pts.is_empty()
                    && let Some(cb) = strict_point_bbox(&sb.pts)
                {
                    gs.clip = intersect_rects(gs.clip, cb).unwrap_or([0.0, 0.0, 0.0, 0.0]);
                }
            }
            continue;
        }
        match name {
            "q" => {
                if stack.len() >= MAX_FORM_GSTATE_DEPTH {
                    ctx.push_mark(clipped_box);
                    outcome = FormOutcome::BudgetExceeded;
                    break;
                }
                stack.push(gs.clone());
            }
            "Q" => {
                if let Some(s) = stack.pop() {
                    gs = s;
                }
            }
            "cm" => {
                if let Some(m) = affine_of(o) {
                    gs.ctm *= m;
                }
            }
            "w" => {
                if let Some(w) = o.first().and_then(|x| x.as_f64()).filter(|w| w.is_finite()) {
                    gs.lw = w.abs();
                }
            }
            "M" => {
                if let Some(ml) = o.first().and_then(|x| x.as_f64()).filter(|v| v.is_finite() && *v > 0.0) {
                    gs.miter_limit = ml;
                }
            }
            "gs" => {
                if let Some(gname) = o.first().and_then(|x| x.as_name())
                    && let Some(eg) = ext_gstates.get(gname).map(|e| d.resolve(e)).and_then(|e| e.as_dict().cloned())
                {
                    if let Some(w) = d.dget(&eg, b"LW").and_then(|x| x.as_f64()).filter(|w| w.is_finite()) {
                        gs.lw = w.abs();
                    }
                    if let Some(ml) = d.dget(&eg, b"ML").and_then(|x| x.as_f64()).filter(|v| v.is_finite() && *v > 0.0) {
                        gs.miter_limit = ml;
                    }
                    if d.dget(&eg, b"Font").is_some_and(|o| !matches!(o, Obj::Null)) {
                        gs.text.font = None;
                    }
                }
            }
            "BT" => {
                tm = Affine::IDENTITY;
                tlm = Affine::IDENTITY;
                tm_uncertain = false;
            }
            "ET" => {}
            "Tf" => {
                gs.text.font = o.first().and_then(|x| x.as_name()).and_then(|fname| cache.resolve_font(d, &fonts, fname));
                gs.text.size = n(1);
            }
            "Tc" => gs.text.tc = n(0),
            "Tw" => gs.text.tw = n(0),
            "Tz" => gs.text.th = n(0) / 100.0,
            "TL" => gs.text.tl = n(0),
            "Tr" => gs.text.tr = n(0) as i64,
            "Ts" => gs.text.rise = n(0),
            "Td" | "TD" => {
                if name == "TD" {
                    gs.text.tl = -n(1);
                }
                tlm *= Affine::translate((n(0), n(1)));
                tm = tlm;
                tm_uncertain = false;
            }
            "Tm" => {
                if let Some(m) = affine_of(o) {
                    tm = m;
                    tlm = m;
                    tm_uncertain = false;
                }
            }
            "T*" => {
                tlm *= Affine::translate((0.0, -gs.text.tl));
                tm = tlm;
                tm_uncertain = false;
            }
            "Tj" | "TJ" | "'" | "\"" => {
                let items: Vec<Obj> = match name {
                    "TJ" => o.first().and_then(|a| a.as_array().cloned()).unwrap_or_default(),
                    "Tj" => o.first().cloned().into_iter().collect(),
                    "'" => {
                        tlm *= Affine::translate((0.0, -gs.text.tl));
                        tm = tlm;
                        tm_uncertain = false;
                        o.first().cloned().into_iter().collect()
                    }
                    _ => {
                        gs.text.tw = n(0);
                        gs.text.tc = n(1);
                        tlm *= Affine::translate((0.0, -gs.text.tl));
                        tm = tlm;
                        tm_uncertain = false;
                        o.get(2).cloned().into_iter().collect()
                    }
                };
                let has_bytes = items.iter().any(|it| matches!(it, Obj::Str(b) if !b.is_empty()));
                let paints = has_bytes && !matches!(gs.text.tr, 3 | 7);
                let finite_state = gs.text.size.is_finite()
                    && gs.text.th.is_finite()
                    && gs.text.tc.is_finite()
                    && gs.text.tw.is_finite()
                    && gs.text.rise.is_finite();
                if !finite_state || (paints && tm_uncertain) {
                    if paints {
                        ctx.push_mark(gs.clip);
                    }
                    tm_uncertain = true;
                    continue;
                }
                let Some(f) = gs.text.font.as_ref() else {
                    if paints {
                        ctx.push_mark(gs.clip);
                    }
                    tm_uncertain = true;
                    continue;
                };
                let mut bb = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
                let asc = f.ascent;
                let desc = f.descent;
                let step = if f.two_byte { 2 } else { 1 };
                let mut non_finite = false;
                for it in &items {
                    match it {
                        Obj::Str(bytes) => {
                            if step == 2 && bytes.len() % 2 != 0 {
                                non_finite = true;
                                tm_uncertain = true;
                                break;
                            }
                            for cb in bytes.chunks(step) {
                                let code = cb.iter().fold(0u32, |a, &b| a << 8 | b as u32);
                                let w0 = f.widths.get(&code).copied().unwrap_or(f.default) * f.scale;
                                if paints {
                                    let t = to_page
                                        * gs.ctm
                                        * tm
                                        * Affine::new([gs.text.size * gs.text.th, 0.0, 0.0, gs.text.size, 0.0, gs.text.rise]);
                                    let x0 = w0.min(0.0).min(f.x_min);
                                    let x1 = w0.max(0.0).max(f.x_max);
                                    for (x, y) in [(x0, desc), (x1, desc), (x0, asc), (x1, asc)] {
                                        let p = t * Point::new(x, y);
                                        if !p.x.is_finite() || !p.y.is_finite() {
                                            non_finite = true;
                                        }
                                        bb = [bb[0].min(p.x), bb[1].min(p.y), bb[2].max(p.x), bb[3].max(p.y)];
                                    }
                                }
                                let space = if step == 1 && code == 32 { gs.text.tw } else { 0.0 };
                                tm *= Affine::translate(((w0 * gs.text.size + gs.text.tc + space) * gs.text.th, 0.0));
                            }
                        }
                        other => {
                            if let Some(v) = other.as_f64() {
                                tm *= Affine::translate((-v / 1000.0 * gs.text.size * gs.text.th, 0.0));
                            }
                        }
                    }
                }
                if paints {
                    if non_finite || !bb.iter().all(|v| v.is_finite()) {
                        ctx.push_mark(gs.clip);
                    } else {
                        let expanded = if matches!(gs.text.tr, 1 | 2 | 5 | 6) {
                            stroke_pad(to_page * gs.ctm, gs.lw, gs.miter_limit).and_then(|pad| expand_rect(bb, pad))
                        } else if bb[2] <= bb[0] || bb[3] <= bb[1] {
                            expand_rect(bb, 1.0)
                        } else {
                            Some(bb)
                        };
                        match expanded {
                            None => ctx.push_mark(gs.clip),
                            Some(b) => {
                                if let Some(clipped) = intersect_rects(b, gs.clip) {
                                    ctx.push_mark(clipped);
                                }
                            }
                        }
                    }
                }
            }
            "BI" => {
                // Inline image parsing in `content::parse_spans` can desync from the renderer on
                // binary `EI` patterns, so fail safe to the form's active clip.
                ctx.push_mark(gs.clip);
            }
            "sh" => {
                ctx.push_mark(gs.clip);
            }
            "Do" => {
                let Some(xname) = o.first().and_then(|x| x.as_name()) else {
                    ctx.push_mark(gs.clip);
                    continue;
                };
                let Some(child_entry) = xobjects.get(xname) else {
                    ctx.push_mark(gs.clip);
                    continue;
                };
                match d.resolve(child_entry) {
                    Obj::Stream(child_st) => match d.dget(&child_st.dict, b"Subtype").and_then(|o| o.as_name().map(|n| n.to_vec())).as_deref() {
                        Some(b"Image") => {
                            let pts = [Point::new(0.0, 0.0), Point::new(1.0, 0.0), Point::new(1.0, 1.0), Point::new(0.0, 1.0)]
                                .map(|p| to_page * gs.ctm * p);
                            match strict_point_bbox(&pts) {
                                None => ctx.push_mark(gs.clip),
                                Some(b) => {
                                    if let Some(clipped) = intersect_rects(b, gs.clip) {
                                        ctx.push_mark(clipped);
                                    }
                                }
                            }
                        }
                        Some(b"Form") => {
                            if walk_form_xobject(
                                d,
                                child_entry,
                                &child_st,
                                xname,
                                res,
                                res_ref,
                                to_page,
                                page_rect,
                                gs.ctm,
                                gs.lw,
                                gs.miter_limit,
                                &gs.text,
                                Some(gs.clip),
                                depth + 1,
                                cache,
                                ctx,
                            ) == FormOutcome::BudgetExceeded
                            {
                                ctx.push_mark(clipped_box);
                                outcome = FormOutcome::BudgetExceeded;
                                break;
                            }
                        }
                        _ => ctx.push_mark(gs.clip),
                    },
                    _ => {
                        ctx.push_mark(gs.clip);
                    }
                }
            }
            _ => {}
        }
    }

    if let Some(r) = rf {
        ctx.active_refs.remove(&r);
    }
    if let Some(k) = dk {
        ctx.active_direct.remove(&k);
    }
    if let Some(rr) = direct_res {
        ctx.active_direct_res.remove(&rr);
    }
    outcome
}

#[allow(clippy::too_many_arguments)]
fn form_painted_bounds(
    d: &EditDoc,
    op: usize,
    entry: &Obj,
    st: &crate::pdf::StreamObj,
    form_name: &[u8],
    pc: &PageContent,
    to_page: Affine,
    gs: &GState,
    cache: &mut FormCache,
) -> Option<FormPaint> {
    // Do NOT intersect with the outer page clip here: `plan_rewrite` checks whether shifting
    // `FormPaint.bbox` stays inside each page clip, so `bbox` must reflect the unclipped painted
    // extent inside the form's `/BBox` (otherwise shifting `Do` alone under a stationary page clip
    // could slide previously clipped-out marks into view).
    let page_rect = [0.0, 0.0, pc.page_w, pc.page_h];
    let mut ctx = FormMarks::new();
    let _ = walk_form_xobject(
        d,
        entry,
        st,
        form_name,
        &pc.resources,
        pc.resources_ref,
        to_page,
        page_rect,
        gs.ctm,
        gs.lw,
        gs.miter_limit,
        &gs.text,
        None,
        0,
        cache,
        &mut ctx,
    );
    let bbox = ctx.union?;
    (!ctx.marks.is_empty()).then_some(FormPaint { op, bbox, marks: ctx.marks })
}

fn analyze_walk(d: &EditDoc, pc: &PageContent) -> Result<WalkData> {
    let to_page = pc.geom.to_page();
    let (page_w, page_h) = (pc.page_w, pc.page_h);
    let mut walk = WalkData {
        rules: Vec::new(),
        fills: Vec::new(),
        paths: Vec::new(),
        images: Vec::new(),
        forms_painted: Vec::new(),
        shadings: Vec::new(),
        blocks: Vec::new(),
        ctx: HashMap::new(),
    };
    let xobjects = d.dget(&pc.resources, b"XObject").and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    let page_fonts = d.dget(&pc.resources, b"Font").and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    let ext_gstates = d.dget(&pc.resources, b"ExtGState").and_then(|x| x.as_dict().cloned()).unwrap_or_default();
    let mut form_cache = FormCache::new();
    let covers = |r: Option<[f64; 4]>| r.is_some_and(|r| r[0] <= 1.0 && r[1] <= 1.0 && r[2] >= page_w - 1.0 && r[3] >= page_h - 1.0);
    let mut gs = GState::initial();
    let mut stack: Vec<GState> = Vec::new();
    let mut open: Vec<usize> = Vec::new();
    let mut in_bt = false;
    let mut shape = ShapeBuild::default();
    let snapshot = |open: &Vec<usize>, gs: &GState, in_bt: bool| OpCtx {
        blocks: open.clone(),
        clips: gs.clips.clone(),
        in_bt,
        m: to_page * gs.ctm,
    };
    for (idx, op) in pc.ops.iter().enumerate() {
        let name = op.operator.as_str();
        let o = op.operands.as_slice();
        let n = |k: usize| o.get(k).and_then(|x| x.as_f64()).unwrap_or(0.0);
        if matches!(name, "m" | "l" | "c" | "v" | "y" | "h" | "re" | "W" | "W*") {
            let m = to_page * gs.ctm;
            shape.push(op, m);
            continue;
        }
        if matches!(name, "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n") {
            if !shape.is_empty() {
                let sb = std::mem::take(&mut shape);
                if sb.clip {
                    let (rect, exact) = sb.clip_rect();
                    if !covers(rect) {
                        gs.clips.push(TableClip { block: open.last().copied(), rect, exact });
                    }
                }
                if name != "n"
                    && let Some(bbox) = sb.bbox()
                {
                    let c = (to_page * gs.ctm).as_coeffs();
                    let scale = ((c[0].hypot(c[1]) + c[2].hypot(c[3])) / 2.0).max(0.01);
                    let lw = (gs.lw * scale).max(0.05);
                    let fills = matches!(name, "f" | "F" | "f*" | "B" | "B*" | "b" | "b*");
                    let strokes = matches!(name, "S" | "s" | "B" | "B*" | "b" | "b*");
                    let closes = matches!(name, "s" | "b" | "b*");
                    walk.paths.push(PathPaint {
                        op: idx,
                        bbox,
                        fills,
                        strokes,
                        closes,
                        fill: paint_of(gs.fill, gs.fill_ops.clone()),
                        stroke: paint_of(gs.stroke, gs.stroke_ops.clone()),
                        subs: sb.subs.clone(),
                    });
                    collect_shape(&sb, name, lw, &gs, &mut walk);
                    walk.ctx.insert(idx, snapshot(&open, &gs, in_bt));
                }
            }
            continue;
        }
        match name {
            "q" => {
                let id = walk.blocks.len();
                let parent = open.last().copied();
                walk.blocks.push(QBlock { start: idx, end: None, parent, m_before: to_page * gs.ctm, in_bt });
                open.push(id);
                stack.push(gs.clone());
            }
            "Q" => {
                if let Some(id) = open.pop() {
                    walk.blocks[id].end = Some(idx);
                }
                if let Some(s) = stack.pop() {
                    gs = s;
                }
            }
            "cm" => {
                if let Some(m) = affine_of(o) {
                    gs.ctm *= m;
                }
            }
            name if text::is_fill_color_op(name) => {
                text::apply_fill_color(op, &mut gs.fill, &mut gs.fill_ops, &mut gs.fill_cs, &mut gs.fill_cs_op);
            }
            name if text::is_stroke_color_op(name) => {
                text::apply_stroke_color(op, &mut gs.stroke, &mut gs.stroke_ops, &mut gs.stroke_cs, &mut gs.stroke_cs_op);
            }
            "w" => gs.lw = n(0),
            "M" => {
                if let Some(ml) = o.first().and_then(|x| x.as_f64()).filter(|v| v.is_finite() && *v > 0.0) {
                    gs.miter_limit = ml;
                }
            }
            "gs" => {
                if let Some(gname) = o.first().and_then(|x| x.as_name())
                    && let Some(eg) = ext_gstates.get(gname).map(|e| d.resolve(e)).and_then(|e| e.as_dict().cloned())
                {
                    if let Some(w) = d.dget(&eg, b"LW").and_then(|x| x.as_f64()).filter(|w| w.is_finite() && *w >= 0.0) {
                        gs.lw = w;
                    }
                    if let Some(ml) = d.dget(&eg, b"ML").and_then(|x| x.as_f64()).filter(|v| v.is_finite() && *v > 0.0) {
                        gs.miter_limit = ml;
                    }
                    if d.dget(&eg, b"Font").is_some_and(|o| !matches!(o, Obj::Null)) {
                        gs.text.font = None;
                    }
                }
            }
            "Tf" => {
                gs.text.font = o.first().and_then(|x| x.as_name()).and_then(|fname| form_cache.resolve_font(d, &page_fonts, fname));
                gs.text.size = n(1);
            }
            "Tc" => gs.text.tc = n(0),
            "Tw" => gs.text.tw = n(0),
            "Tz" => gs.text.th = n(0) / 100.0,
            "TL" => gs.text.tl = n(0),
            "TD" => gs.text.tl = -n(1),
            "Tr" => gs.text.tr = n(0) as i64,
            "Ts" => gs.text.rise = n(0),
            "BT" => in_bt = true,
            "ET" => in_bt = false,
            "Tj" | "TJ" | "'" | "\"" => {
                if name == "\"" {
                    gs.text.tw = n(0);
                    gs.text.tc = n(1);
                }
                walk.ctx.insert(idx, snapshot(&open, &gs, in_bt));
            }
            "Do" => {
                let xname = o.first().and_then(|x| x.as_name()).unwrap_or_default();
                if let Some(entry) = xobjects.get(xname)
                    && let Obj::Stream(st) = d.resolve(entry)
                {
                    match d.dget(&st.dict, b"Subtype").and_then(|o| o.as_name().map(|n| n.to_vec())).as_deref() {
                        Some(b"Image") => {
                            let b = unit_bbox(to_page * gs.ctm);
                            walk.images.push(ImagePaint { op: idx, bbox: b });
                            walk.ctx.insert(idx, snapshot(&open, &gs, in_bt));
                        }
                        Some(b"Form") => {
                            if let Some(fp) = form_painted_bounds(d, idx, entry, &st, xname, pc, to_page, &gs, &mut form_cache) {
                                walk.forms_painted.push(fp);
                                walk.ctx.insert(idx, snapshot(&open, &gs, in_bt));
                            }
                        }
                        _ => {}
                    }
                }
            }
            "BI" => {
                let b = unit_bbox(to_page * gs.ctm);
                walk.images.push(ImagePaint { op: idx, bbox: b });
                walk.ctx.insert(idx, snapshot(&open, &gs, in_bt));
            }
            "sh" => {
                let mut b = [0.0, 0.0, page_w, page_h];
                for c in &gs.clips {
                    if let Some(r) = c.rect {
                        b = [b[0].max(r[0]), b[1].max(r[1]), b[2].min(r[2]), b[3].min(r[3])];
                    }
                }
                if b[2] < b[0] || b[3] < b[1] {
                    b = [0.0, 0.0, 0.0, 0.0];
                }
                walk.shadings.push(ShadingPaint { op: idx, bbox: b });
                walk.ctx.insert(idx, snapshot(&open, &gs, in_bt));
            }
            _ => {}
        }
    }
    Ok(walk)
}

// ---- table model ----

#[derive(Clone)]
struct CellData {
    row: usize,
    col: usize,
    rows: usize,
    cols: usize,
    rect: [f64; 4],
    text: String,
    align: Align,
    size: f64,
    font: StandardFont,
    color: [f32; 3],
    color_ops: ColorOps,
    bg: Option<[f32; 3]>,
    bg_ops: Option<ColorOps>,
    pad_left: f64,
    pad_right: f64,
    pad_top: f64,
    baseline: Option<f64>,
    why: Option<String>,
    has_text: bool,
    runs: Vec<usize>,
    source: Option<usize>,
}

struct LogicalCell {
    row: usize,
    col: usize,
    rows: usize,
    cols: usize,
    rect: [f64; 4],
}

fn logical_grid(g: &TableGeomIn) -> Vec<LogicalCell> {
    let rows = g.ys.len() - 1;
    let cols = g.xs.len() - 1;
    let mut covered = vec![vec![false; cols]; rows];
    let mut cells = Vec::new();
    for r in 0..rows {
        for c in 0..cols {
            if covered[r][c] {
                continue;
            }
            let sp = g.spans.iter().find(|s| s.row == r && s.col == c);
            let (rs, cs) = sp.map(|s| (s.rows, s.cols)).unwrap_or((1, 1));
            for rr in r..r + rs {
                for cc in c..c + cs {
                    covered[rr][cc] = true;
                }
            }
            let rect = [g.xs[c], g.ys[r], g.xs[c + cs], g.ys[r + rs]];
            cells.push(LogicalCell { row: r, col: c, rows: rs, cols: cs, rect });
        }
    }
    cells
}

fn rect_contains_eps(outer: [f64; 4], inner: [f64; 4], eps: f64) -> bool {
    inner[0] >= outer[0] - eps && inner[2] <= outer[2] + eps && inner[1] >= outer[1] - eps && inner[3] <= outer[3] + eps
}

fn infer_align(min_x: f64, max_x: f64, cell_rect: [f64; 4]) -> Align {
    let cell_w = cell_rect[2] - cell_rect[0];
    let text_w = max_x - min_x;
    if cell_w - text_w > 8.0 {
        let left_gap = min_x - cell_rect[0];
        let right_gap = cell_rect[2] - max_x;
        if (left_gap - right_gap).abs() <= 3.0f64.max(0.12 * cell_w) {
            Align::Center
        } else if right_gap + 4.0 < left_gap && right_gap < 0.25 * cell_w {
            Align::Right
        } else {
            Align::Left
        }
    } else {
        Align::Left
    }
}

struct CellExtract {
    text: String,
    font: StandardFont,
    size: f64,
    align: Align,
    color: [f32; 3],
    color_ops: ColorOps,
    pad_left: f64,
    pad_right: f64,
    pad_top: f64,
    baseline: Option<f64>,
}

fn ordered_lines(runs: &[usize], traces: &[RunTrace]) -> Vec<Vec<usize>> {
    let mut order: Vec<usize> = runs.to_vec();
    order.sort_by(|&a, &b| {
        traces[a]
            .baseline
            .partial_cmp(&traces[b].baseline)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(traces[a].op.cmp(&traces[b].op))
    });
    let mut lines: Vec<(f64, f64, Vec<usize>)> = Vec::new();
    for idx in order {
        let size = traces[idx].size.abs().max(0.1);
        let base = traces[idx].baseline;
        if let Some(last) = lines.last_mut()
            && (base - last.0).abs() <= 0.45 * last.1.max(size)
        {
            last.1 = last.1.max(size);
            last.2.push(idx);
            continue;
        }
        lines.push((base, size, vec![idx]));
    }
    lines.into_iter().map(|l| l.2).collect()
}

fn line_boxes(runs: &[usize], traces: &[RunTrace]) -> Vec<[f64; 4]> {
    ordered_lines(runs, traces)
        .into_iter()
        .filter_map(|line| {
            let mut b = [f64::INFINITY, f64::INFINITY, f64::NEG_INFINITY, f64::NEG_INFINITY];
            let mut any = false;
            for i in line {
                let r = traces[i].rect;
                if r.iter().all(|v| v.is_finite()) {
                    b = [b[0].min(r[0]), b[1].min(r[1]), b[2].max(r[2]), b[3].max(r[3])];
                    any = true;
                }
            }
            any.then_some(b)
        })
        .collect()
}

fn extract_cell(runs: &[usize], runs_pub: &[Run], traces: &[RunTrace], cell_rect: [f64; 4]) -> CellExtract {
    let mut lines = ordered_lines(runs, traces);
    // Order each line left to right by its runs' boxes.
    for line in &mut lines {
        line.sort_by(|&a, &b| traces[a].rect[0].partial_cmp(&traces[b].rect[0]).unwrap_or(std::cmp::Ordering::Equal));
    }
    let mut line_texts = Vec::new();
    for line in &lines {
        let mut s = String::new();
        let mut prev_x1: Option<f64> = None;
        let mut prev_size = 0.0f64;
        let mut prev_ends_ws = false;
        for &idx in line {
            let raw = runs_pub[idx].text.as_str();
            let starts_ws = raw.chars().next().is_some_and(|c| c.is_whitespace());
            let ends_ws = raw.chars().last().is_some_and(|c| c.is_whitespace());
            let t = raw.trim();
            let r = &traces[idx];
            if t.is_empty() {
                if !raw.is_empty() {
                    prev_ends_ws = true;
                }
                prev_x1 = Some(r.rect[2]);
                prev_size = r.size;
                continue;
            }
            if let Some(px1) = prev_x1 {
                let gap = r.rect[0] - px1;
                let s_ends_ws = s.chars().last().is_some_and(|c| c.is_whitespace());
                if !s_ends_ws && (prev_ends_ws || starts_ws || gap > 0.12 * r.size.max(prev_size)) {
                    s.push(' ');
                }
            }
            s.push_str(t);
            prev_x1 = Some(r.rect[2]);
            prev_size = r.size;
            prev_ends_ws = ends_ws;
        }
        let s = s.trim().to_string();
        if !s.is_empty() {
            line_texts.push(s);
        }
    }
    let text = line_texts.join("\n");
    let mut sizes: Vec<f64> = runs.iter().map(|&i| runs_pub[i].size).filter(|s| s.is_finite() && *s > 0.0).collect();
    sizes.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let size = if sizes.is_empty() {
        10.0
    } else if sizes.len() % 2 == 1 {
        sizes[sizes.len() / 2]
    } else {
        (sizes[sizes.len() / 2 - 1] + sizes[sizes.len() / 2]) / 2.0
    }
    .clamp(4.0, 72.0);
    let base_run = runs
        .iter()
        .copied()
        .max_by_key(|&i| runs_pub[i].text.chars().count())
        .unwrap_or_else(|| runs[0]);
    let font = standard_for_name(&runs_pub[base_run].font);
    let color = runs_pub[base_run].color;
    let color_ops = traces[base_run].fill_ops.clone();
    let min_x = runs.iter().map(|&i| traces[i].rect[0]).fold(f64::INFINITY, f64::min);
    let max_x = runs.iter().map(|&i| traces[i].rect[2]).fold(f64::NEG_INFINITY, f64::max);
    let min_y = runs.iter().map(|&i| traces[i].rect[1]).fold(f64::INFINITY, f64::min);
    let align = infer_align(min_x, max_x, cell_rect);
    let cell_w = cell_rect[2] - cell_rect[0];
    let raw_left = (min_x - cell_rect[0]).max(1.0);
    let raw_right = (cell_rect[2] - max_x).max(1.0);
    let pad_left = if align == Align::Left { raw_left.min((cell_w * 0.45).max(1.0)) } else { raw_left };
    let pad_right = if align == Align::Right { raw_right.min((cell_w * 0.45).max(1.0)) } else { raw_right };
    let pad_top = (min_y - cell_rect[1]).max(0.5);
    let baseline = lines.first().and_then(|l| l.first()).map(|&i| traces[i].baseline).filter(|b| b.is_finite());
    CellExtract { text, font, size, align, color, color_ops, pad_left, pad_right, pad_top, baseline }
}

fn snap_edge(v: f64, edges: &[f64], tol: f64) -> Option<usize> {
    let mut best: Option<(f64, usize)> = None;
    for (i, &e) in edges.iter().enumerate() {
        let d = (v - e).abs();
        if d <= tol && best.is_none_or(|(bd, _)| d < bd) {
            best = Some((d, i));
        }
    }
    best.map(|(_, i)| i)
}

struct ComputedEdges {
    h: Vec<Vec<Option<EdgeStyle>>>,
    v: Vec<Vec<Option<EdgeStyle>>>,
    max_width: f64,
    pattern: bool,
    /// A narrower rule of a different colour was painted over a wider rule on the same edge.
    layered: bool,
}

fn paint_edge(slot: &mut Option<EdgeStyle>, style: &EdgeStyle, layered: &mut bool) {
    match slot {
        None => *slot = Some(style.clone()),
        // Painter's order: an equal-or-wider later rule covers the earlier one completely.
        Some(cur) if style.width + 0.001 >= cur.width => *slot = Some(style.clone()),
        // A narrower rule of the same colour is invisible inside the wider one; a different
        // colour forms a layered/striped border that a single EdgeStyle cannot represent.
        Some(cur) if style.color != cur.color => *layered = true,
        Some(_) => {}
    }
}

fn compute_edges(g: &TableGeomIn, rows: usize, cols: usize, rules: &[Rule]) -> ComputedEdges {
    let (xs, ys) = (&g.xs, &g.ys);
    let mut h: Vec<Vec<Option<EdgeStyle>>> = vec![vec![None; cols]; rows + 1];
    let mut v: Vec<Vec<Option<EdgeStyle>>> = vec![vec![None; cols + 1]; rows];
    let mut pattern = false;
    let mut layered = false;
    let mut max_width = 0.0f64;
    for rule in rules {
        if rule.a > rule.b {
            continue;
        }
        let style = EdgeStyle {
            width: rule.width.clamp(0.05, 16.0),
            color: if rule.stroke { rule.paint.ops.clone() } else { stroke_color_ops(&rule.paint.ops) },
        };
        if rule.h {
            let Some(i) = snap_edge(rule.pos, ys, 3.0) else { continue };
            let (Some(c0), Some(c1)) = (snap_edge(rule.a, xs, 3.0), snap_edge(rule.b, xs, 3.0)) else { continue };
            if c0 >= c1 {
                continue;
            }
            if !matches!(style.color, ColorOps::Device(_) | ColorOps::Raw(_)) {
                pattern = true;
            }
            max_width = max_width.max(style.width);
            for slot in &mut h[i][c0..c1] {
                paint_edge(slot, &style, &mut layered);
            }
        } else {
            let Some(j) = snap_edge(rule.pos, xs, 3.0) else { continue };
            let (Some(r0), Some(r1)) = (snap_edge(rule.a, ys, 3.0), snap_edge(rule.b, ys, 3.0)) else { continue };
            if r0 >= r1 {
                continue;
            }
            if !matches!(style.color, ColorOps::Device(_) | ColorOps::Raw(_)) {
                pattern = true;
            }
            max_width = max_width.max(style.width);
            for row in &mut v[r0..r1] {
                paint_edge(&mut row[j], &style, &mut layered);
            }
        }
    }
    ComputedEdges { h, v, max_width: if max_width > 0.0 { max_width } else { 0.75 }, pattern, layered }
}

// ---- table geometry classification ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum PathClass {
    Rule,
    CellFill,
    Backdrop,
    Unclassified,
}

fn near_edge(v: f64, edges: &[f64], tol: f64) -> bool {
    edges.iter().any(|e| (v - e).abs() <= tol)
}

fn sub_segments(sub: &ShapeSub, closes: bool) -> Vec<(Point, Point)> {
    let mut segs: Vec<(Point, Point)> = sub.pts.windows(2).map(|w| (w[0], w[1])).collect();
    if (sub.closed || closes) && sub.pts.len() > 2 {
        segs.push((sub.pts[sub.pts.len() - 1], sub.pts[0]));
    }
    segs
}

fn rule_span(p: Point, q: Point, xs: &[f64], ys: &[f64], tr: [f64; 4]) -> Option<(bool, usize, usize, usize)> {
    let pad = 3.0;
    let (xmin, xmax) = (tr[0] - pad, tr[2] + pad);
    let (ymin, ymax) = (tr[1] - pad, tr[3] + pad);
    let dx = (q.x - p.x).abs();
    let dy = (q.y - p.y).abs();
    if dy <= 0.75 && dx >= 4.0 {
        let y = (p.y + q.y) / 2.0;
        let (a, b) = (p.x.min(q.x), p.x.max(q.x));
        if !(a >= xmin && b <= xmax && y >= ymin && y <= ymax) {
            return None;
        }
        let i = snap_edge(y, ys, 3.0)?;
        let c0 = snap_edge(a, xs, 3.0)?;
        let c1 = snap_edge(b, xs, 3.0)?;
        (c0 < c1).then_some((true, i, c0, c1))
    } else if dx <= 0.75 && dy >= 4.0 {
        let x = (p.x + q.x) / 2.0;
        let (a, b) = (p.y.min(q.y), p.y.max(q.y));
        if !(a >= ymin && b <= ymax && x >= xmin && x <= xmax) {
            return None;
        }
        let j = snap_edge(x, xs, 3.0)?;
        let r0 = snap_edge(a, ys, 3.0)?;
        let r1 = snap_edge(b, ys, 3.0)?;
        (r0 < r1).then_some((false, j, r0, r1))
    } else {
        None
    }
}

fn seg_is_table_rule(p: Point, q: Point, xs: &[f64], ys: &[f64], tr: [f64; 4]) -> bool {
    rule_span(p, q, xs, ys, tr).is_some()
}

fn thin_rect_snaps(r: [f64; 4], xs: &[f64], ys: &[f64]) -> bool {
    let (w, h) = (r[2] - r[0], r[3] - r[1]);
    if w.max(h) < 4.0 || w.min(h) > 3.5 || w.min(h) <= 0.01 {
        return false;
    }
    if w >= h {
        if snap_edge((r[1] + r[3]) / 2.0, ys, 3.0).is_none() {
            return false;
        }
        let (Some(c0), Some(c1)) = (snap_edge(r[0], xs, 3.0), snap_edge(r[2], xs, 3.0)) else { return false };
        c0 < c1
    } else {
        if snap_edge((r[0] + r[2]) / 2.0, xs, 3.0).is_none() {
            return false;
        }
        let (Some(r0), Some(r1)) = (snap_edge(r[1], ys, 3.0), snap_edge(r[3], ys, 3.0)) else { return false };
        r0 < r1
    }
}

fn sub_rect(sub: &ShapeSub) -> Option<[f64; 4]> {
    if sub.curve || sub.pts.len() < 4 {
        return None;
    }
    let bbox = point_bbox(&sub.pts);
    is_axis_rect(sub, &sub.pts, bbox).then_some(bbox)
}

fn path_all_rules(p: &PathPaint, xs: &[f64], ys: &[f64], tr: [f64; 4]) -> bool {
    if p.subs.is_empty() {
        return false;
    }
    let mut any = false;
    for sub in &p.subs {
        if sub.curve {
            return false;
        }
        if p.fills && !p.strokes {
            let Some(r) = sub_rect(sub) else { return false };
            let inside = r[0] >= tr[0] - 3.0 && r[2] <= tr[2] + 3.0 && r[1] >= tr[1] - 3.0 && r[3] <= tr[3] + 3.0;
            if !(inside && thin_rect_snaps(r, xs, ys)) {
                return false;
            }
            any = true;
        } else {
            let segs = sub_segments(sub, p.closes);
            if segs.is_empty() {
                return false;
            }
            for (a, b) in segs {
                if !seg_is_table_rule(a, b, xs, ys, tr) {
                    return false;
                }
                any = true;
            }
        }
    }
    any
}

fn path_cell_fill(p: &PathPaint, xs: &[f64], ys: &[f64], tr: [f64; 4]) -> bool {
    if !p.fills || p.subs.is_empty() {
        return false;
    }
    for sub in &p.subs {
        let Some(r) = sub_rect(sub) else { return false };
        let inside = r[0] >= tr[0] - 3.0 && r[2] <= tr[2] + 3.0 && r[1] >= tr[1] - 3.0 && r[3] <= tr[3] + 3.0;
        if !inside {
            return false;
        }
        if !(near_edge(r[0], xs, 3.0) && near_edge(r[2], xs, 3.0) && near_edge(r[1], ys, 3.0) && near_edge(r[3], ys, 3.0)) {
            return false;
        }
    }
    if p.strokes {
        for sub in &p.subs {
            let segs = sub_segments(sub, p.closes);
            if segs.is_empty() {
                return false;
            }
            for (a, b) in segs {
                if !seg_is_table_rule(a, b, xs, ys, tr) {
                    return false;
                }
            }
        }
    }
    true
}

fn stroke_clear_of_table(p: &PathPaint, tr: [f64; 4]) -> bool {
    let inner = [tr[0] + 0.5, tr[1] + 0.5, tr[2] - 0.5, tr[3] - 0.5];
    for sub in &p.subs {
        if sub.curve {
            return false;
        }
        for (a, b) in sub_segments(sub, p.closes) {
            let seg = [a.x.min(b.x), a.y.min(b.y), a.x.max(b.x), a.y.max(b.y)];
            if rects_overlap(seg, inner) {
                return false;
            }
        }
    }
    true
}

fn is_backdrop(p: &PathPaint, tr: [f64; 4], first_table_op: Option<usize>) -> bool {
    if !p.fills {
        return false;
    }
    let b = p.bbox;
    let contains = b[0] <= tr[0] + 0.5 && b[1] <= tr[1] + 0.5 && b[2] >= tr[2] - 0.5 && b[3] >= tr[3] - 0.5;
    let outside = b[0] < tr[0] - 6.0 || b[2] > tr[2] + 6.0 || b[1] < tr[1] - 6.0 || b[3] > tr[3] + 6.0;
    let before = first_table_op.is_none_or(|t| p.op < t);
    let stroke_ok = !p.strokes || stroke_clear_of_table(p, tr);
    contains && outside && before && stroke_ok
}

fn classify_path(p: &PathPaint, g: &TableGeomIn, first_table_op: Option<usize>) -> PathClass {
    let tr = g.rect;
    if p.fills && is_backdrop(p, tr, first_table_op) {
        return PathClass::Backdrop;
    }
    if p.fills && p.strokes {
        if path_cell_fill(p, &g.xs, &g.ys, tr) {
            return PathClass::CellFill;
        }
        return PathClass::Unclassified;
    }
    if p.fills {
        if path_all_rules(p, &g.xs, &g.ys, tr) {
            return PathClass::Rule;
        }
        if path_cell_fill(p, &g.xs, &g.ys, tr) {
            return PathClass::CellFill;
        }
        return PathClass::Unclassified;
    }
    if p.strokes && path_all_rules(p, &g.xs, &g.ys, tr) {
        return PathClass::Rule;
    }
    PathClass::Unclassified
}

// ---- shared page scan ----

struct PageScan {
    pc: PageContent,
    walk: WalkData,
    runs: Vec<Run>,
    traces: Vec<RunTrace>,
}

fn scan_page(d: &EditDoc, page: usize) -> Result<PageScan> {
    let pc = read_page_content(d, page)?;
    let walk = analyze_walk(d, &pc)?;
    let (runs, traces) = if pc.complete { text::runs_detailed(d, page)? } else { (Vec::new(), Vec::new()) };
    Ok(PageScan { pc, walk, runs, traces })
}

#[derive(Clone)]
struct AnnotInfo {
    obj: Obj,
    popup: Option<Obj>,
    rect: [f64; 4],
}

fn page_annots(d: &EditDoc, pid: Ref, g: &PageGeom) -> Vec<AnnotInfo> {
    let to_page = g.to_page();
    let list = d.get_dict(pid).and_then(|pd| d.dget(&pd, b"Annots")).and_then(|a| a.as_array().cloned()).unwrap_or_default();
    let mut out = Vec::new();
    for a in list {
        let Some(ad) = d.resolve(&a).as_dict().cloned() else { continue };
        let nums = |k: &[u8]| -> Vec<f64> {
            d.dget(&ad, k).and_then(|o| o.as_array().cloned()).unwrap_or_default().iter().filter_map(|x| d.resolve(x).as_f64()).collect()
        };
        let r = nums(b"Rect");
        if r.len() != 4 {
            continue;
        }
        let rect = super::annots::page_rect(g, [r[0].min(r[2]), r[1].min(r[3]), r[0].max(r[2]), r[1].max(r[3])]);
        let _ = to_page;
        let popup = ad.get(b"Popup").filter(|o| o.as_ref().is_some()).cloned();
        out.push(AnnotInfo { obj: a, popup, rect });
    }
    out
}

struct Analysis<'a> {
    pid: Ref,
    page: PageGeom,
    page_h: f64,
    scan: &'a PageScan,
    geom_in: TableGeomIn,
    rows: usize,
    cols: usize,
    cells: Vec<CellData>,
    edges_h: Vec<Vec<Option<EdgeStyle>>>,
    edges_v: Vec<Vec<Option<EdgeStyle>>>,
    border_width: f64,
    table_why: Option<String>,
    in_form: bool,
    drop_paints: HashSet<usize>,
    annots: Vec<AnnotInfo>,
}

fn analyze_scan<'a>(d: &EditDoc, _page: usize, geom: &TableGeomIn, scan: &'a PageScan) -> Result<Analysis<'a>> {
    let (g, rows, cols) = validate_geom(geom)?;
    let pc = &scan.pc;
    let walk = &scan.walk;
    let grid = logical_grid(&g);
    let tr = g.rect;
    let mut cells: Vec<CellData> = grid
        .iter()
        .map(|sc| CellData {
            row: sc.row,
            col: sc.col,
            rows: sc.rows,
            cols: sc.cols,
            rect: sc.rect,
            text: String::new(),
            align: Align::Left,
            size: 10.0,
            font: StandardFont::Helvetica,
            color: [0.0; 3],
            color_ops: ColorOps::Device(Operation::new("g", vec![Obj::Int(0)])),
            bg: None,
            bg_ops: None,
            pad_left: 0.0,
            pad_right: 0.0,
            pad_top: 0.0,
            baseline: None,
            why: if pc.complete { None } else { Some(INCOMPLETE.to_string()) },
            has_text: false,
            runs: Vec::new(),
            source: None,
        })
        .collect();
    // Cell backgrounds, from fills inside the table.
    let mut bg_pattern = false;
    for (i, cell) in cells.iter_mut().enumerate() {
        let cx = (grid[i].rect[0] + grid[i].rect[2]) / 2.0;
        let cy = (grid[i].rect[1] + grid[i].rect[3]) / 2.0;
        let mut bg = None;
        let mut bg_ops = None;
        for f in &walk.fills {
            let r = f.rect;
            if r[0] < tr[0] - 6.0 || r[2] > tr[2] + 6.0 || r[1] < tr[1] - 6.0 || r[3] > tr[3] + 6.0 {
                continue;
            }
            if cx >= r[0] && cx <= r[2] && cy >= r[1] && cy <= r[3] {
                bg = Some([
                    f.paint.rgb[0].clamp(0.0, 1.0) as f32,
                    f.paint.rgb[1].clamp(0.0, 1.0) as f32,
                    f.paint.rgb[2].clamp(0.0, 1.0) as f32,
                ]);
                bg_ops = Some(f.paint.ops.clone());
            }
        }
        if bg_ops.as_ref().is_some_and(|o| !matches!(o, ColorOps::Device(_) | ColorOps::Raw(_))) {
            bg_pattern = true;
            if cell.why.is_none() {
                cell.why = Some(PATTERN.to_string());
            }
        }
        cell.bg = bg;
        cell.bg_ops = bg_ops;
    }
    // Assign visible runs to cells, skipping huge diagonal watermark runs.
    let mut assigned: Vec<Vec<usize>> = vec![Vec::new(); cells.len()];
    let mut shared_run = false;
    for (ri, (run, _trace)) in scan.runs.iter().zip(&scan.traces).enumerate() {
        if !run.visible || run.text.trim().is_empty() || run.rect.iter().any(|v| !v.is_finite()) {
            continue;
        }
        let touched: Vec<usize> = grid
            .iter()
            .enumerate()
            .filter(|(_, sc)| {
                let ox = run.rect[2].min(sc.rect[2]) - run.rect[0].max(sc.rect[0]);
                let oy = run.rect[3].min(sc.rect[3]) - run.rect[1].max(sc.rect[1]);
                ox > 2.0 && oy > 1.0
            })
            .map(|(i, _)| i)
            .collect();
        let cx = (run.rect[0] + run.rect[2]) / 2.0;
        let cy = (run.rect[1] + run.rect[3]) / 2.0;
        let center_cell = grid.iter().position(|sc| cx >= sc.rect[0] && cx <= sc.rect[2] && cy >= sc.rect[1] && cy <= sc.rect[3]);
        let Some(ci) = center_cell.or_else(|| touched.first().copied()) else {
            continue;
        };
        let cr = grid[ci].rect;
        let (cw, ch) = (cr[2] - cr[0], cr[3] - cr[1]);
        let rw = run.rect[2] - run.rect[0];
        let rh = run.rect[3] - run.rect[1];
        let spans_x = run.rect[0] < cr[0] - 6.0 && run.rect[2] > cr[2] + 6.0;
        let spans_y = run.rect[1] < cr[1] - 6.0 && run.rect[3] > cr[3] + 6.0;
        let is_watermark = (run.blocked.is_some() && (spans_x || spans_y))
            || (spans_x && spans_y)
            || (rw > 2.0 * cw && rh > 2.0 * ch);
        if is_watermark {
            continue;
        }
        if touched.len() >= 2 {
            shared_run = true;
            for &ti in &touched {
                cells[ti].why = Some(SHARED_RUN.to_string());
            }
            continue;
        }
        if let Some(&ci) = touched.first() {
            assigned[ci].push(ri);
        } else if let Some(ci) = center_cell {
            assigned[ci].push(ri);
        }
    }

    let mut cell_pattern = false;
    for (i, cell) in cells.iter_mut().enumerate() {
        let runs = &assigned[i];
        if runs.is_empty() {
            continue;
        }
        let ex = extract_cell(runs, &scan.runs, &scan.traces, cell.rect);
        cell.text = ex.text;
        cell.font = ex.font;
        cell.size = ex.size;
        cell.align = ex.align;
        cell.color = ex.color;
        cell.color_ops = ex.color_ops;
        cell.pad_left = ex.pad_left;
        cell.pad_right = ex.pad_right;
        cell.pad_top = ex.pad_top;
        cell.baseline = ex.baseline;
        cell.has_text = !cell.text.trim().is_empty();
        cell.runs = runs.clone();
        let pattern_space = runs.iter().any(|&ri| scan.traces[ri].fill_cs == ColorSpace::Pattern);
        if pattern_space || !matches!(cell.color_ops, ColorOps::Device(_) | ColorOps::Raw(_)) {
            cell_pattern = true;
            if cell.why.is_none() {
                cell.why = Some(PATTERN.to_string());
            }
        }
        if cell.why.is_none() {
            let unknown_out = runs.iter().any(|&ri| {
                !scan.traces[ri].font_known && !rect_contains_eps(cell.rect, scan.traces[ri].rect, 0.5)
            });
            if unknown_out {
                cell.why = Some(UNKNOWN_FONT.to_string());
            }
        }
    }
    // Empty cells inherit style and padding from the nearest non-empty cell.
    let sources: Vec<usize> = cells.iter().enumerate().filter(|(_, c)| c.has_text).map(|(i, _)| i).collect();
    for i in 0..cells.len() {
        if cells[i].has_text {
            continue;
        }
        let tr_col = (cells[i].col, cells[i].col + cells[i].cols);
        let tr_row = (cells[i].row, cells[i].row + cells[i].rows);
        let mut pick: Option<usize> = None;
        let mut best_d = usize::MAX;
        for &j in &sources {
            let c = &cells[j];
            let same_col = c.col < tr_col.1 && c.col + c.cols > tr_col.0;
            if same_col {
                let d = c.row.abs_diff(cells[i].row);
                if d < best_d {
                    best_d = d;
                    pick = Some(j);
                }
            }
        }
        if pick.is_none() {
            best_d = usize::MAX;
            for &j in &sources {
                let c = &cells[j];
                let same_row = c.row < tr_row.1 && c.row + c.rows > tr_row.0;
                if same_row {
                    let d = c.col.abs_diff(cells[i].col);
                    if d < best_d {
                        best_d = d;
                        pick = Some(j);
                    }
                }
            }
        }
        if pick.is_none() {
            let (cx0, cy0) = ((cells[i].rect[0] + cells[i].rect[2]) / 2.0, (cells[i].rect[1] + cells[i].rect[3]) / 2.0);
            let mut best_d2 = f64::INFINITY;
            for &j in &sources {
                let c = &cells[j];
                let (cx1, cy1) = ((c.rect[0] + c.rect[2]) / 2.0, (c.rect[1] + c.rect[3]) / 2.0);
                let d2 = (cx0 - cx1).powi(2) + (cy0 - cy1).powi(2);
                if d2 < best_d2 {
                    best_d2 = d2;
                    pick = Some(j);
                }
            }
        }
        if let Some(j) = pick {
            let src = cells[j].clone();
            cells[i].font = src.font;
            cells[i].size = src.size;
            cells[i].align = src.align;
            cells[i].color = src.color;
            cells[i].color_ops = src.color_ops;
            cells[i].pad_left = src.pad_left;
            cells[i].pad_right = src.pad_right;
            cells[i].pad_top = src.pad_top;
            if src.row == 0 && cells[i].row != 0 {
                let body = sources
                    .iter()
                    .map(|&j| cells[j].clone())
                    .filter(|c| c.row != 0 && c.col < tr_col.1 && c.col + c.cols > tr_col.0)
                    .min_by_key(|c| c.row.abs_diff(cells[i].row));
                if let Some(body) = body {
                    cells[i].font = body.font;
                    cells[i].color = body.color;
                    cells[i].color_ops = body.color_ops.clone();
                    cells[i].pad_left = body.pad_left;
                    cells[i].pad_right = body.pad_right;
                    cells[i].pad_top = body.pad_top;
                }
            }
            // An empty cell aligned beside a single-line cell in its row keeps that baseline.
            let target_row = (cells[i].row, cells[i].row + cells[i].rows);
            let target_col = cells[i].col;
            let target_size = cells[i].size;
            let target_rect = cells[i].rect;
            let mut same_row: Option<(usize, f64, f64)> = None;
            for &j in &sources {
                let c = &cells[j];
                if c.row >= target_row.1 || c.row + c.rows <= target_row.0 {
                    continue;
                }
                if c.text.contains('\n') || (c.size - target_size).abs() > 1.0 {
                    continue;
                }
                let Some(b) = c.baseline else { continue };
                if !(b.is_finite() && b >= target_rect[1] && b <= target_rect[3]) {
                    continue;
                }
                let d = c.col.abs_diff(target_col);
                if same_row.is_none_or(|(best, _, _)| d < best) {
                    same_row = Some((d, b, c.pad_top));
                }
            }
            if let Some((_, baseline, pad_top)) = same_row {
                cells[i].baseline = Some(baseline);
                cells[i].pad_top = pad_top;
            }
        } else {
            cells[i].font = StandardFont::Helvetica;
            cells[i].size = 10.0;
            cells[i].align = Align::Left;
            cells[i].color = [0.0; 3];
            cells[i].color_ops = ColorOps::Device(Operation::new("g", vec![Obj::Int(0)]));
            cells[i].pad_left = pad_x(cells[i].size);
            cells[i].pad_right = pad_x(cells[i].size);
            cells[i].pad_top = pad_y(cells[i].size);
        }
        let cell_w = cells[i].rect[2] - cells[i].rect[0];
        if cells[i].align == Align::Left {
            cells[i].pad_left = cells[i].pad_left.min((cell_w * 0.45).max(1.0));
        }
        if cells[i].align == Align::Right {
            cells[i].pad_right = cells[i].pad_right.min((cell_w * 0.45).max(1.0));
        }
    }
    let ComputedEdges { h: edges_h, v: edges_v, max_width: border_width, pattern: edge_pattern, layered: edge_layered } =
        compute_edges(&g, rows, cols, &walk.rules);
    // Forms: any form with painted marks intersecting the table makes it uneditable.
    let form_rect = [tr[0] + 0.5, tr[1] + 0.5, tr[2] - 0.5, tr[3] - 0.5];
    let mut in_form = false;
    for fp in &walk.forms_painted {
        if fp.marks.iter().any(|&fb| rects_overlap(fb, form_rect)) {
            in_form = true;
            break;
        }
    }
    // First table content op (for recognising backdrop panels painted before the table).
    let mut first_table_op: Option<usize> = None;
    for &ri in assigned.iter().flatten() {
        let op = scan.traces[ri].op;
        first_table_op = Some(first_table_op.map_or(op, |t| t.min(op)));
    }
    let ext = border_width.clamp(0.25, 4.0) + 1.5;
    let zone = [tr[0] - ext, tr[1] - ext, tr[2] + ext, tr[3] + ext];
    for p in &walk.paths {
        let contained = p.bbox[0] >= tr[0] - 3.0 && p.bbox[2] <= tr[2] + 3.0 && p.bbox[1] >= tr[1] - 3.0 && p.bbox[3] <= tr[3] + 3.0;
        if contained && rects_overlap(p.bbox, zone) {
            first_table_op = Some(first_table_op.map_or(p.op, |t| t.min(p.op)));
        }
    }
    let mut drop_paints: HashSet<usize> = HashSet::new();
    let mut unclassified = edge_layered;
    let mut style_pattern = bg_pattern || edge_pattern;
    for p in &walk.paths {
        if !rects_overlap(p.bbox, zone) {
            continue;
        }
        let class = classify_path(p, &g, first_table_op);
        match class {
            PathClass::Rule | PathClass::CellFill => {
                drop_paints.insert(p.op);
                let paint = if class == PathClass::Rule && p.strokes && !p.fills { &p.stroke } else { &p.fill };
                if !matches!(paint.ops, ColorOps::Device(_) | ColorOps::Raw(_)) {
                    style_pattern = true;
                }
                if class == PathClass::Rule && p.strokes && !matches!(p.stroke.ops, ColorOps::Device(_) | ColorOps::Raw(_)) {
                    style_pattern = true;
                }
            }
            PathClass::Backdrop => {}
            PathClass::Unclassified => {
                unclassified = true;
            }
        }
    }
    for img in &walk.images {
        if rects_overlap(img.bbox, zone) {
            unclassified = true;
        }
    }
    for sh in &walk.shadings {
        if rects_overlap(sh.bbox, zone) {
            unclassified = true;
        }
    }
    let table_why = if !pc.complete {
        Some(INCOMPLETE.to_string())
    } else if in_form {
        Some(IN_FORM.to_string())
    } else if unclassified {
        Some(UNCLASSIFIED.to_string())
    } else if shared_run {
        Some(SHARED_TABLE.to_string())
    } else if style_pattern || cell_pattern {
        Some(PATTERN.to_string())
    } else {
        None
    };
    if in_form {
        for cell in cells.iter_mut() {
            if rects_overlap(cell.rect, form_rect) {
                cell.why = Some(IN_FORM.to_string());
            }
        }
    }
    let annots = page_annots(d, pc.pid, &pc.geom);
    Ok(Analysis {
        pid: pc.pid,
        page: pc.geom,
        page_h: pc.page_h,
        scan,
        geom_in: g,
        rows,
        cols,
        cells,
        edges_h,
        edges_v,
        border_width,
        table_why,
        in_form,
        drop_paints,
        annots,
    })
}

impl Analysis<'_> {
    fn to_page_table(&self) -> PageTable {
        let mut cells: Vec<Cell> = self
            .cells
            .iter()
            .map(|c| Cell {
                row: c.row,
                col: c.col,
                rows: c.rows,
                cols: c.cols,
                rect: c.rect,
                text: c.text.clone(),
                align: c.align,
                size: c.size,
                font: c.font.name().to_string(),
                color: c.color,
                bg: c.bg,
                pad_left: c.pad_left,
                pad_right: c.pad_right,
                pad_top: c.pad_top,
                baseline: c.baseline,
                why: c.why.clone(),
            })
            .collect();
        cells.sort_by_key(|c| (c.row, c.col));
        PageTable {
            geom: self.geom_in.clone(),
            cells,
            rows: self.rows,
            cols: self.cols,
            why: self.table_why.clone(),
            shifted_below: 0.0,
        }
    }
}

// ---- text layout and rendering ----

fn measure_word(font: StandardFont, word: &str, size: f64) -> Result<f64> {
    fonts::measure(&FontSpec::Standard(font), word, size)
}

fn break_word_chars(word: &str, font: StandardFont, size: f64, max_w: f64) -> Result<Vec<(String, f64)>> {
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in word.chars() {
        let mut cand = cur.clone();
        cand.push(ch);
        let w = measure_word(font, &cand, size)?;
        if !cur.is_empty() && w > max_w + 0.01 {
            let cw = measure_word(font, &cur, size)?;
            out.push((std::mem::take(&mut cur), cw));
            cur.push(ch);
        } else {
            cur = cand;
        }
    }
    if !cur.is_empty() {
        let cw = measure_word(font, &cur, size)?;
        out.push((cur, cw));
    }
    Ok(out)
}

fn wrap_cell_text(text: &str, font: StandardFont, size: f64, max_w: f64) -> Result<Vec<String>> {
    let max_w = max_w.max(1.0);
    let mut lines: Vec<String> = Vec::new();
    let space_w = measure_word(font, " ", size)?;
    for para in text.split('\n') {
        if para.trim().is_empty() {
            lines.push(String::new());
            continue;
        }
        let mut cur = String::new();
        let mut cur_w = 0.0f64;
        for word in para.split_whitespace() {
            let ww = measure_word(font, word, size)?;
            if cur.is_empty() {
                if ww <= max_w + 0.01 {
                    cur.push_str(word);
                    cur_w = ww;
                } else {
                    let mut parts = break_word_chars(word, font, size, max_w)?;
                    if parts.len() > 1 {
                        let last = parts.pop().expect("parts is not empty");
                        for (p, _) in parts {
                            lines.push(p);
                        }
                        cur = last.0;
                        cur_w = last.1;
                    } else {
                        cur = word.to_string();
                        cur_w = ww;
                    }
                }
            } else if cur_w + space_w + ww <= max_w + 0.01 {
                cur.push(' ');
                cur.push_str(word);
                cur_w += space_w + ww;
            } else {
                lines.push(std::mem::take(&mut cur));
                if ww <= max_w + 0.01 {
                    cur.push_str(word);
                    cur_w = ww;
                } else {
                    let mut parts = break_word_chars(word, font, size, max_w)?;
                    if parts.len() > 1 {
                        let last = parts.pop().expect("parts is not empty");
                        for (p, _) in parts {
                            lines.push(p);
                        }
                        cur = last.0;
                        cur_w = last.1;
                    } else {
                        cur = word.to_string();
                        cur_w = ww;
                    }
                }
            }
        }
        if !cur.is_empty() {
            lines.push(cur);
        }
    }
    while lines.last().is_some_and(|l| l.is_empty()) {
        lines.pop();
    }
    Ok(lines)
}

fn rename_ops(ops: &mut String, renames: &[(String, String)]) {
    if renames.is_empty() {
        return;
    }
    for (i, (old, _)) in renames.iter().enumerate() {
        *ops = ops.replace(&format!("/{old} "), &format!("/__TblSwap{i}__ "));
    }
    for (i, (_, used)) in renames.iter().enumerate() {
        *ops = ops.replace(&format!("/__TblSwap{i}__ "), &format!("/{used} "));
    }
}

fn cell_inner_width(cell_w: f64, align: Align, size: f64, pad_left: f64, pad_right: f64) -> f64 {
    let left = if align == Align::Left { pad_left.max(1.0) } else { pad_x(size) };
    let right = if align == Align::Right { pad_right.max(1.0) } else { pad_x(size) };
    (cell_w - left - right).max(4.0)
}

fn needed_height_padded(lines: usize, size: f64, font: StandardFont, pad_top: f64) -> f64 {
    if lines == 0 {
        return 0.0;
    }
    let (ascent, descent) = fonts::vertical_metrics(&FontSpec::Standard(font), size);
    pad_top.max(0.5) + (lines - 1) as f64 * line_height(size) + ascent + descent + pad_y(size)
}

#[allow(clippy::too_many_arguments)]
fn emit_cell_text(
    d: &mut EditDoc,
    pid: Ref,
    g: &PageGeom,
    pd: &mut Dict,
    out: &mut String,
    seed_text: &str,
    lines: &[String],
    font: StandardFont,
    base_name: &str,
    size: f64,
    color_ops: &ColorOps,
    align: Align,
    cell_rect: [f64; 4],
    pad_left: f64,
    pad_right: f64,
    pad_top: f64,
    baseline: Option<f64>,
) -> Result<()> {
    if lines.is_empty() {
        return Ok(());
    }
    let color = color_ops.operations().ok_or_else(|| invalid(PATTERN))?;
    let encode = move |c: char| standard_code(font, c);
    let width = move |b: u8| font.width(b);
    let mut setter = Setter::new(seed_text, &encode, &width, None);
    let mut shaped = Vec::with_capacity(lines.len());
    for line_text in lines {
        let line = setter
            .line(line_text)
            .map_err(|c| invalid(format!("`{c}` isn't in {} or in any fallback font this build has", font.name())))?;
        shaped.push(line);
    }
    let (ascent, descent) = fonts::vertical_metrics(&FontSpec::Standard(font), size);
    let lh = line_height(size);
    let n = shaped.len();
    let first_baseline = if n == 1 {
        baseline
            .filter(|b| b.is_finite() && *b >= cell_rect[1] - 0.5 && *b <= cell_rect[3] + 0.5)
            .unwrap_or_else(|| {
                let cy = (cell_rect[1] + cell_rect[3]) / 2.0;
                cy + (ascent - descent) / 2.0
            })
    } else {
        cell_rect[1] + pad_top.max(0.5) + ascent
    };
    let mut ops = String::new();
    for (k, line) in shaped.iter().enumerate() {
        let w = line.width * size / 1000.0;
        let x = match align {
            Align::Left => cell_rect[0] + pad_left.max(1.0),
            Align::Center => (cell_rect[0] + cell_rect[2]) / 2.0 - w / 2.0,
            Align::Right => cell_rect[2] - pad_right.max(1.0) - w,
        };
        let y = first_baseline + k as f64 * lh;
        let place = Affine::translate((x, y)) * Affine::new([size, 0.0, 0.0, -size, 0.0, 0.0]);
        let m = (g.to_page().inverse() * place).as_coeffs();
        let shown = setter.show(line, base_name, 1.0);
        let _ = writeln!(
            ops,
            "BT /{base_name} 1.00 Tf {:.4} {:.4} {:.4} {:.4} {:.4} {:.4} Tm {shown} ET",
            m[0], m[1], m[2], m[3], m[4], m[5]
        );
    }
    let mut renames = Vec::new();
    for (name, r) in setter.fonts(d) {
        let used = add_resource(d, pid, pd, b"Font", "RdrU", r);
        let old = String::from_utf8_lossy(&name).into_owned();
        if old != used {
            renames.push((old, used));
        }
    }
    rename_ops(&mut ops, &renames);
    let clip = [cell_rect[0] + 0.5, cell_rect[1] + 0.5, cell_rect[2] - 0.5, cell_rect[3] - 0.5];
    let mut block = String::from("q\n");
    if clip[2] - clip[0] > 0.2 && clip[3] - clip[1] > 0.2 {
        let ur = g.user_rect(clip);
        let _ = writeln!(
            block,
            "{} {} {} {} re W n",
            fmt(ur[0]),
            fmt(ur[1]),
            fmt(ur[2] - ur[0]),
            fmt(ur[3] - ur[1])
        );
    }
    let colors = String::from_utf8_lossy(&content::encode(&color)).into_owned();
    block.push_str(&colors);
    block.push_str(&ops);
    block.push_str("Q\n");
    out.push_str(&block);
    Ok(())
}

fn push_line(out: &mut Vec<Operation>, inv: Affine, a: Point, b: Point) {
    let (pa, pb) = (inv * a, inv * b);
    if (pa - pb).hypot2() < 1e-6 {
        return;
    }
    out.push(Operation::new("m", vec![super::real(pa.x), super::real(pa.y)]));
    out.push(Operation::new("l", vec![super::real(pb.x), super::real(pb.y)]));
    out.push(Operation::new("S", vec![]));
}

#[allow(clippy::too_many_arguments)]
fn overlay_ops(
    g: &PageGeom,
    geom: &TableGeomIn,
    cells: &[CellData],
    edges_h: &[Vec<Option<EdgeStyle>>],
    edges_v: &[Vec<Option<EdgeStyle>>],
) -> Option<Vec<Operation>> {
    let mut out = Vec::new();
    for c in cells {
        if let Some(bg) = c.bg {
            let paint = Paint {
                rgb: [bg[0] as f64, bg[1] as f64, bg[2] as f64],
                ops: c.bg_ops.clone().unwrap_or_else(|| {
                    ColorOps::Device(Operation::new("rg", vec![super::real(bg[0] as f64), super::real(bg[1] as f64), super::real(bg[2] as f64)]))
                }),
            };
            let mut color = paint.ops.operations()?;
            let ur = g.user_rect(c.rect);
            color.push(Operation::new("re", vec![super::real(ur[0]), super::real(ur[1]), super::real(ur[2] - ur[0]), super::real(ur[3] - ur[1])]));
            color.push(Operation::new("f", vec![]));
            out.extend(color);
        }
    }
    let rows = geom.ys.len() - 1;
    let cols = geom.xs.len() - 1;
    let mut groups: Vec<(EdgeStyle, Vec<(Point, Point)>)> = Vec::new();
    let mut add = |style: EdgeStyle, a: Point, b: Point| {
        if let Some((_, segs)) = groups.iter_mut().find(|(s, _)| edge_styles_match(s, &style)) {
            segs.push((a, b));
        } else {
            groups.push((style, vec![(a, b)]));
        }
    };
    for i in 0..=rows {
        if edges_h.get(i).is_none_or(|r| r.len() < cols) {
            continue;
        }
        let mut col = 0;
        while col < cols {
            let Some(style) = edges_h[i][col].clone() else {
                col += 1;
                continue;
            };
            let start = col;
            col += 1;
            while col < cols && edges_h[i][col].as_ref().is_some_and(|s| edge_styles_match(s, &style)) {
                col += 1;
            }
            let y = geom.ys[i];
            add(style, Point::new(geom.xs[start], y), Point::new(geom.xs[col], y));
        }
    }
    for j in 0..=cols {
        if edges_v.iter().any(|r| r.len() <= j) {
            continue;
        }
        let mut row = 0;
        while row < rows {
            let Some(style) = edges_v[row][j].clone() else {
                row += 1;
                continue;
            };
            let start = row;
            row += 1;
            while row < rows && edges_v[row][j].as_ref().is_some_and(|s| edge_styles_match(s, &style)) {
                row += 1;
            }
            let x = geom.xs[j];
            add(style, Point::new(x, geom.ys[start]), Point::new(x, geom.ys[row]));
        }
    }
    if !groups.is_empty() {
        let inv = g.to_page().inverse();
        for (style, segs) in &groups {
            let mut color = style.color.operations()?;
            color.push(Operation::new("w", vec![super::real(style.width.clamp(0.05, 16.0))]));
            color.push(Operation::new("J", vec![Obj::Int(0)]));
            out.extend(color);
            for &(a, b) in segs {
                push_line(&mut out, inv, a, b);
            }
        }
    }
    Some(out)
}

// ---- content rewriting ----

#[derive(Clone)]
struct ShiftPlan {
    threshold: f64,
    dy: f64,
    allowed: Vec<[f64; 4]>,
}

fn rects_overlap(a: [f64; 4], b: [f64; 4]) -> bool {
    a[0] < b[2] && a[2] > b[0] && a[1] < b[3] && a[3] > b[1]
}

fn band_overlaps(b: [f64; 4], tr: [f64; 4]) -> bool {
    b.iter().all(|v| v.is_finite()) && b[2] >= tr[0] - 2.0 && b[0] <= tr[2] + 2.0
}

fn content_bboxes(old: &Analysis) -> Vec<[f64; 4]> {
    let mut bboxes: Vec<[f64; 4]> = Vec::new();
    for t in &old.scan.traces {
        bboxes.push(t.rect);
    }
    for p in &old.scan.walk.paths {
        bboxes.push(p.bbox);
    }
    for p in &old.scan.walk.images {
        bboxes.push(p.bbox);
    }
    let threshold = old.geom_in.rect[3] - 0.5;
    for p in &old.scan.walk.forms_painted {
        if p.bbox[1] >= threshold {
            bboxes.push(p.bbox);
        } else {
            bboxes.extend(p.marks.iter().copied());
        }
    }
    for p in &old.scan.walk.shadings {
        bboxes.push(p.bbox);
    }
    bboxes
}

fn local_shift(m: Affine, delta: [f64; 2]) -> Option<(f64, f64)> {
    let [a, b, c, d, _, _] = m.as_coeffs();
    let det = a * d - b * c;
    if det.abs() < 1e-12 {
        return None;
    }
    Some(((d * delta[0] - c * delta[1]) / det, (a * delta[1] - b * delta[0]) / det))
}

const TEXT_SHARED: &str = "This text shares its position with text that wouldn't move with it, so it can't be moved safely.";
const TEXT_SINGULAR: &str = "This text's position can't be moved safely.";
const MOVE_CONTENT: &str = "Content below the table can't be moved safely.";

fn is_place_op(o: &str) -> bool {
    matches!(o, "BT" | "ET" | "Td" | "TD" | "Tm" | "T*" | "'" | "\"")
}

fn is_show_op(o: &str) -> bool {
    matches!(o, "Tj" | "TJ" | "'" | "\"")
}

fn run_show_ops(ops: &[Operation], t: &RunTrace) -> Vec<usize> {
    (t.op..t.op_end.min(ops.len())).filter(|&k| is_show_op(ops[k].operator.as_str())).collect()
}

struct PlanInput {
    remove_runs: HashSet<usize>,
    drop_paints: HashSet<usize>,
    run_deltas: BTreeMap<usize, [f64; 2]>,
    paint_deltas: BTreeMap<usize, [f64; 2]>,
    overlay_ops: Vec<Operation>,
    fill_at: Option<usize>,
}

#[derive(Clone)]
struct Item {
    op: usize,
    bbox: [f64; 4],
    delta: [f64; 2],
    run: Option<usize>,
    blocks: Vec<usize>,
    clips: Vec<TableClip>,
    in_bt: bool,
    m: Affine,
}

struct RewriteData {
    drop_paints: HashSet<usize>,
    removed_shows: HashMap<usize, usize>,
    remove_after: HashMap<usize, Vec<Operation>>,
    inserts: BTreeMap<usize, Vec<Operation>>,
    wrap_blocks: HashMap<usize, [f64; 2]>,
    wrap_paints: HashMap<usize, [f64; 2]>,
    fill_at: Option<usize>,
    overlay_ops: Vec<Operation>,
}

fn clip_contains_shifted(c: &TableClip, bbox: [f64; 4], delta: [f64; 2]) -> bool {
    if !c.exact {
        return false;
    }
    let Some(r) = c.rect else { return false };
    let b = [bbox[0] + delta[0], bbox[1] + delta[1], bbox[2] + delta[0], bbox[3] + delta[1]];
    b[0] >= r[0] - 0.5 && b[1] >= r[1] - 0.5 && b[2] <= r[2] + 0.5 && b[3] <= r[3] + 0.5
}

fn is_descendant(blocks: &[QBlock], mut id: usize, ancestor: usize) -> bool {
    while let Some(p) = blocks.get(id).and_then(|b| b.parent) {
        if p == ancestor {
            return true;
        }
        if p == id {
            break;
        }
        id = p;
    }
    false
}

fn plan_rewrite(old: &Analysis, input: PlanInput) -> Result<RewriteData> {
    let pc = &old.scan.pc;
    let walk = &old.scan.walk;
    let ops = &pc.ops;
    let traces = &old.scan.traces;
    let to_page = pc.geom.to_page();
    let _ = to_page;
    let mut items: Vec<Item> = Vec::new();
    for (ri, t) in traces.iter().enumerate() {
        if input.remove_runs.contains(&ri) {
            continue;
        }
        let ctx = walk.ctx.get(&t.op).cloned().unwrap_or_default();
        let delta = input.run_deltas.get(&ri).copied().unwrap_or([0.0, 0.0]);
        items.push(Item { op: t.op, bbox: t.rect, delta, run: Some(ri), blocks: ctx.blocks, clips: ctx.clips, in_bt: ctx.in_bt, m: ctx.m });
    }
    let mut push_paint = |op: usize, bbox: [f64; 4]| {
        let Some(ctx) = walk.ctx.get(&op) else { return };
        let delta = input.paint_deltas.get(&op).copied().unwrap_or([0.0, 0.0]);
        items.push(Item { op, bbox, delta, run: None, blocks: ctx.blocks.clone(), clips: ctx.clips.clone(), in_bt: ctx.in_bt, m: ctx.m });
    };
    for p in &walk.paths {
        if input.drop_paints.contains(&p.op) {
            continue;
        }
        push_paint(p.op, p.bbox);
    }
    for p in &walk.images {
        push_paint(p.op, p.bbox);
    }
    for p in &walk.forms_painted {
        push_paint(p.op, p.bbox);
    }
    for p in &walk.shadings {
        push_paint(p.op, p.bbox);
    }
    // Phase A: items behind clips that don't contain them need their enclosing q...Q block moved.
    let mut wrap_blocks: HashMap<usize, [f64; 2]> = HashMap::new();
    for item in &items {
        if item.delta == [0.0, 0.0] {
            continue;
        }
        let tight: Vec<&TableClip> = item
            .clips
            .iter()
            .filter(|c| !clip_contains_shifted(c, item.bbox, item.delta))
            .collect();
        if tight.is_empty() {
            continue;
        }
        let err_msg = if item.run.is_some() { CLIP_CELL } else { CLIP_BELOW };
        let mut start_block: Option<usize> = None;
        let mut start_pos = usize::MAX;
        for c in &tight {
            let Some(b) = c.block else { return Err(invalid(err_msg)) };
            if let Some(pos) = item.blocks.iter().position(|&x| x == b) {
                if pos < start_pos {
                    start_pos = pos;
                    start_block = Some(b);
                }
            } else {
                return Err(invalid(err_msg));
            }
        }
        let Some(mut cand) = start_block else { return Err(invalid(err_msg)) };
        let mut chosen: Option<usize> = None;
        loop {
            let bl = &walk.blocks[cand];
            let closed = bl.end.is_some();
            let ok_bt = !bl.in_bt;
            let fill_clash = input.fill_at.is_some_and(|f| f > bl.start && f <= bl.end.unwrap_or(usize::MAX));
            let all_move = items.iter().filter(|it| it.blocks.contains(&cand)).all(|it| it.delta == item.delta);
            if closed && ok_bt && !fill_clash && all_move && local_shift(bl.m_before, item.delta).is_some() {
                chosen = Some(cand);
                break;
            }
            match bl.parent {
                Some(p) => cand = p,
                None => break,
            }
        }
        let Some(k) = chosen else { return Err(invalid(err_msg)) };
        if let Some(w) = wrap_blocks.get(&k) {
            if *w != item.delta {
                return Err(invalid(err_msg));
            }
            continue;
        }
        if wrap_blocks.keys().any(|&id| is_descendant(&walk.blocks, k, id)) {
            continue;
        }
        let descendants: Vec<usize> = wrap_blocks.keys().copied().filter(|&id| is_descendant(&walk.blocks, id, k)).collect();
        for d in descendants {
            wrap_blocks.remove(&d);
        }
        wrap_blocks.insert(k, item.delta);
    }
    // Phase B: individual covers, shifts and removals.
    let wrapped_blocks: HashSet<usize> = wrap_blocks.keys().copied().collect();
    let wrapped_run = |ri: usize, block_ids: &HashSet<usize>| {
        let t = &traces[ri];
        walk.ctx.get(&t.op).is_some_and(|c| c.blocks.iter().any(|b| block_ids.contains(b)))
    };
    let mut td_runs: BTreeMap<usize, [f64; 2]> = BTreeMap::new();
    let mut wrap_paints: HashMap<usize, [f64; 2]> = HashMap::new();
    for item in &items {
        if item.delta == [0.0, 0.0] {
            continue;
        }
        if item.blocks.iter().any(|b| wrapped_blocks.contains(b)) {
            continue;
        }
        let tight = item.clips.iter().any(|c| !clip_contains_shifted(c, item.bbox, item.delta));
        if tight {
            let err_msg = if item.run.is_some() { CLIP_CELL } else { CLIP_BELOW };
            return Err(invalid(err_msg));
        }
        if let Some(ri) = item.run {
            td_runs.insert(ri, item.delta);
        } else {
            if item.in_bt {
                return Err(invalid(MOVE_CONTENT));
            }
            if local_shift(item.m, item.delta).is_none() {
                return Err(invalid(MOVE_CONTENT));
            }
            wrap_paints.insert(item.op, item.delta);
        }
    }
    // Removed runs: drop their showing operators, preserving line moves and later text's place.
    let mut removed_shows: HashMap<usize, usize> = HashMap::new();
    let mut remove_after: HashMap<usize, Vec<Operation>> = HashMap::new();
    let mut removed_show_set: HashSet<usize> = HashSet::new();
    for &ri in &input.remove_runs {
        let t = &traces[ri];
        let shows = run_show_ops(ops, t);
        for &k in &shows {
            removed_shows.insert(k, ri);
            removed_show_set.insert(k);
        }
        if let Some(&last) = shows.last() {
            let mut follows = false;
            for k in t.op_end..ops.len() {
                let o = ops[k].operator.as_str();
                if is_show_op(o) {
                    follows = true;
                    break;
                }
                if is_place_op(o) {
                    break;
                }
            }
            let scale = t.size * t.th;
            if follows && scale != 0.0 && t.adv != 0.0 {
                let adj = -t.adv * 1000.0 / scale;
                remove_after.insert(last, vec![Operation::new("TJ", vec![Obj::Array(vec![super::real(adj)])])]);
            }
        }
    }
    // Shows already moved by a wrapped block.
    let mut wrapped_shows: HashSet<usize> = HashSet::new();
    let mut run_wrapped = vec![false; traces.len()];
    for (ri, t) in traces.iter().enumerate() {
        if input.remove_runs.contains(&ri) {
            continue;
        }
        if wrapped_run(ri, &wrapped_blocks) {
            run_wrapped[ri] = true;
            for k in run_show_ops(ops, t) {
                wrapped_shows.insert(k);
            }
        }
    }
    // Translate the rest with paired Td moves through their line matrices.
    let mut run_of_show: HashMap<usize, usize> = HashMap::new();
    for (ri, t) in traces.iter().enumerate() {
        if input.remove_runs.contains(&ri) {
            continue;
        }
        for k in run_show_ops(ops, t) {
            run_of_show.insert(k, ri);
        }
    }
    let td_runs: BTreeMap<usize, [f64; 2]> = td_runs.into_iter().filter(|(ri, _)| !run_wrapped[*ri]).collect();
    let mut inserts: BTreeMap<usize, Vec<Operation>> = BTreeMap::new();
    if !td_runs.is_empty() {
        let mut stretches: BTreeMap<usize, (usize, Affine, [f64; 2])> = BTreeMap::new();
        for (&ri, &delta) in &td_runs {
            let t = &traces[ri];
            let op = t.op;
            let shown_start = matches!(ops.get(op).map(|o| o.operator.as_str()).unwrap_or(""), "'" | "\"");
            let start = if shown_start {
                op
            } else {
                (0..op).rev().find(|&k| is_place_op(ops[k].operator.as_str())).unwrap_or(0)
            };
            let end = (t.op_end..ops.len()).find(|&k| is_place_op(ops[k].operator.as_str())).unwrap_or(ops.len());
            let first = if start == op { op } else { start + 1 };
            for k in first..end {
                if !is_show_op(ops[k].operator.as_str()) || removed_show_set.contains(&k) {
                    continue;
                }
                if wrapped_shows.contains(&k) {
                    return Err(invalid(TEXT_SHARED));
                }
                let Some(&rk) = run_of_show.get(&k) else { return Err(invalid(TEXT_SHARED)) };
                match td_runs.get(&rk) {
                    Some(d) if *d == delta => {}
                    _ => return Err(invalid(TEXT_SHARED)),
                }
            }
            match stretches.get(&start) {
                Some((_, _, d)) if *d != delta => return Err(invalid(TEXT_SHARED)),
                Some(_) => {}
                None => {
                    stretches.insert(start, (end, t.line, delta));
                }
            }
        }
        for (start, (end, line, delta)) in stretches {
            let Some((tx, ty)) = local_shift(line, delta) else {
                return Err(invalid(TEXT_SINGULAR));
            };
            let at = if matches!(ops[start].operator.as_str(), "'" | "\"") { start } else { start + 1 };
            inserts.entry(at).or_default().push(Operation::new("Td", vec![super::real(tx), super::real(ty)]));
            inserts.entry(end).or_default().push(Operation::new("Td", vec![super::real(-tx), super::real(-ty)]));
        }
    }
    Ok(RewriteData { drop_paints: input.drop_paints, removed_shows, remove_after, inserts, wrap_blocks, wrap_paints, fill_at: input.fill_at, overlay_ops: input.overlay_ops })
}

fn rewrite_ops(pc: &PageContent, walk: &WalkData, data: &RewriteData) -> Result<Vec<Operation>> {
    let to_page = pc.geom.to_page();
    let ops = &pc.ops;
    let mut wrap_start: HashMap<usize, (usize, [f64; 2])> = HashMap::new();
    let mut wrap_end: HashMap<usize, usize> = HashMap::new();
    for (&id, &delta) in &data.wrap_blocks {
        if let Some(bl) = walk.blocks.get(id)
            && let Some(end) = bl.end
        {
            wrap_start.insert(bl.start, (id, delta));
            wrap_end.insert(end, id);
        }
    }
    let mut out: Vec<Operation> = Vec::with_capacity(ops.len() + 16);
    let mut ctm = Affine::IDENTITY;
    let mut ctm_stack: Vec<Affine> = Vec::new();
    let mut path_buf: Vec<Operation> = Vec::new();
    let mut path_clip = false;
    let mut fill_done = data.fill_at.is_none() || data.overlay_ops.is_empty();
    let emit_overlay = |out: &mut Vec<Operation>, ctm: Affine, overlay: &[Operation]| -> Result<()> {
        if overlay.is_empty() {
            return Ok(());
        }
        let inv = ctm.inverse();
        let c = inv.as_coeffs();
        if !c.iter().all(|v| v.is_finite()) {
            return Err(invalid(MOVE_CONTENT));
        }
        out.push(Operation::new("q", vec![]));
        let ident = (c[0] - 1.0).abs() < 1e-9 && c[1].abs() < 1e-9 && c[2].abs() < 1e-9 && (c[3] - 1.0).abs() < 1e-9 && c[4].abs() < 1e-9 && c[5].abs() < 1e-9;
        if !ident {
            out.push(Operation::new(
                "cm",
                vec![super::real(c[0]), super::real(c[1]), super::real(c[2]), super::real(c[3]), super::real(c[4]), super::real(c[5])],
            ));
        }
        out.extend(overlay.iter().cloned());
        out.push(Operation::new("Q", vec![]));
        Ok(())
    };
    for idx in 0..ops.len() {
        let op = &ops[idx];
        let name = op.operator.as_str();
        if !fill_done && data.fill_at == Some(idx) {
            emit_overlay(&mut out, ctm, &data.overlay_ops)?;
            fill_done = true;
        }
        if let Some(v) = data.inserts.get(&idx) {
            out.extend(v.iter().cloned());
        }
        if let Some(&(id, delta)) = wrap_start.get(&idx) {
            let bl = &walk.blocks[id];
            let Some((lx, ly)) = local_shift(bl.m_before, delta) else {
                return Err(invalid(MOVE_CONTENT));
            };
            out.push(Operation::new("q", vec![]));
            out.push(Operation::new(
                "cm",
                vec![super::real(1.0), super::real(0.0), super::real(0.0), super::real(1.0), super::real(lx), super::real(ly)],
            ));
        }
        if matches!(name, "m" | "l" | "c" | "v" | "y" | "h" | "re" | "W" | "W*") {
            if matches!(name, "W" | "W*") {
                path_clip = true;
            }
            path_buf.push(op.clone());
            continue;
        }
        if matches!(name, "S" | "s" | "f" | "F" | "f*" | "B" | "B*" | "b" | "b*" | "n") {
            let drop = name != "n" && data.drop_paints.contains(&idx);
            if drop {
                if path_clip {
                    out.append(&mut path_buf);
                    out.push(Operation::new("n", vec![]));
                } else {
                    path_buf.clear();
                }
            } else if name == "n" {
                out.append(&mut path_buf);
                out.push(op.clone());
            } else if let Some(&delta) = data.wrap_paints.get(&idx) {
                let Some((lx, ly)) = local_shift(to_page * ctm, delta) else {
                    return Err(invalid(MOVE_CONTENT));
                };
                out.push(Operation::new("q", vec![]));
                out.push(Operation::new(
                    "cm",
                    vec![super::real(1.0), super::real(0.0), super::real(0.0), super::real(1.0), super::real(lx), super::real(ly)],
                ));
                out.append(&mut path_buf);
                out.push(op.clone());
                out.push(Operation::new("Q", vec![]));
            } else {
                out.append(&mut path_buf);
                out.push(op.clone());
            }
            path_buf.clear();
            path_clip = false;
            if wrap_end.contains_key(&idx) {
                out.push(Operation::new("Q", vec![]));
            }
            continue;
        }
        if is_show_op(name) {
            if let Some(&_ri) = data.removed_shows.get(&idx) {
                match name {
                    "'" => out.push(Operation::new("T*", vec![])),
                    "\"" => {
                        out.push(Operation::new("Tw", vec![op.operands.first().cloned().unwrap_or(Obj::Int(0))]));
                        out.push(Operation::new("Tc", vec![op.operands.get(1).cloned().unwrap_or(Obj::Int(0))]));
                        out.push(Operation::new("T*", vec![]));
                    }
                    _ => {}
                }
                if let Some(after) = data.remove_after.get(&idx) {
                    out.extend(after.iter().cloned());
                }
            } else {
                out.push(op.clone());
            }
            if wrap_end.contains_key(&idx) {
                out.push(Operation::new("Q", vec![]));
            }
            continue;
        }
        match name {
            "q" => {
                ctm_stack.push(ctm);
                out.push(op.clone());
            }
            "Q" => {
                out.push(op.clone());
                if wrap_end.contains_key(&idx) {
                    out.push(Operation::new("Q", vec![]));
                }
                if let Some(c) = ctm_stack.pop() {
                    ctm = c;
                }
                continue;
            }
            "cm" => {
                if let Some(m) = affine_of(op.operands.as_slice()) {
                    ctm *= m;
                }
                out.push(op.clone());
            }
            "Do" | "BI" | "sh" => {
                if let Some(&delta) = data.wrap_paints.get(&idx) {
                    let Some((lx, ly)) = local_shift(to_page * ctm, delta) else {
                        return Err(invalid(MOVE_CONTENT));
                    };
                    out.push(Operation::new("q", vec![]));
                    out.push(Operation::new(
                        "cm",
                        vec![super::real(1.0), super::real(0.0), super::real(0.0), super::real(1.0), super::real(lx), super::real(ly)],
                    ));
                    out.push(op.clone());
                    out.push(Operation::new("Q", vec![]));
                } else {
                    out.push(op.clone());
                }
            }
            _ => out.push(op.clone()),
        }
        if wrap_end.contains_key(&idx) {
            out.push(Operation::new("Q", vec![]));
        }
    }
    if !fill_done && data.fill_at == Some(ops.len()) {
        emit_overlay(&mut out, ctm, &data.overlay_ops)?;
    }
    if let Some(v) = data.inserts.get(&ops.len()) {
        out.extend(v.iter().cloned());
    }
    Ok(out)
}

fn check_shift(old: &Analysis, old_bottom: f64, dy: f64, below_err: &str) -> Result<Option<ShiftPlan>> {
    if dy <= 1e-6 {
        return Ok(None);
    }
    let threshold = old_bottom - 0.5;
    let new_bottom = old_bottom + dy;
    let tr = old.geom_in.rect;
    let bboxes = content_bboxes(old);
    let is_moved = |b: [f64; 4]| {
        b.iter().all(|v| v.is_finite()) && !rect_contains_eps(tr, b, 1.0) && b[1] >= threshold && band_overlaps(b, tr)
    };
    let mut collision = false;
    let mut max_bottom = f64::NEG_INFINITY;
    let mut any_below = false;
    for &b in &bboxes {
        if !is_moved(b) {
            continue;
        }
        any_below = true;
        max_bottom = max_bottom.max(b[3]);
        if b[1] < new_bottom + 2.0 {
            collision = true;
        }
    }
    if !collision || !any_below {
        return Ok(None);
    }
    for fp in &old.scan.walk.forms_painted {
        if fp.bbox[1] < threshold && fp.marks.iter().any(|&m| is_moved(m)) {
            return Err(invalid(MOVE_CONTENT));
        }
    }
    if max_bottom + dy > old.page_h - 1.0 {
        return Err(invalid(below_err));
    }
    let mut allowed = Vec::new();
    for &b in &bboxes {
        if !is_moved(b) {
            continue;
        }
        if b[0] >= tr[0] - 6.0 && b[2] <= tr[2] + 6.0 {
            continue;
        }
        let sb = [b[0], b[1] + dy, b[2], b[3] + dy];
        let collides = bboxes.iter().any(|&u| {
            u.iter().all(|v| v.is_finite())
                && !rect_contains_eps(tr, u, 1.0)
                && !is_moved(u)
                && u[1] < sb[3] + 2.0
                && u[3] > sb[1] - 2.0
                && u[0] < sb[2]
                && u[2] > sb[0]
        });
        if collides {
            return Err(invalid(SPAN_COLUMNS));
        }
        allowed.push(b);
        allowed.push(sb);
    }
    Ok(Some(ShiftPlan { threshold, dy, allowed }))
}

// ---- building and rebuilding tables ----

fn check_complete(an: &Analysis) -> Result<()> {
    if an.scan.pc.complete {
        Ok(())
    } else {
        Err(invalid(INCOMPLETE))
    }
}

fn geom_from_cells(xs: Vec<f64>, ys: Vec<f64>, cells: &[CellData], kind: TableKind) -> TableGeomIn {
    let mut spans: Vec<TableSpan> = cells
        .iter()
        .filter(|c| c.rows > 1 || c.cols > 1)
        .map(|c| TableSpan { row: c.row, col: c.col, rows: c.rows, cols: c.cols })
        .collect();
    spans.sort_by_key(|s| (s.row, s.col));
    let rect = [xs[0], ys[0], *xs.last().unwrap_or(&xs[0]), *ys.last().unwrap_or(&ys[0])];
    TableGeomIn { rect, xs, ys, spans, kind }
}

fn refresh_rects(cells: &mut [CellData], xs: &[f64], ys: &[f64]) {
    for c in cells.iter_mut() {
        c.rect = [xs[c.col], ys[c.row], xs[c.col + c.cols], ys[c.row + c.rows]];
    }
}

fn build_body(rewritten: &[Operation], appended: &[u8]) -> Vec<u8> {
    let (mut depth, mut in_bt) = (0i64, false);
    for op in rewritten {
        match op.operator.as_str() {
            "q" => depth += 1,
            "Q" => depth = (depth - 1).max(0),
            "BT" => in_bt = true,
            "ET" => in_bt = false,
            _ => {}
        }
    }
    let mut body = Vec::new();
    body.extend_from_slice(b"q\n");
    body.extend_from_slice(&content::encode(rewritten));
    body.extend_from_slice(b"\n");
    if in_bt {
        body.extend_from_slice(b"ET\n");
    }
    for _ in 0..depth {
        body.extend_from_slice(b"Q\n");
    }
    body.extend_from_slice(b"Q\n");
    if !appended.is_empty() {
        body.extend_from_slice(b"q\n");
        body.extend_from_slice(appended);
        body.extend_from_slice(b"\nQ\n");
    }
    body
}

fn replace_page_content(d: &mut EditDoc, pid: Ref, body: &[u8]) -> Result<()> {
    let mut pd = d.get_dict(pid).ok_or_else(|| invalid("the page object is missing"))?;
    let sref = new_stream(d, body);
    pd.set("Contents", Obj::Ref(sref));
    d.set(pid, Obj::Dict(pd));
    Ok(())
}

struct RebuildSpec {
    remove_runs: HashSet<usize>,
    run_deltas: BTreeMap<usize, [f64; 2]>,
    emit_cells: Vec<usize>,
    annot_moves: Vec<(usize, [f64; 2])>,
    shift: Option<ShiftPlan>,
    new_geom: TableGeomIn,
    new_cells: Vec<CellData>,
    new_h: Vec<Vec<Option<EdgeStyle>>>,
    new_v: Vec<Vec<Option<EdgeStyle>>>,
    dy: f64,
    page_err: &'static str,
}

#[allow(clippy::too_many_arguments)]
fn apply_rebuild(d: &mut EditDoc, page: usize, old: &Analysis, mut spec: RebuildSpec) -> Result<PageTable> {
    let (new_geom_norm, _rows, _cols) = validate_geom(&spec.new_geom)?;
    if spec.dy > 1e-6 && new_geom_norm.rect[3] > old.page_h - 1.0 {
        return Err(invalid(spec.page_err));
    }
    let old_bottom = old.geom_in.rect[3];
    let shifted_below = spec.shift.as_ref().map_or(0.0, |s| s.dy);
    let threshold = spec.shift.as_ref().map_or(old_bottom - 0.5, |s| s.threshold);
    let tr = old.geom_in.rect;
    // Content below the table moves too when it was pushed down (only in the table's column band).
    if spec.shift.is_some() {
        for (ri, t) in old.scan.traces.iter().enumerate() {
            if spec.remove_runs.contains(&ri) || spec.run_deltas.contains_key(&ri) {
                continue;
            }
            if t.rect[1] >= threshold && !rect_contains_eps(tr, t.rect, 1.0) && band_overlaps(t.rect, tr) {
                spec.run_deltas.insert(ri, [0.0, shifted_below]);
            }
        }
    }
    let mut paint_deltas: BTreeMap<usize, [f64; 2]> = BTreeMap::new();
    if spec.shift.is_some() {
        let mut mark = |op: usize, bbox: [f64; 4]| {
            if bbox[1] >= threshold && !rect_contains_eps(tr, bbox, 1.0) && band_overlaps(bbox, tr) {
                paint_deltas.insert(op, [0.0, shifted_below]);
            }
        };
        for p in &old.scan.walk.paths {
            if !old.drop_paints.contains(&p.op) {
                mark(p.op, p.bbox);
            }
        }
        for p in &old.scan.walk.images {
            mark(p.op, p.bbox);
        }
        for p in &old.scan.walk.forms_painted {
            if p.bbox[1] >= threshold {
                mark(p.op, p.bbox);
            } else if p.marks.iter().any(|&m| m[1] >= threshold && !rect_contains_eps(tr, m, 1.0) && band_overlaps(m, tr)) {
                return Err(invalid(MOVE_CONTENT));
            }
        }
        for p in &old.scan.walk.shadings {
            mark(p.op, p.bbox);
        }
    }
    let overlay = overlay_ops(&old.page, &new_geom_norm, &spec.new_cells, &spec.new_h, &spec.new_v).ok_or_else(|| invalid(PATTERN))?;
    let mut fill_at = None;
    if !overlay.is_empty() {
        let mut removed: Vec<usize> = old.drop_paints.iter().copied().collect();
        removed.sort_unstable();
        if let Some(first) = removed.into_iter().find(|&op| op < old.scan.pc.ops.len() && old.scan.walk.ctx.get(&op).is_none_or(|c| !c.in_bt)) {
            fill_at = Some(first);
        }
        if fill_at.is_none() {
            let ops = &old.scan.pc.ops;
            let first_kept = old
                .scan
                .traces
                .iter()
                .enumerate()
                .filter(|(ri, _)| !spec.remove_runs.contains(ri))
                .map(|(_, t)| t.op)
                .min();
            if let Some(op) = first_kept {
                let bt = (0..op).rev().find(|&k| ops[k].operator == "BT").unwrap_or(op);
                fill_at = Some(bt);
            }
        }
    }
    let input = PlanInput {
        remove_runs: spec.remove_runs.clone(),
        drop_paints: old.drop_paints.clone(),
        run_deltas: spec.run_deltas,
        paint_deltas,
        overlay_ops: overlay,
        fill_at,
    };
    let data = plan_rewrite(old, input)?;
    let rewritten = rewrite_ops(&old.scan.pc, &old.scan.walk, &data)?;
    // Newly rendered cell text, appended after the balanced stream.
    let pid = old.pid;
    let mut pd = d.get_dict(pid).ok_or_else(|| invalid("the page object is missing"))?;
    let mut text_out = String::new();
    let mut names: HashMap<Vec<u8>, String> = HashMap::new();
    for &ci in &spec.emit_cells {
        let Some(c) = spec.new_cells.get(ci) else { continue };
        if c.text.trim().is_empty() {
            continue;
        }
        let inner = cell_inner_width(c.rect[2] - c.rect[0], c.align, c.size, c.pad_left, c.pad_right);
        let lines = wrap_cell_text(&c.text, c.font, c.size, inner)?;
        if lines.is_empty() {
            continue;
        }
        let key = c.font.pdf_name().to_vec();
        let base_name = if let Some(n) = names.get(&key) {
            n.clone()
        } else {
            let r = fonts::write_standard_font(d, c.font);
            let n = add_resource(d, pid, &mut pd, b"Font", "RdrF", r);
            names.insert(key, n.clone());
            n
        };
        emit_cell_text(
            d,
            pid,
            &old.page,
            &mut pd,
            &mut text_out,
            &c.text,
            &lines,
            c.font,
            &base_name,
            c.size,
            &c.color_ops,
            c.align,
            c.rect,
            c.pad_left,
            c.pad_right,
            c.pad_top,
            c.baseline,
        )?;
    }
    let (rewritten, appended_bytes): (Vec<Operation>, Vec<u8>) = if data.fill_at.is_none() && !data.overlay_ops.is_empty() {
        let mut appended = content::encode(&data.overlay_ops);
        appended.extend_from_slice(text_out.as_bytes());
        (rewritten, appended)
    } else {
        (rewritten, text_out.into_bytes())
    };
    let body = build_body(&rewritten, &appended_bytes);
    let sref = new_stream(d, &body);
    pd.set("Contents", Obj::Ref(sref));
    d.set(pid, Obj::Dict(pd));
    // Annotations follow the rows they mark.
    let to_user = old.page.to_page().inverse();
    for (ai, delta) in &spec.annot_moves {
        let Some(a) = old.annots.get(*ai) else { continue };
        if delta == &[0.0, 0.0] {
            continue;
        }
        let shift = Affine::translate((to_user * Point::new(delta[0], delta[1])) - (to_user * Point::ZERO));
        super::crop::move_annot(d, &a.obj, &shift);
        if let Some(pp) = &a.popup {
            super::crop::move_annot(d, pp, &shift);
        }
    }
    let fresh_scan = scan_page(d, page)?;
    let fresh = analyze_scan(d, page, &new_geom_norm, &fresh_scan)?;
    let mut pt = fresh.to_page_table();
    pt.shifted_below = shifted_below;
    Ok(pt)
}

// ---- annotations ----

fn annot_inside_row(old: &Analysis, r: [f64; 4]) -> Option<usize> {
    let xs = &old.geom_in.xs;
    let ys = &old.geom_in.ys;
    if r[0] < xs[0] - 0.5 || r[2] > *xs.last()? + 0.5 {
        return None;
    }
    (0..old.rows).find(|&row| r[1] >= ys[row] - 0.5 && r[3] <= ys[row + 1] + 0.5)
}

fn annot_inside_cell(old: &Analysis, r: [f64; 4]) -> Option<usize> {
    old.cells.iter().position(|c| {
        r[0] >= c.rect[0] - 0.5 && r[2] <= c.rect[2] + 0.5 && r[1] >= c.rect[1] - 0.5 && r[3] <= c.rect[3] + 0.5
    })
}

fn annot_table_overlap(old: &Analysis, r: [f64; 4]) -> bool {
    let tr = old.geom_in.rect;
    rects_overlap(r, [tr[0] - 0.5, tr[1] - 0.5, tr[2] + 0.5, tr[3] + 0.5])
}

fn annot_below_new_table(old: &Analysis, r: [f64; 4], extra_bottom: f64) -> bool {
    let tr = old.geom_in.rect;
    r[1] < tr[3] + extra_bottom - 0.5 && r[0] < tr[2] + 0.5 && r[2] > tr[0] - 0.5
}

fn annot_span_conflict(old: &Analysis, r: [f64; 4], dy: f64) -> bool {
    let tr = old.geom_in.rect;
    if r[0] >= tr[0] - 6.0 && r[2] <= tr[2] + 6.0 {
        return false;
    }
    let sb = [r[0], r[1] + dy, r[2], r[3] + dy];
    let threshold = tr[3] - 0.5;
    content_bboxes(old).into_iter().any(|u| {
        u.iter().all(|v| v.is_finite())
            && !rect_contains_eps(tr, u, 1.0)
            && u[1] >= threshold
            && !band_overlaps(u, tr)
            && u[1] < sb[3] + 2.0
            && u[3] > sb[1] - 2.0
            && u[0] < sb[2]
            && u[2] > sb[0]
    })
}

fn annot_add_row(old: &Analysis, at: usize, h: f64, shifted_below: f64) -> Result<Vec<(usize, [f64; 2])>> {
    let old_bottom = old.geom_in.rect[3];
    let mut moves = Vec::new();
    for (ai, a) in old.annots.iter().enumerate() {
        let r = a.rect;
        if r[1] >= old_bottom - 0.5 {
            if !band_overlaps(r, old.geom_in.rect) {
                continue;
            }
            if shifted_below > 0.0 {
                if annot_span_conflict(old, r, shifted_below) {
                    return Err(invalid(ANNOT_ROW));
                }
                moves.push((ai, [0.0, shifted_below]));
            } else if annot_below_new_table(old, r, h) {
                return Err(invalid(ANNOT_ROW));
            } else {
                let _ = at;
            }
            continue;
        }
        if !annot_table_overlap(old, r) {
            continue;
        }
        let Some(row) = annot_inside_row(old, r) else {
            return Err(invalid(ANNOT_ROW));
        };
        if row >= at {
            moves.push((ai, [0.0, h]));
        }
    }
    Ok(moves)
}

fn annot_delete_row(old: &Analysis, row: usize, h: f64) -> Result<Vec<(usize, [f64; 2])>> {
    let mut moves = Vec::new();
    for (ai, a) in old.annots.iter().enumerate() {
        let r = a.rect;
        if !annot_table_overlap(old, r) {
            continue;
        }
        let Some(rr) = annot_inside_row(old, r) else {
            return Err(invalid(ANNOT_ROW));
        };
        if rr == row {
            return Err(invalid(ANNOT_ROW));
        }
        if rr > row {
            moves.push((ai, [0.0, -h]));
        }
    }
    Ok(moves)
}

fn annot_grow_row(old: &Analysis, bottom_row: usize, delta: f64, shifted_below: f64) -> Result<Vec<(usize, [f64; 2])>> {
    let old_bottom = old.geom_in.rect[3];
    let boundary = old.geom_in.ys[bottom_row + 1];
    let mut moves = Vec::new();
    for (ai, a) in old.annots.iter().enumerate() {
        let r = a.rect;
        if r[1] >= old_bottom - 0.5 {
            if !band_overlaps(r, old.geom_in.rect) {
                continue;
            }
            if r[1] < old_bottom + delta - 0.5 && r[0] < old.geom_in.rect[2] + 0.5 && r[2] > old.geom_in.rect[0] - 0.5 {
                return Err(invalid(ANNOT_ROW));
            }
            if shifted_below > 0.0 {
                if annot_span_conflict(old, r, shifted_below) {
                    return Err(invalid(ANNOT_ROW));
                }
                moves.push((ai, [0.0, shifted_below]));
            }
            continue;
        }
        if !annot_table_overlap(old, r) {
            continue;
        }
        if r[1] < boundary - 0.5 && r[3] > boundary + 0.5 {
            return Err(invalid(ANNOT_ROW));
        }
        let Some(row) = annot_inside_row(old, r) else {
            return Err(invalid(ANNOT_ROW));
        };
        if row > bottom_row {
            moves.push((ai, [0.0, delta]));
        }
    }
    Ok(moves)
}

fn annot_column_change(
    old: &Analysis,
    kept_cell: &HashMap<usize, [f64; 2]>,
    old_to_new: &HashMap<usize, usize>,
    new_table_extra: f64,
    shifted_below: f64,
) -> Result<Vec<(usize, [f64; 2])>> {
    let old_bottom = old.geom_in.rect[3];
    let mut moves = Vec::new();
    for (ai, a) in old.annots.iter().enumerate() {
        let r = a.rect;
        if r[1] >= old_bottom - 0.5 {
            if !band_overlaps(r, old.geom_in.rect) {
                continue;
            }
            if shifted_below > 0.0 {
                if annot_span_conflict(old, r, shifted_below) {
                    return Err(invalid(ANNOT_TABLE));
                }
                moves.push((ai, [0.0, shifted_below]));
            } else if annot_below_new_table(old, r, new_table_extra) {
                return Err(invalid(ANNOT_TABLE));
            }
            continue;
        }
        if !annot_table_overlap(old, r) {
            continue;
        }
        let Some(ci) = annot_inside_cell(old, r) else {
            return Err(invalid(ANNOT_TABLE));
        };
        let Some(&delta) = kept_cell.get(&ci) else {
            return Err(invalid(ANNOT_TABLE));
        };
        if !old_to_new.contains_key(&ci) {
            return Err(invalid(ANNOT_TABLE));
        }
        if delta != [0.0, 0.0] {
            moves.push((ai, delta));
        }
    }
    Ok(moves)
}

fn annot_delete_table(old: &Analysis) -> Result<Vec<(usize, [f64; 2])>> {
    for a in &old.annots {
        if annot_table_overlap(old, a.rect) {
            return Err(invalid(ANNOT_TABLE));
        }
    }
    Ok(Vec::new())
}

// ---- fonts ----

fn is_known_alias(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    let k = lower.rsplit('+').next().unwrap_or(&lower);
    [
        "helvetica", "arial", "times", "courier", "roman", "sans", "serif", "mono", "symbol", "zapfdingbats", "verdana", "tahoma",
        "georgia", "calibri", "cambria", "garamond", "palatino", "consolas", "menlo",
    ]
    .iter()
    .any(|w| k.contains(w))
}

fn std_font_of(run: &Run, trace: &RunTrace) -> Option<StandardFont> {
    if let Some(f) = StandardFont::from_name(&run.font) {
        return Some(f);
    }
    if !trace.embedded && is_known_alias(&run.font) {
        return Some(standard_for_name(&run.font));
    }
    None
}

// ---- verify ----

fn verify_edit(before: &EditDoc, after: &EditDoc, page: usize, area: [f64; 4]) -> Result<()> {
    match super::verify::changed_outside(before, after, page, area)? {
        Some(px) if px > 0 => Err(invalid("This edit would change content outside the table, so it wasn't applied.")),
        _ => Ok(()),
    }
}

fn insert_row_edges(
    old_h: &[Vec<Option<EdgeStyle>>],
    old_v: &[Vec<Option<EdgeStyle>>],
    rows: usize,
    cols: usize,
    at: usize,
    src_row: usize,
) -> (Vec<Vec<Option<EdgeStyle>>>, Vec<Vec<Option<EdgeStyle>>>) {
    let new_rows = rows + 1;
    let mut h = vec![vec![None; cols]; new_rows + 1];
    for i in 0..=new_rows {
        for c in 0..cols {
            h[i][c] = if i <= at {
                old_h.get(i).and_then(|r| r.get(c)).cloned().flatten()
            } else if i == at + 1 {
                old_h.get(at).and_then(|r| r.get(c)).cloned().flatten()
            } else {
                old_h.get(i - 1).and_then(|r| r.get(c)).cloned().flatten()
            };
        }
    }
    let mut v = vec![vec![None; cols + 1]; new_rows];
    for r in 0..new_rows {
        for j in 0..=cols {
            v[r][j] = if r < at {
                old_v.get(r).and_then(|row| row.get(j)).cloned().flatten()
            } else if r == at {
                old_v
                    .get(src_row.min(rows.saturating_sub(1)))
                    .and_then(|row| row.get(j))
                    .cloned()
                    .flatten()
            } else {
                old_v.get(r - 1).and_then(|row| row.get(j)).cloned().flatten()
            };
        }
    }
    (h, v)
}

fn delete_row_edges(
    old_h: &[Vec<Option<EdgeStyle>>],
    old_v: &[Vec<Option<EdgeStyle>>],
    rows: usize,
    cols: usize,
    row: usize,
) -> (Vec<Vec<Option<EdgeStyle>>>, Vec<Vec<Option<EdgeStyle>>>) {
    let new_rows = rows - 1;
    let mut h = vec![vec![None; cols]; new_rows + 1];
    for i in 0..=new_rows {
        let oi = if i == 0 {
            0
        } else if i == new_rows {
            rows
        } else if i < row {
            i
        } else if i == row {
            row
        } else {
            i + 1
        };
        for c in 0..cols {
            let primary = old_h.get(oi).and_then(|r| r.get(c)).cloned().flatten();
            h[i][c] = if i > 0 && i < new_rows && i == row {
                primary.or_else(|| old_h.get(row + 1).and_then(|r| r.get(c)).cloned().flatten())
            } else {
                primary
            };
        }
    }
    let mut v = vec![vec![None; cols + 1]; new_rows];
    for r in 0..new_rows {
        let or = if r < row { r } else { r + 1 };
        for j in 0..=cols {
            v[r][j] = old_v.get(or).and_then(|row| row.get(j)).cloned().flatten();
        }
    }
    (h, v)
}

fn insert_col_edges(
    old_h: &[Vec<Option<EdgeStyle>>],
    old_v: &[Vec<Option<EdgeStyle>>],
    rows: usize,
    cols: usize,
    at: usize,
    src_col: usize,
) -> (Vec<Vec<Option<EdgeStyle>>>, Vec<Vec<Option<EdgeStyle>>>) {
    let new_cols = cols + 1;
    let mut h = vec![vec![None; new_cols]; rows + 1];
    for r in 0..=rows {
        for c in 0..new_cols {
            let oc = if c < at { c } else if c == at { src_col } else { c - 1 };
            h[r][c] = old_h.get(r).and_then(|row| row.get(oc)).cloned().flatten();
        }
    }
    let mut v = vec![vec![None; new_cols + 1]; rows];
    for r in 0..rows {
        for j in 0..=new_cols {
            v[r][j] = if j <= at {
                old_v.get(r).and_then(|row| row.get(j)).cloned().flatten()
            } else if j == at + 1 {
                old_v.get(r).and_then(|row| row.get(at)).cloned().flatten()
            } else {
                old_v.get(r).and_then(|row| row.get(j - 1)).cloned().flatten()
            };
        }
    }
    (h, v)
}

fn delete_col_edges(
    old_h: &[Vec<Option<EdgeStyle>>],
    old_v: &[Vec<Option<EdgeStyle>>],
    rows: usize,
    cols: usize,
    col: usize,
) -> (Vec<Vec<Option<EdgeStyle>>>, Vec<Vec<Option<EdgeStyle>>>) {
    let new_cols = cols - 1;
    let mut h = vec![vec![None; new_cols]; rows + 1];
    for r in 0..=rows {
        for c in 0..new_cols {
            let oc = if c < col { c } else { c + 1 };
            h[r][c] = old_h.get(r).and_then(|row| row.get(oc)).cloned().flatten();
        }
    }
    let mut v = vec![vec![None; new_cols + 1]; rows];
    for r in 0..rows {
        for j in 0..=new_cols {
            let oj = if j == 0 {
                0
            } else if j == new_cols {
                cols
            } else if j < col {
                j
            } else if j == col {
                col
            } else {
                j + 1
            };
            let primary = old_v.get(r).and_then(|row| row.get(oj)).cloned().flatten();
            v[r][j] = if j > 0 && j < new_cols && j == col {
                primary.or_else(|| old_v.get(r).and_then(|row| row.get(col + 1)).cloned().flatten())
            } else {
                primary
            };
        }
    }
    (h, v)
}

fn table_area(
    old_rect: [f64; 4],
    new_rect: Option<[f64; 4]>,
    border: f64,
    shifted_below: f64,
    extra: &[[f64; 4]],
    page_h: f64,
) -> [f64; 4] {
    if shifted_below > 0.0 {
        let pad = border + 4.0;
        let mut a = [old_rect[0] - pad, old_rect[1] - pad, old_rect[2] + pad, page_h];
        for r in extra {
            a[0] = a[0].min(r[0] - 2.0);
            a[1] = a[1].min(r[1] - 2.0);
            a[2] = a[2].max(r[2] + 2.0);
            a[3] = a[3].max(r[3] + 2.0);
        }
        return a;
    }
    let r = match new_rect {
        Some(nr) => [
            old_rect[0].min(nr[0]),
            old_rect[1].min(nr[1]),
            old_rect[2].max(nr[2]),
            old_rect[3].max(nr[3]),
        ],
        None => old_rect,
    };
    [r[0] - border - 4.0, r[1] - border - 4.0, r[2] + border + 4.0, r[3] + border + 4.0]
}

// ---- public API ----

/// Build editable [`PageTable`] descriptors for `page` (0-based).
/// `known` holds tables recently edited in this session (e.g. reduced to 1 row or 1 column,
/// or with an empty newly added row/column) so they stay recognised; a `known` table is
/// preferred over a `found` table that overlaps it when `known` has more rows/cols (e.g. an
/// empty added row/col that detection dropped) or kept when no `found` table overlaps it.
pub fn page_tables(d: &EditDoc, page: usize, found: Vec<TableGeomIn>, known: &[TableGeomIn]) -> Result<Vec<PageTable>> {
    let mut tables: Vec<TableGeomIn> = Vec::new();
    for f in found {
        let (g, _, _) = validate_geom(&f)?;
        tables.push(g);
    }
    for k in known {
        let (k, _, _) = validate_geom(k)?;
        let k_rows = k.ys.len() - 1;
        let k_cols = k.xs.len() - 1;
        let overlaps: Vec<usize> = tables
            .iter()
            .enumerate()
            .filter(|(_, f)| f.rect[0] < k.rect[2] && f.rect[2] > k.rect[0] && f.rect[1] < k.rect[3] && f.rect[3] > k.rect[1])
            .map(|(i, _)| i)
            .collect();
        if overlaps.is_empty() {
            tables.push(k);
            continue;
        }
        let bigger = overlaps.iter().any(|&i| {
            let f = &tables[i];
            let fr = f.ys.len() - 1;
            let fc = f.xs.len() - 1;
            k_rows > fr || k_cols > fc
        });
        if bigger {
            let mut kept = Vec::with_capacity(tables.len() + 1);
            for (i, f) in tables.into_iter().enumerate() {
                if !overlaps.contains(&i) {
                    kept.push(f);
                }
            }
            kept.push(k);
            tables = kept;
        }
    }
    tables.sort_by(|a, b| {
        a.rect[1]
            .partial_cmp(&b.rect[1])
            .unwrap_or(std::cmp::Ordering::Equal)
            .then(a.rect[0].partial_cmp(&b.rect[0]).unwrap_or(std::cmp::Ordering::Equal))
    });
    if tables.is_empty() {
        return Ok(Vec::new());
    }
    let scan = scan_page(d, page)?;
    let mut out = Vec::with_capacity(tables.len());
    for g in tables {
        out.push(analyze_scan(d, page, &g, &scan)?.to_page_table());
    }
    Ok(out)
}

fn edit_cell_do(
    d: &mut EditDoc,
    page: usize,
    table: &TableGeomIn,
    row: usize,
    col: usize,
    text: &str,
) -> Result<(PageTable, super::text::Setting, [f64; 4])> {
    let scan = scan_page(d, page)?;
    let old = analyze_scan(d, page, table, &scan)?;
    check_complete(&old)?;
    let Some(ci) = old
        .cells
        .iter()
        .position(|c| row >= c.row && row < c.row + c.rows && col >= c.col && col < c.col + c.cols)
    else {
        return Err(invalid("There is no such cell in the table."));
    };
    let cell = old.cells[ci].clone();
    if let Some(why) = &cell.why {
        return Err(invalid(why.clone()));
    }
    if old.in_form {
        return Err(invalid(IN_FORM));
    }
    let normalized = text.replace("\r\n", "\n").replace('\r', "\n");
    let trimmed = normalized.trim();
    let new_text = if trimmed.is_empty() { String::new() } else { trimmed.to_string() };
    let inner = cell_inner_width(cell.rect[2] - cell.rect[0], cell.align, cell.size, cell.pad_left, cell.pad_right);
    let lines = if new_text.is_empty() {
        Vec::new()
    } else {
        wrap_cell_text(&new_text, cell.font, cell.size, inner)?
    };
    let cell_h = cell.rect[3] - cell.rect[1];
    let need = needed_height_padded(lines.len(), cell.size, cell.font, cell.pad_top);
    let delta = (need - cell_h).max(0.0);
    let cell_area = [cell.rect[0] - 2.0, cell.rect[1] - 2.0, cell.rect[2] + 2.0, cell.rect[3] + 2.0];
    if cell.has_text && !cell.runs.is_empty() && !new_text.is_empty() {
        let non_standard = cell.runs.iter().any(|&ri| {
            let run = &scan.runs[ri];
            StandardFont::from_name(&run.font).is_none() || std_font_of(run, &scan.traces[ri]).is_none()
        });
        let blocked = cell.runs.iter().any(|&ri| scan.runs[ri].blocked.is_some());
        let (mixed_font, mixed_color) = if cell.runs.len() > 1 {
            let first = cell.runs[0];
            let f_run = &scan.runs[first];
            let f_trace = &scan.traces[first];
            let f_std = std_font_of(f_run, f_trace);
            let mut font = false;
            let mut color = false;
            for &ri in cell.runs.iter().skip(1) {
                let run = &scan.runs[ri];
                let trace = &scan.traces[ri];
                font |= std_font_of(run, trace) != f_std || run.font != f_run.font || (run.size - f_run.size).abs() > 0.01;
                color |= run.color != f_run.color || trace.fill_ops != f_trace.fill_ops;
            }
            (font, color)
        } else {
            (false, false)
        };
        if non_standard || mixed_font || ((blocked || mixed_color) && delta > 0.01) {
            let single_editable = cell.runs.len() == 1 && !blocked && !mixed_font && !mixed_color && lines.len() == 1 && delta <= 0.01;
            if non_standard && single_editable {
                let ri = cell.runs[0];
                let saved = d.clone();
                match text::edit(d, page, ri, &new_text) {
                    Ok(_) => {
                        let runs_now = text::runs(d, page)?;
                        if let Some(nr) = runs_now.get(ri) {
                            let dx = match cell.align {
                                Align::Left => (cell.rect[0] + cell.pad_left.max(1.0)) - nr.rect[0],
                                Align::Right => (cell.rect[2] - cell.pad_right.max(1.0)) - nr.rect[2],
                                Align::Center => {
                                    (cell.rect[0] + cell.rect[2]) / 2.0 - (nr.rect[0] + nr.rect[2]) / 2.0
                                }
                            };
                            if dx.abs() > 0.01
                                && let Err(e) = text::move_text(d, page, &text::TextTarget::Run(ri), [dx, 0.0])
                            {
                                *d = saved;
                                return Err(e);
                            }
                        }
                        let fresh_scan = scan_page(d, page)?;
                        let fresh = analyze_scan(d, page, &old.geom_in, &fresh_scan)?;
                        return Ok((fresh.to_page_table(), super::text::Setting::default(), cell_area));
                    }
                    Err(e) => {
                        *d = saved;
                        return Err(e);
                    }
                }
            }
            return Err(invalid(EMBEDDED_STYLE));
        }
    }
    if delta > 0.01 {
        if let Some(why) = &old.table_why {
            return Err(invalid(why.clone()));
        }
        let xs = old.geom_in.xs.clone();
        let mut new_ys = old.geom_in.ys.clone();
        let bottom_row = cell.row + cell.rows - 1;
        for v in new_ys.iter_mut().skip(bottom_row + 1) {
            *v += delta;
        }
        let mut new_cells = old.cells.clone();
        refresh_rects(&mut new_cells, &xs, &new_ys);
        new_cells[ci].text = new_text.clone();
        new_cells[ci].has_text = !new_cells[ci].text.is_empty();
        let new_geom = geom_from_cells(xs, new_ys, &new_cells, old.geom_in.kind);
        let old_bottom = old.geom_in.rect[3];
        let dy = new_geom.rect[3] - old_bottom;
        let shift = check_shift(&old, old_bottom, dy, "There isn't enough room below the table to fit the cell text.")?;
        let shifted_below = shift.as_ref().map_or(0.0, |s| s.dy);
        let extra = shift.as_ref().map(|s| s.allowed.clone()).unwrap_or_default();
        let mut run_deltas: BTreeMap<usize, [f64; 2]> = BTreeMap::new();
        for c in &old.cells {
            if c.row > bottom_row {
                for &ri in &c.runs {
                    run_deltas.insert(ri, [0.0, delta]);
                }
            }
        }
        let remove_runs: HashSet<usize> = cell.runs.iter().copied().collect();
        let annot_moves = annot_grow_row(&old, bottom_row, delta, shifted_below)?;
        let new_h = old.edges_h.clone();
        let new_v = old.edges_v.clone();
        let pt = apply_rebuild(
            d,
            page,
            &old,
            RebuildSpec {
                remove_runs,
                run_deltas,
                emit_cells: vec![ci],
                annot_moves,
                shift,
                new_geom,
                new_cells,
                new_h,
                new_v,
                dy,
                page_err: "There isn't enough room on the page to fit the cell text.",
            },
        )?;
        let border = old.border_width;
        let area = table_area(old.geom_in.rect, Some(pt.geom.rect), border, pt.shifted_below, &extra, old.page_h);
        return Ok((pt, super::text::Setting::default(), area));
    }
    // Non-growing: only this cell's text changes.
    if cell.color_ops.operations().is_none() {
        return Err(invalid(PATTERN));
    }
    let input = PlanInput {
        remove_runs: cell.runs.iter().copied().collect(),
        drop_paints: HashSet::new(),
        run_deltas: BTreeMap::new(),
        paint_deltas: BTreeMap::new(),
        overlay_ops: Vec::new(),
        fill_at: None,
    };
    let data = plan_rewrite(&old, input)?;
    let rewritten = rewrite_ops(&old.scan.pc, &old.scan.walk, &data)?;
    let pid = old.pid;
    let mut pd = d.get_dict(pid).ok_or_else(|| invalid("the page object is missing"))?;
    let mut rendered = String::new();
    if !lines.is_empty() {
        let r = fonts::write_standard_font(d, cell.font);
        let base_name = add_resource(d, pid, &mut pd, b"Font", "RdrF", r);
        emit_cell_text(
            d,
            pid,
            &old.page,
            &mut pd,
            &mut rendered,
            &new_text,
            &lines,
            cell.font,
            &base_name,
            cell.size,
            &cell.color_ops,
            cell.align,
            cell.rect,
            cell.pad_left,
            cell.pad_right,
            cell.pad_top,
            cell.baseline,
        )?;
    }
    let body = build_body(&rewritten, rendered.as_bytes());
    let sref = new_stream(d, &body);
    pd.set("Contents", Obj::Ref(sref));
    d.set(pid, Obj::Dict(pd));
    let fresh_scan = scan_page(d, page)?;
    let fresh = analyze_scan(d, page, &old.geom_in, &fresh_scan)?;
    Ok((fresh.to_page_table(), super::text::Setting::default(), cell_area))
}

/// Replace the text of cell `(row, col)` in `table` on `page` (`""` clears it).
/// Wraps and clips cleanly to the cell's bounds, matching cell font/size/color/alignment.
/// If the wrapped text is taller than the cell, grows the row (and shifts lower rows / content
/// below down if needed, refusing with a clear sentence-case error if it won't fit on the page).
pub fn edit_cell(
    d: &mut EditDoc,
    page: usize,
    table: &TableGeomIn,
    row: usize,
    col: usize,
    text: &str,
) -> Result<(PageTable, super::text::Setting)> {
    let before = d.clone();
    let (pt, setting, area) = match edit_cell_do(d, page, table, row, col, text) {
        Ok(v) => v,
        Err(e) => {
            *d = before;
            return Err(e);
        }
    };
    if let Err(e) = verify_edit(&before, d, page, area) {
        *d = before;
        return Err(e);
    }
    Ok((pt, setting))
}

// ---- row and column changes ----

struct ColumnPlan {
    new_cells: Vec<CellData>,
    new_xs: Vec<f64>,
    new_ys: Vec<f64>,
    old_to_new: HashMap<usize, usize>,
    kept_cell: HashMap<usize, [f64; 2]>,
    remove_runs: HashSet<usize>,
    run_deltas: BTreeMap<usize, [f64; 2]>,
    emit_cells: Vec<usize>,
    total_dy: f64,
}

fn plan_columns(
    old: &Analysis,
    new_xs: Vec<f64>,
    mut new_cells: Vec<CellData>,
    old_to_new: HashMap<usize, usize>,
    scan: &PageScan,
) -> Result<ColumnPlan> {
    let old_ys = old.geom_in.ys.clone();
    let rows = old.rows;
    let mut remove_runs: HashSet<usize> = HashSet::new();
    let mut kept_cell: HashMap<usize, [f64; 2]> = HashMap::new();
    let mut emit_cells: Vec<usize> = Vec::new();
    let mut extra = vec![0.0f64; rows];
    for (oi, oc) in old.cells.iter().enumerate() {
        let Some(&ni) = old_to_new.get(&oi) else {
            for &ri in &oc.runs {
                remove_runs.insert(ri);
            }
            continue;
        };
        if !oc.has_text || oc.runs.is_empty() {
            new_cells[ni].text.clear();
            new_cells[ni].has_text = false;
            new_cells[ni].runs.clear();
            new_cells[ni].baseline = None;
            continue;
        }
        let nc = &new_cells[ni];
        let new_w = nc.rect[2] - nc.rect[0];
        let inner = cell_inner_width(new_w, oc.align, oc.size, oc.pad_left, oc.pad_right);
        let boxes = line_boxes(&oc.runs, &scan.traces);
        let fits = !boxes.is_empty() && boxes.iter().all(|b| (b[2] - b[0]) <= inner + 0.01);
        let dx = match oc.align {
            Align::Left => nc.rect[0] - oc.rect[0],
            Align::Right => nc.rect[2] - oc.rect[2],
            Align::Center => {
                let min_x = oc.runs.iter().map(|&ri| scan.traces[ri].rect[0]).fold(f64::INFINITY, f64::min);
                let max_x = oc.runs.iter().map(|&ri| scan.traces[ri].rect[2]).fold(f64::NEG_INFINITY, f64::max);
                (nc.rect[0] + nc.rect[2]) / 2.0 - (min_x + max_x) / 2.0
            }
        };
        if fits {
            kept_cell.insert(oi, [dx, 0.0]);
            new_cells[ni].runs = oc.runs.clone();
            continue;
        }
        let mut font: Option<StandardFont> = None;
        let mut size = 0.0f64;
        let mut color_ops: Option<ColorOps> = None;
        let mut color: Option<[f32; 3]> = None;
        let mut ok = true;
        for &ri in &oc.runs {
            let run = &scan.runs[ri];
            let trace = &scan.traces[ri];
            if run.blocked.is_some() {
                ok = false;
                break;
            }
            let Some(f) = std_font_of(run, trace) else {
                ok = false;
                break;
            };
            if !matches!(trace.fill_ops, ColorOps::Device(_) | ColorOps::Raw(_)) {
                ok = false;
                break;
            }
            match font {
                None => {
                    font = Some(f);
                    size = oc.size;
                    color_ops = Some(trace.fill_ops.clone());
                    color = Some(run.color);
                }
                Some(prev) => {
                    if prev != f
                        || (trace.size - size).abs() > 0.01
                        || color_ops.as_ref() != Some(&trace.fill_ops)
                        || color != Some(run.color)
                    {
                        ok = false;
                        break;
                    }
                }
            }
        }
        if !ok {
            return Err(invalid(RESTYLE));
        }
        let font = font.ok_or_else(|| invalid(RESTYLE))?;
        for word in oc.text.split_whitespace() {
            let ww = measure_word(font, word, oc.size)?;
            if ww > inner + 0.01 {
                return Err(invalid("A word in the table won't fit in the narrower column."));
            }
        }
        let lines = wrap_cell_text(&oc.text, font, oc.size, inner)?;
        for &ri in &oc.runs {
            remove_runs.insert(ri);
        }
        let bottom = oc.row + oc.rows - 1;
        let need = needed_height_padded(lines.len(), oc.size, font, oc.pad_top);
        let span_h = nc.rect[3] - nc.rect[1];
        if need > span_h + 0.01 {
            let deficit = need - span_h;
            if deficit > extra[bottom] {
                extra[bottom] = deficit;
            }
        }
        new_cells[ni].text = oc.text.clone();
        new_cells[ni].has_text = true;
        new_cells[ni].font = font;
        new_cells[ni].size = oc.size;
        new_cells[ni].color = color.unwrap_or([0.0; 3]);
        new_cells[ni].color_ops = color_ops.unwrap_or_else(|| ColorOps::Device(Operation::new("g", vec![Obj::Int(0)])));
        new_cells[ni].runs.clear();
        if !emit_cells.contains(&ni) {
            emit_cells.push(ni);
        }
    }
    let total_extra: f64 = extra.iter().sum();
    let mut new_ys = old_ys.clone();
    if total_extra > 1e-6 {
        let mut acc = 0.0;
        for r in 0..rows {
            acc += extra[r];
            new_ys[r + 1] = old_ys[r + 1] + acc;
        }
    }
    refresh_rects(&mut new_cells, &new_xs, &new_ys);
    for (oi, oc) in old.cells.iter().enumerate() {
        let Some(&ni) = old_to_new.get(&oi) else { continue };
        let dy_row = new_ys[oc.row] - old_ys[oc.row];
        if dy_row.abs() > 1e-9 {
            if let Some(d) = kept_cell.get_mut(&oi) {
                d[1] = dy_row;
            }
            if let Some(b) = new_cells[ni].baseline.as_mut() {
                *b += dy_row;
            }
        }
    }
    let mut run_deltas: BTreeMap<usize, [f64; 2]> = BTreeMap::new();
    for (&oi, &delta) in &kept_cell {
        let oc = &old.cells[oi];
        if delta != [0.0, 0.0] {
            for &ri in &oc.runs {
                run_deltas.insert(ri, delta);
            }
        }
    }
    let total_dy = new_ys[rows] - old_ys[rows];
    Ok(ColumnPlan { new_cells, new_xs, new_ys, old_to_new, kept_cell, remove_runs, run_deltas, emit_cells, total_dy })
}

fn edit_table_do(
    d: &mut EditDoc,
    page: usize,
    table: &TableGeomIn,
    change: TableChange,
) -> Result<(Option<PageTable>, super::text::Setting, Option<[f64; 4]>)> {
    let scan = scan_page(d, page)?;
    let old = analyze_scan(d, page, table, &scan)?;
    check_complete(&old)?;
    if let Some(why) = &old.table_why {
        return Err(invalid(why.clone()));
    }
    let border = old.border_width;
    match change {
        TableChange::DeleteTable => {
            let annot_moves = annot_delete_table(&old)?;
            let _ = annot_moves;
            let remove_runs: HashSet<usize> = old.cells.iter().flat_map(|c| c.runs.iter().copied()).collect();
            let input = PlanInput {
                remove_runs,
                drop_paints: old.drop_paints.clone(),
                run_deltas: BTreeMap::new(),
                paint_deltas: BTreeMap::new(),
                overlay_ops: Vec::new(),
                fill_at: None,
            };
            let data = plan_rewrite(&old, input)?;
            let rewritten = rewrite_ops(&old.scan.pc, &old.scan.walk, &data)?;
            let body = build_body(&rewritten, b"");
            replace_page_content(d, old.pid, &body)?;
            let area = table_area(old.geom_in.rect, None, border, 0.0, &[], old.page_h);
            Ok((None, super::text::Setting::default(), Some(area)))
        }
        TableChange::AddRow { at } => {
            if at > old.rows {
                return Err(invalid("There is no such row position in the table."));
            }
            let xs = old.geom_in.xs.clone();
            let ys = old.geom_in.ys.clone();
            let rows = old.rows;
            let src = if at > 0 { at - 1 } else { 0 };
            let h = (ys[src + 1] - ys[src]).max(14.0);
            let mut new_ys = ys.clone();
            let base = ys[at];
            for v in new_ys.iter_mut().skip(at + 1) {
                *v += h;
            }
            new_ys.insert(at + 1, base + h);
            let row_shaded = |row: usize| old.cells.iter().any(|c| c.row <= row && row < c.row + c.rows && c.bg.is_some());
            let row_unshaded = |row: usize| {
                old.cells
                    .iter()
                    .filter(|c| c.row <= row && row < c.row + c.rows)
                    .all(|c| c.bg.is_none())
            };
            let bg_src_row = if rows > 1 && (at == 0 || (at == 1 && row_shaded(0) && row_unshaded(1))) {
                1
            } else {
                src
            };
            let mut new_cells: Vec<CellData> = Vec::new();
            for (oi, c) in old.cells.iter().enumerate() {
                let mut nc = c.clone();
                if c.row < at && at < c.row + c.rows {
                    nc.rows += 1;
                } else if c.row >= at {
                    nc.row += 1;
                }
                nc.source = Some(oi);
                new_cells.push(nc);
            }
            let covered = |cells: &[CellData], r: usize, c: usize| {
                cells.iter().any(|x| x.row <= r && r < x.row + x.rows && x.col <= c && c < x.col + x.cols)
            };
            let mut additions = Vec::new();
            for r in 0..=rows {
                for c in 0..old.cols {
                    if !covered(&new_cells, r, c) {
                        let src_cell = old
                            .cells
                            .iter()
                            .find(|x| {
                                x.row <= bg_src_row && bg_src_row < x.row + x.rows && x.col <= c && c < x.col + x.cols
                            })
                            .cloned();
                        let (font, size, color, color_ops, align, bg, bg_ops, pad_left, pad_right, pad_top) = match &src_cell {
                            Some(s) => (
                                s.font,
                                s.size,
                                s.color,
                                s.color_ops.clone(),
                                s.align,
                                s.bg,
                                s.bg_ops.clone(),
                                s.pad_left,
                                s.pad_right,
                                s.pad_top,
                            ),
                            None => (
                                StandardFont::Helvetica,
                                10.0,
                                [0.0; 3],
                                ColorOps::Device(Operation::new("g", vec![Obj::Int(0)])),
                                Align::Left,
                                None,
                                None,
                                pad_x(10.0),
                                pad_x(10.0),
                                pad_y(10.0),
                            ),
                        };
                        additions.push(CellData {
                            row: r,
                            col: c,
                            rows: 1,
                            cols: 1,
                            rect: [xs[c], new_ys[r], xs[c + 1], new_ys[r + 1]],
                            text: String::new(),
                            align,
                            size,
                            font,
                            color,
                            color_ops,
                            bg,
                            bg_ops,
                            pad_left,
                            pad_right,
                            pad_top,
                            baseline: None,
                            why: None,
                            has_text: false,
                            runs: Vec::new(),
                            source: None,
                        });
                    }
                }
            }
            new_cells.extend(additions);
            new_cells.sort_by_key(|c| (c.row, c.col));
            refresh_rects(&mut new_cells, &xs, &new_ys);
            let new_geom = geom_from_cells(xs, new_ys, &new_cells, old.geom_in.kind);
            let (new_h, new_v) = insert_row_edges(&old.edges_h, &old.edges_v, rows, old.cols, at, src);
            let dy = new_geom.rect[3] - old.geom_in.rect[3];
            let old_bottom = old.geom_in.rect[3];
            let shift = check_shift(&old, old_bottom, dy, "There isn't enough room below the table to add a row.")?;
            let shifted_below = shift.as_ref().map_or(0.0, |s| s.dy);
            let extra = shift.as_ref().map(|s| s.allowed.clone()).unwrap_or_default();
            let mut run_deltas: BTreeMap<usize, [f64; 2]> = BTreeMap::new();
            for oc in &old.cells {
                if oc.row >= at {
                    for &ri in &oc.runs {
                        run_deltas.insert(ri, [0.0, h]);
                    }
                }
            }
            let annot_moves = annot_add_row(&old, at, h, shifted_below)?;
            let pt = apply_rebuild(
                d,
                page,
                &old,
                RebuildSpec {
                    remove_runs: HashSet::new(),
                    run_deltas,
                    emit_cells: Vec::new(),
                    annot_moves,
                    shift,
                    new_geom,
                    new_cells,
                    new_h,
                    new_v,
                    dy,
                    page_err: "There isn't enough room on the page to add a row.",
                },
            )?;
            let area = table_area(old.geom_in.rect, Some(pt.geom.rect), border, pt.shifted_below, &extra, old.page_h);
            Ok((Some(pt), super::text::Setting::default(), Some(area)))
        }
        TableChange::DeleteRow { row } => {
            if old.rows == 1 {
                return Err(invalid("This is the only row. Delete the table instead."));
            }
            if row >= old.rows {
                return Err(invalid("There is no such row in the table."));
            }
            let xs = old.geom_in.xs.clone();
            let ys = old.geom_in.ys.clone();
            let rows = old.rows;
            let h = ys[row + 1] - ys[row];
            let mut new_ys: Vec<f64> = ys[0..=row].to_vec();
            new_ys.extend(ys[row + 2..].iter().map(|v| v - h));
            let mut new_cells: Vec<CellData> = Vec::new();
            let mut remove_runs: HashSet<usize> = HashSet::new();
            let mut run_deltas: BTreeMap<usize, [f64; 2]> = BTreeMap::new();
            for (oi, c) in old.cells.iter().enumerate() {
                if row >= c.row && row < c.row + c.rows {
                    if c.rows == 1 {
                        for &ri in &c.runs {
                            remove_runs.insert(ri);
                        }
                        continue;
                    }
                    let mut nc = c.clone();
                    nc.rows -= 1;
                    if !c.runs.is_empty() {
                        let new_y0 = new_ys[nc.row];
                        let new_y1 = new_ys[nc.row + nc.rows];
                        let mut min_y = f64::INFINITY;
                        let mut max_y = f64::NEG_INFINITY;
                        for &ri in &c.runs {
                            let r = old.scan.runs[ri].rect;
                            min_y = min_y.min(r[1]);
                            max_y = max_y.max(r[3]);
                        }
                        if min_y.is_finite() && max_y.is_finite() {
                            let text_h = max_y - min_y;
                            if text_h > (new_y1 - new_y0) - 2.0 {
                                return Err(invalid("A merged cell's text won't fit after deleting this row."));
                            }
                            if min_y < new_y0 + 1.0 || max_y > new_y1 - 1.0 {
                                let shift_y = 0.5 * (new_y0 + new_y1) - 0.5 * (min_y + max_y);
                                for &ri in &c.runs {
                                    run_deltas.insert(ri, [0.0, shift_y]);
                                }
                            }
                        }
                    }
                    nc.source = Some(oi);
                    new_cells.push(nc);
                } else {
                    let mut nc = c.clone();
                    if c.row > row {
                        nc.row -= 1;
                        for &ri in &c.runs {
                            run_deltas.insert(ri, [0.0, -h]);
                        }
                    }
                    nc.source = Some(oi);
                    new_cells.push(nc);
                }
            }
            new_cells.sort_by_key(|c| (c.row, c.col));
            refresh_rects(&mut new_cells, &xs, &new_ys);
            let new_geom = geom_from_cells(xs, new_ys, &new_cells, old.geom_in.kind);
            let (new_h, new_v) = delete_row_edges(&old.edges_h, &old.edges_v, rows, old.cols, row);
            let dy = new_geom.rect[3] - old.geom_in.rect[3];
            let annot_moves = annot_delete_row(&old, row, h)?;
            let pt = apply_rebuild(
                d,
                page,
                &old,
                RebuildSpec {
                    remove_runs,
                    run_deltas,
                    emit_cells: Vec::new(),
                    annot_moves,
                    shift: None,
                    new_geom,
                    new_cells,
                    new_h,
                    new_v,
                    dy,
                    page_err: "There isn't enough room on the page to delete the row.",
                },
            )?;
            let area = table_area(old.geom_in.rect, Some(pt.geom.rect), border, pt.shifted_below, &[], old.page_h);
            Ok((Some(pt), super::text::Setting::default(), Some(area)))
        }
        TableChange::AddColumn { at } => {
            if at > old.cols {
                return Err(invalid("There is no such column position in the table."));
            }
            let xs = old.geom_in.xs.clone();
            let cols = old.cols;
            let total_w = xs[cols] - xs[0];
            let scale = cols as f64 / (cols + 1) as f64;
            let mut widths = Vec::with_capacity(cols + 1);
            for i in 0..=cols {
                if i == at {
                    widths.push(total_w / (cols + 1) as f64);
                }
                if i < cols {
                    widths.push((xs[i + 1] - xs[i]) * scale);
                }
            }
            if widths.iter().any(|w| *w < 18.0 - 1e-9) {
                return Err(invalid("The table is too narrow to add another column."));
            }
            let mut new_xs = vec![xs[0]];
            for w in &widths {
                let last = *new_xs.last().expect("non-empty");
                new_xs.push(last + w);
            }
            if let Some(last) = new_xs.last_mut() {
                *last = xs[cols];
            }
            let mut new_cells: Vec<CellData> = Vec::new();
            let mut old_to_new: HashMap<usize, usize> = HashMap::new();
            for (oi, c) in old.cells.iter().enumerate() {
                let mut nc = c.clone();
                if c.col < at && at < c.col + c.cols {
                    nc.cols += 1;
                } else if c.col >= at {
                    nc.col += 1;
                }
                nc.source = Some(oi);
                old_to_new.insert(oi, new_cells.len());
                new_cells.push(nc);
            }
            let covered = |cells: &[CellData], r: usize, c: usize| {
                cells.iter().any(|x| x.row <= r && r < x.row + x.rows && x.col <= c && c < x.col + x.cols)
            };
            let adj_col = if at > 0 { at - 1 } else { 0 };
            let mut additions = Vec::new();
            for r in 0..old.rows {
                for c in 0..=cols {
                    if !covered(&new_cells, r, c) {
                        let src = new_cells
                            .iter()
                            .find(|x| x.row <= r && r < x.row + x.rows && x.col <= adj_col && adj_col < x.col + x.cols)
                            .cloned();
                        let (font, size, color, color_ops, align, bg, bg_ops, pad_left, pad_right, pad_top) = match &src {
                            Some(s) => (
                                s.font,
                                s.size,
                                s.color,
                                s.color_ops.clone(),
                                s.align,
                                s.bg,
                                s.bg_ops.clone(),
                                s.pad_left,
                                s.pad_right,
                                s.pad_top,
                            ),
                            None => (
                                StandardFont::Helvetica,
                                10.0,
                                [0.0; 3],
                                ColorOps::Device(Operation::new("g", vec![Obj::Int(0)])),
                                Align::Left,
                                None,
                                None,
                                pad_x(10.0),
                                pad_x(10.0),
                                pad_y(10.0),
                            ),
                        };
                        additions.push(CellData {
                            row: r,
                            col: c,
                            rows: 1,
                            cols: 1,
                            rect: [new_xs[c], old.geom_in.ys[r], new_xs[c + 1], old.geom_in.ys[r + 1]],
                            text: String::new(),
                            align,
                            size,
                            font,
                            color,
                            color_ops,
                            bg,
                            bg_ops,
                            pad_left,
                            pad_right,
                            pad_top,
                            baseline: None,
                            why: None,
                            has_text: false,
                            runs: Vec::new(),
                            source: None,
                        });
                    }
                }
            }
            new_cells.extend(additions);
            new_cells.sort_by_key(|c| (c.row, c.col));
            let mut remapped = HashMap::new();
            for &oi in old_to_new.keys() {
                if let Some(ni) = new_cells.iter().position(|c| c.source == Some(oi)) {
                    remapped.insert(oi, ni);
                }
            }
            old_to_new = remapped;
            refresh_rects(&mut new_cells, &new_xs, &old.geom_in.ys);
            let plan = plan_columns(&old, new_xs, new_cells, old_to_new, &scan)?;
            let new_geom = geom_from_cells(plan.new_xs.clone(), plan.new_ys.clone(), &plan.new_cells, old.geom_in.kind);
            let src_col = if at > 0 { at - 1 } else { 0 };
            let (new_h, new_v) = insert_col_edges(&old.edges_h, &old.edges_v, old.rows, cols, at, src_col);
            let dy = plan.total_dy;
            let old_bottom = old.geom_in.rect[3];
            let shift = check_shift(&old, old_bottom, dy, "There isn't enough room below the table to add a column.")?;
            let shifted_below = shift.as_ref().map_or(0.0, |s| s.dy);
            let extra = shift.as_ref().map(|s| s.allowed.clone()).unwrap_or_default();
            let annot_moves = annot_column_change(&old, &plan.kept_cell, &plan.old_to_new, dy, shifted_below)?;
            let pt = apply_rebuild(
                d,
                page,
                &old,
                RebuildSpec {
                    remove_runs: plan.remove_runs,
                    run_deltas: plan.run_deltas,
                    emit_cells: plan.emit_cells,
                    annot_moves,
                    shift,
                    new_geom,
                    new_cells: plan.new_cells,
                    new_h,
                    new_v,
                    dy,
                    page_err: "There isn't enough room on the page to add a column.",
                },
            )?;
            let area = table_area(old.geom_in.rect, Some(pt.geom.rect), border, pt.shifted_below, &extra, old.page_h);
            Ok((Some(pt), super::text::Setting::default(), Some(area)))
        }
        TableChange::DeleteColumn { col } => {
            if old.cols == 1 {
                return Err(invalid("This is the only column. Delete the table instead."));
            }
            if col >= old.cols {
                return Err(invalid("There is no such column in the table."));
            }
            let xs = old.geom_in.xs.clone();
            let cols = old.cols;
            let total_w = xs[cols] - xs[0];
            let removed_w = xs[col + 1] - xs[col];
            let rem_w = total_w - removed_w;
            if rem_w <= 1e-9 {
                return Err(invalid("This is the only column. Delete the table instead."));
            }
            let scale = total_w / rem_w;
            let mut new_xs = vec![xs[0]];
            for i in 0..cols {
                if i == col {
                    continue;
                }
                let w = (xs[i + 1] - xs[i]) * scale;
                let last = *new_xs.last().expect("non-empty");
                new_xs.push(last + w);
            }
            if let Some(last) = new_xs.last_mut() {
                *last = xs[cols];
            }
            let mut new_cells: Vec<CellData> = Vec::new();
            let mut old_to_new: HashMap<usize, usize> = HashMap::new();
            for (oi, c) in old.cells.iter().enumerate() {
                if c.col <= col && col < c.col + c.cols {
                    if c.cols == 1 {
                        continue;
                    }
                    let mut nc = c.clone();
                    nc.cols -= 1;
                    nc.source = Some(oi);
                    old_to_new.insert(oi, new_cells.len());
                    new_cells.push(nc);
                } else {
                    let mut nc = c.clone();
                    if c.col > col {
                        nc.col -= 1;
                    }
                    nc.source = Some(oi);
                    old_to_new.insert(oi, new_cells.len());
                    new_cells.push(nc);
                }
            }
            new_cells.sort_by_key(|c| (c.row, c.col));
            let mut remapped = HashMap::new();
            for &oi in old_to_new.keys() {
                if let Some(ni) = new_cells.iter().position(|c| c.source == Some(oi)) {
                    remapped.insert(oi, ni);
                }
            }
            old_to_new = remapped;
            refresh_rects(&mut new_cells, &new_xs, &old.geom_in.ys);
            let plan = plan_columns(&old, new_xs, new_cells, old_to_new, &scan)?;
            let new_geom = geom_from_cells(plan.new_xs.clone(), plan.new_ys.clone(), &plan.new_cells, old.geom_in.kind);
            let (new_h, new_v) = delete_col_edges(&old.edges_h, &old.edges_v, old.rows, cols, col);
            let dy = plan.total_dy;
            let old_bottom = old.geom_in.rect[3];
            let shift = check_shift(&old, old_bottom, dy, "There isn't enough room below the table to delete the column.")?;
            let shifted_below = shift.as_ref().map_or(0.0, |s| s.dy);
            let extra = shift.as_ref().map(|s| s.allowed.clone()).unwrap_or_default();
            let annot_moves = annot_column_change(&old, &plan.kept_cell, &plan.old_to_new, dy, shifted_below)?;
            let pt = apply_rebuild(
                d,
                page,
                &old,
                RebuildSpec {
                    remove_runs: plan.remove_runs,
                    run_deltas: plan.run_deltas,
                    emit_cells: plan.emit_cells,
                    annot_moves,
                    shift,
                    new_geom,
                    new_cells: plan.new_cells,
                    new_h,
                    new_v,
                    dy,
                    page_err: "There isn't enough room on the page to delete the column.",
                },
            )?;
            let area = table_area(old.geom_in.rect, Some(pt.geom.rect), border, pt.shifted_below, &extra, old.page_h);
            Ok((Some(pt), super::text::Setting::default(), Some(area)))
        }
    }
}

/// Apply a structural change (add/delete row, add/delete column, delete table) atomically.
/// Returns `Ok((None, _))` for `DeleteTable`, `Ok((Some(updated), _))` otherwise.
pub fn edit_table(
    d: &mut EditDoc,
    page: usize,
    table: &TableGeomIn,
    change: TableChange,
) -> Result<(Option<PageTable>, super::text::Setting)> {
    let before = d.clone();
    let (pt, setting, area) = match edit_table_do(d, page, table, change) {
        Ok(v) => v,
        Err(e) => {
            *d = before;
            return Err(e);
        }
    };
    if let Some(area) = area
        && let Err(e) = verify_edit(&before, d, page, area)
    {
        *d = before;
        return Err(e);
    }
    Ok((pt, setting))
}
