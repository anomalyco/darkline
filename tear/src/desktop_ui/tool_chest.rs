//! The tool chest, through the real desktop app on Rune's headless Runtime: the Tool chest tab
//! hidden by default and toggled on and off, sets made, renamed, reordered and deleted in the
//! sidebar panel, markups saved as tools through the panel's Save selection (their geometry
//! normalized around the origin), a tool's Properties and Drawing modes switched from its menu,
//! an exact copy placed from the chest on the page, a set exported and imported as JSON, and the
//! whole chest written to JSON and read back. After every step the app's tab, panel, chest sets,
//! tool properties and modes, placing state and the page's placed markups are checked against the
//! model.
//!
//! --plant-bug drops a tool on the JSON roundtrips (importing a set and reloading the chest). By
//! --bug-name, `tool-chest-tab-visible-by-default`: the tab loads enabled; `tool-chest-mode-not-toggled`:
//! picking a tool's mode switch leaves its mode as it was.

use super::{Desktop, FRAME, Pdf, Rt, settle, stream};
use crate::common;
use reader_core::measure::{MeasureData, MeasureKind, Scale, Unit};
use reader_desktop::config;
use reader_desktop::edit::{self, markup};
use reader_desktop::own_menu;
use reader_desktop::rune::{PointerButton, TextEdit, Tx};
use reader_ops::edit::annots::{self, Markup, Shape};
use reader_ops::edit::tool_chest::{
    ChestKind, ChestMode, ChestTool, ToolChest, ToolSet, export_set_json, import_set_json,
    markup_from_tool, starter_chest, tool_from_markup,
};
use reader_ops::edit::{Op, OpResult};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use tear_host::{Choice, Failure, Host, HostCtx, Hosts, Test, TestInfo, World};

const HOST: &str = "desktop-ui-tool-chest";
const BUG: &str = "tool-chest-roundtrip-drops-tools";
const BUG_TAB: &str = "tool-chest-tab-visible-by-default";
const BUG_MODE: &str = "tool-chest-mode-not-toggled";
const NAME: &str = "chest.pdf";
const SET_A: &str = "Site takeoff";
const RENAMED_A: &str = "Renamed takeoff";
const SET_B: &str = "Second set";
/// Where the exact copy is placed on the page.
const AT: [f64; 2] = [300.0, 400.0];
/// The placed rectangle's normalized geometry centered at `AT`: 200 by 200 points.
const PLACED: [f64; 4] = [200.0, 300.0, 400.0, 500.0];

fn fixture() -> Vec<u8> {
    let mut p = Pdf::new();
    p.str(1, "<< /Type /Catalog /Pages 2 0 R >>");
    p.str(2, "<< /Type /Pages /Kids [3 0 R] /Count 1 >>");
    p.str(
        3,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >> /Contents 4 0 R >>",
    );
    p.str(4, stream("BT /F1 16 Tf 40 740 Td (Tool chest fixture) Tj ET", ""));
    p.str(5, "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>");
    p.finish()
}

fn near(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-4
}

