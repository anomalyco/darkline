//! Saved tools integration: the starter set, set and tool editing, markup-to-tool geometry
//! normalization and reconstruction, palette JSON round-trips, and set export/import.

use reader_core::measure::{MeasureData, MeasureKind, Scale, Unit};
use reader_ops::edit::annots::{Markup, Shape};
use reader_ops::edit::tool_palette::{
    PaletteKind, PaletteMode, ToolPalette, export_set_json, import_set_json, markup_from_tool,
    starter_palette, tool_from_markup,
};
use std::collections::HashSet;

const PALETTE: [[f64; 3]; 6] = [
    [0.98, 0.80, 0.18],
    [0.24, 0.68, 0.36],
    [0.18, 0.49, 0.85],
    [0.56, 0.34, 0.82],
    [0.85, 0.22, 0.23],
    [0.12, 0.13, 0.15],
];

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

#[test]
fn starter_tool_palette_has_one_set_of_six_tools_with_real_palette_indices() {
    let palette = starter_palette();
    assert_eq!(palette.version, 1);
    assert_eq!(palette.sets.len(), 1);
    let set = &palette.sets[0];
    assert_eq!(set.id, "starter-review");
    assert_eq!(set.name, "Review & takeoff");
    assert!(!set.collapsed);
    assert_eq!(set.tools.len(), 6);

    let kinds = [
        PaletteKind::MeasureLength,
        PaletteKind::MeasureArea,
        PaletteKind::MeasureCount,
        PaletteKind::Note,
        PaletteKind::Rect,
        PaletteKind::Arrow,
    ];
    let expected_indices = [2, 1, 3, 0, 4, 4];
    let mut ids = HashSet::new();
    for (i, (tool, &want)) in set.tools.iter().zip(&expected_indices).enumerate() {
        assert!(ids.insert(tool.id.as_str()), "duplicate tool id {}", tool.id);
        assert!(!tool.id.trim().is_empty());
        assert!(!tool.name.trim().is_empty());
        assert_eq!(tool.kind, kinds[i]);
        assert_eq!(tool.mode, PaletteMode::Properties);
        let index = tool.color_index.expect("starter tool has a colour index");
        assert!(index < PALETTE.len(), "colour index {index} is not in the six-colour palette");
        assert_eq!(index, want);
        assert_eq!(tool.color, PALETTE[index]);
        assert!(tool.geometry.is_none());
    }
}

#[test]
fn set_crud_adds_renames_moves_collapses_and_removes() {
    let mut palette = starter_palette();
    let starter_id = palette.sets[0].id.clone();

    let added_id = palette.add_set("Site takeoff".into()).id.clone();
    assert_eq!(palette.sets.len(), 2);
    assert_ne!(added_id, starter_id);
    assert!(!added_id.trim().is_empty());
    assert_eq!(palette.sets[1].id, added_id);
    assert_eq!(palette.sets[1].name, "Site takeoff");
    assert!(!palette.sets[1].collapsed);
    assert!(palette.sets[1].tools.is_empty());

    assert!(palette.rename_set(&added_id, "Renamed takeoff".into()));
    assert_eq!(palette.sets[1].name, "Renamed takeoff");
    assert!(!palette.rename_set("missing-set", "No set".into()));

    assert!(palette.move_set(&added_id, true));
    assert_eq!(palette.sets[0].id, added_id);
    assert_eq!(palette.sets[1].id, starter_id);
    assert!(!palette.move_set(&added_id, true), "top set cannot move up");

    let second_id = palette.add_set("Second set".into()).id.clone();
    assert_eq!(palette.sets.len(), 3);
    assert_eq!(palette.sets[2].id, second_id);
    assert!(palette.move_set(&added_id, false));
    assert_eq!(palette.sets[0].id, starter_id);
    assert_eq!(palette.sets[1].id, added_id);
    assert_eq!(palette.sets[2].id, second_id);
    assert!(!palette.move_set(&second_id, false), "bottom set cannot move down");
    assert!(!palette.move_set("missing-set", true));
    assert!(!palette.move_set("missing-set", false));

    assert!(!palette.sets[1].collapsed);
    assert!(palette.toggle_set(&added_id));
    assert!(palette.sets[1].collapsed);
    assert!(palette.toggle_set(&added_id));
    assert!(!palette.sets[1].collapsed);
    assert!(!palette.toggle_set("missing-set"));

    assert!(palette.remove_set(&second_id));
    assert_eq!(palette.sets.len(), 2);
    assert!(!palette.remove_set(&second_id));
    assert!(palette.remove_set(&added_id));
    assert_eq!(palette.sets.len(), 1);
    assert_eq!(palette.sets[0].id, starter_id);
}

