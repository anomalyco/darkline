//! Table editing: reading existing tables into cells, replacing cell text, structural row and
//! column changes, undo/redo and saving and reopening the document.

use reader_ops::edit::content;
use reader_ops::edit::{
    self, Align, DrawItem, EditDoc, FontSpec, Op, OpResult, PaintStyle, SaveMode, SaveOptions, ShapeCmd, StandardFont, TextBox,
    table,
};
use reader_ops::pdf::{Obj, Ref, Source};
use reader_ops::Bytes;
use std::sync::Arc;

const PH: f64 = 792.0;

fn assert_rect_near(a: [f64; 4], b: [f64; 4]) {
    for i in 0..4 {
        assert!((a[i] - b[i]).abs() < 1e-4, "rect {a:?} != {b:?}");
    }
}

fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

fn open(bytes: Vec<u8>) -> EditDoc {
    let src = Source::open(Arc::new(Bytes::Owned(bytes)), None, 0).unwrap();
    EditDoc::open(Arc::new(src))
}

fn fx_text(c: &mut String, rect: [f64; 4], align: Align, text: &str, size: f64) {
    let w = edit::measure_text(&FontSpec::Standard(StandardFont::Helvetica), text, size).unwrap();
    let x = match align {
        Align::Left => rect[0] + 6.0,
        Align::Center => (rect[0] + rect[2]) / 2.0 - w / 2.0,
        Align::Right => rect[2] - 6.0 - w,
    };
    let baseline = (rect[1] + rect[3]) / 2.0 + (0.718 - 0.207) * size / 2.0;
    let uy = PH - baseline;
    c.push_str(&format!("BT /F1 {} Tf 0 0 0 rg {} {} Td ({}) Tj ET\n", size, x, uy, text));
}

#[allow(clippy::too_many_arguments)]
fn fixture_pdf(
    kind: table::TableKind,
    xs: Vec<f64>,
    ys: Vec<f64>,
    spans: Vec<table::TableSpan>,
    texts: &[([f64; 4], &str, Align)],
    header_shade: bool,
    footer_y: Option<f64>,
    extra_footer_y: Option<f64>,
    page_bg: bool,
) -> (Vec<u8>, table::TableGeomIn) {
    let cols = xs.len() - 1;
    let mut c = String::new();
    if page_bg {
        c.push_str("0.95 0.95 0.95 rg 0 0 612 792 re f\n");
    }
    if header_shade {
        let y0 = PH - ys[1];
        let h = ys[1] - ys[0];
        c.push_str(&format!(
            "0.85 0.85 0.85 rg {} {} {} {} re f\n",
            xs[0],
            y0,
            xs[cols] - xs[0],
            h
        ));
    }
    if kind != table::TableKind::Stream {
        c.push_str("0 0 0 RG 0.75 w\n");
        for (i, &y) in ys.iter().enumerate() {
            for (col, w) in xs.windows(2).enumerate() {
                let internal = spans
                    .iter()
                    .any(|s| s.row < i && i < s.row + s.rows && col >= s.col && col < s.col + s.cols);
                if internal {
                    continue;
                }
                let uy = PH - y;
                c.push_str(&format!("{} {} m {} {} l S\n", w[0], uy, w[1], uy));
            }
        }
        if kind == table::TableKind::Lattice {
            for (j, &x) in xs.iter().enumerate() {
                for (row, w) in ys.windows(2).enumerate() {
                    let internal = spans
                        .iter()
                        .any(|s| s.col < j && j < s.col + s.cols && row >= s.row && row < s.row + s.rows);
                    if internal {
                        continue;
                    }
                    let uy0 = PH - w[1];
                    let uy1 = PH - w[0];
                    c.push_str(&format!("{} {} m {} {} l S\n", x, uy0, x, uy1));
                }
            }
        }
    }
    fx_text(&mut c, [72.0, 30.0, 500.0, 50.0], Align::Left, "Page header", 10.0);
    for (rect, text, align) in texts {
        fx_text(&mut c, *rect, *align, text, 10.0);
    }
    if let Some(y) = footer_y {
        fx_text(&mut c, [72.0, y - 10.0, 500.0, y + 10.0], Align::Left, "Footer note", 10.0);
    }
    if let Some(y) = extra_footer_y {
        fx_text(&mut c, [72.0, y - 10.0, 500.0, y + 10.0], Align::Left, "Bottom line", 10.0);
    }
    let geom = table::TableGeomIn {
        rect: [xs[0], ys[0], *xs.last().unwrap(), *ys.last().unwrap()],
        xs,
        ys,
        spans,
        kind,
    };
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", c.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ];
    (pdf(&objs), geom)
}

fn lattice_layout() -> (Vec<f64>, Vec<f64>, Vec<table::TableSpan>) {
    (
        vec![72.0, 170.0, 268.0, 366.0],
        vec![100.0, 130.0, 160.0, 190.0],
        vec![table::TableSpan { row: 2, col: 0, rows: 1, cols: 2 }],
    )
}

fn lattice_texts() -> Vec<([f64; 4], &'static str, Align)> {
    vec![
        ([72.0, 100.0, 170.0, 130.0], "Name", Align::Left),
        ([170.0, 100.0, 268.0, 130.0], "Qty", Align::Center),
        ([268.0, 100.0, 366.0, 130.0], "Price", Align::Right),
        ([72.0, 130.0, 170.0, 160.0], "Widget", Align::Left),
        ([268.0, 130.0, 366.0, 160.0], "9.99", Align::Right),
        ([72.0, 160.0, 268.0, 190.0], "Total", Align::Left),
        ([268.0, 160.0, 366.0, 190.0], "9.99", Align::Right),
    ]
}

fn lattice_doc(footer_y: Option<f64>) -> (Vec<u8>, table::TableGeomIn) {
    let (xs, ys, spans) = lattice_layout();
    fixture_pdf(
        table::TableKind::Lattice,
        xs,
        ys,
        spans,
        &lattice_texts(),
        true,
        footer_y,
        None,
        false,
    )
}

fn cell(t: &table::PageTable, row: usize, col: usize) -> &table::Cell {
    t.cells
        .iter()
        .find(|c| c.row == row && c.col == col)
        .unwrap_or_else(|| panic!("no cell ({row}, {col}) in {:?}", t.cells.iter().map(|c| (c.row, c.col)).collect::<Vec<_>>()))
}

fn run_rect(d: &EditDoc, page: usize, text: &str) -> [f64; 4] {
    edit::text::runs(d, page)
        .unwrap()
        .into_iter()
        .find(|r| r.text == text)
        .unwrap_or_else(|| panic!("no run saying {text:?}"))
        .rect
}

fn run_texts(d: &EditDoc, page: usize) -> Vec<String> {
    let mut v: Vec<String> = edit::text::runs(d, page).unwrap().into_iter().map(|r| r.text).collect();
    v.sort();
    v
}

fn page_bytes(d: &EditDoc) -> Vec<u8> {
    let pid = d.page(0).unwrap();
    let pd = d.get_dict(pid).unwrap();
    let mut out = Vec::new();
    match pd.get(b"Contents").map(|c| d.resolve(c)) {
        Some(Obj::Array(a)) => {
            for o in a {
                if let Obj::Stream(s) = d.resolve(&o) {
                    out.extend(d.stream_decoded(&s).unwrap());
                    out.push(b'\n');
                }
            }
        }
        Some(Obj::Stream(s)) => out.extend(d.stream_decoded(&s).unwrap()),
        _ => {}
    }
    out
}

