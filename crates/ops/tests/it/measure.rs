//! Measurement integration: page scale viewports, presets and calibration, measurement
//! annotations and their rendering, recalculation on scale changes, and take-off CSV export.

use reader_core::measure::{PRESETS, AnnotStatus, MeasureData, MeasureKind, Scale, Unit};
use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::measure::{self, TakeoffRow};
use reader_ops::edit::{self, EditDoc, Op, OpResult, SaveMode, SaveOptions};
use reader_ops::pdf::{Dict, Obj};
use std::sync::Arc;

fn build_pdf(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offsets = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offsets.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let xref = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offsets {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn pages_pdf(page_count: usize, first_page_extra: &str) -> Vec<u8> {
    let mut objs = Vec::new();
    objs.push("<< /Type /Catalog /Pages 2 0 R >>".to_string());
    let kids = (0..page_count).map(|i| format!("{} 0 R", i + 3)).collect::<Vec<_>>().join(" ");
    objs.push(format!("<< /Type /Pages /Kids [{kids}] /Count {page_count} /MediaBox [0 0 300 400] >>"));
    let contents = 3 + page_count;
    for i in 0..page_count {
        let extra = if i == 0 { first_page_extra } else { "" };
        objs.push(format!("<< /Type /Page /Parent 2 0 R /Contents {contents} 0 R {extra} >>"));
    }
    objs.push("<< /Length 0 >>\nstream\n\nendstream".to_string());
    build_pdf(&objs)
}

fn blank_pages(page_count: usize) -> Vec<u8> {
    pages_pdf(page_count, "")
}

fn open(bytes: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, None).unwrap()
}

fn add_markup(d: &mut EditDoc, page: usize, markup: Markup, id: &str) {
    d.apply(Op::AddMarkup { page, markup, id: id.into(), date: "D:20261224000000Z".into() }).unwrap();
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * b.abs().max(1.0)
}

fn assert_scale(got: &Scale, want: &Scale) {
    assert_eq!(got.unit, want.unit, "unit");
    assert!(close(got.units_per_pt, want.units_per_pt), "units_per_pt: got {}, want {}", got.units_per_pt, want.units_per_pt);
    assert_eq!(got.ratio_label, want.ratio_label, "ratio label");
}

fn page_vps(d: &EditDoc, page: usize) -> Vec<Obj> {
    let Some(pr) = d.page(page).ok() else { return Vec::new() };
    let Some(pd) = d.get_dict(pr) else { return Vec::new() };
    d.dget(&pd, b"VP").and_then(|o| o.as_array().cloned()).unwrap_or_default()
}

fn vp_named(d: &EditDoc, page: usize, name: &[u8]) -> Option<Dict> {
    for value in page_vps(d, page) {
        let obj = d.resolve(&value);
        let Some(vp) = obj.as_dict() else { continue };
        let named = match d.dget(vp, b"Name") {
            Some(Obj::Str(s)) => s.as_slice() == name,
            Some(Obj::Name(n)) => n.as_slice() == name,
            _ => false,
        };
        if named {
            return Some(vp.clone());
        }
    }
    None
}

fn measurement_line(subject: &str) -> Markup {
    Markup {
        shape: Shape::Line {
            from: [20.0, 40.0],
            to: [92.0, 40.0],
            start_end: LineEnding::None,
            end_end: LineEnding::None,
        },
        subject: Some(subject.into()),
        measure: Some(MeasureData {
            kind: MeasureKind::Length,
            scale: None,
            unit: Unit::M,
            depth: None,
            label: None,
            count_index: None,
        }),
        ..Markup::default()
    }
}

#[test]
fn page_scale_round_trips_through_both_save_modes_and_keeps_other_viewports() {
    let existing = "/VP [<< /Type /Viewport /Name (Existing) /BBox [10 20 110 220] >>]";
    let source = pages_pdf(1, existing);
    let scale = Scale::parse_ratio("1:100").unwrap();

    for mode in [SaveMode::Incremental, SaveMode::Rewrite] {
        let mut d = open(&source);
        d.apply(Op::SetPageScale { pages: vec![0], scale: Some(scale.clone()), date: "D:20261224000000Z".into() }).unwrap();
        let bytes = d.to_bytes(&SaveOptions { mode, ..Default::default() }).unwrap();
        if mode == SaveMode::Incremental {
            assert!(bytes.starts_with(&source), "incremental save did not append");
        }

        let saved = open(&bytes);
        let found = measure::page_scale(&saved, 0).expect("EditDoc page scale");
        assert_scale(&found, &scale);

        let core = Document::from_bytes(bytes.clone(), None).unwrap();
        let core_scale = core.page_scale(0).expect("Document page scale");
        assert_scale(&core_scale, &scale);

        let vps = page_vps(&saved, 0);
        assert_eq!(vps.len(), 2, "scale viewport missing beside the existing one");

        let kept = vp_named(&saved, 0, b"Existing").expect("existing viewport was lost");
        assert_eq!(kept.name(b"Type"), Some("Viewport".as_bytes()));
        let bbox = saved.dget(&kept, b"BBox").unwrap();
        let vals: Vec<f64> = bbox.as_array().unwrap().iter().filter_map(|v| saved.resolve(v).as_f64()).collect();
        assert_eq!(vals.as_slice(), &[10.0, 20.0, 110.0, 220.0]);

        let scale_vp = vp_named(&saved, 0, b"Page Scale").expect("scale viewport missing");
        assert_eq!(scale_vp.name(b"Type"), Some("Viewport".as_bytes()));
        let measure_dict = saved.dget(&scale_vp, b"Measure").expect("viewport Measure missing");
        let measure_dict = measure_dict.as_dict().expect("viewport Measure is not a dictionary");
        assert_eq!(measure_dict.name(b"Type"), Some("Measure".as_bytes()));
        assert_eq!(measure_dict.name(b"Subtype"), Some("RL".as_bytes()));
        assert!(matches!(saved.dget(measure_dict, b"R"), Some(Obj::Str(s)) if s.as_slice() == "1:100".as_bytes()));
        let x = saved.dget(measure_dict, b"X").expect("Measure X missing");
        let first = saved.resolve(x.as_array().unwrap().first().unwrap());
        let fmt = first.as_dict().expect("Measure X format missing");
        assert!(close(fmt.get(b"C").unwrap().as_f64().unwrap(), found.units_per_pt));
        assert!(matches!(fmt.get(b"U"), Some(Obj::Str(s)) if s.as_slice() == "m".as_bytes()));
        // ISO 32000-1 Table 262: /D and /A convert from the leading /X unit (and its square), so /C is 1.
        for key in [b"D".as_slice(), b"A".as_slice()] {
            let arr = saved.dget(measure_dict, key).expect("Measure D/A missing");
            let entry = saved.resolve(arr.as_array().unwrap().first().unwrap());
            let c = entry.as_dict().unwrap().get(b"C").unwrap().as_f64().unwrap();
            assert!(close(c, 1.0), "expected /C = 1.0 for {:?}, got {c}", std::str::from_utf8(key));
        }

        let mut cleared = saved;
        cleared.apply(Op::SetPageScale { pages: vec![0], scale: None, date: "D:20261224000000Z".into() }).unwrap();
        let cleared_bytes = cleared.to_bytes(&SaveOptions { mode, ..Default::default() }).unwrap();
        let reopened = open(&cleared_bytes);
        assert!(measure::page_scale(&reopened, 0).is_none());
        let core = Document::from_bytes(cleared_bytes, None).unwrap();
        assert!(core.page_scale(0).is_none());
        assert!(vp_named(&reopened, 0, b"Page Scale").is_none());
        assert!(vp_named(&reopened, 0, b"Existing").is_some(), "clearing the scale removed the unrelated viewport");
        assert_eq!(page_vps(&reopened, 0).len(), 1);
    }
}

#[test]
fn presets_and_calibration_cover_valid_and_invalid_scales() {
    assert_eq!(PRESETS.len(), 9);
    let source = blank_pages(1);

    for p in PRESETS {
        let scale = Scale::from_preset(p);
        assert!(scale.is_valid());
        for spec in [p.id, p.ascii, p.label] {
            let parsed = Scale::parse_ratio(spec).unwrap_or_else(|| panic!("cannot parse {spec}"));
            assert_eq!(parsed.unit, p.unit, "{spec}");
            assert!(close(parsed.units_per_pt, p.units_per_pt), "{spec}");
        }
        let mut d = open(&source);
        d.apply(Op::SetPageScale { pages: vec![0], scale: Some(scale.clone()), date: "D:20261224000000Z".into() }).unwrap();
        let bytes = d.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap();
        let saved = open(&bytes);
        let found = measure::page_scale(&saved, 0).unwrap_or_else(|| panic!("preset {} not saved", p.id));
        assert_eq!(found.unit, scale.unit, "{}", p.id);
        assert!(close(found.units_per_pt, scale.units_per_pt), "{}", p.id);
        assert_eq!(found.ratio_label, scale.ratio_label, "{}", p.id);
    }

    let calibrated = Scale::from_calibration(72.0, 36.0, Unit::In).expect("valid calibration");
    assert_eq!(calibrated.unit, Unit::In);
    assert!(close(calibrated.units_per_pt, 0.5));
    assert_eq!(calibrated.ratio_label, "1:36");
    let mut d = open(&source);
    d.apply(Op::SetPageScale { pages: vec![0], scale: Some(calibrated.clone()), date: "D:20261224000000Z".into() }).unwrap();
    let bytes = d.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap();
    let saved = open(&bytes);
    let found = measure::page_scale(&saved, 0).expect("calibrated page scale");
    assert_scale(&found, &calibrated);

    for (pt, real) in [
        (0.0, 10.0),
        (-1.0, 10.0),
        (10.0, 0.0),
        (10.0, -1.0),
        (f64::NAN, 10.0),
        (10.0, f64::NAN),
    ] {
        assert!(Scale::from_calibration(pt, real, Unit::In).is_none(), "accepted {pt}, {real}");
    }

    for units in [0.0, -1.0, f64::NAN, f64::INFINITY] {
        let bad = Scale { units_per_pt: units, unit: Unit::In, ratio_label: String::new() };
        let mut d = open(&source);
        assert!(d.apply(Op::SetPageScale { pages: vec![0], scale: Some(bad), date: "D:20261224000000Z".into() }).is_err(), "accepted invalid scale {units}");
        assert!(measure::page_scale(&d, 0).is_none());
    }
}

#[test]
fn measurement_kinds_round_trip_and_render() {
    let scale = Scale::parse_ratio("1:100").unwrap();
    let mut d = open(&blank_pages(1));

    add_markup(&mut d, 0, Markup {
        shape: Shape::Line {
            from: [20.0, 50.0],
            to: [92.0, 50.0],
            start_end: LineEnding::None,
            end_end: LineEnding::None,
        },
        color: [0.1, 0.2, 0.3],
        width: 1.5,
        contents: Some("length comment".into()),
        subject: Some("Wall length".into()),
        author: Some("Tester".into()),
        status: AnnotStatus::Accepted,
        measure: Some(MeasureData {
            kind: MeasureKind::Length,
            scale: Some(scale.clone()),
            unit: Unit::M,
            depth: None,
            label: Some("L1".into()),
            count_index: None,
        }),
        ..Markup::default()
    }, "m-length");

    add_markup(&mut d, 0, Markup {
        shape: Shape::PolyLine(vec![[20.0, 80.0], [80.0, 80.0], [80.0, 140.0]]),
        color: [0.2, 0.3, 0.4],
        width: 1.5,
        contents: Some("perimeter comment".into()),
        subject: Some("Room perimeter".into()),
        author: Some("Tester".into()),
        status: AnnotStatus::Accepted,
        measure: Some(MeasureData {
            kind: MeasureKind::Perimeter,
            scale: Some(scale.clone()),
            unit: Unit::M,
            depth: None,
            label: Some("P1".into()),
            count_index: None,
        }),
        ..Markup::default()
    }, "m-perimeter");

    add_markup(&mut d, 0, Markup {
        shape: Shape::Polygon(vec![[20.0, 180.0], [120.0, 180.0], [120.0, 280.0], [20.0, 280.0]]),
        color: [0.3, 0.4, 0.5],
        width: 1.5,
        contents: Some("area comment".into()),
        subject: Some("Floor area".into()),
        author: Some("Tester".into()),
        status: AnnotStatus::Accepted,
        measure: Some(MeasureData {
            kind: MeasureKind::Area,
            scale: Some(scale.clone()),
            unit: Unit::M,
            depth: Some(2.0),
            label: Some("A1".into()),
            count_index: None,
        }),
        ..Markup::default()
    }, "m-area");

    let count_markup = |subject: &str, index: u32, rect: [f64; 4], comment: &str| Markup {
        shape: Shape::Square(rect),
        color: [0.5, 0.2, 0.1],
        width: 1.0,
        contents: Some(comment.into()),
        subject: Some(subject.into()),
        author: Some("Tester".into()),
        status: AnnotStatus::Accepted,
        measure: Some(MeasureData {
            kind: MeasureKind::Count,
            scale: Some(scale.clone()),
            unit: Unit::M,
            depth: None,
            label: None,
            count_index: Some(index),
        }),
        ..Markup::default()
    };

    let door_one = measure::next_count_index(&d, "Door");
    assert_eq!(door_one, 1);
    add_markup(&mut d, 0, count_markup("Door", door_one, [200.0, 20.0, 220.0, 40.0], "first door"), "c-door-1");
    let door_two = measure::next_count_index(&d, "Door");
    assert_eq!(door_two, 2);
    add_markup(&mut d, 0, count_markup("Door", door_two, [200.0, 60.0, 220.0, 80.0], "second door"), "c-door-2");
    let window_one = measure::next_count_index(&d, " Window ");
    assert_eq!(window_one, 1);
    add_markup(&mut d, 0, count_markup("Window", window_one, [200.0, 100.0, 220.0, 120.0], "first window"), "c-window-1");
    assert_eq!(measure::next_count_index(&d, " door "), 3);
    assert_eq!(measure::next_count_index(&d, "Window"), 2);

    for mode in [SaveMode::Incremental, SaveMode::Rewrite] {
        let bytes = d.to_bytes(&SaveOptions { mode, ..Default::default() }).unwrap();
        let saved = open(&bytes);
        let list = annots::list(&saved, 0).unwrap();
        assert_eq!(list.len(), 6);
        let expected = [
            ("Line", "LineDimension".as_bytes(), MeasureKind::Length, None, None, "Wall length", Some("L1")),
            ("PolyLine", "PolyLineDimension".as_bytes(), MeasureKind::Perimeter, None, None, "Room perimeter", Some("P1")),
            ("Polygon", "PolygonDimension".as_bytes(), MeasureKind::Area, Some(2.0), None, "Floor area", Some("A1")),
            ("Square", "CountDimension".as_bytes(), MeasureKind::Count, None, Some(1), "Door", None),
            ("Square", "CountDimension".as_bytes(), MeasureKind::Count, None, Some(2), "Door", None),
            ("Square", "CountDimension".as_bytes(), MeasureKind::Count, None, Some(1), "Window", None),
        ];
        for (a, (subtype, it, kind, depth, count, subject, label)) in list.iter().zip(expected) {
            assert_eq!(a.subtype.as_str(), subtype);
            let markup = a.markup.as_ref().expect("markup read back");
            assert_eq!(markup.status, AnnotStatus::Accepted);
            assert_eq!(markup.subject.as_deref(), Some(subject));
            let md = markup.measure.as_ref().expect("measure read back");
            assert_eq!(md.kind, kind);
            assert_eq!(md.unit, Unit::M);
            assert_eq!(md.depth, depth);
            assert_eq!(md.count_index, count);
            assert_eq!(md.label.as_deref(), label);
            let md_scale = md.scale.as_ref().expect("measurement scale read back");
            assert_eq!(md_scale.unit, scale.unit);
            assert!(close(md_scale.units_per_pt, scale.units_per_pt));

            let dict = saved.get_dict(a.annot).unwrap();
            assert_eq!(dict.name(b"IT"), Some(it));
            let measure_obj = saved.dget(&dict, b"Measure").expect("/Measure missing");
            let measure_dict = measure_obj.as_dict().expect("/Measure is not a dictionary");
            assert_eq!(measure_dict.name(b"Type"), Some("Measure".as_bytes()));
            assert_eq!(measure_dict.name(b"Subtype"), Some("RL".as_bytes()));
            let ap = saved.dget(&dict, b"AP").expect("/AP missing");
            let ap_dict = ap.as_dict().expect("/AP is not a dictionary");
            let normal = saved.dget(ap_dict, b"N").expect("/AP /N missing");
            assert!(normal.as_dict().is_some(), "/AP /N is not an appearance stream");
            assert!(matches!(saved.dget(&dict, b"Subj"), Some(Obj::Str(s)) if s.as_slice() == subject.as_bytes()));
            assert!(matches!(saved.dget(&dict, b"StateModel"), Some(Obj::Str(s)) if s.as_slice() == "Review".as_bytes()));
            assert!(matches!(saved.dget(&dict, b"State"), Some(Obj::Str(s)) if s.as_slice() == "Accepted".as_bytes()));
        }

        let length_markup = list[0].markup.as_ref().unwrap();
        let computed = measure::compute(&length_markup.shape, length_markup.measure.as_ref().unwrap(), None);
        assert!(close(computed.length.unwrap(), 72.0 * scale.units_per_pt));

        let perimeter_markup = list[1].markup.as_ref().unwrap();
        let computed = measure::compute(&perimeter_markup.shape, perimeter_markup.measure.as_ref().unwrap(), None);
        assert!(close(computed.length.unwrap(), 120.0 * scale.units_per_pt));

        let area_markup = list[2].markup.as_ref().unwrap();
        let computed = measure::compute(&area_markup.shape, area_markup.measure.as_ref().unwrap(), None);
        let area = computed.area.unwrap();
        assert!(close(area, 10000.0 * scale.units_per_pt * scale.units_per_pt));
        assert!(close(computed.volume.unwrap(), area * 2.0));

        assert_eq!(measure::next_count_index(&saved, " door "), 3);
        assert_eq!(measure::next_count_index(&saved, "Window"), 2);

        let doc = Document::from_bytes(bytes, None).unwrap();
        let bitmap = doc.render_complete(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
        assert!(bitmap.width >= 300 && bitmap.height >= 400);
    }
}

#[test]
fn setting_page_scale_recalculates_only_that_page_and_undo_restores() {
    let mut d = open(&blank_pages(2));
    add_markup(&mut d, 0, measurement_line("page one"), "m-page-1");
    add_markup(&mut d, 1, measurement_line("page two"), "m-page-2");

    let scale_a = Scale::parse_ratio("1:100").unwrap();
    let scale_b = Scale::parse_ratio("1:200").unwrap();
    let applied = d.apply(Op::SetPageScale { pages: vec![0, 1], scale: Some(scale_a.clone()), date: "D:20261224000000Z".into() }).unwrap();
    assert!(matches!(applied, OpResult::Count(2)));

    let label_a = reader_core::measure::format_length(72.0 * scale_a.units_per_pt, Unit::M, true);
    let label_b = reader_core::measure::format_length(72.0 * scale_b.units_per_pt, Unit::M, true);

    let page0_initial = annots::list(&d, 0).unwrap();
    let m0 = page0_initial[0].markup.as_ref().unwrap();
    assert_eq!(m0.contents.as_deref(), Some(label_a.as_str()));
    let m0_scale = m0.measure.as_ref().unwrap().scale.clone().unwrap();
    assert_scale(&m0_scale, &scale_a);

    let page1_before = annots::list(&d, 1).unwrap();
    let m1 = page1_before[0].markup.as_ref().unwrap();
    let page1_contents = m1.contents.clone();
    let page1_md = m1.measure.clone().unwrap();
    let page1_scale = measure::page_scale(&d, 1).unwrap();

    let applied = d.apply(Op::SetPageScale { pages: vec![0], scale: Some(scale_b.clone()), date: "D:20261224000000Z".into() }).unwrap();
    assert!(matches!(applied, OpResult::Count(1)));

    let page0_after = annots::list(&d, 0).unwrap();
    let m0 = page0_after[0].markup.as_ref().unwrap();
    assert_eq!(m0.contents.as_deref(), Some(label_b.as_str()));
    let md0 = m0.measure.as_ref().unwrap();
    assert_scale(md0.scale.as_ref().unwrap(), &scale_b);
    let page0_scale = measure::page_scale(&d, 0).unwrap();
    assert_scale(&page0_scale, &scale_b);
    let computed = measure::compute(&m0.shape, md0, Some(&page0_scale));
    assert!(close(computed.length.unwrap(), 72.0 * scale_b.units_per_pt));

    let page1_after = annots::list(&d, 1).unwrap();
    let m1 = page1_after[0].markup.as_ref().unwrap();
    assert_eq!(m1.contents, page1_contents);
    assert_eq!(m1.measure.as_ref().unwrap().scale, page1_md.scale);
    assert_eq!(m1.measure.as_ref().unwrap().unit, page1_md.unit);
    let page1_scale_after = measure::page_scale(&d, 1).unwrap();
    assert_scale(&page1_scale_after, &page1_scale);

    d.undo().unwrap();
    let page0_undone = annots::list(&d, 0).unwrap();
    let m0 = page0_undone[0].markup.as_ref().unwrap();
    assert_eq!(m0.contents.as_deref(), Some(label_a.as_str()));
    let md0 = m0.measure.as_ref().unwrap();
    assert_scale(md0.scale.as_ref().unwrap(), &scale_a);
    let page0_scale_undone = measure::page_scale(&d, 0).unwrap();
    assert_scale(&page0_scale_undone, &scale_a);
    let computed = measure::compute(&m0.shape, md0, Some(&page0_scale_undone));
    assert!(close(computed.length.unwrap(), 72.0 * scale_a.units_per_pt));
    let page1_undone = annots::list(&d, 1).unwrap();
    assert_eq!(page1_undone[0].markup.as_ref().unwrap().contents, page1_contents);

    d.redo().unwrap();
    let page0_redone = annots::list(&d, 0).unwrap();
    let m0 = page0_redone[0].markup.as_ref().unwrap();
    assert_eq!(m0.contents.as_deref(), Some(label_b.as_str()));
    let md0 = m0.measure.as_ref().unwrap();
    assert_scale(md0.scale.as_ref().unwrap(), &scale_b);
    let page0_scale_redone = measure::page_scale(&d, 0).unwrap();
    assert_scale(&page0_scale_redone, &scale_b);
    let computed = measure::compute(&m0.shape, md0, Some(&page0_scale_redone));
    assert!(close(computed.length.unwrap(), 72.0 * scale_b.units_per_pt));
    let page1_redone = annots::list(&d, 1).unwrap();
    assert_eq!(page1_redone[0].markup.as_ref().unwrap().contents, page1_contents);
}

#[test]
fn takeoff_csv_formats_numbers_quotes_text_and_neutralizes_formulas() {
    let scale = Scale::from_calibration(72.0, 1.5, Unit::In).expect("calibration");
    let mut d = open(&blank_pages(1));

    add_markup(&mut d, 0, Markup {
        shape: Shape::Polygon(vec![[20.0, 20.0], [92.0, 20.0], [92.0, 92.0], [20.0, 92.0]]),
        color: [1.0, 0.0, 0.0],
        width: 1.0,
        contents: Some("@SUM".into()),
        subject: Some("=CMD()".into()),
        author: Some("-1".into()),
        status: AnnotStatus::Accepted,
        measure: Some(MeasureData {
            kind: MeasureKind::Area,
            scale: Some(scale.clone()),
            unit: Unit::In,
            depth: Some(1.5),
            label: Some("+1".into()),
            count_index: None,
        }),
        ..Markup::default()
    }, "csv-area");

    add_markup(&mut d, 0, Markup {
        shape: Shape::Line {
            from: [20.0, 160.0],
            to: [92.0, 160.0],
            start_end: LineEnding::None,
            end_end: LineEnding::None,
        },
        color: [0.0, 0.0, 1.0],
        width: 1.0,
        contents: Some("Note, \"quoted\"".into()),
        subject: Some("Wall, \"north\"".into()),
        author: Some("A, \"B\"".into()),
        status: AnnotStatus::None,
        measure: Some(MeasureData {
            kind: MeasureKind::Length,
            scale: Some(scale.clone()),
            unit: Unit::In,
            depth: None,
            label: Some("Line, \"A\"".into()),
            count_index: None,
        }),
        ..Markup::default()
    }, "csv-line");

    let rows = measure::extract_takeoff(&d).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0].page, 1);
    assert_eq!(rows[0].annot_index, 0);
    assert_eq!(rows[0].kind, "area");
    assert_eq!(rows[0].subject, "=CMD()");
    assert_eq!(rows[0].label, "+1");
    assert_eq!(rows[0].author, "-1");
    assert_eq!(rows[0].comments, "@SUM");
    assert_eq!(rows[0].unit, "in^2");
    assert_eq!(rows[0].area_unit, "in^2");
    assert_eq!(rows[0].volume_unit, "in^3");
    assert!(close(rows[0].value.unwrap(), 2.25));
    assert!(close(rows[0].area.unwrap(), 2.25));
    assert!(close(rows[0].volume.unwrap(), 3.375));
    assert!(rows[0].calibrated);
    assert_eq!(rows[0].status, "Accepted");
    assert_eq!(rows[0].color, "#FF0000");
    assert_eq!(rows[1].page, 1);
    assert_eq!(rows[1].annot_index, 1);
    assert_eq!(rows[1].kind, "length");
    assert_eq!(rows[1].subject, "Wall, \"north\"");
    assert_eq!(rows[1].label, "Line, \"A\"");
    assert_eq!(rows[1].author, "A, \"B\"");
    assert_eq!(rows[1].comments, "Note, \"quoted\"");
    assert_eq!(rows[1].unit, "in");
    assert!(close(rows[1].value.unwrap(), 1.5));
    assert_eq!(rows[1].status, "None");
    assert_eq!(rows[1].color, "#0000FF");

    let header = "Page,Type,Subject,Label,Value,Unit,Area,Volume,Count,Author,Status,Color,Comments";
    let csv = measure::write_takeoff_csv(&rows);
    let expected = format!(
        "{header}\n1,area,'=CMD(),'+1,2.25,in^2,2.25,3.375,,'-1,Accepted,#FF0000,'@SUM\n1,length,\"Wall, \"\"north\"\"\",\"Line, \"\"A\"\"\",1.5,in,,,,\"A, \"\"B\"\"\",None,#0000FF,\"Note, \"\"quoted\"\"\"\n"
    );
    assert_eq!(csv, expected);

    let direct = TakeoffRow {
        page: 3,
        annot_index: 7,
        kind: "length".into(),
        subject: "=CMD()".into(),
        label: "+1".into(),
        value: Some(-1.5),
        unit: "in".into(),
        area: Some(2.25),
        area_unit: "in^2".into(),
        volume: Some(-3.375),
        volume_unit: "in^3".into(),
        count: Some(2),
        calibrated: true,
        author: "-1".into(),
        status: "Accepted".into(),
        color: "#FF0000".into(),
        comments: "@SUM".into(),
        modified: "D:20261224000000Z".into(),
    };
    let direct_csv = measure::write_takeoff_csv(&[direct]);
    assert_eq!(
        direct_csv,
        format!("{header}\n3,length,'=CMD(),'+1,-1.5,in,2.25,-3.375,2,'-1,Accepted,#FF0000,'@SUM\n")
    );
}

