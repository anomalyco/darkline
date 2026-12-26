//! Reusable annotation tool palette: named sets of ready-made tools holding the properties a
//! markup takes when placed, or a normalized shape to copy exactly.

use super::annots::{LineEnding, Markup, Shape};
use super::fonts::FontSpec;
use reader_core::measure::{AnnotStatus, MeasureData, MeasureKind, Scale, Unit};
use serde::{Deserialize, Serialize};

/// Annotation palette colours, indexed by `PaletteTool::color_index`.
const PALETTE: [[f64; 3]; 6] = [
    [0.98, 0.80, 0.18],
    [0.24, 0.68, 0.36],
    [0.18, 0.49, 0.85],
    [0.56, 0.34, 0.82],
    [0.85, 0.22, 0.23],
    [0.12, 0.13, 0.15],
];

/// Largest palette or set JSON accepted from untrusted input (4 MiB).
pub const MAX_PALETTE_JSON_BYTES: usize = 4 << 20;
const MAX_SETS: usize = 128;
const MAX_TOOLS_PER_SET: usize = 512;
const MAX_TOTAL_TOOLS: usize = 2048;
const MAX_STR_LEN: usize = 4096;
const MAX_VERTICES: usize = 10_000;
const MAX_COORD: f64 = 14_400.0;
const MAX_WIDTH: f64 = 72.0;
const MAX_FONT_SIZE: f64 = 500.0;
const MAX_DEPTH: f64 = 1_000_000.0;
const MAX_PRESSURE: f64 = 10.0;

fn default_version() -> u32 {
    1
}

fn default_width() -> f64 {
    2.0
}