#[test]
fn tables_are_read_with_styles_merged_cells_backgrounds_and_known_retention() {
    let (bytes, geom) = lattice_doc(Some(260.0));
    let d = open(bytes);
    let tables = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert_eq!(tables.len(), 1);
    let t = &tables[0];
    assert_eq!((t.rows, t.cols), (3, 3));
    assert_eq!(t.cells.len(), 8);
    assert!(t.why.is_none());
    assert_eq!(cell(t, 0, 0).text, "Name");
    assert_eq!(cell(t, 0, 0).align, Align::Left);
    assert_eq!(cell(t, 0, 0).font, "Helvetica");
    assert!((cell(t, 0, 0).size - 10.0).abs() < 0.01);
    let bg = cell(t, 0, 0).bg.expect("header shading");
    assert!((bg[0] - 0.85).abs() < 0.02);
    assert!(cell(t, 0, 0).why.is_none());
    assert_eq!(cell(t, 0, 1).align, Align::Center);
    assert_eq!(cell(t, 0, 2).align, Align::Right);
    assert_eq!(cell(t, 1, 0).text, "Widget");
    // Empty cell inherits from the nearest non-empty cell in the same column.
    let empty = cell(t, 1, 1);
    assert_eq!(empty.text, "");
    assert_eq!(empty.align, Align::Center);
    assert_eq!(empty.font, "Helvetica");
    assert!((empty.size - 10.0).abs() < 0.01);
    assert_eq!(cell(t, 1, 2).text, "9.99");
    // Merged cell appears once at its top-left corner.
    let merged = cell(t, 2, 0);
    assert_eq!((merged.rows, merged.cols), (1, 2));
    assert_eq!(merged.text, "Total");
    assert!(merged.rect[2] > 250.0 && merged.rect[2] < 280.0);
    assert!(t.cells.iter().all(|c| !(c.row == 2 && c.col == 1)));
    assert_eq!(cell(t, 2, 2).text, "9.99");
    assert_eq!(t.geom.spans, vec![table::TableSpan { row: 2, col: 0, rows: 1, cols: 2 }]);

    // Known tables stay recognised with no detection and win when they have more rows or columns.
    let one_row = table::TableGeomIn {
        rect: [72.0, 100.0, 170.0, 130.0],
        xs: vec![72.0, 170.0],
        ys: vec![100.0, 130.0],
        spans: vec![],
        kind: table::TableKind::Lattice,
    };
    let kept = table::page_tables(&d, 0, vec![], std::slice::from_ref(&one_row)).unwrap();
    assert_eq!(kept.len(), 1);
    assert_eq!((kept[0].rows, kept[0].cols), (1, 1));
    let two_rows = table::TableGeomIn { ys: vec![100.0, 130.0, 160.0], spans: vec![], ..geom.clone() };
    let preferred = table::page_tables(&d, 0, vec![two_rows], std::slice::from_ref(&geom)).unwrap();
    assert_eq!(preferred.len(), 1);
    assert_eq!(preferred[0].rows, 3);
    assert_eq!(cell(&preferred[0], 2, 0).text, "Total");

    // A borderless stream table is read the same way.
    let stream_geom = table::TableGeomIn {
        rect: [72.0, 100.0, 320.0, 160.0],
        xs: vec![72.0, 200.0, 320.0],
        ys: vec![100.0, 130.0, 160.0],
        spans: vec![],
        kind: table::TableKind::Stream,
    };
    let (stream_bytes, stream_geom) = fixture_pdf(
        table::TableKind::Stream,
        stream_geom.xs.clone(),
        stream_geom.ys.clone(),
        vec![],
        &[
            ([72.0, 100.0, 200.0, 130.0], "Alpha", Align::Left),
            ([200.0, 100.0, 320.0, 130.0], "Beta", Align::Left),
            ([72.0, 130.0, 200.0, 160.0], "Gamma", Align::Left),
            ([200.0, 130.0, 320.0, 160.0], "Delta", Align::Left),
        ],
        false,
        Some(240.0),
        None,
        false,
    );
    let sd = open(stream_bytes);
    let st = table::page_tables(&sd, 0, vec![stream_geom], &[]).unwrap();
    assert_eq!(st.len(), 1);
    assert_eq!(st[0].geom.kind, table::TableKind::Stream);
    assert_eq!(cell(&st[0], 0, 0).text, "Alpha");
    assert_eq!(cell(&st[0], 0, 1).text, "Beta");
    assert_eq!(cell(&st[0], 1, 0).text, "Gamma");
    assert_eq!(cell(&st[0], 1, 1).text, "Delta");
    assert!(cell(&st[0], 0, 0).bg.is_none());

    // Unreadable content reports why instead of guessing.
    let bad = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream("", b"BT /F1 10 Tf (unclosed"),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ]);
    let bd = open(bad);
    let bt = table::page_tables(&bd, 0, vec![geom.clone()], &[]).unwrap();
    assert_eq!(bt.len(), 1);
    assert_eq!(bt[0].why.as_deref(), Some("This page's content can't be read to its end."));
    assert!(bt[0].cells.iter().all(|c| c.why.as_deref() == Some("This page's content can't be read to its end.")));
}

#[test]
fn edit_cell_replaces_clears_wraps_and_grows() {
    // Replace an existing cell, leaving other cells, borders, background and outside text alone.
    let (bytes, geom) = lattice_doc(Some(260.0));
    let mut d = open(bytes);
    let before_texts = run_texts(&d, 0);
    let before_name = run_rect(&d, 0, "Name");
    let before_price = run_rect(&d, 0, "Price");
    let before_header = run_rect(&d, 0, "Page header");
    let before_footer = run_rect(&d, 0, "Footer note");
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, "Gadget").unwrap();
    assert_eq!(cell(&pt, 1, 0).text, "Gadget");
    assert_eq!(cell(&pt, 0, 0).text, "Name");
    assert_eq!(cell(&pt, 0, 1).text, "Qty");
    assert_eq!(cell(&pt, 0, 2).text, "Price");
    assert_eq!(cell(&pt, 2, 0).text, "Total");
    assert!(cell(&pt, 0, 1).bg.is_some());
    assert_rect_near(run_rect(&d, 0, "Name"), before_name);
    assert_rect_near(run_rect(&d, 0, "Price"), before_price);
    assert_rect_near(run_rect(&d, 0, "Page header"), before_header);
    assert_rect_near(run_rect(&d, 0, "Footer note"), before_footer);
    assert!(run_texts(&d, 0).contains(&"Gadget".to_string()));
    assert!(!run_texts(&d, 0).contains(&"Widget".to_string()));
    assert_ne!(before_texts, run_texts(&d, 0));

    // Edit an empty cell; it keeps its inherited alignment (centre).
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 1, "5").unwrap();
    let c = cell(&pt, 1, 1);
    assert_eq!(c.text, "5");
    assert_eq!(c.align, Align::Center);

    // Clear a cell.
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, "").unwrap();
    assert_eq!(cell(&pt, 1, 0).text, "");
    assert_eq!(cell(&pt, 2, 0).text, "Total");

    // Long text wraps and grows the row; blank space below is untouched.
    let (bytes, geom) = lattice_doc(Some(260.0));
    let mut d = open(bytes);
    let before_footer = run_rect(&d, 0, "Footer note");
    let long = "A very long description that should wrap onto several lines inside this narrow cell";
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, long).unwrap();
    assert!(pt.geom.ys[2] > geom.ys[2] + 1.0);
    assert_eq!(pt.rows, 3);
    assert_eq!(cell(&pt, 2, 0).text, "Total");
    let got = cell(&pt, 1, 0);
    assert_eq!(got.text.split_whitespace().collect::<Vec<_>>().join(" "), long);
    assert!(got.rect[3] - got.rect[1] > geom.ys[2] - geom.ys[1] + 1.0);
    assert_rect_near(run_rect(&d, 0, "Footer note"), before_footer);

    // Long text close to the text below pushes that text down.
    let (bytes, geom) = lattice_doc(Some(202.0));
    let mut d = open(bytes);
    let before_footer = run_rect(&d, 0, "Footer note");
    let before_header = run_rect(&d, 0, "Page header");
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, long).unwrap();
    let grown = pt.geom.ys[3] - geom.ys[3];
    assert!(grown > 1.0);
    let after_footer = run_rect(&d, 0, "Footer note");
    assert!((after_footer[1] - before_footer[1] - grown).abs() < 0.2);
    assert_rect_near(run_rect(&d, 0, "Page header"), before_header);
    assert_eq!(cell(&pt, 2, 0).text, "Total");
}

#[test]
fn edit_cell_refuses_when_growth_will_not_fit_and_undoes_redoes_and_saves() {
    // A table near the bottom has no room for a wrapped cell to grow.
    let (bytes, geom) = fixture_pdf(
        table::TableKind::Lattice,
        vec![72.0, 200.0, 340.0],
        vec![700.0, 750.0, 782.0],
        vec![],
        &[([72.0, 750.0, 200.0, 782.0], "Cell", Align::Left)],
        false,
        None,
        None,
        false,
    );
    let mut d = open(bytes);
    let before = run_texts(&d, 0);
    let long = "One two three four five six seven eight nine ten eleven twelve ".repeat(5);
    let err = table::edit_cell(&mut d, 0, &geom, 1, 0, &long)
        .unwrap_err()
        .to_string();
    assert!(err.contains("room"), "{err}");
    assert_eq!(run_texts(&d, 0), before);

    // Undo, redo and save with a non-growing cell edit.
    let (bytes, geom) = lattice_doc(Some(260.0));
    let mut d = open(bytes);
    let original = run_texts(&d, 0);
    let res = d
        .apply(Op::EditCell { page: 0, table: geom.clone(), row: 1, col: 0, text: "Gadget".into() })
        .unwrap();
    assert!(matches!(res, OpResult::Table { .. }));
    assert!(run_texts(&d, 0).contains(&"Gadget".to_string()));
    d.undo().unwrap();
    assert_eq!(run_texts(&d, 0), original);
    d.redo().unwrap();
    assert!(run_texts(&d, 0).contains(&"Gadget".to_string()));
    for mode in [SaveMode::Incremental, SaveMode::Rewrite] {
        let out = d.to_bytes(&SaveOptions { mode, ..Default::default() }).unwrap();
        let d2 = open(out);
        let ts = table::page_tables(&d2, 0, vec![geom.clone()], &[]).unwrap();
        assert_eq!(cell(&ts[0], 1, 0).text, "Gadget");
        assert_eq!(cell(&ts[0], 0, 1).text, "Qty");
    }
}

