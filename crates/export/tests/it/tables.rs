//! Regression guards for borderless grouped tables (#420): single-cell group subheaders inside a
//! borderless column grid stay in the table so no header or trailing groups are dropped in
//! Markdown or XLSX, while wide prose between two separate tables does not merge them.

use reader_core::{CancelToken, Document, OcrLine, OcrPage, OcrWord, Quad, Rect};
use reader_export::{Block, CellSpan, Format, Options, Pass, TableMethod, Tables, export, flow, page_tables, plain, table_cells};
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

fn two_pages(first: &str, second: &str) -> Vec<u8> {
    let stream = |c: &str| format!("<< /Length {} >>\nstream\n{c}endstream", c.len());
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 612 792] /Resources << /Font << /F1 7 0 R >> >> >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".into(),
        "<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".into(),
        stream(first),
        stream(second),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ])
}

fn text_at_size(out: &mut String, size: f32, x: f32, y: f32, s: &str) {
    // StandardEncoding's em dash is 0xD0; encode it as an octal escape so PDF text extraction
    // reads the dash placeholder instead of dropping it.
    let escaped = s
        .replace('\\', "\\\\")
        .replace('(', "\\(")
        .replace(')', "\\)")
        .replace('—', "\\320");
    *out += &format!("BT /F1 {size} Tf {x} {y} Td ({escaped}) Tj ET\n");
}

/// Approximate Helvetica advance in points for the characters used in the synthetic
/// regression tables, so right-aligned test cells share a right edge.
fn test_text_width(size: f32, s: &str) -> f32 {
    let em: f32 = s
        .chars()
        .map(|c| match c {
            '0'..='9' | 'A'..='Z' | 'a'..='z' | '$' => 0.556,
            ',' | '.' | ' ' => 0.278,
            '(' | ')' | '-' => 0.333,
            '%' => 0.889,
            '—' => 1.0,
            _ => 0.556,
        })
        .sum();
    em * size
}

fn text_right_size(out: &mut String, size: f32, right: f32, y: f32, s: &str) {
    text_at_size(out, size, right - test_text_width(size, s), y, s);
}

fn text_at(out: &mut String, x: f32, y: f32, s: &str) {
    text_at_size(out, 12.0, x, y, s);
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
fn short_currency_amounts_stay_in_their_columns() {
    // Close signs already form good cells. Wider gaps need repair, including
    // when a later row also has short amounts aligned on the same right edge.
    for (offset, short_row) in [(15.0, None), (29.0, Some(2)), (29.0, Some(4))] {
        let mut c = String::new();
        for (i, y) in [720.0, 705.0, 690.0, 675.0, 660.0].into_iter().enumerate() {
            text_at_size(&mut c, 10.0, 65.0, y, "Item");
            for k in 0..4 {
                let x = 220.0 + 48.0 * k as f32;
                if i == 0 {
                    text_at_size(&mut c, 10.0, x + 27.8 - offset, y, "$");
                }
                if i == 0 || short_row == Some(i) {
                    text_at_size(&mut c, 10.0, x + 27.8, y, &(i + k + 1).to_string());
                } else {
                    text_at_size(&mut c, 10.0, x, y, &format!("{i}{k}0000"));
                }
            }
        }
        let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
        let mut buf = Vec::new();
        export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert!(md.contains("| Item | $ 1 | $ 2 | $ 3 | $ 4 |"), "{md}");
        if let Some(i) = short_row {
            assert!(md.contains(&format!("| Item | {} | {} | {} | {} |", i + 1, i + 2, i + 3, i + 4)), "{md}");
        }
    }
}

#[test]
fn detached_currency_and_nested_groups_keep_their_rows() {
    let mut c = String::new();
    for (i, name) in ["First item", "Second item", "Third item", "Fourth item", "Last item"].iter().enumerate() {
        let y = [740.0, 725.0, 710.0, 665.0, 650.0][i];
        text_at(&mut c, if i < 3 { 60.0 } else { 72.0 }, y, name);
        for k in 0..5 {
            let x = 240.0 + 69.0 * k as f32;
            if i == 0 {
                text_at(&mut c, x - 20.0, y, "$");
            }
            text_at(&mut c, x, y, &format!("{}0,{}00", i + 1, k));
        }
    }
    text_at(&mut c, 42.0, 695.0, "Group:");
    text_at(&mut c, 48.0, 680.0, "Subgroup:");
    let markdown = |content: &str| {
        let doc = Document::from_bytes(page_pdf(content), None).unwrap();
        let mut buf = Vec::new();
        export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    };
    let md = markdown(&c);
    assert!(md.contains("| First item | $ 10,000 | $ 10,100 | $ 10,200 | $ 10,300 | $ 10,400 |"), "{md}");
    assert!(md.contains("| Group: |  |  |  |  |  |\n| Subgroup: |  |  |  |  |  |\n| Fourth item | 40,000 |"), "{md}");
    assert!(md.contains("| Last item | 50,000 | 50,100 | 50,200 | 50,300 | 50,400 |"), "{md}");

    // A full-width divider below the labels starts a separate block.
    c += "40 676 m 560 676 l S\n";
    let divided = markdown(&c);
    assert!(!divided.contains("| Subgroup: |"), "{divided}");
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

#[test]
fn horizontal_divider_rule_ends_stream_table() {
    // Exact #455 primary reproduction: Company A's 2-row ratio table separated by a horizontal
    // divider rule from Company B's heading + 4% portfolio weight and following paragraph.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 750.0, "Company A");
    text_at_size(&mut c, 10.0, 40.0, 700.0, "PE Ratio");
    text_at_size(&mut c, 10.0, 205.0, 700.0, "PB Ratio");
    text_at_size(&mut c, 10.0, 370.0, 700.0, "Dividend yield");
    text_at_size(&mut c, 10.0, 40.0, 682.0, "42.50");
    text_at_size(&mut c, 10.0, 205.0, 682.0, "5.20");
    text_at_size(&mut c, 10.0, 370.0, 682.0, "0.50%");
    c += "0.7 G 40 662 m 435 662 l S 0 G\n";
    text_at_size(&mut c, 10.0, 40.0, 640.0, "Company B");
    text_at_size(&mut c, 10.0, 408.0, 640.0, "4%");
    text_at_size(&mut c, 10.0, 40.0, 620.0, "Company B makes household appliances and supplies independent retailers.");

    let (doc, path) = open_temp("divider-455", &page_pdf(&c));
    let cancel = CancelToken::new();

    for mode in [Tables::Auto, Tables::Stream] {
        let opts = Options { format: Format::Markdown, tables: mode, ..Default::default() };
        let mut buf = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert_eq!(report.tables.len(), 1, "markdown ({mode:?}) should emit one table:\n{md}");
        assert!(md.contains("| PE Ratio | PB Ratio | Dividend yield |"), "missing header ({mode:?}):\n{md}");
        assert!(md.contains("| 42.50 | 5.20 | 0.50% |"), "missing ratio row ({mode:?}):\n{md}");
        assert!(!md.contains("| Company B |"), "Company B was absorbed into the table ({mode:?}):\n{md}");
        assert!(md.contains("Company B 4%\n\nCompany B makes"), "weight separated from Company B ({mode:?}):\n{md}");
        assert_eq!(md.matches("4%").count(), 1, "{mode:?}:\n{md}");
    }

    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
        let mut xlsx = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
        assert_eq!(report.tables.len(), 1, "xlsx should emit one table: {report:?}");
        let (sheet, strings) = xlsx_parts(&xlsx);
        assert!(sheet.contains("dimension ref=\"A1:C2\""), "expected A1:C2 for header + ratio row: {sheet}");
        assert!(!strings.contains("<t>Company B</t>"), "Company B leaked into xlsx table: {strings}");
    }

    let _ = std::fs::remove_file(&path);

    // The same percentage across a vertical divider belongs to a separate column.
    c += "395 580 m 395 650 l S\n";
    let (doc, path) = open_temp("divider-column", &page_pdf(&c));
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.contains("4%") && !md.contains("Company B 4%"), "{md}");
    let _ = std::fs::remove_file(path);
}

#[test]
fn large_vertical_gap_separates_chart_axis_from_stream_table() {
    // Exact #455 related reproduction: four chart year ticks 75pt above a 3-row table with 22pt
    // row spacing must stay outside the table.
    let mut c = String::new();
    c += "40 730 m 170 780 l 300 760 l 430 805 l S 40 820 m 40 720 l 450 720 l S\n";
    for (x, s) in [(40.0, "2020"), (170.0, "2021"), (300.0, "2022"), (430.0, "2023")] {
        text_at_size(&mut c, 10.0, x, 700.0, s);
    }
    for (x, s) in [(40.0, "North"), (170.0, "South"), (300.0, "East"), (430.0, "West")] {
        text_at_size(&mut c, 10.0, x, 625.0, s);
    }
    for (x, s) in [(40.0, "Sales"), (170.0, "Sales"), (300.0, "Sales"), (430.0, "Sales")] {
        text_at_size(&mut c, 10.0, x, 603.0, s);
    }
    for (x, s) in [(40.0, "100"), (170.0, "200"), (300.0, "300"), (430.0, "400")] {
        text_at_size(&mut c, 10.0, x, 581.0, s);
    }

    let (doc, path) = open_temp("axis-455", &page_pdf(&c));
    let cancel = CancelToken::new();

    for mode in [Tables::Auto, Tables::Stream] {
        let opts = Options { format: Format::Markdown, tables: mode, ..Default::default() };
        let mut buf = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert_eq!(report.tables.len(), 1, "markdown ({mode:?}) should emit one table:\n{md}");
        assert!(md.contains("| North | South | East | West |"), "header should be North..West ({mode:?}):\n{md}");
        assert!(!md.contains("| 2020 |"), "chart ticks were absorbed into the table ({mode:?}):\n{md}");
    }

    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
        let mut xlsx = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
        assert_eq!(report.tables.len(), 1, "xlsx should emit one table: {report:?}");
        let (sheet, strings) = xlsx_parts(&xlsx);
        assert!(sheet.contains("dimension ref=\"A1:D3\""), "expected A1:D3 without chart years: {sheet}");
        assert!(!strings.contains("<t>2020</t>"), "chart ticks leaked into xlsx table: {strings}");
    }

    let _ = std::fs::remove_file(&path);
}

#[test]
fn irregular_row_spacing_keeps_borderless_table_intact() {
    // Ordinary borderless table with an extra blank line between sections must stay one table.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 740.0, "Region");
    text_at_size(&mut c, 10.0, 200.0, 740.0, "Q1");
    text_at_size(&mut c, 10.0, 340.0, 740.0, "Q2");
    text_at_size(&mut c, 10.0, 40.0, 722.0, "North");
    text_at_size(&mut c, 10.0, 200.0, 722.0, "120");
    text_at_size(&mut c, 10.0, 340.0, 722.0, "135");
    // Extra section gap (32pt pitch vs 18pt normal pitch, no divider rule).
    text_at_size(&mut c, 10.0, 40.0, 690.0, "South");
    text_at_size(&mut c, 10.0, 200.0, 690.0, "98");
    text_at_size(&mut c, 10.0, 340.0, 690.0, "110");
    text_at_size(&mut c, 10.0, 40.0, 672.0, "East");
    text_at_size(&mut c, 10.0, 200.0, 672.0, "84");
    text_at_size(&mut c, 10.0, 340.0, 672.0, "91");

    let (doc, path) = open_temp("irregular-455", &page_pdf(&c));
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
    assert_eq!(tables.len(), 1, "irregular spacing should keep the table intact: {tables:?}");
    assert_eq!(tables[0].len(), 4, "expected all 4 rows: {:?}", tables[0]);

    let _ = std::fs::remove_file(&path);
}
#[test]
fn underlined_year_header_keeps_header_row() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 700.0, "Metric");
    text_at_size(&mut c, 10.0, 205.0, 700.0, "2022");
    text_at_size(&mut c, 10.0, 370.0, 700.0, "2023");
    c += "40 693 m 435 693 l S\n";
    text_at_size(&mut c, 10.0, 40.0, 678.0, "Revenue");
    text_at_size(&mut c, 10.0, 205.0, 678.0, "120");
    text_at_size(&mut c, 10.0, 370.0, 678.0, "145");
    text_at_size(&mut c, 10.0, 40.0, 660.0, "Expenses");
    text_at_size(&mut c, 10.0, 205.0, 660.0, "80");
    text_at_size(&mut c, 10.0, 370.0, 660.0, "95");
    text_at_size(&mut c, 10.0, 40.0, 642.0, "Profit");
    text_at_size(&mut c, 10.0, 205.0, 642.0, "40");
    text_at_size(&mut c, 10.0, 370.0, 642.0, "50");

    let (doc, path) = open_temp("year-header-457", &page_pdf(&c));
    let cancel = CancelToken::new();
    for mode in [Tables::Auto, Tables::Stream] {
        let opts = Options { format: Format::Markdown, tables: mode, ..Default::default() };
        let mut buf = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert_eq!(report.tables.len(), 1, "expected 1 table ({mode:?}):\n{md}");
        assert!(md.contains("| Metric | 2022 | 2023 |"), "year header dropped ({mode:?}):\n{md}");
    }
    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
        let mut xlsx = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
        assert_eq!(report.tables.len(), 1);
        let (sheet, strings) = xlsx_parts(&xlsx);
        assert!(sheet.contains("dimension ref=\"A1:C4\""), "expected A1:C4: {sheet}");
        assert!(strings.contains("<t>Metric</t>"), "Metric header missing from xlsx: {strings}");
    }
    let _ = std::fs::remove_file(&path);
}

#[test]
fn single_rule_total_row_stays_in_stream_table() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 728.0, "Product");
    text_at_size(&mut c, 10.0, 240.0, 728.0, "Units");
    text_at_size(&mut c, 10.0, 430.0, 728.0, "Cost");
    text_at_size(&mut c, 10.0, 40.0, 710.0, "Blue pencil");
    text_at_size(&mut c, 10.0, 240.0, 710.0, "42");
    text_at_size(&mut c, 10.0, 430.0, 710.0, "$97");
    text_at_size(&mut c, 10.0, 40.0, 692.0, "Red pen");
    text_at_size(&mut c, 10.0, 240.0, 692.0, "17");
    text_at_size(&mut c, 10.0, 430.0, 692.0, "$23");
    text_at_size(&mut c, 10.0, 40.0, 674.0, "Green eraser");
    text_at_size(&mut c, 10.0, 240.0, 674.0, "85");
    text_at_size(&mut c, 10.0, 430.0, 674.0, "$51");
    c += "40 667 m 470 667 l S\n";
    text_at_size(&mut c, 10.0, 40.0, 652.0, "Total");
    text_at_size(&mut c, 10.0, 240.0, 652.0, "144");
    text_at_size(&mut c, 10.0, 430.0, 652.0, "$171");

    let (doc, path) = open_temp("total-rule-457", &page_pdf(&c));
    let cancel = CancelToken::new();
    for mode in [Tables::Auto, Tables::Stream] {
        let opts = Options { format: Format::Markdown, tables: mode, ..Default::default() };
        let mut buf = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert_eq!(report.tables.len(), 1, "expected 1 table ({mode:?}):\n{md}");
        assert!(md.contains("| Total | 144 | $171 |"), "Total row split out ({mode:?}):\n{md}");
    }
    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
        let mut xlsx = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
        assert_eq!(report.tables.len(), 1);
        let (sheet, strings) = xlsx_parts(&xlsx);
        assert!(sheet.contains("dimension ref=\"A1:C5\""), "expected A1:C5: {sheet}");
        assert!(strings.contains("<t>Total</t>"), "Total missing from xlsx: {strings}");
    }
    let _ = std::fs::remove_file(&path);
}

fn two_rule_pdf(first_rule: f32, last: (f32, &str, &str)) -> Vec<u8> {
    let mut c = format!("30 {first_rule} m 450 {first_rule} l S\n30 621 m 450 621 l S\n");
    for (y, name, value) in [
        (700.0, "Metric", "Value"), (678.0, "Price earnings", "42.50"),
        (656.0, "Price book", "5.20"), (634.0, "Sharpe ratio", "1.25"), last,
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, name);
        text_at_size(&mut c, 10.0, 390.0, y, value);
    }
    page_pdf(&c)
}

#[cfg(feature = "docx")]
#[test]
fn docx_respects_table_mode() {
    let doc = Document::from_bytes(two_rule_pdf(667.0, (612.0, "Total", "48.95")), None).unwrap();
    let cancel = CancelToken::new();
    for (tables, rows) in [(Tables::Auto, 5), (Tables::Stream, 5), (Tables::Lattice, 2), (Tables::None, 0)] {
        let opts = Options { format: Format::Docx, tables, ..Default::default() };
        let mut bytes = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut bytes).unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let xml = std::io::read_to_string(zip.by_name("word/document.xml").unwrap()).unwrap();
        assert_eq!(xml.matches("</w:tr>").count(), rows, "{tables:?}");
        assert_eq!(xml.matches("</w:tbl>").count(), report.tables.len(), "{tables:?}");
        assert_eq!(report.tables.len(), usize::from(rows > 0), "{tables:?}");
        assert!(xml.contains("Total") && xml.contains("48.95"), "{tables:?} lost the last row");
    }
}

#[test]
fn internal_rules_keep_the_outer_rows() {
    let (doc, path) = open_temp("internal-rules", &two_rule_pdf(667.0, (612.0, "Dividend yield", "0.50%")));
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    let mut lines = md.lines().filter(|line| line.starts_with("| ") && !line.starts_with("| ---"));
    for label in ["Metric", "Price earnings", "Price book", "Sharpe ratio", "Dividend yield"] {
        assert!(lines.next().unwrap().starts_with(&format!("| {label} |")), "{md}");
    }

    #[cfg(feature = "xlsx")]
    for (tables, range) in [(Tables::Auto, "A1:B5"), (Tables::Stream, "A1:B5"), (Tables::Lattice, "A1:B2")] {
        let opts = Options { format: Format::Xlsx, tables, ..Default::default() };
        let mut bytes = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut bytes).unwrap();
        assert_eq!(report.tables.len(), 1);
        let (sheet, _) = xlsx_parts(&bytes);
        assert!(sheet.contains(&format!("dimension ref=\"{range}\"")), "{tables:?}: {sheet}");
    }
    let _ = std::fs::remove_file(path);
}

