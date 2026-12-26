//! The tool palette, through the real desktop app on Rune's headless Runtime: the Saved tools tab
//! hidden by default and toggled on and off, sets created, renamed, moved up and down and
//! deleted in the sidebar panel, markups saved as tools through the panel's Save selection (their
//! geometry normalized around the origin), tools renamed, duplicated and removed from their tile
//! menu, a tool's Properties and Drawing modes switched from its menu, a tool activated and an
//! exact copy placed from the palette on the page, a set exported and imported as JSON, the whole
//! palette written to JSON and read back, malformed JSON refused without touching the live
//! palette, and document Undo and Redo of saved and placed markups leaving the palette intact.
//! After every step the app's tab, panel, palette sets, every tool's properties and mode, placing
//! state, active tool, the page's markups and history are checked against the model.
//!
//! --plant-bug drops a tool on the JSON roundtrips (importing a set and reloading the palette). By
//! --bug-name, `tool-palette-tab-visible-by-default`: the tab loads enabled;
//! `tool-palette-mode-not-toggled`: picking a tool's mode switch leaves its mode as it was.

use super::{Desktop, FRAME, Pdf, Rt, settle, stream};
use crate::common;
use reader_core::measure::{MeasureData, MeasureKind, Scale, Unit};
use reader_desktop::config;
use reader_desktop::edit::{self, markup};
use reader_desktop::own_menu;
use reader_desktop::rune::{Color, PointerButton, TextEdit, Tx};
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::tool_palette::{
    PaletteKind, PaletteMode, PaletteTool, ToolPalette, ToolSet, export_set_json, import_set_json,
    markup_from_tool, starter_palette, tool_from_markup,
};
use reader_ops::edit::{Op, OpResult};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-tool-palette";
const BUG: &str = "tool-palette-roundtrip-drops-tools";
const BUG_TAB: &str = "tool-palette-tab-visible-by-default";
const BUG_MODE: &str = "tool-palette-mode-not-toggled";
const NAME: &str = "palette.pdf";
const SET_NAMES: [&str; 4] = ["Site takeoff", "Second set", "Third set", "Zone takeoff"];
const TOOL_NAMES: [&str; 4] = ["Renamed tool", "Corner check", "Floor measure", "Wall line"];
/// Where the exact copy is placed on the page.
const AT: [f64; 2] = [300.0, 400.0];
const MAX_STEPS: usize = 18;

/// Malformed set JSON: each must be refused by `import_set_json`.
const BAD_IMPORT: &[&str] = &[
    "",
    "{",
    "{}",
    "[]",
    "null",
    r#"{"version":1,"sets":[]}"#,
    r#"{"format":"reader.other","version":1,"set":{"id":"s","name":"S","tools":[]}}"#,
    r#"{"format":"reader.tool-set","version":2,"set":{"id":"s","name":"S","tools":[]}}"#,
    r#"{"format":"reader.tool-set","version":0,"set":{"id":"s","name":"S","tools":[]}}"#,
    r#"{"format":"reader.tool-set","version":1}"#,
    r#"{"format":"reader.tool-set","version":1,"set":{"id":"s","tools":[]}}"#,
    r#"{"format":"reader.tool-set","version":1,"set":{"id":"s","name":"S","tools":"nope"}}"#,
    r#"{"format":"reader.tool-set","version":"1","set":{"id":"s","name":"S","tools":[]}}"#,
    r#"{"format":"reader.tool-set","version":1,"set":{"id":"s","name":"S","tools":[{"id":"t","name":"T","kind":"NoSuchKind","color":[1,0,0]}]}}"#,
    r#"{"format":"reader.tool-set","version":1,"set":{"id":"s","name":"S","tools":[{"id":"t","name":"T","kind":"Rect","mode":"NoSuchMode","color":[1,0,0]}]}}"#,
    r#"{"format":"reader.tool-set","version":1,"set":{"id":"s","name":"S","tools":[{"id":"t","name":"T","kind":"Rect","color":[1,0]}]}}"#,
    r#"{"format":"reader.tool-set","version":1,"set":{"id":"s","name":"S","tools":[{"id":"t","name":"T","kind":"Rect","color":[1,NaN,0]}]}}"#,
];

/// Malformed palette JSON: each must be refused by `ToolPalette::from_json`.
const BAD_PALETTE: &[&str] = &[
    "",
    r#"{"sets":["#,
    "{}",
    "[]",
    "null",
    r#"{"format":"reader.tool-set","version":1,"set":{"id":"s","name":"S","tools":[]}}"#,
    r#"{"version":1,"sets":"nope"}"#,
    r#"{"version":0,"sets":[]}"#,
    r#"{"version":2,"sets":[]}"#,
    r#"{"version":1,"sets":[{"id":"s","name":"S","tools":[]},{"id":"s","name":"S2","tools":[]}]}"#,
    r#"{"version":1,"sets":[{"id":"s","name":"S","tools":[{"id":"t","name":"T","kind":"Rect","color":[1e308,0,0]}]}]}"#,
    r#"{"version":1,"sets":[{"id":"s","name":"S","tools":[{"id":"t","name":"T","kind":"Rect","color":[1,0,0],"color_index":99}]}]}"#,
    r#"{"version":1,"sets":[{"id":"","name":"S","tools":[]}]}"#,
    r#"{"version":1,"sets":[{"id":"s","name":"S","tools":[{"id":"","name":"T","kind":"Rect","color":[1,0,0]}]}]}"#,
    r#"{"version":1,"sets":[{"id":"s","name":"S","tools":[{"id":"t","name":"T","kind":"Rect","color":[1,0]}]}]}"#,
    r#"{"version":1,"sets":[{"id":"s","name":"S","tools":[{"id":"t","name":"T","kind":"NoSuchKind","color":[1,0,0]}]}]}"#,
    r#"{"version":1,"sets":[{"id":"s","name":"S","tools":[{"id":"t","name":"T","kind":"Rect","mode":"NoSuchMode","color":[1,0,0]}]}]}"#,
    r#"{"version":1,"sets":[{"id":"s","tools":[]}]}"#,
    r#"{"version":1,"sets":[{"id":"s","name":"S","tools":[{"id":"t","name":"T","color":[1,0,0]}]}]}"#,
    r#"{"version":1,"sets":[{"id":"s","name":"S","tools":[{"id":"t","name":"T","kind":"Rect","color":[1,NaN,0]}]}]}"#,
];

fn fixture() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    p.str(
        3,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>",
    );
    p.str(4, stream("BT /F1 16 Tf 40 740 Td (Saved tools fixture) Tj ET", ""));
    p.str(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    p.finish()
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-4
}

