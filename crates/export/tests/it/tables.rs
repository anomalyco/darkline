//! Regression guards for borderless grouped tables (#420): single-cell group subheaders inside a
//! borderless column grid stay in the table so no header or trailing groups are dropped in
//! Markdown or XLSX, while wide prose between two separate tables does not merge them.

use reader_core::{CancelToken, Document};
use reader_export::{Block, Format, Options, Pass, Tables, export, flow, plain};
#[cfg(feature = "xlsx")]
use reader_export::Sheets;

/// A PDF from object bodies (each without `N 0 obj`).
fn pdf(objs: &[String]) -> Vec<u8> {
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

fn page_pdf(content: &str) -> Vec<u8> {
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ])
}

fn text_at(out: &mut String, x: f32, y: f32, s: &str) {
    let escaped = s.replace('\\', "\\\\").replace('(', "\\(").replace(')', "\\)");
    *out += &format!("BT /F1 12 Tf {x} {y} Td ({escaped}) Tj ET\n");
}

fn row3(out: &mut String, y: f32, a: &str, b: &str, c: &str) {
    text_at(out, 40.0, y, a);
    text_at(out, 240.0, y, b);
    text_at(out, 430.0, y, c);
}

fn open_temp(tag: &str, bytes: &[u8]) -> (Document, std::path::PathBuf) {
    let path = std::env::temp_dir().join(format!("reader-export-tables-{tag}-{}.pdf", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let doc = Document::open(&path).unwrap();
    (doc, path)
}

/// Exact #420 layout: a 3-column borderless table with single-cell group subheaders
/// ("Stationery", "Kitchen", "Garden") above groups of 3, 2 and 1 product rows.
fn grouped_table_pdf() -> Vec<u8> {
    let mut c = String::new();
    row3(&mut c, 740.0, "Product", "Units", "Cost");
    text_at(&mut c, 40.0, 710.0, "Stationery");
    row3(&mut c, 680.0, "Blue pencil", "42", "$97");
    row3(&mut c, 650.0, "Red pen", "17", "$23");
    row3(&mut c, 620.0, "Green eraser", "85", "$51");
    text_at(&mut c, 40.0, 590.0, "Kitchen");
    row3(&mut c, 560.0, "White mug", "14", "$22");
    row3(&mut c, 530.0, "Black cup", "33", "$66");
    text_at(&mut c, 40.0, 500.0, "Garden");
    row3(&mut c, 470.0, "Clay pot", "12", "$40");
    page_pdf(&c)
}

#[cfg(feature = "xlsx")]
fn xlsx_parts(xlsx: &[u8]) -> (String, String) {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(xlsx)).expect("the export is not a zip");
    let mut read = |name: &str| {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut zip.by_name(name).unwrap_or_else(|_| panic!("no {name} in the export")), &mut s).unwrap();
        s
    };
    (read("xl/worksheets/sheet1.xml"), read("xl/sharedStrings.xml"))
}