#[test]
fn header_underline_does_not_count_as_a_body_divider() {
    // Same spacing and columns. Only the first rule's position changes the boundary.
    for (rule, label, in_table) in [(667.0, "Invoice ID", false), (689.0, "Total", true)] {
        let (doc, path) = open_temp("second-rule", &two_rule_pdf(rule, (606.0, label, "10054")));
        let opts = Options { tables: Tables::Stream, ..Default::default() };
        let mut buf = Vec::new();
        export(&doc, &[0], &opts, None, &CancelToken::new(), &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert!(md.contains("| Sharpe ratio | 1.25 |") && md.contains(label), "{md}");
        assert_eq!(md.contains(&format!("| {label} | 10054 |")), in_table, "{md}");
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn rules_over_trailing_columns_keep_values_with_their_labels() {
    let mut c = String::from("350 715 m 510 715 l S\n350 580 m 510 580 l S\n");
    for (i, label) in ["Item", "Alpha", "Group:", "Charlie", "Delta", "Echo", "Foxtrot"].into_iter().enumerate() {
        let y = 700.0 - i as f32 * 18.0;
        text_at_size(&mut c, 10.0, 40.0, y, label);
        if i == 2 {
            continue;
        }
        // The two headings almost touch even though the values are far apart.
        for (j, name) in ["First", "Second", "Current reporting", "Previous"].into_iter().enumerate() {
            let value = if i == 0 { name.to_owned() } else { format!("{i}{j},123") };
            text_at_size(&mut c, 10.0, 180.0 + 90.0 * j as f32, y, &value);
        }
    }
    let markdown = |content: &str| {
        let doc = Document::from_bytes(page_pdf(content), None).unwrap();
        let mut buf = Vec::new();
        export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
        (doc, String::from_utf8(buf).unwrap())
    };
    for extra in ["", "350 695 m 510 695 l S\n", "350 695 m 510 695 l S\n260 676 m 510 676 l S\n260 600 m 510 600 l S\n"] {
        let (doc, md) = markdown(&format!("{c}{extra}"));
        assert!(md.contains("| Item | First | Second | Current reporting | Previous |"), "{md}");
        assert!(md.contains("| Charlie | 30,123 | 31,123 | 32,123 | 33,123 |"), "{md}");
        assert!(md.contains("| Foxtrot | 60,123 | 61,123 | 62,123 | 63,123 |"), "{md}");
        let grids = page_tables(&doc, 0, &CancelToken::new()).unwrap();
        assert_eq!(grids.len(), 1, "{grids:?}");
        // An edit of Previous must leave the entire preceding heading alone.
        assert_eq!(grids[0].xs.len(), 6);
        assert!((436.0..450.0).contains(&grids[0].xs[4]), "{grids:?}");
    }
    let (_, divided) = markdown(&format!("{c}350 715 m 350 580 l S\n"));
    assert!(divided.contains("| Alpha | 10,123 | 11,123 |\n") && divided.contains("| 12,123 | 13,123 |"), "{divided}");

    // Separate titles need not start exactly at the edges of their rules.
    text_at_size(&mut c, 10.0, 40.0, 755.0, "Sales by dept.");
    text_at_size(&mut c, 10.0, 40.0, 738.0, "In thousands");
    text_at_size(&mut c, 10.0, 345.0, 755.0, "Interest rates");
    text_at_size(&mut c, 10.0, 500.0, 755.0, "12");
    let (_, titled) = markdown(&c);
    assert!(titled.contains("| Alpha | 10,123 | 11,123 |\n") && titled.contains("| 12,123 | 13,123 |"), "{titled}");
}

#[test]
fn trailing_columns_keep_totals_below_a_rule() {
    let mut c = String::from("350 715 m 510 715 l S\n350 695 m 510 695 l S\n350 615 m 510 615 l S\n30 637 m 520 637 l S\n");
    for (i, label) in ["Item", "Alpha", "Beta", "Gamma", "Total"].into_iter().enumerate() {
        let y = 700.0 - i as f32 * 18.0;
        text_at_size(&mut c, 10.0, 40.0, y, label);
        for (j, name) in ["Budget", "Spent", "Revenue", "Expenses"].into_iter().enumerate() {
            let value = match i {
                0 => name.to_owned(),
                4 => format!("USD {j}9k"),
                _ => format!("{i}{j},123"),
            };
            text_at_size(&mut c, 10.0, 180.0 + 90.0 * j as f32, y, &value);
        }
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.contains("| USD 29k | USD 39k |"), "{md}");
    #[cfg(feature = "xlsx")]
    {
        let mut xlsx = Vec::new();
        let opts = Options { format: Format::Xlsx, ..Default::default() };
        export(&doc, &[0], &opts, None, &CancelToken::new(), &mut xlsx).unwrap();
        let (_, strings) = xlsx_parts(&xlsx);
        assert!(strings.contains("USD 29k") && strings.contains("USD 39k"), "{strings}");
    }
}

#[test]
fn two_disjoint_tables_do_not_drop_two_rule_hybrid_table() {
    let mut c = String::new();
    // 14pt 6-row ruled table above a 10pt 2-rule table.
    c.push_str("30 760 m 500 760 l S
30 600 m 500 600 l S
");
    for (idx, y) in [735.0, 711.0, 687.0, 663.0, 639.0, 615.0].into_iter().enumerate() {
        text_at_size(&mut c, 14.0, 40.0, y, &format!("Summary Item {}", idx + 1));
        text_at_size(&mut c, 14.0, 380.0, y, &format!("{}.00", (idx + 1) * 100));
    }
    c.push_str("30 506 m 450 506 l S
30 440 m 450 440 l S
");
    for (y, name, val) in [
        (520.0, "Metric", "Value"),
        (487.0, "Alpha", "12.50"),
        (454.0, "Beta", "34.20"),
        (421.0, "Total", "46.70"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, name);
        text_at_size(&mut c, 10.0, 390.0, y, val);
    }
    let (doc, path) = open_temp("two-disjoint-hybrid", &page_pdf(&c));
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    let report = export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert_eq!(report.tables.len(), 2, "second table must not vanish: {md}");
    assert!(md.contains("| Alpha | 12.50 |") && md.contains("| Beta | 34.20 |"), "{md}");
    let _ = std::fs::remove_file(path);
}

#[test]
fn two_identically_spaced_body_dividers_keep_grand_total() {
    let mut c = String::new();
    c.push_str("30 692 m 440 692 l S
30 650 m 460 650 l S
");
    for (y, name, val) in [
        (740.0, "Item", "Amount"),
        (722.0, "Alpha", "10.00"),
        (704.0, "Beta", "20.00"),
        (680.0, "Subtotal", "30.00"),
        (662.0, "Tax", "3.00"),
        (638.0, "Total", "33.00"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, name);
        text_at_size(&mut c, 10.0, 390.0, y, val);
    }
    let (doc, path) = open_temp("subtotal-and-total", &page_pdf(&c));
    for tables in [Tables::Auto, Tables::Stream] {
        let opts = Options { tables, ..Default::default() };
        let mut buf = Vec::new();
        export(&doc, &[0], &opts, None, &CancelToken::new(), &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert!(md.contains("| Subtotal | 30.00 |") && md.contains("| Total | 33.00 |"), "{tables:?}: {md}");
    }
    let _ = std::fs::remove_file(path);
}

#[test]
fn vertical_divider_separates_independent_stream_tables() {
    let mut c = String::from("250 590 m 250 725 l S\n");
    for (x, y, label, value) in [
        (40.0, 700.0, "Region", "Sales"),
        (40.0, 678.0, "North", "150"),
        (40.0, 656.0, "South", "120"),
        (40.0, 634.0, "East", "110"),
        (40.0, 612.0, "West", "90"),
        (340.0, 700.0, "Channel", "Orders"),
        (340.0, 678.0, "Online", "23"),
        (340.0, 656.0, "Store", "12"),
    ] {
        text_at(&mut c, x, y, label);
        text_at(&mut c, x + 110.0, y, value);
    }
    // Optional amounts in the same positions still belong to the rows on the left.
    let amounts = c.replace("Channel", "Discount").replace("Orders", "Net").replace("Online", "10%").replace("Store", "20%");
    let (doc, path) = open_temp("optional-amounts", &page_pdf(&amounts));
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.contains("| North | 150 | 10% | 23 |"), "{md}");
    let _ = std::fs::remove_file(path);

    // The right table must not continue into the left one on the next page.
    let bytes = two_pages(&c, &c);
    let (doc, path) = open_temp("parallel", &bytes);
    for tables in [Tables::Auto, Tables::Stream] {
        let opts = Options { tables, ..Default::default() };
        let mut buf = Vec::new();
        let report = export(&doc, &[0], &opts, None, &CancelToken::new(), &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert_eq!(report.tables.len(), 2, "{tables:?}: {md}");
        assert!(md.contains("| North | 150 |\n| South | 120 |\n| East | 110 |\n| West | 90 |"), "{md}");
        assert!(md.contains("| Online | 23 |\n| Store | 12 |"), "{md}");
    }
    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, ..Default::default() };
        let mut buf = Vec::new();
        export(&doc, &[0, 1], &opts, None, &CancelToken::new(), &mut buf).unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(buf)).unwrap();
        assert!(zip.by_name("xl/worksheets/sheet4.xml").is_ok());
    }
    let _ = std::fs::remove_file(path);
}

#[cfg(feature = "xlsx")]
#[test]
fn excel_keeps_distinct_sections_apart_across_pages() {
    let sheet_rows = |tag: &str, bytes: &[u8]| -> Vec<usize> {
        let (doc, path) = open_temp(tag, bytes);
        let opts = Options { format: Format::Xlsx, ..Default::default() };
        let mut buf = Vec::new();
        export(&doc, &[0, 1], &opts, None, &CancelToken::new(), &mut buf).unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(buf)).unwrap();
        let mut counts = Vec::new();
        for i in 1.. {
            let Ok(mut sheet) = zip.by_name(&format!("xl/worksheets/sheet{i}.xml")) else { break };
            let mut xml = String::new();
            std::io::Read::read_to_string(&mut sheet, &mut xml).unwrap();
            counts.push(xml.matches("<row ").count());
        }
        let _ = std::fs::remove_file(path);
        counts
    };

    let mut first = String::new();
    row3(&mut first, 740.0, "Added", "Category", "Share");
    row3(&mut first, 710.0, "Alpha", "Retail", "12%");
    row3(&mut first, 680.0, "Beta", "Energy", "8%");
    for (top, expected) in [
        (("Reduced", "Category", "Share"), vec![3, 3]),
        (("Added", "Category", "Share"), vec![5]),
        (("Added (continued)", "Category", "Share"), vec![5]),
        (("Gamma", "Energy", "7%"), vec![6]),
        (("Gamma", "Energy", "Pending"), vec![6]),
    ] {
        let mut second = String::new();
        row3(&mut second, 740.0, top.0, top.1, top.2);
        row3(&mut second, 710.0, "Delta", "Retail", "6%");
        row3(&mut second, 680.0, "Epsilon", "Energy", "4%");
        assert_eq!(sheet_rows("sections", &two_pages(&first, &second)), expected, "{top:?}");
    }

    // A 2-column continuation whose second cell happens to match the column heading stays joined.
    let mut two_a = String::new();
    for (y, a, b) in [(740.0, "Option", "Default"), (710.0, "Color", "Auto"), (680.0, "Margin", "Narrow")] {
        text_at(&mut two_a, 40.0, y, a);
        text_at(&mut two_a, 240.0, y, b);
    }
    let mut two_b = String::new();
    for (y, a, b) in [(740.0, "Theme", "Default"), (710.0, "Layout", "Compact"), (680.0, "Border", "None")] {
        text_at(&mut two_b, 40.0, y, a);
        text_at(&mut two_b, 240.0, y, b);
    }
    assert_eq!(sheet_rows("sections-2col", &two_pages(&two_a, &two_b)), vec![6]);

    // A headerless 3-column continuation whose trailing values repeat in body rows stays joined.
    let mut body_a = String::new();
    row3(&mut body_a, 740.0, "Alice", "Retail", "Active");
    row3(&mut body_a, 710.0, "Bob", "Retail", "Active");
    row3(&mut body_a, 680.0, "Carol", "Energy", "Pending");
    let mut body_b = String::new();
    row3(&mut body_b, 740.0, "Dave", "Retail", "Active");
    row3(&mut body_b, 710.0, "Eve", "Energy", "Pending");
    row3(&mut body_b, 680.0, "Frank", "Retail", "Active");
    assert_eq!(sheet_rows("sections-body", &two_pages(&body_a, &body_b)), vec![6]);

    // A heading matching an earlier table on the preceding page starts a new section even when the
    // last table on that page had different column labels.
    let mut stacked = String::new();
    row3(&mut stacked, 740.0, "Added", "Category", "Share");
    row3(&mut stacked, 710.0, "Alpha", "Retail", "12%");
    row3(&mut stacked, 680.0, "Beta", "Energy", "8%");
    text_at(&mut stacked, 40.0, 620.0, "Regional overview for the quarter.");
    row3(&mut stacked, 560.0, "Summary", "Region", "Total");
    row3(&mut stacked, 530.0, "North", "West", "40%");
    row3(&mut stacked, 500.0, "South", "East", "60%");
    let mut repeat_earlier = String::new();
    row3(&mut repeat_earlier, 740.0, "Added", "Category", "Share");
    row3(&mut repeat_earlier, 710.0, "Delta", "Retail", "6%");
    row3(&mut repeat_earlier, 680.0, "Epsilon", "Energy", "4%");
    assert_eq!(sheet_rows("sections-earlier", &two_pages(&stacked, &repeat_earlier)), vec![3, 3, 3]);
}

#[test]
fn repeated_columns_keep_a_single_item_section() {
    let mut c = String::new();
    row3(&mut c, 740.0, "Added", "Category", "Share");
    row3(&mut c, 710.0, "Alpha", "Retail", "12%");
    row3(&mut c, 680.0, "Beta", "Energy", "8%");
    row3(&mut c, 610.0, "Reduced", "Category", "Share");
    row3(&mut c, 580.0, "Delta", "Retail", "5.5% -1.0%");
    let (doc, path) = open_temp("single-item-section", &page_pdf(&c));
    let mut buf = Vec::new();
    let report = export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert_eq!(report.tables.len(), 2, "{md}");
    assert!(md.contains("| Reduced | Category | Share |\n| --- | --- | --- |\n| Delta | Retail | 5.5% -1.0% |"), "{md}");
    let _ = std::fs::remove_file(path);
}

#[test]
fn wrapped_label_stays_with_its_value_before_a_row_or_gap() {
    for next in [600.0, 564.0] {
        let mut c = String::new();
        for (y, name, units) in [
            (700.0, "Department", "Units"),
            (678.0, "Arts", "25"),
            (656.0, "Sports", "30"),
            (634.0, "Science and", "42"),
            (next, "Engineering", "11"),
            (next - 22.0, "Finance", "12"),
            (next - 44.0, "Music", "15"),
        ] {
            text_at_size(&mut c, 10.0, 40.0, y, name);
            text_at_size(&mut c, 10.0, 340.0, y, units);
        }
        text_at_size(&mut c, 10.0, 40.0, 622.0, "Technology");
        let (doc, path) = open_temp("wrapped-label", &page_pdf(&c));
        let mut buf = Vec::new();
        export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert!(md.contains("| Science and Technology | 42 |"), "{md}");
        let _ = std::fs::remove_file(path);
    }
}

#[test]
fn inline_percentage_edge_cases_preserve_order_headings_and_dividers() {
    let cancel = CancelToken::new();
    let run_md = |tag: &str, c: &str| {
        let (doc, path) = open_temp(tag, &page_pdf(c));
        let mut buf = Vec::new();
        export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
        let _ = std::fs::remove_file(path);
        String::from_utf8(buf).unwrap()
    };

    // 1a. Body drawn before label in content stream: paired label must stay above its body.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 750.0, "Company A");
    text_at_size(&mut c, 10.0, 40.0, 730.0, "Company A sells consumer electronics across Europe and North America.");
    text_at_size(&mut c, 10.0, 40.0, 620.0, "Company B makes household appliances and supplies independent retailers.");
    text_at_size(&mut c, 10.0, 40.0, 600.0, "It also distributes spare parts nationwide through partner stores.");
    text_at_size(&mut c, 10.0, 40.0, 640.0, "Company B");
    text_at_size(&mut c, 10.0, 408.0, 640.0, "4%");
    let md = run_md("pct-body-before-label", &c);
    assert!(md.contains("Company B 4%\n\nCompany B makes"), "body-before-label inverted:\n{md}");

    // 1b. Weight drawn before an earlier section: paired label must not hoist above Company A.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 408.0, 640.0, "4%");
    text_at_size(&mut c, 10.0, 40.0, 770.0, "Portfolio Report");
    text_at_size(&mut c, 10.0, 40.0, 740.0, "Company A");
    text_at_size(&mut c, 10.0, 40.0, 720.0, "Company A sells consumer electronics across Europe and North America.");
    text_at_size(&mut c, 10.0, 40.0, 640.0, "Company B");
    text_at_size(&mut c, 10.0, 40.0, 620.0, "Company B makes household appliances and supplies independent retailers.");
    let md = run_md("pct-weight-first", &c);
    assert!(md.find("Company A sells").unwrap() < md.find("Company B 4%").unwrap(), "hoisted above Company A:\n{md}");
    assert!(md.contains("Company B 4%\n\nCompany B makes"), "detached from Company B body:\n{md}");

    // 2. Splitting a 2-line [label, body] block must not flip an inverted page out of XY-cut order.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 640.0, "Company B");
    text_at_size(&mut c, 10.0, 40.0, 620.0, "Company B makes household appliances and supplies independent retailers.");
    text_at_size(&mut c, 10.0, 408.0, 640.0, "4%");
    text_at_size(&mut c, 10.0, 40.0, 720.0, "Company A sells consumer electronics across Europe and North America today.");
    text_at_size(&mut c, 10.0, 40.0, 700.0, "It also manufactures audio devices for home and studio environments.");
    text_at_size(&mut c, 10.0, 40.0, 760.0, "Report Title");
    let md = run_md("pct-consistent-xycut", &c);
    assert!(md.find("Company A sells").unwrap() < md.find("Company B 4%").unwrap(), "XY-cut order flipped:\n{md}");

    // 3. Heading paired with inline percentage keeps its heading level instead of becoming a list item.
    let mut c = String::new();
    text_at_size(&mut c, 16.0, 40.0, 760.0, "Annual Portfolio Review");
    text_at_size(&mut c, 11.5, 40.0, 720.0, "1. Company A");
    text_at_size(&mut c, 10.0, 40.0, 700.0, "Company A sells consumer electronics across Europe and North America.");
    text_at_size(&mut c, 10.0, 40.0, 686.0, "It supplies industrial sensors and control modules to partner plants.");
    text_at_size(&mut c, 11.5, 40.0, 640.0, "2. Company B");
    text_at_size(&mut c, 11.5, 408.0, 640.0, "4%");
    text_at_size(&mut c, 10.0, 40.0, 620.0, "Company B makes household appliances and supplies independent retailers.");
    text_at_size(&mut c, 10.0, 40.0, 606.0, "It also distributes spare parts nationwide through regional partner stores.");
    let md = run_md("pct-heading", &c);
    assert!(md.contains("## 2. Company B 4%"), "heading downgraded:\n{md}");

    // 4. Multi-line block starting above label and crossing its baseline blocks pairing across it.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 220.0, 654.0, "Rating");
    text_at_size(&mut c, 10.0, 220.0, 640.0, "BUY");
    text_at_size(&mut c, 10.0, 40.0, 640.0, "Company B");
    text_at_size(&mut c, 10.0, 408.0, 640.0, "4%");
    text_at_size(&mut c, 10.0, 40.0, 620.0, "Company B makes household appliances and supplies independent retailers.");
    let md = run_md("pct-mid-block", &c);
    assert!(!md.contains("Company B 4%"), "paired across intervening BUY column:\n{md}");

    // 5. Vertical divider whose stroke half-width touches weight.x0 still blocks pairing.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 640.0, "Company B");
    text_at_size(&mut c, 10.0, 408.0, 640.0, "4%");
    text_at_size(&mut c, 10.0, 40.0, 620.0, "Company B makes household appliances and supplies independent retailers.");
    c += "1 w 407.6 600 m 407.6 660 l S\n";
    let md = run_md("pct-divider-stroke", &c);
    assert!(!md.contains("Company B 4%"), "stroke touching weight.x0 failed to block pairing:\n{md}");
}

#[test]
fn page_tables_reports_lattice_and_stream_grid_geometry() {
    let cancel = CancelToken::new();

    // 4-row, 2-column ruled table: the top row merges both columns (no inner vertical rule), and
    // the last ruled row is empty; both are part of the editing grid.
    let mut c = String::new();
    c += "0.8 w\n";
    for y in [560.0, 600.0, 640.0, 680.0, 720.0] {
        c += &format!("50 {y} m 350 {y} l S\n");
    }
    c += "50 560 m 50 720 l S\n350 560 m 350 720 l S\n200 560 m 200 680 l S\n";
    text_at_size(&mut c, 10.0, 60.0, 694.0, "Summary");
    text_at_size(&mut c, 10.0, 60.0, 654.0, "Alpha");
    text_at_size(&mut c, 10.0, 210.0, 654.0, "10");
    text_at_size(&mut c, 10.0, 60.0, 614.0, "Beta");
    text_at_size(&mut c, 10.0, 210.0, 614.0, "20");

    let (doc, path) = open_temp("geom-lattice", &page_pdf(&c));
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "expected one lattice table: {geoms:?}");
    let g = &geoms[0];
    assert_eq!(g.method, TableMethod::Lattice);
    assert_eq!(g.xs.len(), 3, "2 columns expected: {:?}", g.xs);
    assert_eq!(g.ys.len(), 5, "4 rows expected (including the blank ruled row): {:?}", g.ys);
    assert!(g.xs.windows(2).all(|w| w[0] < w[1]), "xs not strictly increasing: {:?}", g.xs);
    assert!(g.ys.windows(2).all(|w| w[0] < w[1]), "ys not strictly increasing: {:?}", g.ys);
    assert_eq!(g.rect, [g.xs[0], g.ys[0], g.xs[2], g.ys[4]]);
    for (got, want) in g.xs.iter().zip([50.0, 200.0, 350.0]) {
        assert!((got - want).abs() < 1.0, "xs {got} != {want}");
    }
    for (got, want) in g.ys.iter().zip([72.0, 112.0, 152.0, 192.0, 232.0]) {
        assert!((got - want).abs() < 1.0, "ys {got} != {want}");
    }
    assert_eq!(g.spans, vec![CellSpan { row: 0, col: 0, rows: 1, cols: 2 }]);
    let _ = std::fs::remove_file(&path);

    // Borderless 4-row, 3-column table: columns split midway between text anchors and rows at the
    // gaps between their bands.
    let mut c = String::new();
    for (y, item, units, cost) in [
        (740.0, "Product", "Units", "Cost"),
        (710.0, "Pencil", "42", "$97"),
        (680.0, "Pen", "17", "$23"),
        (650.0, "Eraser", "85", "$51"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, item);
        text_at_size(&mut c, 10.0, 240.0, y, units);
        text_at_size(&mut c, 10.0, 430.0, y, cost);
    }
    let (doc, path) = open_temp("geom-stream", &page_pdf(&c));
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "expected one stream table: {geoms:?}");
    let g = &geoms[0];
    assert_eq!(g.method, TableMethod::Stream);
    assert_eq!(g.xs.len(), 4, "3 columns expected: {:?}", g.xs);
    assert_eq!(g.ys.len(), 5, "4 rows expected: {:?}", g.ys);
    assert!(g.xs.windows(2).all(|w| w[0] < w[1]), "xs not strictly increasing: {:?}", g.xs);
    assert!(g.ys.windows(2).all(|w| w[0] < w[1]), "ys not strictly increasing: {:?}", g.ys);
    assert_eq!(g.rect, [g.xs[0], g.ys[0], g.xs[3], g.ys[4]]);
    assert!(g.spans.is_empty(), "borderless table should have no spans: {:?}", g.spans);
    assert!(g.xs[0] <= 40.5, "table starts at leftmost text: {:?}", g.xs);
    assert!(g.xs[1] > 40.0 && g.xs[1] < 240.0, "col 0/1 split in gutter: {:?}", g.xs);
    assert!(g.xs[2] > 240.0 && g.xs[2] < 430.0, "col 1/2 split in gutter: {:?}", g.xs);
    assert!(g.xs[3] > 430.0, "table ends past last text: {:?}", g.xs);
    // Each row's text band falls inside its reported row interval, and row boundaries split
    // between adjacent row centers.
    for (row, baseline) in [740.0, 710.0, 680.0, 650.0].into_iter().enumerate() {
        let center = 792.0 - baseline - 3.5;
        assert!(g.ys[row] < center && center < g.ys[row + 1], "row {row} band misses {center}: {:?}", g.ys);
        if row > 0 {
            let prev = 792.0 - (baseline + 30.0) - 3.5;
            assert!(prev < g.ys[row] && g.ys[row] < center, "row {row} split not between rows: {:?}", g.ys);
        }
    }
    let _ = std::fs::remove_file(&path);
}


#[test]
fn narrow_right_edge_aligned_columns_do_not_collapse() {
    // A repaired row with short amounts and a right-aligned row whose second
    // column starts close to the first must not align the second column into
    // the first column's anchor.
    // Row 0: detached signs, short amounts right-aligned at x=180 and x=218.46.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 740.0, "Item");
    text_at_size(&mut c, 10.0, 155.44, 740.0, "$");
    text_at_size(&mut c, 10.0, 174.44, 740.0, "1");
    text_at_size(&mut c, 10.0, 193.9, 740.0, "$");
    text_at_size(&mut c, 10.0, 212.9, 740.0, "2");
    text_at_size(&mut c, 10.0, 40.0, 725.0, "Alpha");
    text_at_size(&mut c, 10.0, 174.44, 725.0, "3");
    text_at_size(&mut c, 10.0, 212.9, 725.0, "4");
    text_at_size(&mut c, 10.0, 40.0, 710.0, "Wide");
    text_at_size(&mut c, 10.0, 174.44, 710.0, "5");
    text_at_size(&mut c, 10.0, 193.44, 710.0, "1,000");

    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.contains("| Item | $ 1 | $ 2 |"), "{md}");
    assert!(md.contains("| Alpha | 3 | 4 |"), "{md}");
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "expected one table: {geoms:?}");
    assert_eq!(geoms[0].xs.len(), 4, "three columns expected: {:?}", geoms[0].xs);
}

#[test]
fn repaired_single_digit_currency_rows_keep_groups_and_stop_at_rules() {
    let markdown = |content: &str| {
        let doc = Document::from_bytes(page_pdf(content), None).unwrap();
        let mut buf = Vec::new();
        let report = export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
        (report.tables.len(), String::from_utf8(buf).unwrap())
    };

    // A repaired single-digit row is numeric enough for the nested subgroup
    // alignment check above it.
    let mut c = String::new();
    for (y, label, a, b) in [
        (740.0, "First item", "1", "2"),
        (725.0, "Second item", "3", "4"),
        (710.0, "Third item", "5", "6"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_at_size(&mut c, 10.0, 247.8, y, a);
        text_at_size(&mut c, 10.0, 295.8, y, b);
    }
    text_at_size(&mut c, 10.0, 22.0, 695.0, "Group:");
    text_at_size(&mut c, 10.0, 28.0, 680.0, "Subgroup:");
    text_at_size(&mut c, 10.0, 52.0, 665.0, "Fourth item");
    text_at_size(&mut c, 10.0, 218.8, 665.0, "$");
    text_at_size(&mut c, 10.0, 247.8, 665.0, "1");
    text_at_size(&mut c, 10.0, 266.8, 665.0, "$");
    text_at_size(&mut c, 10.0, 295.8, 665.0, "2");
    for (y, label, a, b) in [(650.0, "Fifth item", "3", "4"), (635.0, "Sixth item", "5", "6")] {
        text_at_size(&mut c, 10.0, 52.0, y, label);
        text_at_size(&mut c, 10.0, 247.8, y, a);
        text_at_size(&mut c, 10.0, 295.8, y, b);
    }
    let (tables, md) = markdown(&c);
    assert_eq!(tables, 1, "{md}");
    assert!(md.contains("| Group: |  |  |"), "{md}");
    assert!(md.contains("| Subgroup: |  |  |"), "{md}");
    assert!(md.contains("| Fourth item | $ 1 | $ 2 |"), "{md}");

    // A repaired single-digit first row is a data row, not a header underlined
    // by the horizontal rule below it.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 740.0, "Item");
    text_at_size(&mut c, 10.0, 218.8, 740.0, "$");
    text_at_size(&mut c, 10.0, 247.8, 740.0, "1");
    text_at_size(&mut c, 10.0, 266.8, 740.0, "$");
    text_at_size(&mut c, 10.0, 295.8, 740.0, "2");
    text_at_size(&mut c, 10.0, 40.0, 722.0, "Alpha");
    text_at_size(&mut c, 10.0, 247.8, 722.0, "3");
    text_at_size(&mut c, 10.0, 295.8, 722.0, "4");
    text_at_size(&mut c, 10.0, 40.0, 704.0, "Beta");
    text_at_size(&mut c, 10.0, 247.8, 704.0, "5");
    text_at_size(&mut c, 10.0, 295.8, 704.0, "6");
    c += "30 736 m 340 736 l S\n";
    let (tables, md) = markdown(&c);
    assert_eq!(tables, 0, "repaired row crossed the rule as a header:\n{md}");
    assert!(!md.contains("| Item | $ 1 | $ 2 |"), "{md}");
}

#[test]
fn wrapped_line_at_split_leading_start_is_not_a_nested_group() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 740.0, "Item");
    text_at_size(&mut c, 10.0, 240.0, 740.0, "100");
    text_at_size(&mut c, 10.0, 340.0, 740.0, "200");
    // Split leading sub-cell creates a start at x=59.
    text_at_size(&mut c, 10.0, 40.0, 725.0, "1");
    text_at_size(&mut c, 10.0, 59.0, 725.0, "2");
    text_at_size(&mut c, 10.0, 240.0, 725.0, "100");
    text_at_size(&mut c, 10.0, 40.0, 710.0, "Item");
    text_at_size(&mut c, 10.0, 240.0, 710.0, "100");
    text_at_size(&mut c, 10.0, 340.0, 710.0, "200");
    text_at_size(&mut c, 10.0, 22.0, 695.0, "Group");
    text_at_size(&mut c, 10.0, 59.0, 680.0, "Detail");
    text_at_size(&mut c, 10.0, 59.0, 665.0, "3");
    text_at_size(&mut c, 10.0, 240.0, 665.0, "100");
    text_at_size(&mut c, 10.0, 340.0, 665.0, "200");
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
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
    assert_eq!(tables.len(), 1, "expected one table: {tables:?}");
    assert_eq!(tables[0].len(), 3, "group swallowed the wrapped line: {tables:?}");
    assert!(tables[0].iter().all(|r| !r.iter().any(|c| c.contains("Group") || c.contains("Detail"))), "{tables:?}");
}

