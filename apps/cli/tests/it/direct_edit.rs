//! Direct editing from the CLI: moving text, deleting text, reflowing a paragraph to a width,
//! and editing tables cell by cell and structurally, then reopening the saved PDF.

use crate::common::*;
use reader_ops::edit::content;
use reader_ops::pdf::Obj;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::sync::Arc;

fn s(p: &Path) -> &str {
    p.to_str().unwrap()
}

/// A one-page PDF (Helvetica as F1) whose page draws content.
fn page_pdf(d: &Path, name: &str, content: &str) -> PathBuf {
    use lopdf::{Document, Object, Stream, dictionary};
    let mut doc = Document::with_version("1.7");
    let pages = doc.new_object_id();
    let font = doc.add_object(dictionary! { "Type" => "Font", "Subtype" => "Type1", "BaseFont" => "Helvetica", "Encoding" => "WinAnsiEncoding" });
    let contents = doc.add_object(Stream::new(dictionary! {}, content.as_bytes().to_vec()));
    let page = doc.add_object(dictionary! {
        "Type" => "Page", "Parent" => pages, "MediaBox" => vec![0.into(), 0.into(), 612.into(), 792.into()],
        "Contents" => contents, "Resources" => dictionary! { "Font" => dictionary! { "F1" => font } },
    });
    doc.objects.insert(pages, Object::Dictionary(dictionary! { "Type" => "Pages", "Count" => 1, "Kids" => vec![page.into()] }));
    let catalog = doc.add_object(dictionary! { "Type" => "Catalog", "Pages" => pages });
    doc.trailer.set("Root", catalog);
    let f = d.join(name);
    doc.save(&f).unwrap();
    f
}

fn text_of(f: &Path) -> String {
    ok(&["text", s(f)])
}

fn rect(v: &Value) -> [f64; 4] {
    serde_json::from_value(v.clone()).unwrap()
}

fn run_rects(f: &Path) -> Vec<[f64; 4]> {
    json(&["runs", s(f)])["pages"][0]["runs"].as_array().unwrap().iter().map(|r| rect(&r["rect"])).collect()
}

fn shifted(before: [f64; 4], dx: f64, dy: f64) -> [f64; 4] {
    [before[0] + dx, before[1] + dy, before[2] + dx, before[3] + dy]
}

fn near(a: [f64; 4], b: [f64; 4]) -> bool {
    (0..4).all(|k| (a[k] - b[k]).abs() < 0.05)
}

const PH: f64 = 792.0;

fn ops_doc(f: &Path) -> reader_ops::edit::EditDoc {
    let bytes = reader_ops::Bytes::open(f).unwrap();
    reader_ops::edit::open(Arc::new(bytes), None, Some(f)).unwrap()
}

fn runs_doc(f: &Path, page: usize) -> Vec<reader_ops::edit::text::Run> {
    reader_ops::edit::text::runs(&ops_doc(f), page).unwrap()
}

fn run_of(f: &Path, text: &str) -> reader_ops::edit::text::Run {
    runs_doc(f, 0)
        .into_iter()
        .find(|r| r.text == text)
        .unwrap_or_else(|| panic!("no run saying {text:?} in {}", f.display()))
}