#[test]
fn edit_table_adds_and_deletes_rows() {
    // Add a row below the header: empty row stays unshaded, content below shifts when close.
    let (bytes, geom) = lattice_doc(Some(202.0));
    let mut d = open(bytes);
    let before_footer = run_rect(&d, 0, "Footer note");
    let before_header = run_rect(&d, 0, "Page header");
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    let pt = pt.expect("updated table");
    assert_eq!(pt.rows, 4);
    assert_eq!(pt.geom.ys.len(), 5);
    assert!(pt.geom.ys[4] > geom.ys[3] + 10.0);
    assert!(cell(&pt, 0, 0).bg.is_some());
    assert!(cell(&pt, 1, 0).bg.is_none(), "the new body row is unshaded");
    assert_eq!(cell(&pt, 2, 0).text, "Widget");
    assert_eq!(cell(&pt, 3, 0).text, "Total");
    let grown = pt.geom.ys[4] - geom.ys[3];
    let after_footer = run_rect(&d, 0, "Footer note");
    assert!((after_footer[1] - before_footer[1] - grown).abs() < 0.2);
    assert_rect_near(run_rect(&d, 0, "Page header"), before_header);

    // Add above the first row, middle and below the last.
    for at in [0usize, 2, 3] {
        let (bytes, geom) = lattice_doc(Some(260.0));
        let mut d = open(bytes);
        let before_footer = run_rect(&d, 0, "Footer note");
        let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at }).unwrap();
        let pt = pt.unwrap();
        assert_eq!(pt.rows, 4);
        assert!(cell(&pt, 0, 0).bg.is_some() || cell(&pt, 1, 0).bg.is_some());
        assert_rect_near(run_rect(&d, 0, "Footer note"), before_footer);
        let old_row0 = if at == 0 { 1 } else { 0 };
        let total_row = if at <= 2 { 3 } else { 2 };
        assert_eq!(cell(&pt, old_row0, 0).text, "Name");
        assert_eq!(cell(&pt, total_row, 0).text, "Total");
    }

    // No room on the page.
    let (bytes, geom) = fixture_pdf(
        table::TableKind::Lattice,
        vec![72.0, 200.0],
        vec![720.0, 750.0, 780.0],
        vec![],
        &[([72.0, 750.0, 200.0, 780.0], "Cell", Align::Left)],
        false,
        None,
        None,
        false,
    );
    let mut d = open(bytes);
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 2 })
        .unwrap_err()
        .to_string();
    assert!(err.contains("room on the page"), "{err}");

    // No room below the table when the text below cannot shift far enough.
    let (bytes, geom) = lattice_doc(Some(202.0));
    let mut d = open(bytes);
    let tb = TextBox {
        text: "Bottom line".into(),
        rect: [72.0, 770.0, 300.0, 790.0],
        font: FontSpec::Standard(StandardFont::Helvetica),
        size: 10.0,
        ..Default::default()
    };
    d.apply(Op::AddText { page: 0, item: tb }).unwrap();
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 3 })
        .unwrap_err()
        .to_string();
    assert!(err.contains("below the table"), "{err}");

    // Delete a row; outside content is untouched.
    let (bytes, geom) = lattice_doc(Some(202.0));
    let mut d = open(bytes);
    let before_footer = run_rect(&d, 0, "Footer note");
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::DeleteRow { row: 1 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 2);
    assert_eq!(pt.cells.len(), 5);
    assert_eq!(cell(&pt, 0, 0).text, "Name");
    assert_eq!(cell(&pt, 1, 0).text, "Total");
    assert_eq!((cell(&pt, 1, 0).rows, cell(&pt, 1, 0).cols), (1, 2));
    assert_eq!(cell(&pt, 1, 2).text, "9.99");
    assert_rect_near(run_rect(&d, 0, "Footer note"), before_footer);

    // Refuse deleting the only row.
    let (bytes, geom) = lattice_doc(None);
    let mut d = open(bytes);
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::DeleteRow { row: 0 }).unwrap();
    let pt = pt.unwrap();
    let (pt, _) = table::edit_table(&mut d, 0, &pt.geom, table::TableChange::DeleteRow { row: 0 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 1);
    let err = table::edit_table(&mut d, 0, &pt.geom, table::TableChange::DeleteRow { row: 0 })
        .unwrap_err()
        .to_string();
    assert!(err.contains("only row"), "{err}");
}

#[test]
fn edit_table_adds_and_deletes_columns() {
    let (xs, ys, _) = lattice_layout();
    for at in [0usize, 1, 3] {
        let (bytes, geom) = fixture_pdf(
            table::TableKind::Lattice,
            xs.clone(),
            ys.clone(),
            vec![table::TableSpan { row: 2, col: 0, rows: 1, cols: 2 }],
            &lattice_texts(),
            true,
            Some(260.0),
            None,
            false,
        );
        let mut d = open(bytes);
        let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddColumn { at }).unwrap();
        let pt = pt.unwrap();
        assert_eq!(pt.cols, 4);
        assert_eq!(pt.geom.xs.len(), 5);
        assert!((pt.geom.xs[0] - xs[0]).abs() < 0.01);
        assert!((pt.geom.xs[4] - xs[3]).abs() < 0.01);
        for w in pt.geom.xs.windows(2) {
            assert!((w[1] - w[0] - 73.5).abs() < 0.1, "width {}", w[1] - w[0]);
        }
        assert!(run_texts(&d, 0).contains(&"Name".to_string()));
        assert!(run_texts(&d, 0).contains(&"Total".to_string()));
    }

    // Deleting columns redistributes width proportionally.
    let (bytes, geom) = fixture_pdf(
        table::TableKind::Lattice,
        vec![72.0, 172.0, 222.0, 372.0],
        vec![100.0, 130.0],
        vec![],
        &[
            ([72.0, 100.0, 172.0, 130.0], "A", Align::Left),
            ([172.0, 100.0, 222.0, 130.0], "B", Align::Left),
            ([222.0, 100.0, 372.0, 130.0], "C", Align::Left),
        ],
        false,
        Some(260.0),
        None,
        false,
    );
    let mut d = open(bytes);
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::DeleteColumn { col: 1 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.cols, 2);
    assert!((pt.geom.xs[0] - 72.0).abs() < 0.01);
    assert!((pt.geom.xs[1] - 192.0).abs() < 0.01);
    assert!((pt.geom.xs[2] - 372.0).abs() < 0.01);
    assert_eq!(cell(&pt, 0, 0).text, "A");
    assert_eq!(cell(&pt, 0, 1).text, "C");

    // Too narrow to add a column.
    let (bytes, geom) = fixture_pdf(
        table::TableKind::Lattice,
        vec![72.0, 87.0, 102.0],
        vec![100.0, 130.0],
        vec![],
        &[],
        false,
        None,
        None,
        false,
    );
    let mut d = open(bytes);
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::AddColumn { at: 0 })
        .unwrap_err()
        .to_string();
    assert!(err.contains("too narrow"), "{err}");

    // A single word won't fit in the narrower column.
    let (bytes, geom) = fixture_pdf(
        table::TableKind::Lattice,
        vec![72.0, 300.0, 420.0],
        vec![100.0, 130.0],
        vec![],
        &[([72.0, 100.0, 300.0, 130.0], "ABCDEFGHIJKLMNOPQRSTUVWXYZ", Align::Left)],
        false,
        None,
        None,
        false,
    );
    let mut d = open(bytes);
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::AddColumn { at: 2 })
        .unwrap_err()
        .to_string();
    assert!(err.contains("won't fit"), "{err}");

    // Refuse deleting the only column.
    let (bytes, geom) = fixture_pdf(
        table::TableKind::Lattice,
        vec![72.0, 200.0],
        vec![100.0, 130.0, 160.0],
        vec![],
        &[([72.0, 100.0, 200.0, 130.0], "Only", Align::Left)],
        false,
        None,
        None,
        false,
    );
    let mut d = open(bytes);
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::DeleteColumn { col: 0 })
        .unwrap_err()
        .to_string();
    assert!(err.contains("only column"), "{err}");
}

#[test]
fn delete_table_removes_table_content_and_keeps_outside_text_and_page_background() {
    let (bytes, geom) = fixture_pdf(
        table::TableKind::Lattice,
        lattice_layout().0,
        lattice_layout().1,
        lattice_layout().2,
        &lattice_texts(),
        true,
        Some(240.0),
        None,
        true,
    );
    let mut d = open(bytes);
    let (res, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::DeleteTable).unwrap();
    assert!(res.is_none());
    let texts = run_texts(&d, 0);
    for gone in ["Name", "Qty", "Price", "Widget", "Total", "9.99"] {
        assert!(!texts.contains(&gone.to_string()), "{gone} was left behind in {texts:?}");
    }
    assert!(texts.contains(&"Page header".to_string()));
    assert!(texts.contains(&"Footer note".to_string()));
    let content = String::from_utf8_lossy(&page_bytes(&d)).into_owned();
    assert!(content.contains("612 792 re"), "full-page background kept");
    assert!(!content.contains("294 30 re"), "table header background removed");
    let after = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(after[0].cells.iter().all(|c| c.text.is_empty()));
    assert!(cell(&after[0], 0, 0).bg.is_none());
}

fn path_segments(d: &EditDoc) -> Vec<(f64, f64)> {
    let ops = content::parse(&page_bytes(d));
    let mut segs = Vec::new();
    let mut last: Option<(f64, f64)> = None;
    let mut start: Option<(f64, f64)> = None;
    for op in ops {
        let n = |i: usize| op.operands.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0);
        match op.operator.as_str() {
            "m" => {
                last = Some((n(0), n(1)));
                start = last;
            }
            "l" => {
                let p = (n(0), n(1));
                if let Some(q) = last {
                    let dx = (p.0 - q.0).abs();
                    let dy = (p.1 - q.1).abs();
                    if dx > 0.1 || dy > 0.1 {
                        segs.push((dx, dy));
                    }
                }
                last = Some(p);
            }
            "h" => {
                if let (Some(l), Some(s)) = (last, start) {
                    let dx = (s.0 - l.0).abs();
                    let dy = (s.1 - l.1).abs();
                    if dx > 0.1 || dy > 0.1 {
                        segs.push((dx, dy));
                    }
                }
                last = start;
            }
            _ => {}
        }
    }
    segs
}