#[test]
fn repaired_table_before_rule_keeps_following_aligned_table() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 748.0, "Item");
    text_at_size(&mut c, 10.0, 165.44, 748.0, "$");
    text_at_size(&mut c, 10.0, 194.44, 748.0, "1");
    text_at_size(&mut c, 10.0, 265.44, 748.0, "$");
    text_at_size(&mut c, 10.0, 294.44, 748.0, "2");
    for (y, label, a, b) in [
        (733.0, "Alpha", "10,000", "20,000"),
        (718.0, "Beta", "30,000", "40,000"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_at_size(&mut c, 10.0, 169.42, y, a);
        text_at_size(&mut c, 10.0, 269.42, y, b);
    }
    c += "30 700 m 340 700 l S\n";
    for (y, label, a, b) in [
        (675.0, "Gamma", "10,000", "20,000"),
        (645.0, "Delta", "30,000", "40,000"),
        (615.0, "Epsilon", "50,000", "60,000"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_at_size(&mut c, 10.0, 169.42, y, a);
        text_at_size(&mut c, 10.0, 269.42, y, b);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    let report = export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert_eq!(report.tables.len(), 2, "second aligned table dropped:\n{md}");
    assert!(md.contains("| Item | $ 1 | $ 2 |"), "{md}");
    assert!(md.contains("| Gamma | 10,000 | 20,000 |"), "{md}");
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 2, "{geoms:?}");
}

#[test]
fn page_tables_cuts_left_of_detached_currency_signs() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 65.0, 740.0, "Item");
    text_at_size(&mut c, 10.0, 218.8, 740.0, "$");
    text_at_size(&mut c, 10.0, 247.8, 740.0, "1");
    text_at_size(&mut c, 10.0, 266.8, 740.0, "$");
    text_at_size(&mut c, 10.0, 295.8, 740.0, "2");
    for (y, label, a, b) in [
        (725.0, "Alpha", "3", "4"),
        (710.0, "Beta", "5", "6"),
    ] {
        text_at_size(&mut c, 10.0, 65.0, y, label);
        text_at_size(&mut c, 10.0, 247.8, y, a);
        text_at_size(&mut c, 10.0, 295.8, y, b);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.contains("| Item | $ 1 | $ 2 |"), "{md}");
    assert!(md.contains("| Alpha | 3 | 4 |"), "{md}");
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    let xs = &geoms[0].xs;
    assert_eq!(xs.len(), 4, "three columns expected: {xs:?}");
    for (sign_x, col) in [(218.8_f64, 1), (266.8_f64, 2)] {
        assert!(xs[col] <= sign_x + 0.5, "sign at {sign_x} left of column {col}: {xs:?}");
        assert!(sign_x + 5.0 <= xs[col + 1] + 0.5, "sign at {sign_x} crosses column {col}: {xs:?}");
    }
}

#[test]
fn released_trailing_prose_under_right_is_not_dropped() {
    let markdown = |content: &str| {
        let doc = Document::from_bytes(page_pdf(content), None).unwrap();
        let mut buf = Vec::new();
        export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
        String::from_utf8(buf).unwrap()
    };

    // A tiny trailing word on the boundary of the left table: the join must be rejected rather
    // than release the row into a box that still covers that word.
    let mut c = String::from("280 735 m 560 735 l S\n280 575 m 560 575 l S\n");
    for (i, (label, value)) in [("Item", "Value"), ("Alpha", "10,123"), ("Beta", "20,123"), ("Gamma", "30,123")].into_iter().enumerate() {
        let y = 720.0 - i as f32 * 20.0;
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_at_size(&mut c, 10.0, 180.0, y, value);
        text_at_size(&mut c, 10.0, 290.0, y, if i == 0 { "Gamma" } else { "41,123" });
        text_at_size(&mut c, 10.0, 400.0, y, if i == 0 { "Delta" } else { "51,123" });
    }
    // A tall trailing word and a tiny lower word share one row; the lower word's center falls at
    // the left table's bottom edge.
    text_at_size(&mut c, 20.0, 290.0, 643.9, "Note");
    text_at_size(&mut c, 1.0, 300.0, 658.17, "RELEASED");
    // A prose line crossing the gutter at the same height keeps the old join path reachable.
    for k in 0..7 {
        text_at_size(&mut c, 10.0, 100.0 + 26.0 * k as f32, 647.0, "across");
    }
    let md = markdown(&c);
    assert!(md.contains("Note") && md.contains("RELEASED"), "boundary trailing row was dropped:\n{md}");

    // Released trailing prose under a right box is not attached to another table whose box
    // straddles it.
    let mut c = String::from("280 735 m 560 735 l S\n280 520 m 560 520 l S\n");
    for (i, (label, value)) in [("Item", "Value"), ("Alpha", "10,123"), ("Beta", "20,123"), ("Gamma", "30,123")].into_iter().enumerate() {
        let y = 720.0 - i as f32 * 20.0;
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_at_size(&mut c, 10.0, 180.0, y, value);
        text_at_size(&mut c, 10.0, 290.0, y, if i == 0 { "Gamma" } else { "41,123" });
        text_at_size(&mut c, 10.0, 400.0, y, if i == 0 { "Delta" } else { "51,123" });
    }
    text_at_size(&mut c, 10.0, 290.0, 558.0, "Note");
    for (k, s) in [(0usize, "Side"), (1, "Row"), (2, "Next")] {
        let y = 582.0 - k as f32 * 24.0;
        text_at_size(&mut c, 10.0, 260.0, y, s);
        text_at_size(&mut c, 10.0, 570.0, y, if k == 0 { "Count" } else if k == 1 { "11" } else { "22" });
    }
    for k in 0..7 {
        text_at_size(&mut c, 10.0, 100.0 + 26.0 * k as f32, 558.0, "across");
    }
    let md = markdown(&c);
    assert!(md.contains("| Item | Value | Gamma | Delta |"), "trailing columns were not joined:\n{md}");
    assert!(md.contains("Note"), "released trailing prose was swallowed by a table below:\n{md}");
}

#[test]
fn words_in_gutter_between_joined_tables_are_not_dropped() {
    let mut c = String::from("300 715 m 540 715 l S\n300 580 m 540 580 l S\n245 706 m 310 706 l S\n245 654 m 310 654 l S\n");
    for (i, (label, value)) in [("Item", "Value"), ("Alpha", "10,123"), ("Beta", "20,123"), ("Gamma", "30,123")].into_iter().enumerate() {
        let y = 700.0 - i as f32 * 18.0;
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_at_size(&mut c, 10.0, 210.0, y, value);
        text_at_size(&mut c, 10.0, 310.0, y, if i == 0 { "Gamma" } else { "41,123" });
        text_at_size(&mut c, 10.0, 450.0, y, if i == 0 { "Delta" } else { "51,123" });
    }
    for (y, left, right) in [(696.0, "Ab", "Same"), (680.0, "Bb", "Same"), (664.0, "Cc", "Same")] {
        text_at_size(&mut c, 10.0, 250.0, y, left);
        text_at_size(&mut c, 10.0, 282.0, y, right);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.contains("Ab") && md.contains("Same"), "gutter words were dropped by the join:\n{md}");
}

#[test]
fn joined_trailing_columns_keep_outer_rules_and_skip_blocked_stream_candidates() {
    let mut c = String::from("350 715 m 510 715 l S\n350 520 m 510 520 l S\n");
    let outer = [("Side", "Count"), ("One", "12"), ("Two", "23"), ("Three", "34")];
    for (i, &(outer_label, outer_value)) in outer.iter().enumerate() {
        let y = 700.0 - i as f32 * 18.0;
        text_at_size(&mut c, 10.0, 10.0, y, outer_label);
        text_at_size(&mut c, 10.0, 60.0, y, outer_value);
    }
    for i in 0..4 {
        let y = 600.0 - i as f32 * 18.0;
        text_at_size(&mut c, 10.0, 160.0, y, if i == 0 { "Item" } else { "Row" });
        text_at_size(&mut c, 10.0, 230.0, y, if i == 0 { "Alpha" } else { "21,123" });
        text_at_size(&mut c, 10.0, 300.0, y, if i == 0 { "Beta" } else { "31,123" });
        text_at_size(&mut c, 10.0, 360.0, y, if i == 0 { "Gamma" } else { "41,123" });
        text_at_size(&mut c, 10.0, 450.0, y, if i == 0 { "Delta" } else { "51,123" });
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 2, "expected outer stream table and joined table: {geoms:?}");
    let joined = geoms.iter().find(|g| g.xs.len() == 6).expect("joined 5-column table");
    assert_eq!(joined.method, TableMethod::Stream);
    assert!((joined.xs[3] - 350.0).abs() < 1.0, "joined seam misses right rule start: {:?}, all {geoms:?}", joined.xs);
    assert!((joined.ys[0] - (792.0 - 715.0)).abs() < 1.5, "top rule missing: {:?}", joined.ys);
    assert!((joined.ys[joined.ys.len() - 1] - (792.0 - 520.0)).abs() < 1.5, "bottom rule missing: {:?}", joined.ys);
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.contains("| Item | Alpha | Beta | Gamma | Delta |"), "trailing columns were not joined:\n{md}");
}

#[test]
fn detached_currency_rows_repair_tight_gaps_and_dash_neighbors() {
    let edges = [180.0_f32, 220.0, 260.0, 300.0, 340.0, 380.0];
    let starts = [148.0_f32, 195.0, 235.0, 275.0, 315.0, 355.0];
    let totals = ["1,841", "1,973", "1,863", "1,861", "1,793", "829"];
    let headers = ["A", "B", "C", "D", "E", "F"];
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 745.0, "Item");
    for (start, head) in starts.iter().zip(headers) {
        text_at_size(&mut c, 10.0, *start, 745.0, head);
    }
    // A currency row with detached signs packed tightly enough that adjacent pairs merge.
    text_at_size(&mut c, 10.0, 40.0, 725.0, "Total");
    let mut sign_xs = Vec::new();
    for (edge, amount) in edges.iter().zip(totals) {
        let amount_x = *edge - test_text_width(10.0, amount);
        let sign_x = amount_x - 0.8 - test_text_width(10.0, "$");
        sign_xs.push(sign_x);
        text_at_size(&mut c, 10.0, sign_x, 725.0, "$");
        text_at_size(&mut c, 10.0, amount_x, 725.0, amount);
    }
    for (y, values) in [
        (710.0, ["(8,123)", "—", "(82)", "1,000", "4,200", "5,300"]),
        (695.0, ["2,345", "—", "(82)", "1,111", "4,222", "5,333"]),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, if y == 710.0 { "Alpha" } else { "Beta" });
        for (edge, value) in edges.iter().zip(values) {
            text_right_size(&mut c, 10.0, *edge, y, value);
        }
    }
    // A label-less totals row below its body, with the same detached signs and tight gaps.
    for (edge, amount) in edges.iter().zip(totals) {
        let amount_x = *edge - test_text_width(10.0, amount);
        let sign_x = amount_x - 0.8 - test_text_width(10.0, "$");
        text_at_size(&mut c, 10.0, sign_x, 680.0, "$");
        text_at_size(&mut c, 10.0, amount_x, 680.0, amount);
    }

    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    let report = export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert_eq!(report.tables.len(), 1, "expected one compact currency table:\n{md}");
    let expected_md = [
        "| Item | A | B | C | D | E | F |",
        "| Total | $ 1,841 | $ 1,973 | $ 1,863 | $ 1,861 | $ 1,793 | $ 829 |",
        "| Alpha | (8,123) | — | (82) | 1,000 | 4,200 | 5,300 |",
        "| Beta | 2,345 | — | (82) | 1,111 | 4,222 | 5,333 |",
        "|  | $ 1,841 | $ 1,973 | $ 1,863 | $ 1,861 | $ 1,793 | $ 829 |",
    ];
    for row in expected_md {
        assert!(md.contains(row), "missing markdown row `{row}`:\n{md}");
    }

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
    assert_eq!(tables.len(), 1, "expected one flow table: {tables:?}");
    let actual: Vec<Vec<&str>> = tables[0].iter().map(|r| r.iter().map(String::as_str).collect()).collect();
    let expected: Vec<Vec<&str>> = expected_md
        .iter()
        .map(|row| row.trim_matches('|').split('|').map(|cell| cell.trim()).collect())
        .collect();
    assert_eq!(actual, expected, "flow/JSON table rows differ");

    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "expected one table geometry: {geoms:?}");
    let xs = &geoms[0].xs;
    assert_eq!(xs.len(), 8, "seven columns expected: {xs:?}");
    for (k, sign_x) in sign_xs.iter().enumerate() {
        let col = k + 1;
        let sign_x = *sign_x as f64;
        assert!(xs[col] <= sign_x + 0.5, "sign at {sign_x} left of column {col}: {xs:?}");
        assert!(sign_x + 5.0 <= xs[col + 1] + 0.5, "sign at {sign_x} crosses column {col}: {xs:?}");
    }

    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
        let mut xlsx = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
        assert_eq!(report.tables.len(), 1, "xlsx should emit one table: {report:?}");
        let (sheet, strings) = xlsx_parts(&xlsx);
        assert!(sheet.contains("dimension ref=\"A1:G5\""), "expected A1:G5 for header + 4 rows: {sheet}");
        for want in ["<v>1841</v>", "<v>829</v>", "<v>-8123</v>", "<v>-82</v>"] {
            assert!(sheet.contains(want), "xlsx lost numeric cell `{want}`: {sheet}");
        }
        assert!(strings.contains("<t>—</t>"), "xlsx lost dash placeholder: {strings}");
    }
}

#[test]
fn currency_free_tight_numeric_rows_and_sparse_triangular_columns() {
    // A currency-free totals row whose wide amounts merge into one cell while the rows above
    // keep the same right edges as separate columns.
    let edges = [130.0_f32, 164.0, 198.0];
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 745.0, "Item");
    for (edge, head) in edges.iter().zip(["One", "Two", "Three"]) {
        text_at_size(&mut c, 10.0, edge - 25.02, 745.0, head);
    }
    for (y, label, values) in [
        (725.0, "Alpha", ["1", "2", "3"]),
        (710.0, "Beta", ["4", "5", "6"]),
        (695.0, "Gamma", ["7", "8", "9"]),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        for (edge, value) in edges.iter().zip(values) {
            text_right_size(&mut c, 10.0, *edge, y, value);
        }
    }
    text_at_size(&mut c, 10.0, 40.0, 680.0, "Total");
    for (edge, value) in edges.iter().zip(["1,234", "5,678", "9,012"]) {
        text_right_size(&mut c, 10.0, *edge, 680.0, value);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    for row in [
        "| Item | One | Two | Three |",
        "| Alpha | 1 | 2 | 3 |",
        "| Beta | 4 | 5 | 6 |",
        "| Gamma | 7 | 8 | 9 |",
        "| Total | 1,234 | 5,678 | 9,012 |",
    ] {
        assert!(md.contains(row), "missing markdown row `{row}`:\n{md}");
    }
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "expected one tight numeric table: {geoms:?}");
    assert_eq!(geoms[0].xs.len(), 5, "four columns expected: {:?}", geoms[0].xs);

    // Triangular sparse columns: the top-left columns have few rows, but row cells that still
    // exist must not be folded into a neighbouring column.
    let mut c = String::new();
    let edges = [160.0_f32, 200.0, 240.0, 280.0, 320.0, 360.0, 430.0, 500.0];
    let heads = ["2015", "2016", "2017", "2018", "2019", "2020", "Checks", "Claims"];
    text_at_size(&mut c, 10.0, 40.0, 740.0, "Year");
    for (edge, head) in edges.iter().zip(heads) {
        text_right_size(&mut c, 10.0, *edge, 740.0, head);
    }
    for row in 0..10 {
        let y = 720.0 - row as f32 * 16.0;
        text_at_size(&mut c, 10.0, 40.0, y, &format!("{}", 2015 + row));
        for (k, edge) in edges.iter().enumerate() {
            let value = if k < 6 {
                if row <= k { Some(format!("{},234", k + 1)) } else { None }
            } else {
                Some(format!("{},0{}5", row + 1, k - 5))
            };
            if let Some(value) = value {
                text_right_size(&mut c, 10.0, *edge, y, &value);
            }
        }
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    for row in [
        "| Year | 2015 | 2016 | 2017 | 2018 | 2019 | 2020 | Checks | Claims |",
        "| 2015 | 1,234 | 2,234 | 3,234 | 4,234 | 5,234 | 6,234 | 1,015 | 1,025 |",
        "| 2016 |  | 2,234 | 3,234 | 4,234 | 5,234 | 6,234 | 2,015 | 2,025 |",
        "| 2024 |  |  |  |  |  |  | 10,015 | 10,025 |",
    ] {
        assert!(md.contains(row), "missing markdown row `{row}`:\n{md}");
    }
    assert!(!md.contains("2,234 3,234 4,234"), "sparse cells collapsed into one:\n{md}");
}

#[test]
fn tight_decimal_columns_and_caption_separated_rule_tables() {
    // A borderless table whose adjacent decimal columns are closer than the cell gap in every
    // row: the consistent gutter splits them after placement.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 740.0, "Item");
    text_at_size(&mut c, 10.0, 150.0, 740.0, "First");
    text_at_size(&mut c, 10.0, 182.0, 740.0, "Second");
    for (y, label, a, b) in [
        (725.0, "Alpha", "0.123", "0.456"),
        (710.0, "Beta", "0.234", "0.567"),
        (695.0, "Gamma", "0.345", "0.678"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_at_size(&mut c, 10.0, 150.0, y, a);
        text_at_size(&mut c, 10.0, 182.0, y, b);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    for row in [
        "| Item | First | Second |",
        "| Alpha | 0.123 | 0.456 |",
        "| Beta | 0.234 | 0.567 |",
        "| Gamma | 0.345 | 0.678 |",
    ] {
        assert!(md.contains(row), "missing markdown row `{row}`:\n{md}");
    }
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "expected one decimal table: {geoms:?}");
    assert_eq!(geoms[0].xs.len(), 4, "three columns expected: {:?}", geoms[0].xs);
    assert!((175.0..184.0).contains(&geoms[0].xs[2]), "gutter cut missing: {:?}", geoms[0].xs);

    // Two booktabs tables separated by a caption: the caption stops the rule run.
    let mut c = String::new();
    for y in [750.0, 660.0, 620.0, 520.0] {
        c += &format!("30 {y} m 450 {y} l S\n");
    }
    for (y, a, b) in [
        (735.0, "Metric", "Value"),
        (715.0, "Alpha", "10.50"),
        (695.0, "Beta", "20.50"),
        (675.0, "Gamma", "30.50"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, a);
        text_at_size(&mut c, 10.0, 390.0, y, b);
    }
    text_at_size(&mut c, 10.0, 40.0, 640.0, "Table 5: Accuracy on the test sets.");
    for (y, a, b) in [
        (605.0, "Model", "Score"),
        (585.0, "Delta", "0.75"),
        (565.0, "Epsilon", "0.85"),
        (545.0, "Zeta", "0.95"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, a);
        text_at_size(&mut c, 10.0, 390.0, y, b);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let mut buf = Vec::new();
    let report = export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert_eq!(report.tables.len(), 2, "caption should split the rule runs:\n{md}");
    assert!(md.contains("| Metric | Value |") && md.contains("| Alpha | 10.50 |"), "{md}");
    assert!(md.contains("| Model | Score |") && md.contains("| Delta | 0.75 |"), "{md}");
    assert!(md.lines().any(|line| line.trim() == "Table 5: Accuracy on the test sets."), "caption was absorbed into a table:\n{md}");
}

#[test]
fn prose_labels_negatives_and_detached_signs_stay_in_their_columns() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 740.0, "Item");
    text_at_size(&mut c, 10.0, 327.0, 740.0, "Amount");
    text_at_size(&mut c, 10.0, 448.0, 740.0, "Other");
    text_at_size(&mut c, 10.0, 40.0, 715.0, "Net income attributable to common shareholders");
    text_right_size(&mut c, 10.0, 360.0, 715.0, "(1,234)");
    text_right_size(&mut c, 10.0, 480.0, 715.0, "-12.3%");

    text_at_size(&mut c, 10.0, 40.0, 695.0, "Detached currency");
    // Two detached signs in one row, far enough from their amounts to be separate words.
    for (right, amount) in [(360.0, "(500)"), (480.0, "(1,234)")] {
        let amount_x = right - test_text_width(10.0, amount);
        let sign_x = amount_x - 13.2 - test_text_width(10.0, "$");
        text_at_size(&mut c, 10.0, sign_x, 695.0, "$");
        text_at_size(&mut c, 10.0, amount_x, 695.0, amount);
    }
    text_at_size(&mut c, 10.0, 40.0, 675.0, "Gamma");
    text_right_size(&mut c, 10.0, 360.0, 675.0, "3,456");
    text_right_size(&mut c, 10.0, 480.0, 675.0, "12.3%");

    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    for row in [
        "| Item | Amount | Other |",
        "| Net income attributable to common shareholders | (1,234) | -12.3% |",
        "| Detached currency | $ (500) | $ (1,234) |",
        "| Gamma | 3,456 | 12.3% |",
    ] {
        assert!(md.contains(row), "missing markdown row `{row}`:\n{md}");
    }
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "expected one guarded table: {geoms:?}");
    assert_eq!(geoms[0].xs.len(), 4, "three columns expected: {:?}", geoms[0].xs);
    assert!(md.matches("Net income").count() == 1 && !md.contains("Net\n"), "{md}");
}

#[test]
fn negative_currency_forms_and_clean_signs_stay_in_columns() {
    // Parenthesized and signed currency amounts are numeric, so a tight total row splits.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 745.0, "Item");
    text_at_size(&mut c, 10.0, 140.0, 745.0, "A");
    text_at_size(&mut c, 10.0, 180.0, 745.0, "B");
    for (y, label, a, b) in [
        (725.0, "Alpha", "1", "2"),
        (710.0, "Beta", "3", "4"),
        (695.0, "Gamma", "5", "6"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_right_size(&mut c, 10.0, 160.0, y, a);
        text_right_size(&mut c, 10.0, 200.0, y, b);
    }
    text_at_size(&mut c, 10.0, 40.0, 680.0, "Total");
    text_right_size(&mut c, 10.0, 160.0, 680.0, "($1,234)");
    text_right_size(&mut c, 10.0, 200.0, 680.0, "-$1,234");
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.contains("| Total | ($1,234) | -$1,234 |"), "{md}");
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].xs.len(), 4, "three columns expected: {:?}", geoms[0].xs);

    // A row whose detached currency pairs are already separate keeps its label intact.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 740.0, "No");
    text_at_size(&mut c, 10.0, 74.0, 740.0, "N");
    text_at_size(&mut c, 10.0, 200.0, 740.0, "First");
    text_at_size(&mut c, 10.0, 300.0, 740.0, "Second");
    for (y, label, n, a, b) in [
        (725.0, "A", "7", "1,000", "2,000"),
        (710.0, "B", "8", "1,100", "2,100"),
        (680.0, "C", "9", "1,200", "2,200"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_at_size(&mut c, 10.0, 74.0, y, n);
        text_at_size(&mut c, 10.0, 200.0, y, a);
        text_at_size(&mut c, 10.0, 300.0, y, b);
    }
    text_at_size(&mut c, 10.0, 40.0, 695.0, "Phase");
    text_at_size(&mut c, 10.0, 74.0, 695.0, "2");
    for (sign_x, amount_x, amount) in [(192.44, 200.0, "10,000"), (292.44, 300.0, "20,000")] {
        text_at_size(&mut c, 10.0, sign_x, 695.0, "$");
        text_at_size(&mut c, 10.0, amount_x, 695.0, amount);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.contains("| Phase 2 |  | $ 10,000 | $ 20,000 |"), "{md}");
    assert!(!md.contains("| Phase | 2 |"), "clean currency row was over-split:\n{md}");
}

#[test]
fn booktabs_exhibit_body_row_is_not_a_caption_break() {
    let mut c = String::new();
    for y in [750.0, 715.0, 640.0] {
        c += &format!("30 {y} m 450 {y} l S\n");
    }
    for (x, y, s) in [
        (40.0, 730.0, "Metric"),
        (200.0, 730.0, "Agreement"),
        (390.0, 730.0, "Value"),
        (40.0, 695.0, "Exhibit 10.1"),
        (200.0, 695.0, "Credit Agreement"),
        (390.0, 695.0, "42"),
        (40.0, 675.0, "Exhibit 10.2"),
        (200.0, 675.0, "Term Loan"),
        (390.0, 675.0, "58"),
    ] {
        text_at_size(&mut c, 10.0, x, y, s);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    let report = export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert_eq!(report.tables.len(), 1, "table truncated at Exhibit row:\n{md}");
    assert!(md.contains("Exhibit 10.1") && md.contains("42"), "{md}");
    assert!(md.contains("Exhibit 10.2") && md.contains("58"), "{md}");
}

#[test]
fn spanning_header_over_tight_decimals_keeps_increasing_xs() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 740.0, "Item");
    text_at_size(&mut c, 10.0, 140.0, 740.0, "Reclassifications");
    for (y, label, a, b) in [
        (725.0, "Alpha", "0.123", "0.456"),
        (710.0, "Beta", "0.234", "0.567"),
        (695.0, "Gamma", "0.345", "0.678"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_at_size(&mut c, 10.0, 150.0, y, a);
        text_at_size(&mut c, 10.0, 182.0, y, b);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.contains("| Alpha | 0.123 | 0.456 |"), "{md}");
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    let xs = &geoms[0].xs;
    assert_eq!(xs.len(), 4, "three columns expected: {xs:?}");
    assert!(xs.windows(2).all(|w| w[0] < w[1]), "xs not strictly increasing: {xs:?}");
    assert!((175.0..184.0).contains(&xs[2]), "gutter cut missing: {xs:?}");
}