#[test]
fn tool_crud_adds_renames_toggles_duplicates_and_removes() {
    let mut palette = starter_palette();
    let set_id = palette.sets[0].id.clone();
    let initial = palette.sets[0].tools.len();

    let mut extra = palette.sets[0].tools[0].clone();
    extra.id = "custom-tool".into();
    extra.name = "Custom tool".into();
    extra.mode = PaletteMode::Properties;
    assert!(palette.add_tool(&set_id, extra.clone()));
    assert_eq!(palette.sets[0].tools.len(), initial + 1);
    assert_eq!(palette.find_tool(&set_id, "custom-tool"), Some(&extra));
    assert!(!palette.add_tool("missing-set", extra));

    assert!(palette.rename_tool(&set_id, "custom-tool", "Renamed tool".into()));
    assert_eq!(
        palette.find_tool(&set_id, "custom-tool").map(|tool| tool.name.as_str()),
        Some("Renamed tool")
    );
    assert!(!palette.rename_tool(&set_id, "missing-tool", "No tool".into()));
    assert!(!palette.rename_tool("missing-set", "custom-tool", "No tool".into()));

    assert!(palette.toggle_tool_mode(&set_id, "custom-tool"));
    assert_eq!(
        palette.find_tool(&set_id, "custom-tool").map(|tool| tool.mode),
        Some(PaletteMode::Drawing)
    );
    assert!(palette.toggle_tool_mode(&set_id, "custom-tool"));
    assert_eq!(
        palette.find_tool(&set_id, "custom-tool").map(|tool| tool.mode),
        Some(PaletteMode::Properties)
    );
    assert!(!palette.toggle_tool_mode(&set_id, "missing-tool"));

    let copy_id = palette.duplicate_tool(&set_id, "custom-tool").expect("duplicate id");
    assert_ne!(copy_id, "custom-tool");
    assert!(!copy_id.trim().is_empty());
    let mut expected = palette.find_tool(&set_id, "custom-tool").expect("source tool").clone();
    expected.id = copy_id.clone();
    let tools = &palette.sets[0].tools;
    let pos = tools.iter().position(|tool| tool.id == "custom-tool").expect("source position");
    assert_eq!(tools[pos + 1], expected);
    assert!(palette.duplicate_tool(&set_id, "missing-tool").is_none());

    assert!(palette.remove_tool(&set_id, &copy_id));
    assert_eq!(palette.sets[0].tools.len(), initial + 1);
    assert!(palette.find_tool(&set_id, &copy_id).is_none());
    assert!(!palette.remove_tool(&set_id, &copy_id));
    assert!(!palette.remove_tool("missing-set", "custom-tool"));
    assert!(palette.remove_tool(&set_id, "custom-tool"));
    assert_eq!(palette.sets[0].tools.len(), initial);
}

#[test]
fn tool_from_markup_normalizes_geometry_and_reconstructs_it_at_target() {
    let markup = rect_markup();
    let mut tool = tool_from_markup(&markup, Some("Revision box".into()), Some(4));
    assert!(!tool.id.trim().is_empty());
    assert_eq!(tool.name, "Revision box");
    assert_eq!(tool.kind, PaletteKind::Rect);
    assert_eq!(tool.mode, PaletteMode::Properties);
    assert_eq!(tool.color, markup.color);
    assert_eq!(tool.color_index, Some(4));
    assert_eq!(tool.opacity, markup.opacity);
    assert_eq!(tool.width, markup.width);
    assert_eq!(tool.contents, markup.contents);
    assert_eq!(tool.fill_color, markup.fill_color);
    assert_eq!(tool.subject, markup.subject);
    assert_eq!(tool.label, None);
    assert_eq!(tool.unit, None);
    assert_eq!(tool.depth, None);
    assert_eq!(tool.font_size, None);
    match tool.geometry.as_ref() {
        Some(Shape::Square(r)) => assert_eq!(*r, [-100.0, -100.0, 100.0, 100.0]),
        other => panic!("expected centered square, got {other:?}"),
    }

    let unnamed = tool_from_markup(&markup, None, None);
    assert_eq!(unnamed.name, "Rectangle");
    assert_eq!(unnamed.color_index, None);

    tool.mode = PaletteMode::Drawing;
    let at = [300.0, 400.0];
    let placed = markup_from_tool(&tool, at, None, None);
    assert_eq!(placed.shape, Shape::Square([200.0, 300.0, 400.0, 500.0]));
    assert_eq!(placed.color, markup.color);
    assert_eq!(placed.opacity, markup.opacity);
    assert_eq!(placed.width, markup.width);
    assert_eq!(placed.contents, markup.contents);
    assert_eq!(placed.fill_color, markup.fill_color);
    assert_eq!(placed.subject, markup.subject);
    assert!(placed.measure.is_none());
    assert!(placed.dash.is_empty());
    assert!(placed.author.is_none());
    assert!(placed.in_reply_to.is_none());
}