fn default_opacity() -> f64 {
    1.0
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Default, Serialize, Deserialize)]
pub enum PaletteMode {
    #[default]
    Properties,
    Drawing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PaletteKind {
    MeasureLength,
    MeasurePerimeter,
    MeasureArea,
    MeasureCount,
    Highlight,
    Underline,
    StrikeOut,
    Note,
    TextBox,
    Ink,
    Rect,
    Ellipse,
    Arrow,
    Line,
    Stamp,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PaletteTool {
    pub id: String,
    pub name: String,
    pub kind: PaletteKind,
    #[serde(default)]
    pub mode: PaletteMode,
    pub color: [f64; 3],
    #[serde(default)]
    pub color_index: Option<usize>,
    #[serde(default)]
    pub fill_color: Option<[f64; 3]>,
    #[serde(default = "default_width")]
    pub width: f64,
    #[serde(default = "default_opacity")]
    pub opacity: f64,
    #[serde(default)]
    pub subject: Option<String>,
    #[serde(default)]
    pub label: Option<String>,
    #[serde(default)]
    pub contents: Option<String>,
    #[serde(default)]
    pub unit: Option<Unit>,
    #[serde(default)]
    pub depth: Option<f64>,
    #[serde(default)]
    pub font_size: Option<f64>,
    /// Normalized vector geometry centered around (0, 0) in page points for Drawing (exact copy) mode.
    #[serde(default)]
    pub geometry: Option<Shape>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolSet {
    pub id: String,
    pub name: String,
    #[serde(default)]
    pub collapsed: bool,
    pub tools: Vec<PaletteTool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolPalette {
    #[serde(default = "default_version")]
    pub version: u32,
    pub sets: Vec<ToolSet>,
}

fn starter_tool(
    id: &str,
    name: &str,
    kind: PaletteKind,
    color_index: usize,
    subject: &str,
) -> PaletteTool {
    PaletteTool {
        id: id.to_string(),
        name: name.to_string(),
        kind,
        mode: PaletteMode::Properties,
        color: PALETTE[color_index],
        color_index: Some(color_index),
        fill_color: None,
        width: default_width(),
        opacity: default_opacity(),
        subject: Some(subject.to_string()),
        label: None,
        contents: None,
        unit: None,
        depth: None,
        font_size: None,
        geometry: None,
    }
}

pub fn starter_palette() -> ToolPalette {
    ToolPalette {
        version: default_version(),
        sets: vec![ToolSet {
            id: "starter-review".to_string(),
            name: "Review & takeoff".to_string(),
            collapsed: false,
            tools: vec![
                starter_tool(
                    "starter-wall-length",
                    "Wall length",
                    PaletteKind::MeasureLength,
                    2,
                    "Wall",
                ),
                starter_tool(
                    "starter-room-area",
                    "Room area",
                    PaletteKind::MeasureArea,
                    1,
                    "Room",
                ),
                starter_tool(
                    "starter-door-count",
                    "Door count",
                    PaletteKind::MeasureCount,
                    3,
                    "Door",
                ),
                starter_tool(
                    "starter-issue-note",
                    "Issue note",
                    PaletteKind::Note,
                    0,
                    "Issue",
                ),
                starter_tool(
                    "starter-revision-box",
                    "Revision box",
                    PaletteKind::Rect,
                    4,
                    "Revision",
                ),
                starter_tool(
                    "starter-callout-arrow",
                    "Callout arrow",
                    PaletteKind::Arrow,
                    4,
                    "Callout",
                ),
            ],
        }],
    }
}

fn check_str(s: &str, what: &str) -> std::result::Result<(), String> {
    if s.len() > MAX_STR_LEN {
        return Err(format!("{what} is too long"));
    }
    Ok(())
}

fn check_opt_str(s: Option<&str>, what: &str) -> std::result::Result<(), String> {
    if let Some(s) = s {
        check_str(s, what)?;
    }
    Ok(())
}

fn check_rgb(c: [f64; 3], what: &str) -> std::result::Result<(), String> {
    if c.iter().any(|v| !v.is_finite() || !(0.0..=1.0).contains(v)) {
        return Err(format!("{what} colour must be finite and in 0..=1"));
    }
    Ok(())
}

fn check_coord(v: f64, what: &str) -> std::result::Result<(), String> {
    if !v.is_finite() || v.abs() > MAX_COORD {
        return Err(format!("{what} coordinate is out of range"));
    }
    Ok(())
}

fn count_vertices(count: &mut usize, add: usize) -> std::result::Result<(), String> {
    *count = count
        .checked_add(add)
        .filter(|n| *n <= MAX_VERTICES)
        .ok_or_else(|| "geometry has too many points".to_string())?;
    Ok(())
}

fn check_point(p: [f64; 2], what: &str) -> std::result::Result<(), String> {
    check_coord(p[0], what)?;
    check_coord(p[1], what)
}

fn check_rect(r: [f64; 4], what: &str) -> std::result::Result<(), String> {
    check_coord(r[0], what)?;
    check_coord(r[1], what)?;
    check_coord(r[2], what)?;
    check_coord(r[3], what)
}

fn check_shape(shape: &Shape) -> std::result::Result<(), String> {
    let mut count = 0usize;
    match shape {
        Shape::Highlight(lines) | Shape::Underline(lines) | Shape::StrikeOut(lines) | Shape::Squiggly(lines) => {
            let n = lines.len().checked_mul(4).ok_or_else(|| "geometry has too many points".to_string())?;
            count_vertices(&mut count, n)?;
            for r in lines {
                check_rect(*r, "mark")?;
            }
        }
        Shape::Note(at) => check_point(*at, "note")?,
        Shape::Ink(strokes) => {
            for stroke in strokes {
                count_vertices(&mut count, stroke.len().max(1))?;
                for p in stroke {
                    check_point(*p, "ink")?;
                }
            }
        }
        Shape::Square(r) | Shape::Circle(r) | Shape::Caret(r) => {
            count_vertices(&mut count, 4)?;
            check_rect(*r, "shape")?;
        }
        Shape::Arrow(a, b) => {
            check_point(*a, "arrow")?;
            check_point(*b, "arrow")?;
        }
        Shape::Line { from, to, .. } => {
            check_point(*from, "line")?;
            check_point(*to, "line")?;
        }
        Shape::Polygon(pts) | Shape::PolyLine(pts) => {
            count_vertices(&mut count, pts.len())?;
            for p in pts {
                check_point(*p, "polygon")?;
            }
        }
        Shape::PressureInk(strokes) => {
            for stroke in strokes {
                count_vertices(&mut count, stroke.len().max(1))?;
                for p in stroke {
                    check_point([p[0], p[1]], "ink")?;
                    if !p[2].is_finite() || !(0.0..=MAX_PRESSURE).contains(&p[2]) {
                        return Err("pressure must be finite and in 0..=10".to_string());
                    }
                }
            }
        }
        Shape::FreeText { rect, size, border_color, fill_color, font, .. } => {
            check_rect(*rect, "text box")?;
            if !size.is_finite() || !(1.0..=MAX_FONT_SIZE).contains(size) {
                return Err(format!("font size must be finite and in 1..={MAX_FONT_SIZE}"));
            }
            if let Some(c) = border_color {
                check_rgb(*c, "text box border")?;
            }
            if let Some(c) = fill_color {
                check_rgb(*c, "text box fill")?;
            }
            match font {
                Some(FontSpec::Embedded { .. }) => {
                    return Err("embedded fonts are not allowed in a tool palette".to_string());
                }
                Some(FontSpec::System(name)) => check_str(name, "font family")?,
                _ => {}
            }
        }
    }
    Ok(())
}

fn validate_tool(tool: &PaletteTool, seen_tools: &mut std::collections::HashSet<String>) -> std::result::Result<(), String> {
    if tool.id.trim().is_empty() {
        return Err("tool id cannot be empty".to_string());
    }
    check_str(&tool.id, "tool id")?;
    if !seen_tools.insert(tool.id.clone()) {
        return Err(format!("duplicate tool id `{}`", tool.id));
    }
    if tool.name.trim().is_empty() {
        return Err("tool name cannot be empty".to_string());
    }
    check_str(&tool.name, "tool name")?;
    check_opt_str(tool.subject.as_deref(), "tool subject")?;
    check_opt_str(tool.label.as_deref(), "tool label")?;
    check_opt_str(tool.contents.as_deref(), "tool contents")?;
    check_rgb(tool.color, "tool")?;
    if let Some(i) = tool.color_index
        && i >= PALETTE.len()
    {
        return Err(format!("colour index {i} is out of range"));
    }
    if let Some(c) = tool.fill_color {
        check_rgb(c, "tool fill")?;
    }
    if !tool.width.is_finite() || !(0.0..=MAX_WIDTH).contains(&tool.width) {
        return Err(format!("tool width must be finite and in 0..={MAX_WIDTH}"));
    }
    if !tool.opacity.is_finite() || !(0.0..=1.0).contains(&tool.opacity) {
        return Err("tool opacity must be finite and in 0..=1".to_string());
    }
    if let Some(depth) = tool.depth
        && (!depth.is_finite() || !(0.0..=MAX_DEPTH).contains(&depth))
    {
        return Err(format!("tool depth must be finite and in 0..={MAX_DEPTH}"));
    }
    if let Some(size) = tool.font_size
        && (!size.is_finite() || !(1.0..=MAX_FONT_SIZE).contains(&size))
    {
        return Err(format!("tool font size must be finite and in 1..={MAX_FONT_SIZE}"));
    }
    if let Some(shape) = &tool.geometry {
        check_shape(shape)?;
    }
    Ok(())
}

fn validate_set(set: &ToolSet, seen_tools: &mut std::collections::HashSet<String>) -> std::result::Result<(), String> {
    if set.id.trim().is_empty() {
        return Err("tool set id cannot be empty".to_string());
    }
    check_str(&set.id, "tool set id")?;
    if set.name.trim().is_empty() {
        return Err("tool set name cannot be empty".to_string());
    }
    check_str(&set.name, "tool set name")?;
    if set.tools.len() > MAX_TOOLS_PER_SET {
        return Err(format!("tool set has more than {MAX_TOOLS_PER_SET} tools"));
    }
    for tool in &set.tools {
        validate_tool(tool, seen_tools)?;
    }
    Ok(())
}

impl ToolPalette {
    fn validate(&self) -> std::result::Result<(), String> {
        if self.version != 1 {
            return Err(format!("unsupported tool palette version {}", self.version));
        }
        if self.sets.len() > MAX_SETS {
            return Err(format!("tool palette has more than {MAX_SETS} sets"));
        }
        let mut seen_sets = std::collections::HashSet::new();
        let mut seen_tools = std::collections::HashSet::new();
        let mut total = 0usize;
        for set in &self.sets {
            validate_set(set, &mut seen_tools)?;
            if !seen_sets.insert(set.id.clone()) {
                return Err(format!("duplicate tool set id `{}`", set.id));
            }
            total = total
                .checked_add(set.tools.len())
                .filter(|n| *n <= MAX_TOTAL_TOOLS)
                .ok_or_else(|| format!("tool palette has more than {MAX_TOTAL_TOOLS} tools"))?;
        }
        Ok(())
    }

    pub fn from_json(s: &str) -> std::result::Result<Self, String> {
        if s.len() > MAX_PALETTE_JSON_BYTES {
            return Err("tool palette JSON is too large".to_string());
        }
        let palette: Self =
            serde_json::from_str(s).map_err(|e| format!("invalid tool palette JSON: {e}"))?;
        palette.validate()?;
        Ok(palette)
    }

    pub fn to_json(&self) -> std::result::Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn load_or_default(raw: Option<&str>) -> Self {
        raw.and_then(|s| Self::from_json(s).ok())
            .unwrap_or_else(starter_palette)
    }

    pub fn add_set(&mut self, name: String) -> &mut ToolSet {
        let id = super::annots::stamp().0;
        self.sets.push(ToolSet {
            id,
            name,
            collapsed: false,
            tools: Vec::new(),
        });
        let index = self.sets.len() - 1;
        &mut self.sets[index]
    }

    pub fn remove_set(&mut self, id: &str) -> bool {
        let Some(index) = self.sets.iter().position(|s| s.id == id) else {
            return false;
        };
        self.sets.remove(index);
        true
    }

    pub fn rename_set(&mut self, id: &str, name: String) -> bool {
        let Some(set) = self.sets.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        set.name = name;
        true
    }

    pub fn move_set(&mut self, id: &str, up: bool) -> bool {
        let Some(index) = self.sets.iter().position(|s| s.id == id) else {
            return false;
        };
        let target = if up {
            let Some(prev) = index.checked_sub(1) else {
                return false;
            };
            prev
        } else {
            let next = index + 1;
            if next >= self.sets.len() {
                return false;
            }
            next
        };
        self.sets.swap(index, target);
        true
    }

    pub fn toggle_set(&mut self, id: &str) -> bool {
        let Some(set) = self.sets.iter_mut().find(|s| s.id == id) else {
            return false;
        };
        set.collapsed = !set.collapsed;
        true
    }

    pub fn add_tool(&mut self, set_id: &str, tool: PaletteTool) -> bool {
        let Some(set) = self.sets.iter_mut().find(|s| s.id == set_id) else {
            return false;
        };
        set.tools.push(tool);
        true
    }

    pub fn remove_tool(&mut self, set_id: &str, tool_id: &str) -> bool {
        let Some(set) = self.sets.iter_mut().find(|s| s.id == set_id) else {
            return false;
        };
        let Some(index) = set.tools.iter().position(|t| t.id == tool_id) else {
            return false;
        };
        set.tools.remove(index);
        true
    }

    pub fn rename_tool(&mut self, set_id: &str, tool_id: &str, name: String) -> bool {
        let Some(set) = self.sets.iter_mut().find(|s| s.id == set_id) else {
            return false;
        };
        let Some(tool) = set.tools.iter_mut().find(|t| t.id == tool_id) else {
            return false;
        };
        tool.name = name;
        true
    }

    pub fn toggle_tool_mode(&mut self, set_id: &str, tool_id: &str) -> bool {
        let Some(set) = self.sets.iter_mut().find(|s| s.id == set_id) else {
            return false;
        };
        let Some(tool) = set.tools.iter_mut().find(|t| t.id == tool_id) else {
            return false;
        };
        tool.mode = match tool.mode {
            PaletteMode::Properties => PaletteMode::Drawing,
            PaletteMode::Drawing => PaletteMode::Properties,
        };
        true
    }

    pub fn duplicate_tool(&mut self, set_id: &str, tool_id: &str) -> Option<String> {
        let set = self.sets.iter_mut().find(|s| s.id == set_id)?;
        let index = set.tools.iter().position(|t| t.id == tool_id)?;
        let mut copy = set.tools[index].clone();
        copy.id = super::annots::stamp().0;
        let id = copy.id.clone();
        set.tools.insert(index + 1, copy);
        Some(id)
    }

    pub fn find_tool(&self, set_id: &str, tool_id: &str) -> Option<&PaletteTool> {
        self.sets
            .iter()
            .find(|s| s.id == set_id)?
            .tools
            .iter()
            .find(|t| t.id == tool_id)
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ExportedSet {
    pub format: String,
    pub version: u32,
    pub set: ToolSet,
}

pub fn export_set_json(set: &ToolSet) -> std::result::Result<String, String> {
    let exported = ExportedSet {
        format: "reader.tool-set".to_string(),
        version: 1,
        set: set.clone(),
    };
    serde_json::to_string_pretty(&exported).map_err(|e| e.to_string())
}

pub fn import_set_json(s: &str) -> std::result::Result<ToolSet, String> {
    if s.len() > MAX_PALETTE_JSON_BYTES {
        return Err("tool set JSON is too large".to_string());
    }
    let mut exported: ExportedSet =
        serde_json::from_str(s).map_err(|e| format!("invalid tool set JSON: {e}"))?;
    if exported.format != "reader.tool-set" {
        return Err(format!("unexpected tool set format `{}`", exported.format));
    }
    if exported.version != 1 {
        return Err(format!("unsupported tool set version {}", exported.version));
    }
    let mut seen_tools = std::collections::HashSet::new();
    validate_set(&exported.set, &mut seen_tools)
        .map_err(|e| format!("invalid tool set JSON: {e}"))?;
    exported.set.id = super::annots::stamp().0;
    for tool in &mut exported.set.tools {
        tool.id = super::annots::stamp().0;
    }
    Ok(exported.set)
}

fn kind_from_shape(shape: &Shape) -> PaletteKind {
    match shape {
        Shape::Highlight(_) => PaletteKind::Highlight,
        Shape::Underline(_) | Shape::Squiggly(_) => PaletteKind::Underline,
        Shape::StrikeOut(_) => PaletteKind::StrikeOut,
        Shape::Note(_) | Shape::Caret(_) => PaletteKind::Note,
        Shape::FreeText { .. } => PaletteKind::TextBox,
        Shape::Ink(_) | Shape::PressureInk(_) => PaletteKind::Ink,
        Shape::Square(_) => PaletteKind::Rect,
        Shape::Circle(_) => PaletteKind::Ellipse,
        Shape::Arrow(..) => PaletteKind::Arrow,
        Shape::Line { .. } => PaletteKind::Line,
        Shape::Polygon(points) => {
            if points.len() == 4 {
                PaletteKind::Rect
            } else {
                PaletteKind::Ink
            }
        }
        Shape::PolyLine(points) => {
            if points.len() == 2 {
                PaletteKind::Line
            } else {
                PaletteKind::Ink
            }
        }
    }
}

fn default_tool_name(kind: &PaletteKind) -> &'static str {
    match kind {
        PaletteKind::MeasureLength => "Length",
        PaletteKind::MeasurePerimeter => "Perimeter",
        PaletteKind::MeasureArea => "Area",
        PaletteKind::MeasureCount => "Count",
        PaletteKind::Highlight => "Highlight",
        PaletteKind::Underline => "Underline",
        PaletteKind::StrikeOut => "Strike-out",
        PaletteKind::Note => "Note",
        PaletteKind::TextBox => "Text box",
        PaletteKind::Ink => "Ink",
        PaletteKind::Rect => "Rectangle",
        PaletteKind::Ellipse => "Ellipse",
        PaletteKind::Arrow => "Arrow",
        PaletteKind::Line => "Line",
        PaletteKind::Stamp => "Stamp",
    }
}

fn shape_center(shape: &Shape) -> Option<[f64; 2]> {
    let mut lo = [f64::INFINITY; 2];
    let mut hi = [f64::NEG_INFINITY; 2];
    let mut add = |p: [f64; 2]| {
        lo[0] = lo[0].min(p[0]);
        lo[1] = lo[1].min(p[1]);
        hi[0] = hi[0].max(p[0]);
        hi[1] = hi[1].max(p[1]);
    };
    match shape {
        Shape::Highlight(lines)
        | Shape::Underline(lines)
        | Shape::StrikeOut(lines)
        | Shape::Squiggly(lines) => {
            for r in lines {
                add([r[0], r[1]]);
                add([r[2], r[3]]);
            }
        }
        Shape::Note(at) => {
            add(*at);
            add([at[0] + super::annots::NOTE, at[1] + super::annots::NOTE]);
        }
        Shape::Ink(strokes) => {
            for point in strokes.iter().flatten() {
                add(*point);
            }
        }
        Shape::PressureInk(strokes) => {
            for point in strokes.iter().flatten() {
                add([point[0], point[1]]);
            }
        }
        Shape::Square(r) | Shape::Circle(r) | Shape::Caret(r) => {
            add([r[0], r[1]]);
            add([r[2], r[3]]);
        }
        Shape::FreeText { rect, .. } => {
            add([rect[0], rect[1]]);
            add([rect[2], rect[3]]);
        }
        Shape::Arrow(a, b) => {
            add(*a);
            add(*b);
        }
        Shape::Line { from, to, .. } => {
            add(*from);
            add(*to);
        }
        Shape::Polygon(points) | Shape::PolyLine(points) => {
            for point in points {
                add(*point);
            }
        }
    }
    if !lo[0].is_finite() || !lo[1].is_finite() || !hi[0].is_finite() || !hi[1].is_finite() {
        return None;
    }
    Some([(lo[0] + hi[0]) / 2.0, (lo[1] + hi[1]) / 2.0])
}

pub fn tool_from_markup(m: &Markup, name: Option<String>, color_index: Option<usize>) -> PaletteTool {
    let kind = match m.measure.as_ref().map(|d| d.kind) {
        Some(MeasureKind::Length) => PaletteKind::MeasureLength,
        Some(MeasureKind::Perimeter) => PaletteKind::MeasurePerimeter,
        Some(MeasureKind::Area) => PaletteKind::MeasureArea,
        Some(MeasureKind::Count) => PaletteKind::MeasureCount,
        None => kind_from_shape(&m.shape),
    };
    let geometry = shape_center(&m.shape).and_then(|c| m.shape.shifted([-c[0], -c[1]]));
    let measure = m.measure.as_ref();
    let font_size = match &m.shape {
        Shape::FreeText { size, .. } => Some(*size),
        _ => None,
    };
    PaletteTool {
        id: super::annots::stamp().0,
        name: name.unwrap_or_else(|| default_tool_name(&kind).to_string()),
        kind,
        mode: PaletteMode::Properties,
        color: m.color,
        color_index,
        fill_color: m.fill_color,
        width: m.width,
        opacity: m.opacity,
        subject: m.subject.clone(),
        label: measure.and_then(|d| d.label.clone()),
        contents: m.contents.clone(),
        unit: measure.map(|d| d.unit),
        depth: measure.and_then(|d| d.depth),
        font_size,
        geometry,
    }
}

fn default_shape(tool: &PaletteTool, at: [f64; 2]) -> Shape {
    let [x, y] = at;
    match tool.kind {
        PaletteKind::MeasureLength => Shape::Line {
            from: [x - 40.0, y],
            to: [x + 40.0, y],
            start_end: LineEnding::None,
            end_end: LineEnding::None,
        },
        PaletteKind::MeasurePerimeter => Shape::PolyLine(vec![
            [x - 40.0, y - 25.0],
            [x + 40.0, y - 25.0],
            [x + 40.0, y + 25.0],
            [x - 40.0, y + 25.0],
        ]),
        PaletteKind::MeasureArea => Shape::Polygon(vec![
            [x - 40.0, y - 25.0],
            [x + 40.0, y - 25.0],
            [x + 40.0, y + 25.0],
            [x - 40.0, y + 25.0],
        ]),
        PaletteKind::MeasureCount => Shape::Circle([x - 10.0, y - 10.0, x + 10.0, y + 10.0]),
        PaletteKind::Highlight => Shape::Highlight(vec![[x - 40.0, y - 8.0, x + 40.0, y + 8.0]]),
        PaletteKind::Underline => Shape::Underline(vec![[x - 40.0, y - 8.0, x + 40.0, y + 8.0]]),
        PaletteKind::StrikeOut => Shape::StrikeOut(vec![[x - 40.0, y - 8.0, x + 40.0, y + 8.0]]),
        PaletteKind::Note => {
            Shape::Note([x - super::annots::NOTE / 2.0, y - super::annots::NOTE / 2.0])
        }
        PaletteKind::TextBox | PaletteKind::Stamp => Shape::FreeText {
            rect: [x - 60.0, y - 16.0, x + 60.0, y + 16.0],
            size: tool.font_size.unwrap_or(12.0),
            align: None,
            border_color: None,
            fill_color: tool.fill_color,
            font: None,
            fit: false,
        },
        PaletteKind::Ink => Shape::Ink(vec![vec![
            [x - 30.0, y + 10.0],
            [x, y - 10.0],
            [x + 30.0, y + 10.0],
        ]]),
        PaletteKind::Rect => Shape::Square([x - 40.0, y - 30.0, x + 40.0, y + 30.0]),
        PaletteKind::Ellipse => Shape::Circle([x - 40.0, y - 30.0, x + 40.0, y + 30.0]),
        PaletteKind::Arrow => Shape::Arrow([x - 40.0, y], [x + 40.0, y]),
        PaletteKind::Line => Shape::Line {
            from: [x - 40.0, y],
            to: [x + 40.0, y],
            start_end: LineEnding::None,
            end_end: LineEnding::None,
        },
    }
}

fn measure_from_tool(
    tool: &PaletteTool,
    scale: Option<&Scale>,
    count_index: Option<u32>,
) -> Option<MeasureData> {
    let kind = match tool.kind {
        PaletteKind::MeasureLength => MeasureKind::Length,
        PaletteKind::MeasurePerimeter => MeasureKind::Perimeter,
        PaletteKind::MeasureArea => MeasureKind::Area,
        PaletteKind::MeasureCount => MeasureKind::Count,
        _ => return None,
    };
    let valid_scale = scale.filter(|s| s.is_valid());
    let unit = match valid_scale {
        Some(sc) => sc.unit,
        None => tool.unit.unwrap_or_default(),
    };
    let depth = match (tool.depth, tool.unit, valid_scale) {
        (Some(depth), Some(tool_unit), Some(sc)) if tool_unit != sc.unit => {
            Some(depth * tool_unit.points_per_unit() / sc.unit.points_per_unit())
        }
        (depth, _, _) => depth,
    };
    let count_index = if matches!(kind, MeasureKind::Count) {
        count_index
    } else {
        None
    };
    Some(MeasureData {
        kind,
        scale: valid_scale.cloned(),
        unit,
        depth,
        label: tool.label.clone(),
        count_index,
    })
}

pub fn markup_from_tool(
    t: &PaletteTool,
    at: [f64; 2],
    scale: Option<&Scale>,
    count_index: Option<u32>,
) -> Markup {
    let use_geometry = matches!(t.mode, PaletteMode::Drawing)
        || matches!(t.kind, PaletteKind::Stamp | PaletteKind::Note);
    let shape = if use_geometry {
        t.geometry
            .as_ref()
            .and_then(|g| g.shifted(at))
            .unwrap_or_else(|| default_shape(t, at))
    } else {
        default_shape(t, at)
    };
    let measure = measure_from_tool(t, scale, count_index);
    let contents = match &measure {
        Some(md) => Some(super::measure::label_lines(&shape, md, scale, true).join("\n")),
        None => t.contents.clone(),
    };
    Markup {
        shape,
        color: t.color,
        opacity: t.opacity,
        width: t.width,
        contents,
        fill_color: t.fill_color,
        dash: Vec::new(),
        author: None,
        subject: t.subject.clone(),
        in_reply_to: None,
        flags: None,
        ocg: None,
        open: false,
        insert_at: None,
        measure,
        status: AnnotStatus::None,
    }
}
