//! A real bug's guard: Export as Excel wrote nothing in the browser build, where std has no clock
//! and the workbook reads one for its creation time as it is made, so the export panicked on
//! `SystemTime::now()` before its first byte. The export writes a zip whose sheet holds the page's
//! table — its header, its rows, its numbers as numbers — so this path is guarded natively.

use reader_core::{CancelToken, Document};
use reader_export::{Format, Options, Sheets, export};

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

/// A one-page timesheet: a header and four rows, each cell stamped at its place, rows 30 apart and
/// columns 110 apart (the cells the table detector reads by their alignment).
fn timesheet() -> Vec<u8> {
    const ROWS: [[&str; 4]; 5] = [
        ["Name", "Mon", "Tue", "Total"],
        ["Ada", "7.75", "7.25", "15"],
        ["Bo", "8", "7.5", "15.5"],
        ["Cy", "7.25", "8", "15.25"],
        ["Dia", "7.5", "7.75", "15.25"],
    ];
    let mut c = String::new();
    for (j, row) in ROWS.iter().enumerate() {
        for (i, cell) in row.iter().enumerate() {
            c += &format!("BT /F1 12 Tf {} {} Td ({cell}) Tj ET\n", 55 + 110 * i, 400 - 30 * j);
        }
    }
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 794 496] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{c}\nendstream", c.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
    ])
}

/// The worksheet and its strings, read back from the export's zip.
fn parts(xlsx: &[u8]) -> (String, String) {
    (
        part(xlsx, "xl/worksheets/sheet1.xml").expect("no xl/worksheets/sheet1.xml in the export"),
        part(xlsx, "xl/sharedStrings.xml").expect("no xl/sharedStrings.xml in the export"),
    )
}

#[test]
fn excel_export_writes_the_table() {
    let path = std::env::temp_dir().join(format!("reader-export-excel-{}.pdf", std::process::id()));
    std::fs::write(&path, timesheet()).unwrap();
    let doc = Document::open(&path).unwrap();
    let cancel = CancelToken::new();
    let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
    let mut xlsx = Vec::new();
    let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx);
    let _ = std::fs::remove_file(&path);
    let report = report.unwrap();
    assert!(xlsx.starts_with(b"PK\x03\x04"), "the export is not a zip: {} bytes", xlsx.len());
    assert_eq!(report.tables.len(), 1, "the timesheet was not read as one table: {report:?}");
    let (sheet, strings) = parts(&xlsx);
    assert!(sheet.contains("dimension ref=\"A1:D5\""), "the sheet is not the table's 5 rows by 4 columns: {sheet}");
    for want in ["Name", "Mon", "Tue", "Total", "Ada", "Bo", "Cy", "Dia"] {
        assert!(strings.contains(&format!("<t>{want}</t>")), "the sheet lost {want}: {strings}");
    }
    for want in ["<v>7.75</v>", "<v>15.25</v>", "<v>15.5</v>"] {
        assert!(sheet.contains(want), "the numbers aren't numbers: {sheet}");
    }
}

/// One export part by name, when the workbook has it.
fn part(xlsx: &[u8], name: &str) -> Option<String> {
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(xlsx)).expect("the export is not a zip");
    let mut file = zip.by_name(name).ok()?;
    let mut s = String::new();
    std::io::Read::read_to_string(&mut file, &mut s).unwrap();
    Some(s)
}

fn decode_xml(s: &str) -> String {
    s.replace("&quot;", "\"")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn between<'a>(s: &'a str, open: &str, close: &str) -> Option<&'a str> {
    let i = s.find(open)? + open.len();
    let j = s[i..].find(close)? + i;
    Some(&s[i..j])
}

fn attr_in(tag: &str, name: &str) -> Option<String> {
    let needle = format!(" {name}=\"");
    let i = tag.find(&needle)? + needle.len();
    let end = tag[i..].find('"')? + i;
    Some(tag[i..end].to_string())
}

/// The workbook's sheet, strings, styles and comments, read back from the export's zip.
struct Book {
    sheet: String,
    strings: String,
    styles: String,
    comments: Option<String>,
}

impl Book {
    fn new(xlsx: &[u8]) -> Self {
        Self {
            sheet: part(xlsx, "xl/worksheets/sheet1.xml").expect("no sheet1.xml"),
            strings: part(xlsx, "xl/sharedStrings.xml").expect("no sharedStrings.xml"),
            styles: part(xlsx, "xl/styles.xml").expect("no styles.xml"),
            comments: part(xlsx, "xl/comments1.xml"),
        }
    }