#[test]
fn page_scale_keeps_detail_viewports_trusts_edited_c_and_converts_depth() {
    let detail = "/VP [<< /Type /Viewport /Name (Detail) /BBox [20 30 120 130] /Measure << /Type /Measure /Subtype /RL /R (1:50) /X [<< /C 0.02 /U (m) >>] >> >>]";
    let mut d = open(&pages_pdf(1, detail));
    let ft = Scale { units_per_pt: 0.5, unit: Unit::Ft, ratio_label: "1:2".into() };
    let m = Scale { units_per_pt: 0.5, unit: Unit::M, ratio_label: "1:2".into() };
    add_markup(&mut d, 0, Markup {
        shape: Shape::Polygon(vec![[20.0, 20.0], [92.0, 20.0], [92.0, 92.0], [20.0, 92.0]]),
        measure: Some(MeasureData {
            kind: MeasureKind::Area,
            scale: Some(ft),
            unit: Unit::Ft,
            depth: Some(1.0),
            label: None,
            count_index: None,
        }),
        ..Markup::default()
    }, "area-ft");
    d.apply(Op::SetPageScale { pages: vec![0], scale: Some(m), date: "D:20261224000000Z".into() }).unwrap();
    let saved = open(&d.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap());
    assert!(vp_named(&saved, 0, b"Detail").is_some(), "detail viewport was overwritten");
    let scale_vp = vp_named(&saved, 0, b"Page Scale").expect("scale viewport missing");
    let bbox: Vec<f64> = saved
        .dget(&scale_vp, b"BBox")
        .unwrap()
        .as_array()
        .unwrap()
        .iter()
        .map(|v| saved.resolve(v).as_f64().unwrap())
        .collect();
    assert_eq!(bbox.as_slice(), &[0.0, 0.0, 300.0, 400.0]);
    let list = annots::list(&saved, 0).unwrap();
    let md = list[0].markup.as_ref().unwrap().measure.as_ref().unwrap();
    assert_eq!(md.unit, Unit::M);
    assert!((md.depth.unwrap() - 0.3048).abs() < 1e-3, "depth {:?}", md.depth);

    // /X[0]/C wins over a stale ReaderScale; agreeing values keep the exact ReaderScale.
    let stale = "/VP [<< /Type /Viewport /Name (Page Scale) /BBox [0 0 300 400] /Measure << /Type /Measure /Subtype /RL /R (1:100) /X [<< /C 0.5 /U (m) >>] /ReaderScale (0.25) >> >>]";
    let stale_doc = open(&pages_pdf(1, stale));
    let parsed = measure::page_scale(&stale_doc, 0).unwrap();
    assert!(close(parsed.units_per_pt, 0.5), "stale ReaderScale won: {}", parsed.units_per_pt);
    let core = Document::from_bytes(pages_pdf(1, stale), None).unwrap();
    assert!(close(core.page_scale(0).unwrap().units_per_pt, 0.5));
    let agreeing = "/VP [<< /Type /Viewport /Name (Page Scale) /BBox [0 0 300 400] /Measure << /Type /Measure /Subtype /RL /R (1:100) /X [<< /C 0.333333 /U (m) >>] /ReaderScale (0.3333333333333333) >> >>]";
    let exact = measure::page_scale(&open(&pages_pdf(1, agreeing)), 0).unwrap();
    assert!((exact.units_per_pt - 0.3333333333333333).abs() < 1e-12);

    let mut marked = Dict::new();
    marked.set("StateModel", Obj::Str(b"Marked".to_vec()));
    marked.set("State", Obj::Str(b"Marked".to_vec()));
    measure::write_status(&mut marked, AnnotStatus::None);
    assert!(matches!(marked.get(b"StateModel"), Some(Obj::Str(s)) if s.as_slice() == b"Marked"));
    assert!(matches!(marked.get(b"State"), Some(Obj::Str(s)) if s.as_slice() == b"Marked"));
    let mut review = Dict::new();
    review.set("StateModel", Obj::Str(b"Review".to_vec()));
    review.set("State", Obj::Str(b"Accepted".to_vec()));
    measure::write_status(&mut review, AnnotStatus::None);
    assert!(review.get(b"StateModel").is_none() && review.get(b"State").is_none());
}