fn page_content(f: &Path, page: usize) -> String {
    let doc = ops_doc(f);
    let pid = doc.page(page).unwrap();
    let pd = doc.get_dict(pid).unwrap();
    let mut out = Vec::new();
    match pd.get(b"Contents").map(|c| doc.resolve(c)) {
        Some(Obj::Array(a)) => {
            for o in a {
                if let Obj::Stream(s) = doc.resolve(&o) {
                    out.extend(doc.stream_decoded(&s).unwrap());
                    out.push(b'\n');
                }
            }
        }
        Some(Obj::Stream(s)) => out.extend(doc.stream_decoded(&s).unwrap()),
        _ => {}
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn no_transform_inside_bt(f: &Path) {
    let ops = content::parse(page_content(f, 0).as_bytes());
    let mut in_bt = false;
    for op in &ops {
        match op.operator.as_str() {
            "BT" => in_bt = true,
            "ET" => in_bt = false,
            "q" | "Q" | "cm" if in_bt => panic!("{} inside BT..ET in {}", op.operator, f.display()),
            _ => {}
        }
    }
}

fn render_file(f: &Path) -> reader_core::Bitmap {
    let bytes = std::fs::read(f).unwrap();
    let doc = reader_core::Document::from_bytes(bytes, None).unwrap();
    doc.render(&reader_core::RenderRequest::page(0, 1.0), &reader_core::CancelToken::new()).unwrap()
}

fn dark_pixels(b: &reader_core::Bitmap, rect: [f64; 4]) -> usize {
    let mut n = 0;
    let mut y = rect[1].ceil();
    while y < rect[3].floor() {
        let mut x = rect[0].ceil();
        while x < rect[2].floor() {
            let p = b.page_to_pixel.apply(reader_core::Point::new((x + 0.5) as f32, (y + 0.5) as f32));
            let (ix, iy) = (p.x.floor() as i32, p.y.floor() as i32);
            if ix >= 0 && iy >= 0 && ix < b.width as i32 && iy < b.height as i32 {
                let i = ((iy as u32 * b.width + ix as u32) * 4) as usize;
                if b.data[i] < 120 && b.data[i + 1] < 120 && b.data[i + 2] < 120 {
                    n += 1;
                }
            }
            x += 1.0;
        }
        y += 1.0;
    }
    n
}

fn pixel_at(b: &reader_core::Bitmap, x: f64, y: f64) -> [u8; 3] {
    let p = b.page_to_pixel.apply(reader_core::Point::new(x as f32, y as f32));
    let (ix, iy) = (p.x.floor() as i32, p.y.floor() as i32);
    assert!(ix >= 0 && iy >= 0 && ix < b.width as i32 && iy < b.height as i32, "pixel ({x}, {y}) is off the page");
    let i = ((iy as u32 * b.width + ix as u32) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

fn write_pdf(d: &Path, name: &str, objs: &[Vec<u8>]) -> PathBuf {
    let f = d.join(name);
    std::fs::write(&f, pdf_bytes(objs)).unwrap();
    f
}

fn page_objs(content: &[u8]) -> Vec<Vec<u8>> {
    page_objs_with(content, "", Vec::new())
}

fn page_objs_with(content: &[u8], resource_extra: &str, extra_objs: Vec<Vec<u8>>) -> Vec<Vec<u8>> {
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> {resource_extra} >> >>"
        )
        .into_bytes(),
        stream_obj("", content),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ];
    objs.extend(extra_objs);
    objs
}

/// Draw a ruled lattice table with Helvetica 10 pt cell text, in page space (top-left y down).
fn draw_table(c: &mut String, xs: &[f64], ys: &[f64], cells: &[&[&str]], stroke: &str, text_color: &str) {
    let cols = xs.len() - 1;
    let rows = ys.len() - 1;
    c.push_str(stroke);
    for &y in ys {
        let uy = PH - y;
        for w in xs.windows(2) {
            c.push_str(&format!("{} {} m {} {} l S\n", w[0], uy, w[1], uy));
        }
    }
    for &x in xs {
        for w in ys.windows(2) {
            c.push_str(&format!("{} {} m {} {} l S\n", x, PH - w[1], x, PH - w[0]));
        }
    }
    for r in 0..rows {
        for col in 0..cols {
            let baseline = (ys[r] + ys[r + 1]) / 2.0 + (0.718 - 0.207) * 10.0 / 2.0;
            c.push_str(&format!(
                "BT /F1 10 Tf {text_color} {} {} Td ({}) Tj ET\n",
                xs[col] + 6.0,
                PH - baseline,
                cells[r][col]
            ));
        }
    }
}

fn table_cells() -> [&'static [&'static str]; 3] {
    [&["Name", "Qty", "Price"], &["Widget", "2", "9.99"], &["Total", "3", "29.97"]]
}

fn paragraph_pdf(d: &Path, name: &str) -> PathBuf {
    let content = "BT /F1 12 Tf 14 TL 72 700 Td (alpha beta gamma delta epsilon) Tj T* (zeta eta theta iota kappa) Tj T* (lambda mu nu xi omicron) Tj ET\n";
    page_pdf(d, name, content)
}

/// A one-page PDF with a ruled 3 x 3 table and text in every cell.
fn table_pdf(d: &Path, name: &str) -> PathBuf {
    let xs = [72.0, 170.0, 268.0, 366.0];
    let ys = [100.0, 130.0, 160.0, 190.0];
    let mut c = String::new();
    c.push_str("0.75 w 0 0 0 RG\n");
    for &y in &ys {
        let uy = 792.0 - y;
        c.push_str(&format!("{} {} m {} {} l S\n", xs[0], uy, xs[3], uy));
    }
    for &x in &xs {
        c.push_str(&format!("{} {} m {} {} l S\n", x, 792.0 - ys[3], x, 792.0 - ys[0]));
    }
    let cells = [["Name", "Qty", "Price"], ["Widget", "2", "9.99"], ["Total", "3", "29.97"]];
    for (r, row) in cells.iter().enumerate() {
        for (col, text) in row.iter().enumerate() {
            let baseline = (ys[r] + ys[r + 1]) / 2.0 + 2.555;
            let x = xs[col] + 6.0;
            c.push_str(&format!("BT /F1 10 Tf {} {} Td ({text}) Tj ET\n", x, 792.0 - baseline));
        }
    }
    page_pdf(d, name, &c)
}

#[test]
fn move_text_moves_a_run_and_a_block() {
    let d = tmp("direct-move-text");

    let run_pdf = page_pdf(&d, "run.pdf", "BT /F1 12 Tf 72 700 Td (Move this run) Tj ET\n");
    let before = run_rects(&run_pdf);
    assert_eq!(before.len(), 1);
    let moved_run = d.join("run-moved.pdf");
    let rep = json(&["move-text", s(&run_pdf), "-p", "1", "-r", "1", "--dx", "12.5", "--dy", "-7", "-o", s(&moved_run)]);
    assert_eq!(rep["details"]["page"], 1, "{rep}");
    assert_eq!(rep["details"]["run"], 1, "{rep}");
    assert_eq!(rep["details"]["dx"], 12.5, "{rep}");
    assert_eq!(rep["details"]["dy"], -7.0, "{rep}");
    let after = run_rects(&moved_run);
    assert_eq!(after.len(), 1);
    assert!(near(after[0], shifted(before[0], 12.5, -7.0)), "{:?} -> {:?}", before, after);

    let block_pdf = paragraph_pdf(&d, "block.pdf");
    let blocks = json(&["blocks", s(&block_pdf)]);
    assert_eq!(blocks["pages"][0]["blocks"].as_array().unwrap().len(), 1, "{blocks}");
    let before = run_rects(&block_pdf);
    assert_eq!(before.len(), 3);
    let moved_block = d.join("block-moved.pdf");
    let rep = json(&["move-text", s(&block_pdf), "-p", "1", "-b", "1", "--dx", "6", "--dy", "9", "-o", s(&moved_block)]);
    assert_eq!(rep["details"]["block"], 1, "{rep}");
    let after = run_rects(&moved_block);
    assert_eq!(after.len(), before.len());
    for (old, now) in before.iter().zip(&after) {
        assert!(near(*now, shifted(*old, 6.0, 9.0)), "{old:?} -> {now:?}");
    }
}

#[test]
fn edit_text_deletes_and_reflows() {
    let d = tmp("direct-edit-text");
    let foos = page_pdf(
        &d,
        "foos.pdf",
        "BT /F1 12 Tf 72 700 Td (Foo) Tj ET\nBT /F1 12 Tf 72 660 Td (Foo) Tj ET\nBT /F1 12 Tf 72 620 Td (Foo) Tj ET\n",
    );
    let deleted_runs = d.join("no-foos.pdf");
    let rep = json(&["edit-text", s(&foos), "-p", "1", "--match", "Foo", "--all", "--delete", "-o", s(&deleted_runs)]);
    assert_eq!(rep["details"]["runs"], json!([1, 2, 3]), "{rep}");
    assert_eq!(rep["details"]["deleted"], 3, "{rep}");
    assert!(text_of(&deleted_runs).trim().is_empty(), "{}", text_of(&deleted_runs));

    let para = paragraph_pdf(&d, "para.pdf");
    let deleted_block = d.join("block-deleted.pdf");
    let rep = json(&["edit-text", s(&para), "-p", "1", "-b", "1", "--delete", "-o", s(&deleted_block)]);
    assert_eq!(rep["details"]["block"], 1, "{rep}");
    assert_eq!(rep["details"]["deleted"], true, "{rep}");
    let text = text_of(&deleted_block);
    for word in ["alpha", "beta", "gamma", "epsilon", "omicron"] {
        assert!(!text.contains(word), "{word} stayed in {text:?}");
    }

    let before = run_rects(&para);
    let reflowed = d.join("narrow.pdf");
    let rep = json(&["edit-text", s(&para), "-p", "1", "-b", "1", "--width", "72,140", "-o", s(&reflowed)]);
    assert_eq!(rep["details"]["block"], 1, "{rep}");
    assert_eq!(rep["details"]["width"], json!([72.0, 140.0]), "{rep}");
    let after = run_rects(&reflowed);
    assert!(after.len() > before.len(), "reflow didn't wrap to more lines: {} -> {}", before.len(), after.len());
    assert!(after.iter().all(|r| r[0] >= 71.5 && r[2] <= 142.0), "{after:?}");
    let text = text_of(&reflowed);
    for word in ["alpha", "beta", "gamma", "delta", "epsilon", "zeta", "omicron"] {
        assert!(text.contains(word), "{word} missing from {text:?}");
    }
}

#[test]
fn edit_table_edits_cells_and_structure_and_reopens() {
    let d = tmp("direct-edit-table");
    let pdf = table_pdf(&d, "table.pdf");

    let edited = d.join("cell.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--cell", "2,1", "--text", "Gadget", "-o", s(&edited)]);
    assert_eq!(rep["details"]["page"], 1, "{rep}");
    assert_eq!(rep["details"]["table"], 1, "{rep}");
    assert_eq!(rep["details"]["action"], "edit-cell", "{rep}");
    assert_eq!(rep["details"]["row"], 2, "{rep}");
    assert_eq!(rep["details"]["col"], 1, "{rep}");
    assert_eq!(rep["details"]["text"], "Gadget", "{rep}");
    assert_eq!(rep["details"]["rows"], 3, "{rep}");
    assert_eq!(rep["details"]["cols"], 3, "{rep}");
    assert!(rep["details"]["fallbacks"].is_array(), "{rep}");

    let added_row = d.join("added-row.pdf");
    let rep = json(&["edit-table", s(&edited), "-p", "1", "-t", "1", "--add-row", "4", "-o", s(&added_row)]);
    assert_eq!(rep["details"]["action"], "add-row", "{rep}");
    assert_eq!(rep["details"]["at"], 4, "{rep}");
    assert_eq!(rep["details"]["rows"], 4, "{rep}");
    assert_eq!(rep["details"]["cols"], 3, "{rep}");

    let deleted_row = d.join("deleted-row.pdf");
    let rep = json(&["edit-table", s(&added_row), "-p", "1", "-t", "1", "--delete-row", "3", "-o", s(&deleted_row)]);
    assert_eq!(rep["details"]["action"], "delete-row", "{rep}");
    assert_eq!(rep["details"]["row"], 3, "{rep}");
    assert_eq!(rep["details"]["rows"], 3, "{rep}");
    assert_eq!(rep["details"]["cols"], 3, "{rep}");

    let added_col = d.join("added-col.pdf");
    let rep = json(&["edit-table", s(&deleted_row), "-p", "1", "-t", "1", "--add-col", "4", "-o", s(&added_col)]);
    assert_eq!(rep["details"]["action"], "add-column", "{rep}");
    assert_eq!(rep["details"]["at"], 4, "{rep}");
    assert_eq!(rep["details"]["rows"], 3, "{rep}");
    assert_eq!(rep["details"]["cols"], 4, "{rep}");

    let final_pdf = d.join("final.pdf");
    let rep = json(&["edit-table", s(&added_col), "-p", "1", "-t", "1", "--delete-col", "3", "-o", s(&final_pdf)]);
    assert_eq!(rep["details"]["action"], "delete-column", "{rep}");
    assert_eq!(rep["details"]["col"], 3, "{rep}");
    assert_eq!(rep["details"]["rows"], 3, "{rep}");
    assert_eq!(rep["details"]["cols"], 3, "{rep}");

    // Reopen the saved PDF: the table is detected again and carries the edits.
    let md = ok(&["export", s(&final_pdf), "--to", "md", "--tables", "auto"]);
    assert!(md.contains('|'), "expected a Markdown table: {md:?}");
    assert!(md.contains("Gadget"), "{md:?}");
    assert!(md.contains("Name") && md.contains("Qty"), "{md:?}");
    for gone in ["Widget", "Price", "Total"] {
        assert!(!md.contains(gone), "{gone} stayed in {md:?}");
    }
    let text = text_of(&final_pdf);
    assert!(text.contains("Gadget"), "{text:?}");
    for gone in ["Widget", "Price", "Total"] {
        assert!(!text.contains(gone), "{gone} stayed in {text:?}");
    }

    // Deleting the table removes its content while the document still reopens.
    let deleted = d.join("table-deleted.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--delete", "-o", s(&deleted)]);
    assert_eq!(rep["details"]["action"], "delete-table", "{rep}");
    assert!(rep["details"].get("rows").is_none() && rep["details"].get("cols").is_none(), "{rep}");
    let text = text_of(&deleted);
    for gone in ["Name", "Widget", "Price"] {
        assert!(!text.contains(gone), "{gone} stayed in {text:?}");
    }
}

