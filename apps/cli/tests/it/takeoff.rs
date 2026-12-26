//! Measurement and take-off commands end to end: drawing scales, measurement annotations,
//! the take-off JSON and CSV tables, and their listing in `commands`.

use crate::common::*;
use serde_json::Value;
use std::path::{Path, PathBuf};

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

fn near(v: &Value, want: f64) {
    let got = v.as_f64().unwrap_or_else(|| panic!("not a number: {v}"));
    assert!((got - want).abs() < 1e-6, "{got} is not {want}");
}

fn blank(dir: &Path, name: &str) -> PathBuf {
    let f = dir.join(name);
    ok(&["create", "-o", s(&f), "--pages", "1", "--size", "letter"]);
    f
}

#[test]
fn scale_commands_set_show_and_clear() {
    let d = tmp("takeoff-scale");
    let f = blank(&d, "scale.pdf");

    let show = json(&["scale", "show", s(&f)]);
    assert_eq!(show["schema"], "reader.scale/1");
    assert_eq!(show["pages"][0]["calibrated"], false);
    assert!(show["pages"][0]["ratio"].is_null());

    ok(&["scale", "set", s(&f), "--in-place", "--ratio", "1/4 in = 1 ft"]);
    let show = json(&["scale", "show", s(&f)]);
    let p = &show["pages"][0];
    assert_eq!(p["calibrated"], true);
    assert_eq!(p["ratio"], "1/4\u{2033} = 1\u{2032}-0\u{2033}");
    assert_eq!(p["unit"], "ft");
    near(&p["units_per_pt"], 1.0 / 18.0);

    // Two-point calibration: 180 points stand for 10 feet, the same 1/18 foot per point.
    ok(&["scale", "set", s(&f), "--in-place", "--pts", "180", "--distance", "10", "--unit", "ft"]);
    let show = json(&["scale", "show", s(&f)]);
    let p = &show["pages"][0];
    assert_eq!(p["calibrated"], true);
    assert_eq!(p["ratio"], "1/4\u{2033} = 1\u{2032}-0\u{2033}");
    assert_eq!(p["unit"], "ft");
    near(&p["units_per_pt"], 1.0 / 18.0);

    ok(&["scale", "clear", s(&f), "--in-place"]);
    let show = json(&["scale", "show", s(&f)]);
    let p = &show["pages"][0];
    assert_eq!(p["calibrated"], false);
    assert!(p["ratio"].is_null());
    assert!(p["unit"].is_null());
    assert!(p["units_per_pt"].is_null());
}

#[test]
fn measure_add_forms_and_takeoff_json() {
    let d = tmp("takeoff-measure");
    let f = blank(&d, "measure.pdf");
    ok(&["scale", "set", s(&f), "--in-place", "--ratio", "1/4 in = 1 ft"]);

    // 108 points at 1/18 foot per point is 6 feet.
    ok(&["measure", "add", s(&f), "--in-place", "--kind", "length", "-p", "1", "--points", "72,100;180,100"]);
    // Two 72-point segments: 144 points, 8 feet.
    ok(&["measure", "add", s(&f), "--in-place", "--kind", "perimeter", "-p", "1", "--points", "72,200;144,200;144,272"]);
    // A 72 by 72 point square is 5184 square points, 16 square feet, 32 cubic feet at 2 feet deep.
    ok(&["measure", "add", s(&f), "--in-place", "--kind", "area", "-p", "1", "--points", "72,400;144,400;144,472;72,472", "--depth", "2"]);
    ok(&["measure", "add", s(&f), "--in-place", "--kind", "count", "-p", "1", "--points", "100,500", "--subject", "Doors"]);
    ok(&["measure", "add", s(&f), "--in-place", "--kind", "count", "-p", "1", "--points", "120,500", "--subject", "Doors"]);

    let t = json(&["takeoff", s(&f)]);
    assert_eq!(t["schema"], "reader.takeoff/1");
    assert_eq!(t["count"], 5);
    let rows = t["rows"].as_array().unwrap();
    assert_eq!(rows.len(), 5);

    let length = &rows[0];
    assert_eq!(length["page"], 1);
    assert_eq!(length["kind"], "length");
    assert_eq!(length["calibrated"], true);
    near(&length["value"], 6.0);
    assert_eq!(length["unit"], "ft");
    assert!(length["area"].is_null());
    assert!(length["volume"].is_null());

    let perimeter = &rows[1];
    assert_eq!(perimeter["kind"], "perimeter");
    near(&perimeter["value"], 8.0);
    assert_eq!(perimeter["unit"], "ft");
    assert!(perimeter["area"].is_null());

    let area = &rows[2];
    assert_eq!(area["kind"], "area");
    near(&area["value"], 16.0);
    assert_eq!(area["unit"], "ft^2");
    near(&area["area"], 16.0);
    assert_eq!(area["area_unit"], "ft^2");
    near(&area["volume"], 32.0);
    assert_eq!(area["volume_unit"], "ft^3");

    let first = &rows[3];
    assert_eq!(first["kind"], "count");
    assert_eq!(first["subject"], "Doors");
    assert_eq!(first["count"], 1);
    near(&first["value"], 1.0);
    let second = &rows[4];
    assert_eq!(second["kind"], "count");
    assert_eq!(second["subject"], "Doors");
    assert_eq!(second["count"], 2);
    near(&second["value"], 2.0);
}

