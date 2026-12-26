//! Markup summaries: the document-wide list of markups and measurements, annotation metadata
//! edits with undo and save, calibrated versus unscaled totals, CSV export and the summary PDF.

use reader_core::measure::{AnnotStatus, MeasureData, MeasureKind, Scale, Unit};
use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::annots::{self, LineEnding, Markup, Shape};
use reader_ops::edit::markup_summary::{
    MarkupRow, export_markup_summary_pdf, extract_all_markups, summarize, write_markups_csv,
};
use reader_ops::edit::{self, EditDoc, Op, SaveMode, SaveOptions};
use reader_ops::pdf::Ref;
use std::io::Read;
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

fn stream(body: &str) -> String {
    format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len())
}

/// Two pages with a Popup, a Link and a Widget already on page one, none of which are markups.
fn fixture() -> Vec<u8> {
    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 10 0 R >> >> /Contents 5 0 R /Annots [7 0 R 8 0 R 9 0 R] >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 600 800] /Resources << /Font << /F1 10 0 R >> >> /Contents 6 0 R >>".to_string(),
        stream("0.2 0.3 0.5 rg BT /F1 18 Tf 40 720 Td (Page one) Tj ET\n"),
        stream("0.2 0.3 0.5 rg BT /F1 18 Tf 40 720 Td (Page two) Tj ET\n"),
        "<< /Type /Annot /Subtype /Popup /Rect [400 700 500 780] /C [1 1 0] /F 28 >>".to_string(),
        "<< /Type /Annot /Subtype /Link /Rect [10 10 100 40] /Border [0 0 0] /Dest [4 0 R /Fit] >>".to_string(),
        "<< /Type /Annot /Subtype /Widget /FT /Tx /T (field) /Rect [50 50 200 80] /P 3 0 R /F 4 >>".to_string(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_string(),
    ];
    build_pdf(&objs)
}

fn open(bytes: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, None).unwrap()
}

fn scale_1_1() -> Scale {
    Scale { units_per_pt: 1.0 / 72.0, unit: Unit::In, ratio_label: "1:1".into() }
}

fn add_markup(d: &mut EditDoc, page: usize, markup: Markup, id: &str) -> Ref {
    match d.apply(Op::AddMarkup { page, markup, id: id.into(), date: "D:20261224000000Z".into() }).unwrap() {
        edit::OpResult::Annot(r) => r,
        other => panic!("adding {id} returned {other:?}"),
    }
}

fn row_of(doc: &EditDoc, annot: Ref) -> MarkupRow {
    extract_all_markups(doc).unwrap().into_iter().find(|r| r.annot == annot).expect("markup row")
}

fn close(a: f64, b: f64) -> bool {
    (a - b).abs() <= 1e-6 * b.abs().max(1.0)
}

fn length_markup(from: [f64; 2], to: [f64; 2], scale: Option<Scale>) -> Markup {
    Markup {
        shape: Shape::Line { from, to, start_end: LineEnding::None, end_end: LineEnding::None },
        color: [0.1, 0.2, 0.3],
        measure: Some(MeasureData { kind: MeasureKind::Length, scale, unit: Unit::In, depth: None, label: None, count_index: None }),
        ..Markup::default()
    }
}