#[test]
fn edit_table_keeps_cell_colour_under_a_diagonal_watermark() {
    let d = tmp("direct-table-watermark");
    let xs = [72.0, 170.0, 268.0, 366.0];
    let ys = [100.0, 130.0, 160.0, 190.0];
    let mut c = String::new();
    c.push_str("0.85 g\nBT /F1 36 Tf 0.7071 0.7071 -0.7071 0.7071 80 420 Tm (DRAFT WATERMARK) Tj ET\n");
    draw_table(&mut c, &xs, &ys, &table_cells(), "0 0 0 RG 0.75 w\n", "0 0 0 rg");
    let pdf = write_pdf(&d, "watermark.pdf", &page_objs(c.as_bytes()));
    let out = d.join("edited.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--cell", "2,2", "--text", "Gadget", "-o", s(&out)]);
    assert_eq!(rep["details"]["action"], "edit-cell", "{rep}");
    let runs = runs_doc(&out, 0);
    let gadget = runs.iter().find(|r| r.text == "Gadget").expect("edited cell text");
    assert!(gadget.color[0] < 0.1 && gadget.color[1] < 0.1 && gadget.color[2] < 0.1, "watermark colour leaked into edited cell: {:?}", gadget.color);
    let untouched = runs.iter().find(|r| r.text == "Widget").expect("untouched cell text");
    assert!(untouched.color[0] < 0.1 && untouched.color[1] < 0.1 && untouched.color[2] < 0.1, "watermark colour leaked into table: {:?}", untouched.color);
    let wm = runs.iter().find(|r| r.text == "DRAFT WATERMARK").expect("watermark text");
    assert!((wm.color[0] - 0.85).abs() < 0.03, "watermark lost its light grey: {:?}", wm.color);
}

#[test]
fn edit_table_keeps_separation_colour_and_dark_pixels() {
    let d = tmp("direct-table-separation");
    let xs = [72.0, 200.0, 328.0];
    let ys = [100.0, 130.0, 160.0];
    let cells: [&[&str]; 2] = [&["Name", "Qty"], &["Widget", "9.99"]];
    let mut c = String::new();
    c.push_str("/CS1 cs 0.85 scn 72 662 256 30 re f\n");
    draw_table(&mut c, &xs, &ys, &cells, "/CS1 CS 1 SCN 0.75 w\n", "/CS1 cs 1 scn");
    let extra = vec![b"<< /FunctionType 2 /Domain [0 1] /C0 [1] /C1 [0] /N 1 >>".to_vec()];
    let pdf = write_pdf(
        &d,
        "separation.pdf",
        &page_objs_with(c.as_bytes(), "/ColorSpace << /CS1 [/Separation /Black /DeviceGray 6 0 R] >>", extra),
    );
    let cell_out = d.join("cell.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--cell", "2,1", "--text", "Edited", "-o", s(&cell_out)]);
    assert_eq!(rep["details"]["text"], "Edited", "{rep}");
    let content = page_content(&cell_out, 0);
    assert!(content.contains("/CS1 cs"), "edited cell lost /CS1 cs: {content}");
    assert!(content.contains("/CS1 CS"), "borders lost /CS1 CS: {content}");
    let edited = runs_doc(&cell_out, 0).into_iter().find(|r| r.text == "Edited").expect("edited cell");
    assert!(edited.color[0] < 0.1 && edited.color[1] < 0.1 && edited.color[2] < 0.1, "separation text read as white: {:?}", edited.color);
    let bmp = render_file(&cell_out);
    assert!(dark_pixels(&bmp, [76.0, 132.0, 190.0, 158.0]) > 2, "edited separation text is not rendered dark");

    let add_out = d.join("added.pdf");
    let rep = json(&["edit-table", s(&cell_out), "-p", "1", "-t", "1", "--add-row", "3", "-o", s(&add_out)]);
    assert_eq!(rep["details"]["action"], "add-row", "{rep}");
    assert_eq!(rep["details"]["rows"], 3, "{rep}");
    let content = page_content(&add_out, 0);
    assert!(content.contains("/CS1 cs"), "rebuilt table lost /CS1 cs: {content}");
    assert!(content.contains("/CS1 CS"), "rebuilt table lost /CS1 CS: {content}");
    let kept = runs_doc(&add_out, 0).into_iter().find(|r| r.text == "Edited").expect("kept cell");
    assert!(kept.color[0] < 0.1 && kept.color[1] < 0.1 && kept.color[2] < 0.1, "kept separation text read as white: {:?}", kept.color);
    let bmp = render_file(&add_out);
    assert!(dark_pixels(&bmp, [76.0, 132.0, 190.0, 158.0]) > 2, "kept separation text is not rendered dark");
}