#[test]
fn stream_and_hybrid_tables_keep_their_border_style() {
    // Stream table: no rules are drawn after cell edits or row changes.
    let (bytes, geom) = fixture_pdf(
        table::TableKind::Stream,
        vec![72.0, 200.0, 320.0],
        vec![100.0, 130.0, 160.0],
        vec![],
        &[
            ([72.0, 100.0, 200.0, 130.0], "Alpha", Align::Left),
            ([200.0, 100.0, 320.0, 130.0], "Beta", Align::Left),
            ([72.0, 130.0, 200.0, 160.0], "Gamma", Align::Left),
            ([200.0, 130.0, 320.0, 160.0], "Delta", Align::Left),
        ],
        false,
        Some(240.0),
        None,
        false,
    );
    let mut d = open(bytes);
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 0, 0, "Alpha2").unwrap();
    assert!(path_segments(&d).is_empty(), "stream edit drew rules");
    assert_eq!(cell(&pt, 0, 0).text, "Alpha2");
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 3);
    assert!(path_segments(&d).is_empty(), "stream add row drew rules");
    assert_eq!(cell(&pt, 2, 1).text, "Delta");
    let (pt, _) = table::edit_table(&mut d, 0, &pt.geom, table::TableChange::DeleteRow { row: 1 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 2);
    assert!(path_segments(&d).is_empty(), "stream delete row drew rules");
    assert_eq!(cell(&pt, 0, 0).text, "Alpha2");
    assert_eq!(cell(&pt, 1, 1).text, "Delta");

    // Hybrid table: horizontal rules only, no vertical rules after rebuilds.
    let (bytes, geom) = fixture_pdf(
        table::TableKind::Hybrid,
        vec![72.0, 200.0, 320.0],
        vec![100.0, 130.0, 160.0],
        vec![],
        &[
            ([72.0, 100.0, 200.0, 130.0], "Alpha", Align::Left),
            ([200.0, 100.0, 320.0, 130.0], "Beta", Align::Center),
            ([72.0, 130.0, 200.0, 160.0], "Gamma", Align::Left),
            ([200.0, 130.0, 320.0, 160.0], "Delta", Align::Right),
        ],
        true,
        Some(240.0),
        None,
        false,
    );
    let mut d = open(bytes);
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, "Gamma2").unwrap();
    assert_eq!(cell(&pt, 1, 0).text, "Gamma2");
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 2 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 3);
    assert_eq!(cell(&pt, 0, 0).text, "Alpha");
    assert_eq!(cell(&pt, 1, 0).text, "Gamma2");
    let segs = path_segments(&d);
    assert!(!segs.is_empty(), "hybrid rules disappeared");
    assert!(segs.iter().all(|&(dx, dy)| dx > dy), "hybrid drew vertical rules: {segs:?}");
    let (pt, _) = table::edit_table(&mut d, 0, &pt.geom, table::TableChange::DeleteRow { row: 1 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 2);
    assert_eq!(cell(&pt, 0, 0).text, "Alpha");
    let segs = path_segments(&d);
    assert!(!segs.is_empty());
    assert!(segs.iter().all(|&(dx, dy)| dx > dy), "hybrid delete drew vertical rules: {segs:?}");
}

#[test]
fn rotated_page_tables_can_be_edited_and_grown() {
    let mut d = open(edit::blank_pdf(612.0, 792.0));
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: true }).unwrap();
    let xs = vec![72.0, 200.0, 330.0];
    let ys = vec![80.0, 110.0, 140.0];
    let draw_item = |shape: ShapeCmd, fill: Option<[f64; 3]>, stroke: Option<[f64; 3]>, width: f64| DrawItem {
        shape,
        style: PaintStyle { fill, stroke, stroke_width: width, ..Default::default() },
        rotate_deg: 0.0,
        clip_rect: None,
        under: false,
        ocg: None,
    };
    let bg = draw_item(
        ShapeCmd::Rect { rect: [72.0, 80.0, 330.0, 110.0], radius: 0.0 },
        Some([0.85, 0.85, 0.85]),
        None,
        0.0,
    );
    d.apply(Op::Draw { page: 0, items: vec![bg] }).unwrap();
    let mut lines = Vec::new();
    for &y in &ys {
        lines.push(draw_item(
            ShapeCmd::Line { from: [72.0, y], to: [330.0, y] },
            None,
            Some([0.0, 0.0, 0.0]),
            0.75,
        ));
    }
    for &x in &xs {
        lines.push(draw_item(
            ShapeCmd::Line { from: [x, 80.0], to: [x, 140.0] },
            None,
            Some([0.0, 0.0, 0.0]),
            0.75,
        ));
    }
    d.apply(Op::Draw { page: 0, items: lines }).unwrap();
    let mut add = |rect: [f64; 4], text: &str, align: Align| {
        let item = TextBox {
            text: text.into(),
            rect,
            font: FontSpec::Standard(StandardFont::Helvetica),
            size: 10.0,
            align,
            color: [0.0, 0.0, 0.0],
            ..Default::default()
        };
        d.apply(Op::AddText { page: 0, item }).unwrap();
    };
    add([72.0, 80.0, 200.0, 110.0], "Name", Align::Left);
    add([200.0, 80.0, 330.0, 110.0], "Value", Align::Center);
    add([72.0, 110.0, 200.0, 140.0], "Widget", Align::Left);
    add([200.0, 110.0, 330.0, 140.0], "12.50", Align::Right);
    let geom = table::TableGeomIn {
        rect: [72.0, 80.0, 330.0, 140.0],
        xs: xs.clone(),
        ys: ys.clone(),
        spans: vec![],
        kind: table::TableKind::Lattice,
    };
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert_eq!(ts.len(), 1);
    assert_eq!(cell(&ts[0], 0, 0).text, "Name");
    assert_eq!(cell(&ts[0], 0, 1).text, "Value");
    assert_eq!(cell(&ts[0], 0, 1).align, Align::Center);
    assert_eq!(cell(&ts[0], 1, 1).text, "12.50");
    assert_eq!(cell(&ts[0], 1, 1).align, Align::Right);
    assert!(cell(&ts[0], 0, 0).bg.is_some());

    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, "Edited").unwrap();
    assert_eq!(cell(&pt, 1, 0).text, "Edited");
    assert_eq!(cell(&pt, 0, 1).text, "Value");
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 2 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 3);
    assert_eq!(cell(&pt, 1, 0).text, "Edited");
    assert_eq!(cell(&pt, 0, 1).text, "Value");
    assert!(pt.geom.ys[3] > ys[2] + 10.0);
    // Adding a row below the last leaves the rotated page's existing cells upright and readable.
    let after = table::page_tables(&d, 0, vec![pt.geom.clone()], &[]).unwrap();
    assert_eq!(cell(&after[0], 0, 0).text, "Name");
    assert_eq!(cell(&after[0], 1, 1).text, "12.50");
}

#[test]
fn chained_table_edits_undo_redo_and_save() {
    let (bytes, g0) = lattice_doc(None);
    let mut d = open(bytes);
    let original = run_texts(&d, 0);

    // 1. AddRow { at: 1 }
    d.apply(Op::EditTable { page: 0, table: g0.clone(), change: table::TableChange::AddRow { at: 1 } }).unwrap();
    let g1 = table::TableGeomIn {
        rect: [72.0, 100.0, 366.0, 220.0],
        xs: g0.xs.clone(),
        ys: vec![100.0, 130.0, 160.0, 190.0, 220.0],
        spans: vec![table::TableSpan { row: 3, col: 0, rows: 1, cols: 2 }],
        kind: g0.kind,
    };
    // 2. EditCell on the new row
    d.apply(Op::EditCell { page: 0, table: g1.clone(), row: 1, col: 0, text: "Inserted".into() }).unwrap();
    // 3. AddColumn { at: 1 }
    d.apply(Op::EditTable { page: 0, table: g1.clone(), change: table::TableChange::AddColumn { at: 1 } }).unwrap();
    let g2 = table::TableGeomIn {
        rect: [72.0, 100.0, 366.0, 220.0],
        xs: vec![72.0, 145.5, 219.0, 292.5, 366.0],
        ys: g1.ys.clone(),
        spans: vec![table::TableSpan { row: 3, col: 0, rows: 1, cols: 3 }],
        kind: g0.kind,
    };
    // 4. EditCell in the added column's row
    d.apply(Op::EditCell { page: 0, table: g2.clone(), row: 2, col: 2, text: "42".into() }).unwrap();
    // 5. DeleteRow { row: 1 }
    d.apply(Op::EditTable { page: 0, table: g2.clone(), change: table::TableChange::DeleteRow { row: 1 } }).unwrap();
    let g3 = table::TableGeomIn {
        rect: [72.0, 100.0, 366.0, 190.0],
        xs: g2.xs.clone(),
        ys: vec![100.0, 130.0, 160.0, 190.0],
        spans: vec![table::TableSpan { row: 2, col: 0, rows: 1, cols: 3 }],
        kind: g0.kind,
    };
    // 6. DeleteColumn { col: 1 }
    d.apply(Op::EditTable { page: 0, table: g3.clone(), change: table::TableChange::DeleteColumn { col: 1 } }).unwrap();

    let final_table = table::page_tables(&d, 0, vec![g0.clone()], &[]).unwrap();
    let ft = &final_table[0];
    assert_eq!((ft.rows, ft.cols), (3, 3));
    assert_eq!(cell(ft, 0, 0).text, "Name");
    assert_eq!(cell(ft, 0, 1).text, "Qty");
    assert_eq!(cell(ft, 0, 2).text, "Price");
    assert_eq!(cell(ft, 1, 0).text, "Widget");
    assert_eq!(cell(ft, 1, 1).text, "42");
    assert_eq!(cell(ft, 1, 2).text, "9.99");
    assert_eq!(cell(ft, 2, 0).text, "Total");
    assert_eq!(cell(ft, 2, 2).text, "9.99");
    assert!((ft.geom.xs[1] - 170.0).abs() < 0.05);
    assert!((ft.geom.xs[2] - 268.0).abs() < 0.05);
    assert!((ft.geom.xs[3] - 366.0).abs() < 0.05);

    for _ in 0..6 {
        d.undo().unwrap();
    }
    let undone = table::page_tables(&d, 0, vec![g0.clone()], &[]).unwrap();
    assert_eq!(cell(&undone[0], 1, 0).text, "Widget");
    assert_eq!(cell(&undone[0], 1, 1).text, "");
    assert_eq!(cell(&undone[0], 2, 0).text, "Total");
    assert_eq!(run_texts(&d, 0), original);

    for _ in 0..6 {
        d.redo().unwrap();
    }
    let redone = table::page_tables(&d, 0, vec![g0.clone()], &[]).unwrap();
    assert_eq!(cell(&redone[0], 1, 1).text, "42");
    assert_eq!(cell(&redone[0], 0, 1).text, "Qty");

    for mode in [SaveMode::Incremental, SaveMode::Rewrite] {
        let out = d.to_bytes(&SaveOptions { mode, ..Default::default() }).unwrap();
        let d2 = open(out);
        let ts = table::page_tables(&d2, 0, vec![g0.clone()], &[]).unwrap();
        assert_eq!(cell(&ts[0], 1, 1).text, "42");
        assert_eq!(cell(&ts[0], 2, 0).text, "Total");
        assert_eq!(cell(&ts[0], 0, 2).text, "Price");
    }
}
// ---- regression tests: engine correctness blockers ----