#[test]
fn measurement_tool_keeps_measure_data_depth_and_count_index() {
    let scale = Scale::uncalibrated(Unit::M);
    let markup = Markup {
        shape: Shape::Circle([70.0, 90.0, 90.0, 110.0]),
        color: [0.2, 0.6, 0.3],
        opacity: 0.9,
        width: 1.5,
        contents: Some("Door A".into()),
        subject: Some("Door".into()),
        measure: Some(MeasureData {
            kind: MeasureKind::Count,
            scale: Some(scale.clone()),
            unit: Unit::Cm,
            depth: Some(0.25),
            label: Some("Door".into()),
            count_index: Some(3),
        }),
        ..Default::default()
    };
    let mut tool = tool_from_markup(&markup, Some("Door count".into()), Some(2));
    assert_eq!(tool.kind, PaletteKind::MeasureCount);
    assert_eq!(tool.name, "Door count");
    assert_eq!(tool.color_index, Some(2));
    assert_eq!(tool.label.as_deref(), Some("Door"));
    assert_eq!(tool.unit, Some(Unit::Cm));
    assert_eq!(tool.depth, Some(0.25));
    assert_eq!(tool.font_size, None);
    match tool.geometry.as_ref() {
        Some(Shape::Circle(r)) => assert_eq!(*r, [-10.0, -10.0, 10.0, 10.0]),
        other => panic!("expected centered circle, got {other:?}"),
    }

    tool.mode = PaletteMode::Drawing;
    let placed = markup_from_tool(&tool, [250.0, 350.0], Some(&scale), Some(7));
    assert_eq!(placed.shape, Shape::Circle([240.0, 340.0, 260.0, 360.0]));
    let data = placed.measure.as_ref().expect("measurement data");
    assert_eq!(data.kind, MeasureKind::Count);
    assert_eq!(data.scale.as_ref(), Some(&scale));
    assert_eq!(data.unit, Unit::M);
    assert!((data.depth.unwrap() - 0.0025).abs() < 1e-12);
    assert_eq!(data.label.as_deref(), Some("Door"));
    assert_eq!(data.count_index, Some(7));
    assert_eq!(placed.contents.as_deref(), Some("7"));

    let area_markup = Markup {
        shape: Shape::Square([10.0, 20.0, 30.0, 40.0]),
        color: [0.3, 0.4, 0.5],
        measure: Some(MeasureData {
            kind: MeasureKind::Area,
            scale: None,
            unit: Unit::Ft,
            depth: Some(0.1),
            label: Some("Room".into()),
            count_index: Some(4),
        }),
        ..Default::default()
    };
    let area_tool = tool_from_markup(&area_markup, None, None);
    assert_eq!(area_tool.kind, PaletteKind::MeasureArea);
    assert_eq!(area_tool.name, "Area");
    assert_eq!(area_tool.unit, Some(Unit::Ft));
    assert_eq!(area_tool.depth, Some(0.1));
    assert_eq!(area_tool.label.as_deref(), Some("Room"));
    let placed_area = markup_from_tool(&area_tool, [50.0, 60.0], Some(&scale), Some(9));
    let data = placed_area.measure.as_ref().expect("area measure data");
    assert_eq!(data.kind, MeasureKind::Area);
    assert_eq!(data.unit, Unit::M);
    assert!((data.depth.unwrap() - 0.03048).abs() < 1e-9);
    assert_eq!(data.label.as_deref(), Some("Room"));
    assert_eq!(data.count_index, None);
    assert!(placed_area.contents.as_deref().is_some_and(|c| c.starts_with("Room\n")), "contents: {:?}", placed_area.contents);
}