#[test]
fn edit_table_add_row_shifts_two_line_footer_without_overprinting() {
    let d = tmp("direct-table-two-line-footer");
    let xs = [72.0, 200.0, 328.0];
    let ys = [100.0, 130.0, 160.0];
    let cells: [&[&str]; 2] = [&["Header", "Value"], &["Cell", "1"]];
    let mut c = String::new();
    draw_table(&mut c, &xs, &ys, &cells, "0 0 0 RG 0.75 w\n", "0 0 0 rg");
    let baseline = 175.0;
    c.push_str(&format!(
        "BT /F1 10 Tf 72 {:.2} Td (FOOTER ONE) Tj 0 -14 Td (FOOTER TWO) Tj ET\n",
        PH - baseline
    ));
    let pdf = write_pdf(&d, "footer.pdf", &page_objs(c.as_bytes()));
    let before1 = run_of(&pdf, "FOOTER ONE").rect;
    let before2 = run_of(&pdf, "FOOTER TWO").rect;
    assert!((before2[1] - before1[1] - 14.0).abs() < 0.05, "fixture footer lines aren't 14 pt apart: {before1:?} {before2:?}");
    let out = d.join("added.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--add-row", "3", "-o", s(&out)]);
    assert_eq!(rep["details"]["rows"], 3, "{rep}");
    let after1 = run_of(&out, "FOOTER ONE").rect;
    let after2 = run_of(&out, "FOOTER TWO").rect;
    assert!((after1[1] - before1[1] - 30.0).abs() < 0.5, "first footer line did not shift by one row height: {before1:?} -> {after1:?}");
    assert!((after2[1] - before2[1] - 30.0).abs() < 0.5, "second footer line did not shift with the first: {before2:?} -> {after2:?}");
    assert!((after2[1] - after1[1] - 14.0).abs() < 0.5, "footer lines overprint: {after1:?} {after2:?}");
    no_transform_inside_bt(&out);
}

#[test]
fn edit_table_add_row_keeps_clipped_line_visible_and_shared_clip_refuses() {
    let d = tmp("direct-table-clips");
    let xs = [72.0, 200.0, 328.0];
    let ys = [100.0, 130.0, 160.0];
    let cells: [&[&str]; 2] = [&["Cell", "Val"], &["Cell 2", "Val 2"]];
    let mut c = String::new();
    draw_table(&mut c, &xs, &ys, &cells, "0 0 0 RG 0.75 w\n", "0 0 0 rg");
    c.push_str("q 70 606 160 13 re W n BT /F1 10 Tf 72 610 Td (Clipped line) Tj ET Q\n");
    let pdf = write_pdf(&d, "clip.pdf", &page_objs(c.as_bytes()));
    let before = run_of(&pdf, "Clipped line").rect;
    let out = d.join("clip-added.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--add-row", "3", "-o", s(&out)]);
    assert_eq!(rep["details"]["rows"], 3, "{rep}");
    let after = run_of(&out, "Clipped line").rect;
    assert!((after[1] - before[1] - 30.0).abs() < 0.5, "clipped line did not shift: {before:?} -> {after:?}");
    let bmp = render_file(&out);
    assert!(dark_pixels(&bmp, [after[0] + 1.0, after[1] + 1.0, after[2] - 1.0, after[3] - 1.0]) > 2, "shifted clipped line is not visible");

    let mut c = String::new();
    draw_table(&mut c, &xs, &ys, &cells, "0 0 0 RG 0.75 w\n", "0 0 0 rg");
    c.push_str("q 60 606 200 126 re W n\n");
    c.push_str("BT /F1 10 Tf 72 720 Td (Above line) Tj ET\n");
    c.push_str("BT /F1 10 Tf 72 610 Td (Clipped line) Tj ET\nQ\n");
    let shared = write_pdf(&d, "shared.pdf", &page_objs(c.as_bytes()));
    let refused = d.join("shared-refused.pdf");
    let o = run(&["edit-table", s(&shared), "-p", "1", "-t", "1", "--add-row", "3", "-o", s(&refused)]);
    assert!(!o.status.success(), "shared tight clip edit unexpectedly succeeded");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("clipped"), "refusal doesn't mention the clip: {err}");
}

#[test]
fn edit_table_on_a_form_xobject_is_refused() {
    let d = tmp("direct-table-form");
    let xs = [72.0, 170.0, 268.0, 366.0];
    let ys = [100.0, 130.0, 160.0, 190.0];
    let mut form = String::new();
    draw_table(&mut form, &xs, &ys, &table_cells(), "0 0 0 RG 0.75 w\n", "0 0 0 rg");
    let form_obj = stream_obj(
        "/Type /XObject /Subtype /Form /BBox [0 0 612 792] /Resources << /Font << /F1 5 0 R >> >>",
        form.as_bytes(),
    );
    let pdf = write_pdf(
        &d,
        "form.pdf",
        &page_objs_with(b"q /Fm1 Do Q\n", "/XObject << /Fm1 6 0 R >>", vec![form_obj]),
    );
    let out = d.join("form-edited.pdf");
    let o = run(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--cell", "2,2", "--text", "Gadget", "-o", s(&out)]);
    assert!(!o.status.success(), "editing a table in a form XObject unexpectedly succeeded");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("form") || err.contains("table"), "refusal doesn't explain the form table: {err}");
}