use reader_core::{Bitmap, CancelToken, Document, RenderRequest};

fn render(d: &EditDoc) -> Bitmap {
    let bytes = d.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, ..Default::default() }).unwrap();
    let doc = Document::from_bytes(bytes, None).unwrap();
    doc.render(&RenderRequest::page(0, 1.0), &CancelToken::new()).unwrap()
}

fn page_pixel(b: &Bitmap, x: f64, y: f64) -> Option<[u8; 3]> {
    let p = b.page_to_pixel.apply(reader_core::Point::new(x as f32, y as f32));
    let (ix, iy) = (p.x.floor() as i32, p.y.floor() as i32);
    if ix < 0 || iy < 0 || ix >= b.width as i32 || iy >= b.height as i32 {
        return None;
    }
    let i = ((iy as u32 * b.width + ix as u32) * 4) as usize;
    Some([b.data[i], b.data[i + 1], b.data[i + 2]])
}

fn dark_in(b: &Bitmap, rect: [f64; 4]) -> usize {
    let mut n = 0;
    let mut y = rect[1].ceil();
    while y < rect[3].floor() {
        let mut x = rect[0].ceil();
        while x < rect[2].floor() {
            if let Some(c) = page_pixel(b, x + 0.5, y + 0.5)
                && c[0] < 120
                && c[1] < 120
                && c[2] < 120
            {
                n += 1;
            }
            x += 1.0;
        }
        y += 1.0;
    }
    n
}

fn simple_table_content(xs: &[f64], ys: &[f64], header_shade: bool) -> String {
    let cols = xs.len() - 1;
    let mut c = String::new();
    if header_shade {
        let y0 = PH - ys[1];
        let h = ys[1] - ys[0];
        c.push_str(&format!("0.85 0.85 0.85 rg {} {} {} {} re f\n", xs[0], y0, xs[cols] - xs[0], h));
    }
    c.push_str("0 0 0 RG 0.75 w\n");
    for &y in ys {
        for w in xs.windows(2) {
            let uy = PH - y;
            c.push_str(&format!("{} {} m {} {} l S\n", w[0], uy, w[1], uy));
        }
    }
    for &x in xs {
        for w in ys.windows(2) {
            c.push_str(&format!("{} {} m {} {} l S\n", x, PH - w[1], x, PH - w[0]));
        }
    }
    c
}

fn text_doc(content: &str, extra_res: &str) -> Vec<u8> {
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> {extra_res} >> >>"
        )
        .into_bytes(),
        stream("", content.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ])
}

fn annot_doc(content: &str, annots: &str, extra_objs: Vec<Vec<u8>>) -> Vec<u8> {
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Annots [{annots}] /Resources << /Font << /F1 5 0 R >> >> >>"
        )
        .into_bytes(),
        stream("", content.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ];
    objs.extend(extra_objs);
    pdf(&objs)
}

fn annot_rect(d: &EditDoc, r: Ref) -> [f64; 4] {
    let a = d.get_dict(r).unwrap();
    let v: Vec<f64> = a
        .get(b"Rect")
        .map(|o| d.resolve(o))
        .and_then(|o| o.as_array().cloned())
        .unwrap_or_default()
        .iter()
        .filter_map(|x| d.resolve(x).as_f64())
        .collect();
    [v[0], v[1], v[2], v[3]]
}

#[test]
fn watermark_runs_do_not_hijack_cell_colour_or_get_erased() {
    let (xs, ys, spans) = lattice_layout();
    let mut c = simple_table_content(&xs, &ys, true);
    c.push_str("0.8 0.8 0.8 rg\nBT /F1 36 Tf 0.707 0.707 -0.707 0.707 100 450 Tm (DRAFT COPY WATERMARK) Tj ET\n");
    for (rect, text, align) in lattice_texts() {
        fx_text(&mut c, rect, align, text, 10.0);
    }
    let bytes = text_doc(&c, "");
    let mut d = open(bytes);
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 366.0, 190.0], xs, ys, spans, kind: table::TableKind::Lattice };
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert_eq!(cell(&ts[0], 0, 0).text, "Name");
    for c in &ts[0].cells {
        assert!(c.color[0] < 0.1 && c.color[1] < 0.1 && c.color[2] < 0.1, "watermark colour leaked into cell ({}, {}): {:?}", c.row, c.col, c.color);
    }
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, "Edited").unwrap();
    assert_eq!(cell(&pt, 1, 0).text, "Edited");
    assert!(cell(&pt, 1, 0).color[0] < 0.1);
    assert!(run_texts(&d, 0).iter().any(|t| t.contains("WATERMARK")), "watermark text was erased");
    let h = 30.0;
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    let pt = pt.unwrap();
    assert!(pt.rows == 4);
    assert_eq!(cell(&pt, 2, 0).text, "Edited");
    assert!(cell(&pt, 2, 0).color[0] < 0.1);
    assert!(run_texts(&d, 0).iter().any(|t| t.contains("WATERMARK")), "watermark text was erased by AddRow");
    let _ = h;
}

#[test]
fn separation_colours_are_replayed_for_text_and_borders() {
    let xs = vec![72.0, 200.0, 328.0];
    let ys = vec![100.0, 130.0, 160.0];
    let mut c = String::new();
    c.push_str("/CS1 cs 0.85 scn 72 662 256 30 re f\n");
    c.push_str("/CS1 CS 1 SCN 0.75 w\n");
    for &y in &ys {
        for w in xs.windows(2) {
            let uy = PH - y;
            c.push_str(&format!("{} {} m {} {} l S\n", w[0], uy, w[1], uy));
        }
    }
    for &x in &xs {
        for w in ys.windows(2) {
            c.push_str(&format!("{} {} m {} {} l S\n", x, PH - w[1], x, PH - w[0]));
        }
    }
    let mut text_ops = String::new();
    fx_text(&mut text_ops, [72.0, 100.0, 200.0, 130.0], Align::Left, "Name", 10.0);
    fx_text(&mut text_ops, [200.0, 100.0, 328.0, 130.0], Align::Left, "Qty", 10.0);
    fx_text(&mut text_ops, [72.0, 130.0, 200.0, 160.0], Align::Left, "Widget", 10.0);
    fx_text(&mut text_ops, [200.0, 130.0, 328.0, 160.0], Align::Left, "9.99", 10.0);
    let text_ops = text_ops.replace("0 0 0 rg", "/CS1 cs 1 scn");
    c.push_str(&text_ops);
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /ColorSpace << /CS1 [/Separation /Black /DeviceGray 6 0 R] >> >> >>".to_vec(),
        stream("", c.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        b"<< /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>".to_vec(),
    ]);
    let mut d = open(bytes);
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 328.0, 160.0], xs: xs.clone(), ys: ys.clone(), spans: vec![], kind: table::TableKind::Lattice };
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert_eq!(cell(&ts[0], 1, 0).text, "Widget");
    assert!(cell(&ts[0], 1, 0).color[0] < 0.1, "separation colour read as white: {:?}", cell(&ts[0], 1, 0).color);
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, "Edited").unwrap();
    assert_eq!(cell(&pt, 1, 0).text, "Edited");
    let content = String::from_utf8_lossy(&page_bytes(&d)).into_owned();
    assert!(content.contains("/CS1 cs"), "edited text did not replay its colour space");
    assert!(content.contains("/CS1 CS"), "borders did not replay their colour space");
    let b = render(&d);
    assert!(dark_in(&b, [76.0, 132.0, 190.0, 158.0]) > 2, "edited separation text is not dark");
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 3);
    assert_eq!(cell(&pt, 2, 0).text, "Edited");
    let content = String::from_utf8_lossy(&page_bytes(&d)).into_owned();
    assert!(content.contains("/CS1 cs"));
    assert!(content.contains("/CS1 CS"));
    let b = render(&d);
    assert!(dark_in(&b, [70.0, 128.0, 330.0, 132.0]) > 2, "rebuilt separation borders are not dark");
    assert!(dark_in(&b, [76.0, 162.0, 190.0, 188.0]) > 2, "kept separation text is not dark");
}