fn same_color(a: [f64; 3], b: [f64; 3]) -> bool {
    near(a[0], b[0]) && near(a[1], b[1]) && near(a[2], b[2])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(super) enum Action {
    CheckDefault,
    ToggleOn,
    NewSet,
    RenameSet,
    NewSetTwo,
    MoveUp,
    MoveDown,
    DeleteSet,
    SaveRect,
    SaveMeasure,
    ToggleDrawing,
    ActivateDrawing,
    Place,
    ToggleProperties,
    ExportImport,
    ReloadChest,
    ToggleOff,
}

fn plan(step: usize) -> Option<Action> {
    use Action::*;
    Some(match step {
        0 => CheckDefault,
        1 => ToggleOn,
        2 => NewSet,
        3 => RenameSet,
        4 => NewSetTwo,
        5 => MoveUp,
        6 => MoveDown,
        7 => DeleteSet,
        8 => SaveRect,
        9 => SaveMeasure,
        10 => ToggleDrawing,
        11 => ActivateDrawing,
        12 => Place,
        13 => ToggleProperties,
        14 => ExportImport,
        15 => ReloadChest,
        16 => ToggleOff,
        _ => return None,
    })
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub(super) struct Model {
    step: usize,
    enabled: bool,
    sets: Vec<String>,
    counts: Vec<usize>,
    saved_rect: bool,
    saved_measure: bool,
    rect_mode: Option<ChestMode>,
    placing: bool,
    placed: bool,
}

impl Default for Model {
    fn default() -> Self {
        let starter = starter_chest();
        Model {
            step: 0,
            enabled: false,
            sets: starter.sets.iter().map(|set| set.name.clone()).collect(),
            counts: starter.sets.iter().map(|set| set.tools.len()).collect(),
            saved_rect: false,
            saved_measure: false,
            rect_mode: None,
            placing: false,
            placed: false,
        }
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

fn click(rt: &mut Rt, key: &str) -> Result<(), String> {
    rt.try_click(key).map_err(|e| format!("{key}: {e}"))?;
    settle(rt);
    Ok(())
}

fn create_set(rt: &mut Rt, name: &str) -> Result<(), String> {
    click(rt, "chest-new-set")?;
    if !edit::tool_chest::dialog_open(&rt.state) {
        return Err("New set opened no dialog".into());
    }
    rt.state.edit.tc.input = TextEdit::new(name);
    settle(rt);
    click(rt, "chest-dialog-ok")?;
    if edit::tool_chest::dialog_open(&rt.state) {
        return Err("Create set left its dialog open".into());
    }
    Ok(())
}

fn open_set_menu(rt: &mut Rt, index: usize) -> Result<(), String> {
    click(rt, &format!("chest-set-{index}-more"))?;
    if rt.state.own_menu.is_none() {
        return Err(format!("set {index}'s menu did not open"));
    }
    Ok(())
}

fn select_menu(rt: &mut Rt, id: &str) -> Result<(), String> {
    if !rt.state.own_menu.as_ref().is_some_and(|menu| menu.has_item(id)) {
        let shown = rt.state.own_menu.as_ref().map(|menu| menu.item_ids().join(", ")).unwrap_or_default();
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
    let key = format!("chest-tile-{set}-{tool}");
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
    let Some(OpResult::Annot(r)) = edit::apply(&mut rt.state, Op::AddMarkup { page: 0, markup: m, id, date }) else {
        return Err(format!("adding a markup failed: {:?}", rt.state.edit.error));
    };
    rt.state.edit.mk.picked = Some((0, r));
    settle(rt);
    if !edit::tool_chest::save_picked_for_test(&mut rt.state) {
        return Err("saving the picked markup to the chest failed".into());
    }
    settle(rt);
    Ok(())
}

fn page_markups(rt: &Rt) -> Result<Vec<Markup>, String> {
    let ed = rt.state.tab().and_then(|tab| tab.edit.editor.as_ref()).ok_or("no editor")?;
    Ok(annots::list(&ed.doc, 0)
        .map_err(|e| e.to_string())?
        .into_iter()
        .filter_map(|a| a.markup)
        .collect())
}

fn check_rect_tool(tool: &ChestTool, mode: ChestMode) -> Result<(), String> {
    if tool.kind != ChestKind::Rect {
        return Err(format!("tool kind {:?}, expected Rect", tool.kind));
    }
    if tool.mode != mode {
        return Err(format!("tool mode {:?}, expected {mode:?}", tool.mode));
    }
    match &tool.geometry {
        Some(Shape::Square(r)) if near(r[0], -100.0) && near(r[1], -100.0) && near(r[2], 100.0) && near(r[3], 100.0) => {}
        other => return Err(format!("rect geometry {other:?}, expected centered [-100,-100,100,100]")),
    }
    if !same_color(tool.color, [0.95, 0.3, 0.25]) {
        return Err(format!("rect color {:?}, expected [0.95,0.3,0.25]", tool.color));
    }
    if !near(tool.opacity, 0.8) || !near(tool.width, 3.0) {
        return Err(format!("rect opacity/width {}/{}, expected 0.8/3.0", tool.opacity, tool.width));
    }
    if tool.contents.as_deref() != Some("Check opening") {
        return Err(format!("rect contents {:?}, expected Check opening", tool.contents));
    }
    match &tool.fill_color {
        Some(c) if same_color(*c, [0.1, 0.5, 0.9]) => {}
        other => return Err(format!("rect fill {other:?}, expected [0.1,0.5,0.9]")),
    }
    if tool.subject.as_deref() != Some("Revision") {
        return Err(format!("rect subject {:?}, expected Revision", tool.subject));
    }
    if tool.label.is_some() || tool.unit.is_some() || tool.depth.is_some() || tool.font_size.is_some() {
        return Err("rect tool kept measurement or font properties".into());
    }
    if tool.color_index.is_none_or(|i| i >= markup::COLORS.len()) {
        return Err(format!("rect colour index {:?} is not in the palette", tool.color_index));
    }
    if tool.id.trim().is_empty() {
        return Err("rect tool has no id".into());
    }
    Ok(())
}

fn check_measure_tool(tool: &ChestTool) -> Result<(), String> {
    if tool.kind != ChestKind::MeasureArea {
        return Err(format!("measure tool kind {:?}, expected MeasureArea", tool.kind));
    }
    if tool.mode != ChestMode::Properties {
        return Err(format!("measure tool mode {:?}, expected Properties", tool.mode));
    }
    let want = [[-100.0, -50.0], [100.0, -50.0], [100.0, 50.0], [-100.0, 50.0]];
    match &tool.geometry {
        Some(Shape::Polygon(pts))
            if pts.len() == want.len()
                && pts.iter().zip(want).all(|(p, q)| near(p[0], q[0]) && near(p[1], q[1])) => {}
        other => return Err(format!("measure geometry {other:?}, expected the polygon centered on the origin")),
    }
    if !same_color(tool.color, [0.2, 0.6, 0.3]) {
        return Err(format!("measure color {:?}, expected [0.2,0.6,0.3]", tool.color));
    }
    if !near(tool.opacity, 0.9) || !near(tool.width, 1.5) {
        return Err(format!("measure opacity/width {}/{}, expected 0.9/1.5", tool.opacity, tool.width));
    }
    if tool.contents.as_deref() != Some("Floor area") {
        return Err(format!("measure contents {:?}, expected Floor area", tool.contents));
    }
    match &tool.fill_color {
        Some(c) if same_color(*c, [0.8, 0.8, 0.4]) => {}
        other => return Err(format!("measure fill {other:?}, expected [0.8,0.8,0.4]")),
    }
    if tool.subject.as_deref() != Some("Room") || tool.label.as_deref() != Some("Room") {
        return Err(format!(
            "measure subject/label {:?}/{:?}, expected Room/Room",
            tool.subject, tool.label
        ));
    }
    if tool.unit != Some(Unit::M) || !tool.depth.is_some_and(|d| near(d, 0.25)) {
        return Err(format!("measure unit/depth {:?}/{:?}, expected M/0.25", tool.unit, tool.depth));
    }
    if tool.font_size.is_some() {
        return Err("measure tool kept a font size".into());
    }
    if tool.color_index.is_none_or(|i| i >= markup::COLORS.len()) {
        return Err(format!("measure colour index {:?} is not in the palette", tool.color_index));
    }
    if tool.id.trim().is_empty() {
        return Err("measure tool has no id".into());
    }
    Ok(())
}

fn check_placed(rt: &Rt) -> Result<(), String> {
    let markups = page_markups(rt)?;
    if markups.len() != 3 {
        return Err(format!("page 0 has {} markups, expected two saved and one placed", markups.len()));
    }
    let found = markups.iter().find(|m| {
        matches!(&m.shape, Shape::Square(r)
            if near(r[0], PLACED[0]) && near(r[1], PLACED[1]) && near(r[2], PLACED[2]) && near(r[3], PLACED[3]))
    });
    let Some(placed) = found else {
        return Err(format!("no placed 200 by 200 rectangle at {PLACED:?}"));
    };
    if !same_color(placed.color, [0.95, 0.3, 0.25])
        || !near(placed.opacity, 0.8)
        || !near(placed.width, 3.0)
        || placed.contents.as_deref() != Some("Check opening")
        || placed.subject.as_deref() != Some("Revision")
        || placed.measure.is_some()
    {
        return Err(format!(
            "placed markup {:?} / {} / {} / {:?} / {:?} does not keep the tool's properties",
            placed.color, placed.opacity, placed.width, placed.contents, placed.subject
        ));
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

fn perform(rt: &mut Rt, action: Action, roundtrip: bool, bug_mode: bool) -> Result<(), String> {
    match action {
        Action::CheckDefault => {
            if edit::tool_chest::enabled(&rt.state) {
                return Err("the Tool Chest tab is visible by default".into());
            }
            if edit::tool_chest::shows(&rt.state) {
                return Err("the Tool Chest panel is shown by default".into());
            }
        }
        Action::ToggleOn => {
            edit::tool_chest::toggle(&mut rt.state);
            settle(rt);
            if !edit::tool_chest::enabled(&rt.state) || !edit::tool_chest::shows(&rt.state) {
                return Err("toggling the Tool Chest tab on left it disabled or hidden".into());
            }
        }
        Action::NewSet => create_set(rt, SET_A)?,
        Action::RenameSet => {
            open_set_menu(rt, 1)?;
            select_menu(rt, "chest-rename-set")?;
            if !edit::tool_chest::dialog_open(&rt.state) {
                return Err("Rename set opened no dialog".into());
            }
            rt.state.edit.tc.input = TextEdit::new(RENAMED_A);
            settle(rt);
            click(rt, "chest-dialog-ok")?;
            if edit::tool_chest::dialog_open(&rt.state) {
                return Err("Rename set left its dialog open".into());
            }
        }
        Action::NewSetTwo => create_set(rt, SET_B)?,
        Action::MoveUp => {
            open_set_menu(rt, 2)?;
            select_menu(rt, "chest-move-up")?;
        }
        Action::MoveDown => {
            open_set_menu(rt, 1)?;
            select_menu(rt, "chest-move-down")?;
        }
        Action::DeleteSet => {
            open_set_menu(rt, 2)?;
            select_menu(rt, "chest-delete-set")?;
        }
        Action::SaveRect => {
            let m = rect_markup();
            let direct = tool_from_markup(&m, Some("Revision box".into()), Some(4));
            if direct.name != "Revision box" || direct.color_index != Some(4) {
                return Err("tool_from_markup didn't keep the name or colour index".into());
            }
            check_rect_tool(&direct, ChestMode::Properties)?;
            add_picked_markup(rt, m)?;
            let chest = edit::tool_chest::chest_snapshot(&mut rt.state);
            let tool = chest
                .sets
                .get(1)
                .and_then(|set| set.tools.first())
                .ok_or("the saved rectangle tool is missing")?;
            check_rect_tool(tool, ChestMode::Properties)?;
            if tool.name.trim().is_empty() {
                return Err("the saved rectangle tool has no name".into());
            }
        }
        Action::SaveMeasure => {
            let m = measure_markup();
            let direct = tool_from_markup(&m, Some("Room takeoff".into()), Some(2));
            if direct.name != "Room takeoff" || direct.color_index != Some(2) {
                return Err("tool_from_markup didn't keep the measure tool's name or colour index".into());
            }
            check_measure_tool(&direct)?;
            add_picked_markup(rt, m)?;
            let chest = edit::tool_chest::chest_snapshot(&mut rt.state);
            let tool = chest
                .sets
                .get(1)
                .and_then(|set| set.tools.get(1))
                .ok_or("the saved measurement tool is missing")?;
            check_measure_tool(tool)?;
            if tool.name.trim().is_empty() {
                return Err("the saved measurement tool has no name".into());
            }
        }
        Action::ToggleDrawing | Action::ToggleProperties => {
            open_tile_menu(rt, 1, 0)?;
            if bug_mode {
                // The planted fault: the switch is picked but leaves the mode as it was.
                rt.state.own_menu = None;
                settle(rt);
            } else {
                select_menu(rt, "chest-switch-mode")?;
            }
        }
        Action::ActivateDrawing => {
            click(rt, "chest-tile-1-0")?;
            let chest = edit::tool_chest::chest_snapshot(&mut rt.state);
            let tool = chest
                .sets
                .get(1)
                .and_then(|set| set.tools.first())
                .ok_or("the rectangle tool is missing")?;
            if tool.mode != ChestMode::Drawing {
                return Err(format!("tool mode {:?}, expected Drawing before placing", tool.mode));
            }
            if !edit::tool_chest::placing(&rt.state) {
                return Err("clicking a Drawing tool did not start placing it".into());
            }
        }
        Action::Place => {
            let chest = edit::tool_chest::chest_snapshot(&mut rt.state);
            let tool = chest
                .sets
                .get(1)
                .and_then(|set| set.tools.first())
                .cloned()
                .ok_or("the rectangle tool is missing")?;
            let expected = markup_from_tool(&tool, AT, None, None);
            match expected.shape {
                Shape::Square(r)
                    if near(r[0], PLACED[0])
                        && near(r[1], PLACED[1])
                        && near(r[2], PLACED[2])
                        && near(r[3], PLACED[3]) => {}
                other => return Err(format!("markup_from_tool placed {other:?}, expected the centered rectangle at {AT:?}")),
            }
            if !edit::tool_chest::on_click(&mut rt.state, 0, AT) {
                return Err("clicking the page with the Drawing tool placed nothing".into());
            }
            settle(rt);
            if edit::tool_chest::placing(&rt.state) {
                return Err("placing stayed armed after a click".into());
            }
        }
        Action::ExportImport => {
            let chest = edit::tool_chest::chest_snapshot(&mut rt.state);
            let set = chest.sets.get(1).cloned().ok_or("no set to export")?;
            let json = export_set_json(&set)?;
            let value: serde_json::Value = serde_json::from_str(&json).map_err(|e| format!("exported set JSON: {e}"))?;
            if value.get("format").and_then(serde_json::Value::as_str) != Some("reader.tool-set")
                || value.get("version").and_then(serde_json::Value::as_u64) != Some(1)
            {
                return Err(format!("exported set has unexpected format or version: {value}"));
            }
            let mut imported = import_set_json(&json)?;
            if roundtrip && !imported.tools.is_empty() {
                // The planted fault: the roundtrip loses a tool.
                imported.tools.pop();
            }
            if imported.tools.len() != set.tools.len() {
                return Err(format!(
                    "imported set has {} tools, expected {}",
                    imported.tools.len(),
                    set.tools.len()
                ));
            }
            if imported.id.trim().is_empty() || imported.id == set.id {
                return Err("imported set kept the exported set's id".into());
            }
            let mut ids = HashSet::new();
            for (orig, tool) in set.tools.iter().zip(&imported.tools) {
                if tool.id.trim().is_empty() || tool.id == orig.id || !ids.insert(tool.id.clone()) {
                    return Err(format!("imported tool id {:?} was not renewed uniquely", tool.id));
                }
            }
            if canonical_set(&imported) != canonical_set(&set) {
                return Err("imported set differs from the exported set beyond its ids".into());
            }
        }
        Action::ReloadChest => {
            let chest = edit::tool_chest::chest_snapshot(&mut rt.state);
            let json = chest.to_json()?;
            let mut reloaded = ToolChest::from_json(&json)?;
            if roundtrip
                && let Some(set) = reloaded.sets.iter_mut().find(|set| !set.tools.is_empty())
            {
                // The planted fault: the chest loses a tool in the JSON roundtrip.
                set.tools.pop();
            }
            if reloaded != chest {
                return Err("ToolChest JSON did not reload the same sets and tools".into());
            }
            let loaded = ToolChest::load_or_default(Some(&json));
            if loaded != chest {
                return Err("load_or_default from the chest's JSON differs from the chest".into());
            }
        }
        Action::ToggleOff => {
            edit::tool_chest::toggle(&mut rt.state);
            settle(rt);
            if edit::tool_chest::enabled(&rt.state) || edit::tool_chest::shows(&rt.state) {
                return Err("toggling the Tool Chest tab off left it enabled or shown".into());
            }
        }
    }
    Ok(())
}

fn check(rt: &mut Rt, m: &Model) -> Result<(), String> {
    let enabled = edit::tool_chest::enabled(&rt.state);
    if enabled != m.enabled {
        return Err(format!("Tool Chest tab enabled {enabled}, expected {}", m.enabled));
    }
    let shows = edit::tool_chest::shows(&rt.state);
    if shows != m.enabled {
        return Err(format!("Tool Chest panel shown {shows}, expected {}", m.enabled));
    }
    let placing = edit::tool_chest::placing(&rt.state);
    if placing != m.placing {
        return Err(format!("Tool Chest placing {placing}, expected {}", m.placing));
    }
    let chest = edit::tool_chest::chest_snapshot(&mut rt.state);
    if chest.sets.len() != m.sets.len() {
        return Err(format!("chest has {} sets, expected {}", chest.sets.len(), m.sets.len()));
    }
    let mut ids = HashSet::new();
    for (i, set) in chest.sets.iter().enumerate() {
        if set.name != m.sets[i] {
            return Err(format!("set {i} is {:?}, expected {:?}", set.name, m.sets[i]));
        }
        if set.tools.len() != m.counts[i] {
            return Err(format!(
                "set {i} has {} tools, expected {}",
                set.tools.len(),
                m.counts[i]
            ));
        }
        if set.id.trim().is_empty() || !ids.insert(set.id.clone()) {
            return Err(format!("set {i} has an empty or duplicate id {:?}", set.id));
        }
        for tool in &set.tools {
            if tool.id.trim().is_empty() || !ids.insert(tool.id.clone()) {
                return Err(format!("set {i} has a tool with an empty or duplicate id {:?}", tool.id));
            }
        }
    }
    if m.saved_rect {
        let tool = chest
            .sets
            .get(1)
            .and_then(|set| set.tools.first())
            .ok_or("the saved rectangle tool is gone")?;
        check_rect_tool(tool, m.rect_mode.unwrap_or(ChestMode::Properties))?;
    }
    if m.saved_measure {
        let tool = chest
            .sets
            .get(1)
            .and_then(|set| set.tools.get(1))
            .ok_or("the saved measurement tool is gone")?;
        check_measure_tool(tool)?;
    }
    if m.placed {
        check_placed(rt)?;
    }
    if let Some(e) = &rt.state.edit.tc.error {
        return Err(format!("tool chest reported an error: {e}"));
    }
    Ok(())
}

pub(super) struct ToolChestHost;

impl Host for ToolChestHost {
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
                config::set("tool-chest", if bug_tab { Some(true) } else { None::<bool> });
                edit::tool_chest::load(&mut rt.state);
                settle(rt);
                Ok(super::Snap::default())
            }),
        )?;
        Ok(desktop)
    }

    fn act(&self, app: &mut Desktop, (action, m): Self::Action, ctx: &HostCtx) -> Result<(), Failure> {
        let roundtrip = ctx.bug.as_deref() == Some(BUG);
        let bug_mode = ctx.bug.as_deref() == Some(BUG_MODE);
        let label = format!("{HOST}/{action:?}");
        app.run(move |rt| {
            perform(rt, action, roundtrip, bug_mode)?;
            check(rt, &m)?;
            Ok(super::Snap::default())
        })
        .map(|_| ())
        .map_err(|e| Failure::assert(label, e))
    }
}

pub(super) struct ToolChestUi;

impl Test for ToolChestUi {
    type State = Model;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: HOST.into(),
            description: Some(
                "The tool chest sidebar panel: hidden by default and toggled on and off, sets created, renamed, reordered and deleted, markups saved as tools with centered geometry, Properties and Drawing modes switched from the tool menu, an exact copy placed on the page, a set exported and imported as JSON, and the whole chest reloaded from JSON".into(),
            ),
            max_steps: Some(25),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, ToolChestHost)
    }

    fn state(&self) -> Model {
        Model::default()
    }

    fn choices(&self, w: &World<'_, Model>) -> Vec<Choice<Action>> {
        match plan(w.state.step) {
            Some(action) => vec![Choice::exact(action)],
            None => Vec::new(),
        }
    }

    fn act(&self, w: &mut World<'_, Model>, action: Action) -> Result<(), Failure> {
        let m = &mut *w.state;
        if plan(m.step) != Some(action) {
            return Err(Failure::assert("tool-chest/plan", format!("step {} is not {action:?}", m.step)));
        }
        match action {
            Action::ToggleOn => m.enabled = true,
            Action::NewSet => {
                m.sets.push(SET_A.into());
                m.counts.push(0);
            }
            Action::RenameSet => {
                if let Some(name) = m.sets.get_mut(1) {
                    *name = RENAMED_A.into();
                }
            }
            Action::NewSetTwo => {
                m.sets.push(SET_B.into());
                m.counts.push(0);
            }
            Action::MoveUp | Action::MoveDown => {
                if m.sets.len() > 2 {
                    m.sets.swap(1, 2);
                    m.counts.swap(1, 2);
                }
            }
            Action::DeleteSet => {
                if m.sets.len() > 2 {
                    m.sets.remove(2);
                    m.counts.remove(2);
                }
            }
            Action::SaveRect => {
                if let Some(count) = m.counts.get_mut(1) {
                    *count += 1;
                }
                m.saved_rect = true;
                m.rect_mode = Some(ChestMode::Properties);
            }
            Action::SaveMeasure => {
                if let Some(count) = m.counts.get_mut(1) {
                    *count += 1;
                }
                m.saved_measure = true;
            }
            Action::ToggleDrawing => m.rect_mode = Some(ChestMode::Drawing),
            Action::ActivateDrawing => m.placing = true,
            Action::Place => {
                m.placing = false;
                m.placed = true;
            }
            Action::ToggleProperties => m.rect_mode = Some(ChestMode::Properties),
            Action::ToggleOff => m.enabled = false,
            Action::CheckDefault | Action::ExportImport | Action::ReloadChest => {}
        }
        m.step += 1;
        let after = m.clone();
        w.send(HOST, (action, after));
        Ok(())
    }
}