#[test]
fn edit_table_refuses_ticks_and_images_and_keeps_a_backdrop() {
    let d = tmp("direct-table-unclassified");
    let xs = [72.0, 170.0, 268.0, 366.0];
    let ys = [100.0, 130.0, 160.0, 190.0];
    let mut c = String::new();
    draw_table(&mut c, &xs, &ys, &table_cells(), "0 0 0 RG 0.75 w\n", "0 0 0 rg");
    c.push_str("q 0 0 0 RG 1 w 80 670 m 85 665 l 91 677 l S Q\n");
    let tick = write_pdf(&d, "tick.pdf", &page_objs(c.as_bytes()));
    let out = d.join("tick-edited.pdf");
    let o = run(&["edit-table", s(&tick), "-p", "1", "-t", "1", "--add-row", "2", "-o", s(&out)]);
    assert!(!o.status.success(), "adding a row over a tick unexpectedly succeeded");
    assert!(String::from_utf8_lossy(&o.stderr).contains("drawings or images"), "tick refusal isn't clear: {}", String::from_utf8_lossy(&o.stderr));

    let mut c = String::new();
    draw_table(&mut c, &xs, &ys, &table_cells(), "0 0 0 RG 0.75 w\n", "0 0 0 rg");
    c.push_str("q 20 0 0 20 90 660 cm /Im1 Do Q\n");
    let image = vec![stream_obj(
        "/Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        &[200, 30, 40],
    )];
    let img = write_pdf(&d, "image.pdf", &page_objs_with(c.as_bytes(), "/XObject << /Im1 6 0 R >>", image));
    let out = d.join("image-edited.pdf");
    let o = run(&["edit-table", s(&img), "-p", "1", "-t", "1", "--add-row", "2", "-o", s(&out)]);
    assert!(!o.status.success(), "adding a row over an image unexpectedly succeeded");
    assert!(String::from_utf8_lossy(&o.stderr).contains("drawings or images"), "image refusal isn't clear: {}", String::from_utf8_lossy(&o.stderr));

    let mut c = String::new();
    c.push_str("0.2 0.6 0.9 rg 60 592 320 130 re f\n");
    draw_table(&mut c, &xs, &ys, &table_cells(), "0 0 0 RG 0.75 w\n", "0 0 0 rg");
    let back = write_pdf(&d, "backdrop.pdf", &page_objs(c.as_bytes()));
    let out = d.join("backdrop-edited.pdf");
    let rep = json(&["edit-table", s(&back), "-p", "1", "-t", "1", "--add-row", "2", "-o", s(&out)]);
    assert_eq!(rep["details"]["rows"], 4, "{rep}");
    let bmp = render_file(&out);
    let panel = pixel_at(&bmp, 200.5, 145.5);
    assert!(panel[0] < 90 && panel[1] > 120 && panel[2] > 190, "backdrop panel was punched out: {panel:?}");
    let outside = pixel_at(&bmp, 62.5, 195.5);
    assert!(outside[0] < 90 && outside[1] > 120 && outside[2] > 190, "backdrop outside the table changed: {outside:?}");
}

#[test]
fn edit_table_cell_with_unclosed_q_stays_in_its_cell() {
    let d = tmp("direct-table-unclosed-q");
    let xs = [72.0, 170.0, 268.0, 366.0];
    let ys = [200.0, 230.0, 260.0, 290.0];
    let mut c = String::from("q 1 0 0 1 50 50 cm\nq 1 0 0 1 50 50 cm\n");
    draw_table(&mut c, &xs, &ys, &table_cells(), "0 0 0 RG 0.75 w\n", "0 0 0 rg");
    let pdf = write_pdf(&d, "unbalanced.pdf", &page_objs(c.as_bytes()));
    let out = d.join("unbalanced-edited.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--cell", "2,1", "--text", "Gadget", "-o", s(&out)]);
    assert_eq!(rep["details"]["action"], "edit-cell", "{rep}");
    let rect = run_of(&out, "Gadget").rect;
    assert!(rect[0] >= 172.0 && rect[2] <= 270.0, "edited cell text is outside its cell horizontally: {rect:?}");
    assert!(rect[1] >= 130.0 && rect[3] <= 160.0, "edited cell text is outside its cell vertically: {rect:?}");
}

#[test]
fn move_text_inside_a_tight_clip_is_refused() {
    let d = tmp("direct-clip-move");
    let plain = page_pdf(&d, "plain.pdf", "BT /F1 12 Tf 72 700 Td (Clipped text) Tj ET\n");
    let r = run_rects(&plain)[0];
    let (ux, uy, uw, uh) = (r[0] - 0.2, 792.0 - r[3] - 0.2, r[2] - r[0] + 0.4, r[3] - r[1] + 0.4);
    let content = format!("q {ux:.3} {uy:.3} {uw:.3} {uh:.3} re W n BT /F1 12 Tf 72 700 Td (Clipped text) Tj ET Q\n");
    let pdf = page_pdf(&d, "clipped.pdf", &content);
    let out = d.join("moved.pdf");
    let o = run(&["move-text", s(&pdf), "-p", "1", "-r", "1", "--dx", "2", "-o", s(&out)]);
    assert!(!o.status.success(), "moving tight-clipped text unexpectedly succeeded");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("clipped"), "refusal doesn't mention the clip: {err}");
}

#[test]
fn commands_json_reports_the_command_count() {
    let doc = json(&["commands"]);
    let commands = doc["commands"].as_array().unwrap();
    assert_eq!(commands.len(), 91, "commands --json reports {} commands", commands.len());
    for name in ["move-text", "edit-table"] {
        assert!(commands.iter().any(|c| c["name"] == name), "{name} missing from commands");
    }
    let edit_text = commands.iter().find(|c| c["name"] == "edit-text").unwrap();
    let args: Vec<&str> = edit_text["args"].as_array().unwrap().iter().map(|a| a["name"].as_str().unwrap()).collect();
    assert!(args.contains(&"delete") && args.contains(&"width"), "{args:?}");
}

#[test]
fn edit_table_two_colour_runs_shift_once_on_add_row() {
    let d = tmp("direct-table-two-colour");
    let xs = [72.0, 200.0, 328.0];
    let ys = [100.0, 130.0, 160.0];
    let base = |cy: f64| cy + (0.718 - 0.207) * 10.0 / 2.0;
    let mut c = String::new();
    c.push_str("0 0 0 RG 0.75 w\n");
    for &y in &ys {
        c.push_str(&format!("{} {} m {} {} l S\n", xs[0], PH - y, xs[2], PH - y));
    }
    for &x in &xs {
        c.push_str(&format!("{} {} m {} {} l S\n", x, PH - ys[2], x, PH - ys[0]));
    }
    for (i, t) in ["Name", "Qty"].iter().enumerate() {
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg {} {:.3} Td ({t}) Tj ET\n", xs[i] + 6.0, PH - base(115.0)));
    }
    c.push_str(&format!(
        "BT /F1 10 Tf 0 0 0 rg 78 {:.3} Td (Crimson ) Tj 0 0 1 rg (navy) Tj ET\n",
        PH - base(145.0)
    ));
    c.push_str(&format!(
        "BT /F1 10 Tf 0 0 0 rg 78 {:.3} Td (Scarlet ) Tj 0 0 1 rg (azure) Tj ET\n",
        PH - 171.0
    ));
    let pdf = write_pdf(&d, "two-colour.pdf", &page_objs(c.as_bytes()));
    let words = ["Crimson ", "navy", "Scarlet ", "azure"];
    let before: Vec<[f64; 4]> = words.iter().map(|t| run_of(&pdf, t).rect).collect();
    let out = d.join("added.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--add-row", "2", "-o", s(&out)]);
    assert_eq!(rep["details"]["action"], "add-row", "{rep}");
    assert_eq!(rep["details"]["rows"], 3, "{rep}");
    for (i, t) in words.iter().enumerate() {
        let after = run_of(&out, t).rect;
        assert!((after[0] - before[i][0]).abs() < 0.05, "{t} moved sideways: {:?} -> {after:?}", before[i]);
        assert!(
            (after[1] - before[i][1] - 30.0).abs() < 0.1,
            "{t} didn't shift once by one row height: {:?} -> {after:?}",
            before[i]
        );
    }
    no_transform_inside_bt(&out);
}