    fn cell(&self, r: &str) -> String {
        let needle = format!("<c r=\"{r}\"");
        let i = self.sheet.find(&needle).unwrap_or_else(|| panic!("no cell {r}: {}", self.sheet));
        let rest = &self.sheet[i..];
        let open_end = rest.find('>').unwrap();
        if rest.as_bytes()[open_end - 1] == b'/' {
            return rest[..open_end + 1].to_string();
        }
        rest[..rest.find("</c>").unwrap() + 4].to_string()
    }

    fn is_text(&self, r: &str) -> bool {
        let c = self.cell(r);
        let open = &c[..c.find('>').unwrap()];
        attr_in(open, "t").as_deref() == Some("s")
    }

    fn number(&self, r: &str) -> String {
        let c = self.cell(r);
        between(&c, "<v>", "</v>").unwrap_or_else(|| panic!("no numeric value in {c}")).to_string()
    }

    fn shared(&self, idx: usize) -> String {
        let si = self.strings.split("<si>").skip(1).nth(idx).unwrap_or_else(|| panic!("no shared string {idx}"));
        let si = si.split("</si>").next().unwrap();
        let start = si.find("<t").expect("shared string without text") + 2;
        let body = &si[si[start..].find('>').expect("unclosed <t") + start + 1..];
        let end = body.find("</t>").expect("unclosed </t>");
        decode_xml(&body[..end])
    }

    /// The text of the comment bound to cell `r`, decoded from its XML.
    fn comment(&self, r: &str) -> String {
        let xml = self.comments.as_deref().expect("no comments1.xml in the export");
        let needle = format!("<comment ref=\"{r}\"");
        let i = xml.find(&needle).unwrap_or_else(|| panic!("no comment on {r}: {xml}"));
        let rest = &xml[i..];
        let end = rest.find("</comment>").expect("unclosed comment") + "</comment>".len();
        decode_xml(&rest[..end])
    }

    /// A cell's format code, through its style index, cellXfs and numFmts.
    fn format(&self, r: &str) -> String {
        let c = self.cell(r);
        let open = &c[..c.find('>').unwrap()];
        let idx: usize = attr_in(open, "s").expect("cell has no style").parse().unwrap();
        let xfs_start = self.styles.find("<cellXfs").expect("styles without cellXfs");
        let xfs_end = self.styles[xfs_start..].find("</cellXfs>").expect("unclosed cellXfs") + xfs_start;
        let xfs = &self.styles[xfs_start..xfs_end];
        let xf = xfs.split("<xf").skip(1).nth(idx).unwrap_or_else(|| panic!("no xf {idx} in {xfs}"));
        let num_fmt_id = attr_in(xf, "numFmtId").expect("xf without numFmtId");
        if let Some(start) = self.styles.find("<numFmts") {
            let end = self.styles[start..].find("</numFmts>").unwrap() + start;
            for nf in self.styles[start..end].split("<numFmt").skip(1) {
                if attr_in(nf, "numFmtId").as_deref() == Some(num_fmt_id.as_str()) {
                    return decode_xml(&attr_in(nf, "formatCode").expect("numFmt without formatCode"));
                }
            }
        }
        format!("builtin:{num_fmt_id}")
    }
}

fn row(label: &str, amount: &str) -> Vec<Vec<String>> {
    vec![vec![label.to_string()], vec![amount.to_string()]]
}

fn detached_row(label: &str, sign: &str, amount: &str) -> Vec<Vec<String>> {
    vec![vec![label.to_string()], vec![sign.to_string(), amount.to_string()]]
}

fn pdf_hex(s: &str) -> String {
    let mut out = String::new();
    for ch in s.chars() {
        let b = match ch {
            '\u{202f}' => 0x81,
            '€' => 0x80,
            '†' => 0x86,
            '\u{a0}' => 0xa0,
            '£' => 0xa3,
            '¥' => 0xa5,
            c if c.is_ascii() => c as u8,
            _ => panic!("unmapped PDF character {ch:?}"),
        };
        out += &format!("{b:02X}");
    }
    format!("<{out}>")
}

fn pdf_width(s: &str) -> f32 {
    let em: f32 = s
        .chars()
        .map(|c| match c {
            '(' | ')' | '-' | ',' | '.' | ' ' => 0.333,
            _ => 0.556,
        })
        .sum();
    em * 12.0
}