#[test]
fn extract_all_markups_lists_markups_and_measurements_but_not_widgets_or_replies() {
    let mut d = open(&fixture());
    let measurement = add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Line { from: [72.0, 120.0], to: [144.0, 120.0], start_end: LineEnding::None, end_end: LineEnding::None },
            color: [0.1, 0.2, 0.3],
            contents: Some("Wall measurement".into()),
            subject: Some("Wall".into()),
            author: Some("Surveyor".into()),
            measure: Some(MeasureData {
                kind: MeasureKind::Length,
                scale: Some(scale_1_1()),
                unit: Unit::In,
                depth: None,
                label: Some("L1".into()),
                count_index: None,
            }),
            ..Markup::default()
        },
        "measurement",
    );
    let highlight = add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Highlight(vec![[40.0, 300.0, 300.0, 320.0]]),
            color: [1.0, 0.9, 0.2],
            contents: Some("Please review".into()),
            subject: Some("Check".into()),
            ..Markup::default()
        },
        "highlight",
    );
    let note = add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Note([220.0, 220.0]),
            contents: Some("Remember this".into()),
            subject: Some("Note".into()),
            ..Markup::default()
        },
        "note",
    );
    let reply = add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Note([240.0, 240.0]),
            contents: Some("Reply text".into()),
            in_reply_to: Some(measurement),
            ..Markup::default()
        },
        "reply",
    );
    let reply_entry = annots::list(&d, 0).unwrap().into_iter().find(|a| a.annot == reply).expect("reply annotation");
    assert_eq!(reply_entry.markup.and_then(|m| m.in_reply_to), Some(measurement));

    let rows = extract_all_markups(&d).unwrap();
    assert_eq!(rows.len(), 3, "expected the measurement, highlight and note only: {rows:?}");
    assert!(rows.iter().all(|r| !matches!(r.subtype.as_str(), "Popup" | "Link" | "Widget")));
    assert!(rows.iter().all(|r| r.annot != reply));

    let m = row_of(&d, measurement);
    assert_eq!(m.page, 0);
    assert_eq!(m.subtype, "Line");
    assert_eq!(m.kind, "Length");
    assert!(m.is_measurement);
    assert_eq!(m.measure_kind, Some(MeasureKind::Length));
    assert!(m.calibrated);
    assert_eq!(m.subject, "Wall");
    assert_eq!(m.label, "L1");
    assert_eq!(m.contents, "Wall measurement");
    assert_eq!(m.author, "Surveyor");
    assert_eq!(m.unit, Some(Unit::In));
    assert!(close(m.numeric_value.unwrap(), 1.0));
    assert!(m.display_value.contains("1.000") || m.display_value.contains("1 "), "display value: {:?}", m.display_value);
    assert!(!m.display_value_ascii.is_empty());
    assert!(m.editable);

    let h = row_of(&d, highlight);
    assert_eq!(h.kind, "Highlight");
    assert_eq!(h.subtype, "Highlight");
    assert!(!h.is_measurement);
    assert_eq!(h.subject, "Check");
    assert_eq!(h.contents, "Please review");
    assert!(h.editable);

    let n = row_of(&d, note);
    assert_eq!(n.kind, "Note");
    assert_eq!(n.subtype, "Text");
    assert!(!n.is_measurement);
    assert_eq!(n.subject, "Note");
    assert_eq!(n.contents, "Remember this");
    assert!(n.editable);
}

#[test]
fn set_annot_meta_updates_and_undoes_redoes_and_survives_save() {
    let mut d = open(&fixture());
    let annot = add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Note([100.0, 100.0]),
            subject: Some("Old subject".into()),
            contents: Some("Old contents".into()),
            ..Markup::default()
        },
        "meta-note",
    );
    d.apply(Op::SetAnnotMeta {
        page: 0,
        annot,
        status: Some(AnnotStatus::Accepted),
        subject: Some("Checked".into()),
        contents: Some("Reviewed note".into()),
        date: "D:20261224120000Z".into(),
    })
    .unwrap();
    let row = row_of(&d, annot);
    assert_eq!(row.status, AnnotStatus::Accepted);
    assert_eq!(row.subject, "Checked");
    assert_eq!(row.contents, "Reviewed note");
    assert_eq!(row.modified, "2026-12-24 12:00");

    d.undo().unwrap();
    let row = row_of(&d, annot);
    assert_eq!(row.status, AnnotStatus::None);
    assert_eq!(row.subject, "Old subject");
    assert_eq!(row.contents, "Old contents");

    d.redo().unwrap();
    let row = row_of(&d, annot);
    assert_eq!(row.status, AnnotStatus::Accepted);
    assert_eq!(row.subject, "Checked");
    assert_eq!(row.contents, "Reviewed note");
    assert!(!d.can_redo());

    for mode in [SaveMode::Incremental, SaveMode::Rewrite] {
        let bytes = d.to_bytes(&SaveOptions { mode, ..Default::default() }).unwrap();
        let reopened = open(&bytes);
        let rows = extract_all_markups(&reopened).unwrap();
        let row = rows.iter().find(|r| r.subtype == "Text").expect("saved note missing");
        assert_eq!(row.status, AnnotStatus::Accepted);
        assert_eq!(row.subject, "Checked");
        assert_eq!(row.contents, "Reviewed note");
        assert_eq!(row.modified, "2026-12-24 12:00");
    }
}