#[test]
fn edit_table_shared_tj_refuses_cell_and_column_edits() {
    let d = tmp("direct-table-shared-run");
    let xs = [72.0, 170.0, 268.0];
    let ys = [100.0, 130.0, 160.0];
    let base = |cy: f64| cy + (0.718 - 0.207) * 10.0 / 2.0;
    let mut c = String::new();
    c.push_str("0 0 0 RG 0.75 w\n");
    for &y in &ys {
        c.push_str(&format!("{} {} m {} {} l S\n", xs[0], PH - y, xs[2], PH - y));
    }
    for &x in &xs {
        c.push_str(&format!("{} {} m {} {} l S\n", x, PH - ys[2], x, PH - ys[0]));
    }
    for (i, t) in ["Name", "Qty"].iter().enumerate() {
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg {} {:.3} Td ({t}) Tj ET\n", xs[i] + 6.0, PH - base(115.0)));
    }
    c.push_str(&format!(
        "BT /F1 10 Tf 0 0 0 rg 78 {:.3} Td [(Widget) -10000 (10)] TJ ET\n",
        PH - base(145.0)
    ));
    let pdf = write_pdf(&d, "shared.pdf", &page_objs(c.as_bytes()));
    let cell_out = d.join("cell.pdf");
    let o = run(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--cell", "2,1", "--text", "Gadget", "-o", s(&cell_out)]);
    assert!(!o.status.success(), "editing a cell under a shared TJ unexpectedly succeeded");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("shares a text run"), "cell refusal isn't clear: {err}");
    let col_out = d.join("col.pdf");
    let o = run(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--add-col", "2", "-o", s(&col_out)]);
    assert!(!o.status.success(), "adding a column beside a shared TJ unexpectedly succeeded");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("text run"), "column refusal isn't clear: {err}");
}

#[test]
fn edit_table_partial_ticks_refuse_and_mixed_border_widths_and_open_sides_are_preserved() {
    let d = tmp("direct-table-borders");
    let xs = [72.0, 170.0, 268.0, 366.0];
    let ys = [100.0, 130.0, 160.0, 190.0];
    let mut c = String::new();
    draw_table(&mut c, &xs, &ys, &table_cells(), "0 0 0 RG 0.75 w\n", "0 0 0 rg");
    c.push_str(&format!("q 0 0 0 RG 0.5 w 100 {} m 110 {} l S Q\n", PH - 130.0, PH - 130.0));
    let tick = write_pdf(&d, "tick.pdf", &page_objs(c.as_bytes()));
    let out = d.join("tick-out.pdf");
    let o = run(&["edit-table", s(&tick), "-p", "1", "-t", "1", "--add-row", "2", "-o", s(&out)]);
    assert!(!o.status.success(), "adding a row beside a partial tick unexpectedly succeeded");
    assert!(
        String::from_utf8_lossy(&o.stderr).contains("drawings or images"),
        "partial tick refusal isn't clear: {}",
        String::from_utf8_lossy(&o.stderr)
    );

    let mut c = String::new();
    let base = |cy: f64| cy + (0.718 - 0.207) * 10.0 / 2.0;
    let cells = [["Name", "Qty", "Price"], ["Widget", "2", "9.99"], ["Total", "3", "29.97"]];
    // Thick 2 pt top and side outer borders, thin 0.5 pt inner rules, and no bottom border.
    c.push_str(&format!("0 0 0 RG 2 w {} {} m {} {} l S\n", xs[0], PH - ys[0], xs[3], PH - ys[0]));
    for &x in &[xs[0], xs[3]] {
        c.push_str(&format!("{} {} m {} {} l S\n", x, PH - ys[3], x, PH - ys[0]));
    }
    c.push_str("0 0 0 RG 0.5 w\n");
    for &y in &ys[1..3] {
        c.push_str(&format!("{} {} m {} {} l S\n", xs[0], PH - y, xs[3], PH - y));
    }
    for &x in &xs[1..3] {
        c.push_str(&format!("{} {} m {} {} l S\n", x, PH - ys[3], x, PH - ys[0]));
    }
    c.push_str("0 0 0 rg\n");
    for (r, row) in cells.iter().enumerate() {
        for (col, text) in row.iter().enumerate() {
            c.push_str(&format!(
                "BT /F1 10 Tf {} {:.3} Td ({text}) Tj ET\n",
                xs[col] + 6.0,
                PH - base((ys[r] + ys[r + 1]) / 2.0)
            ));
        }
    }
    let pdf = write_pdf(&d, "mixed.pdf", &page_objs(c.as_bytes()));
    let out = d.join("mixed-out.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--add-row", "4", "-o", s(&out)]);
    assert_eq!(rep["details"]["rows"], 4, "{rep}");
    let content = page_content(&out, 0);
    let ops = content::parse(content.as_bytes());
    let widths: Vec<f64> = ops
        .iter()
        .filter(|o| o.operator == "w")
        .filter_map(|o| o.operands.first().and_then(|x| x.as_f64()))
        .collect();
    assert!(widths.iter().any(|w| (w - 2.0).abs() < 0.01), "thick border width lost: {widths:?}");
    assert!(widths.iter().any(|w| (w - 0.5).abs() < 0.01), "thin inner rule width lost: {widths:?}");
    let mut last: Option<(f64, f64)> = None;
    for op in &ops {
        let n = |i: usize| op.operands.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0);
        match op.operator.as_str() {
            "m" | "l" => {
                let p = (n(0), n(1));
                if op.operator == "l"
                    && let Some(q) = last
                    && (p.1 - q.1).abs() < 0.5
                    && (p.0 - q.0).abs() > 5.0
                {
                    assert!((p.1 - (PH - 190.0)).abs() > 1.0, "missing old bottom border was invented at {p:?}");
                    assert!((p.1 - (PH - 220.0)).abs() > 1.0, "missing new bottom border was invented at {p:?}");
                }
                last = Some(p);
            }
            _ => {}
        }
    }
}