#[test]
fn tight_060em_mixed_numeric_booktabs_and_headerless_trailing_rules() {
    let cancel = CancelToken::new();
    let export_md = |content: &str| {
        let doc = Document::from_bytes(page_pdf(content), None).unwrap();
        let mut buf = Vec::new();
        export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
        let geoms = page_tables(&doc, 0, &cancel).unwrap();
        (String::from_utf8(buf).unwrap(), geoms)
    };

    // 1. Borderless 4-column numeric table at 0.60 em (6 pt at 10 pt) where no single body row
    // keeps all four columns separated by the 1.2 * size initial cell gap.
    let mut c = String::new();
    let cols = [161.68_f32, 192.70, 223.72, 261.40];
    text_at_size(&mut c, 10.0, 36.0, 735.0, "Line");
    for (r, h) in cols.iter().zip(["Q1", "Q2", "Q3", "Q4"]) {
        // Exact Helvetica width of "Q" (0.778 em) + digit (0.556 em) at 10 pt.
        text_at_size(&mut c, 10.0, *r - 13.34, 735.0, h);
    }
    for (y, label, vals) in [
        (717.0, "Alpha", ["(1,234)", "—", "-567", "1,000"]),
        (701.0, "Beta", ["2,345", "-567", "—", "(1,234)"]),
        (685.0, "Gamma", ["3,120", "2,450", "1,890", "4,010"]),
        (669.0, "Total", ["6,200", "5,810", "4,930", "7,140"]),
    ] {
        text_at_size(&mut c, 10.0, 36.0, y, label);
        for (r, v) in cols.iter().zip(vals) {
            text_right_size(&mut c, 10.0, *r, y, v);
        }
    }
    let (md, geoms) = export_md(&c);
    for want in [
        "| Line | Q1 | Q2 | Q3 | Q4 |",
        "| Alpha | (1,234) | — | -567 | 1,000 |",
        "| Beta | 2,345 | -567 | — | (1,234) |",
        "| Gamma | 3,120 | 2,450 | 1,890 | 4,010 |",
        "| Total | 6,200 | 5,810 | 4,930 | 7,140 |",
    ] {
        assert!(md.lines().any(|l| l.trim() == want), "missing `{want}`:\n{md}");
    }
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].xs.len(), 6, "{:?}", geoms[0].xs);
    assert!(geoms[0].xs.windows(2).all(|w| w[0] < w[1]), "{:?}", geoms[0].xs);

    // 2. Same table with headerless partial horizontal rules over only the trailing numeric
    // columns (header underline + total over/underline): must not drop labels or collapse rows.
    let mut ruled = c;
    for ry in [730.0, 680.0, 665.0] {
        ruled += &format!("128 {ry} m 264 {ry} l S\n");
    }
    let (rmd, rgeoms) = export_md(&ruled);
    assert_eq!(rmd, md, "partial trailing rules altered table:\n{rmd}");
    assert_eq!(rgeoms.len(), 1, "{rgeoms:?}");
    assert_eq!(rgeoms[0].xs.len(), 6, "{:?}", rgeoms[0].xs);

    // 3. Booktabs table with 0.60 em (6 pt at 10 pt) inter-column gaps across 4 decimal columns.
    let mut bt = String::new();
    let bcols = [155.02_f32, 186.04, 217.06, 248.08];
    for ry in [743.0, 725.0, 670.0] {
        bt += &format!("30 {ry} m 256 {ry} l S\n");
    }
    text_at_size(&mut bt, 10.0, 36.0, 730.0, "Metric");
    for (r, h) in bcols.iter().zip(["M1", "M2", "M3", "M4"]) {
        // Exact Helvetica width of "M" (0.833 em) + digit (0.556 em) at 10 pt.
        text_at_size(&mut bt, 10.0, *r - 13.89, 730.0, h);
    }
    for (y, label, vals) in [
        (712.0, "Alpha", ["20.23", "22.34", "24.45", "26.56"]),
        (694.0, "Beta", ["27.40", "29.51", "31.62", "33.73"]),
        (676.0, "Gamma", ["34.57", "36.68", "38.79", "40.90"]),
    ] {
        text_at_size(&mut bt, 10.0, 36.0, y, label);
        for (r, v) in bcols.iter().zip(vals) {
            text_right_size(&mut bt, 10.0, *r, y, v);
        }
    }
    let (bmd, bgeoms) = export_md(&bt);
    assert!(bmd.lines().any(|l| l.trim() == "| Metric | M1 | M2 | M3 | M4 |"), "{bmd}");
    assert!(bmd.lines().any(|l| l.trim() == "| Alpha | 20.23 | 22.34 | 24.45 | 26.56 |"), "{bmd}");
    assert_eq!(bgeoms.len(), 1, "{bgeoms:?}");
    assert_eq!(bgeoms[0].xs.len(), 6, "{:?}", bgeoms[0].xs);
    assert!(bgeoms[0].xs.windows(2).all(|w| w[0] < w[1]), "{:?}", bgeoms[0].xs);

    // 4. Fixed-pitch Courier space (0.60 em) inside a non-numeric command column must NOT be split
    // into two columns by the tighter numeric-only gutter threshold.
    let mut mono = String::new();
    for ry in [743.0, 725.0, 670.0] {
        mono += &format!("30 {ry} m 420 {ry} l S\n");
    }
    mono += "BT /F1 10 Tf 36 730 Td (Command) Tj ET\n";
    mono += "BT /F1 10 Tf 180 730 Td (Description) Tj ET\n";
    for (y, cmd, desc) in [
        (712.0, "git add", "Stage the changed files"),
        (694.0, "git log", "Show recent commit history"),
        (676.0, "git tag", "List or create release tags"),
    ] {
        mono += &format!("BT /F2 10 Tf 36 {y} Td ({cmd}) Tj ET\n");
        mono += &format!("BT /F1 10 Tf 180 {y} Td ({desc}) Tj ET\n");
    }
    let mono_pdf = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{mono}\nendstream", mono.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Courier >>".into(),
    ]);
    let mdoc = Document::from_bytes(mono_pdf, None).unwrap();
    let mut mbuf = Vec::new();
    export(&mdoc, &[0], &Options::default(), None, &cancel, &mut mbuf).unwrap();
    let mmd = String::from_utf8(mbuf).unwrap();
    assert!(mmd.lines().any(|l| l.trim() == "| Command | Description |"), "Courier column split:\n{mmd}");
    assert!(mmd.lines().any(|l| l.trim() == "| git add | Stage the changed files |"), "Courier command split:\n{mmd}");
    let mgeoms = page_tables(&mdoc, 0, &cancel).unwrap();
    assert_eq!(mgeoms.len(), 1, "{mgeoms:?}");
    assert_eq!(mgeoms[0].xs.len(), 3, "expected 2 columns: {:?}", mgeoms[0].xs);
}
#[test]
fn lattice_refines_unruled_numeric_subcolumns_and_group_rows() {
    let mut c = String::from("0.8 w\n");
    for x in [36.0, 120.0, 190.0, 260.0, 500.0] {
        c += &format!("{x} 585 m {x} 745 l S\n");
    }
    c += "36 745 m 500 745 l S\n36 714 m 500 714 l S\n36 653 m 260 653 l S\n264 653 m 500 653 l S\n36 585 m 500 585 l S\n";
    let edges = [300.0_f32, 342.0, 384.0, 426.0, 468.0];
    text_at_size(&mut c, 10.0, 40.0, 728.0, "Group");
    text_at_size(&mut c, 10.0, 124.0, 728.0, "Model");
    text_at_size(&mut c, 10.0, 194.0, 728.0, "Category");
    for (k, edge) in edges.iter().enumerate() {
        text_right_size(&mut c, 10.0, *edge, 728.0, &format!("M{}", k + 1));
    }
    let rows = [
        (698.0, Some(("North", "Model A")), ["0.8678", "0.9872", "0.9859", "0.9821", "0.9801"]),
        (680.0, None, ["0.5360", "0.9600", "0.9618", "0.9444", "0.9505"]),
        (662.0, None, ["0.7336", "0.9762", "0.9761", "0.9668", "0.9681"]),
        (638.0, Some(("South", "Model B")), ["0.9349", "0.9933", "0.9920", "0.9900", "0.9865"]),
        (620.0, None, ["0.2712", "0.9257", "0.9290", "0.9044", "0.9162"]),
        (602.0, None, ["0.5851", "0.9576", "0.9588", "0.9449", "0.9494"]),
    ];
    for (ri, (y, labels, vals)) in rows.into_iter().enumerate() {
        if let Some((group, model)) = labels {
            text_at_size(&mut c, 10.0, 40.0, y, group);
            text_at_size(&mut c, 10.0, 124.0, y, model);
        }
        text_at_size(&mut c, 10.0, 194.0, y, if ri == 0 || ri == 2 || ri == 3 || ri == 5 { "All" } else { "Part" });
        for (edge, v) in edges.iter().zip(vals) {
            text_right_size(&mut c, 10.0, *edge, y, v);
        }
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    let report = export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert_eq!(report.tables.len(), 1, "expected one lattice table:\n{md}");
    for want in [
        "| Group | Model | Category | M1 | M2 | M3 | M4 | M5 |",
        "| North | Model A | All | 0.8678 | 0.9872 | 0.9859 | 0.9821 | 0.9801 |",
        "| South | Model B | All | 0.9349 | 0.9933 | 0.9920 | 0.9900 | 0.9865 |",
        "|  |  | Part | 0.5360 | 0.9600 | 0.9618 | 0.9444 | 0.9505 |",
    ] {
        assert!(md.lines().any(|l| l.trim() == want), "missing `{want}`:\n{md}");
    }
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].xs.len(), 9, "3 group columns + 5 metric columns: {:?}", geoms[0].xs);
    assert!(geoms[0].xs.windows(2).all(|w| w[0] < w[1]), "{:?}", geoms[0].xs);
    assert_eq!(geoms[0].ys.len(), 8, "header + six data rows: {:?}", geoms[0].ys);
}

#[test]
fn lattice_spanning_super_header_spans_unruled_subcolumns() {
    let mut c = String::from("0.8 w\n");
    for x in [36.0, 120.0, 190.0, 260.0, 500.0] {
        c += &format!("{x} 585 m {x} 745 l S\n");
    }
    c += "36 745 m 500 745 l S\n36 714 m 500 714 l S\n36 653 m 260 653 l S\n264 653 m 500 653 l S\n36 585 m 500 585 l S\n";
    let edges = [300.0_f32, 342.0, 384.0, 426.0, 468.0];
    text_at_size(&mut c, 10.0, 40.0, 728.0, "Group");
    text_at_size(&mut c, 10.0, 124.0, 728.0, "Model");
    text_at_size(&mut c, 10.0, 194.0, 728.0, "Category");
    text_at_size(&mut c, 10.0, 265.0, 728.0, "Combined Score Across All Five Tasks");
    let rows = [
        (698.0, Some(("North", "Model A")), ["0.8678", "0.9872", "0.9859", "0.9821", "0.9801"]),
        (680.0, None, ["0.5360", "0.9600", "0.9618", "0.9444", "0.9505"]),
        (662.0, None, ["0.7336", "0.9762", "0.9761", "0.9668", "0.9681"]),
        (638.0, Some(("South", "Model B")), ["0.9349", "0.9933", "0.9920", "0.9900", "0.9865"]),
        (620.0, None, ["0.2712", "0.9257", "0.9290", "0.9044", "0.9162"]),
        (602.0, None, ["0.5851", "0.9576", "0.9588", "0.9449", "0.9494"]),
    ];
    for (ri, (y, labels, vals)) in rows.into_iter().enumerate() {
        if let Some((group, model)) = labels {
            text_at_size(&mut c, 10.0, 40.0, y, group);
            text_at_size(&mut c, 10.0, 124.0, y, model);
        }
        text_at_size(&mut c, 10.0, 194.0, y, if ri == 0 || ri == 2 || ri == 3 || ri == 5 { "All" } else { "Part" });
        for (edge, v) in edges.iter().zip(vals) {
            text_right_size(&mut c, 10.0, *edge, y, v);
        }
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let tables: Vec<(&Vec<Vec<String>>, &Vec<CellSpan>)> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, spans, .. } => Some((rows, spans)),
            _ => None,
        })
        .collect();
    assert_eq!(tables.len(), 1, "expected one lattice table: {tables:?}");
    assert_eq!(tables[0].0[0].len(), 8, "{:?}", tables[0].0[0]);
    assert!(
        tables[0].1.iter().any(|s| s.row == 0 && s.col == 3 && s.cols == 5 && s.rows == 1),
        "spanning super-header should cover five metric columns: {:?}",
        tables[0].1
    );
    assert_eq!(
        tables[0].0[1].iter().filter(|c| !c.is_empty()).count(),
        8,
        "data row cells must stay separate: {:?}",
        tables[0].0[1]
    );
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].xs.len(), 9, "{:?}", geoms[0].xs);
}

#[test]
fn lattice_wrapped_prose_is_not_split_into_rows_or_columns() {
    let mut c = String::from("0.8 w\n");
    for x in [36.0, 200.0, 360.0, 520.0] {
        c += &format!("{x} 620 m {x} 745 l S\n");
    }
    c += "36 745 m 520 745 l S\n36 720 m 520 720 l S\n36 620 m 520 620 l S\n";
    text_at_size(&mut c, 10.0, 42.0, 730.0, "Item");
    text_at_size(&mut c, 10.0, 206.0, 730.0, "Notes");
    text_at_size(&mut c, 10.0, 366.0, 730.0, "Extra");
    let lines = [
        (698.0, "Alpha beta gamma delta", "One two three four five", "Red green blue amber"),
        (678.0, "Epsilon zeta eta theta", "Six seven eight nine ten", "Violet indigo orange"),
        (658.0, "Iota kappa lambda mu", "Eleven twelve thirteen", "Cyan magenta yellow"),
    ];
    for (y, a, b, d) in lines {
        text_at_size(&mut c, 10.0, 42.0, y, a);
        text_at_size(&mut c, 10.0, 206.0, y, b);
        text_at_size(&mut c, 10.0, 366.0, y, d);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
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
    assert_eq!(tables.len(), 1, "expected one lattice table: {tables:?}");
    assert_eq!(tables[0].len(), 2, "wrapped prose must stay one row: {:?}", tables[0]);
    assert_eq!(tables[0][1].len(), 3, "wrapped prose must stay three columns: {:?}", tables[0][1]);
    let joined = tables[0][1].join(" ");
    assert!(joined.contains("Alpha beta gamma delta") && joined.contains("Cyan magenta yellow"), "{joined}");
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].xs.len(), 4, "{:?}", geoms[0].xs);
    assert_eq!(geoms[0].ys.len(), 3, "{:?}", geoms[0].ys);
}

#[test]
fn lattice_dense_twenty_numeric_columns_split_within_coarse_groups() {
    let size = 10.0_f32;
    let width = test_text_width(size, "10.2");
    let gap_em = 0.60 * size;
    let pitch = width + gap_em;
    let first_x = 40.0_f32;
    let rights: Vec<f32> = (0..20).map(|i| first_x + width + pitch * i as f32).collect();
    let left_rule = 34.0_f32;
    let right_rule = rights[19] + gap_em + 1.0;
    let boundary = |i: usize| rights[i] + 0.5 * gap_em;
    let mut c = String::from("0.8 w\n");
    for x in [left_rule, boundary(4), boundary(9), boundary(14), right_rule] {
        c += &format!("{x} 600 m {x} 745 l S\n");
    }
    c += &format!("{left_rule} 745 m {right_rule} 745 l S\n{left_rule} 714 m {right_rule} 714 l S\n{left_rule} 600 m {right_rule} 600 l S\n");
    for (i, edge) in rights.iter().enumerate() {
        text_right_size(&mut c, size, *edge, 728.0, &format!("C{}", i + 1));
    }
    let mut expected_row = String::new();
    for (r, y) in [696.0_f32, 676.0, 656.0].into_iter().enumerate() {
        for (i, edge) in rights.iter().enumerate() {
            let v = format!("{}{}.{}", (i % 9) + 1, (i + r) % 9 + 1, (i + 2 * r) % 10);
            text_right_size(&mut c, size, *edge, y, &v);
            if r == 0 {
                expected_row.push_str(&format!("| {v} "));
            }
        }
    }
    expected_row.push('|');
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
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
    assert_eq!(tables.len(), 1, "expected one lattice table: {tables:?}");
    assert_eq!(tables[0].len(), 4, "header + three data rows: {:?}", tables[0]);
    assert_eq!(tables[0][0].len(), 20, "twenty numeric columns expected: {:?}", tables[0][0]);
    assert_eq!(tables[0][1].len(), 20, "{:?}", tables[0][1]);
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(md.lines().any(|l| l.trim() == expected_row), "missing 20-cell row `{expected_row}`:\n{md}");
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].xs.len(), 21, "twenty columns expected: {:?}", geoms[0].xs);
    assert!(geoms[0].xs.windows(2).all(|w| w[0] < w[1]), "{:?}", geoms[0].xs);
    assert_eq!(geoms[0].ys.len(), 5, "{:?}", geoms[0].ys);
}

#[test]
fn stacked_partial_rule_tables_separated_by_full_width_prose() {
    let mut c = String::from("0.8 w\n");
    let edges = [370.0_f32, 450.0, 530.0];
    for y in [728.0, 696.0, 646.0] {
        c += &format!("330 {y} m 545 {y} l S\n");
    }
    let first_rows = [
        (742.0, "Item", ["A", "B", "C"]),
        (714.0, "Alpha", ["20", "21", "22"]),
        (700.0, "Beta", ["30", "31", "32"]),
        (682.0, "Gamma", ["40", "41", "42"]),
        (666.0, "Total", ["90", "91", "92"]),
    ];
    for (y, label, vals) in first_rows {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        for (edge, v) in edges.iter().zip(vals) {
            text_right_size(&mut c, 10.0, *edge, y, v);
        }
    }
    text_at_size(&mut c, 10.0, 40.0, 620.0, "Operating results for the period reflect steady demand across all reportable segments.");
    for y in [570.0, 520.0] {
        c += &format!("330 {y} m 545 {y} l S\n");
    }
    let second_rows = [
        (585.0, "Item", ["A", "B", "C"]),
        (557.0, "North", ["1", "2", "3"]),
        (542.0, "South", ["4", "5", "6"]),
        (527.0, "Total", ["7", "8", "9"]),
    ];
    for (y, label, vals) in second_rows {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        for (edge, v) in edges.iter().zip(vals) {
            text_right_size(&mut c, 10.0, *edge, y, v);
        }
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    let report = export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert_eq!(report.tables.len(), 2, "prose must separate the two partial-rule tables:\n{md}");
    for want in [
        "| Beta | 30 | 31 | 32 |",
        "| Total | 90 | 91 | 92 |",
        "| South | 4 | 5 | 6 |",
        "| Total | 7 | 8 | 9 |",
    ] {
        assert!(md.lines().any(|l| l.trim() == want), "missing `{want}`:\n{md}");
    }
    assert!(md.contains("steady demand across all reportable segments"), "{md}");

    let mut ruled = String::from("0.8 w\n");
    for y in [742.0, 712.0, 662.0] {
        ruled += &format!("30 {y} m 540 {y} l S\n");
    }
    for (y, label, a, b) in [
        (728.0, "Alpha", "10", "11"),
        (714.0, "Beta", "20", "21"),
        (696.0, "Gamma", "30", "31"),
        (680.0, "Delta", "40", "41"),
    ] {
        text_at_size(&mut ruled, 10.0, 40.0, y, label);
        text_right_size(&mut ruled, 10.0, 450.0, y, a);
        text_right_size(&mut ruled, 10.0, 530.0, y, b);
    }
    let doc = Document::from_bytes(page_pdf(&ruled), None).unwrap();
    let mut buf = Vec::new();
    let report = export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert_eq!(report.tables.len(), 1, "{md}");
    assert!(md.lines().any(|l| l.trim() == "| Beta | 20 | 21 |"), "data row collapsed into header:\n{md}");
    assert!(md.lines().any(|l| l.trim() == "| Gamma | 30 | 31 |"), "{md}");
}

#[test]
fn stream_multirow_blank_lead_header_keeps_right_aligned_negative_columns() {
    let edges = [260.0_f32, 390.0, 520.0];
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 200.0, 742.0, "Earnings");
    text_at_size(&mut c, 10.0, 450.0, 742.0, "Equity");
    for (edge, year) in edges.iter().zip(["2024", "2023", "2022"]) {
        text_at_size(&mut c, 10.0, edge - 30.0, 722.0, year);
    }
    let rows = [
        (700.0, "Opening balance", "35,600", "(8,123)", "533,886"),
        (682.0, "Net earnings", "—", "—", "96,223"),
        (664.0, "Adjustment", "—", "—", "(127)"),
        (646.0, "Distributions", "—", "—", "(677)"),
        (628.0, "Closing balance", "35,600", "(8,250)", "629,432"),
    ];
    for (y, label, a, b, d) in rows {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        for (edge, v) in edges.iter().zip([a, b, d]) {
            text_right_size(&mut c, 10.0, *edge, y, v);
        }
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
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
    assert_eq!(tables.len(), 1, "expected one stream table: {tables:?}");
    let rows = tables[0];
    assert!(rows.iter().all(|r| r.len() == 4), "phantom blank-headed column: {rows:?}");
    assert_eq!(rows[1], vec!["", "2024", "2023", "2022"], "year header row: {rows:?}");
    assert!(rows.iter().any(|r| r.len() == 4 && r[0] == "Adjustment" && r[1] == "—" && r[2] == "—" && r[3] == "(127)"), "{rows:?}");
    assert!(rows.iter().any(|r| r.len() == 4 && r[0] == "Distributions" && r[1] == "—" && r[2] == "—" && r[3] == "(677)"), "{rows:?}");
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    for want in [
        "| Adjustment | — | — | (127) |",
        "| Distributions | — | — | (677) |",
        "| Opening balance | 35,600 | (8,123) | 533,886 |",
    ] {
        assert!(md.lines().any(|l| l.trim() == want), "missing `{want}`:\n{md}");
    }
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].xs.len(), 5, "label plus three numeric columns: {:?}", geoms[0].xs);
    assert!(geoms[0].xs.windows(2).all(|w| w[0] < w[1]), "{:?}", geoms[0].xs);
    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, ..Default::default() };
        let mut xlsx = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
        assert_eq!(report.tables.len(), 1, "{report:?}");
        let (sheet, strings) = xlsx_parts(&xlsx);
        assert!(sheet.contains("dimension ref=\"A1:D7\""), "expected four columns and seven rows: {sheet}");
        let cell_at = |r: &str| {
            let key = format!("r=\"{r}\"");
            sheet
                .split("<c ")
                .skip(1)
                .find(|c| c.split('>').next().is_some_and(|tag| tag.contains(&key)))
                .and_then(|c| c.split("</c>").next())
                .unwrap_or("")
        };
        assert!(cell_at("D5").contains("<v>-127</v>"), "Adjustment missing from D5: {sheet}");
        assert!(cell_at("D6").contains("<v>-677</v>"), "Distributions missing from D6: {sheet}");
        assert!(cell_at("D3").contains("<v>533886</v>"), "Opening balance total missing from D3: {sheet}");
        assert!(strings.contains("<t>—</t>"), "{strings}");
    }
}

#[test]
fn stream_mixed_detached_and_attached_currency_amounts_split_cleanly() {
    let edges = [180.0_f32, 225.0, 270.0, 315.0];
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 740.0, "Item");
    for (edge, h) in edges.iter().zip(["A", "B", "C", "D"]) {
        text_right_size(&mut c, 10.0, *edge, 740.0, h);
    }
    for (y, label, vals) in [
        (725.0, "First", ["12,345", "2,345", "611,000", "7,123"]),
        (685.0, "Middle", ["9,876", "1,234", "589,456", "8,234"]),
        (670.0, "Closing", ["10,000", "2,000", "600,000", "9,000"]),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        for (edge, v) in edges.iter().zip(vals) {
            text_right_size(&mut c, 10.0, *edge, y, v);
        }
    }
    let y = 700.0;
    text_at_size(&mut c, 10.0, 40.0, y, "Opening balance");
    for (edge, amount) in edges.iter().zip(["34,488", "3,763", "607,350", "6,236"]) {
        if *edge == 270.0 {
            text_right_size(&mut c, 10.0, *edge, y, &format!("${amount}"));
        } else {
            let amount_x = *edge - test_text_width(10.0, amount);
            let sign_x = amount_x - test_text_width(10.0, "$") - test_text_width(10.0, " ");
            text_at_size(&mut c, 10.0, sign_x, y, "$");
            text_at_size(&mut c, 10.0, amount_x, y, amount);
        }
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert!(
        md.lines().any(|l| l.trim() == "| Opening balance | $ 34,488 | $ 3,763 | $607,350 | $ 6,236 |"),
        "mixed currency row merged or shifted:\n{md}"
    );
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].xs.len(), 6, "label plus four numeric columns: {:?}", geoms[0].xs);
}