#[test]
fn redact_scrubs_viewports_measure_ratios_and_dimension_appearances() {
    let measure = "<< /Type /Measure /Subtype /RL /R (Secret-Ratio) /X [<< /C 0.01 /U (m) >>] >>";
    let page = format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /VP [<< /Type /Viewport /Name (Secret-Zone) /BBox [0 0 300 400] /Measure {measure} >>] /Annots [4 0 R] >>");
    let annot = format!("<< /Type /Annot /Subtype /Line /Rect [10 10 100 20] /L [10 15 100 15] /Cap true /IT /LineDimension /C [1 0 0] /Border [0 0 1] /Contents (Keep) /Measure {measure} /AP << /N 5 0 R >> /P 3 0 R >>");
    let body = "q Q\n";
    let source = build_pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        page,
        annot,
        format!("<< /Type /XObject /Subtype /Form /BBox [10 10 100 20] /Length {} >>\nstream\n{body}endstream", body.len()),
    ]);
    let mut d = open(&source);
    let terms = vec!["secret".to_string()];
    let found = edit::redact::hidden(&d, &terms);
    assert!(found.iter().any(|h| h.place == "viewport"), "missing viewport match: {found:?}");
    assert!(found.iter().any(|h| h.place == "annotation"), "missing annotation match: {found:?}");
    d.apply(Op::Redact { areas: vec![], images: vec![], fill: None, terms: terms.clone(), remove_hidden: true }).unwrap();
    let saved = d.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap();
    assert!(!String::from_utf8_lossy(&saved).to_lowercase().contains("secret"), "redacted text leaked");
    let reopened = open(&saved);
    assert!(edit::redact::hidden(&reopened, &terms).is_empty());
    let list = annots::list(&reopened, 0).unwrap();
    let dict = reopened.get_dict(list[0].annot).unwrap();
    assert!(dict.get(b"AP").is_none(), "dimension appearance must be dropped when its measure is blotted");
}