#[test]
fn summarize_keeps_calibrated_totals_separate_from_unscaled_measurements() {
    let mut d = open(&fixture());
    d.apply(Op::SetPageScale { pages: vec![0], scale: Some(scale_1_1()), date: "D:20261224000000Z".into() }).unwrap();

    // Page 0 is calibrated 1:1 inches: 72 points per inch.
    add_markup(&mut d, 0, length_markup([20.0, 20.0], [92.0, 20.0], None), "len-1");
    add_markup(&mut d, 0, length_markup([20.0, 40.0], [164.0, 40.0], None), "len-2");
    add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Polygon(vec![[20.0, 80.0], [92.0, 80.0], [92.0, 152.0], [20.0, 152.0]]),
            measure: Some(MeasureData { kind: MeasureKind::Area, scale: None, unit: Unit::In, depth: Some(2.0), label: None, count_index: None }),
            ..Markup::default()
        },
        "area-1",
    );
    add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Polygon(vec![[120.0, 80.0], [264.0, 80.0], [264.0, 152.0], [120.0, 152.0]]),
            measure: Some(MeasureData { kind: MeasureKind::Area, scale: None, unit: Unit::In, depth: Some(1.5), label: None, count_index: None }),
            ..Markup::default()
        },
        "area-2",
    );
    add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Square([20.0, 200.0, 40.0, 220.0]),
            measure: Some(MeasureData { kind: MeasureKind::Count, scale: None, unit: Unit::In, depth: None, label: None, count_index: Some(2) }),
            ..Markup::default()
        },
        "count-2",
    );
    add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Square([60.0, 200.0, 80.0, 220.0]),
            measure: Some(MeasureData { kind: MeasureKind::Count, scale: None, unit: Unit::In, depth: None, label: None, count_index: Some(1) }),
            ..Markup::default()
        },
        "count-1",
    );

    // Page 1 has no scale: its length and area are measurements not to scale.
    add_markup(&mut d, 1, length_markup([20.0, 20.0], [164.0, 20.0], None), "unscaled-length");
    add_markup(
        &mut d,
        1,
        Markup {
            shape: Shape::Polygon(vec![[20.0, 80.0], [92.0, 80.0], [92.0, 152.0], [20.0, 152.0]]),
            measure: Some(MeasureData { kind: MeasureKind::Area, scale: None, unit: Unit::In, depth: Some(2.0), label: None, count_index: None }),
            ..Markup::default()
        },
        "unscaled-area",
    );
    add_markup(
        &mut d,
        1,
        Markup {
            shape: Shape::Highlight(vec![[20.0, 300.0, 200.0, 320.0]]),
            ..Markup::default()
        },
        "highlight",
    );

    let rows = extract_all_markups(&d).unwrap();
    assert_eq!(rows.iter().filter(|r| r.is_measurement).count(), 8);
    assert_eq!(rows.iter().filter(|r| r.is_measurement && !r.calibrated).count(), 2);
    let totals = summarize(&rows);
    assert_eq!(totals.unscaled, 2);
    assert_eq!(totals.lengths.len(), 1, "length totals: {:?}", totals.lengths);
    let (unit, value) = totals.lengths[0];
    assert_eq!(unit, Unit::In);
    assert!(close(value, 3.0), "calibrated length total {value}, expected 3 in");
    assert_eq!(totals.areas.len(), 1, "area totals: {:?}", totals.areas);
    let (unit, value) = totals.areas[0];
    assert_eq!(unit, Unit::In);
    assert!(close(value, 3.0), "calibrated area total {value}, expected 3 in^2");
    assert_eq!(totals.volumes.len(), 1, "volume totals: {:?}", totals.volumes);
    let (unit, value) = totals.volumes[0];
    assert_eq!(unit, Unit::In);
    assert!(close(value, 5.0), "calibrated volume total {value}, expected 5 in^3");
    assert_eq!(totals.counts, 2);
}