#[test]
fn sparse_left_aligned_stream_columns_stay_separate() {
    let mut c = String::new();
    for (x, s) in [(40.0, "Label"), (100.0, "One"), (136.0, "Two"), (180.0, "Three")] {
        text_at_size(&mut c, 10.0, x, 725.0, s);
    }
    text_at_size(&mut c, 10.0, 40.0, 710.0, "A");
    text_at_size(&mut c, 10.0, 100.0, 710.0, "1,000,000");
    text_at_size(&mut c, 10.0, 40.0, 695.0, "B");
    text_at_size(&mut c, 10.0, 100.0, 695.0, "12");
    text_at_size(&mut c, 10.0, 136.0, 695.0, "3");
    text_at_size(&mut c, 10.0, 180.0, 695.0, "4");
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    for want in [
        "| Label | One | Two | Three |",
        "| A | 1,000,000 |  |  |",
        "| B | 12 | 3 | 4 |",
    ] {
        assert!(md.lines().any(|l| l.trim() == want), "missing `{want}`:\n{md}");
    }
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].xs.len(), 5, "four columns expected: {:?}", geoms[0].xs);
}

#[test]
fn lattice_banner_and_two_line_headers_keep_unruled_subcolumns() {
    let mut c = String::from("0.8 w\n");
    for x in [36.0, 160.0, 260.0] {
        c += &format!("{x} 585 m {x} 730 l S\n");
    }
    c += "560 585 m 560 745 l S\n";
    for y in [585.0, 640.0, 688.0, 730.0, 745.0] {
        c += &format!("36 {y} m 560 {y} l S\n");
    }
    let edges = [300.0_f32, 355.0, 410.0, 465.0, 520.0];
    text_at_size(&mut c, 10.0, 190.0, 736.0, "Combined Results Across Every Task");
    text_at_size(&mut c, 10.0, 40.0, 716.0, "Group");
    text_at_size(&mut c, 10.0, 166.0, 716.0, "Category");
    text_at_size(&mut c, 10.0, 40.0, 700.0, "Name");
    text_at_size(&mut c, 10.0, 166.0, 700.0, "Type");
    for (k, edge) in edges.iter().enumerate() {
        text_right_size(&mut c, 10.0, *edge, 716.0, &format!("M{}", k + 1));
        text_right_size(&mut c, 10.0, *edge, 700.0, "Value");
    }
    let rows = [
        (676.0, "Alpha", "One", ["0.8678", "0.9872", "0.9859", "0.9821", "0.9801"]),
        (660.0, "Beta", "Two", ["0.5360", "0.9600", "0.9618", "0.9444", "0.9505"]),
        (644.0, "Gamma", "Three", ["0.7336", "0.9762", "0.9761", "0.9668", "0.9681"]),
        (625.0, "Delta", "Four", ["0.9349", "0.9933", "0.9920", "0.9900", "0.9865"]),
        (608.0, "Epsilon", "Five", ["0.2712", "0.9257", "0.9290", "0.9044", "0.9162"]),
    ];
    for (y, label, kind, vals) in rows {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_at_size(&mut c, 10.0, 166.0, y, kind);
        for (edge, v) in edges.iter().zip(vals) {
            text_right_size(&mut c, 10.0, *edge, y, v);
        }
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let tables: Vec<(&Vec<Vec<String>>, &Vec<CellSpan>)> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, spans, .. } => Some((rows, spans)),
            _ => None,
        })
        .collect();
    assert_eq!(tables.len(), 1, "expected one lattice table: {tables:?}");
    let rows = tables[0].0;
    assert_eq!(rows[0].len(), 7, "banner plus headers and five metrics: {:?}", rows[0]);
    assert!(
        tables[0].1.iter().any(|s| s.row == 0 && s.col == 0 && s.cols == 7 && s.rows == 1),
        "full-width banner should span all seven columns: {:?}",
        tables[0].1
    );
    let header = rows.iter().find(|r| r.iter().any(|cell| cell.contains("M1"))).expect("header row missing");
    assert_eq!(header.iter().filter(|cell| !cell.is_empty()).count(), 7, "two-line headers merged: {header:?}");
    let data = rows.iter().find(|r| r.iter().any(|cell| cell.contains("Alpha"))).expect("data row missing");
    assert_eq!(data.iter().filter(|cell| !cell.is_empty()).count(), 7, "data cells merged: {data:?}");
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].xs.len(), 8, "two label columns plus five metric columns: {:?}", geoms[0].xs);
    assert!(geoms[0].xs.windows(2).all(|w| w[0] < w[1]), "{:?}", geoms[0].xs);
    assert!(geoms[0].ys.windows(2).all(|w| w[0] < w[1]), "{:?}", geoms[0].ys);
}

#[test]
fn lattice_two_line_wrapped_prose_with_numbers_is_not_split() {
    let mut c = String::from("0.8 w\n");
    for x in [36.0, 200.0, 360.0, 520.0] {
        c += &format!("{x} 620 m {x} 745 l S\n");
    }
    c += "36 745 m 520 745 l S\n36 720 m 520 720 l S\n36 620 m 520 620 l S\n";
    text_at_size(&mut c, 10.0, 42.0, 730.0, "Item");
    text_at_size(&mut c, 10.0, 206.0, 730.0, "Notes");
    text_at_size(&mut c, 10.0, 366.0, 730.0, "Extra");
    for (y, a, b, d) in [
        (698.0, "Up 5% YoY", "Down 3% YoY", "Up 7% YoY"),
        (680.0, "10 - 20 units", "25 - 30 units", "40 - 50 units"),
    ] {
        text_at_size(&mut c, 10.0, 42.0, y, a);
        text_at_size(&mut c, 10.0, 206.0, y, b);
        text_at_size(&mut c, 10.0, 366.0, y, d);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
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
    assert_eq!(tables.len(), 1, "expected one lattice table: {tables:?}");
    assert_eq!(tables[0].len(), 2, "two wrapped prose lines must stay one row: {:?}", tables[0]);
    let joined = tables[0].iter().flatten().cloned().collect::<Vec<_>>().join(" ");
    assert!(joined.contains("Up 5% YoY") && joined.contains("10 - 20 units"), "{joined}");
    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "{geoms:?}");
    assert_eq!(geoms[0].ys.len(), 3, "header plus one prose row: {:?}", geoms[0].ys);
    assert_eq!(geoms[0].xs.len(), 4, "three columns: {:?}", geoms[0].xs);
}

#[test]
fn hybrid_two_line_header_with_numbers_and_years_stays_header() {
    let mut c = String::new();
    for y in [745.0, 710.0, 640.0] {
        c += &format!("30 {y} m 470 {y} l S\n");
    }
    text_at_size(&mut c, 10.0, 40.0, 733.0, "Item");
    text_right_size(&mut c, 10.0, 260.0, 733.0, "3 Months Ended");
    text_right_size(&mut c, 10.0, 360.0, 733.0, "3 Months Ended");
    text_right_size(&mut c, 10.0, 260.0, 718.0, "2024");
    text_right_size(&mut c, 10.0, 360.0, 718.0, "2023");
    for (y, label, a, b) in [
        (690.0, "Alpha", "10.50", "20.50"),
        (670.0, "Beta", "30.50", "40.50"),
        (650.0, "Gamma", "50.50", "60.50"),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        text_right_size(&mut c, 10.0, 260.0, y, a);
        text_right_size(&mut c, 10.0, 360.0, y, b);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let mut buf = Vec::new();
    let report = export(&doc, &[0], &Options::default(), None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    assert_eq!(report.tables.len(), 1, "expected one hybrid table:\n{md}");
    for want in [
        "| Item | 3 Months Ended 2024 | 3 Months Ended 2023 |",
        "| Alpha | 10.50 | 20.50 |",
        "| Beta | 30.50 | 40.50 |",
        "| Gamma | 50.50 | 60.50 |",
    ] {
        assert!(md.lines().any(|l| l.trim() == want), "missing `{want}`:\n{md}");
    }
}

/// A real bug's guard: a CV's dates, set at the right of each job's title, came out together after
/// the last job. A margin note beside wrapped text stays out of the sentence.
#[test]
fn dates_beside_a_title_stay_with_it_and_margin_notes_out_of_the_text() {
    let run_md = |tag: &str, c: &str| {
        let (doc, path) = open_temp(tag, &page_pdf(c));
        let mut buf = Vec::new();
        export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
        let _ = std::fs::remove_file(path);
        String::from_utf8(buf).unwrap()
    };
    let mut c = String::new();
    for (y, title, dates, did) in [
        (700.0, "Maths Teacher, Greenfield College", "2018 - 2024", "Taught maths to classes of 30 to 35 students aged 13 to 17 for six years."),
        (674.0, "Data Volunteer, Lagos Food Bank", "2023 - 2024", "Cleaned donation records and produced a monthly dashboard for the board."),
    ] {
        text_at_size(&mut c, 10.0, 60.0, y, title);
        text_at_size(&mut c, 10.0, 490.0, y, dates);
        text_at_size(&mut c, 10.0, 60.0, y - 13.0, did);
    }
    let md = run_md("job-dates", &c);
    assert!(md.contains("Greenfield College 2018 - 2024\n"), "{md}");
    assert!(md.contains("Lagos Food Bank 2023 - 2024\n"), "{md}");

    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 700.0, "The committee met to review the plan, and the chair then asked each region to");
    text_at_size(&mut c, 10.0, 60.0, 687.0, "go ahead, provided that the costs stay within the budget agreed last year in");
    text_at_size(&mut c, 10.0, 440.0, 687.0, "See page 4");
    text_at_size(&mut c, 10.0, 60.0, 674.0, "Tallinn and Lagos. The board will publish a short summary in the autumn.");
    let md = run_md("margin-note", &c);
    assert!(md.contains("last year in Tallinn and Lagos"), "{md}");
}

fn run_markdown(tag: &str, content: &str) -> String {
    let (doc, path) = open_temp(tag, &page_pdf(content));
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
    let _ = std::fs::remove_file(path);
    String::from_utf8(buf).unwrap()
}

#[test]
fn last_line_aside_joins_with_whole_block_and_all_or_none_rejects_trailing_column() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 700.0, "Globale Nummer:");
    text_at_size(&mut c, 10.0, 430.0, 700.0, "12345");
    text_at_size(&mut c, 10.0, 60.0, 687.0, "Name:");
    text_at_size(&mut c, 10.0, 330.0, 687.0, "Lieferant GmbH");
    let md = run_markdown("invoice-last-line", &c);
    assert!(md.contains("Globale Nummer: 12345"), "{md}");
    assert!(md.contains("Name: Lieferant GmbH"), "{md}");

    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 700.0, "Name:");
    text_at_size(&mut c, 10.0, 300.0, 700.0, "ACME");
    text_at_size(&mut c, 10.0, 60.0, 687.0, "City:");
    text_at_size(&mut c, 10.0, 420.0, 687.0, "Berlin");
    text_at_size(&mut c, 10.0, 420.0, 674.0, "Germany");
    let md = run_markdown("invoice-all-or-none", &c);
    assert!(!md.contains("Name: ACME"), "{md}");
    assert!(!md.contains("City: Berlin"), "{md}");
    assert!(md.contains("ACME") && md.contains("Germany"), "{md}");
}

/// A real bug's guard: with a place over the dates at the right, both came out after the last job.
/// Two addresses side by side stay apart.
#[test]
fn a_place_over_the_dates_stays_with_its_job_and_addresses_apart() {
    let mut c = String::new();
    // Set flush right by hand: Helvetica's widths at 10 pt.
    for (y, company, place, title, dates, did) in [
        (700.0, "Northwind", (505.6, "Tallinn"), "Engineer", (481.6, "2016 - 2020"), "Built the billing service and moved it to a new data centre in the spring."),
        (661.0, "Lucena Research", (470.5, "Lagos, Nigeria"), "Data Scientist", (427.7, "Summer 2012 and 2013"), "Tested trading strategies and wrote the reports for the board each month."),
    ] {
        text_at_size(&mut c, 10.0, 60.0, y, company);
        text_at_size(&mut c, 10.0, place.0, y, place.1);
        text_at_size(&mut c, 10.0, 60.0, y - 13.0, title);
        text_at_size(&mut c, 10.0, dates.0, y - 13.0, dates.1);
        text_at_size(&mut c, 10.0, 60.0, y - 26.0, did);
    }
    let md = run_markdown("place-over-dates", &c);
    for row in ["Northwind Tallinn", "Engineer 2016 - 2020", "Lucena Research Lagos, Nigeria", "Data Scientist Summer 2012 and 2013"] {
        assert!(md.contains(row), "missing `{row}`:\n{md}");
    }

    // In a list, the points under the job stay under it.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 700.0, "- Northwind");
    text_at_size(&mut c, 10.0, 505.6, 700.0, "Tallinn");
    text_at_size(&mut c, 10.0, 70.0, 687.0, "Engineer");
    text_at_size(&mut c, 10.0, 481.6, 687.0, "2016 - 2020");
    text_at_size(&mut c, 10.0, 80.0, 674.0, "- Built the billing service and moved it to a new data centre.");
    text_at_size(&mut c, 10.0, 80.0, 661.0, "- Led a team of four engineers through two audits.");
    let md = run_markdown("place-over-dates-list", &c);
    assert!(md.contains("- Northwind Tallinn Engineer 2016 - 2020\n  - Built") && md.contains("\n  - Led"), "{md}");

    let mut c = String::new();
    for (y, from, to) in [(700.0, "Northwind", "Harbour Freight"), (687.0, "Long Street 12, Tallinn 10115", "Marina Road 4, Lagos")] {
        text_at_size(&mut c, 10.0, 60.0, y, from);
        text_at_size(&mut c, 10.0, 330.0, y, to);
    }
    let md = run_markdown("two-addresses", &c);
    assert!(!md.contains("Northwind Harbour"), "{md}");
}

#[test]
fn preceding_wrapped_description_stays_one_paragraph_and_jobs_keep_dates() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 730.0, "Senior Data Analyst, Northwind Systems");
    text_at_size(&mut c, 10.0, 500.0, 730.0, "2020 - 2024");
    text_at_size(&mut c, 10.0, 60.0, 717.0, "Built forecasting models for regional sales and presented weekly results to the board.");
    text_at_size(&mut c, 10.0, 60.0, 704.0, "They also prepared weekly labs for new analysts.");
    text_at_size(&mut c, 10.0, 60.0, 691.0, "Research Assistant, Baltic Institute");
    text_at_size(&mut c, 10.0, 500.0, 691.0, "2017 - 2019");
    text_at_size(&mut c, 10.0, 60.0, 678.0, "Collected survey data and maintained the project database.");
    let md = run_markdown("wrapped-desc-dates", &c);
    assert!(md.contains("Northwind Systems 2020 - 2024\n"), "{md}");
    assert!(md.contains("Baltic Institute 2017 - 2019\n"), "{md}");
    assert!(md.contains("to the board. They also prepared weekly labs"), "{md}");
}

#[test]
fn heading_with_multi_token_percent_aside_keeps_heading_level() {
    let mut c = String::new();
    text_at_size(&mut c, 12.0, 50.0, 720.0, "1. Growth");
    text_at_size(&mut c, 10.0, 400.0, 720.0, "YoY 12%");
    text_at_size(&mut c, 10.0, 50.0, 705.0, "Revenue grew across every region during the quarter.");
    text_at_size(&mut c, 12.0, 50.0, 680.0, "2. Outlook");
    text_at_size(&mut c, 10.0, 50.0, 665.0, "Margins should hold steady through the coming year.");
    let md = run_markdown("heading-pct-aside", &c);
    assert!(md.lines().any(|l| l.starts_with('#') && l.contains("1. Growth YoY 12%")), "{md}");
    assert!(md.contains("## 1. Growth YoY 12%") || md.contains("# 1. Growth YoY 12%"), "{md}");
}

#[test]
fn asides_reject_unsafe_layouts_and_accept_slash_dates() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 700.0, "Alpha:");
    text_at_size(&mut c, 10.0, 60.0, 674.0, "Gamma:");
    text_at_size(&mut c, 10.0, 420.0, 700.0, "2020");
    text_at_size(&mut c, 10.0, 60.0, 687.0, "Beta:");
    let md = run_markdown("non-monotonic-stream", &c);
    assert!(!md.contains("Alpha: 2020"), "{md}");
    assert!(md.find("Alpha").unwrap() < md.find("Gamma").unwrap(), "{md}");

    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 700.0, "Label:");
    text_at_size(&mut c, 10.0, 220.0, 700.0, "Revenue increased steadily across every region during the quarter.");
    text_at_size(&mut c, 10.0, 40.0, 687.0, "Value:");
    let md = run_markdown("two-col-sentence", &c);
    assert!(!md.contains("Label: Revenue"), "{md}");
    assert!(md.contains("Revenue increased steadily"), "{md}");

    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 700.0, "Name:");
    text_at_size(&mut c, 10.0, 300.0, 700.0, "Section");
    text_at_size(&mut c, 10.0, 40.0, 687.0, "Date:");
    text_at_size(&mut c, 10.0, 300.0, 678.0, "Body line one stays in column two.");
    text_at_size(&mut c, 10.0, 300.0, 664.0, "Body line two stays in column two.");
    let md = run_markdown("two-col-heading", &c);
    assert!(!md.contains("Name: Section"), "{md}");
    assert!(md.contains("Body line one stays"), "{md}");

    let mut c = String::new();
    text_at_size(&mut c, 10.0, 40.0, 700.0, "Name:");
    text_at_size(&mut c, 48.0, 300.0, 700.0, "APPROVED");
    text_at_size(&mut c, 10.0, 40.0, 687.0, "Date:");
    let md = run_markdown("font-mismatch", &c);
    assert!(!md.contains("Name: APPROVED"), "{md}");

    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 700.0, "Analyst, Example Corp");
    text_at_size(&mut c, 10.0, 490.0, 700.0, "01/2024");
    text_at_size(&mut c, 10.0, 60.0, 687.0, "Led research projects and prepared quarterly reports for the board.");
    let md = run_markdown("slash-date", &c);
    assert!(md.contains("Example Corp 01/2024"), "{md}");

    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 700.0, "The project covered non-");
    text_at_size(&mut c, 10.0, 440.0, 700.0, "see note 3");
    text_at_size(&mut c, 10.0, 60.0, 687.0, "European countries and regions in detail.");
    let md = run_markdown("hyphen-aside", &c);
    assert!(!md.contains("non- see note 3"), "{md}");
    assert!(md.contains("see note 3"), "{md}");
    assert!(md.contains("European"), "{md}");
}

#[test]
fn joined_aside_keeps_wrapped_prose_and_rejected_marker_in_place() {
    // Wrapped prose before an unjoined bullet and an indented joined line stays one paragraph and
    // the bullet keeps its indented line; the nested bullet stays nested.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 730.0, "The regional team reviewed every contract in the");
    text_at_size(&mut c, 10.0, 60.0, 717.0, "Tallinn office prepared a summary for the board.");
    text_at_size(&mut c, 10.0, 60.0, 704.0, "- Northwind");
    text_at_size(&mut c, 10.0, 70.0, 691.0, "Engineer");
    text_at_size(&mut c, 10.0, 420.0, 691.0, "2016 - 2020");
    text_at_size(&mut c, 10.0, 80.0, 678.0, "- Built the billing service and moved it to a new data centre.");
    let md = run_markdown("prose-before-bullet-joined", &c);

    assert!(md.contains("every contract in the Tallinn office prepared a summary for the board"), "{md}");
    assert!(md.contains("- Northwind Engineer 2016 - 2020"), "{md}");
    assert!(md.contains("  - Built the billing service"), "{md}");

    // A rejected mid-paragraph numbered marker under wrapped prose stays prose when the line
    // below it joins its aside; it must not become an ordered list item.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 730.0, "We discussed item pricing and delivery with the");
    text_at_size(&mut c, 10.0, 60.0, 717.0, "Tallinn team across the quarter for the plan");
    text_at_size(&mut c, 10.0, 60.0, 704.0, "4. Summary");
    text_at_size(&mut c, 10.0, 70.0, 691.0, "Engineer");
    text_at_size(&mut c, 10.0, 420.0, 691.0, "2016 - 2020");
    text_at_size(&mut c, 10.0, 70.0, 678.0, "- Follow-up");
    let md = run_markdown("prose-before-rejected-marker-joined", &c);

    assert!(md.contains("We discussed item pricing and delivery with the Tallinn team across the quarter"), "{md}");
    assert!(md.contains("Engineer 2016 - 2020"), "{md}");
    assert!(!md.lines().any(|l| l.trim_start().starts_with("4. ")), "{md}");
}

#[test]
fn three_line_bullet_item_keeps_all_lines_and_nested_bullets() {
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 730.0, "- Northwind");
    text_at_size(&mut c, 10.0, 505.6, 730.0, "Tallinn");
    text_at_size(&mut c, 10.0, 70.0, 717.0, "Engineer");
    text_at_size(&mut c, 10.0, 481.6, 717.0, "2016 - 2020");
    text_at_size(&mut c, 10.0, 70.0, 704.0, "Platform team");
    text_at_size(&mut c, 10.0, 80.0, 691.0, "- Built the billing service and moved it to a new data centre.");
    text_at_size(&mut c, 10.0, 80.0, 678.0, "- Led a team of four engineers through two audits.");
    let md = run_markdown("three-line-bullet-dates", &c);

    assert!(md.contains("- Northwind Tallinn Engineer 2016 - 2020 Platform team"), "{md}");
    assert!(md.contains("  - Built the billing service"), "{md}");
    assert!(md.contains("  - Led a team of four engineers"), "{md}");
}

#[test]
fn matching_right_edge_column_heading_still_blocks_join() {
    // The right column below the heading is justified: all its lines share x0 and x1, and its x1
    // matches the heading's x1. The heading must still be treated as a column heading, not a job
    // aside.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 700.0, "Name:");
    text_at_size(&mut c, 10.0, 300.0, 700.0, "Col 1234");
    text_at_size(&mut c, 10.0, 60.0, 687.0, "Date:");
    text_at_size(&mut c, 10.0, 300.0, 678.0, "Col 5678");
    text_at_size(&mut c, 10.0, 300.0, 664.0, "Col 2468");
    let md = run_markdown("matching-right-edge-creates-column", &c);

    assert!(!md.contains("Name: Col 1234"), "{md}");
    assert!(md.contains("Col 5678") && md.contains("Col 2468"), "{md}");
}

#[test]
fn multi_line_columns_prose_and_addresses_stay_apart() {
    // A 3-line flush-right column is not joined row by row.
    let mut c = String::new();
    for (y, left, right) in [
        (730.0, "Location one:", "Region 1"),
        (717.0, "Location two:", "Region 2"),
        (704.0, "Location three:", "Region 3"),
    ] {
        text_at_size(&mut c, 10.0, 60.0, y, left);
        text_right_size(&mut c, 10.0, 520.0, y, right);
    }
    let md = run_markdown("three-line-column", &c);

    for l in ["Location one:", "Location two:", "Location three:"] {
        assert!(!md.contains(&format!("{l} Region")), "{md}");
    }

    // A 2-line justified right-hand prose column (both edges aligned, long lines) is not joined.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 700.0, "Department:");
    text_at_size(&mut c, 10.0, 300.0, 700.0, "Region 1 covers every area");
    text_at_size(&mut c, 10.0, 60.0, 687.0, "Office:");
    text_at_size(&mut c, 10.0, 300.0, 687.0, "Region 2 covers every area");
    let md = run_markdown("two-line-justified-prose", &c);

    assert!(!md.contains("Department: Region 1"), "{md}");
    assert!(!md.contains("Office: Region 2"), "{md}");

    // Two flush-right address blocks over a full-width letter greeting stay apart.
    let mut c = String::new();
    text_at_size(&mut c, 10.0, 60.0, 730.0, "Northwind");
    text_right_size(&mut c, 10.0, 540.0, 730.0, "Harbour Freight");
    text_at_size(&mut c, 10.0, 60.0, 717.0, "Long Street 12, Tallinn 10115");
    text_right_size(&mut c, 10.0, 540.0, 717.0, "Marina Road 4, Lagos");
    text_at_size(&mut c, 10.0, 60.0, 704.0, "Dear Hiring Manager, thank you for reviewing my application and portfolio.");
    let md = run_markdown("two-line-addresses-greeting", &c);

    assert!(!md.contains("Northwind Harbour"), "{md}");
    assert!(!md.contains("Long Street 12, Tallinn 10115 Marina"), "{md}");
    assert!(md.contains("Dear Hiring Manager, thank you for reviewing my application"), "{md}");
}