fn same_color(a: [f64; 3], b: [f64; 3]) -> bool {
    near(a[0], b[0]) && near(a[1], b[1]) && near(a[2], b[2])
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) enum Action {
    CheckDefault,
    ToggleOn,
    ToggleOff,
    NewSet { name_idx: u8 },
    RenameSet { set: usize, name_idx: u8 },
    MoveSetUp { set: usize },
    MoveSetDown { set: usize },
    DeleteSet { set: usize },
    SavePick { kind: u8 },
    ActivateTool { set: usize, tool: usize },
    ToggleMode { set: usize, tool: usize },
    RenameTool { set: usize, tool: usize, name_idx: u8 },
    DuplicateTool { set: usize, tool: usize },
    RemoveTool { set: usize, tool: usize },
    Place,
    Undo,
    Redo,
    ExportImport { set: usize },
    ReloadPalette,
    RejectMalformedJson,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct ToolM {
    mid: u64,
    /// `None`: the tool was saved from a selection and its default name depends on the locale;
    /// any non-empty name is accepted. `Some`: the exact name expected.
    name: Option<String>,
    /// The tool's fields with `id` and `name` cleared.
    tool: PaletteTool,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
struct SetM {
    mid: u64,
    name: String,
    collapsed: bool,
    tools: Vec<ToolM>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Model {
    step: usize,
    enabled: bool,
    sets: Vec<SetM>,
    next_mid: u64,
    active_tool: Option<(u64, u64)>,
    placing: Option<u64>,
    doc: Vec<Markup>,
    undo: Vec<Vec<Markup>>,
    redo: Vec<Vec<Markup>>,
}

impl Model {
    fn seeded() -> Self {
        let starter = starter_palette();
        let mut next_mid = 1u64;
        let mut sets = Vec::new();
        for set in starter.sets {
            let set_mid = next_mid;
            next_mid += 1;
            let mut tools = Vec::new();
            for mut tool in set.tools {
                let mid = next_mid;
                next_mid += 1;
                let name = Some(tool.name.clone());
                tool.id.clear();
                tool.name.clear();
                tools.push(ToolM { mid, name, tool });
            }
            sets.push(SetM {
                mid: set_mid,
                name: set.name,
                collapsed: set.collapsed,
                tools,
            });
        }
        Model {
            step: 0,
            enabled: false,
            sets,
            next_mid,
            active_tool: None,
            placing: None,
            doc: Vec::new(),
            undo: Vec::new(),
            redo: Vec::new(),
        }
    }

    fn new_mid(&mut self) -> u64 {
        let id = self.next_mid;
        self.next_mid += 1;
        id
    }

    fn set_index(&self, mid: u64) -> Option<usize> {
        self.sets.iter().position(|s| s.mid == mid)
    }

    fn tool_pos(&self, mid: u64) -> Option<(usize, usize)> {
        for (si, set) in self.sets.iter().enumerate() {
            if let Some(ti) = set.tools.iter().position(|t| t.mid == mid) {
                return Some((si, ti));
            }
        }
        None
    }

    fn edit_doc(&mut self, markup: Markup) {
        self.undo.push(self.doc.clone());
        self.redo.clear();
        self.doc.push(markup);
    }

    fn undo_doc(&mut self) {
        if self.undo.is_empty() {
            return;
        }
        let before = self.undo.pop().expect("undo stack checked");
        let now = std::mem::replace(&mut self.doc, before);
        self.redo.push(now);
    }

    fn redo_doc(&mut self) {
        if self.redo.is_empty() {
            return;
        }
        let after = self.redo.pop().expect("redo stack checked");
        let now = std::mem::replace(&mut self.doc, after);
        self.undo.push(now);
    }
}

fn rect_markup() -> Markup {
    Markup {
        shape: Shape::Square([100.0, 200.0, 300.0, 400.0]),
        color: [0.95, 0.3, 0.25],
        opacity: 0.8,
        width: 3.0,
        contents: Some("Check opening".into()),
        fill_color: Some([0.1, 0.5, 0.9]),
        subject: Some("Revision".into()),
        ..Default::default()
    }
}

fn measure_markup() -> Markup {
    Markup {
        shape: Shape::Polygon(vec![
            [70.0, 90.0],
            [270.0, 90.0],
            [270.0, 190.0],
            [70.0, 190.0],
        ]),
        color: [0.2, 0.6, 0.3],
        opacity: 0.9,
        width: 1.5,
        contents: Some("Floor area".into()),
        fill_color: Some([0.8, 0.8, 0.4]),
        subject: Some("Room".into()),
        measure: Some(MeasureData {
            kind: MeasureKind::Area,
            scale: Some(Scale::uncalibrated(Unit::M)),
            unit: Unit::M,
            depth: Some(0.25),
            label: Some("Room".into()),
            count_index: None,
        }),
        ..Default::default()
    }
}

fn line_markup() -> Markup {
    Markup {
        shape: Shape::Line {
            from: [120.0, 150.0],
            to: [300.0, 150.0],
            start_end: LineEnding::None,
            end_end: LineEnding::None,
        },
        color: [0.18, 0.49, 0.85],
        opacity: 0.9,
        width: 2.5,
        contents: Some("Wall run".into()),
        subject: Some("Walls".into()),
        ..Default::default()
    }
}

fn pick_markup(kind: u8) -> Markup {
    match kind % 3 {
        0 => rect_markup(),
        1 => measure_markup(),
        _ => line_markup(),
    }
}

fn color_distance(c: Color, rgb: [f64; 3]) -> f64 {
    let dr = f64::from(c.r) - rgb[0];
    let dg = f64::from(c.g) - rgb[1];
    let db = f64::from(c.b) - rgb[2];
    dr * dr + dg * dg + db * db
}

fn nearest_color_index(rgb: [f64; 3]) -> usize {
    (0..markup::COLORS.len())
        .min_by(|&a, &b| {
            color_distance(markup::color(a, false), rgb)
                .total_cmp(&color_distance(markup::color(b, false), rgb))
        })
        .unwrap_or(0)
}

/// The tool `save_picked_inner` appends for `m`: its fields with id and name cleared.
fn saved_tool_fields(m: &Markup) -> PaletteTool {
    let ci = nearest_color_index(m.color);
    let mut tool = tool_from_markup(m, None, Some(ci));
    tool.id.clear();
    tool.name.clear();
    tool
}

fn next_count_index_model(doc: &[Markup], subject: &str) -> u32 {
    let want = subject.trim();
    let mut max = 0u32;
    for m in doc {
        let Some(md) = m.measure.as_ref() else { continue };
        if md.kind != MeasureKind::Count {
            continue;
        }
        let subj = m.subject.as_deref().unwrap_or("").trim();
        if subj.eq_ignore_ascii_case(want) {
            max = max.max(md.count_index.unwrap_or(1));
        }
    }
    max.saturating_add(1)
}

fn click(rt: &mut Rt, key: &str) -> Result<(), String> {
    rt.try_click(key).map_err(|e| format!("{key}: {e}"))?;
    settle(rt);
    Ok(())
}

fn reveal(rt: &mut Rt, key: &str) -> Result<(), String> {
    if rt.find(key).is_none() {
        return Err(format!("{key} is not shown"));
    }
    let k = key.to_string();
    rt.update(move |_, tx| tx.scroll_into_view(k));
    settle(rt);
    if rt.find(key).is_none() {
        return Err(format!("{key} disappeared"));
    }
    Ok(())
}

fn create_set(rt: &mut Rt, name: &str) -> Result<(), String> {
    click(rt, "tool-palette-new-set")?;
    if !edit::tool_palette::dialog_open(&rt.state) {
        return Err("New set opened no dialog".into());
    }
    rt.state.edit.tp.input = TextEdit::new(name);
    settle(rt);
    click(rt, "tool-palette-dialog-ok")?;
    if edit::tool_palette::dialog_open(&rt.state) {
        return Err("Create set left its dialog open".into());
    }
    Ok(())
}

fn open_set_menu(rt: &mut Rt, index: usize) -> Result<(), String> {
    let key = format!("tool-palette-set-{index}-more");
    reveal(rt, &key)?;
    click(rt, &key)?;
    if rt.state.own_menu.is_none() {
        return Err(format!("set {index}'s menu did not open"));
    }
    Ok(())
}

fn select_menu(rt: &mut Rt, id: &str) -> Result<(), String> {
    if !rt
        .state
        .own_menu
        .as_ref()
        .is_some_and(|menu| menu.has_item(id))
    {
        let shown = rt
            .state
            .own_menu
            .as_ref()
            .map(|menu| menu.item_ids().join(", "))
            .unwrap_or_default();
        return Err(format!("menu item {id} is not open (shown: {shown})"));
    }
    let mut tx = Tx::default();
    if !own_menu::Open::select(&mut rt.state, id, &mut tx) {
        return Err(format!("menu item {id} could not be selected"));
    }
    settle(rt);
    Ok(())
}

fn open_tile_menu(rt: &mut Rt, set: usize, tool: usize) -> Result<(), String> {
    let key = format!("tool-palette-tile-{set}-{tool}");
    reveal(rt, &key)?;
    let (x, y) = rt.find(&key).ok_or_else(|| format!("tile {key} is not shown"))?;
    rt.button_down(x, y, PointerButton::Secondary);
    rt.frame(FRAME);
    rt.button_up(x, y, PointerButton::Secondary);
    settle(rt);
    if rt.state.own_menu.is_none() {
        return Err(format!("right-click on {key} opened no menu"));
    }
    Ok(())
}

fn add_picked_markup(rt: &mut Rt, m: Markup) -> Result<(), String> {
    let (id, date) = annots::stamp();
    let Some(OpResult::Annot(r)) = edit::apply(
        &mut rt.state,
        Op::AddMarkup {
            page: 0,
            markup: m,
            id,
            date,
        },
    ) else {
        return Err(format!(
            "adding a markup failed: {:?}",
            rt.state.edit.error
        ));
    };
    rt.state.edit.mk.picked = Some((0, r));
    settle(rt);
    if !edit::tool_palette::save_picked_for_test(&mut rt.state) {
        return Err("saving the picked markup to the palette failed".into());
    }
    settle(rt);
    Ok(())
}

fn page_markups(rt: &Rt) -> Result<Vec<Markup>, String> {
    let Some(ed) = rt.state.tab().and_then(|tab| tab.edit.editor.as_ref()) else {
        return Ok(Vec::new());
    };
    Ok(annots::list(&ed.doc, 0)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter_map(|a| a.markup)
        .collect())
}

fn check_rect_tool(tool: &PaletteTool, mode: PaletteMode) -> Result<(), String> {
    if tool.kind != PaletteKind::Rect {
        return Err(format!("tool kind {:?}, expected Rect", tool.kind));
    }
    if tool.mode != mode {
        return Err(format!("tool mode {:?}, expected {mode:?}", tool.mode));
    }
    match &tool.geometry {
        Some(Shape::Square(r))
            if near(r[0], -100.0)
                && near(r[1], -100.0)
                && near(r[2], 100.0)
                && near(r[3], 100.0) => {}
        other => {
            return Err(format!(
                "rect geometry {other:?}, expected centered [-100,-100,100,100]"
            ));
        }
    }
    if !same_color(tool.color, [0.95, 0.3, 0.25]) {
        return Err(format!(
            "rect color {:?}, expected [0.95,0.3,0.25]",
            tool.color
        ));
    }
    if !near(tool.opacity, 0.8) || !near(tool.width, 3.0) {
        return Err(format!(
            "rect opacity/width {}/{}, expected 0.8/3.0",
            tool.opacity, tool.width
        ));
    }
    if tool.contents.as_deref() != Some("Check opening") {
        return Err(format!(
            "rect contents {:?}, expected Check opening",
            tool.contents
        ));
    }
    match &tool.fill_color {
        Some(c) if same_color(*c, [0.1, 0.5, 0.9]) => {}
        other => {
            return Err(format!("rect fill {other:?}, expected [0.1,0.5,0.9]"));
        }
    }
    if tool.subject.as_deref() != Some("Revision") {
        return Err(format!("rect subject {:?}, expected Revision", tool.subject));
    }
    if tool.label.is_some()
        || tool.unit.is_some()
        || tool.depth.is_some()
        || tool.font_size.is_some()
    {
        return Err("rect tool kept measurement or font properties".into());
    }
    if tool.color_index.is_none_or(|i| i >= markup::COLORS.len()) {
        return Err(format!(
            "rect colour index {:?} is not in the palette",
            tool.color_index
        ));
    }
    if tool.id.trim().is_empty() {
        return Err("rect tool has no id".into());
    }
    Ok(())
}

fn check_measure_tool(tool: &PaletteTool) -> Result<(), String> {
    if tool.kind != PaletteKind::MeasureArea {
        return Err(format!(
            "measure tool kind {:?}, expected MeasureArea",
            tool.kind
        ));
    }
    if tool.mode != PaletteMode::Properties {
        return Err(format!(
            "measure tool mode {:?}, expected Properties",
            tool.mode
        ));
    }
    let want = [
        [-100.0, -50.0],
        [100.0, -50.0],
        [100.0, 50.0],
        [-100.0, 50.0],
    ];
    match &tool.geometry {
        Some(Shape::Polygon(pts))
            if pts.len() == want.len()
                && pts
                    .iter()
                    .zip(want)
                    .all(|(p, q)| near(p[0], q[0]) && near(p[1], q[1])) => {}
        other => {
            return Err(format!(
                "measure geometry {other:?}, expected the polygon centered on the origin"
            ));
        }
    }
    if !same_color(tool.color, [0.2, 0.6, 0.3]) {
        return Err(format!(
            "measure color {:?}, expected [0.2,0.6,0.3]",
            tool.color
        ));
    }
    if !near(tool.opacity, 0.9) || !near(tool.width, 1.5) {
        return Err(format!(
            "measure opacity/width {}/{}, expected 0.9/1.5",
            tool.opacity, tool.width
        ));
    }
    if tool.contents.as_deref() != Some("Floor area") {
        return Err(format!(
            "measure contents {:?}, expected Floor area",
            tool.contents
        ));
    }
    match &tool.fill_color {
        Some(c) if same_color(*c, [0.8, 0.8, 0.4]) => {}
        other => {
            return Err(format!("measure fill {other:?}, expected [0.8,0.8,0.4]"));
        }
    }
    if tool.subject.as_deref() != Some("Room") || tool.label.as_deref() != Some("Room") {
        return Err(format!(
            "measure subject/label {:?}/{:?}, expected Room/Room",
            tool.subject, tool.label
        ));
    }
    if tool.unit != Some(Unit::M) || !tool.depth.is_some_and(|d| near(d, 0.25)) {
        return Err(format!(
            "measure unit/depth {:?}/{:?}, expected M/0.25",
            tool.unit, tool.depth
        ));
    }
    if tool.font_size.is_some() {
        return Err("measure tool kept a font size".into());
    }
    if tool.color_index.is_none_or(|i| i >= markup::COLORS.len()) {
        return Err(format!(
            "measure colour index {:?} is not in the palette",
            tool.color_index
        ));
    }
    if tool.id.trim().is_empty() {
        return Err("measure tool has no id".into());
    }
    Ok(())
}

fn check_line_tool(tool: &PaletteTool) -> Result<(), String> {
    if tool.kind != PaletteKind::Line {
        return Err(format!("line tool kind {:?}, expected Line", tool.kind));
    }
    if tool.mode != PaletteMode::Properties {
        return Err(format!(
            "line tool mode {:?}, expected Properties",
            tool.mode
        ));
    }
    match &tool.geometry {
        Some(Shape::Line {
            from,
            to,
            start_end,
            end_end,
        }) if near(from[0], -90.0)
            && near(from[1], 0.0)
            && near(to[0], 90.0)
            && near(to[1], 0.0)
            && *start_end == LineEnding::None
            && *end_end == LineEnding::None => {}
        other => {
            return Err(format!(
                "line geometry {other:?}, expected [-90,0]->[90,0] centered on the origin"
            ));
        }
    }
    if !same_color(tool.color, [0.18, 0.49, 0.85]) {
        return Err(format!(
            "line color {:?}, expected [0.18,0.49,0.85]",
            tool.color
        ));
    }
    if !near(tool.opacity, 0.9) || !near(tool.width, 2.5) {
        return Err(format!(
            "line opacity/width {}/{}, expected 0.9/2.5",
            tool.opacity, tool.width
        ));
    }
    if tool.contents.as_deref() != Some("Wall run") {
        return Err(format!("line contents {:?}, expected Wall run", tool.contents));
    }
    if tool.subject.as_deref() != Some("Walls") {
        return Err(format!("line subject {:?}, expected Walls", tool.subject));
    }
    if tool.fill_color.is_some()
        || tool.label.is_some()
        || tool.unit.is_some()
        || tool.depth.is_some()
        || tool.font_size.is_some()
    {
        return Err("line tool kept fill, measurement or font properties".into());
    }
    if tool.color_index.is_none_or(|i| i >= markup::COLORS.len()) {
        return Err(format!(
            "line colour index {:?} is not in the palette",
            tool.color_index
        ));
    }
    if tool.id.trim().is_empty() {
        return Err("line tool has no id".into());
    }
    Ok(())
}

fn canonical_tool_fields(tool: &PaletteTool) -> PaletteTool {
    let mut copy = tool.clone();
    copy.id.clear();
    copy.name.clear();
    copy
}

fn check_tool_name(expected: &Option<String>, actual: &str, at: &str) -> Result<(), String> {
    match expected {
        Some(name) => {
            if actual != name {
                return Err(format!("{at}: name {:?}, expected {name:?}", actual));
            }
        }
        None => {
            if actual.trim().is_empty() {
                return Err(format!("{at}: the saved tool has no name"));
            }
        }
    }
    Ok(())
}

fn check_palette(actual: &ToolPalette, m: &Model) -> Result<(), String> {
    if actual.version == 0 {
        return Err("palette version is zero".into());
    }
    if actual.sets.len() != m.sets.len() {
        return Err(format!(
            "palette has {} sets, expected {}",
            actual.sets.len(),
            m.sets.len()
        ));
    }
    let mut ids = HashSet::new();
    for (si, (set, want)) in actual.sets.iter().zip(&m.sets).enumerate() {
        if set.name != want.name {
            return Err(format!("set {si} is {:?}, expected {:?}", set.name, want.name));
        }
        if set.collapsed != want.collapsed {
            return Err(format!(
                "set {si} collapsed {}, expected {}",
                set.collapsed, want.collapsed
            ));
        }
        if set.id.trim().is_empty() || !ids.insert(set.id.clone()) {
            return Err(format!(
                "set {si} has an empty or duplicate id {:?}",
                set.id
            ));
        }
        if set.tools.len() != want.tools.len() {
            return Err(format!(
                "set {si} has {} tools, expected {}",
                set.tools.len(),
                want.tools.len()
            ));
        }
        for (ti, (tool, expected)) in set.tools.iter().zip(&want.tools).enumerate() {
            let at = format!("set {si} tool {ti}");
            check_tool_name(&expected.name, &tool.name, &at)?;
            if tool.id.trim().is_empty() || !ids.insert(tool.id.clone()) {
                return Err(format!(
                    "{at} has an empty or duplicate id {:?}",
                    tool.id
                ));
            }
            let got = canonical_tool_fields(tool);
            let want_fields = canonical_tool_fields(&expected.tool);
            if got != want_fields {
                return Err(format!(
                    "{at} fields differ: mode {:?}/{:?}, kind {:?}/{:?}, color {:?}/{:?}, width {}, {}, opacity {}, {}, geometry {:?}/{:?}",
                    got.mode, want_fields.mode, got.kind, want_fields.kind,
                    got.color, want_fields.color, got.width, want_fields.width,
                    got.opacity, want_fields.opacity, got.geometry, want_fields.geometry
                ));
            }
        }
    }
    Ok(())
}

fn check_active_and_placing(rt: &Rt, m: &Model, palette: &ToolPalette) -> Result<(), String> {
    match (&m.active_tool, &rt.state.edit.tp.active_tool) {
        (None, None) => {}
        (None, Some((sid, tid))) => {
            return Err(format!(
                "active tool is {sid}/{tid}, expected none"
            ));
        }
        (Some(_), None) => return Err("no active tool, expected one".into()),
        (Some((sm, tm)), Some((sid, tid))) => {
            let (si, ti) = m
                .tool_pos(*tm)
                .ok_or("the model's active tool is missing from its palette")?;
            if m.set_index(*sm) != Some(si) {
                return Err("the model's active set does not hold its active tool".into());
            }
            let set = palette
                .sets
                .get(si)
                .ok_or("the active set is missing from the app palette")?;
            let tool = set
                .tools
                .get(ti)
                .ok_or("the active tool is missing from the app palette")?;
            if sid != &set.id || tid != &tool.id {
                return Err(format!(
                    "active tool is {sid}/{tid}, expected {}/{}",
                    set.id, tool.id
                ));
            }
        }
    }
    match (m.placing, &rt.state.edit.tp.placing) {
        (None, None) => {}
        (None, Some(tool)) => {
            return Err(format!("placing is armed with tool {:?}, expected none", tool.name));
        }
        (Some(_), None) => return Err("placing is empty, expected a tool".into()),
        (Some(mid), Some(tool)) => {
            let (si, ti) = m
                .tool_pos(mid)
                .ok_or("the model's placing tool is missing from its palette")?;
            let set = palette
                .sets
                .get(si)
                .ok_or("the placing set is missing from the app palette")?;
            let expected_tool = &set.tools[ti];
            let expected = &m.sets[si].tools[ti];
            if tool.id != expected_tool.id {
                return Err(format!(
                    "placing tool id {:?}, expected {:?}",
                    tool.id, expected_tool.id
                ));
            }
            if canonical_tool_fields(tool) != canonical_tool_fields(expected_tool) {
                return Err("the placing tool's fields differ from its palette entry".into());
            }
        }
    }
    Ok(())
}

fn check_markup_close(what: &str, expected: &Markup, actual: &Markup) -> Result<(), String> {
    if !same_color(expected.color, actual.color) {
        return Err(format!(
            "{what}: colour {:?}, expected {:?}",
            actual.color, expected.color
        ));
    }
    if !near(expected.opacity, actual.opacity) {
        return Err(format!(
            "{what}: opacity {}, expected {}",
            actual.opacity, expected.opacity
        ));
    }
    if !matches!(expected.shape, Shape::Note(_)) && !near(expected.width, actual.width) {
        return Err(format!(
            "{what}: width {}, expected {}",
            actual.width, expected.width
        ));
    }
    if expected.contents != actual.contents {
        return Err(format!(
            "{what}: contents {:?}, expected {:?}",
            actual.contents, expected.contents
        ));
    }
    if expected.subject != actual.subject {
        return Err(format!(
            "{what}: subject {:?}, expected {:?}",
            actual.subject, expected.subject
        ));
    }
    if expected.author != actual.author {
        return Err(format!(
            "{what}: author {:?}, expected {:?}",
            actual.author, expected.author
        ));
    }
    match (&expected.fill_color, &actual.fill_color) {
        (None, None) => {}
        (Some(a), Some(b)) if same_color(*a, *b) => {}
        (e, a) => {
            return Err(format!("{what}: fill {a:?}, expected {e:?}"));
        }
    }
    match (&expected.measure, &actual.measure) {
        (None, None) => {}
        (Some(e), Some(a)) => {
            if e.kind != a.kind
                || e.unit != a.unit
                || e.label != a.label
                || e.count_index != a.count_index
            {
                return Err(format!(
                    "{what}: measure {:?}/{:?}/{:?}/{:?}, expected {:?}/{:?}/{:?}/{:?}",
                    a.kind, a.unit, a.label, a.count_index, e.kind, e.unit, e.label, e.count_index
                ));
            }
            match (e.depth, a.depth) {
                (None, None) => {}
                (Some(x), Some(y)) if near(x, y) => {}
                (x, y) => return Err(format!("{what}: depth {y:?}, expected {x:?}")),
            }
        }
        (e, a) => return Err(format!("{what}: measure {a:?}, expected {e:?}")),
    }
    let pts_near = |a: &[[f64; 2]], b: &[[f64; 2]]| {
        a.len() == b.len()
            && a.iter()
                .zip(b)
                .all(|(p, q)| near(p[0], q[0]) && near(p[1], q[1]))
    };
    let rect_near = |a: &[f64; 4], b: &[f64; 4]| (0..4).all(|i| near(a[i], b[i]));
    match (&expected.shape, &actual.shape) {
        (Shape::Circle(a), Shape::Circle(b))
            if expected.measure.as_ref().is_some_and(|md| md.kind == MeasureKind::Count) =>
        {
            // Count badges expand /Rect to at least the badge radius (MEASURE_BOUNDS_FONT * 0.72 + 2)
            // around the exact center on write/readback; verify exact center and symmetric square bounds.
            let ca = [(a[0] + a[2]) * 0.5, (a[1] + a[3]) * 0.5];
            let cb = [(b[0] + b[2]) * 0.5, (b[1] + b[3]) * 0.5];
            let min_r = 24.0 * 0.72 + 2.0;
            let want_r = ((a[2] - a[0]) * 0.5).max(min_r);
            let want = [ca[0] - want_r, ca[1] - want_r, ca[0] + want_r, ca[1] + want_r];
            if !near(ca[0], cb[0]) || !near(ca[1], cb[1]) || !rect_near(&want, b) {
                return Err(format!("{what}: count badge {b:?}, expected {want:?} (center {ca:?})"));
            }
        }
        (Shape::Square(a), Shape::Square(b)) | (Shape::Circle(a), Shape::Circle(b)) => {
            if !rect_near(a, b) {
                return Err(format!("{what}: rectangle/ellipse {b:?}, expected {a:?}"));
            }
        }
        (Shape::Polygon(a), Shape::Polygon(b)) | (Shape::PolyLine(a), Shape::PolyLine(b)) => {
            if !pts_near(a, b) {
                return Err(format!("{what}: points {b:?}, expected {a:?}"));
            }
        }
        (
            Shape::Line {
                from: af,
                to: at,
                start_end: as_,
                end_end: ae,
            },
            Shape::Line {
                from: bf,
                to: bt,
                start_end: bs,
                end_end: be,
            },
        ) => {
            if !near(af[0], bf[0])
                || !near(af[1], bf[1])
                || !near(at[0], bt[0])
                || !near(at[1], bt[1])
                || as_ != bs
                || ae != be
            {
                return Err(format!(
                    "{what}: line {bf:?}->{bt:?}, expected {af:?}->{at:?}"
                ));
            }
        }
        (Shape::Arrow(af, at), Shape::Arrow(bf, bt)) => {
            if !near(af[0], bf[0])
                || !near(af[1], bf[1])
                || !near(at[0], bt[0])
                || !near(at[1], bt[1])
            {
                return Err(format!(
                    "{what}: arrow {bf:?}->{bt:?}, expected {af:?}->{at:?}"
                ));
            }
        }
        (Shape::Note(a), Shape::Note(b)) => {
            if !near(a[0], b[0]) || !near(a[1], b[1]) {
                return Err(format!("{what}: note {b:?}, expected {a:?}"));
            }
        }
        (Shape::Highlight(a), Shape::Highlight(b)) => {
            if a.len() != b.len()
                || !a
                    .iter()
                    .zip(b)
                    .all(|(x, y)| (0..4).all(|i| near(x[i], y[i])))
            {
                return Err(format!("{what}: highlight {b:?}, expected {a:?}"));
            }
        }
        (e, a) => {
            if e != a {
                return Err(format!("{what}: shape {a:?}, expected {e:?}"));
            }
        }
    }
    Ok(())
}

fn check(rt: &mut Rt, m: &Model) -> Result<(), String> {
    let enabled = edit::tool_palette::enabled(&rt.state);
    if enabled != m.enabled {
        return Err(format!(
            "Saved tools tab enabled {enabled}, expected {}",
            m.enabled
        ));
    }
    let shows = edit::tool_palette::shows(&rt.state);
    if shows != m.enabled {
        return Err(format!(
            "Saved tools panel shown {shows}, expected {}",
            m.enabled
        ));
    }
    let placing = edit::tool_palette::placing(&rt.state);
    if placing != m.placing.is_some() {
        return Err(format!(
            "Saved tools placing {placing}, expected {}",
            m.placing.is_some()
        ));
    }
    if edit::tool_palette::dialog_open(&rt.state) {
        return Err("a tool palette dialog was left open".into());
    }
    let palette = edit::tool_palette::tool_palette_snapshot(&mut rt.state);
    check_palette(&palette, m)?;
    check_active_and_placing(rt, m, &palette)?;

    let actual = page_markups(rt)?;
    if actual.len() != m.doc.len() {
        return Err(format!(
            "page 0 has {} markups, expected {}",
            actual.len(),
            m.doc.len()
        ));
    }
    for (i, (got, want)) in actual.iter().zip(&m.doc).enumerate() {
        check_markup_close(&format!("page markup {i}"), want, got)?;
    }
    if edit::can_undo(&rt.state) != !m.undo.is_empty()
        || edit::can_redo(&rt.state) != !m.redo.is_empty()
    {
        return Err(format!(
            "Undo/Redo are available {}/{}, expected {}/{}",
            edit::can_undo(&rt.state),
            edit::can_redo(&rt.state),
            !m.undo.is_empty(),
            !m.redo.is_empty()
        ));
    }
    if let Some(e) = &rt.state.edit.tp.error {
        return Err(format!("tool palette reported an error: {e}"));
    }
    Ok(())
}

fn canonical_set(set: &ToolSet) -> ToolSet {
    let mut out = set.clone();
    out.id = "set".into();
    for (i, tool) in out.tools.iter_mut().enumerate() {
        tool.id = format!("tool-{i}");
    }
    out
}

fn perform(
    rt: &mut Rt,
    action: &Action,
    roundtrip: bool,
    bug_mode: bool,
) -> Result<(), String> {
    match action {
        Action::CheckDefault => {
            if edit::tool_palette::enabled(&rt.state) {
                return Err("the Saved tools tab is visible by default".into());
            }
            if edit::tool_palette::shows(&rt.state) {
                return Err("the Saved tools panel is shown by default".into());
            }
        }
        Action::ToggleOn => {
            if !edit::tool_palette::enabled(&rt.state) {
                edit::tool_palette::toggle(&mut rt.state);
                settle(rt);
            }
            if !edit::tool_palette::enabled(&rt.state)
                || !edit::tool_palette::shows(&rt.state)
            {
                return Err(
                    "toggling the Saved tools tab on left it disabled or hidden".into(),
                );
            }
        }
        Action::ToggleOff => {
            if edit::tool_palette::enabled(&rt.state) {
                edit::tool_palette::toggle(&mut rt.state);
                settle(rt);
            }
            if edit::tool_palette::enabled(&rt.state)
                || edit::tool_palette::shows(&rt.state)
            {
                return Err(
                    "toggling the Saved tools tab off left it enabled or shown".into(),
                );
            }
        }
        Action::NewSet { name_idx } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let name = SET_NAMES[*name_idx as usize % SET_NAMES.len()];
            create_set(rt, name)?;
        }
        Action::RenameSet { set, name_idx } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let count = edit::tool_palette::tool_palette_snapshot(&mut rt.state)
                .sets
                .len();
            if *set >= count {
                return Ok(());
            }
            let name = SET_NAMES[*name_idx as usize % SET_NAMES.len()];
            open_set_menu(rt, *set)?;
            select_menu(rt, "tool-palette-rename-set")?;
            if !edit::tool_palette::dialog_open(&rt.state) {
                return Err("Rename set opened no dialog".into());
            }
            rt.state.edit.tp.input = TextEdit::new(name);
            settle(rt);
            click(rt, "tool-palette-dialog-ok")?;
            if edit::tool_palette::dialog_open(&rt.state) {
                return Err("Rename set left its dialog open".into());
            }
        }
        Action::MoveSetUp { set } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let count = edit::tool_palette::tool_palette_snapshot(&mut rt.state)
                .sets
                .len();
            if *set == 0 || *set >= count {
                return Ok(());
            }
            open_set_menu(rt, *set)?;
            select_menu(rt, "tool-palette-move-up")?;
        }
        Action::MoveSetDown { set } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let count = edit::tool_palette::tool_palette_snapshot(&mut rt.state)
                .sets
                .len();
            if *set + 1 >= count {
                return Ok(());
            }
            open_set_menu(rt, *set)?;
            select_menu(rt, "tool-palette-move-down")?;
        }
        Action::DeleteSet { set } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let count = edit::tool_palette::tool_palette_snapshot(&mut rt.state)
                .sets
                .len();
            if *set >= count {
                return Ok(());
            }
            open_set_menu(rt, *set)?;
            select_menu(rt, "tool-palette-delete-set")?;
        }
        Action::SavePick { kind } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let has_sets =
                !edit::tool_palette::tool_palette_snapshot(&mut rt.state).sets.is_empty();
            if !has_sets {
                return Ok(());
            }
            let m = pick_markup(*kind);
            match *kind % 3 {
                0 => {
                    let direct = tool_from_markup(&m, Some("Revision box".into()), Some(4));
                    if direct.name != "Revision box" || direct.color_index != Some(4) {
                        return Err(
                            "tool_from_markup didn't keep the name or colour index".into(),
                        );
                    }
                    check_rect_tool(&direct, PaletteMode::Properties)?;
                }
                1 => {
                    let direct = tool_from_markup(&m, Some("Room takeoff".into()), Some(2));
                    if direct.name != "Room takeoff" || direct.color_index != Some(2) {
                        return Err(
                            "tool_from_markup didn't keep the measure tool's name or colour index"
                                .into(),
                        );
                    }
                    check_measure_tool(&direct)?;
                }
                _ => {
                    let direct = tool_from_markup(&m, Some("Wall run".into()), Some(2));
                    if direct.name != "Wall run" || direct.color_index != Some(2) {
                        return Err(
                            "tool_from_markup didn't keep the line tool's name or colour index"
                                .into(),
                        );
                    }
                    check_line_tool(&direct)?;
                }
            }
            add_picked_markup(rt, m)?;
        }
        Action::ActivateTool { set, tool } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let palette = edit::tool_palette::tool_palette_snapshot(&mut rt.state);
            let Some(set_ref) = palette.sets.get(*set) else {
                return Ok(());
            };
            if *tool >= set_ref.tools.len() {
                return Ok(());
            }
            let key = format!("tool-palette-tile-{set}-{tool}");
            reveal(rt, &key)?;
            click(rt, &key)?;
        }
        Action::ToggleMode { set, tool } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let palette = edit::tool_palette::tool_palette_snapshot(&mut rt.state);
            let Some(set_ref) = palette.sets.get(*set) else {
                return Ok(());
            };
            if *tool >= set_ref.tools.len() {
                return Ok(());
            }
            open_tile_menu(rt, *set, *tool)?;
            if bug_mode {
                // The planted fault: the switch is picked but leaves the mode as it was.
                rt.state.own_menu = None;
                settle(rt);
            } else {
                select_menu(rt, "tool-palette-switch-mode")?;
            }
        }
        Action::RenameTool {
            set,
            tool,
            name_idx,
        } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let palette = edit::tool_palette::tool_palette_snapshot(&mut rt.state);
            let Some(set_ref) = palette.sets.get(*set) else {
                return Ok(());
            };
            if *tool >= set_ref.tools.len() {
                return Ok(());
            }
            let name = TOOL_NAMES[*name_idx as usize % TOOL_NAMES.len()];
            open_tile_menu(rt, *set, *tool)?;
            select_menu(rt, "tool-palette-rename-tool")?;
            if !edit::tool_palette::dialog_open(&rt.state) {
                return Err("Rename tool opened no dialog".into());
            }
            rt.state.edit.tp.input = TextEdit::new(name);
            settle(rt);
            click(rt, "tool-palette-dialog-ok")?;
            if edit::tool_palette::dialog_open(&rt.state) {
                return Err("Rename tool left its dialog open".into());
            }
        }
        Action::DuplicateTool { set, tool } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let palette = edit::tool_palette::tool_palette_snapshot(&mut rt.state);
            let Some(set_ref) = palette.sets.get(*set) else {
                return Ok(());
            };
            if *tool >= set_ref.tools.len() {
                return Ok(());
            }
            open_tile_menu(rt, *set, *tool)?;
            select_menu(rt, "tool-palette-duplicate")?;
        }
        Action::RemoveTool { set, tool } => {
            if !edit::tool_palette::enabled(&rt.state) {
                return Ok(());
            }
            let palette = edit::tool_palette::tool_palette_snapshot(&mut rt.state);
            let Some(set_ref) = palette.sets.get(*set) else {
                return Ok(());
            };
            if *tool >= set_ref.tools.len() {
                return Ok(());
            }
            open_tile_menu(rt, *set, *tool)?;
            select_menu(rt, "tool-palette-remove")?;
        }
        Action::Place => {
            if !edit::tool_palette::placing(&rt.state) {
                return Ok(());
            }
            if !edit::tool_palette::on_click(&mut rt.state, 0, AT) {
                return Err(
                    "clicking the page with the Drawing tool placed nothing".into(),
                );
            }
            settle(rt);
        }
        Action::Undo => {
            if !edit::can_undo(&rt.state) {
                return Ok(());
            }
            edit::undo(&mut rt.state);
            settle(rt);
        }
        Action::Redo => {
            if !edit::can_redo(&rt.state) {
                return Ok(());
            }
            edit::redo(&mut rt.state);
            settle(rt);
        }
        Action::ExportImport { set } => {
            let palette = edit::tool_palette::tool_palette_snapshot(&mut rt.state);
            let Some(orig) = palette.sets.get(*set).cloned() else {
                return Ok(());
            };
            let json = export_set_json(&orig)?;
            let value: serde_json::Value =
                serde_json::from_str(&json).map_err(|e| format!("exported set JSON: {e}"))?;
            if value
                .get("format")
                .and_then(serde_json::Value::as_str)
                != Some("reader.tool-set")
                || value.get("version").and_then(serde_json::Value::as_u64) != Some(1)
            {
                return Err(format!(
                    "exported set has unexpected format or version: {value}"
                ));
            }
            let mut imported = import_set_json(&json)?;
            if roundtrip && !imported.tools.is_empty() {
                // The planted fault: the roundtrip loses a tool.
                imported.tools.pop();
            }
            if imported.tools.len() != orig.tools.len() {
                return Err(format!(
                    "imported set has {} tools, expected {}",
                    imported.tools.len(),
                    orig.tools.len()
                ));
            }
            if imported.id.trim().is_empty() || imported.id == orig.id {
                return Err("imported set kept the exported set's id".into());
            }
            let mut ids = HashSet::new();
            for (tool, source) in imported.tools.iter().zip(&orig.tools) {
                if tool.id.trim().is_empty()
                    || tool.id == source.id
                    || !ids.insert(tool.id.clone())
                {
                    return Err(format!(
                        "imported tool id {:?} was not renewed uniquely",
                        tool.id
                    ));
                }
            }
            if canonical_set(&imported) != canonical_set(&orig) {
                return Err("imported set differs from the exported set beyond its ids".into());
            }
        }
        Action::ReloadPalette => {
            let palette = edit::tool_palette::tool_palette_snapshot(&mut rt.state);
            let json = palette.to_json()?;
            let mut reloaded = ToolPalette::from_json(&json)?;
            if roundtrip
                && let Some(set) = reloaded.sets.iter_mut().find(|set| !set.tools.is_empty())
            {
                // The planted fault: the palette loses a tool in the JSON roundtrip.
                set.tools.pop();
            }
            if reloaded != palette {
                return Err("ToolPalette JSON did not reload the same sets and tools".into());
            }
            let loaded = ToolPalette::load_or_default(Some(&json));
            if loaded != palette {
                return Err(
                    "load_or_default from the palette's JSON differs from the palette".into(),
                );
            }
        }
        Action::RejectMalformedJson => {
            let before = edit::tool_palette::tool_palette_snapshot(&mut rt.state);
            for bad in BAD_IMPORT {
                if let Ok(set) = import_set_json(bad) {
                    return Err(format!(
                        "import_set_json accepted malformed JSON {bad:?} as a set {:?}",
                        set.name
                    ));
                }
            }
            for bad in BAD_PALETTE {
                if let Ok(palette) = ToolPalette::from_json(bad) {
                    return Err(format!(
                        "ToolPalette::from_json accepted malformed JSON {bad:?} with {} sets",
                        palette.sets.len()
                    ));
                }
            }
            let after = edit::tool_palette::tool_palette_snapshot(&mut rt.state);
            if after != before {
                return Err("rejecting malformed JSON changed the live palette".into());
            }
        }
    }
    Ok(())
}