#[test]
fn multiline_text_below_table_shifts_with_td_not_q_cm_inside_bt() {
    let xs = vec![72.0, 200.0];
    let ys = vec![100.0, 130.0];
    let mut c = simple_table_content(&xs, &ys, false);
    fx_text(&mut c, [72.0, 100.0, 200.0, 130.0], Align::Left, "Cell", 10.0);
    c.push_str("BT /F1 10 Tf 72 642 Td (Line one) Tj 0 -14 Td (Line two) Tj ET\n");
    let bytes = text_doc(&c, "");
    let mut d = open(bytes);
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 200.0, 130.0], xs, ys, spans: vec![], kind: table::TableKind::Lattice };
    let l1 = run_rect(&d, 0, "Line one");
    let l2 = run_rect(&d, 0, "Line two");
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    let pt = pt.unwrap();
    let h = pt.geom.ys[2] - pt.geom.ys[1];
    let n1 = run_rect(&d, 0, "Line one");
    let n2 = run_rect(&d, 0, "Line two");
    assert!((n1[1] - l1[1] - h).abs() < 0.2, "{l1:?} -> {n1:?} h={h}");
    assert!((n2[1] - l2[1] - h).abs() < 0.2, "{l2:?} -> {n2:?} h={h}");
    assert!((n1[0] - l1[0]).abs() < 0.1 && (n2[0] - l2[0]).abs() < 0.1);
    assert!((n2[1] - n1[1] - 14.0).abs() < 0.5, "lines overprint: {n1:?} {n2:?}");
    let ops = content::parse(&page_bytes(&d));
    let mut in_bt = false;
    let mut seen = 0;
    for op in &ops {
        match op.operator.as_str() {
            "BT" => {
                in_bt = true;
                seen += 1;
            }
            "ET" => in_bt = false,
            "q" | "Q" | "cm" if in_bt && seen > 0 => panic!("{} inside BT..ET", op.operator),
            _ => {}
        }
    }
    let b = render(&d);
    assert_eq!(dark_in(&b, [74.0, l1[1] + 1.0, 160.0, l1[3] - 1.0]), 0, "old first line position still inked");
    assert!(dark_in(&b, [74.0, n1[1] + 1.0, 160.0, n1[3] - 1.0]) > 2, "shifted first line missing");
    assert!(dark_in(&b, [74.0, n2[1] + 1.0, 160.0, n2[3] - 1.0]) > 2, "shifted second line missing");
}

#[test]
fn clipped_content_below_table_moves_whole_block_and_shared_clip_refuses() {
    let xs = vec![72.0, 200.0];
    let ys = vec![100.0, 130.0];
    let mut c = simple_table_content(&xs, &ys, false);
    fx_text(&mut c, [72.0, 100.0, 200.0, 130.0], Align::Left, "Cell", 10.0);
    c.push_str("q 70 636 160 13 re W n BT /F1 10 Tf 72 640 Td (Clipped line) Tj ET Q\n");
    let bytes = text_doc(&c, "");
    let mut d = open(bytes);
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 200.0, 130.0], xs: xs.clone(), ys: ys.clone(), spans: vec![], kind: table::TableKind::Lattice };
    let before = run_rect(&d, 0, "Clipped line");
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    let pt = pt.unwrap();
    assert!((pt.shifted_below - 30.0).abs() < 0.1);
    let after = run_rect(&d, 0, "Clipped line");
    assert!((after[1] - before[1] - 30.0).abs() < 0.2, "{before:?} -> {after:?}");
    let b = render(&d);
    assert_eq!(dark_in(&b, [74.0, before[1] + 1.0, 180.0, before[3] - 1.0]), 0, "clipped line left in old place");
    assert!(dark_in(&b, [74.0, after[1] + 1.0, 180.0, after[3] - 1.0]) > 2, "clipped line disappeared after moving its block");

    // A tight clip shared with text above the table refuses cleanly.
    let mut c = simple_table_content(&xs, &ys, false);
    fx_text(&mut c, [72.0, 100.0, 200.0, 130.0], Align::Left, "Cell", 10.0);
    c.push_str("q 60 637 200 95 re W n\n");
    c.push_str("BT /F1 10 Tf 72 720 Td (Above line) Tj ET\n");
    c.push_str("BT /F1 10 Tf 72 640 Td (Clipped line) Tj ET\nQ\n");
    let bytes = text_doc(&c, "");
    let mut d = open(bytes);
    let before_texts = run_texts(&d, 0);
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap_err().to_string();
    assert!(err.contains("clipped") && err.contains("safely"), "{err}");
    assert_eq!(run_texts(&d, 0), before_texts);
}

#[test]
fn table_inside_a_form_is_refused_and_reports_why() {
    let (xs, ys, spans) = lattice_layout();
    let mut c = String::new();
    c.push_str("q /Fm1 Do Q\n");
    c.push_str(&simple_table_content(&xs, &ys, true));
    for (rect, text, align) in lattice_texts() {
        fx_text(&mut c, rect, align, text, 10.0);
    }
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Fm1 6 0 R >> >> >>".to_vec(),
        stream("", c.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        stream("/Type /XObject /Subtype /Form /BBox [60 600 400 700] /Resources << >>", b"80 650 m 160 650 l S\n"),
    ]);
    let mut d = open(bytes);
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 366.0, 190.0], xs: xs.clone(), ys: ys.clone(), spans, kind: table::TableKind::Lattice };
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert_eq!(ts[0].why.as_deref(), Some("This table is drawn inside a reusable form, so it can't be edited yet."));
    assert!(cell(&ts[0], 0, 0).why.as_deref().is_some_and(|w| w.contains("form")), "{:?}", cell(&ts[0], 0, 0).why);
    let err = table::edit_cell(&mut d, 0, &geom, 1, 0, "Edited").unwrap_err().to_string();
    assert!(err.contains("form"), "{err}");
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap_err().to_string();
    assert!(err.contains("form"), "{err}");
}

#[test]
fn paint_free_and_non_overlapping_form_xobjects_allow_table_crud() {
    let (xs, ys, spans) = lattice_layout();
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 366.0, 190.0], xs: xs.clone(), ys: ys.clone(), spans: spans.clone(), kind: table::TableKind::Lattice };
    let make_doc = |form_extra: &[Vec<u8>]| {
        let mut c = String::new();
        c.push_str("q /Fm0 Do Q\n");
        c.push_str(&simple_table_content(&xs, &ys, true));
        for (rect, text, align) in lattice_texts() {
            fx_text(&mut c, rect, align, text, 10.0);
        }
        let mut objs = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Fm0 6 0 R >> >> >>".to_vec(),
            stream("", c.as_bytes()),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        ];
        objs.extend_from_slice(form_extra);
        pdf(&objs)
    };

    // 1. Paint-free full-page Form XObject (state ops, empty BT..ET, no-paint clip path): full CRUD works.
    let noop_form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >>",
        b"0 TL q Q\nBT /F1 10 Tf ET\n0 0 612 792 re W n\n",
    );
    let bytes = make_doc(&[noop_form]);
    let mut d = open(bytes.clone());
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.is_none(), "paint-free form blocked table: {:?}", ts[0].why);
    assert!(cell(&ts[0], 1, 0).why.is_none());
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, "Signed").unwrap();
    assert_eq!(cell(&pt, 1, 0).text, "Signed");
    let (pt, _) = table::edit_table(&mut d, 0, &pt.geom, table::TableChange::AddRow { at: 3 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 4);
    let (pt, _) = table::edit_table(&mut d, 0, &pt.geom, table::TableChange::DeleteRow { row: 3 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 3);
    let (pt, _) = table::edit_table(&mut d, 0, &pt.geom, table::TableChange::AddColumn { at: 3 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.cols, 4);
    let (pt, _) = table::edit_table(&mut d, 0, &pt.geom, table::TableChange::DeleteColumn { col: 3 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.cols, 3);
    let (deleted, _) = table::edit_table(&mut d, 0, &pt.geom, table::TableChange::DeleteTable).unwrap();
    assert!(deleted.is_none());

    // 2. Full-page /BBox Form XObject that paints only a top-margin header rule and text outside the table.
    let header_form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >>",
        b"1 0.5 0 RG 2 w 24 750 m 588 750 l S\nBT /F1 10 Tf 24 760 Td (Header) Tj ET\n",
    );
    let mut d = open(make_doc(&[header_form]));
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.is_none(), "header-only form blocked table: {:?}", ts[0].why);
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, "Updated").unwrap();
    assert_eq!(cell(&pt, 1, 0).text, "Updated");

    // 3. Nested empty Form XObject allows edits; nested painted Form XObject overlapping table blocks.
    let outer_empty = stream("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /XObject << /Sub 7 0 R >> >>", b"/Sub Do\n");
    let inner_empty = stream("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << >>", b"0 TL q Q\n");
    let d = open(make_doc(&[outer_empty.clone(), inner_empty]));
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.is_none(), "nested empty form blocked table: {:?}", ts[0].why);

    let inner_painted_text = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >>",
        b"BT /F1 12 Tf 100 650 Td (Overlap) Tj ET\n",
    );
    let d = open(make_doc(&[outer_empty.clone(), inner_painted_text]));
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.as_deref().is_some_and(|w| w.contains("form")), "nested text form did not block: {:?}", ts[0].why);

    let inner_painted_image = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /XObject << /Im1 8 0 R >> >>",
        b"q 40 0 0 40 100 640 cm /Im1 Do Q\n",
    );
    let img_obj = stream("/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8", &[200, 30, 40]);
    let d = open(make_doc(&[outer_empty, inner_painted_image, img_obj]));
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.as_deref().is_some_and(|w| w.contains("form")), "nested image form did not block: {:?}", ts[0].why);

    // 4. Cyclic Form XObject (/Fm0 -> /Fm0) fails safe conservatively to IN_FORM.
    let cyclic = stream("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /XObject << /Self 6 0 R >> >>", b"/Self Do\n");
    let d = open(make_doc(&[cyclic]));
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.as_deref().is_some_and(|w| w.contains("form")), "cyclic form did not fail safe: {:?}", ts[0].why);

    // 5. Unreadable/corrupt Form stream, malformed /Matrix, degenerate filled path, and deep q nesting fail safe.
    let corrupt_filter = stream("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Filter /Crypt /F (external.bin) /Resources << >>", b"ignored");
    let d = open(make_doc(&[corrupt_filter]));
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.as_deref().is_some_and(|w| w.contains("form")), "undecodable form did not fail safe: {:?}", ts[0].why);

    let corrupt_syntax = stream("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << >>", b"BT /F1 12 Tf (unterminated");
    let d = open(make_doc(&[corrupt_syntax]));
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.as_deref().is_some_and(|w| w.contains("form")), "unparseable form did not fail safe: {:?}", ts[0].why);

    let bad_matrix = stream("/Type /XObject /Subtype /Form /BBox [72 602 366 692] /Matrix [1 0 (x) 0 1 0 -500] /Resources << >>", b"");
    let d = open(make_doc(&[bad_matrix]));
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.as_deref().is_some_and(|w| w.contains("form")), "malformed /Matrix did not fail safe: {:?}", ts[0].why);

    let zero_height_fill = stream("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << >>", b"100 650 200 0 re f\n");
    let d = open(make_doc(&[zero_height_fill]));
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.as_deref().is_some_and(|w| w.contains("form")), "degenerate filled path did not block: {:?}", ts[0].why);

    let deep_q = stream("/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << >>", "q\n".repeat(200).as_bytes());
    let d = open(make_doc(&[deep_q]));
    let ts = table::page_tables(&d, 0, vec![geom], &[]).unwrap();
    assert!(ts[0].why.as_deref().is_some_and(|w| w.contains("form")), "deep q nesting did not fail safe: {:?}", ts[0].why);
}