#[test]
fn page_numbers_with_two_years_are_still_rejected_while_year_ranges_join() {
    for (tag, aside, joined) in [
        ("page-year-range", "Page 2012 of 2013", false),
        ("seite-year-range", "Seite 1998 von 2005", false),
        ("bare-year-range", "2012 of 2013", false),
        ("summer-year-range", "Summer 2012 and 2013", true),
    ] {
        let mut c = String::new();
        text_at_size(&mut c, 10.0, 60.0, 700.0, "Analyst, Example Corp");
        text_at_size(&mut c, 10.0, 430.0, 700.0, aside);
        text_at_size(&mut c, 10.0, 60.0, 687.0, "Led research projects and prepared quarterly reports for the board.");
        let md = run_markdown(tag, &c);

        let joined_text = format!("Example Corp {aside}");
        assert_eq!(md.contains(&joined_text), joined, "{aside}: {md}");
        assert!(md.contains(aside), "{aside} lost: {md}");
    }
}

/// Spans on a table grid: every one inside the grid, none covering the same cell twice.
fn assert_disjoint_spans(rows: usize, cols: usize, spans: &[CellSpan]) {
    let mut occupied = vec![false; rows * cols];
    for s in spans {
        assert!(s.rows > 0 && s.cols > 0, "degenerate span {s:?}");
        assert!(s.row + s.rows <= rows && s.col + s.cols <= cols, "span {s:?} outside {rows}x{cols}");
        for r in s.row..s.row + s.rows {
            for c in s.col..s.col + s.cols {
                let k = r * cols + c;
                assert!(!occupied[k], "span {s:?} overlaps cell ({r}, {c})");
                occupied[k] = true;
            }
        }
    }
}

#[test]
fn grouped_header_spans_are_disjoint_and_both_headings_survive() {
    // A hybrid table whose group row has two adjacent phrases over two columns each; the second
    // phrase could expand left into the first phrase's cleared tail and overlap its span.
    let mut c = String::from("0.8 w\n30 730 m 650 730 l S\n30 560 m 650 560 l S\n");
    for (x, head) in [(40.0, "Item"), (160.0, "A"), (260.0, "B"), (360.0, "C"), (460.0, "D"), (560.0, "E")] {
        text_at_size(&mut c, 10.0, x, 712.0, head);
    }
    for (y, label, vals) in [
        (685.0, "Alpha", ["10", "20", "30", "40", "50"]),
        (665.0, "Beta", ["11", "21", "31", "41", "51"]),
        (645.0, "Gamma", ["12", "22", "32", "42", "52"]),
    ] {
        text_at_size(&mut c, 10.0, 40.0, y, label);
        for (k, v) in vals.iter().enumerate() {
            text_at_size(&mut c, 10.0, 160.0 + 100.0 * k as f32, y, v);
        }
    }
    // Group One spans columns A..B, Group Two columns C..D, leaving E empty so the second phrase
    // also widens right and keeps its centre.
    text_at_size(&mut c, 10.0, 190.0, 625.0, "Group");
    text_at_size(&mut c, 10.0, 219.8, 625.0, "One");
    text_at_size(&mut c, 10.0, 390.0, 625.0, "Group");
    text_at_size(&mut c, 10.0, 419.8, 625.0, "Two");
    text_at_size(&mut c, 10.0, 40.0, 605.0, "Delta");
    for (k, v) in ["13", "23", "33", "43", "53"].iter().enumerate() {
        text_at_size(&mut c, 10.0, 160.0 + 100.0 * k as f32, 605.0, v);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();

    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert_eq!(geoms.len(), 1, "expected one hybrid table: {geoms:?}");
    assert_eq!(geoms[0].xs.len(), 7, "six columns expected: {:?}", geoms[0].xs);
    assert_disjoint_spans(geoms[0].ys.len() - 1, geoms[0].xs.len() - 1, &geoms[0].spans);

    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let tables: Vec<_> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, spans, .. } => Some((rows, spans)),
            _ => None,
        })
        .collect();
    assert_eq!(tables.len(), 1, "expected one table: {tables:?}");
    let (rows, spans) = tables[0];
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    assert_disjoint_spans(rows.len(), cols, spans);
    let cells: Vec<String> = table_cells(rows, spans).cells.into_iter().map(|c| c.text).collect();
    assert!(cells.iter().any(|t| t == "Group One"), "group heading One lost: {cells:?}");
    assert!(cells.iter().any(|t| t == "Group Two"), "group heading Two lost: {cells:?}");

    for mode in [Tables::Auto, Tables::Stream] {
        let opts = Options { format: Format::Markdown, tables: mode, ..Default::default() };
        let mut buf = Vec::new();
        export(&doc, &[0], &opts, None, &cancel, &mut buf).unwrap();
        let md = String::from_utf8(buf).unwrap();
        assert!(md.contains("Group One") && md.contains("Group Two"), "{mode:?} lost a group heading:\n{md}");
    }

    #[cfg(feature = "docx")]
    {
        let opts = Options { format: Format::Docx, ..Default::default() };
        let mut bytes = Vec::new();
        export(&doc, &[0], &opts, None, &cancel, &mut bytes).unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let xml = std::io::read_to_string(zip.by_name("word/document.xml").unwrap()).unwrap();
        assert!(xml.contains("Group One"), "docx lost Group One: {xml}");
        assert!(xml.contains("Group Two"), "docx lost Group Two: {xml}");
    }

    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
        let mut xlsx = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
        assert_eq!(report.tables.len(), 1, "xlsx should emit one table: {report:?}");
        let (_, strings) = xlsx_parts(&xlsx);
        assert!(strings.contains("Group One") && strings.contains("Group Two"), "xlsx lost a group heading: {strings}");
    }
}

#[test]
fn hybrid_unlabeled_subtotals_stay_separate_rows() {
    // A header ruled off above an unruled body: an unlabeled line of numbers below a row whose
    // same columns already hold numbers is a subtotal row, not a wrapped continuation.
    let mut c = String::from("0.8 w\n30 725 m 530 725 l S\n30 705 m 530 705 l S\n");
    for (x, head) in [(40.0, "Item"), (180.0, "Note"), (340.0, "2024"), (440.0, "2023")] {
        text_at_size(&mut c, 10.0, x, 712.0, head);
    }
    for (y, cells) in [
        (690.0, ["Held for sale", "", "-", "190"]),
        (672.0, ["", "", "245.231", "239.644"]),
        (654.0, ["Deferred tax", "19", "16.581", "14.251"]),
        (636.0, ["", "", "387.674", "361.005"]),
        (618.0, ["Balance total", "", "632.905", "600.649"]),
    ] {
        for (k, value) in cells.iter().enumerate() {
            if !value.is_empty() {
                let x = [40.0, 180.0, 340.0, 440.0][k];
                text_at_size(&mut c, 10.0, x, y, value);
            }
        }
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();

    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let tables: Vec<_> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, .. } => Some(rows),
            _ => None,
        })
        .collect();
    assert_eq!(tables.len(), 1, "expected one hybrid table: {tables:?}");
    let rows: Vec<Vec<&str>> = tables[0].iter().map(|r| r.iter().map(String::as_str).collect()).collect();
    let expected: Vec<Vec<&str>> = vec![
        vec!["Item", "Note", "2024", "2023"],
        vec!["Held for sale", "", "-", "190"],
        vec!["", "", "245.231", "239.644"],
        vec!["Deferred tax", "19", "16.581", "14.251"],
        vec!["", "", "387.674", "361.005"],
        vec!["Balance total", "", "632.905", "600.649"],
    ];
    assert_eq!(rows, expected, "unlabeled subtotal rows were merged into the rows above them");

    let opts = Options { format: Format::Markdown, ..Default::default() };
    let mut buf = Vec::new();
    export(&doc, &[0], &opts, None, &cancel, &mut buf).unwrap();
    let md = String::from_utf8(buf).unwrap();
    for want in [
        "| Held for sale |  | - | 190 |",
        "|  |  | 245.231 | 239.644 |",
        "| Deferred tax | 19 | 16.581 | 14.251 |",
        "|  |  | 387.674 | 361.005 |",
    ] {
        assert!(md.lines().any(|l| l.trim() == want), "missing `{want}` in markdown:\n{md}");
    }

    #[cfg(feature = "docx")]
    {
        let opts = Options { format: Format::Docx, ..Default::default() };
        let mut bytes = Vec::new();
        export(&doc, &[0], &opts, None, &cancel, &mut bytes).unwrap();
        let mut zip = zip::ZipArchive::new(std::io::Cursor::new(bytes)).unwrap();
        let xml = std::io::read_to_string(zip.by_name("word/document.xml").unwrap()).unwrap();
        assert_eq!(xml.matches("</w:tr>").count(), expected.len(), "docx row count differs: {xml}");
        assert!(xml.contains("245.231") && xml.contains("239.644") && xml.contains("387.674") && xml.contains("361.005"), "docx lost a subtotal: {xml}");
        assert!(!xml.contains("190 239.644") && !xml.contains("- 245.231"), "docx merged a subtotal into the row above: {xml}");
    }

    #[cfg(feature = "xlsx")]
    {
        let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
        let mut xlsx = Vec::new();
        let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
        assert_eq!(report.tables.len(), 1, "xlsx should emit one table: {report:?}");
        let (sheet, _) = xlsx_parts(&xlsx);
        assert!(sheet.contains("dimension ref=\"A1:D6\""), "expected A1:D6: {sheet}");
        for num in ["<v>190</v>", "<v>245231</v>", "<v>239644</v>", "<v>16581</v>", "<v>14251</v>", "<v>387674</v>", "<v>361005</v>"] {
            assert!(sheet.contains(num), "xlsx missing numeric cell `{num}`: {sheet}");
        }
        assert!(!sheet.contains("<v>-245.231</v>") && !sheet.contains("<v>190239.644</v>"), "xlsx merged a subtotal into the row above: {sheet}");
    }
}

/// The Markdown of a recognised page whose lines are at `(x, y)`, 5 pt a character, its right side
/// `tilt` higher a point across.
fn scan_markdown(tag: &str, tilt: f32, lines: &[(f32, f32, &str)]) -> String {
    let (doc, path) = open_temp(tag, &page_pdf(""));
    let lines = lines
        .iter()
        .map(|&(x, y, text)| {
            let mut at = x;
            let words = text
                .split(' ')
                .map(|w| {
                    let (x0, wide) = (at, 5.0 * w.len() as f32);
                    at += wide + 5.0;
                    let top = y - tilt * x0;
                    OcrWord { text: w.into(), quad: Quad::from_rect(Rect::new(x0, top, x0 + wide, top + 10.0)), confidence: 1.0 }
                })
                .collect();
            OcrLine { words, ..Default::default() }
        })
        .collect();
    doc.set_ocr(0, OcrPage { lines, engine: "test".into(), ..Default::default() }).unwrap();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
    let _ = std::fs::remove_file(path);
    String::from_utf8(buf).unwrap()
}

fn scan_ocr_markdown(tag: &str, lines: Vec<OcrLine>) -> String {
    let (doc, path) = open_temp(tag, &page_pdf(""));
    doc.set_ocr(0, OcrPage { lines, engine: "test".into(), ..Default::default() }).unwrap();
    let mut buf = Vec::new();
    export(&doc, &[0], &Options::default(), None, &CancelToken::new(), &mut buf).unwrap();
    let _ = std::fs::remove_file(path);
    String::from_utf8(buf).unwrap()
}

/// A real bug's guard: a scan's dates, read with their jobs, were moved after the last job, more so
/// when the scan was a little crooked: one row's two ends weren't at one height.
#[test]
fn a_scans_rows_stay_as_they_were_read() {
    let did = "Taught maths to classes of thirty students for six years and wrote the reports for the board";
    for tilt in [0.0, 0.0175] {
        let md = scan_markdown(
            "scan-rows",
            tilt,
            &[
                (60.0, 100.0, "Northwind"),
                (500.0, 100.0, "Tallinn"),
                (60.0, 112.0, "Engineer"),
                (480.0, 112.0, "2016 - 2020"),
                (60.0, 124.0, did),
                (60.0, 136.0, "Teacher, Greenfield"),
                (480.0, 136.0, "2012 - 2016"),
                (60.0, 148.0, did),
            ],
        );
        assert_eq!(md.trim(), format!("Northwind Tallinn\n\nEngineer 2016 - 2020\n\n{did}\n\nTeacher, Greenfield 2012 - 2016\n\n{did}"), "tilt {tilt}");
        // A row is a paragraph of its own, after a line as long too.
        let md = scan_markdown(
            "scan-paragraphs",
            tilt,
            &[(60.0, 100.0, did), (60.0, 112.0, "Data Volunteer, Lagos Food Bank and Kitchen"), (480.0, 112.0, "2012"), (60.0, 124.0, did), (60.0, 136.0, "and for the press.")],
        );
        assert_eq!(md.trim(), format!("{did}\n\nData Volunteer, Lagos Food Bank and Kitchen 2012\n\n{did} and for the press."), "tilt {tilt}");
        // The end of one address and the top of the next are no row.
        let md = scan_markdown(
            "scan-addresses",
            tilt,
            &[(60.0, 100.0, "Northwind Ltd"), (60.0, 112.0, "Long Street 12"), (60.0, 124.0, "10115 Tallinn"), (330.0, 124.0, "Harbour Bank"), (330.0, 136.0, "Marina Road 4"), (330.0, 148.0, "Lagos")],
        );
        assert!(md.contains("10115 Tallinn\n") && md.contains("Harbour Bank Marina"), "tilt {tilt}: {md}");
    }

    // A raised footnote mark beside a wide line (its chars appended after the line's) leaves rows joined.
    let md = scan_markdown(
        "scan-footnote",
        0.0,
        &[
            (55.0, 98.0, "1"),
            (60.0, 100.0, did),
            (60.0, 112.0, "Analyst"),
            (480.0, 112.0, "2017 - 2021"),
            (60.0, 124.0, "Engineer"),
            (480.0, 124.0, "2018 - 2022"),
        ],
    );
    assert!(md.contains("Analyst 2017 - 2021"), "{md}");
    assert!(md.contains("Engineer 2018 - 2022"), "{md}");

    // A steep diagonal watermark does not skew the tilt or join unrelated lines at different heights.
    let flat = |x: f32, y: f32, text: &str| {
        let mut at = x;
        let words = text
            .split(' ')
            .map(|w| {
                let (x0, wide) = (at, 5.0 * w.len() as f32);
                at += wide + 5.0;
                OcrWord { text: w.into(), quad: Quad::from_rect(Rect::new(x0, y, x0 + wide, y + 10.0)), confidence: 1.0 }
            })
            .collect();
        OcrLine { words, ..Default::default() }
    };
    let watermark = OcrLine {
        words: "WATERMARK"
            .chars()
            .enumerate()
            .map(|(k, c)| {
                let (x, y) = (180.0 + 20.0 * k as f32, 300.0 + 10.0 * k as f32);
                OcrWord { text: c.to_string(), quad: Quad::from_rect(Rect::new(x, y, x + 5.0, y + 10.0)), confidence: 1.0 }
            })
            .collect(),
        ..Default::default()
    };
    let md = scan_ocr_markdown(
        "scan-watermark",
        vec![
            watermark,
            flat(60.0, 100.0, "Engineer"),
            flat(480.0, 100.0, "2016 - 2020"),
            flat(60.0, 112.0, "Analyst"),
            flat(480.0, 112.0, "2017 - 2021"),
            flat(60.0, 500.0, "Left note here"),
            flat(257.0, 600.0, "Right note here"),
        ],
    );
    assert!(md.contains("Engineer 2016 - 2020"), "{md}");
    assert!(md.contains("Analyst 2017 - 2021"), "{md}");
    assert!(md.contains("Left note here") && md.contains("Right note here"), "{md}");
    assert!(!md.contains("Left note here Right note here"), "{md}");
}

#[cfg(feature = "xlsx")]
type SheetCells = std::collections::BTreeMap<(u32, String), (bool, String)>;

#[cfg(feature = "xlsx")]
fn xlsx_sheet_cells(xlsx: &[u8], sheet_idx: usize) -> (String, Vec<String>, SheetCells) {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(xlsx)).expect("xlsx zip");
    let mut read = |name: &str| {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut zip.by_name(name).unwrap_or_else(|_| panic!("missing {name}")), &mut s).unwrap();
        s
    };
    let sheet = read(&format!("xl/worksheets/sheet{sheet_idx}.xml"));
    let strings_xml = read("xl/sharedStrings.xml");
    let mut strings = Vec::new();
    for si in strings_xml.split("<si>").skip(1) {
        let body = si.split("</si>").next().unwrap_or("");
        let mut text = String::new();
        for part in body.split("<t").skip(1) {
            if let Some(gt) = part.find('>') {
                let rest = &part[gt + 1..];
                if let Some(end) = rest.find("</t>") {
                    text.push_str(&rest[..end]);
                }
            }
        }
        strings.push(text);
    }
    let mut cells = std::collections::BTreeMap::new();
    for seg in sheet.split("<c r=\"").skip(1) {
        let Some(end_ref) = seg.find('"') else { continue };
        let cell_ref = &seg[..end_ref];
        let col: String = cell_ref.chars().take_while(|c| c.is_ascii_alphabetic()).collect();
        let row: u32 = cell_ref[col.len()..].parse().unwrap_or(0);
        let Some(open_end) = seg.find('>') else { continue };
        let open = &seg[..open_end];
        let is_string = open.contains(" t=\"s\"");
        if open.ends_with('/') {
            continue;
        }
        let body = &seg[open_end + 1..];
        let Some(close) = body.find("</c>") else { continue };
        let inner = &body[..close];
        if let Some(v_start) = inner.find("<v>")
            && let Some(v_end) = inner[v_start + 3..].find("</v>")
        {
            let raw = &inner[v_start + 3..v_start + 3 + v_end];
            let val = if is_string {
                raw.parse::<usize>().ok().and_then(|i| strings.get(i)).cloned().unwrap_or_default()
            } else {
                raw.to_string()
            };
            cells.insert((row, col), (is_string, val));
        }
    }
    (sheet, strings, cells)
}

#[test]
fn headerless_numeric_tables_across_lattice_hybrid_and_stream_keep_row0_numeric() {
    let data = [
        ["Opening balance", "329", "364", "240"],
        ["Additions", "132", "141", "54"],
        ["Remeasurement", "-36", "-23", "90"],
        ["Closing balance", "425", "482", "384"],
    ];
    let xs = [40.0_f32, 230.0, 320.0, 410.0, 500.0];
    let ys = [720.0_f32, 698.0, 676.0, 654.0, 632.0];

    let make_pdf = |draw_h: bool, draw_v: bool| {
        let mut c = String::new();
        if draw_h {
            for &y in &ys {
                c += &format!("{} {} m {} {} l S\n", xs[0], y, xs[4], y);
            }
        }
        if draw_v {
            for &x in &xs {
                c += &format!("{x} {} m {x} {} l S\n", ys[4], ys[0]);
            }
        }
        for (ri, row) in data.iter().enumerate() {
            let y = ys[ri] - 15.0;
            text_at_size(&mut c, 10.0, xs[0] + 6.0, y, row[0]);
            for ci in 1..4 {
                text_right_size(&mut c, 10.0, xs[ci + 1] - 8.0, y, row[ci]);
            }
        }
        page_pdf(&c)
    };

    let cancel = CancelToken::new();
    for (label, draw_h, draw_v, want_method) in [
        ("lattice", true, true, TableMethod::Lattice),
        ("hybrid", true, false, TableMethod::Hybrid),
        ("stream", false, false, TableMethod::Stream),
    ] {
        let doc = Document::from_bytes(make_pdf(draw_h, draw_v), None).unwrap();
        let pass = Pass::sample(&doc, &cancel).unwrap();
        let f = flow(&doc, &[0], &pass, &cancel).unwrap();
        let tables: Vec<(usize, TableMethod, &Vec<Vec<String>>)> = f
            .blocks
            .iter()
            .filter_map(|b| match &b.block {
                Block::Table { rows, header_rows, method, .. } => Some((*header_rows, *method, rows)),
                _ => None,
            })
            .collect();
        assert_eq!(tables.len(), 1, "{label}: expected 1 table, got {tables:?}");
        assert_eq!(tables[0].0, 0, "{label}: headerless numeric table must report header_rows == 0");
        assert_eq!(tables[0].1, want_method, "{label}: unexpected method");
        assert_eq!(tables[0].2.len(), 4, "{label}: all 4 rows preserved");

        // JSON reports header_rows: 0.
        #[cfg(feature = "json")]
        {
            let jv = f.to_json();
            let j_tables: Vec<&serde_json::Value> = jv["blocks"]
                .as_array()
                .unwrap()
                .iter()
                .filter(|b| b["kind"] == "table")
                .collect();
            assert_eq!(j_tables.len(), 1, "{label}: json table count");
            assert_eq!(j_tables[0]["header_rows"], 0, "{label}: json header_rows must be 0: {jv}");
        }

        // Markdown stays valid GFM and keeps row 0 intact.
        let mut md_buf = Vec::new();
        export(&doc, &[0], &Options { format: Format::Markdown, ..Default::default() }, None, &cancel, &mut md_buf).unwrap();
        let md = String::from_utf8(md_buf).unwrap();
        assert!(md.contains("| Opening balance | 329 | 364 | 240 |"), "{label}: markdown dropped row 0:\n{md}");
        assert!(md.contains("| --- | --- | --- | --- |"), "{label}: markdown missing GFM separator:\n{md}");

        // HTML copy uses <td> (not <th>) for headerless row 0.
        let mut copy = reader_export::Copy::default();
        reader_export::copy_pages(&doc, 0..1, &pass, &cancel, &mut copy).unwrap();
        let (_, html) = copy.finish_with_html();
        assert!(html.contains("<td>Opening balance</td>"), "{label}: html copy should use <td> for row 0: {html}");
        assert!(!html.contains("<th>"), "{label}: html copy must not emit <th> when header_rows == 0: {html}");

        // DOCX does not mark row 0 as a repeating header row.
        #[cfg(feature = "docx")]
        {
            let mut docx_buf = Vec::new();
            export(&doc, &[0], &Options { format: Format::Docx, ..Default::default() }, None, &cancel, &mut docx_buf).unwrap();
            let mut docx_zip = zip::ZipArchive::new(std::io::Cursor::new(&docx_buf)).unwrap();
            let mut doc_xml = String::new();
            std::io::Read::read_to_string(&mut docx_zip.by_name("word/document.xml").unwrap(), &mut doc_xml).unwrap();
            assert!(!doc_xml.contains("<w:tblHeader/>"), "{label}: docx must not emit tblHeader when header_rows == 0");
            assert!(doc_xml.contains("w:firstRow=\"0\""), "{label}: docx must set w:firstRow=\"0\" when header_rows == 0");
        }

        // XLSX stores row 0 amounts as numeric values, reconciles SUM(row 1..=3) == row 4, and
        // does not freeze or autofilter row 1 as a header.
        #[cfg(feature = "xlsx")]
        {
            let mut xlsx_buf = Vec::new();
            export(&doc, &[0], &Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() }, None, &cancel, &mut xlsx_buf).unwrap();
            let (sheet, _, cells) = xlsx_sheet_cells(&xlsx_buf, 1);
            assert!(!sheet.contains("state=\"frozen\""), "{label}: xlsx must not freeze row 1 when header_rows == 0: {sheet}");
            assert!(!sheet.contains("<autoFilter"), "{label}: xlsx must not autofilter row 1 when header_rows == 0: {sheet}");
            for col in ["B", "C", "D"] {
                let (is_str, ref val) = cells[&(1, col.to_string())];
                assert!(!is_str, "{label}: cell {col}1 opening balance stored as text instead of number: {val:?}");
                let sum: f64 = (1..=3)
                    .map(|r| {
                        let (s, v) = &cells[&(r, col.to_string())];
                        assert!(!s, "{label}: cell {col}{r} must be numeric");
                        v.parse::<f64>().unwrap()
                    })
                    .sum();
                let (close_str, ref close_val) = cells[&(4, col.to_string())];
                assert!(!close_str, "{label}: closing cell {col}4 must be numeric");
                let closing: f64 = close_val.parse().unwrap();
                assert!((sum - closing).abs() < 1e-6, "{label}: col {col} sum {sum} != closing {closing}");
            }
        }
    }
}