fn to_unicode_cmap() -> String {
    let mut pairs: Vec<(u8, u32)> = (0x20u8..=0x7e).map(|b| (b, b as u32)).collect();
    pairs.extend([(0x80, 0x20AC), (0x81, 0x202F), (0x86, 0x2020), (0xa0, 0x00A0), (0xa3, 0x00A3), (0xa5, 0x00A5)]);
    let mut s = String::from(
        "/CIDInit /ProcSet findresource begin\n12 dict begin\nbegincmap\n/CIDSystemInfo << /Registry (Adobe) /Ordering (UCS) /Supplement 0 >> def\n/CMapName /Adobe-Identity-UCS def\n/CMapType 2 def\n1 begincodespacerange\n<00> <FF>\nendcodespacerange\n",
    );
    for chunk in pairs.chunks(100) {
        s += &format!("{} beginbfchar\n", chunk.len());
        for (b, u) in chunk {
            s += &format!("<{b:02X}> <{u:04X}>\n");
        }
        s += "endbfchar\n";
    }
    s += "endcmap\nCMapName currentdict /CMap defineresource pop\nend\nend\n";
    s
}

/// A borderless two-column table encoded through a WinAnsi font (F1), plus a ToUnicode font (F2)
/// for cells carrying the narrow no-break space. PDF text normalization maps NBSP/NNBSP to ASCII
/// spaces before table assembly.
fn pdf_table(rows: &[Vec<Vec<String>>]) -> Vec<u8> {
    let mut content = String::new();
    for (j, r) in rows.iter().enumerate() {
        let y = 740.0 - 24.0 * j as f32;
        for (i, cell) in r.iter().enumerate() {
            let mut x = if i == 0 { 40.0 } else { 300.0 };
            for fragment in cell {
                let font = if fragment.contains('\u{202f}') { "F2" } else { "F1" };
                content += &format!("BT /{font} 12 Tf {x:.2} {y:.2} Td {} Tj ET\n", pdf_hex(fragment));
                x += pdf_width(fragment) + 8.0;
            }
        }
    }
    let cmap = to_unicode_cmap();
    let stream = |s: &str| format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len());
    pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> >>".into(),
        stream(&content),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode 7 0 R >>".into(),
        stream(&cmap),
    ])
}

fn export_book(tag: &str, rows: &[Vec<Vec<String>>]) -> Book {
    let path = std::env::temp_dir().join(format!("reader-export-excel-{tag}-{}.pdf", std::process::id()));
    std::fs::write(&path, pdf_table(rows)).unwrap();
    let doc = Document::open(&path).unwrap();
    let cancel = CancelToken::new();
    let opts = Options { format: Format::Xlsx, sheets: Sheets::Table, ..Default::default() };
    let mut xlsx = Vec::new();
    let report = export(&doc, &[0], &opts, None, &cancel, &mut xlsx).unwrap();
    let _ = std::fs::remove_file(&path);
    assert_eq!(report.tables.len(), 1, "expected one table for {tag}: {report:?}");
    Book::new(&xlsx)
}