#[test]
fn takeoff_csv_writes_rows_and_neutralizes_formulas() {
    let d = tmp("takeoff-csv");
    let f = blank(&d, "table.pdf");
    ok(&["scale", "set", s(&f), "--in-place", "--ratio", "1/4 in = 1 ft"]);
    ok(&["measure", "add", s(&f), "--in-place", "--kind", "length", "-p", "1", "--points", "72,100;180,100", "--subject", "Walls"]);
    ok(&["measure", "add", s(&f), "--in-place", "--kind", "length", "-p", "1", "--points", "72,160;144,160", "--subject", "=SUM(A1)"]);

    let csv = d.join("out.csv");
    ok(&["takeoff", s(&f), "--csv", s(&csv)]);
    let text = std::fs::read_to_string(&csv).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Page,Type,Subject,Label,Value,Unit,Area,Volume,Count,Author,Status,Color,Comments");
    assert_eq!(lines.len(), 3);

    let first: Vec<&str> = lines[1].split(',').collect();
    assert_eq!(first[0], "1");
    assert_eq!(first[1], "length");
    assert_eq!(first[2], "Walls");
    assert_eq!(first[4], "6");
    assert_eq!(first[5], "ft");

    let second: Vec<&str> = lines[2].split(',').collect();
    assert_eq!(second[1], "length");
    assert_eq!(second[2], "'=SUM(A1)");
    assert_eq!(second[4], "4");
    assert_eq!(second[5], "ft");
}

#[test]
fn scale_set_ratio_with_unit_converts_units_per_pt() {
    let d = tmp("takeoff-ratio-unit");
    let f = blank(&d, "metric.pdf");
    ok(&["scale", "set", s(&f), "--in-place", "--ratio", "1:100", "--unit", "mm"]);
    let show = json(&["scale", "show", s(&f)]);
    let p = &show["pages"][0];
    assert_eq!(p["calibrated"], true, "{show}");
    assert_eq!(p["unit"], "mm", "{show}");
    near(&p["units_per_pt"], 35.2777778);
    assert!((p["units_per_pt"].as_f64().unwrap() - 35.2777778).abs() < 1e-4, "{show}");
}

#[test]
fn takeoff_csv_refuses_to_overwrite_the_input() {
    let d = tmp("takeoff-same-csv");
    let f = blank(&d, "same.pdf");
    let before = std::fs::read(&f).unwrap();
    let out = run(&["takeoff", s(&f), "--csv", s(&f)]);
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert!(String::from_utf8_lossy(&out.stderr).contains("input file"), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read(&f).unwrap(), before, "takeoff overwrote its input PDF with CSV");
}

#[test]
fn measure_add_unit_on_calibrated_page_refuses() {
    let d = tmp("takeoff-calibrated-unit");
    let f = blank(&d, "cal.pdf");
    ok(&["scale", "set", s(&f), "--in-place", "--ratio", "1/4 in = 1 ft"]);
    let before = std::fs::read(&f).unwrap();
    let out = run(&[
        "measure",
        "add",
        s(&f),
        "--in-place",
        "--kind",
        "length",
        "-p",
        "1",
        "--points",
        "72,100;180,100",
        "--unit",
        "in",
    ]);
    assert_eq!(out.status.code(), Some(2), "{}", String::from_utf8_lossy(&out.stderr));
    assert_eq!(std::fs::read(&f).unwrap(), before, "a refused measurement changed the PDF");
}

#[test]
fn takeoff_all_markups_writes_csv_and_summary_pdf() {
    let d = tmp("takeoff-markup-summary");
    let f = blank(&d, "doc.pdf");
    ok(&["scale", "set", s(&f), "--in-place", "--ratio", "1/4 in = 1 ft"]);
    ok(&["measure", "add", s(&f), "--in-place", "--kind", "length", "-p", "1", "--points", "72,100;180,100", "--subject", "Walls"]);
    ok(&["annotate", "add", s(&f), "--in-place", "-p", "1", "--type", "square", "--box", "100,200,80,40", "--text", "Review note", "--subject", "General"]);

    let csv = d.join("markups.csv");
    let pdf = d.join("summary.pdf");
    ok(&["takeoff", s(&f), "--all-markups", "--csv", s(&csv), "--summary-pdf", s(&pdf)]);
    let text = std::fs::read_to_string(&csv).unwrap();
    let lines: Vec<&str> = text.lines().collect();
    assert_eq!(lines[0], "Page,Type,Subject,Label,Value,Unit,Area,Volume,Count,Author,Status,Color,Comments");
    assert_eq!(lines.len(), 3, "{text}");
    assert!(lines.iter().any(|l| l.contains("Walls") && l.contains("Length")), "{text}");
    assert!(lines.iter().any(|l| l.contains("Rectangle") && l.contains("Review note")), "{text}");

    let bytes = std::fs::read(&pdf).unwrap();
    assert!(bytes.starts_with(b"%PDF-"), "summary isn't a PDF");
    let info = json(&["info", s(&pdf)]);
    assert_eq!(info["page_count"], 1, "{info}");
}

#[test]
fn commands_lists_takeoff_scale_and_measure() {
    let cmds = json(&["commands"]);
    let list = cmds["commands"].as_array().unwrap();
    let names: Vec<&str> = list.iter().map(|c| c["name"].as_str().unwrap()).collect();
    for want in ["takeoff", "scale", "measure"] {
        assert!(names.contains(&want), "{want} missing from {names:?}");
    }
    let takeoff = list.iter().find(|c| c["name"] == "takeoff").unwrap();
    assert!(takeoff["outputs"].as_array().unwrap().iter().any(|o| o == "reader.takeoff/1"), "{takeoff}");
    let scale = list.iter().find(|c| c["name"] == "scale").unwrap();
    assert!(scale["outputs"].as_array().unwrap().iter().any(|o| o == "reader.scale/1"), "{scale}");
}