#[test]
fn tool_palette_json_round_trips_and_set_export_import_renews_ids() {
    let mut palette = starter_palette();
    let set_id = palette.add_set("Exported set".into()).id.clone();
    let mut rect = tool_from_markup(&rect_markup(), Some("Revision box".into()), Some(4));
    rect.mode = PaletteMode::Drawing;
    let measure = tool_from_markup(
        &Markup {
            shape: Shape::Circle([0.0, 0.0, 20.0, 20.0]),
            color: [0.4, 0.5, 0.6],
            opacity: 1.0,
            width: 1.0,
            measure: Some(MeasureData {
                kind: MeasureKind::Count,
                scale: Some(Scale::uncalibrated(Unit::M)),
                unit: Unit::M,
                depth: Some(0.5),
                label: Some("Door".into()),
                count_index: Some(2),
            }),
            ..Default::default()
        },
        Some("Door count".into()),
        Some(2),
    );
    assert!(palette.add_tool(&set_id, rect));
    assert!(palette.add_tool(&set_id, measure));
    assert!(palette.toggle_set(&set_id));
    assert_eq!(palette.sets.len(), 2);

    let json = palette.to_json().expect("serialize tool palette");
    let reloaded = ToolPalette::from_json(&json).expect("parse tool palette");
    assert_eq!(reloaded, palette);
    assert_eq!(ToolPalette::load_or_default(Some(&json)), palette);
    assert_eq!(ToolPalette::load_or_default(None), starter_palette());
    assert_eq!(ToolPalette::load_or_default(Some("not json")), starter_palette());

    assert!(ToolPalette::from_json("not json").is_err());
    let mut bad_version: serde_json::Value = serde_json::from_str(&json).expect("palette JSON value");
    bad_version["version"] = serde_json::json!(0);
    assert!(ToolPalette::from_json(&bad_version.to_string()).is_err());
    let mut empty_set: serde_json::Value = serde_json::from_str(&json).expect("palette JSON value");
    empty_set["sets"][0]["id"] = serde_json::json!(" ");
    assert!(ToolPalette::from_json(&empty_set.to_string()).is_err());
    let mut empty_tool: serde_json::Value = serde_json::from_str(&json).expect("palette JSON value");
    empty_tool["sets"][0]["tools"][0]["id"] = serde_json::json!("");
    assert!(ToolPalette::from_json(&empty_tool.to_string()).is_err());
    let mut bad_palette_version: serde_json::Value = serde_json::from_str(&json).expect("palette JSON value");
    bad_palette_version["version"] = serde_json::json!(2);
    assert!(ToolPalette::from_json(&bad_palette_version.to_string()).is_err());
    let mut huge_color: serde_json::Value = serde_json::from_str(&json).expect("palette JSON value");
    huge_color["sets"][0]["tools"][0]["color"] = serde_json::json!([1e308, 0.0, 0.0]);
    assert!(ToolPalette::from_json(&huge_color.to_string()).is_err());
    let mut bad_index: serde_json::Value = serde_json::from_str(&json).expect("palette JSON value");
    bad_index["sets"][0]["tools"][0]["color_index"] = serde_json::json!(99);
    assert!(ToolPalette::from_json(&bad_index.to_string()).is_err());
    let mut empty_set_name: serde_json::Value = serde_json::from_str(&json).expect("palette JSON value");
    empty_set_name["sets"][0]["name"] = serde_json::json!(" ");
    assert!(ToolPalette::from_json(&empty_set_name.to_string()).is_err());
    let mut empty_tool_name: serde_json::Value = serde_json::from_str(&json).expect("palette JSON value");
    empty_tool_name["sets"][0]["tools"][0]["name"] = serde_json::json!(" ");
    assert!(ToolPalette::from_json(&empty_tool_name.to_string()).is_err());
    let mut duplicate_set_id: serde_json::Value = serde_json::from_str(&json).expect("palette JSON value");
    duplicate_set_id["sets"][1]["id"] = duplicate_set_id["sets"][0]["id"].clone();
    assert!(ToolPalette::from_json(&duplicate_set_id.to_string()).is_err());
    let mut duplicate_tool_id: serde_json::Value = serde_json::from_str(&json).expect("palette JSON value");
    duplicate_tool_id["sets"][1]["tools"][1]["id"] = duplicate_tool_id["sets"][1]["tools"][0]["id"].clone();
    assert!(ToolPalette::from_json(&duplicate_tool_id.to_string()).is_err());
    assert!(ToolPalette::from_json(&" ".repeat(reader_ops::edit::tool_palette::MAX_PALETTE_JSON_BYTES + 1)).is_err());

    let exported_set = palette.sets[1].clone();
    let set_json = export_set_json(&exported_set).expect("export set");
    let value: serde_json::Value = serde_json::from_str(&set_json).expect("export JSON value");
    assert_eq!(value.get("format").and_then(serde_json::Value::as_str), Some("reader.tool-set"));
    assert_eq!(value.get("version").and_then(serde_json::Value::as_u64), Some(1));

    let imported = import_set_json(&set_json).expect("import set");
    assert!(!imported.id.trim().is_empty());
    assert_ne!(imported.id, exported_set.id);
    assert_eq!(imported.name, exported_set.name);
    assert_eq!(imported.collapsed, exported_set.collapsed);
    assert_eq!(imported.tools.len(), exported_set.tools.len());
    let mut seen = HashSet::new();
    seen.insert(imported.id.clone());
    for (orig, tool) in exported_set.tools.iter().zip(&imported.tools) {
        assert!(!tool.id.trim().is_empty());
        assert_ne!(tool.id, orig.id);
        assert!(seen.insert(tool.id.clone()), "tool id {:?} was reused", tool.id);
    }
    let mut normalized = imported.clone();
    normalized.id = exported_set.id.clone();
    for (tool, orig) in normalized.tools.iter_mut().zip(&exported_set.tools) {
        tool.id = orig.id.clone();
    }
    assert_eq!(normalized, exported_set);

    let imported_again = import_set_json(&set_json).expect("second import");
    assert_ne!(imported_again.id, imported.id);
    for (first, second) in imported.tools.iter().zip(&imported_again.tools) {
        assert_ne!(first.id, second.id);
    }

    assert!(import_set_json("not json").is_err());
    assert!(import_set_json("{}").is_err());
    let mut wrong_format: serde_json::Value = serde_json::from_str(&set_json).expect("set JSON value");
    wrong_format["format"] = serde_json::json!("reader.other-set");
    assert!(import_set_json(&wrong_format.to_string()).is_err());
    let mut wrong_version: serde_json::Value = serde_json::from_str(&set_json).expect("set JSON value");
    wrong_version["version"] = serde_json::json!(2);
    assert!(import_set_json(&wrong_version.to_string()).is_err());
    let mut bad_import_name: serde_json::Value = serde_json::from_str(&set_json).expect("set JSON value");
    bad_import_name["set"]["tools"][0]["name"] = serde_json::json!(" ");
    assert!(import_set_json(&bad_import_name.to_string()).is_err());
    let mut bad_import_coord: serde_json::Value = serde_json::from_str(&set_json).expect("set JSON value");
    bad_import_coord["set"]["tools"][0]["color"] = serde_json::json!([1e308, 0.0, 0.0]);
    assert!(import_set_json(&bad_import_coord.to_string()).is_err());
    let mut bad_import_duplicate: serde_json::Value = serde_json::from_str(&set_json).expect("set JSON value");
    bad_import_duplicate["set"]["tools"][1]["id"] = bad_import_duplicate["set"]["tools"][0]["id"].clone();
    assert!(import_set_json(&bad_import_duplicate.to_string()).is_err());
    assert!(import_set_json(&" ".repeat(reader_ops::edit::tool_palette::MAX_PALETTE_JSON_BYTES + 1)).is_err());
}

#[test]
fn rejects_excessive_empty_ink_strokes() {
    let empty_strokes = vec!["[]"; 10_001].join(",");
    let json = format!(
        r#"{{"format":"reader.tool-set","version":1,"set":{{"id":"s","name":"S","tools":[{{"id":"t","name":"T","kind":"Ink","color":[0,0,0],"geometry":{{"Ink":[{empty_strokes}]}}}}]}}}} "#
    );
    assert!(import_set_json(&json).is_err(), "expected > MAX_VERTICES empty ink strokes to be rejected");
}