#[test]
fn excel_export_parses_parenthesized_amounts_in_dot_decimal_tables() {
    let rows = vec![
        row("Item", "Amount"),
        row("prefix space", "$ (21,998)"),
        detached_row("detached sign", "$", "(21,998)"),
        row("prefix tight", "$(123)"),
        row("suffix space", "(123) $"),
        row("suffix tight", "(123)$"),
        row("pound parens", "£(50.25)"),
        row("paren currency", "($123)"),
        row("plain parens", "(123)"),
        row("nb space", "$\u{a0}(21,998)"),
        row("nnb space", "$\u{202f}(21,998)"),
        row("prefix note", "$ (21,998)*"),
        row("suffix note", "(123) $*"),
        row("dagger note", "$(123)†"),
        row("positive", "$123"),
        row("minus prefix", "-$123"),
        row("minus after dollar", "$-123"),
        row("yen parens", "¥(50)"),
        row("percent parens", "(12%)"),
        row("zero parens", "$ (0)"),
        row("nnb note", "$\u{202f}(21,998)*"),
    ];
    let book = export_book("dot-parens", &rows);
    for (r, want, format) in [
        ("B2", "-21998", "\"$\"#,##0;(\"$\"#,##0)"),
        ("B3", "-21998", "\"$\"#,##0;(\"$\"#,##0)"),
        ("B4", "-123", "\"$\"0;(\"$\"0)"),
        ("B5", "-123", "0\" $\";(0\" $\")"),
        ("B6", "-123", "0\" $\";(0\" $\")"),
        ("B7", "-50.25", "\"£\"0.00;(\"£\"0.00)"),
        ("B8", "-123", "\"$\"0;(\"$\"0)"),
        ("B9", "-123", "0;(0)"),
        ("B10", "-21998", "\"$\"#,##0;(\"$\"#,##0)"),
        ("B11", "-21998", "\"$\"#,##0;(\"$\"#,##0)"),
        ("B12", "-21998", "\"$\"#,##0;(\"$\"#,##0)"),
        ("B13", "-123", "0\" $\";(0\" $\")"),
        ("B14", "-123", "\"$\"0;(\"$\"0)"),
        ("B15", "123", "\"$\"0"),
        ("B16", "-123", "\"$\"0"),
        ("B17", "-123", "\"$\"0"),
        ("B18", "-50", "\"¥\"0;(\"¥\"0)"),
        ("B19", "-0.12", "0%;(0%)"),
        ("B20", "0", "\"$\"0;(\"$\"0)"),
        ("B21", "-21998", "\"$\"#,##0;(\"$\"#,##0)"),
    ] {
        assert!(!book.is_text(r), "cell {r} should be numeric: {}", book.cell(r));
        assert_eq!(book.number(r), want, "cell {r}");
        assert_eq!(book.format(r), format, "cell {r} format");
    }
    assert!(book.comments.is_some(), "footnote markers should leave notes");
    for (r, note) in [
        ("B12", "Marked * in the document: $ (21,998)*"),
        ("B13", "Marked * in the document: (123) $*"),
        ("B14", "Marked † in the document: $(123)†"),
        ("B21", "Marked * in the document: $ (21,998)*"),
    ] {
        let comment = book.comment(r);
        assert!(comment.contains(note), "cell {r} missing note {note:?}: {comment}");
    }
    assert!(!book.cell("B20").contains("-0"), "zero should not be written as -0: {}", book.cell("B20"));
}

#[test]
fn excel_export_parses_parenthesized_amounts_in_comma_decimal_tables() {
    let rows = vec![
        row("Item", "Amount"),
        row("prefix space", "€ (1.234,50)"),
        row("suffix space", "(1.234,50) €"),
        row("nnb suffix", "(1.234,50)\u{202f}€"),
        row("prefix note", "€ (1.234,50)*"),
    ];
    let book = export_book("comma-parens", &rows);
    for (r, format) in [
        ("B2", "\"€\"#,##0.00;(\"€\"#,##0.00)"),
        ("B3", "#,##0.00\" €\";(#,##0.00\" €\")"),
        ("B4", "#,##0.00\" €\";(#,##0.00\" €\")"),
        ("B5", "\"€\"#,##0.00;(\"€\"#,##0.00)"),
    ] {
        assert!(!book.is_text(r), "cell {r} should be numeric: {}", book.cell(r));
        assert_eq!(book.number(r), "-1234.5", "cell {r}");
        assert_eq!(book.format(r), format, "cell {r} format");
    }
    let comment = book.comment("B5");
    assert!(comment.contains("Marked * in the document: € (1.234,50)*"), "missing comma note on B5: {comment}");
}

#[test]
fn excel_export_keeps_malformed_amounts_as_text() {
    let reject = [
        "$$123", "$123$", "$123€", "$(€123)", "((123))", "$(123)$", "$(123", "123)", "(-123)", "-(123)", "$-(123)",
        "-$(123)", "$(-123)", "($-123)", "(-$123)", "($123)$", "()", "$()", "($)", "$12%", "--123", "-$-123",
        "$$1.234,50", "$1.234,50$",
    ];
    let mut rows = vec![row("Item", "Amount"), row("comma thousands", "$1,234")];
    for (i, s) in reject.iter().enumerate() {
        rows.push(row(&format!("reject {}", i + 1), s));
    }
    let book = export_book("reject-parens", &rows);
    assert!(!book.is_text("B2"), "cell B2 should be numeric: {}", book.cell("B2"));
    assert_eq!(book.number("B2"), "1234", "comma thousands in a dot table");
    assert_eq!(book.format("B2"), "\"$\"#,##0", "comma thousands format");
    for (i, s) in reject.iter().enumerate() {
        let r = format!("B{}", i + 3);
        assert!(book.is_text(&r), "cell {r} for {s:?} should stay text: {}", book.cell(&r));
        let idx: usize = book.number(&r).parse().unwrap();
        assert_eq!(book.shared(idx), *s, "cell {r} text changed");
    }
}