pub(super) struct ToolPaletteHost;

impl Host for ToolPaletteHost {
    type App = Desktop;
    type Action = (Action, Model);
    type Reply = ();
    type Snap = ();

    fn open(&self, ctx: &HostCtx) -> Result<Desktop, Failure> {
        let dir = common::trial_dir(ctx, HOST)?;
        let path = dir.join(NAME);
        common::ok(HOST, std::fs::write(&path, fixture()))?;
        let bug_tab = ctx.bug.as_deref() == Some(BUG_TAB);
        let desktop = Desktop::start(dir)?;
        common::ok(
            HOST,
            desktop.run(move |rt| {
                rt.state.open_path(path);
                settle(rt);
                config::set(
                    "tool-palette",
                    if bug_tab { Some(true) } else { None::<bool> },
                );
                edit::tool_palette::load(&mut rt.state);
                settle(rt);
                Ok(super::Snap::default())
            }),
        )?;
        Ok(desktop)
    }

    fn act(
        &self,
        app: &mut Desktop,
        (action, m): Self::Action,
        ctx: &HostCtx,
    ) -> Result<(), Failure> {
        let roundtrip = ctx.bug.as_deref() == Some(BUG);
        let bug_mode = ctx.bug.as_deref() == Some(BUG_MODE);
        let label = format!("{HOST}/{action:?}");
        app.run(move |rt| {
            perform(rt, &action, roundtrip, bug_mode)?;
            check(rt, &m)?;
            Ok(super::Snap::default())
        })
        .map(|_| ())
        .map_err(|e| Failure::assert(label, e))
    }
}