#[test]
fn unclassified_drawings_and_images_refuse_structural_edits_and_backdrops_stay_intact() {
    let xs = vec![72.0, 170.0, 268.0, 366.0];
    let ys = vec![100.0, 130.0, 160.0, 190.0];
    // Diagonal tick inside a cell: structural edits refuse, non-growing cell edits leave it alone.
    let mut c = simple_table_content(&xs, &ys, true);
    c.push_str("q 0 0 0 RG 1 w 80 670 m 85 665 l 91 677 l S Q\n");
    for (rect, text, align) in lattice_texts() {
        fx_text(&mut c, rect, align, text, 10.0);
    }
    let bytes = text_doc(&c, "");
    let mut d = open(bytes);
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 366.0, 190.0], xs: xs.clone(), ys: ys.clone(), spans: vec![table::TableSpan { row: 2, col: 0, rows: 1, cols: 2 }], kind: table::TableKind::Lattice };
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert_eq!(ts[0].why.as_deref(), Some("This table holds drawings or images that can't be moved safely."));
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap_err().to_string();
    assert!(err.contains("drawings or images"), "{err}");
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 1, 0, "Gadget").unwrap();
    assert_eq!(cell(&pt, 1, 0).text, "Gadget");
    let segs = path_segments(&d);
    assert!(segs.iter().any(|&(dx, dy)| dx > 1.0 && dy > 1.0), "tick was removed by a text edit: {segs:?}");

    // Image inside a cell: EditTable refuses.
    let mut c = simple_table_content(&xs, &ys, true);
    c.push_str("q 20 0 0 20 90 660 cm /Im1 Do Q\n");
    for (rect, text, align) in lattice_texts() {
        fx_text(&mut c, rect, align, text, 10.0);
    }
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> /XObject << /Im1 6 0 R >> >> >>".to_vec(),
        stream("", c.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        stream("/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8", &[200, 30, 40]),
    ]);
    let mut d = open(bytes);
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert_eq!(ts[0].why.as_deref(), Some("This table holds drawings or images that can't be moved safely."));
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap_err().to_string();
    assert!(err.contains("drawings or images"), "{err}");

    // A coloured backdrop panel behind the table stays intact when a row is added.
    let mut c = String::new();
    c.push_str("0.2 0.6 0.9 rg 60 592 320 130 re f\n");
    c.push_str(&simple_table_content(&xs, &ys, true));
    for (rect, text, align) in lattice_texts() {
        fx_text(&mut c, rect, align, text, 10.0);
    }
    let bytes = text_doc(&c, "");
    let mut d = open(bytes);
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 366.0, 190.0], xs, ys, spans: vec![table::TableSpan { row: 2, col: 0, rows: 1, cols: 2 }], kind: table::TableKind::Lattice };
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert!(ts[0].why.is_none(), "{:?}", ts[0].why);
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    assert!(pt.is_some());
    let b = render(&d);
    let panel = page_pixel(&b, 200.5, 145.5).unwrap();
    assert!(panel[0] < 90 && panel[1] > 120 && panel[2] > 190, "backdrop panel was punched out: {panel:?}");
    let outside = page_pixel(&b, 62.5, 195.5).unwrap();
    assert!(outside[0] < 90 && outside[1] > 120 && outside[2] > 190, "backdrop outside table changed: {outside:?}");
}

#[test]
fn unbalanced_q_before_table_does_not_offset_new_text_or_borders() {
    let xs = vec![72.0, 170.0, 268.0, 366.0];
    let ys = vec![200.0, 230.0, 260.0, 290.0];
    let spans = vec![table::TableSpan { row: 2, col: 0, rows: 1, cols: 2 }];
    let mut c = String::from("q 1 0 0 1 50 50 cm\nq 1 0 0 1 50 50 cm\n");
    c.push_str(&simple_table_content(&xs, &ys, true));
    let texts = [
        ([72.0, 200.0, 170.0, 230.0], "Name", Align::Left),
        ([170.0, 200.0, 268.0, 230.0], "Qty", Align::Center),
        ([268.0, 200.0, 366.0, 230.0], "Price", Align::Right),
        ([72.0, 230.0, 170.0, 260.0], "Widget", Align::Left),
        ([268.0, 230.0, 366.0, 260.0], "9.99", Align::Right),
        ([72.0, 260.0, 268.0, 290.0], "Total", Align::Left),
        ([268.0, 260.0, 366.0, 290.0], "9.99", Align::Right),
    ];
    for (rect, text, align) in texts {
        fx_text(&mut c, rect, align, text, 10.0);
    }
    fx_text(&mut c, [72.0, 292.0, 500.0, 312.0], Align::Left, "Footer note", 10.0);
    let bytes = text_doc(&c, "");
    let mut d = open(bytes);
    let displayed = table::TableGeomIn {
        rect: [172.0, 100.0, 466.0, 190.0],
        xs: xs.iter().map(|v| v + 100.0).collect(),
        ys: ys.iter().map(|v| v - 100.0).collect(),
        spans,
        kind: table::TableKind::Lattice,
    };
    let ts = table::page_tables(&d, 0, vec![displayed.clone()], &[]).unwrap();
    assert_eq!(cell(&ts[0], 1, 0).text, "Widget");
    let (pt, _) = table::edit_cell(&mut d, 0, &displayed, 1, 0, "Gadget").unwrap();
    assert_eq!(cell(&pt, 1, 0).text, "Gadget");
    let after = table::page_tables(&d, 0, vec![displayed.clone()], &[]).unwrap();
    assert_eq!(cell(&after[0], 1, 0).text, "Gadget");
    let b = render(&d);
    assert!(dark_in(&b, [176.0, 132.0, 260.0, 158.0]) > 2, "edited text not at the table's real place");
    let (pt, _) = table::edit_table(&mut d, 0, &displayed, table::TableChange::AddRow { at: 1 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.rows, 4);
    assert_eq!(cell(&pt, 2, 0).text, "Gadget");
    let ops = content::parse(&page_bytes(&d));
    let mut last_move: Option<(f64, f64)> = None;
    let mut bottom_border = false;
    for op in &ops {
        let n = |i: usize| op.operands.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0);
        match op.operator.as_str() {
            "m" => last_move = Some((n(0), n(1))),
            "l" => {
                if let Some((x0, y0)) = last_move
                    && (y0 - 572.0).abs() < 1.0
                    && (n(1) - 572.0).abs() < 1.0
                    && (n(0) - x0).abs() > 90.0
                    && n(0).max(x0) <= 467.0
                    && n(0).min(x0) >= 171.0
                {
                    bottom_border = true;
                }
            }
            _ => {}
        }
    }
    assert!(bottom_border, "rebuilt bottom border is not at its real coordinates");
    let b2 = render(&d);
    assert!(dark_in(&b2, [176.0, 162.0, 260.0, 188.0]) > 2, "edited text is not in its shifted row");
    assert_eq!(dark_in(&b2, [176.0, 132.0, 260.0, 158.0]), 0, "edited text stayed in the inserted row");
}