type TableRows = Vec<Vec<Vec<String>>>;

/// A multi-page borderless table PDF: one table per page, columns at 40, 220, 360 and 500,
/// with an optional catalog `/Lang`.
fn pdf_table_pages(pages: &[TableRows], lang: Option<&str>) -> Vec<u8> {
    let pages: Vec<(TableRows, Vec<&str>)> = pages.iter().map(|rows| (rows.clone(), Vec::new())).collect();
    pdf_table_and_prose_pages(&pages, lang)
}

/// A multi-page borderless table PDF with prose lines below each page's table, columns at 40,
/// 220, 360 and 500, and an optional catalog `/Lang`.
fn pdf_table_and_prose_pages(pages: &[(TableRows, Vec<&str>)], lang: Option<&str>) -> Vec<u8> {
    let stream = |s: &str| format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len());
    let mut contents = Vec::new();
    for (rows, prose) in pages {
        let mut content = String::new();
        for (j, r) in rows.iter().enumerate() {
            let y = 740.0 - 24.0 * j as f32;
            for (i, cell) in r.iter().enumerate() {
                let mut x = if i == 0 { 40.0 } else { 220.0 + 140.0 * (i - 1) as f32 };
                for fragment in cell {
                    let font = if fragment.contains('\u{202f}') { "F2" } else { "F1" };
                    content += &format!("BT /{font} 12 Tf {x:.2} {y:.2} Td {} Tj ET\n", pdf_hex(fragment));
                    x += pdf_width(fragment) + 8.0;
                }
            }
        }
        for (k, &line) in prose.iter().enumerate() {
            let y = 120.0 - 20.0 * k as f32;
            content += &format!("BT /F1 12 Tf 40.00 {y:.2} Td {} Tj ET\n", pdf_hex(line));
        }
        contents.push(content);
    }
    let n = pages.len();
    let page_ids: Vec<usize> = (0..n).map(|k| 3 + k).collect();
    let content_ids: Vec<usize> = (0..n).map(|k| 3 + n + k).collect();
    let f1 = 3 + 2 * n;
    let f2 = f1 + 1;
    let cmap_id = f2 + 1;
    let kids = page_ids.iter().map(|id| format!("{id} 0 R")).collect::<Vec<_>>().join(" ");
    let lang_entry = lang.map(|l| format!(" /Lang ({l})")).unwrap_or_default();
    let mut objs = Vec::new();
    objs.push(format!("<< /Type /Catalog /Pages 2 0 R{lang_entry} >>"));
    objs.push(format!("<< /Type /Pages /Kids [{kids}] /Count {n} /MediaBox [0 0 612 792] /Resources << /Font << /F1 {f1} 0 R /F2 {f2} 0 R >> >> >>"));
    for content_id in &content_ids {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /Contents {content_id} 0 R >>"));
    }
    for content in &contents {
        objs.push(stream(content));
    }
    objs.push("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".into());
    objs.push(format!("<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding /ToUnicode {cmap_id} 0 R >>"));
    objs.push(stream(&to_unicode_cmap()));
    pdf(&objs)
}

fn grid_row(cells: &[&str]) -> Vec<Vec<String>> {
    cells.iter().map(|c| vec![(*c).to_string()]).collect()
}

fn export_pages_book(tag: &str, bytes: &[u8], pages: &[usize]) -> Book {
    let path = std::env::temp_dir().join(format!("reader-export-excel-{tag}-{}.pdf", std::process::id()));
    std::fs::write(&path, bytes).unwrap();
    let doc = Document::open(&path).unwrap();
    let cancel = CancelToken::new();
    let opts = Options { format: Format::Xlsx, sheets: Sheets::Document, ..Default::default() };
    let mut xlsx = Vec::new();
    let report = export(&doc, pages, &opts, None, &cancel, &mut xlsx).unwrap();
    let _ = std::fs::remove_file(&path);
    assert!(!report.tables.is_empty(), "expected at least one table for {tag}: {report:?}");
    Book::new(&xlsx)
}