#[test]
fn write_markups_csv_has_a_header_and_neutralizes_formulas() {
    let row = MarkupRow {
        page: 1,
        annot_index: 3,
        annot: Ref::new_obj(1),
        subtype: "Line".into(),
        kind: "Length".into(),
        is_measurement: true,
        measure_kind: Some(MeasureKind::Length),
        calibrated: true,
        subject: "=SUM(A1)".into(),
        label: "+Length".into(),
        contents: "@note, \"quoted\"".into(),
        display_value: "1.50 in".into(),
        display_value_ascii: "1.500 in".into(),
        numeric_value: Some(1.5),
        unit: Some(Unit::In),
        area: Some(2.25),
        volume: Some(3.375),
        count: Some(2),
        author: "-1".into(),
        status: AnnotStatus::Accepted,
        color: [1.0, 0.0, 0.0],
        color_hex: "#FF0000".into(),
        modified: "2026-12-24 12:00".into(),
        rect: [0.0; 4],
        editable: true,
    };
    let csv = write_markups_csv(&[row]);
    let header = "Page,Type,Subject,Label,Value,Unit,Area,Volume,Count,Author,Status,Color,Comments";
    assert_eq!(csv.lines().next(), Some(header));
    let expected = format!(
        "{header}\n2,Length,'=SUM(A1),'+Length,1.500 in,in,2.25,3.375,2,'-1,Accepted,#FF0000,\"'@note, \"\"quoted\"\"\"\n"
    );
    assert_eq!(csv, expected);

    let objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [4 0 R] >>".to_string(),
        r#"<< /Type /Annot /Subtype /=HYPERLINK#28#22http:#2F#2Fx#22,#22y#22#29 /Rect [10 10 50 50] >>"#.to_string(),
    ];
    let d = open(&build_pdf(&objs));
    let rows = extract_all_markups(&d).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0].kind, r#"=HYPERLINK("http://x","y")"#);
    let csv = write_markups_csv(&rows);
    assert!(
        csv.lines().nth(1).unwrap().starts_with(r#"1,"'=HYPERLINK(""http://x"",""y"")""#),
        "untrusted subtype not neutralized: {csv}"
    );
}

fn decoded_streams(bytes: &[u8]) -> Vec<u8> {
    let mut out = Vec::new();
    let mut rest = bytes;
    while let Some(pos) = rest.windows(8).position(|w| w == b"\nstream\n") {
        let tail = &rest[pos + 8..];
        let Some(end) = tail.windows(10).position(|w| w == b"\nendstream") else { break };
        let data = &tail[..end];
        let mut decoded = Vec::new();
        if flate2::read::ZlibDecoder::new(data).read_to_end(&mut decoded).is_ok() {
            out.extend_from_slice(&decoded);
        } else {
            out.extend_from_slice(data);
        }
        rest = &tail[end + 10..];
    }
    out
}

#[test]
fn export_markup_summary_pdf_reopens_and_renders() {
    let mut d = open(&fixture());
    d.apply(Op::SetPageScale { pages: vec![0], scale: Some(scale_1_1()), date: "D:20261224000000Z".into() }).unwrap();
    add_markup(&mut d, 0, length_markup([20.0, 20.0], [92.0, 20.0], None), "len");
    add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Polygon(vec![[20.0, 80.0], [92.0, 80.0], [92.0, 152.0], [20.0, 152.0]]),
            measure: Some(MeasureData { kind: MeasureKind::Area, scale: None, unit: Unit::In, depth: Some(2.0), label: None, count_index: None }),
            subject: Some("Floor".into()),
            contents: Some("Check (north) edge".into()),
            ..Markup::default()
        },
        "area",
    );
    add_markup(
        &mut d,
        0,
        Markup {
            shape: Shape::Highlight(vec![[40.0, 300.0, 300.0, 320.0]]),
            contents: Some("Please review".into()),
            subject: Some("Review".into()),
            author: Some("Tester".into()),
            ..Markup::default()
        },
        "highlight",
    );

    let rows = extract_all_markups(&d).unwrap();
    assert_eq!(rows.len(), 3);
    let bytes = export_markup_summary_pdf(&rows, "Markups \u{2014} Cover & Review").unwrap();
    assert!(bytes.starts_with(b"%PDF-"), "missing PDF header");
    assert!(bytes.windows(5).any(|w| w == b"%%EOF"), "missing end-of-file marker");

    let core = Document::from_bytes(bytes, None).unwrap();
    assert_eq!(core.page_count(), 1);
    let bitmap = core.render_complete(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
    assert!(bitmap.width > 0 && bitmap.height > 0);
    assert_eq!(bitmap.data.len(), bitmap.width as usize * bitmap.height as usize * 4);
    let has_ink = bitmap.data.as_chunks::<4>().0.iter().any(|px| px[0] < 240 || px[1] < 240 || px[2] < 240);
    assert!(has_ink, "the summary page rendered blank");

    let mut row = rows[0].clone();
    row.color = [f64::NAN, 0.0, 0.0];
    let bytes = export_markup_summary_pdf(&[row], "Markups").unwrap();
    let streams = decoded_streams(&bytes);
    assert!(
        !streams.windows(3).any(|w| w == b"NaN"),
        "non-finite color leaked NaN into the PDF stream"
    );
    let core = Document::from_bytes(bytes, None).unwrap();
    assert_eq!(core.page_count(), 1);
    core.render_complete(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap();
}