#[test]
fn row_changes_keep_untouched_cells_verbatim_keep_shading_under_text_and_measured_insets() {
    let (bytes, geom) = lattice_doc(Some(260.0));
    let mut d = open(bytes);
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    let n = cell(&ts[0], 0, 0);
    assert!((n.pad_left - 6.0).abs() < 0.5, "pad_left {}", n.pad_left);
    assert!(n.pad_top > 5.0, "pad_top {}", n.pad_top);
    let base = n.baseline.expect("baseline");
    let cy = (100.0 + 130.0) / 2.0;
    assert!((base - (cy + (0.718 - 0.207) * 10.0 / 2.0)).abs() < 0.2, "baseline {base}");
    let name = run_rect(&d, 0, "Name");
    let widget = run_rect(&d, 0, "Widget");
    let total = run_rect(&d, 0, "Total");
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.shifted_below, 0.0, "blank room below should not report a shift");
    let h = pt.geom.ys[2] - pt.geom.ys[1];
    assert_rect_near(run_rect(&d, 0, "Name"), name);
    assert_rect_near(run_rect(&d, 0, "Qty"), run_rect(&d, 0, "Qty"));
    let w2 = run_rect(&d, 0, "Widget");
    let t2 = run_rect(&d, 0, "Total");
    assert!((w2[1] - widget[1] - h).abs() < 0.05 && (w2[0] - widget[0]).abs() < 0.01, "{widget:?} -> {w2:?}");
    assert!((t2[1] - total[1] - h).abs() < 0.05 && (t2[0] - total[0]).abs() < 0.01, "{total:?} -> {t2:?}");
    let b = render(&d);
    assert!(dark_in(&b, [76.0, 104.0, 150.0, 126.0]) > 2, "header text was covered by its own shading");
    // DeleteRow shifts rows below up exactly and reports no shift below the table.
    let (bytes, geom) = lattice_doc(Some(202.0));
    let mut d = open(bytes);
    let total = run_rect(&d, 0, "Total");
    let foot = run_rect(&d, 0, "Footer note");
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::DeleteRow { row: 1 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.shifted_below, 0.0);
    let h = geom.ys[2] - geom.ys[1];
    let t2 = run_rect(&d, 0, "Total");
    assert!((t2[1] - total[1] + h).abs() < 0.05 && (t2[0] - total[0]).abs() < 0.01, "{total:?} -> {t2:?}");
    assert_rect_near(run_rect(&d, 0, "Footer note"), foot);

    // Editing a cell keeps its measured inset and baseline.
    let (bytes, geom) = lattice_doc(Some(260.0));
    let mut d = open(bytes);
    let before = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    let old = cell(&before[0], 0, 0);
    let old_left = old.pad_left;
    let old_base = old.baseline.unwrap();
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 0, 0, "Title").unwrap();
    let new = cell(&pt, 0, 0);
    assert_eq!(new.text, "Title");
    assert!((new.pad_left - old_left).abs() < 0.3, "pad_left drifted: {old_left} -> {}", new.pad_left);
    assert!((new.baseline.unwrap() - old_base).abs() < 0.20, "baseline drifted: {old_base} -> {:?}", new.baseline);
}

#[test]
fn runs_joined_in_a_cell_keep_their_word_space() {
    let xs = vec![72.0, 200.0];
    let ys = vec![100.0, 130.0];
    let uy = PH - (115.0 + (0.718 - 0.207) * 10.0 / 2.0);
    let mut c = simple_table_content(&xs, &ys, false);
    c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 78 {uy:.3} Td (Red ) Tj ET\n"));
    c.push_str(&format!("BT /F1 10 Tf 0 0 1 rg 105 {uy:.3} Td (blue) Tj ET\n"));
    let bytes = text_doc(&c, "");
    let mut d = open(bytes);
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 200.0, 130.0], xs, ys, spans: vec![], kind: table::TableKind::Stream };
    let ts = table::page_tables(&d, 0, vec![geom.clone()], &[]).unwrap();
    assert_eq!(cell(&ts[0], 0, 0).text, "Red blue");
    let (pt, _) = table::edit_cell(&mut d, 0, &geom, 0, 0, "Changed").unwrap();
    assert_eq!(cell(&pt, 0, 0).text, "Changed");
}

#[test]
fn shifted_below_reports_the_real_shift_only_when_content_moved() {
    let (bytes, geom) = lattice_doc(Some(260.0));
    let mut d = open(bytes);
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    assert_eq!(pt.unwrap().shifted_below, 0.0);
    let (bytes, geom) = lattice_doc(Some(202.0));
    let mut d = open(bytes);
    let h = geom.ys[2] - geom.ys[1];
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    let pt = pt.unwrap();
    assert!((pt.shifted_below - h).abs() < 0.1, "shifted_below {} vs h {}", pt.shifted_below, h);
    let (bytes, geom) = lattice_doc(Some(202.0));
    let mut d = open(bytes);
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::DeleteRow { row: 1 }).unwrap();
    assert_eq!(pt.unwrap().shifted_below, 0.0);
}

#[test]
fn annotations_follow_rows_and_refuse_when_they_span_removed_ones() {
    let (xs, ys, spans) = lattice_layout();
    let mut c = simple_table_content(&xs, &ys, true);
    for (rect, text, align) in lattice_texts() {
        fx_text(&mut c, rect, align, text, 10.0);
    }
    fx_text(&mut c, [72.0, 250.0, 500.0, 270.0], Align::Left, "Footer note", 10.0);
    // Highlight on the last row (page y 160..190): user y 602..632.
    let annots = "6 0 R";
    let extra = vec![
        b"<< /Type /Annot /Subtype /Highlight /Rect [80 610 140 620] /QuadPoints [80 620 140 620 80 610 140 610] /C [1 1 0] /Popup 7 0 R >>".to_vec(),
        b"<< /Type /Annot /Subtype /Popup /Rect [80 610 140 620] /Parent 6 0 R >>".to_vec(),
    ];
    let bytes = annot_doc(&c, annots, extra.clone());
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 366.0, 190.0], xs: xs.clone(), ys: ys.clone(), spans: spans.clone(), kind: table::TableKind::Lattice };
    let a_ref = Ref { src: 0, num: 6, gn: 0 };
    let p_ref = Ref { src: 0, num: 7, gn: 0 };
    let mut d = open(bytes);
    let before = annot_rect(&d, a_ref);
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddRow { at: 1 }).unwrap();
    assert_eq!(pt.unwrap().shifted_below, 0.0);
    let moved = annot_rect(&d, a_ref);
    assert!((moved[1] - before[1] + 30.0).abs() < 0.1 && (moved[3] - before[3] + 30.0).abs() < 0.1, "{before:?} -> {moved:?}");
    let pop = annot_rect(&d, p_ref);
    assert!((pop[1] - before[1] + 30.0).abs() < 0.1, "popup did not move: {pop:?}");

    // DeleteRow { row: 1 } deletes the row above the annotated one: annotation moves up by h.
    let bytes = annot_doc(&c, annots, extra.clone());
    let mut d = open(bytes);
    let before = annot_rect(&d, a_ref);
    table::edit_table(&mut d, 0, &geom, table::TableChange::DeleteRow { row: 1 }).unwrap();
    let moved = annot_rect(&d, a_ref);
    assert!((moved[1] - before[1] - 30.0).abs() < 0.1, "{before:?} -> {moved:?}");

    // Deleting the annotated row refuses cleanly and leaves it alone.
    let bytes = annot_doc(&c, annots, extra);
    let mut d = open(bytes);
    let before = annot_rect(&d, a_ref);
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::DeleteRow { row: 2 }).unwrap_err().to_string();
    assert!(err.contains("annotation spans this row"), "{err}");
    assert_eq!(annot_rect(&d, a_ref), before);
}

#[test]
fn column_changes_move_annotations_inside_kept_cells_and_refuse_straddling_ones() {
    let (xs, ys, spans) = lattice_layout();
    let mut c = simple_table_content(&xs, &ys, true);
    for (rect, text, align) in lattice_texts() {
        fx_text(&mut c, rect, align, text, 10.0);
    }
    // Highlight inside the right-aligned price cell on the body row: page x 320..360, y 135..155.
    let annots = "6 0 R";
    let extra = vec![
        b"<< /Type /Annot /Subtype /Highlight /Rect [320 637 360 657] /QuadPoints [320 657 360 657 320 637 360 637] /C [1 1 0] >>".to_vec(),
    ];
    let bytes = annot_doc(&c, annots, extra);
    let geom = table::TableGeomIn { rect: [72.0, 100.0, 366.0, 190.0], xs: xs.clone(), ys: ys.clone(), spans: spans.clone(), kind: table::TableKind::Lattice };
    let a_ref = Ref { src: 0, num: 6, gn: 0 };
    let mut d = open(bytes);
    let before = annot_rect(&d, a_ref);
    let (pt, _) = table::edit_table(&mut d, 0, &geom, table::TableChange::AddColumn { at: 3 }).unwrap();
    let pt = pt.unwrap();
    assert_eq!(pt.cols, 4);
    let after = annot_rect(&d, a_ref);
    let new_right = pt.geom.xs[3];
    let old_right = geom.xs[3];
    let dx = new_right - old_right;
    assert!((after[0] - before[0] - dx).abs() < 0.2, "{before:?} -> {after:?}, dx {dx}");

    // Highlight spanning two cells is refused on a column change.
    let mut c = simple_table_content(&xs, &ys, true);
    for (rect, text, align) in lattice_texts() {
        fx_text(&mut c, rect, align, text, 10.0);
    }
    let extra = vec![
        b"<< /Type /Annot /Subtype /Highlight /Rect [100 637 180 657] /QuadPoints [100 657 180 657 100 637 180 637] /C [1 1 0] >>".to_vec(),
    ];
    let bytes = annot_doc(&c, annots, extra);
    let mut d = open(bytes);
    let before = annot_rect(&d, a_ref);
    let err = table::edit_table(&mut d, 0, &geom, table::TableChange::AddColumn { at: 3 }).unwrap_err().to_string();
    assert!(err.contains("annotations"), "{err}");
    assert_eq!(annot_rect(&d, a_ref), before);
}