#[test]
fn rollforward_multi_tier_ruled_headers_stay_attached_and_reconcile() {
    let mut c = String::new();
    let rule = |out: &mut String, y: f32| {
        *out += &format!("40 {y:.2} m 560 {y:.2} l S\n");
    };
    let col_right = [245.0_f32, 305.0, 365.0, 425.0, 485.0, 545.0];

    // Table 1: title above top rule, 3-tier ruled header, 12pt empty spacer row, 5 data rows.
    text_at_size(&mut c, 8.0, 44.0, 748.0, "Allowance rollforward schedule");
    rule(&mut c, 744.0);
    text_right_size(&mut c, 7.5, col_right[1], 734.0, "Stage 1");
    text_right_size(&mut c, 7.5, col_right[3], 734.0, "Stage 2");
    text_right_size(&mut c, 7.5, col_right[5], 734.0, "Total");
    rule(&mut c, 730.0);
    for (x, yr) in col_right.iter().zip(["2024", "2023", "2024", "2023", "2024", "2023"]) {
        text_right_size(&mut c, 7.5, *x, 720.0, yr);
    }
    rule(&mut c, 718.0);
    text_at_size(&mut c, 7.5, 44.0, 708.0, "In millions");
    rule(&mut c, 706.0);
    // 12pt empty spacer row between 706.0 and 694.0.
    rule(&mut c, 694.0);
    let t1_rows = [
        ("Opening balance", ["329", "364", "240", "170", "569", "534"]),
        ("Additions", ["132", "141", "54", "48", "186", "189"]),
        ("Remeasurement", ["-36", "-23", "90", "115", "54", "92"]),
        ("Reversals", ["-128", "-153", "-140", "-93", "-268", "-246"]),
        ("Closing balance", ["297", "329", "244", "240", "541", "569"]),
    ];
    let mut y = 694.0;
    for (label, vals) in t1_rows {
        text_at_size(&mut c, 7.5, 44.0, y - 10.0, label);
        for (x, v) in col_right.iter().zip(vals) {
            text_right_size(&mut c, 7.5, *x, y - 10.0, v);
        }
        y -= 12.0;
        rule(&mut c, y);
    }

    // 20pt whitespace gap below Table 1's bottom rule (634.0), then title flush above Table 2's
    // top rule (604.0).
    text_at_size(&mut c, 8.0, 44.0, 606.0, "Gross exposure breakdown");
    rule(&mut c, 604.0);
    text_right_size(&mut c, 7.5, col_right[1], 594.0, "Stage 1");
    text_right_size(&mut c, 7.5, col_right[3], 594.0, "Stage 2");
    text_right_size(&mut c, 7.5, col_right[5], 594.0, "Total");
    rule(&mut c, 590.0);
    for (x, yr) in col_right.iter().zip(["2024", "2023", "2024", "2023", "2024", "2023"]) {
        text_right_size(&mut c, 7.5, *x, 580.0, yr);
    }
    rule(&mut c, 578.0);
    text_at_size(&mut c, 7.5, 44.0, 568.0, "In millions");
    rule(&mut c, 566.0);
    // 12pt empty spacer row between 566.0 and 554.0.
    rule(&mut c, 554.0);
    let t2_rows: [(&str, [&str; 6]); 5] = [
        ("Gross carrying amount", ["78,997", "81,687", "8,569", "7,109", "87,566", "88,796"]),
        ("Breakdown", ["", "", "", "", "", ""]),
        ("Current", ["78,377", "80,879", "6,596", "5,442", "84,973", "86,321"]),
        ("Past due 1 to 30 days", ["612", "806", "1,003", "658", "1,615", "1,464"]),
        ("Past due over 30 days", ["8", "2", "970", "1,009", "978", "1,011"]),
    ];
    let mut y2 = 554.0;
    for (label, vals) in t2_rows {
        text_at_size(&mut c, 7.5, 44.0, y2 - 10.0, label);
        for (x, v) in col_right.iter().zip(vals) {
            if !v.is_empty() {
                text_right_size(&mut c, 7.5, *x, y2 - 10.0, v);
            }
        }
        y2 -= 12.0;
        rule(&mut c, y2);
    }

    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let tables: Vec<(usize, &Vec<Vec<String>>)> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, header_rows, .. } => Some((*header_rows, rows)),
            _ => None,
        })
        .collect();
    assert_eq!(tables.len(), 2, "expected 2 unified tables, got {}: {tables:?}", tables.len());
    assert_eq!(tables[0].0, 1, "table 1 should have 1 unified header row");
    assert_eq!(tables[1].0, 1, "table 2 should have 1 unified header row");
    assert_eq!(tables[0].1.len(), 6, "table 1: 1 header + 5 data rows: {:?}", tables[0].1);
    assert_eq!(tables[1].1.len(), 6, "table 2: 1 header + 5 data rows: {:?}", tables[1].1);
    assert_eq!(tables[0].1[1][0], "Opening balance");
    assert_eq!(tables[1].1[1][0], "Gross carrying amount");

    let paras: Vec<String> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Para(s) | Block::Heading { text: s, .. } => Some(plain(s)),
            _ => None,
        })
        .collect();
    assert!(paras.iter().any(|p| p.contains("Allowance rollforward schedule")), "missing title 1: {paras:?}");
    assert!(paras.iter().any(|p| p.contains("Gross exposure breakdown")), "missing title 2 outside tables: {paras:?}");

    #[cfg(feature = "xlsx")]
    {
        let mut xlsx_buf = Vec::new();
        let report = export(&doc, &[0], &Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() }, None, &cancel, &mut xlsx_buf).unwrap();
        assert_eq!(report.tables.len(), 2);

        let (_, _, s1) = xlsx_sheet_cells(&xlsx_buf, 1);
        for col in ["B", "C", "D", "E", "F", "G"] {
            let (is_str, _) = &s1[&(2, col.to_string())];
            assert!(!is_str, "sheet 1 {col}2 opening balance must be numeric");
            let sum: f64 = (2..=5).map(|r| s1[&(r, col.to_string())].1.parse::<f64>().unwrap()).sum();
            let close: f64 = s1[&(6, col.to_string())].1.parse().unwrap();
            assert!((sum - close).abs() < 1e-6, "sheet 1 col {col}: sum {sum} != close {close}");
        }

        let (_, _, s2) = xlsx_sheet_cells(&xlsx_buf, 2);
        for col in ["B", "C", "D", "E", "F", "G"] {
            let (is_str, _) = &s2[&(2, col.to_string())];
            assert!(!is_str, "sheet 2 {col}2 gross amount must be numeric");
            let gross: f64 = s2[&(2, col.to_string())].1.parse().unwrap();
            let sum: f64 = (4..=6).map(|r| s2[&(r, col.to_string())].1.parse::<f64>().unwrap()).sum();
            assert!((sum - gross).abs() < 1e-6, "sheet 2 col {col}: sum {sum} != gross {gross}");
        }
    }
}

#[test]
fn numeric_like_column_headers_stay_headers() {
    type HeaderCase = (&'static str, [&'static str; 4], [[&'static str; 4]; 3]);
    let cases: [HeaderCase; 4] = [
        (
            "years",
            ["Metric", "2024", "2023", "2022"],
            [["Revenue", "120", "145", "110"], ["Cost", "80", "95", "70"], ["Profit", "40", "50", "40"]],
        ),
        (
            "paren-numbered",
            ["Variable", "(1)", "(2)", "(3)"],
            [["Intercept", "1.25", "1.40", "1.55"], ["Slope", "0.42", "0.38", "0.35"], ["R2", "0.81", "0.84", "0.87"]],
        ),
        (
            "plain-numbered",
            ["Metric", "1", "2", "3"],
            [["Alpha", "120", "145", "110"], ["Beta", "80", "95", "70"], ["Gamma", "40", "50", "40"]],
        ),
        (
            "percent-thresholds",
            ["Model", "50%", "90%", "99%"],
            [["Small", "1.2", "4.5", "9.1"], ["Medium", "2.4", "6.8", "14.2"], ["Large", "5.1", "11.3", "24.6"]],
        ),
    ];

    let xs = [40.0_f32, 220.0, 310.0, 400.0, 490.0];
    let ys = [720.0_f32, 698.0, 676.0, 654.0, 632.0];
    let cancel = CancelToken::new();

    for (name, head, body) in cases {
        for (style, draw_h, draw_v) in [("lattice", true, true), ("hybrid", true, false), ("stream", false, false)] {
            let mut c = String::new();
            if draw_h {
                for &y in &ys {
                    c += &format!("{} {} m {} {} l S\n", xs[0], y, xs[4], y);
                }
            }
            if draw_v {
                for &x in &xs {
                    c += &format!("{x} {} m {x} {} l S\n", ys[4], ys[0]);
                }
            }
            for (ri, row) in std::iter::once(&head).chain(body.iter()).enumerate() {
                let y = ys[ri] - 15.0;
                text_at_size(&mut c, 10.0, xs[0] + 6.0, y, row[0]);
                for ci in 1..4 {
                    text_right_size(&mut c, 10.0, xs[ci + 1] - 8.0, y, row[ci]);
                }
            }
            let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
            let pass = Pass::sample(&doc, &cancel).unwrap();
            let f = flow(&doc, &[0], &pass, &cancel).unwrap();
            let tables: Vec<usize> = f
                .blocks
                .iter()
                .filter_map(|b| match &b.block {
                    Block::Table { header_rows, .. } => Some(*header_rows),
                    _ => None,
                })
                .collect();
            assert_eq!(tables, vec![1], "{name}/{style}: expected header_rows == 1, got {tables:?}");
        }
    }
}

#[test]
fn headerless_two_column_total_ruled_and_edge_headers() {
    let cancel = CancelToken::new();

    // 1. Two-column headerless hybrid table with 3 horizontal rules (including a subtotal/total
    // rule after row 2): must stay header_rows == 0 and keep all 3 rows separate.
    let mut c = String::new();
    for y in [720.0_f32, 676.0, 654.0] {
        c += &format!("40 {y} m 340 {y} l S\n");
    }
    for (y, label, val) in [(704.0, "Opening", "329"), (684.0, "Additions", "132"), (662.0, "Closing", "461")] {
        text_at_size(&mut c, 10.0, 46.0, y, label);
        text_right_size(&mut c, 10.0, 330.0, y, val);
    }
    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let tables: Vec<(usize, &Vec<Vec<String>>)> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { header_rows, rows, .. } => Some((*header_rows, rows)),
            _ => None,
        })
        .collect();
    assert_eq!(tables.len(), 1, "expected 1 table: {tables:?}");
    assert_eq!(tables[0].0, 0, "2-column headerless total-ruled table must report header_rows == 0");
    assert_eq!(tables[0].1.len(), 3, "must not collapse opening rows into a header: {:?}", tables[0].1);

    // 2. Percent-threshold header with a dash placeholder over a non-percent body stays a header,
    // while a headerless table starting with currency values "$1 | $2 | $3" is header_rows == 0.
    let xs = [40.0_f32, 220.0, 310.0, 400.0, 490.0];
    let ys = [720.0_f32, 698.0, 676.0, 654.0, 632.0];
    let build = |rows_data: [[&str; 4]; 4]| {
        let mut s = String::new();
        for &y in &ys {
            s += &format!("{} {y} m {} {y} l S\n", xs[0], xs[4]);
        }
        for &x in &xs {
            s += &format!("{x} {} m {x} {} l S\n", ys[4], ys[0]);
        }
        for (ri, row) in rows_data.iter().enumerate() {
            let y = ys[ri] - 15.0;
            text_at_size(&mut s, 10.0, xs[0] + 6.0, y, row[0]);
            for ci in 1..4 {
                text_right_size(&mut s, 10.0, xs[ci + 1] - 8.0, y, row[ci]);
            }
        }
        Document::from_bytes(page_pdf(&s), None).unwrap()
    };

    let pct_doc = build([
        ["Model", "50%", "90%", "—"],
        ["Small", "1.2", "4.5", "9.1"],
        ["Medium", "2.4", "6.8", "14.2"],
        ["Large", "5.1", "11.3", "24.6"],
    ]);
    let pct_pass = Pass::sample(&pct_doc, &cancel).unwrap();
    let pct_flow = flow(&pct_doc, &[0], &pct_pass, &cancel).unwrap();
    let pct_hr: Vec<usize> = pct_flow.blocks.iter().filter_map(|b| match &b.block {
        Block::Table { header_rows, .. } => Some(*header_rows),
        _ => None,
    }).collect();
    assert_eq!(pct_hr, vec![1], "percent header with dash placeholder must stay header_rows == 1");

    let cur_doc = build([
        ["Item A", "$1", "$2", "$3"],
        ["Item B", "$10", "$20", "$30"],
        ["Item C", "$15", "$25", "$35"],
        ["Total", "$26", "$47", "$68"],
    ]);
    let cur_pass = Pass::sample(&cur_doc, &cancel).unwrap();
    let cur_flow = flow(&cur_doc, &[0], &cur_pass, &cancel).unwrap();
    let cur_hr: Vec<usize> = cur_flow.blocks.iter().filter_map(|b| match &b.block {
        Block::Table { header_rows, .. } => Some(*header_rows),
        _ => None,
    }).collect();
    assert_eq!(cur_hr, vec![0], "currency amounts $1/$2/$3 must not be mistaken for column numbers");
}

#[cfg(feature = "xlsx")]
#[test]
fn xlsx_does_not_join_headerless_table_into_next_page_headed_table() {
    let mut p1 = String::new();
    let mut p2 = String::new();
    for (ri, row) in [
        ["Opening", "100", "200"],
        ["Change", "25", "-10"],
        ["Closing", "125", "190"],
    ]
    .iter()
    .enumerate()
    {
        row3(&mut p1, 720.0 - 24.0 * ri as f32, row[0], row[1], row[2]);
    }
    for (ri, row) in [
        ["Region", "Category", "Share"],
        ["North", "Retail", "25%"],
        ["South", "Energy", "40%"],
    ]
    .iter()
    .enumerate()
    {
        row3(&mut p2, 720.0 - 24.0 * ri as f32, row[0], row[1], row[2]);
    }
    let doc = Document::from_bytes(two_pages(&p1, &p2), None).unwrap();
    let cancel = CancelToken::new();
    let mut xlsx = Vec::new();
    let report = export(
        &doc,
        &[0, 1],
        &Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() },
        None,
        &cancel,
        &mut xlsx,
    )
    .unwrap();
    assert_eq!(report.tables.len(), 2, "headerless page 1 table must stay separate from page 2 headed table");
    let (s1, _, c1) = xlsx_sheet_cells(&xlsx, 1);
    let (s2, _, _) = xlsx_sheet_cells(&xlsx, 2);
    assert!(!s1.contains("state=\"frozen\""), "sheet 1 is headerless: {s1}");
    assert!(s2.contains("state=\"frozen\""), "sheet 2 has a header: {s2}");
    assert!(!c1[&(1, "B".into())].0, "sheet 1 B1 must be numeric");
}

/// Two ruled tables with footnotes and a title between them (#1173): both keep their rows, each
/// group's heading is over all of its years, and the notes stay in the text.
#[test]
fn footnotes_between_ruled_tables_keep_both_tables_rows() {
    let col_right = [245.0_f32, 305.0, 365.0, 425.0, 485.0, 545.0];
    let table = |c: &mut String, top: f32, body: [(&str, [&str; 6]); 2]| {
        for k in 0..7 {
            let y = top - 12.0 * k as f32;
            *c += &format!("40 {y} m 560 {y} l S\n");
        }
        for (x, head) in [(305.0, "Associated"), (425.0, "Joint"), (545.0, "Total")] {
            text_right_size(c, 7.5, x, top - 9.0, head);
        }
        for (x, year) in col_right.iter().zip(["2024", "2023"].into_iter().cycle()) {
            text_right_size(c, 7.5, *x, top - 21.0, year);
        }
        text_at_size(c, 7.5, 44.0, top - 33.0, "In millions");
        // The fourth band is an empty spacer.
        for (k, (label, values)) in body.into_iter().enumerate() {
            let y = top - 57.0 - 12.0 * k as f32;
            text_at_size(c, 7.5, 44.0, y, label);
            for (x, v) in col_right.iter().zip(values) {
                text_right_size(c, 7.5, *x, y, v);
            }
        }
    };
    let first = [
        ("Carrying amount", ["12,322", "12,378", "464", "726", "12,786", "13,104"]),
        ("Gains/losses", ["1,653", "2,271", "-515", "-142", "1,138", "2,129"]),
    ];
    let second = [
        ("Market price", ["9,099", "8,401", "31", "49", "9,130", "8,450"]),
        ("Dividends", ["711", "797", "73", "57", "784", "854"]),
    ];
    let mut c = String::new();
    table(&mut c, 740.0, first);
    for (y, mark, note) in [(655.0, "1", "Including investor-level adjustments."), (647.0, "2", "Impairments of 526 million are included.")] {
        text_at_size(&mut c, 5.5, 44.0, y, mark);
        text_at_size(&mut c, 5.5, 51.0, y, note);
    }
    text_at_size(&mut c, 5.5, 51.0, 639.0, "The first segment accounts for 485 million.");
    text_at_size(&mut c, 7.5, 44.0, 600.0, "Key figures on associated companies");
    table(&mut c, 591.0, second);

    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let cancel = CancelToken::new();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();
    let want_head = ["In millions", "Associated 2024", "Associated 2023", "Joint 2024", "Joint 2023", "Total 2024", "Total 2023"];
    let tables: Vec<_> = f.blocks.iter().filter_map(|b| match &b.block {
        Block::Table { rows, header_rows, method, spans, .. } => Some((*header_rows, *method, rows, spans)),
        _ => None,
    }).collect();
    assert_eq!(tables.len(), 2, "{tables:?}");
    for ((hr, method, rows, spans), body) in tables.iter().zip([first, second]) {
        assert_eq!(*hr, 1, "expected 1 collapsed header row: {rows:?}");
        assert_eq!(*method, TableMethod::Hybrid, "expected hybrid table: {rows:?}");
        assert!(spans.is_empty(), "expanded group headers should not leave header spans: {spans:?}");
        assert_eq!(rows.len(), 3, "{rows:?}");
        assert_eq!(rows[0], want_head);
        for (row, (label, values)) in rows[1..].iter().zip(body) {
            assert_eq!(row[0], label);
            assert_eq!(row[1..], values);
        }
    }
    let text: String = f.blocks.iter().filter_map(|b| match &b.block {
        Block::Para(s) | Block::Heading { text: s, .. } => Some(plain(s) + "\n"),
        _ => None,
    }).collect();
    for kept in ["investor-level adjustments", "Impairments of 526 million", "485 million", "Key figures on associated"] {
        assert!(text.contains(kept), "{kept:?} not in the text: {text}");
    }

    #[cfg(feature = "json")]
    {
        let jv = f.to_json();
        let j_tables: Vec<&serde_json::Value> = jv["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["kind"] == "table")
            .collect();
        assert_eq!(j_tables.len(), 2, "json must keep both tables: {jv}");
        for (jt, body) in j_tables.iter().zip([first, second]) {
            assert_eq!(jt["method"], "hybrid");
            assert_eq!(jt["header_rows"], 1);
            let rows = jt["rows"].as_array().unwrap();
            assert_eq!(rows.len(), 3);
            assert_eq!(rows[0], serde_json::json!(want_head));
            for (r, (label, values)) in rows[1..].iter().zip(body) {
                let mut want = vec![label];
                want.extend(values);
                assert_eq!(*r, serde_json::json!(want));
            }
        }
    }

    #[cfg(feature = "xlsx")]
    {
        let mut xlsx = Vec::new();
        let report = export(
            &doc,
            &[0],
            &Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() },
            None,
            &cancel,
            &mut xlsx,
        )
        .unwrap();
        assert_eq!(report.tables.len(), 2, "xlsx must emit two table sheets");
        let cols = ["A", "B", "C", "D", "E", "F", "G"];
        let want_nums = [
            [[12322.0_f64, 12378.0, 464.0, 726.0, 12786.0, 13104.0], [1653.0, 2271.0, -515.0, -142.0, 1138.0, 2129.0]],
            [[9099.0_f64, 8401.0, 31.0, 49.0, 9130.0, 8450.0], [711.0, 797.0, 73.0, 57.0, 784.0, 854.0]],
        ];
        for (idx, (body, nums)) in [first, second].into_iter().zip(want_nums).enumerate() {
            let (sheet_xml, _, cells) = xlsx_sheet_cells(&xlsx, idx + 1);
            assert!(sheet_xml.contains("state=\"frozen\""), "sheet {} must freeze its header row", idx + 1);
            for (col, head) in cols.iter().zip(want_head) {
                let (is_str, val) = &cells[&(1, (*col).to_string())];
                assert!(*is_str && val == head, "sheet {} {col}1 = ({is_str}, {val:?}), want {head:?}", idx + 1);
            }
            for (ri, ((label, _), row_nums)) in body.into_iter().zip(nums).enumerate() {
                let r = (ri + 2) as u32;
                let (is_str, val) = &cells[&(r, "A".to_string())];
                assert!(*is_str && val == label, "sheet {} A{r} = ({is_str}, {val:?}), want {label:?}", idx + 1);
                for (ci, want_v) in row_nums.into_iter().enumerate() {
                    let col = cols[ci + 1];
                    let (is_str, val) = &cells[&(r, col.to_string())];
                    assert!(!*is_str, "sheet {} {col}{r} must be numeric, got string {val:?}", idx + 1);
                    let got_v: f64 = val.parse().unwrap_or_else(|e| panic!("sheet {} {col}{r} non-float {val:?}: {e}", idx + 1));
                    assert!((got_v - want_v).abs() < 1e-6, "sheet {} {col}{r} = {got_v}, want {want_v}", idx + 1);
                }
            }
        }
    }
}