#[test]
fn edit_table_add_row_leaves_a_neighbouring_column_untouched() {
    let d = tmp("direct-table-neighbour-column");
    let xs = [306.0, 423.0, 540.0];
    let ys = [100.0, 130.0, 160.0];
    let base = |cy: f64| cy + (0.718 - 0.207) * 10.0 / 2.0;
    let mut c = String::new();
    c.push_str("0 0 0 RG 0.75 w\n");
    for &y in &ys {
        c.push_str(&format!("{} {} m {} {} l S\n", xs[0], PH - y, xs[2], PH - y));
    }
    for &x in &xs {
        c.push_str(&format!("{} {} m {} {} l S\n", x, PH - ys[2], x, PH - ys[0]));
    }
    for (r, row) in [["Item", "Amt"], ["Widget", "9.99"]].iter().enumerate() {
        for (col, text) in row.iter().enumerate() {
            c.push_str(&format!(
                "BT /F1 10 Tf 0 0 0 rg {} {:.3} Td ({text}) Tj ET\n",
                xs[col] + 6.0,
                PH - base((ys[r] + ys[r + 1]) / 2.0)
            ));
        }
    }
    let left_words = ["left one", "left two", "left three", "left four", "left five"];
    for (i, t) in left_words.iter().enumerate() {
        let y = 120.0 + i as f64 * 25.0;
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 50 {} Td ({t}) Tj ET\n", PH - y));
    }
    c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 310 {} Td (right footer) Tj ET\n", PH - 172.0));
    let pdf = write_pdf(&d, "two-cols.pdf", &page_objs(c.as_bytes()));
    let before: Vec<[f64; 4]> = left_words.iter().map(|t| run_of(&pdf, t).rect).collect();
    let before_footer = run_of(&pdf, "right footer").rect;
    let out = d.join("added.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--add-row", "3", "-o", s(&out)]);
    assert_eq!(rep["details"]["rows"], 3, "{rep}");
    for (i, t) in left_words.iter().enumerate() {
        let after = run_of(&out, t).rect;
        assert!(near(after, before[i]), "left-column {t} moved: {:?} -> {after:?}", before[i]);
    }
    let after_footer = run_of(&out, "right footer").rect;
    assert!(
        (after_footer[1] - before_footer[1] - 30.0).abs() < 0.5,
        "right-column footer didn't shift: {:?} -> {after_footer:?}",
        before_footer
    );
}