#[test]
fn redact_scrubs_measurement_label_and_drops_ap() {
    let mut d = open(&blank_pages(1));
    let mut m = measurement_line("Wall");
    if let Some(md) = m.measure.as_mut() {
        md.label = Some("Vault-Alpha-9".into());
    }
    m.contents = Some("1.00 in".into());
    add_markup(&mut d, 0, m, "m-secret");

    let terms = vec!["Vault-Alpha-9".to_string()];
    let found = edit::redact::hidden(&d, &terms);
    assert!(found.iter().any(|h| h.place == "annotation"), "expected hidden match in ReaderMeasure/Label, got {found:?}");

    d.apply(Op::Redact { areas: vec![], images: vec![], fill: None, terms: terms.clone(), remove_hidden: true }).unwrap();
    let saved = d.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap();
    let raw = String::from_utf8_lossy(&saved);
    assert!(!raw.contains("Vault-Alpha-9"), "redacted measurement label leaked in saved PDF bytes");

    let reopened = open(&saved);
    assert!(edit::redact::hidden(&reopened, &terms).is_empty(), "hidden match remained after redaction");
    let list = annots::list(&reopened, 0).unwrap();
    assert_eq!(list.len(), 1);
    let dict = reopened.get_dict(list[0].annot).unwrap();
    assert!(dict.get(b"AP").is_none(), "measurement /AP must be dropped when its metadata is blotted");
    assert!(!list[0].markup.as_ref().unwrap().measure.as_ref().and_then(|md| md.label.as_deref()).unwrap_or_default().contains("Vault-Alpha-9"));
}