/// Headings on several levels over repeated years (#1178): each column keeps every heading over it,
/// where a level heads only some groups and where one heading is over two of them. A heading set
/// from the bottom line up isn't its neighbour's.
#[test]
fn multi_level_group_headings_head_all_their_columns() {
    let col_right = [245.0_f32, 305.0, 365.0, 425.0, 485.0, 545.0];
    // Set flush right by Helvetica's widths: a heading's right edge says what it's over.
    let flush = |c: &mut String, right: f32, y: f32, s: &str| {
        let em: f32 = s.chars().map(|ch| match ch {
            'i' | 'l' | 'j' => 0.222,
            ' ' | 't' | 'f' | 'I' | '.' | ',' | '/' => 0.278,
            '(' | ')' | 'r' | '-' => 0.333,
            's' | 'c' | 'k' | 'v' | 'x' | 'y' | 'z' => 0.5,
            'F' | 'T' => 0.611,
            'S' => 0.667,
            'N' | 'D' => 0.722,
            'O' => 0.778,
            'm' => 0.833,
            _ => 0.556,
        }).sum();
        text_at_size(c, 7.5, right - 7.5 * em, y, s);
    };
    let head = |levels: &[&[(f32, &str)]], years: [&str; 6]| {
        let mut c = String::new();
        let mut y = 740.0;
        let rule = |c: &mut String, y: f32| *c += &format!("40 {y} m 560 {y} l S\n");
        rule(&mut c, y);
        for level in levels {
            for (x, text) in *level {
                flush(&mut c, *x, y - 9.0, text);
            }
            y -= 12.0;
        }
        rule(&mut c, y);
        for (x, year) in col_right.iter().zip(years) {
            flush(&mut c, *x, y - 9.0, year);
        }
        y -= 12.0;
        rule(&mut c, y);
        for (label, values) in [
            ("Opening", ["240", "170", "486", "664", "726", "834"]),
            ("Additions", ["54", "48", "107", "123", "161", "171"]),
            ("Closing", ["294", "218", "593", "787", "887", "1,005"]),
        ] {
            text_at_size(&mut c, 7.5, 44.0, y - 9.0, label);
            for (x, v) in col_right.iter().zip(values) {
                flush(&mut c, *x, y - 9.0, v);
            }
            y -= 12.0;
            rule(&mut c, y);
        }
        let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
        let cancel = CancelToken::new();
        let pass = Pass::sample(&doc, &cancel).unwrap();
        let f = flow(&doc, &[0], &pass, &cancel).unwrap();
        let tables: Vec<_> = f.blocks.iter().filter_map(|b| match &b.block {
            Block::Table { rows, .. } => Some(rows.clone()),
            _ => None,
        }).collect();
        assert_eq!(tables.len(), 1, "{tables:?}");
        assert_eq!(tables[0].len(), 4, "{tables:?}");
        tables[0][0][1..].to_vec()
    };
    assert_eq!(
        head(
            &[&[(425.0, "Lifetime loss"), (545.0, "Total")], &[(305.0, "Not impaired"), (425.0, "Impaired")], &[(305.0, "(Stage 2)"), (425.0, "(Stage 3)")]],
            ["2024", "2023", "2024", "2023", "2024", "2023 (adj.)"],
        ),
        [
            "Lifetime loss Not impaired (Stage 2) 2024",
            "Lifetime loss Not impaired (Stage 2) 2023",
            "Lifetime loss Impaired (Stage 3) 2024",
            "Lifetime loss Impaired (Stage 3) 2023",
            "Total 2024",
            "Total 2023 (adj.)",
        ]
    );
    assert_eq!(
        head(&[&[(425.0, "Financial"), (545.0, "Other")], &[(305.0, "Loans"), (425.0, "investments"), (545.0, "assets")]], ["2024", "2023", "2024", "2023", "2024", "2023"]),
        ["Loans 2024", "Loans 2023", "Financial investments 2024", "Financial investments 2023", "Other assets 2024", "Other assets 2023"]
    );
    // The same date over every group, their years between it and the labels.
    assert_eq!(
        head(&[&[(365.0, "At December"), (545.0, "At December")], &[(365.0, "2024"), (545.0, "2023")]], ["Current", "Other", "Total", "Current", "Other", "Total"]),
        [
            "At December 2024 Current",
            "At December 2024 Other",
            "At December 2024 Total",
            "At December 2023 Current",
            "At December 2023 Other",
            "At December 2023 Total",
        ]
    );
    // A heading centred over two groups.
    assert_eq!(
        head(&[&[(376.0, "Lifetime expected credit loss"), (545.0, "Total")], &[(305.0, "Stage 2"), (425.0, "Stage 3")]], ["2024", "2023", "2024", "2023", "2024", "2023"]),
        [
            "Lifetime expected credit loss Stage 2 2024",
            "Lifetime expected credit loss Stage 2 2023",
            "Lifetime expected credit loss Stage 3 2024",
            "Lifetime expected credit loss Stage 3 2023",
            "Total 2024",
            "Total 2023",
        ]
    );
    // Repeated labels distinguished by parenthetical units keep exact group matching.
    assert_eq!(
        head(
            &[&[(305.0, "2024"), (425.0, "2023"), (545.0, "2022")]],
            ["Amt ($)", "Amt (%)", "Amt ($)", "Amt (%)", "Amt ($)", "Amt (%)"],
        ),
        ["2024 Amt ($)", "2024 Amt (%)", "2023 Amt ($)", "2023 Amt (%)", "2022 Amt ($)", "2022 Amt (%)"]
    );
}
/// Multi-section tables whose subtotal dividers are drawn as separate per-column horizontal
/// segments (with a narrow inter-column break) and whose closing grand total has a right-aligned
/// double underline must keep every numeric column with its row labels in JSON and XLSX (#1204).
#[test]
fn segmented_subtotal_rules_keep_rightmost_columns_and_grand_total() {
    let cancel = CancelToken::new();

    // Case 1: 2 numeric columns with unruled opening section, segmented subtotal rules
    // (3.8 pt break between col 1 and col 2), detached currency signs, a long wrapped label,
    // an interior double underline, and a closing partial double-underlined grand total.
    let mut c = String::from("0.96 w\n");
    // Column header underline over numeric columns only (segmented with 3.8 pt gap).
    c += "420 671 m 489.4 671 l S\n493.2 671 m 563 671 l S\n";
    text_at_size(&mut c, 8.0, 436.0, 680.0, "Period A");
    text_at_size(&mut c, 8.0, 510.0, 680.0, "Period B");
    text_at_size(&mut c, 9.0, 53.0, 654.0, "Section One:");

    let top_rows = [
        ("Item alpha", Some("$"), "12,400", Some("$"), "15,100"),
        ("Item beta", None, "8,250", None, "9,400"),
        ("Item gamma", None, "4,100", None, "3,200"),
        ("Item delta", None, "2,250", None, "1,300"),
    ];
    let mut y = 638.0_f32;
    for (label, s1, v1, s2, v2) in top_rows {
        text_at_size(&mut c, 9.0, 71.0, y, label);
        if let Some(s) = s1 {
            text_at_size(&mut c, 9.0, 422.0, y, s);
        }
        text_right_size(&mut c, 9.0, 488.0, y, v1);
        if let Some(s) = s2 {
            text_at_size(&mut c, 9.0, 495.0, y, s);
        }
        text_right_size(&mut c, 9.0, 562.0, y, v2);
        y -= 14.0;
    }

    let segmented_rule = |out: &mut String, ry: f32| {
        // Label cell border touches col 1 border at 420.0; col 2 starts after a 3.8 pt break.
        *out += &format!("50 {ry:.1} m 420 {ry:.1} l S\n420 {ry:.1} m 489.4 {ry:.1} l S\n493.2 {ry:.1} m 563 {ry:.1} l S\n");
    };
    let trailing_double_rule = |out: &mut String, ry: f32| {
        for off in [0.0_f32, 2.2] {
            let yy = ry - off;
            *out += &format!("420 {yy:.1} m 489.4 {yy:.1} l S\n493.2 {yy:.1} m 563 {yy:.1} l S\n");
        }
    };

    // Subtotal 1 rule and row.
    segmented_rule(&mut c, y + 10.0);
    text_at_size(&mut c, 9.0, 89.0, y, "Subtotal one");
    text_right_size(&mut c, 9.0, 488.0, y, "27,000");
    text_right_size(&mut c, 9.0, 562.0, y, "29,000");
    y -= 26.0;

    // Section two rows + subtotal + interior total with double underline.
    text_at_size(&mut c, 9.0, 53.0, y, "Section Two:");
    y -= 14.0;
    for (label, v1, v2) in [
        ("Long term component A", "14,500", "16,200"),
        ("Long term component B", "5,500", "4,800"),
    ] {
        text_at_size(&mut c, 9.0, 71.0, y, label);
        text_right_size(&mut c, 9.0, 488.0, y, v1);
        text_right_size(&mut c, 9.0, 562.0, y, v2);
        y -= 14.0;
    }
    segmented_rule(&mut c, y + 10.0);
    text_at_size(&mut c, 9.0, 89.0, y, "Subtotal two");
    text_right_size(&mut c, 9.0, 488.0, y, "20,000");
    text_right_size(&mut c, 9.0, 562.0, y, "21,000");
    y -= 14.0;
    segmented_rule(&mut c, y + 10.0);
    text_at_size(&mut c, 9.0, 107.0, y, "Combined total");
    text_at_size(&mut c, 9.0, 422.0, y, "$");
    text_right_size(&mut c, 9.0, 488.0, y, "47,000");
    text_at_size(&mut c, 9.0, 495.0, y, "$");
    text_right_size(&mut c, 9.0, 562.0, y, "50,000");
    trailing_double_rule(&mut c, y - 3.5);
    y -= 28.0;

    // Section three: long label reaching near col 1, negative amounts, subtotal, and grand total.
    text_at_size(&mut c, 9.0, 53.0, y, "Section Three:");
    y -= 14.0;
    text_at_size(&mut c, 9.0, 71.0, y, "Authorized shares issued and outstanding, net of treasury units");
    text_right_size(&mut c, 9.0, 488.0, y, "31,200");
    text_right_size(&mut c, 9.0, 562.0, y, "34,100");
    y -= 14.0;
    text_at_size(&mut c, 9.0, 71.0, y, "Accumulated adjustment");
    text_right_size(&mut c, 9.0, 488.0, y, "(1,200)");
    text_right_size(&mut c, 9.0, 562.0, y, "(2,100)");
    y -= 14.0;
    segmented_rule(&mut c, y + 10.0);
    text_at_size(&mut c, 9.0, 89.0, y, "Subtotal three");
    text_right_size(&mut c, 9.0, 488.0, y, "30,000");
    text_right_size(&mut c, 9.0, 562.0, y, "32,000");
    y -= 14.0;
    segmented_rule(&mut c, y + 10.0);
    text_at_size(&mut c, 9.0, 107.0, y, "Grand total");
    text_at_size(&mut c, 9.0, 422.0, y, "$");
    text_right_size(&mut c, 9.0, 488.0, y, "77,000");
    text_at_size(&mut c, 9.0, 495.0, y, "$");
    text_right_size(&mut c, 9.0, 562.0, y, "82,000");
    trailing_double_rule(&mut c, y - 3.5);

    let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
    let pass = Pass::sample(&doc, &cancel).unwrap();
    let f = flow(&doc, &[0], &pass, &cancel).unwrap();

    let table_rows: Vec<Vec<String>> = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, .. } => Some(rows.clone()),
            _ => None,
        })
        .flatten()
        .collect();
    let non_table_text: String = f
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Para(s) | Block::Heading { text: s, .. } => Some(plain(s) + "\n"),
            _ => None,
        })
        .collect();

    let expected_numeric_rows: [(&str, f64, f64); 12] = [
        ("Item alpha", 12400.0, 15100.0),
        ("Item beta", 8250.0, 9400.0),
        ("Item gamma", 4100.0, 3200.0),
        ("Item delta", 2250.0, 1300.0),
        ("Subtotal one", 27000.0, 29000.0),
        ("Long term component A", 14500.0, 16200.0),
        ("Long term component B", 5500.0, 4800.0),
        ("Subtotal two", 20000.0, 21000.0),
        ("Combined total", 47000.0, 50000.0),
        ("Authorized shares issued and outstanding, net of treasury units", 31200.0, 34100.0),
        ("Accumulated adjustment", -1200.0, -2100.0),
        ("Subtotal three", 30000.0, 32000.0),
    ];

    for (label, _, _) in &expected_numeric_rows {
        let found = table_rows.iter().find(|r| r.first().is_some_and(|c0| c0 == label));
        let row = found.unwrap_or_else(|| panic!("missing table row {label:?} in {table_rows:#?}"));
        assert_eq!(row.len(), 3, "row {label:?} dropped column: {row:?}");
        assert!(!row[1].ends_with('$'), "detached currency leaked onto col 1: {row:?}");
        assert!(!row[2].is_empty(), "row {label:?} missing rightmost column: {row:?}");
    }
    let grand = table_rows
        .iter()
        .find(|r| r.first().is_some_and(|c0| c0 == "Grand total"))
        .unwrap_or_else(|| panic!("missing closing grand total row in {table_rows:#?}"));
    assert_eq!(grand, &["Grand total", "$ 77,000", "$ 82,000"]);
    for stray in ["29,000", "16,200", "21,000", "50,000", "34,100", "(2,100)", "32,000", "82,000"] {
        assert!(
            !non_table_text.contains(stray),
            "rightmost value {stray:?} leaked into paragraphs:\n{non_table_text}"
        );
    }

    #[cfg(feature = "json")]
    {
        let jv = f.to_json();
        let j_rows: Vec<&Vec<serde_json::Value>> = jv["blocks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|b| b["kind"] == "table")
            .flat_map(|b| b["rows"].as_array().unwrap().iter().map(|r| r.as_array().unwrap()))
            .collect();
        let grand_j = j_rows
            .iter()
            .find(|r| r.first().and_then(|v| v.as_str()) == Some("Grand total"))
            .expect("grand total missing in JSON");
        assert_eq!(grand_j.len(), 3);
        assert_eq!(grand_j[1].as_str(), Some("$ 77,000"));
        assert_eq!(grand_j[2].as_str(), Some("$ 82,000"));
    }

    #[cfg(feature = "xlsx")]
    {
        let mut xlsx = Vec::new();
        let report = export(
            &doc,
            &[0],
            &Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() },
            None,
            &cancel,
            &mut xlsx,
        )
        .unwrap();
        assert!(!report.tables.is_empty());
        let mut got_xlsx: std::collections::HashMap<String, (f64, f64)> = Default::default();
        for sidx in 1..=report.tables.len() {
            let (_, _, cells) = xlsx_sheet_cells(&xlsx, sidx);
            let max_row = cells.keys().map(|(r, _)| *r).max().unwrap_or(0);
            for r in 1..=max_row {
                if let Some((true, label)) = cells.get(&(r, "A".to_string()))
                    && let Some((false, b_str)) = cells.get(&(r, "B".to_string()))
                    && let Some((false, c_str)) = cells.get(&(r, "C".to_string()))
                    && let (Ok(bv), Ok(cv)) = (b_str.parse::<f64>(), c_str.parse::<f64>())
                {
                    got_xlsx.insert(label.clone(), (bv, cv));
                }
            }
        }
        for (label, want_b, want_c) in expected_numeric_rows.into_iter().chain([("Grand total", 77000.0, 82000.0)]) {
            let (gb, gc) = got_xlsx
                .get(label)
                .copied()
                .unwrap_or_else(|| panic!("XLSX missing numeric row {label:?}; got {got_xlsx:#?}"));
            assert!((gb - want_b).abs() < 1e-6, "XLSX {label} col B = {gb}, want {want_b}");
            assert!((gc - want_c).abs() < 1e-6, "XLSX {label} col C = {gc}, want {want_c}");
        }
    }

    let geoms = page_tables(&doc, 0, &cancel).unwrap();
    assert!(!geoms.is_empty());
    for g in &geoms {
        assert_eq!(g.xs.len(), 4, "expected 3 columns (4 x-edges): {g:?}");
        assert!(g.xs.windows(2).all(|w| w[0] < w[1]), "non-monotonic xs: {g:?}");
        assert!(g.ys.windows(2).all(|w| w[0] < w[1]), "non-monotonic ys: {g:?}");
    }

    // Case 2: 4 numeric columns with 3.6 pt inter-column rule breaks and a 1.3 pt y-jitter on the
    // rightmost column's rule segment (proving y-band coalescing recovers all 4 numeric columns).
    let mut c4 = String::from("0.96 w\n");
    let edges = [362.0_f32, 429.0, 496.0, 563.0];
    let rule4 = |out: &mut String, ry: f32, jitter_last: f32| {
        *out += &format!(
            "50 {ry:.1} m 301.0 {ry:.1} l S\n\
             301.0 {ry:.1} m 363.4 {ry:.1} l S\n\
             368.0 {ry:.1} m 430.4 {ry:.1} l S\n\
             435.0 {ry:.1} m 497.4 {ry:.1} l S\n\
             502.0 {rl:.1} m 564.4 {rl:.1} l S\n",
            rl = ry + jitter_last
        );
    };
    let mut y4 = 700.0_f32;
    rule4(&mut c4, y4 + 10.0, 1.3);
    for (idx, (label, vals)) in [
        ("Total revenue", ["95,359", "90,753", "219,659", "210,328"]),
        ("Cost alpha", ["44,030", "42,424", "103,477", "100,864"]),
        ("Cost beta", ["6,462", "6,058", "13,040", "12,338"]),
        ("Total cost", ["50,492", "48,482", "116,517", "113,202"]),
        ("Gross margin", ["44,867", "42,271", "103,142", "97,126"]),
    ]
    .into_iter()
    .enumerate()
    {
        if idx == 3 || idx == 4 {
            rule4(&mut c4, y4 + 10.0, 0.0);
        }
        text_at_size(&mut c4, 9.0, 60.0, y4, label);
        for (edge, v) in edges.iter().zip(vals) {
            text_right_size(&mut c4, 9.0, *edge, y4, v);
        }
        y4 -= 15.0;
    }
    // Closing double underline over only the 4 numeric columns.
    for off in [0.0_f32, 2.2] {
        let yy = y4 + 10.0 - off;
        c4 += &format!(
            "301.0 {yy:.1} m 363.4 {yy:.1} l S\n\
             368.0 {yy:.1} m 430.4 {yy:.1} l S\n\
             435.0 {yy:.1} m 497.4 {yy:.1} l S\n\
             502.0 {yy:.1} m 564.4 {yy:.1} l S\n"
        );
    }
    let doc4 = Document::from_bytes(page_pdf(&c4), None).unwrap();
    let pass4 = Pass::sample(&doc4, &cancel).unwrap();
    let f4 = flow(&doc4, &[0], &pass4, &cancel).unwrap();
    let tables4: Vec<Vec<Vec<String>>> = f4
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, .. } => Some(rows.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(tables4.len(), 1, "expected 1 unified 5-column table: {tables4:#?}");
    assert_eq!(tables4[0].len(), 5, "{:#?}", tables4[0]);
    assert_eq!(tables4[0][0], ["Total revenue", "95,359", "90,753", "219,659", "210,328"]);
    assert_eq!(tables4[0][4], ["Gross margin", "44,867", "42,271", "103,142", "97,126"]);
}

/// Side-by-side horizontal-ruled tables separated by a real column gutter or a vertical divider
/// must stay separate tables and never coalesce into one wider table.
#[test]
fn side_by_side_hybrid_tables_do_not_merge_across_gutter_or_divider() {
    let cancel = CancelToken::new();
    let build = |gap: f32, vertical_divider: bool| -> Vec<Vec<Vec<String>>> {
        let mut c = String::from("0.8 w\n");
        let left_x0 = 40.0_f32;
        let left_x1 = 250.0_f32;
        let right_x0 = left_x1 + gap;
        let right_x1 = right_x0 + 210.0;
        for ry in [735.0_f32, 717.0, 665.0] {
            c += &format!("{left_x0} {ry} m {left_x1} {ry} l S\n");
            c += &format!("{right_x0} {ry} m {right_x1} {ry} l S\n");
        }
        if vertical_divider {
            let vx = left_x1 + gap / 2.0;
            c += &format!("{vx:.1} 660 m {vx:.1} 740 l S\n");
        }
        for (i, (la, lv, ra, rv)) in [
            ("Region", "Sales", "Channel", "Orders"),
            ("North", "150", "Online", "23"),
            ("South", "120", "Store", "12"),
            ("East", "110", "Direct", "19"),
        ]
        .into_iter()
        .enumerate()
        {
            let y = 722.0 - i as f32 * 16.0;
            text_at_size(&mut c, 9.0, left_x0 + 4.0, y, la);
            text_right_size(&mut c, 9.0, left_x1 - 4.0, y, lv);
            text_at_size(&mut c, 9.0, right_x0 + 4.0, y, ra);
            text_right_size(&mut c, 9.0, right_x1 - 4.0, y, rv);
        }
        let doc = Document::from_bytes(page_pdf(&c), None).unwrap();
        let pass = Pass::sample(&doc, &cancel).unwrap();
        let f = flow(&doc, &[0], &pass, &cancel).unwrap();
        f.blocks
            .iter()
            .filter_map(|b| match &b.block {
                Block::Table { rows, .. } => Some(rows.clone()),
                _ => None,
            })
            .collect()
    };

    // Undivided side-by-side tables with their own labels stay separate even at a 5 pt gap.
    for gap in [5.0_f32, 12.0, 24.0] {
        let gutter_tables = build(gap, false);
        assert_eq!(gutter_tables.len(), 2, "{gap} pt gutter merged tables: {gutter_tables:#?}");
        assert!(gutter_tables.iter().all(|t| t.len() == 4 && t[0].len() == 2), "{gutter_tables:#?}");
    }

    // Even a narrow 8 pt gap with a vertical divider stays two independent 2-column tables.
    let divided_tables = build(8.0, true);
    assert_eq!(divided_tables.len(), 2, "vertical divider merged tables: {divided_tables:#?}");
    assert!(divided_tables.iter().all(|t| t.len() == 4 && t[0].len() == 2), "{divided_tables:#?}");
}
/// Regression guards from independent review:
/// 1. A 2-rule table extended with a closing partial total underline keeps its body row separate
///    from its header row (never collapses data into `header_rows`).
/// 2. Postfix currency units (`100 € | 200 €`) stay with their own values in both cell text and
///    column edit geometry (`xs`), while tight detached leading currency signs attach to the right.
/// 3. A blank gap (> 4 pt) below a table's bottom rule does not swallow a following right-aligned
///    numeric table.
#[test]
fn segmented_rule_edge_cases_preserve_headers_postfix_currency_and_following_tables() {
    let cancel = CancelToken::new();

    // 1. Two full-width rules + partial closing underline below Total must NOT merge Revenue into header.
    let mut c1 = String::from("0.8 w\n");
    c1 += "50 692 m 560 692 l S\n50 647 m 560 647 l S\n420 622 m 560 622 l S\n";
    for (y, l, a, b) in [
        (677.0, "Category", "2024", "2023"),
        (662.0, "Revenue", "100", "200"),
        (632.0, "Total", "100", "200"),
    ] {
        text_at_size(&mut c1, 10.0, 56.0, y, l);
        text_right_size(&mut c1, 10.0, 480.0, y, a);
        text_right_size(&mut c1, 10.0, 554.0, y, b);
    }
    let doc1 = Document::from_bytes(page_pdf(&c1), None).unwrap();
    let pass1 = Pass::sample(&doc1, &cancel).unwrap();
    let f1 = flow(&doc1, &[0], &pass1, &cancel).unwrap();
    let t1: Vec<Vec<Vec<String>>> = f1
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, .. } => Some(rows.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t1.len(), 1, "{t1:#?}");
    assert_eq!(t1[0].len(), 3, "2-rule + closing underline collapsed body into header: {t1:#?}");
    assert_eq!(t1[0][0], ["Category", "2024", "2023"]);
    assert_eq!(t1[0][1], ["Revenue", "100", "200"]);
    assert_eq!(t1[0][2], ["Total", "100", "200"]);

    // 2. Postfix currency (`100 € | 200 €`) stays postfix in both cell text and `xs`.
    let mut c2 = String::from("0.8 w\n");
    for ry in [710.0, 690.0, 600.0] {
        c2 += &format!("40 {ry} m 460 {ry} l S\n");
    }
    text_at_size(&mut c2, 10.0, 46.0, 696.0, "Item");
    text_at_size(&mut c2, 10.0, 225.0, 696.0, "Col A");
    text_at_size(&mut c2, 10.0, 325.0, 696.0, "Col B");
    for (idx, (label, a, b, euro)) in [
        ("Row 1", "100", "200", false),
        ("Row 2", "110", "210", false),
        ("Row 3", "120", "220", false),
        ("Row 4", "130", "230", false),
        ("Total", "460", "860", true),
    ]
    .into_iter()
    .enumerate()
    {
        let y = 674.0 - idx as f32 * 16.0;
        text_at_size(&mut c2, 10.0, 46.0, y, label);
        text_at_size(&mut c2, 10.0, 225.0, y, a);
        if euro {
            text_at_size(&mut c2, 10.0, 244.0, y, "$");
        }
        text_at_size(&mut c2, 10.0, 325.0, y, b);
        if euro {
            text_at_size(&mut c2, 10.0, 344.0, y, "$");
        }
    }
    let doc2 = Document::from_bytes(page_pdf(&c2), None).unwrap();
    let pass2 = Pass::sample(&doc2, &cancel).unwrap();
    let f2 = flow(&doc2, &[0], &pass2, &cancel).unwrap();
    let t2: Vec<Vec<Vec<String>>> = f2
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, .. } => Some(rows.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t2.len(), 1, "{t2:#?}");
    assert_eq!(t2[0].last().unwrap(), &["Total", "460 $", "860 $"]);
    let g2 = page_tables(&doc2, 0, &cancel).unwrap();
    assert_eq!(g2.len(), 1);
    assert!(g2[0].xs[2] > 250.0, "postfix $ sliced into col 2 geometry: {:?}", g2[0].xs);

    // 3. Blank gap > 4 pt below a full-width table must not swallow a following right-aligned table.
    let mut c3 = String::from("0.8 w\n");
    for ry in [700.0, 680.0, 600.0] {
        c3 += &format!("50 {ry} m 560 {ry} l S\n");
    }
    for (y, l, a, b) in [
        (686.0, "Item", "Q1", "Q2"),
        (664.0, "Alpha", "10", "20"),
        (648.0, "Beta", "30", "40"),
        (632.0, "Gamma", "50", "60"),
        (612.0, "Total", "90", "120"),
    ] {
        text_at_size(&mut c3, 10.0, 56.0, y, l);
        text_right_size(&mut c3, 10.0, 460.0, y, a);
        text_right_size(&mut c3, 10.0, 550.0, y, b);
    }
    // Following narrower right-aligned table starting 14 pt below Table 1's bottom rule.
    for ry in [586.0, 568.0, 530.0] {
        c3 += &format!("350 {ry} m 560 {ry} l S\n");
    }
    for (y, a, b) in [(574.0, "150", "23"), (554.0, "160", "24"), (538.0, "170", "25")] {
        text_right_size(&mut c3, 10.0, 450.0, y, a);
        text_right_size(&mut c3, 10.0, 550.0, y, b);
    }
    let doc3 = Document::from_bytes(page_pdf(&c3), None).unwrap();
    let pass3 = Pass::sample(&doc3, &cancel).unwrap();
    let f3 = flow(&doc3, &[0], &pass3, &cancel).unwrap();
    let t3: Vec<Vec<Vec<String>>> = f3
        .blocks
        .iter()
        .filter_map(|b| match &b.block {
            Block::Table { rows, .. } => Some(rows.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(t3.len(), 2, "table 1 swallowed following right-aligned table: {t3:#?}");
    assert_eq!(t3[0].len(), 5, "{:#?}", t3[0]);
    assert_eq!(t3[1].len(), 3, "{:#?}", t3[1]);
}
