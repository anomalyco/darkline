//! Reusable annotation tool chest: named sets of ready-made tools holding the properties a
//! markup takes when placed, or a normalized shape to copy exactly.

use super::annots::{LineEnding, Markup, Shape};
use reader_core::measure::{AnnotStatus, MeasureData, MeasureKind, Scale, Unit};
use serde::{Deserialize, Serialize};

/// Annotation palette colours, indexed by `ChestTool::color_index`.
const PALETTE: [[f64; 3]; 6] = [
    [0.98, 0.80, 0.18],
    [0.24, 0.68, 0.36],
    [0.18, 0.49, 0.85],
    [0.56, 0.34, 0.82],
    [0.85, 0.22, 0.23],
    [0.12, 0.13, 0.15],
];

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
pub enum ChestMode {
    #[default]
    Properties,
    Drawing,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum ChestKind {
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
pub struct ChestTool {
    pub id: String,
    pub name: String,
    pub kind: ChestKind,
    #[serde(default)]
    pub mode: ChestMode,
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
    pub tools: Vec<ChestTool>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct ToolChest {
    #[serde(default = "default_version")]
    pub version: u32,
    pub sets: Vec<ToolSet>,
}

fn starter_tool(
    id: &str,
    name: &str,
    kind: ChestKind,
    color_index: usize,
    subject: &str,
) -> ChestTool {
    ChestTool {
        id: id.to_string(),
        name: name.to_string(),
        kind,
        mode: ChestMode::Properties,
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

pub fn starter_chest() -> ToolChest {
    ToolChest {
        version: default_version(),
        sets: vec![ToolSet {
            id: "starter-review".to_string(),
            name: "Review & takeoff".to_string(),
            collapsed: false,
            tools: vec![
                starter_tool(
                    "starter-wall-length",
                    "Wall length",
                    ChestKind::MeasureLength,
                    2,
                    "Wall",
                ),
                starter_tool(
                    "starter-room-area",
                    "Room area",
                    ChestKind::MeasureArea,
                    1,
                    "Room",
                ),
                starter_tool(
                    "starter-door-count",
                    "Door count",
                    ChestKind::MeasureCount,
                    3,
                    "Door",
                ),
                starter_tool(
                    "starter-issue-note",
                    "Issue note",
                    ChestKind::Note,
                    0,
                    "Issue",
                ),
                starter_tool(
                    "starter-revision-box",
                    "Revision box",
                    ChestKind::Rect,
                    4,
                    "Revision",
                ),
                starter_tool(
                    "starter-callout-arrow",
                    "Callout arrow",
                    ChestKind::Arrow,
                    4,
                    "Callout",
                ),
            ],
        }],
    }
}

impl ToolChest {
    fn validate(&self) -> std::result::Result<(), String> {
        if self.version == 0 {
            return Err("tool chest version must be non-zero".to_string());
        }
        for set in &self.sets {
            if set.id.trim().is_empty() {
                return Err("tool set id cannot be empty".to_string());
            }
            for tool in &set.tools {
                if tool.id.trim().is_empty() {
                    return Err("tool id cannot be empty".to_string());
                }
            }
        }
        Ok(())
    }

    pub fn from_json(s: &str) -> std::result::Result<Self, String> {
        let chest: Self =
            serde_json::from_str(s).map_err(|e| format!("invalid tool chest JSON: {e}"))?;
        chest.validate()?;
        Ok(chest)
    }

    pub fn to_json(&self) -> std::result::Result<String, String> {
        serde_json::to_string_pretty(self).map_err(|e| e.to_string())
    }

    pub fn load_or_default(raw: Option<&str>) -> Self {
        raw.and_then(|s| Self::from_json(s).ok())
            .unwrap_or_else(starter_chest)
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

    pub fn add_tool(&mut self, set_id: &str, tool: ChestTool) -> bool {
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
            ChestMode::Properties => ChestMode::Drawing,
            ChestMode::Drawing => ChestMode::Properties,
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

    pub fn find_tool(&self, set_id: &str, tool_id: &str) -> Option<&ChestTool> {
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
    let mut exported: ExportedSet =
        serde_json::from_str(s).map_err(|e| format!("invalid tool set JSON: {e}"))?;
    if exported.format != "reader.tool-set" {
        return Err(format!("unexpected tool set format `{}`", exported.format));
    }
    if exported.version != 1 {
        return Err(format!("unsupported tool set version {}", exported.version));
    }
    exported.set.id = super::annots::stamp().0;
    for tool in &mut exported.set.tools {
        tool.id = super::annots::stamp().0;
    }
    Ok(exported.set)
}

fn kind_from_shape(shape: &Shape) -> ChestKind {
    match shape {
        Shape::Highlight(_) => ChestKind::Highlight,
        Shape::Underline(_) | Shape::Squiggly(_) => ChestKind::Underline,
        Shape::StrikeOut(_) => ChestKind::StrikeOut,
        Shape::Note(_) | Shape::Caret(_) => ChestKind::Note,
        Shape::FreeText { .. } => ChestKind::TextBox,
        Shape::Ink(_) | Shape::PressureInk(_) => ChestKind::Ink,
        Shape::Square(_) => ChestKind::Rect,
        Shape::Circle(_) => ChestKind::Ellipse,
        Shape::Arrow(..) => ChestKind::Arrow,
        Shape::Line { .. } => ChestKind::Line,
        Shape::Polygon(points) => {
            if points.len() == 4 {
                ChestKind::Rect
            } else {
                ChestKind::Ink
            }
        }
        Shape::PolyLine(points) => {
            if points.len() == 2 {
                ChestKind::Line
            } else {
                ChestKind::Ink
            }
        }
    }
}

fn default_tool_name(kind: &ChestKind) -> &'static str {
    match kind {
        ChestKind::MeasureLength => "Length",
        ChestKind::MeasurePerimeter => "Perimeter",
        ChestKind::MeasureArea => "Area",
        ChestKind::MeasureCount => "Count",
        ChestKind::Highlight => "Highlight",
        ChestKind::Underline => "Underline",
        ChestKind::StrikeOut => "Strike-out",
        ChestKind::Note => "Note",
        ChestKind::TextBox => "Text box",
        ChestKind::Ink => "Ink",
        ChestKind::Rect => "Rectangle",
        ChestKind::Ellipse => "Ellipse",
        ChestKind::Arrow => "Arrow",
        ChestKind::Line => "Line",
        ChestKind::Stamp => "Stamp",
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

pub fn tool_from_markup(m: &Markup, name: Option<String>, color_index: Option<usize>) -> ChestTool {
    let kind = match m.measure.as_ref().map(|d| d.kind) {
        Some(MeasureKind::Length) => ChestKind::MeasureLength,
        Some(MeasureKind::Perimeter) => ChestKind::MeasurePerimeter,
        Some(MeasureKind::Area) => ChestKind::MeasureArea,
        Some(MeasureKind::Count) => ChestKind::MeasureCount,
        None => kind_from_shape(&m.shape),
    };
    let geometry = shape_center(&m.shape).and_then(|c| m.shape.shifted([-c[0], -c[1]]));
    let measure = m.measure.as_ref();
    let font_size = match &m.shape {
        Shape::FreeText { size, .. } => Some(*size),
        _ => None,
    };
    ChestTool {
        id: super::annots::stamp().0,
        name: name.unwrap_or_else(|| default_tool_name(&kind).to_string()),
        kind,
        mode: ChestMode::Properties,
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

fn default_shape(tool: &ChestTool, at: [f64; 2]) -> Shape {
    let [x, y] = at;
    match tool.kind {
        ChestKind::MeasureLength => Shape::PolyLine(vec![[x - 40.0, y], [x + 40.0, y]]),
        ChestKind::MeasurePerimeter | ChestKind::MeasureArea => Shape::Polygon(vec![
            [x - 40.0, y - 25.0],
            [x + 40.0, y - 25.0],
            [x + 40.0, y + 25.0],
            [x - 40.0, y + 25.0],
        ]),
        ChestKind::MeasureCount => Shape::Circle([x - 10.0, y - 10.0, x + 10.0, y + 10.0]),
        ChestKind::Highlight => Shape::Highlight(vec![[x - 40.0, y - 8.0, x + 40.0, y + 8.0]]),
        ChestKind::Underline => Shape::Underline(vec![[x - 40.0, y - 8.0, x + 40.0, y + 8.0]]),
        ChestKind::StrikeOut => Shape::StrikeOut(vec![[x - 40.0, y - 8.0, x + 40.0, y + 8.0]]),
        ChestKind::Note => {
            Shape::Note([x - super::annots::NOTE / 2.0, y - super::annots::NOTE / 2.0])
        }
        ChestKind::TextBox | ChestKind::Stamp => Shape::FreeText {
            rect: [x - 60.0, y - 16.0, x + 60.0, y + 16.0],
            size: tool.font_size.unwrap_or(12.0),
            align: None,
            border_color: None,
            fill_color: tool.fill_color,
            font: None,
            fit: false,
        },
        ChestKind::Ink => Shape::Ink(vec![vec![
            [x - 30.0, y + 10.0],
            [x, y - 10.0],
            [x + 30.0, y + 10.0],
        ]]),
        ChestKind::Rect => Shape::Square([x - 40.0, y - 30.0, x + 40.0, y + 30.0]),
        ChestKind::Ellipse => Shape::Circle([x - 40.0, y - 30.0, x + 40.0, y + 30.0]),
        ChestKind::Arrow => Shape::Arrow([x - 40.0, y], [x + 40.0, y]),
        ChestKind::Line => Shape::Line {
            from: [x - 40.0, y],
            to: [x + 40.0, y],
            start_end: LineEnding::None,
            end_end: LineEnding::None,
        },
    }
}

fn measure_from_tool(
    tool: &ChestTool,
    scale: Option<&Scale>,
    count_index: Option<u32>,
) -> Option<MeasureData> {
    let kind = match tool.kind {
        ChestKind::MeasureLength => MeasureKind::Length,
        ChestKind::MeasurePerimeter => MeasureKind::Perimeter,
        ChestKind::MeasureArea => MeasureKind::Area,
        ChestKind::MeasureCount => MeasureKind::Count,
        _ => return None,
    };
    let unit = tool
        .unit
        .or_else(|| scale.map(|s| s.unit))
        .unwrap_or_default();
    let count_index = if matches!(kind, MeasureKind::Count) {
        count_index
    } else {
        None
    };
    Some(MeasureData {
        kind,
        scale: scale.cloned(),
        unit,
        depth: tool.depth,
        label: tool.label.clone(),
        count_index,
    })
}

pub fn markup_from_tool(
    t: &ChestTool,
    at: [f64; 2],
    scale: Option<&Scale>,
    count_index: Option<u32>,
) -> Markup {
    let use_geometry = matches!(t.mode, ChestMode::Drawing)
        || matches!(t.kind, ChestKind::Stamp | ChestKind::Note);
    let shape = if use_geometry {
        t.geometry
            .as_ref()
            .and_then(|g| g.shifted(at))
            .unwrap_or_else(|| default_shape(t, at))
    } else {
        default_shape(t, at)
    };
    let measure = measure_from_tool(t, scale, count_index);
    Markup {
        shape,
        color: t.color,
        opacity: t.opacity,
        width: t.width,
        contents: t.contents.clone(),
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