#[test]
fn grouped_borderless_table_keeps_header_groups_and_all_rows() {
    let (doc, path) = open_temp("grouped-420", &grouped_table_pdf());
    let cancel = CancelToken::new();

    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let tables: Vec<&Vec<Vec<String>>> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, .. } => Some(rows),
            _ => None,
        })
        .collect();
    assert_eq!(tables.len(), 1, "expected one intact grouped table: {tables:?}");
    let expected: Vec<Vec<&str>> = vec![
        vec!["Product", "Units", "Cost"],
        vec!["Stationery", "", ""],
        vec!["Blue pencil", "42", "$97"],
        vec!["Red pen", "17", "$23"],
        vec!["Green eraser", "85", "$51"],
        vec!["Kitchen", "", ""],
        vec!["White mug", "14", "$22"],
        vec!["Black cup", "33", "$66"],
        vec!["Garden", "", ""],
        vec!["Clay pot", "12", "$40"],
    ];
    let actual: Vec<Vec<&str>> = tables[0].iter().map(|r| r.iter().map(String::as_str).collect()).collect();
    assert_eq!(actual, expected, "grouped table dropped or shifted rows");

    for mode in [Tables::Auto, Tables::Stream] {
        let opts = Options { format: Format::Markdown, tables: mode, ..Default::default() };
        let mut buf = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert_eq!(report.tables.len(), 1, "markdown ({mode:?}) should emit one table:\n{md}");
        assert!(md.contains("| Product | Units | Cost |"), "missing header row in markdown:\n{md}");
        for row in [
            "| Stationery |  |  |",
            "| Blue pencil | 42 | $97 |",
            "| Red pen | 17 | $23 |",
            "| Green eraser | 85 | $51 |",
            "| Kitchen |  |  |",
            "| White mug | 14 | $22 |",
            "| Black cup | 33 | $66 |",
            "| Garden |  |  |",
            "| Clay pot | 12 | $40 |",
        ] {
            assert!(md.contains(row), "missing row `{row}` in markdown:\n{md}");
        }
    }

    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
        let mut xlsx = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
        assert_eq!(report.tables.len(), 1, "xlsx should emit one grouped table: {report:?}");
        let (sheet, strings) = xlsx_parts(&xlsx);
        assert!(sheet.contains("dimension ref=\"A1:C10\""), "expected A1:C10 for header + 3 groups + 6 products: {sheet}");
        for want in [
            "Product",
            "Units",
            "Cost",
            "Stationery",
            "Blue pencil",
            "Red pen",
            "Green eraser",
            "Kitchen",
            "White mug",
            "Black cup",
            "Garden",
            "Clay pot",
        ] {
            assert!(strings.contains(&format!("<t>{want}</t>")), "xlsx lost `{want}`: {strings}");
        }
        for num in ["<v>42</v>", "<v>97</v>", "<v>17</v>", "<v>23</v>", "<v>85</v>", "<v>51</v>", "<v>14</v>", "<v>22</v>", "<v>33</v>", "<v>66</v>", "<v>12</v>", "<v>40</v>"] {
            assert!(sheet.contains(num), "xlsx missing numeric cell `{num}`: {sheet}");
        }
    }

    let _ = std::fs::remove_file(&path);
}

#[test]
fn prose_between_borderless_tables_does_not_merge_them() {
    let mut c = String::new();
    // First table (4 rows, 3 columns at x=40, 240, 430).
    row3(&mut c, 740.0, "Product", "Units", "Cost");
    row3(&mut c, 710.0, "Blue pencil", "42", "$97");
    row3(&mut c, 680.0, "Red pen", "17", "$23");
    row3(&mut c, 650.0, "Green eraser", "85", "$51");
    // Unrelated prose line spanning across multiple columns with the same vertical spacing.
    let prose = "The following inventory lists kitchen supplies stored in the separate annex.";
    text_at(&mut c, 40.0, 620.0, prose);
    // Second table (4 rows, same column x-coordinates).
    row3(&mut c, 590.0, "Item", "Units", "Cost");
    row3(&mut c, 560.0, "White mug", "14", "$22");
    row3(&mut c, 530.0, "Black cup", "33", "$66");
    row3(&mut c, 500.0, "Clay pot", "12", "$40");

    let (doc, path) = open_temp("prose-split-420", &page_pdf(&c));
    let cancel = CancelToken::new();

    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let tables: Vec<&Vec<Vec<String>>> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, .. } => Some(rows),
            _ => None,
        })
        .collect();
    assert_eq!(tables.len(), 2, "wide prose paragraph must keep the two tables separate: {tables:?}");
    assert_eq!(tables[0].len(), 4, "first table row count: {:?}", tables[0]);
    assert_eq!(tables[1].len(), 4, "second table row count: {:?}", tables[1]);

    let paras: Vec<String> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Para(t) => Some(plain(t)),
            _ => None,
        })
        .collect();
    assert!(paras.iter().any(|p| p.contains("kitchen supplies stored in the separate annex")), "prose paragraph was absorbed into a table: {paras:?}");

    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
        let mut xlsx = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
        assert_eq!(report.tables.len(), 2, "xlsx should keep the two tables separate: {report:?}");
    }

    let _ = std::fs::remove_file(&path);
}