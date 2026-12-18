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
    let mut zip = zip::ZipArchive::new(std::io::Cursor::new(xlsx)).expect("the export is not a zip");
    let mut read = |name: &str| {
        let mut s = String::new();
        std::io::Read::read_to_string(&mut zip.by_name(name).unwrap_or_else(|_| panic!("no {name} in the export")), &mut s).unwrap();
        s
    };
    (read("xl/worksheets/sheet1.xml"), read("xl/sharedStrings.xml"))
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