#[test]
fn excel_european_thousands_dot_table_exports_integers() {
    let rows = vec![
        grid_row(&["Item", "Amount"]),
        grid_row(&["Held", "14.261"]),
        grid_row(&["Cash", "270"]),
        grid_row(&["Total", "14.531"]),
        grid_row(&["Loss", "-5.556"]),
        grid_row(&["Capital", "3.070"]),
    ];
    let book = export_pages_book("euro-dot-thousands", &pdf_table_pages(&[rows], None), &[0]);
    for (r, want) in [("B2", "14261"), ("B3", "270"), ("B4", "14531"), ("B5", "-5556"), ("B6", "3070")] {
        assert!(!book.is_text(r), "cell {r} should be numeric: {}", book.cell(r));
        assert_eq!(book.number(r), want, "cell {r}");
    }
}

#[test]
fn excel_page_export_inherits_decimal_convention_from_the_document_sample() {
    for (tag, second, wants) in [
        (
            "sample-integer-dots",
            vec![grid_row(&["Item", "Amount"]), grid_row(&["Alpha", "14.261"]), grid_row(&["Beta", "270"]), grid_row(&["Gamma", "14.531"])],
            &["14261", "270", "14531"][..],
        ),
        (
            "sample-integer-dots-only",
            vec![grid_row(&["Item", "Amount"]), grid_row(&["Alpha", "3.070"]), grid_row(&["Beta", "11.718"])],
            &["3070", "11718"][..],
        ),
    ] {
        let first = vec![grid_row(&["Item", "Amount"]), grid_row(&["Alpha", "10,19"]), grid_row(&["Beta", "20,34"])];
        let bytes = pdf_table_pages(&[first, second], None);
        let single = export_pages_book(&format!("{tag}-single"), &bytes, &[1]);
        let full = export_pages_book(&format!("{tag}-full"), &bytes, &[0, 1]);
        for want in wants {
            let tag = format!("<v>{want}</v>");
            assert!(single.sheet.contains(&tag), "page 2 alone lost {want}: {}", single.sheet);
            assert!(full.sheet.contains(&tag), "full document lost {want}: {}", full.sheet);
        }
        assert!(!single.sheet.contains("<v>14.261</v>") && !single.sheet.contains("<v>3.07</v>"), "page 2 alone used a dot decimal: {}", single.sheet);
    }
}

#[test]
fn excel_english_thousands_comma_table_exports_integers() {
    let rows = vec![
        grid_row(&["Item", "Amount"]),
        grid_row(&["Alpha", "14,261"]),
        grid_row(&["Beta", "270"]),
        grid_row(&["Gamma", "14,531"]),
    ];
    let book = export_pages_book("english-comma-thousands", &pdf_table_pages(&[rows], None), &[0]);
    for (r, want) in [("B2", "14261"), ("B3", "270"), ("B4", "14531")] {
        assert!(!book.is_text(r), "cell {r} should be numeric: {}", book.cell(r));
        assert_eq!(book.number(r), want, "cell {r}");
    }
}

#[test]
fn excel_scientific_three_decimals_stay_decimals() {
    let rows = vec![
        grid_row(&["Item", "Amount"]),
        grid_row(&["Alpha", "0.867"]),
        grid_row(&["Beta", "1.234"]),
        grid_row(&["Gamma", "0.500"]),
    ];
    let book = export_pages_book("scientific-decimals", &pdf_table_pages(&[rows], None), &[0]);
    for (r, want) in [("B2", "0.867"), ("B3", "1.234"), ("B4", "0.5")] {
        assert!(!book.is_text(r), "cell {r} should be numeric: {}", book.cell(r));
        assert_eq!(book.number(r), want, "cell {r}");
    }

    let rows = vec![
        grid_row(&["Item", "Value", "Count"]),
        grid_row(&["Alpha", "1.234", "50"]),
        grid_row(&["Beta", "2.500", "100"]),
        grid_row(&["Gamma", "3.125", "150"]),
    ];
    let book = export_pages_book("scientific-with-counts", &pdf_table_pages(&[rows], None), &[0]);
    for (r, want) in [("B2", "1.234"), ("B3", "2.5"), ("B4", "3.125"), ("C2", "50"), ("C3", "100"), ("C4", "150")] {
        assert!(!book.is_text(r), "cell {r} should be numeric: {}", book.cell(r));
        assert_eq!(book.number(r), want, "cell {r}");
    }
}