pub(super) struct ToolPaletteUi;

impl Test for ToolPaletteUi {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "The tool palette sidebar panel: hidden by default and toggled on and off, sets created, renamed, moved and deleted, markups saved as tools with centered geometry, tools renamed, duplicated and removed, Properties and Drawing modes switched from a tool menu, an exact copy placed on the page, JSON export/import, palette reload, malformed JSON refused, and document undo/redo leaving the palette intact".into(),
            ),
            max_steps: Some(MAX_STEPS as u32),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ToolPaletteHost)
    }

    fn state(&self) -> Model {
        Model::seeded()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        use Action::*;
        let s = &*w.state;
        if w.step == 0 {
            // The tab must be hidden when the palette loads.
            return vec![Choice::exact(CheckDefault)];
        }
        let sel = w
            .seed
            .wrapping_add(w.step as u64)
            .wrapping_mul(0x9E37_79B9_7F4A_7C15) as usize;
        let mut c: Vec<Choice<Action>> = Vec::new();
        if !s.enabled {
            c.push(Choice::exact(ToggleOn).weight(10));
        } else {
            c.push(Choice::exact(ToggleOff).weight(1));
            c.push(Choice::exact(NewSet { name_idx: (sel % SET_NAMES.len()) as u8 }).weight(3));
            if !s.sets.is_empty() {
                let nsets = s.sets.len();
                c.push(
                    Choice::exact(RenameSet {
                        set: sel % nsets,
                        name_idx: ((sel + 1) % SET_NAMES.len()) as u8,
                    })
                    .weight(2),
                );
                c.push(Choice::exact(DeleteSet { set: (sel + 2) % nsets }).weight(2));
                if nsets > 1 {
                    c.push(
                        Choice::exact(MoveSetUp { set: 1 + sel % (nsets - 1) }).weight(2),
                    );
                    c.push(Choice::exact(MoveSetDown { set: sel % (nsets - 1) }).weight(2));
                }
                let nonempty: Vec<usize> = s
                    .sets
                    .iter()
                    .enumerate()
                    .filter(|(_, set)| !set.tools.is_empty())
                    .map(|(i, _)| i)
                    .collect();
                let target = if nonempty.is_empty() {
                    sel % nsets
                } else {
                    nonempty[sel % nonempty.len()]
                };
                c.push(Choice::exact(ExportImport { set: target }).weight(4));
                c.push(Choice::exact(SavePick { kind: ((sel / 5) % 3) as u8 }).weight(4));
            }
            let mut tools = Vec::new();
            for (si, set) in s.sets.iter().enumerate() {
                for ti in 0..set.tools.len() {
                    tools.push((si, ti));
                }
            }
            if !tools.is_empty() {
                let pick = |offset: usize| tools[(sel + offset) % tools.len()];
                let (ms, mt) = pick(0);
                c.push(Choice::exact(ToggleMode { set: ms, tool: mt }).weight(6));
                let (as_, at_) = pick(1);
                c.push(Choice::exact(ActivateTool { set: as_, tool: at_ }).weight(3));
                let (rs, rt) = pick(2);
                c.push(
                    Choice::exact(RenameTool {
                        set: rs,
                        tool: rt,
                        name_idx: ((sel + 3) % TOOL_NAMES.len()) as u8,
                    })
                    .weight(2),
                );
                let (ds, dt) = pick(3);
                c.push(Choice::exact(DuplicateTool { set: ds, tool: dt }).weight(2));
                let (xs, xt) = pick(4);
                c.push(Choice::exact(RemoveTool { set: xs, tool: xt }).weight(1));
            }
            if s.placing.is_some_and(|pmid| s.tool_pos(pmid).is_some()) {
                c.push(Choice::exact(Place).weight(6));
            }
        }
        c.push(Choice::exact(ReloadPalette).weight(4));
        c.push(Choice::exact(RejectMalformedJson).weight(3));
        if !s.undo.is_empty() {
            c.push(Choice::exact(Undo).weight(3));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Redo).weight(2));
        }
        c
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        match &action {
            Action::CheckDefault | Action::ExportImport { .. } | Action::ReloadPalette
            | Action::RejectMalformedJson => {}
            Action::ToggleOn => {
                if !m.enabled {
                    m.enabled = true;
                }
            }
            Action::ToggleOff => {
                if m.enabled {
                    m.enabled = false;
                    m.placing = None;
                }
            }
            Action::NewSet { name_idx } => {
                if m.enabled {
                    let name = SET_NAMES[*name_idx as usize % SET_NAMES.len()].to_string();
                    let mid = m.new_mid();
                    m.sets.push(SetM {
                        mid,
                        name,
                        collapsed: false,
                        tools: Vec::new(),
                    });
                }
            }
            Action::RenameSet { set, name_idx } => {
                if m.enabled
                    && *set < m.sets.len()
                {
                    m.sets[*set].name =
                        SET_NAMES[*name_idx as usize % SET_NAMES.len()].to_string();
                }
            }
            Action::MoveSetUp { set } => {
                if m.enabled && *set > 0 && *set < m.sets.len() {
                    m.sets.swap(*set, *set - 1);
                }
            }
            Action::MoveSetDown { set } => {
                if m.enabled && *set + 1 < m.sets.len() {
                    m.sets.swap(*set, *set + 1);
                }
            }
            Action::DeleteSet { set } => {
                if m.enabled && *set < m.sets.len() {
                    let removed_mid = m.sets[*set].mid;
                    if m.active_tool.is_some_and(|(sm, _)| sm == removed_mid) {
                        m.active_tool = None;
                    }
                    if let Some(pmid) = m.placing
                        && m.sets[*set].tools.iter().any(|t| t.mid == pmid)
                    {
                        m.placing = None;
                    }
                    m.sets.remove(*set);
                }
            }
            Action::SavePick { kind } => {
                if m.enabled && !m.sets.is_empty() {
                    let markup = pick_markup(*kind);
                    m.undo.push(m.doc.clone());
                    m.redo.clear();
                    m.doc.push(markup.clone());
                    let target_idx = m
                        .active_tool
                        .and_then(|(sm, _)| m.set_index(sm))
                        .unwrap_or(m.sets.len() - 1);
                    let tmid = m.new_mid();
                    let tool = saved_tool_fields(&markup);
                    let smid = m.sets[target_idx].mid;
                    m.sets[target_idx].tools.push(ToolM {
                        mid: tmid,
                        name: None,
                        tool,
                    });
                    m.active_tool = Some((smid, tmid));
                    m.placing = None;
                }
            }
            Action::ActivateTool { set, tool } => {
                if m.enabled {
                    let info = m.sets.get(*set).and_then(|s| {
                        s.tools.get(*tool).map(|t| {
                            (s.mid, t.mid, t.tool.mode == PaletteMode::Drawing)
                        })
                    });
                    if let Some((smid, tmid, drawing)) = info {
                        m.active_tool = Some((smid, tmid));
                        m.placing = if drawing { Some(tmid) } else { None };
                    }
                }
            }
            Action::ToggleMode { set, tool } => {
                if m.enabled {
                    let info = m.sets.get(*set).and_then(|s| {
                        s.tools.get(*tool).map(|t| {
                            (s.mid, t.mid, t.tool.mode)
                        })
                    });
                    if let Some((smid, tmid, old_mode)) = info {
                        let is_active = m.active_tool == Some((smid, tmid));
                        let was_placing = m.placing == Some(tmid);
                        let new_mode = match old_mode {
                            PaletteMode::Properties => PaletteMode::Drawing,
                            PaletteMode::Drawing => PaletteMode::Properties,
                        };
                        m.sets[*set].tools[*tool].tool.mode = new_mode;
                        if is_active {
                            m.placing = if new_mode == PaletteMode::Drawing {
                                Some(tmid)
                            } else {
                                None
                            };
                        } else if was_placing {
                            m.placing = None;
                        }
                    }
                }
            }
            Action::RenameTool {
                set,
                tool,
                name_idx,
            } => {
                if m.enabled
                    && let Some(set_ref) = m.sets.get_mut(*set)
                    && let Some(tool_ref) = set_ref.tools.get_mut(*tool)
                {
                    tool_ref.name =
                        Some(TOOL_NAMES[*name_idx as usize % TOOL_NAMES.len()].to_string());
                }
            }
            Action::DuplicateTool { set, tool } => {
                if m.enabled {
                    let copy = m.sets.get(*set).and_then(|s| s.tools.get(*tool)).cloned();
                    if let Some(copy) = copy {
                        let mid = m.new_mid();
                        let copy = ToolM { mid, ..copy };
                        m.sets[*set].tools.insert(*tool + 1, copy);
                    }
                }
            }
            Action::RemoveTool { set, tool } => {
                if m.enabled {
                    let info = m
                        .sets
                        .get(*set)
                        .and_then(|s| s.tools.get(*tool).map(|t| (s.mid, t.mid)));
                    if let Some((smid, tmid)) = info {
                        let is_active = m.active_tool == Some((smid, tmid));
                        let is_placing = m.placing == Some(tmid);
                        m.sets[*set].tools.remove(*tool);
                        if is_active {
                            m.active_tool = None;
                        }
                        if is_placing {
                            m.placing = None;
                        }
                    }
                }
            }
            Action::Place => {
                if let Some(pmid) = m.placing {
                    let tool = m.tool_pos(pmid).map(|(si, ti)| {
                        m.sets[si].tools[ti].tool.clone()
                    });
                    if let Some(tool) = tool {
                        let count_index = (tool.kind == PaletteKind::MeasureCount)
                            .then(|| next_count_index_model(&m.doc, tool.subject.as_deref().unwrap_or("")));
                        let markup = markup_from_tool(&tool, AT, None, count_index);
                        m.edit_doc(markup);
                        m.placing = None;
                    }
                }
            }
            Action::Undo => m.undo_doc(),
            Action::Redo => m.redo_doc(),
        }
        m.step += 1;
        let after = m.clone();
        w.send(HOST, (action, after));
        Ok(())
    }
}