#[test]
fn edit_table_cell_with_two_point_inset_keeps_its_first_letter_unclipped() {
    let d = tmp("direct-table-inset-clip");
    let xs = [72.0, 200.0, 328.0];
    let ys = [100.0, 130.0, 160.0];
    let base = |cy: f64| cy + (0.718 - 0.207) * 10.0 / 2.0;
    let mut c = String::new();
    c.push_str("0 0 0 RG 0.75 w\n");
    for &y in &ys {
        c.push_str(&format!("{} {} m {} {} l S\n", xs[0], PH - y, xs[2], PH - y));
    }
    for &x in &xs {
        c.push_str(&format!("{} {} m {} {} l S\n", x, PH - ys[2], x, PH - ys[0]));
    }
    for (i, t) in ["Name", "Qty"].iter().enumerate() {
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg {} {:.3} Td ({t}) Tj ET\n", xs[i] + 6.0, PH - base(115.0)));
    }
    c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 74 {:.3} Td (Widget) Tj ET\n", PH - base(145.0)));
    c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 206 {:.3} Td (9.99) Tj ET\n", PH - base(145.0)));
    let pdf = write_pdf(&d, "inset.pdf", &page_objs(c.as_bytes()));
    let out = d.join("edited.pdf");
    let rep = json(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--cell", "2,1", "--text", "Wiggly", "-o", s(&out)]);
    assert_eq!(rep["details"]["text"], "Wiggly", "{rep}");
    let ops = content::parse(page_content(&out, 0).as_bytes());
    let mut last_re: Option<(f64, f64, f64, f64)> = None;
    let mut clips = Vec::new();
    for op in &ops {
        let n = |i: usize| op.operands.get(i).and_then(|x| x.as_f64()).unwrap_or(0.0);
        match op.operator.as_str() {
            "re" => last_re = Some((n(0), n(1), n(2), n(3))),
            "W" => {
                if let Some(r) = last_re {
                    clips.push(r);
                }
            }
            _ => {}
        }
    }
    let expected = (72.5, PH - 159.5, 127.0, 29.0);
    assert!(
        clips.iter().any(|r| {
            (r.0 - expected.0).abs() < 0.1
                && (r.1 - expected.1).abs() < 0.1
                && (r.2 - expected.2).abs() < 0.1
                && (r.3 - expected.3).abs() < 0.1
        }),
        "edited cell clip is not the cell bounds: {clips:?}"
    );
    let bmp = render_file(&out);
    assert!(dark_pixels(&bmp, [73.0, 136.0, 76.0, 156.0]) > 0, "first letter is missing from the rendered cell");
}

#[test]
fn edit_table_growing_a_nonstandard_or_embedded_font_cell_is_refused() {
    let d = tmp("direct-table-embedded-font");
    let xs = [72.0, 200.0, 328.0];
    let ys = [100.0, 130.0, 160.0];
    let base = |cy: f64| cy + (0.718 - 0.207) * 10.0 / 2.0;
    let mut c = String::new();
    c.push_str("0 0 0 RG 0.75 w\n");
    for &y in &ys {
        c.push_str(&format!("{} {} m {} {} l S\n", xs[0], PH - y, xs[2], PH - y));
    }
    for &x in &xs {
        c.push_str(&format!("{} {} m {} {} l S\n", x, PH - ys[2], x, PH - ys[0]));
    }
    for (i, t) in ["Name", "Qty"].iter().enumerate() {
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg {} {:.3} Td ({t}) Tj ET\n", xs[i] + 6.0, PH - base(115.0)));
    }
    c.push_str(&format!("BT /F2 10 Tf 0 0 0 rg 78 {:.3} Td (Widget) Tj ET\n", PH - base(145.0)));
    c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 206 {:.3} Td (9.99) Tj ET\n", PH - base(145.0)));
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> >>".to_vec(),
        stream_obj("", c.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /DejaVuSerif /Encoding /WinAnsiEncoding >>".to_vec(),
    ];
    let pdf = write_pdf(&d, "embedded.pdf", &objs);
    let out = d.join("edited.pdf");
    let long = "A very long description that should wrap onto several lines inside this narrow cell";
    let o = run(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--cell", "2,1", "--text", long, "-o", s(&out)]);
    assert!(!o.status.success(), "growing a non-standard font cell unexpectedly succeeded");
    let err = String::from_utf8_lossy(&o.stderr);
    assert!(err.contains("embedded font"), "refusal doesn't explain the embedded font: {err}");
}

#[test]
fn edit_table_delete_row_under_merged_cell_recenters_or_refuses() {
    let d = tmp("direct-table-merged-del-row");
    let xs = [72.0, 200.0, 328.0];
    let ys = [100.0, 128.0, 156.0, 184.0];
    let make = |name: &str, merged_text: &str| {
        let mut c = String::new();
        c.push_str("0 0 0 RG 0.75 w\n");
        // Full horizontal rules on top, below row 2, and bottom; row 1/2 divider only in col 2.
        for &y in &[ys[0], ys[2], ys[3]] {
            c.push_str(&format!("{} {} m {} {} l S\n", xs[0], PH - y, xs[2], PH - y));
        }
        c.push_str(&format!("{} {} m {} {} l S\n", xs[1], PH - ys[1], xs[2], PH - ys[1]));
        for &x in &xs {
            c.push_str(&format!("{} {} m {} {} l S\n", x, PH - ys[3], x, PH - ys[0]));
        }
        c.push_str(merged_text);
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 206 {:.3} Td (Sub1) Tj ET\n", PH - 117.0));
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 206 {:.3} Td (Sub2) Tj ET\n", PH - 145.0));
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 78 {:.3} Td (BodyA) Tj ET\n", PH - 173.0));
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 206 {:.3} Td (BodyB) Tj ET\n", PH - 173.0));
        let objs = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
            stream_obj("", c.as_bytes()),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        ];
        write_pdf(&d, name, &objs)
    };
    // One-line merged header centred on the y=128 seam: deleting row 1 shifts it inside [100, 128].
    let one = make("one.pdf", &format!("BT /F1 10 Tf 0 0 0 rg 78 {:.3} Td (Wage) Tj ET\n", PH - 131.0));
    let out_one = d.join("one-out.pdf");
    let o = run(&["edit-table", s(&one), "-p", "1", "-t", "1", "--delete-row", "1", "-o", s(&out_one)]);
    assert!(o.status.success(), "deleting row 1 failed: {}", String::from_utf8_lossy(&o.stderr));
    let wage = run_of(&out_one, "Wage");
    assert!(wage.rect[1] >= 100.5 && wage.rect[3] <= 127.5, "merged header crossed the rule: {:?}", wage.rect);

    // Tall 3-line merged header cannot fit in one 28 pt row: deleting row 2 is refused.
    let tall_text = format!(
        "BT /F1 10 Tf 0 0 0 rg 78 {:.3} Td (Annual) Tj 0 -14 Td (Taxable) Tj 0 -14 Td (Wage) Tj ET\n",
        PH - 116.0
    );
    let tall = make("tall.pdf", &tall_text);
    let out_tall = d.join("tall-out.pdf");
    let o = run(&["edit-table", s(&tall), "-p", "1", "-t", "1", "--delete-row", "2", "-o", s(&out_tall)]);
    assert!(!o.status.success(), "deleting row under a too-tall merged header succeeded");
    assert!(String::from_utf8_lossy(&o.stderr).contains("merged cell"), "unexpected error: {}", String::from_utf8_lossy(&o.stderr));
}

#[test]
fn edit_table_overlapping_rules_keep_later_painted_color_and_refuse_narrow_stripe() {
    let d = tmp("direct-table-rule-order");
    let xs = [72.0, 200.0, 328.0];
    let ys = [100.0, 130.0, 160.0];
    let make = |name: &str, first: &str, second: &str| {
        let mut c = String::new();
        for style in [first, second] {
            c.push_str(style);
            c.push('\n');
            for &y in &ys {
                c.push_str(&format!("{} {} m {} {} l S\n", xs[0], PH - y, xs[2], PH - y));
            }
            for &x in &xs {
                c.push_str(&format!("{} {} m {} {} l S\n", x, PH - ys[2], x, PH - ys[0]));
            }
        }
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 78 {:.3} Td (A) Tj ET\n", PH - 118.0));
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 206 {:.3} Td (B) Tj ET\n", PH - 118.0));
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 78 {:.3} Td (C) Tj ET\n", PH - 148.0));
        c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 206 {:.3} Td (D) Tj ET\n", PH - 148.0));
        let objs = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
            stream_obj("", c.as_bytes()),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        ];
        write_pdf(&d, name, &objs)
    };
    // White 2 pt grid painted first, black 2 pt grid painted second: black must survive.
    let pdf = make("bw.pdf", "1 1 1 RG 2 w", "0 0 0 RG 2 w");
    let out = d.join("bw-out.pdf");
    let o = run(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--add-row", "2", "-o", s(&out)]);
    assert!(o.status.success(), "add-row failed: {}", String::from_utf8_lossy(&o.stderr));
    let bmp = render_file(&out);
    assert!(dark_pixels(&bmp, [198.0, 102.0, 202.0, 128.0]) > 10, "black divider painted over white vanished");

    // Narrower white 0.5 pt rule painted over wider black 2 pt rule: refused rather than flattened.
    let striped = make("striped.pdf", "0 0 0 RG 2 w", "1 1 1 RG 0.5 w");
    let out_s = d.join("striped-out.pdf");
    let o = run(&["edit-table", s(&striped), "-p", "1", "-t", "1", "--add-row", "2", "-o", s(&out_s)]);
    assert!(!o.status.success(), "layered narrower rule over wider rule unexpectedly succeeded");
}

#[test]
fn edit_table_delete_col_keeps_staggered_right_edge_divider() {
    let d = tmp("direct-table-staggered-col");
    let xs = [72.0, 172.0, 272.0, 372.0];
    let ys = [100.0, 130.0, 160.0];
    let mut c = String::new();
    c.push_str("0 0 0 RG 2 w\n");
    for &y in &ys {
        c.push_str(&format!("{} {} m {} {} l S\n", xs[0], PH - y, xs[3], PH - y));
    }
    // Outer vertical edges on both rows.
    for &x in &[xs[0], xs[3]] {
        c.push_str(&format!("{} {} m {} {} l S\n", x, PH - ys[2], x, PH - ys[0]));
    }
    // Row 0 has divider at xs[1] only; row 1 has divider at xs[2] only (staggered).
    c.push_str(&format!("{} {} m {} {} l S\n", xs[1], PH - ys[1], xs[1], PH - ys[0]));
    c.push_str(&format!("{} {} m {} {} l S\n", xs[2], PH - ys[2], xs[2], PH - ys[1]));
    c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 78 {:.3} Td (Name) Tj ET\n", PH - 118.0));
    c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 178 {:.3} Td (Note) Tj ET\n", PH - 118.0));
    c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 78 {:.3} Td (Address) Tj ET\n", PH - 148.0));
    c.push_str(&format!("BT /F1 10 Tf 0 0 0 rg 278 {:.3} Td (City) Tj ET\n", PH - 148.0));
    let objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream_obj("", c.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
    ];
    let pdf = write_pdf(&d, "staggered.pdf", &objs);
    let out = d.join("staggered-out.pdf");
    // Deleting middle col 2 leaves two equal 150 pt columns meeting at x = 222.
    let o = run(&["edit-table", s(&pdf), "-p", "1", "-t", "1", "--delete-col", "2", "-o", s(&out)]);
    assert!(o.status.success(), "delete-col failed: {}", String::from_utf8_lossy(&o.stderr));
    let bmp = render_file(&out);
    assert!(dark_pixels(&bmp, [220.0, 102.0, 224.0, 128.0]) > 10, "row 0 divider at x=222 missing");
    assert!(dark_pixels(&bmp, [220.0, 132.0, 224.0, 158.0]) > 10, "row 1 staggered right-edge divider at x=222 missing");
}