#[test]
fn excel_catalog_lang_disambiguates_single_page_integer_dots() {
    let rows = vec![grid_row(&["Item", "Amount"]), grid_row(&["Capital", "3.070"]), grid_row(&["Reserve", "11.718"])];
    let german = export_pages_book("catalog-lang-de", &pdf_table_pages(std::slice::from_ref(&rows), Some("de-DE")), &[0]);
    for (r, want) in [("B2", "3070"), ("B3", "11718")] {
        assert!(!german.is_text(r), "cell {r} should be numeric: {}", german.cell(r));
        assert_eq!(german.number(r), want, "cell {r}");
    }
    let plain = export_pages_book("catalog-lang-none", &pdf_table_pages(&[rows], None), &[0]);
    assert_eq!(plain.number("B2"), "3.07", "without /Lang the dots default to decimals");
}

#[test]
fn excel_prose_detached_currency_disambiguates_integer_dots() {
    for (tag, prose) in [
        ("prose-fee", "The fee is € 12,50."),
        ("prose-year", "in 2024, € 12,50"),
        ("prose-tight", "€(1.234,50)"),
    ] {
        let rows = vec![
            grid_row(&["Item", "Amount"]),
            grid_row(&["Capital", "3.070"]),
            grid_row(&["Reserve", "11.718"]),
        ];
        let bytes = pdf_table_and_prose_pages(&[(rows, vec![prose])], None);
        let book = export_pages_book(tag, &bytes, &[0]);
        for (r, want) in [("B2", "3070"), ("B3", "11718")] {
            assert!(!book.is_text(r), "{tag} cell {r} should be numeric: {}", book.cell(r));
            assert_eq!(book.number(r), want, "{tag} cell {r}");
        }
    }
}

#[test]
fn excel_page_export_prefers_sampled_table_mark_over_prose() {
    let first = vec![
        grid_row(&["Item", "Amount"]),
        grid_row(&["Alpha", "10,19"]),
        grid_row(&["Beta", "20,34"]),
    ];
    let second = vec![
        grid_row(&["Item", "Amount"]),
        grid_row(&["Capital", "14.261"]),
        grid_row(&["Cash", "270"]),
    ];
    let bytes = pdf_table_and_prose_pages(&[(first, vec![]), (second, vec!["$1.50"])], None);
    let single = export_pages_book("table-mark-single", &bytes, &[1]);
    let full = export_pages_book("table-mark-full", &bytes, &[0, 1]);
    assert!(!single.is_text("B2"), "page 2 cell B2 should be numeric: {}", single.cell("B2"));
    assert_eq!(single.number("B2"), "14261", "page 2 alone");
    assert_eq!(single.number("B3"), "270", "page 2 alone");
    for book in [&single, &full] {
        assert!(book.sheet.contains("<v>14261</v>"), "missing 14261: {}", book.sheet);
        assert!(!book.sheet.contains("<v>14.261</v>"), "used a dot decimal: {}", book.sheet);
    }
}

#[test]
fn excel_accounting_parenthesized_european_currency_amounts() {
    let rows = vec![
        grid_row(&["Item", "Amount"]),
        grid_row(&["Capital", "€ (14.261)"]),
        grid_row(&["Fee", "€ 270"]),
        grid_row(&["Discount", "(270) €"]),
    ];
    let book = export_book("euro-accounting-parens", &rows);
    for (r, want, format) in [
        ("B2", "-14261", "\"€\"#,##0;(\"€\"#,##0)"),
        ("B3", "270", "\"€\"0"),
        ("B4", "-270", "0\" €\";(0\" €\")"),
    ] {
        assert!(!book.is_text(r), "cell {r} should be numeric: {}", book.cell(r));
        assert_eq!(book.number(r), want, "cell {r}");
        assert_eq!(book.format(r), format, "cell {r} format");
    }
}

#[test]
fn excel_catalog_lang_bcp47_edge_cases() {
    let rows = vec![
        grid_row(&["Item", "Amount"]),
        grid_row(&["Capital", "3.070"]),
        grid_row(&["Reserve", "11.718"]),
    ];
    for (tag, lang) in [("lang-de-latn-ch", "de-Latn-CH"), ("lang-es-mx", "es-MX")] {
        let book = export_pages_book(tag, &pdf_table_pages(std::slice::from_ref(&rows), Some(lang)), &[0]);
        assert_eq!(book.number("B2"), "3.07", "{lang} B2");
        assert_eq!(book.number("B3"), "11.718", "{lang} B3");
    }
}
