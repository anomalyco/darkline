//! The print-ready PDF: annotations by their Print flag (the screen unchanged), comments and
//! markups optional, form values drawn, interactive structure gone, the crop box as the page with
//! rotation baked in, pages laid out on paper, layers in their print state, the print
//! permission, pages as images, and edits printed as they are shown. Pixels are checked against
//! our own renders of the source; corpus files are checked with `qpdf --check` when it's there.

use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::{self, EditDoc, EncryptOptions, SaveOptions};
use reader_ops::print::{self, PrintOptions, PrintPermission, Scale, Sheet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use crate::common::Tmp;

fn pdf(objs: &[&str]) -> Vec<u8> {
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

fn stream(s: &str) -> String {
    format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len())
}

fn form(bbox: &str, s: &str) -> String {
    format!("<< /Type /XObject /Subtype /Form /BBox [{bbox}] /Length {} >>\nstream\n{s}\nendstream", s.len())
}

fn open(b: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(b.to_vec())), None, None).unwrap()
}

fn job(tmp: &Tmp, d: &EditDoc, o: &PrintOptions, name: &str) -> (PathBuf, print::PrintReport) {
    let out = tmp.path(name);
    let r = print::print_document(d, o, &out).unwrap();
    (out, r)
}

fn render(doc: &Document, page: usize, scale: f32, annotations: bool) -> reader_core::Bitmap {
    let mut req = RenderRequest::page(page, scale);
    req.annotations = annotations;
    doc.render(&req, &CancelToken::new()).unwrap()
}

fn px(b: &reader_core::Bitmap, x: u32, y: u32) -> [u8; 3] {
    let i = ((y * b.width + x) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

/// What a job's bytes must not hold (no object streams in a job, so keys are plain text).
fn assert_clean(path: &Path) {
    let b = std::fs::read(path).unwrap();
    for key in ["/Annots", "/AcroForm", "/JavaScript", "/OpenAction", "/Outlines", "/StructTreeRoot", "/EmbeddedFiles", "/Rotate", "/CropBox", "/ObjStm"] {
        assert!(!b.windows(key.len()).any(|w| w == key.as_bytes()), "{key} in the job");
    }
    if let Ok(o) = std::process::Command::new("qpdf").arg("--check").arg(path).output() {
        assert!(o.status.success(), "qpdf --check: {}", String::from_utf8_lossy(&o.stdout));
    }
}

/// A 400 x 300 media box cropped to [50 40 350 240] (300 x 200), turned 90°, with UserUnit 2:
/// shown 400 x 600 pt. Content: a red block in the crop's lower-left, a blue one outside it.
fn turned() -> Vec<u8> {
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 /Rotate 90 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 300] /CropBox [50 40 350 240] /UserUnit 2 /Contents 4 0 R /Annots [5 0 R] >>".into(),
        stream("1 0 0 rg 50 40 60 30 re f 0 0 1 rg 0 0 40 30 re f 0 g 200 100 m 300 200 l S"),
        "<< /Type /Annot /Subtype /Square /F 4 /Rect [250 180 290 220] /AP << /N 6 0 R >> >>".into(),
        form("0 0 40 40", "0 1 0 rg 0 0 40 40 re f"),
    ];
    pdf(&objs.iter().map(String::as_str).collect::<Vec<_>>())
}

fn pages_land_on_the_paper_turned_and_scaled_once() {
    let tmp = Tmp::new("print-pages_land_on_the_paper_turned_and_scaled_once");
    // A landscape page on Letter: turned, at its size; a page twice Letter's size: shrunk.
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 792 612] /Contents 4 0 R >>".into(),
        stream("1 0 0 rg 0 0 100 612 re f"),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1224 1584] /Contents 6 0 R >>".into(),
        stream("0 0 1 rg 0 0 1224 1584 re f"),
    ];
    let d = open(&pdf(&objs.iter().map(String::as_str).collect::<Vec<_>>()));
    let mut sheet = Sheet::new(612.0, 792.0);
    sheet.margins = [18.0; 4];
    let o = PrintOptions { pages: vec![1, 0], sheet: Some(sheet), ..PrintOptions::all(2) };
    let (out, r) = job(&tmp, &d, &o, "sheet.pdf");
    assert_eq!(r.pages, 2);
    assert_clean(&out);
    let p = Document::open(&out).unwrap();
    for i in 0..2 {
        let s = p.page_size(i).unwrap();
        assert_eq!((s.w, s.h), (612.0, 792.0), "every page is the paper");
    }
    // Page 2 first, shrunk to the printable area: it fits by width (576 / 1224), from 18 pt in.
    let b = render(&p, 0, 1.0, false);
    assert_eq!(px(&b, 19, 396), [0, 0, 255]);
    assert_eq!(px(&b, 17, 396), [255, 255, 255]);
    assert_eq!(px(&b, 306, 20), [255, 255, 255], "centred in height");
    // Page 1, turned counter-clockwise: its left edge (red) is now the paper's bottom.
    let b = render(&p, 1, 1.0, false);
    assert_eq!(px(&b, 306, 780), [255, 0, 0]);
    assert_eq!(px(&b, 306, 600), [255, 255, 255]);
    // Actual size centres a large page on the paper; Fit fills the printable area.
    let o = PrintOptions { pages: vec![1], sheet: Some(Sheet { scale: Scale::Fit, ..sheet }), ..PrintOptions::all(2) };
    let (out, _) = job(&tmp, &d, &o, "fit.pdf");
    let b = render(&Document::open(&out).unwrap(), 0, 1.0, false);
    assert_eq!(px(&b, 19, 396), [0, 0, 255]);
    let o = PrintOptions { pages: vec![1], sheet: Some(Sheet { scale: Scale::Actual, ..sheet }), ..PrintOptions::all(2) };
    let (out, _) = job(&tmp, &d, &o, "actual.pdf");
    let b = render(&Document::open(&out).unwrap(), 0, 1.0, false);
    assert!(b.data.as_chunks::<4>().0.iter().all(|p| p[..3] == [0, 0, 255]), "a page larger than the paper at its size covers it");
}

fn encrypted(print: bool, high: bool) -> Vec<u8> {
    let d = open(&turned());
    let e = EncryptOptions { user_password: String::new(), owner_password: "owner".into(), print, print_high_quality: high, modify: true, copy: true, annotate: true, fill_forms: true, accessibility: true, assemble: true, encrypt_metadata: true };
    d.to_bytes(&SaveOptions { encrypt: Some(e), ..Default::default() }).unwrap()
}

fn the_print_permission_is_honoured() {
    let tmp = Tmp::new("print-the_print_permission_is_honoured");
    let no = open(&encrypted(false, false));
    assert_eq!(print::permission(&no), PrintPermission::Denied);
    assert!(print::print_document(&no, &PrintOptions::all(1), &tmp.path("denied.pdf")).is_err());
    let low = open(&encrypted(true, false));
    assert_eq!(print::permission(&low), PrintPermission::LowQuality);
    let (out, r) = job(&tmp, &low, &PrintOptions::all(1), "low.pdf");
    assert_eq!((r.image_pages, r.image_dpi), (1, Some(print::LOW_QUALITY_DPI)));
    assert_clean(&out);
    let full = open(&encrypted(true, true));
    assert_eq!(print::permission(&full), PrintPermission::Allowed);
    let (out, r) = job(&tmp, &full, &PrintOptions::all(1), "full.pdf");
    assert_eq!(r.image_pages, 0);
    assert!(!std::fs::read(&out).unwrap().windows(8).any(|w| w == b"/Encrypt"), "the job is decrypted");
}

fn ap_less_printable_markups_print_like_render() {
    let tmp = Tmp::new("print-ap_less_printable_markups");
    // Isolated needs_rewrite checks: an /AP-less printable markup triggers rewrite, whereas an
    // /AP-less printable Screen (media) does not.
    let only_square = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [4 0 R] >>",
        "<< /Type /Annot /Subtype /Square /F 4 /Rect [20 20 80 80] /IC [1 0 0] >>",
    ]);
    assert_eq!(print::needs_rewrite(&open(&only_square)), Some("annotations that print"));
    let only_screen = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [4 0 R] >>",
        "<< /Type /Annot /Subtype /Screen /F 4 /Rect [20 20 80 80] /A << /S /Rendition >> >>",
    ]);
    assert_eq!(print::needs_rewrite(&open(&only_screen)), None);

    // Dark horizontal bar at y=150..180 covered by a borderless white /AP-less /Square (using
    // 4-element /Border with dash array and indirect /Subtype), plus Circle, zero-height Line,
    // Ink, Highlight (dummy zero-area /Rect), point-anchored Text note, FreeText with `\r\n` CRLF
    // line break (direct dict in /Annots), huge-coordinate Circle/Square overflow guards, and
    // media/non-print/empty-/AP guards.
    let huge_1e308 = format!("1{}", "0".repeat(308));
    let huge_15e307 = format!("15{}", "0".repeat(307));
    let huge_1e306 = format!("1{}", "0".repeat(306));
    let huge_2e306 = format!("2{}", "0".repeat(306));
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents 4 0 R /Annots [5 0 R 6 0 R 7 0 R 8 0 R 9 0 R 10 0 R << /Type /Annot /Subtype /FreeText /F 4 /Rect [20 15 160 65] /Contents (LINE1\\r\\nLINE2) /DA (/Helv 12 Tf 0 0 0 rg) /BS << /W 1 >> >> 11 0 R 12 0 R 13 0 R 15 0 R 16 0 R] >>".into(),
        stream("0 g 20 150 200 30 re f"),
        // Printable /AP-less white borderless Square (4-element /Border with dash array, indirect /Subtype).
        "<< /Type /Annot /Subtype 14 0 R /F 4 /Rect [20 150 220 180] /C [0 0 0] /IC [1 1 1] /Border [0 0 0 [3 2]] >>".into(),
        // Printable /AP-less filled Circle.
        "<< /Type /Annot /Subtype /Circle /F 4 /Rect [20 80 80 140] /C [0 0 0] /IC [1 0 0] /BS << /W 1 >> >>".into(),
        // Printable /AP-less horizontal Line with zero-height /Rect.
        "<< /Type /Annot /Subtype /Line /F 4 /Rect [100 105 200 105] /L [105 105 195 105] /C [0 0 1] /BS << /W 4 >> >>".into(),
        // Printable /AP-less Ink.
        "<< /Type /Annot /Subtype /Ink /F 4 /Rect [210 80 280 140] /InkList [[220 110 270 110]] /C [0 0.7 0] /BS << /W 4 >> >>".into(),
        // Printable /AP-less Highlight with dummy zero-area /Rect.
        "<< /Type /Annot /Subtype /Highlight /F 4 /Rect [0 0 0 0] /QuadPoints [20 240 140 240 20 210 140 210] /C [1 1 0] >>".into(),
        // Printable /AP-less point-anchored sticky note (/Text) with zero-area /Rect.
        "<< /Type /Annot /Subtype /Text /F 4 /Rect [20 285 20 285] /C [1 0.8 0] >>".into(),
        // Non-print markup (no F=4): must NOT print.
        "<< /Type /Annot /Subtype /Square /F 0 /Rect [240 20 280 60] /IC [1 0 1] >>".into(),
        // /AP-less Screen media annotation (PR #150): must NOT print.
        "<< /Type /Annot /Subtype /Screen /F 4 /Rect [240 210 280 250] /A << /S /Rendition >> >>".into(),
        // Empty /AP dict present (matches hayro-interpret): must NOT synthesize fallback.
        "<< /Type /Annot /Subtype /Square /F 4 /Rect [160 210 200 250] /IC [0 1 1] /AP << >> >>".into(),
        "/Square".into(),
        // Extreme finite coordinates that overflow ellipse midpoints or `edit::real`: must skip cleanly.
        format!("<< /Type /Annot /Subtype /Circle /F 4 /Rect [{huge_1e308} 0 {huge_15e307} 100] /IC [1 0 0] >>"),
        format!("<< /Type /Annot /Subtype /Square /F 4 /Rect [{huge_1e306} 0 {huge_2e306} 100] /IC [1 0 0] >>"),
    ];
    let raw = pdf(&objs.iter().map(String::as_str).collect::<Vec<_>>());
    let d = open(&raw);

    let (out, r) = job(&tmp, &d, &PrintOptions::all(1), "apless.pdf");
    assert_clean(&out);
    let out_bytes = std::fs::read(&out).unwrap();
    assert!(!out_bytes.windows(3).any(|w| w == b"inf"), "extreme-coord annotations must not emit `inf`");
    assert_eq!(r.annotations, 7, "all 7 printable /AP-less markups should flatten");
    assert_eq!(r.annotations_skipped, 5, "no-print, Screen, empty-/AP, and extreme-coord markups must stay skipped");

    let source = Document::from_bytes(raw, None).unwrap();
    let printed = Document::open(&out).unwrap();
    let rb = render(&source, 0, 1.0, true);
    let pb = render(&printed, 0, 1.0, false);
    // Borderless white Square covered the black bar cleanly (including its edge at y=150 -> px y=150).
    assert_eq!(px(&pb, 100, 135), [255, 255, 255], "white Square must cover black bar on print");
    assert_eq!(px(&pb, 100, 149), [255, 255, 255], "borderless /Border [0 0 0 [3 2]] must draw no stroke");
    // Red Circle centre at (50, 300 - 110 = 190).
    assert_eq!(px(&pb, 50, 190), [255, 0, 0], "red Circle must print");
    // Blue zero-height-rect Line at (150, 300 - 105 = 195).
    assert_eq!(px(&pb, 150, 195), [0, 0, 255], "zero-height-rect blue Line must print");
    // Green Ink at (245, 300 - 110 = 190).
    assert!(px(&pb, 245, 190)[1] > 150 && px(&pb, 245, 190)[0] < 30, "green Ink must print");
    // Yellow Highlight (dummy /Rect [0 0 0 0]) at (80, 300 - 225 = 75).
    assert_eq!(px(&pb, 80, 75), [255, 255, 0], "dummy-rect yellow Highlight must print");
    // Point-anchored sticky note icon at [20..40, 265..285] -> pixel y 15..35.
    let note_ink = (22..38).any(|x| (17..33).any(|y| px(&pb, x, y) != [255, 255, 255]));
    assert!(note_ink, "point-anchored /Text note icon must print");
    // FreeText box [20 15 160 65] -> pixel y 235..285: both `\r\n`-separated lines must paint ink
    // in the two adjacent line bands (and NOT in the double-spaced 3rd-line band) on render & print.
    for (label, bmp) in [("render", &rb), ("print", &pb)] {
        let line1_ink = (23..75).any(|x| (239..249).any(|y| px(bmp, x, y) != [255, 255, 255]));
        let line2_ink = (23..75).any(|x| (252..263).any(|y| px(bmp, x, y) != [255, 255, 255]));
        let line3_ink = (23..75).any(|x| (266..277).any(|y| px(bmp, x, y) != [255, 255, 255]));
        assert!(line1_ink && line2_ink && !line3_ink, "FreeText CRLF line break must render two adjacent lines on {label}");
    }
    // Non-print Square, Screen, and empty-/AP Square remain blank white.
    assert_eq!(px(&pb, 260, 260), [255, 255, 255], "no-print Square must not print");
    assert_eq!(px(&pb, 260, 70), [255, 255, 255], "AP-less Screen must not print");
    assert_eq!(px(&pb, 180, 70), [255, 255, 255], "empty /AP Square must not synthesize fallback");

    // With markups=false, none of the markups print.
    let no_mk = PrintOptions { markups: false, ..PrintOptions::all(1) };
    let (out_nomk, r_nomk) = job(&tmp, &d, &no_mk, "apless-nomk.pdf");
    assert_eq!(r_nomk.annotations, 0);
    let pb_nomk = render(&Document::open(&out_nomk).unwrap(), 0, 1.0, false);
    assert_eq!(px(&pb_nomk, 100, 135), [0, 0, 0], "markups=false leaves underlying bar uncovered");

    // Parity on degenerate/invisible markups: oversized /RD, zero-width /Line and /Ink, sub-5e-5
    // stroke width, and FreeText border with rh <= w must draw nothing on both render and print.
    let edge_pdf = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R /AcroForm << /DR << /Font << /MacF << /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /MacRomanEncoding >> >> >> >> >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Annots [4 0 R 5 0 R 6 0 R 7 0 R 8 0 R] >>",
        "<< /Type /Annot /Subtype /Square /F 4 /Rect [10 10 90 90] /RD [50 0 50 0] /IC [1 0 0] /BS << /W 1 >> >>",
        "<< /Type /Annot /Subtype /Line /F 4 /Rect [10 110 90 120] /L [10 115 90 115] /C [1 0 0] /BS << /W 0 >> >>",
        "<< /Type /Annot /Subtype /Ink /F 4 /Rect [10 130 90 140] /InkList [[10 135 90 135]] /C [1 0 0] /BS << /W 0.00001 >> >>",
        "<< /Type /Annot /Subtype /FreeText /F 4 /Rect [10 150 90 160] /C [1 0 0] /BS << /W 10 >> >>",
        r"<< /Type /Annot /Subtype /FreeText /F 4 /Rect [110 10 190 50] /Contents (\240) /DA (/MacF 12 Tf 0 0 0 rg) >>",
    ]);
    let edge_doc = open(&edge_pdf);
    let (edge_out, edge_r) = job(&tmp, &edge_doc, &PrintOptions::all(1), "apless-edge.pdf");
    assert_eq!(edge_r.annotations, 1, "only non-empty FreeText should flatten");
    let edge_rb = render(&Document::from_bytes(edge_pdf, None).unwrap(), 0, 1.0, true);
    let edge_pb = render(&Document::open(&edge_out).unwrap(), 0, 1.0, false);
    for (label, bmp) in [("render", &edge_rb), ("print", &edge_pb)] {
        let left_ink = (0..100).any(|x| (0..200).any(|y| px(bmp, x, y) != [255, 255, 255]));
        assert!(!left_ink, "oversized /RD, zero/sub-5e-5 stroke, and oversized FreeText border must paint nothing on {label}");
    }
    // MacRoman FreeText euro must not emit raw 0x80 (which is Ä in MacRoman) on either render or print.
    assert_eq!(edge_rb.data, edge_pb.data, "MacRoman FreeText render/print pixels must match");
}

/// Print layout: pages land on the paper turned and scaled once; the print permission is honoured.
#[test]
fn print_layout() {
    let cases: &[(&str, fn())] = &[
        ("pages_land_on_the_paper_turned_and_scaled_once", pages_land_on_the_paper_turned_and_scaled_once),
        ("the_print_permission_is_honoured", the_print_permission_is_honoured),
        ("ap_less_printable_markups_print_like_render", ap_less_printable_markups_print_like_render),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}


#[test]
fn print_spool_validation_and_resolution() {
    use reader_ops::print::spool::{
        ColorMode, Duplex, PaperInfo, PrinterTarget, ResolvedPaper, ResolvedTray, SpoolError, SpoolErrorKind, SpoolOptions, TrayInfo, parse_paper_points, resolve_paper,
        resolve_tray, sanitize_title, standard_paper_id,
    };
    assert_eq!(Duplex::Long.to_string(), "long");
    assert_eq!(ColorMode::Monochrome.to_string(), "monochrome");
    assert_eq!(reader_core::Error::from(SpoolError::not_found("missing")).kind, reader_core::ErrorKind::InvalidArgument);

    let mut o = SpoolOptions::default();
    assert_eq!(o.copies, 1);
    assert_eq!(o.scale, Scale::Shrink);
    assert!(o.auto_rotate);
    assert_eq!(o.printer, PrinterTarget::Default);
    assert!(o.validate().is_ok());

    for copies in [0u16, 10000] {
        o.copies = copies;
        assert_eq!(o.validate().unwrap_err().kind, SpoolErrorKind::InvalidOption);
    }
    o.copies = 1;
    for name in ["", "   ", "bad\0name", "bad\nname", "-printer"] {
        o.printer = PrinterTarget::Named(name.into());
        assert_eq!(o.validate().unwrap_err().kind, SpoolErrorKind::InvalidOption, "{name:?}");
    }
    o.printer = PrinterTarget::Named("Office".into());
    assert!(o.validate().is_ok());
    o.tray = Some(" ".into());
    assert_eq!(o.validate().unwrap_err().kind, SpoolErrorKind::InvalidOption);
    o.tray = Some("Tray\0".into());
    assert_eq!(o.validate().unwrap_err().kind, SpoolErrorKind::InvalidOption);
    o.tray = Some("Tray 1".into());
    assert!(o.validate().is_ok());
    o.paper = Some("\n".into());
    assert_eq!(o.validate().unwrap_err().kind, SpoolErrorKind::InvalidOption);
    o.paper = Some("A4".into());
    assert!(o.validate().is_ok());
    o.margins = Some([1.0, -1.0, 1.0, 1.0]);
    assert_eq!(o.validate().unwrap_err().kind, SpoolErrorKind::InvalidOption);
    o.margins = Some([f64::NAN, 0.0, 0.0, 0.0]);
    assert_eq!(o.validate().unwrap_err().kind, SpoolErrorKind::InvalidOption);
    o.margins = Some([f64::INFINITY, 0.0, 0.0, 0.0]);
    assert_eq!(o.validate().unwrap_err().kind, SpoolErrorKind::InvalidOption);
    o.margins = Some([18.0; 4]);
    assert!(o.validate().is_ok());
    for p in [0.0, -5.0, f64::NAN, f64::INFINITY] {
        o.scale = Scale::Percent(p);
        assert_eq!(o.validate().unwrap_err().kind, SpoolErrorKind::InvalidOption, "{p}");
    }
    o.scale = Scale::Percent(80.0);
    assert!(o.validate().is_ok());

    assert_eq!(sanitize_title(" a\nb\tc "), "a b c");
    assert_eq!(sanitize_title("\0\r\n"), "Document");
    assert_eq!(sanitize_title("  "), "Document");
    assert_eq!(parse_paper_points("a4"), Sheet::paper("a4"));
    let (w, h) = parse_paper_points("300x400").unwrap();
    assert_eq!((w, h), (300.0, 400.0));
    assert_eq!(parse_paper_points("300X400"), Some((300.0, 400.0)));
    for bad in ["0x400", "NaNx400", "100x20000", "100x", "x100", "abc"] {
        assert!(parse_paper_points(bad).is_none(), "{bad}");
    }
    for (name, id) in [("letter", 1), ("tabloid", 3), ("ledger", 4), ("legal", 5), ("a3", 8), ("a4", 9), ("a5", 11)] {
        assert_eq!(standard_paper_id(name), Some(id));
    }
    // Win32 DMPAPER_B5 is JIS B5; ISO B5 has no standard id and falls back to a custom size.
    for name in ["jis-b5", "jis_b5", "jisb5", "b5 (jis)"] {
        assert_eq!(standard_paper_id(name), Some(13), "{name}");
    }
    for name in ["b5", "isob5", "iso_b5_176x250mm"] {
        assert_eq!(standard_paper_id(name), None, "{name}");
    }
    assert_eq!(standard_paper_id("A4"), Some(9));
    assert_eq!(standard_paper_id("iso_a4_210x297mm"), Some(9));
    assert_eq!(standard_paper_id("nonsense"), None);

    let trays = vec![
        TrayInfo { name: "Tray 1".into(), id: Some(256), is_default: true },
        TrayInfo { name: "Manual".into(), id: Some(258), is_default: false },
    ];
    assert_eq!(resolve_tray("Tray 1", &trays).unwrap(), ResolvedTray { name: "Tray 1".into(), id: Some(256) });
    assert_eq!(resolve_tray("tray 1", &trays).unwrap().name, "Tray 1");
    assert_eq!(resolve_tray("258", &trays).unwrap(), ResolvedTray { name: "Manual".into(), id: Some(258) });
    let e = resolve_tray("Tray 9", &trays).unwrap_err();
    assert_eq!(e.kind, SpoolErrorKind::InvalidOption);
    assert!(e.message.contains("Tray 1"));
    assert_eq!(resolve_tray("258", &[]).unwrap(), ResolvedTray { name: "258".into(), id: Some(258) });
    assert_eq!(resolve_tray("Auto", &[]).unwrap(), ResolvedTray { name: "Auto".into(), id: None });
    assert_eq!(resolve_tray("70000", &[]).unwrap().id, None);
    assert_eq!(resolve_tray("0", &[]).unwrap().id, None);
    assert_eq!(resolve_tray(" ", &[]).unwrap_err().kind, SpoolErrorKind::InvalidOption);
    assert_eq!(resolve_tray("a\0b", &[]).unwrap_err().kind, SpoolErrorKind::InvalidOption);

    let a4 = Sheet::paper("a4").unwrap();
    let papers = vec![
        PaperInfo { name: "A4".into(), id: Some(9), width_pt: Some(a4.0), height_pt: Some(a4.1), is_default: true },
        PaperInfo { name: "iso_a4_210x297mm".into(), id: None, width_pt: Some(a4.0), height_pt: Some(a4.1), is_default: false },
        PaperInfo { name: "Tray Paper".into(), id: None, width_pt: None, height_pt: None, is_default: false },
    ];
    assert!(matches!(resolve_paper("A4", &papers[..1]).unwrap(), ResolvedPaper::Named { name, id: Some(9), .. } if name == "A4"));
    assert!(matches!(resolve_paper("a4", &papers[..1]).unwrap(), ResolvedPaper::Named { name, id: Some(9), .. } if name == "A4"));
    assert!(matches!(resolve_paper("9", &papers[..1]).unwrap(), ResolvedPaper::Named { name, id: Some(9), .. } if name == "A4"));
    assert!(matches!(resolve_paper("a4", &papers[1..2]).unwrap(), ResolvedPaper::Named { name, id: None, size_pt: Some(_) } if name == "iso_a4_210x297mm"));
    match resolve_paper("a4", &[]).unwrap() {
        ResolvedPaper::Named { name, id, size_pt } => {
            assert_eq!(name, "A4");
            assert_eq!(id, Some(9));
            let (w, h) = size_pt.unwrap();
            assert!((w - a4.0).abs() < 0.01 && (h - a4.1).abs() < 0.01);
        }
        other => panic!("{other:?}"),
    }
    assert!(matches!(resolve_paper("na_letter_8.5x11in", &[]).unwrap(), ResolvedPaper::Named { name, id: Some(1), size_pt: Some(_) } if name == "Letter"));
    assert!(matches!(resolve_paper("iso_a4_210x297mm", &[]).unwrap(), ResolvedPaper::Named { name, id: Some(9), .. } if name == "A4"));

    // b5 alone is ISO B5 (176 x 250 mm, matching the layout); CUPS's B5 is JIS B5 (182 x 257 mm).
    let iso = Sheet::paper("b5").unwrap();
    match resolve_paper("b5", &[]).unwrap() {
        ResolvedPaper::Named { name, id, size_pt } => {
            assert_eq!(name, "ISOB5");
            assert_eq!(id, None);
            let (w, h) = size_pt.unwrap();
            assert!((w - iso.0).abs() < 0.01 && (h - iso.1).abs() < 0.01, "{w} x {h}");
        }
        other => panic!("{other:?}"),
    }
    let iso_mm = (iso.0 * 25.4 / 72.0, iso.1 * 25.4 / 72.0);
    assert!((iso_mm.0 - 176.0).abs() < 0.01 && (iso_mm.1 - 250.0).abs() < 0.01, "{iso_mm:?}");
    let jis = (182.0 * 72.0 / 25.4, 257.0 * 72.0 / 25.4);
    let b5_caps = reader_ops::print::spool::cups::parse_lpoptions("PageSize/Page Size: *ISOB5 B5\n");
    let iso_paper = b5_caps.papers.iter().find(|p| p.name == "ISOB5").unwrap();
    assert!((iso_paper.width_pt.unwrap() - iso.0).abs() < 0.01 && (iso_paper.height_pt.unwrap() - iso.1).abs() < 0.01);
    let jis_paper = b5_caps.papers.iter().find(|p| p.name == "B5").unwrap();
    assert!((jis_paper.width_pt.unwrap() - jis.0).abs() < 0.01 && (jis_paper.height_pt.unwrap() - jis.1).abs() < 0.01);
    match resolve_paper("b5", std::slice::from_ref(iso_paper)).unwrap() {
        ResolvedPaper::Named { name, id, size_pt } => {
            assert_eq!(name, "ISOB5");
            assert_eq!(id, None);
            assert!((size_pt.unwrap().0 - iso.0).abs() < 0.01);
        }
        other => panic!("{other:?}"),
    }
    match resolve_paper("b5", std::slice::from_ref(jis_paper)).unwrap() {
        ResolvedPaper::Named { name, id, size_pt } => {
            assert_eq!(name, "B5");
            assert_eq!(id, None);
            let (w, h) = size_pt.unwrap();
            assert!((w - jis.0).abs() < 0.01 && (h - jis.1).abs() < 0.01);
        }
        other => panic!("{other:?}"),
    }
    let iso_named = reader_ops::print::spool::cups::parse_lpoptions("PageSize/Page Size: *iso_b5_176x250mm\n");
    match resolve_paper("b5", &iso_named.papers).unwrap() {
        ResolvedPaper::Named { name, size_pt, .. } => {
            assert_eq!(name, "iso_b5_176x250mm");
            assert!((size_pt.unwrap().0 - iso.0).abs() < 0.01);
        }
        other => panic!("{other:?}"),
    }
    assert_eq!(resolve_paper("300x400", &[]).unwrap(), ResolvedPaper::Custom { width_pt: 300.0, height_pt: 400.0 });
    assert_eq!(resolve_paper("300x400", &papers).unwrap(), ResolvedPaper::Custom { width_pt: 300.0, height_pt: 400.0 });
    assert_eq!(
        resolve_paper("MyPaper", &[]).unwrap(),
        ResolvedPaper::Named { name: "MyPaper".into(), id: None, size_pt: None }
    );
    let e = resolve_paper("A5", &papers[..1]).unwrap_err();
    assert_eq!(e.kind, SpoolErrorKind::InvalidOption);
    assert!(e.message.contains("A4"));
    assert_eq!(resolve_paper(" ", &[]).unwrap_err().kind, SpoolErrorKind::InvalidOption);
    assert_eq!(resolve_paper("a\0b", &[]).unwrap_err().kind, SpoolErrorKind::InvalidOption);
}

#[test]
fn print_spool_devmode_plan() {
    use reader_ops::print::spool::devmode::{
        DM_COLOR, DM_COPIES, DM_DEFAULTSOURCE, DM_DUPLEX, DM_ORIENTATION, DM_PAPERLENGTH, DM_PAPERSIZE, DM_PAPERWIDTH, DMCOLOR_COLOR, DMCOLOR_MONOCHROME, DMDUP_HORIZONTAL,
        DMDUP_SIMPLEX, DMDUP_VERTICAL, DMORIENT_LANDSCAPE, DMORIENT_PORTRAIT, DMPAPER_USER, plan_devmode, pt_to_tenths_mm,
    };
    use reader_ops::print::spool::{ColorMode, Duplex, PrinterTarget, ResolvedPaper, ResolvedTray, SpoolErrorKind, SpoolOptions};

    let mut o = SpoolOptions { copies: 3, ..Default::default() };
    let p = plan_devmode(&o, None, None).unwrap();
    assert_eq!(p.copies, 3);
    assert_eq!(p.set_fields & DM_COPIES, DM_COPIES);
    assert_eq!(p.orientation, None);
    assert_eq!(p.paper_size, None);

    o.duplex = Some(Duplex::Simplex);
    assert_eq!(plan_devmode(&o, None, None).unwrap().duplex, Some(DMDUP_SIMPLEX));
    o.duplex = Some(Duplex::Long);
    let p = plan_devmode(&o, None, None).unwrap();
    assert_eq!(p.duplex, Some(DMDUP_VERTICAL));
    assert_eq!(p.set_fields & DM_DUPLEX, DM_DUPLEX);
    o.duplex = Some(Duplex::Short);
    assert_eq!(plan_devmode(&o, None, None).unwrap().duplex, Some(DMDUP_HORIZONTAL));
    o.duplex = None;

    o.color = Some(ColorMode::Monochrome);
    let p = plan_devmode(&o, None, None).unwrap();
    assert_eq!(p.color, Some(DMCOLOR_MONOCHROME));
    assert_eq!(p.set_fields & DM_COLOR, DM_COLOR);
    o.color = Some(ColorMode::Color);
    assert_eq!(plan_devmode(&o, None, None).unwrap().color, Some(DMCOLOR_COLOR));
    o.color = None;

    let a4 = ResolvedPaper::Named { name: "A4".into(), id: Some(9), size_pt: Some((595.28, 841.89)) };
    let p = plan_devmode(&o, Some(&a4), None).unwrap();
    assert_eq!(p.paper_size, Some(9));
    assert_eq!(p.orientation, Some(DMORIENT_PORTRAIT as i16));
    assert_eq!(p.set_fields & (DM_ORIENTATION | DM_PAPERSIZE), DM_ORIENTATION | DM_PAPERSIZE);
    assert_eq!(p.clear_fields & (DM_PAPERLENGTH | DM_PAPERWIDTH), DM_PAPERLENGTH | DM_PAPERWIDTH);
    assert_eq!(p.paper_width_tenths_mm, None);
    assert_eq!(p.paper_length_tenths_mm, None);

    o.landscape = true;
    assert_eq!(plan_devmode(&o, Some(&a4), None).unwrap().orientation, Some(DMORIENT_LANDSCAPE as i16));
    o.landscape = false;

    let custom = ResolvedPaper::Custom { width_pt: 300.0, height_pt: 400.0 };
    let p = plan_devmode(&o, Some(&custom), None).unwrap();
    assert_eq!(p.paper_size, Some(DMPAPER_USER as i16));
    assert_eq!(p.paper_width_tenths_mm, Some((300.0_f64 * 254.0 / 72.0).round() as i16));
    assert_eq!(p.paper_length_tenths_mm, Some((400.0_f64 * 254.0 / 72.0).round() as i16));
    assert_eq!(p.set_fields & (DM_PAPERSIZE | DM_PAPERWIDTH | DM_PAPERLENGTH), DM_PAPERSIZE | DM_PAPERWIDTH | DM_PAPERLENGTH);
    assert_eq!(p.orientation, Some(DMORIENT_PORTRAIT as i16));

    o.landscape = true;
    let p = plan_devmode(&o, Some(&custom), None).unwrap();
    assert_eq!(p.orientation, Some(DMORIENT_LANDSCAPE as i16));
    assert_eq!(p.paper_width_tenths_mm, Some(1058));
    assert_eq!(p.paper_length_tenths_mm, Some(1411));
    o.landscape = false;

    let wide = ResolvedPaper::Custom { width_pt: 400.0, height_pt: 300.0 };
    let p = plan_devmode(&o, Some(&wide), None).unwrap();
    assert_eq!(p.orientation, Some(DMORIENT_LANDSCAPE as i16));
    assert_eq!(p.paper_width_tenths_mm, Some(1058));
    assert_eq!(p.paper_length_tenths_mm, Some(1411));

    let tray = ResolvedTray { name: "Manual".into(), id: Some(258) };
    let p = plan_devmode(&o, None, Some(&tray)).unwrap();
    assert_eq!(p.default_source, Some(258));
    assert_eq!(p.set_fields & DM_DEFAULTSOURCE, DM_DEFAULTSOURCE);
    assert_eq!(
        plan_devmode(&o, None, Some(&ResolvedTray { name: "Auto".into(), id: None })).unwrap_err().kind,
        SpoolErrorKind::InvalidOption
    );
    assert_eq!(
        plan_devmode(&o, Some(&ResolvedPaper::Named { name: "Odd".into(), id: None, size_pt: None }), None).unwrap_err().kind,
        SpoolErrorKind::InvalidOption
    );
    assert_eq!(
        plan_devmode(&o, Some(&ResolvedPaper::Custom { width_pt: 0.1, height_pt: 100.0 }), None).unwrap_err().kind,
        SpoolErrorKind::InvalidOption
    );
    assert_eq!(
        plan_devmode(&o, Some(&ResolvedPaper::Custom { width_pt: 100.0, height_pt: 10000.0 }), None).unwrap_err().kind,
        SpoolErrorKind::InvalidOption
    );
    let mut bad = SpoolOptions { printer: PrinterTarget::Named("Office".into()), copies: 0, ..Default::default() };
    assert_eq!(plan_devmode(&bad, None, None).unwrap_err().kind, SpoolErrorKind::InvalidOption);
    bad.copies = 1;

    assert_eq!(pt_to_tenths_mm(72.0).unwrap(), 254);
    assert_eq!(pt_to_tenths_mm(0.0).unwrap_err().kind, SpoolErrorKind::InvalidOption);
    assert_eq!(pt_to_tenths_mm(f64::NAN).unwrap_err().kind, SpoolErrorKind::InvalidOption);
    assert_eq!(pt_to_tenths_mm(1e9).unwrap_err().kind, SpoolErrorKind::InvalidOption);
}

#[test]
fn print_spool_cups_parse_and_args() {
    use reader_ops::print::spool::cups::{
        CupsCaps, build_lp_args, parse_lp_job_id, parse_lpoptions, parse_lpstat_default, parse_lpstat_printers, validate_cups_option_value,
    };
    use reader_ops::print::spool::{ColorMode, Duplex, PrinterTarget, ResolvedPaper, ResolvedTray, SpoolOptions};

    assert_eq!(parse_lpstat_default("system default destination: HP Office\n"), Some("HP Office".into()));
    assert_eq!(parse_lpstat_default("lpstat: No destinations added.\n"), None);
    let listed = "printer Office is idle.  enabled since Sat Dec 26 10:00:00 2026\nprinter Lab now printing Lab-7. enabled since today\nprinter Off disabled since Sat\nlpstat: No destinations added.\n\n";
    assert_eq!(
        parse_lpstat_printers(listed),
        vec![
            ("Office".into(), Some("idle".into())),
            ("Lab".into(), Some("printing".into())),
            ("Off".into(), Some("disabled".into())),
        ]
    );

    let sample = "PageSize/Page Size: A4 *Letter Custom.WIDTHxHEIGHT\nmedia/Media Size: iso_a4_210x297mm *na_letter_8.5x11in\nInputSlot/Input Slot: Tray1 *MPTray\nDuplex/Duplex: None DuplexNoTumble *DuplexTumble\nColorModel/Color Model: *Gray RGB\n";
    let caps = parse_lpoptions(sample);
    assert_eq!(caps.papers.len(), 2);
    assert_eq!(caps.papers[0].name, "A4");
    assert!(!caps.papers[0].is_default);
    assert!((caps.papers[0].width_pt.unwrap() - 595.28).abs() < 0.01);
    assert!((caps.papers[0].height_pt.unwrap() - 841.89).abs() < 0.01);
    assert_eq!(caps.papers[1].name, "Letter");
    assert!(caps.papers[1].is_default);
    assert_eq!((caps.papers[1].width_pt, caps.papers[1].height_pt), (Some(612.0), Some(792.0)));
    assert_eq!(caps.trays.len(), 2);
    assert_eq!(caps.trays[0].name, "Tray1");
    assert!(!caps.trays[0].is_default);
    assert_eq!(caps.trays[1].name, "MPTray");
    assert!(caps.trays[1].is_default);
    assert_eq!(caps.tray_key.as_deref(), Some("InputSlot"));
    assert_eq!(caps.duplex, Some(true));
    assert!(!caps.has_print_color_mode);
    assert_eq!(caps.color_model_mono.as_deref(), Some("Gray"));
    assert_eq!(caps.color_model_color.as_deref(), Some("RGB"));
    assert_eq!(caps.color, Some(true));

    let media_caps = parse_lpoptions("media/Media: iso_a4_210x297mm *na_letter_8.5x11in\nmedia-source/Media Source: *Auto Tray2\nsides/Sides: one-sided two-sided-long-edge\nprint-color-mode/Print Color Mode: *monochrome color\n");
    assert_eq!(media_caps.papers.len(), 2);
    assert_eq!(media_caps.papers[0].name, "iso_a4_210x297mm");
    assert!((media_caps.papers[0].width_pt.unwrap() - 595.28).abs() < 0.01);
    assert_eq!(media_caps.papers[1].name, "na_letter_8.5x11in");
    assert!(media_caps.papers[1].is_default);
    assert_eq!((media_caps.papers[1].width_pt, media_caps.papers[1].height_pt), (Some(612.0), Some(792.0)));
    assert_eq!(media_caps.tray_key.as_deref(), Some("media-source"));
    assert_eq!(media_caps.trays.iter().map(|t| t.name.as_str()).collect::<Vec<_>>(), ["Auto", "Tray2"]);
    assert_eq!(media_caps.duplex, Some(true));
    assert!(media_caps.has_print_color_mode);
    assert_eq!(media_caps.color, Some(true));

    let plain = parse_lpoptions("sides/Sides: *one-sided\nprint-color-mode/Print Color Mode: *monochrome\n");
    assert_eq!(plain.duplex, Some(false));
    assert_eq!(plain.color, Some(false));
    let colour = parse_lpoptions("ColorModel/Color Model: *Grayscale KGray CMYK\n");
    assert_eq!(colour.color_model_mono.as_deref(), Some("Grayscale"));
    assert_eq!(colour.color_model_color.as_deref(), Some("CMYK"));
    assert_eq!(colour.color, Some(true));
    let preferred_tray = parse_lpoptions("InputSlot/Input Slot: Tray1\nmedia-source/Media Source: *Tray2\n");
    assert_eq!(preferred_tray.tray_key.as_deref(), Some("InputSlot"));
    assert_eq!(preferred_tray.trays[0].name, "Tray1");

    assert_eq!(parse_lp_job_id("request id is Office-Printer-42 (1 file(s))\n").as_deref(), Some("Office-Printer-42"));
    assert_eq!(parse_lp_job_id("  request id is My Printer-7\n").as_deref(), Some("My Printer-7"));
    assert_eq!(parse_lp_job_id("lp: nothing\n"), None);

    for bad in ["", "-x", "Auto copies=999", "A4;id", "A4\nraw", "\"quoted\"", "a b", "a,b", "a/b"] {
        assert!(validate_cups_option_value("paper", bad).is_err(), "{bad:?}");
    }
    for good in ["A4", "iso_a4_210x297mm", "Tray1", "Custom.300x400pt", "a+b-c_d.e"] {
        assert!(validate_cups_option_value("paper", good).is_ok(), "{good:?}");
    }

    let strings = |args: &[std::ffi::OsString]| args.iter().map(|a| a.to_string_lossy().into_owned()).collect::<Vec<_>>();
    let opts = SpoolOptions {
        printer: PrinterTarget::Named("Office".into()),
        title: "My\nDoc\0".into(),
        copies: 3,
        duplex: Some(Duplex::Long),
        tray: Some("Tray1".into()),
        color: Some(ColorMode::Monochrome),
        paper: Some("A4".into()),
        landscape: true,
        scale: Scale::Fit,
        auto_rotate: true,
        margins: None,
    };
    let caps = CupsCaps {
        tray_key: Some("InputSlot".into()),
        has_print_color_mode: false,
        color_model_mono: Some("Gray".into()),
        color_model_color: Some("RGB".into()),
        ..Default::default()
    };
    let paper = ResolvedPaper::Named { name: "A4".into(), id: Some(9), size_pt: Some((595.28, 841.89)) };
    let tray = ResolvedTray { name: "Tray1".into(), id: Some(258) };
    let args = build_lp_args("Office", Path::new("/tmp/job.pdf"), &opts, Some(&paper), Some(&tray), &caps, false).unwrap();
    assert_eq!(
        strings(&args),
        vec![
            "-d", "Office", "-n", "3", "-t", "My Doc", "-o", "sides=two-sided-long-edge", "-o", "print-color-mode=monochrome", "-o", "ColorModel=Gray", "-o",
            "media=A4", "-o", "InputSlot=Tray1", "-o", "orientation-requested=4", "-o", "fit-to-page", "--", "/tmp/job.pdf"
        ]
    );

    let mut plain_opts = SpoolOptions { printer: PrinterTarget::Named("Office".into()), title: "T".into(), ..Default::default() };
    let prelaid = build_lp_args("Office", Path::new("-leading-dash.pdf"), &plain_opts, None, None, &CupsCaps::default(), true).unwrap();
    assert_eq!(strings(&prelaid), vec!["-d", "Office", "-n", "1", "-t", "T", "-o", "print-scaling=none", "--", "-leading-dash.pdf"]);
    plain_opts.scale = Scale::Actual;
    let actual = build_lp_args("Office", Path::new("in.pdf"), &plain_opts, None, None, &CupsCaps::default(), false).unwrap();
    assert_eq!(strings(&actual), vec!["-d", "Office", "-n", "1", "-t", "T", "-o", "print-scaling=none", "--", "in.pdf"]);
    plain_opts.scale = Scale::Percent(80.0);
    let scaled = build_lp_args("Office", Path::new("in.pdf"), &plain_opts, None, None, &CupsCaps::default(), false).unwrap();
    assert_eq!(strings(&scaled), vec!["-d", "Office", "-n", "1", "-t", "T", "-o", "scaling=80", "--", "in.pdf"]);
    plain_opts.scale = Scale::Shrink;
    plain_opts.color = Some(ColorMode::Color);
    let mut colour_caps = CupsCaps { has_print_color_mode: true, color_model_color: Some("RGB".into()), ..Default::default() };
    let colour_args = build_lp_args("Office", Path::new("in.pdf"), &plain_opts, None, None, &colour_caps, false).unwrap();
    let colour_s = strings(&colour_args);
    assert!(colour_s.windows(2).any(|w| w == ["-o", "print-color-mode=color"]));
    assert!(!colour_s.iter().any(|a| a.starts_with("ColorModel=")));
    colour_caps.has_print_color_mode = false;
    colour_caps.color_model_color = Some("Bad Value".into());
    assert!(build_lp_args("Office", Path::new("in.pdf"), &plain_opts, None, None, &colour_caps, false).is_err());
    plain_opts.color = None;

    let custom = ResolvedPaper::Custom { width_pt: 300.0, height_pt: 400.5 };
    let custom_args = build_lp_args("Office", Path::new("x.pdf"), &plain_opts, Some(&custom), None, &CupsCaps::default(), true).unwrap();
    assert!(strings(&custom_args).contains(&"media=Custom.300x400.5pt".to_string()));

    for bad in ["Auto copies=999", "A4;id", "A4\nraw", "\"quoted\""] {
        let bad_paper = ResolvedPaper::Named { name: bad.into(), id: None, size_pt: None };
        assert!(
            build_lp_args("Office", Path::new("/tmp/x.pdf"), &plain_opts, Some(&bad_paper), None, &CupsCaps::default(), false).is_err(),
            "{bad:?}"
        );
    }
    for bad_tray in ["Tray=9", "Tray 1", "Tray\n1"] {
        let bad_tray = ResolvedTray { name: bad_tray.into(), id: None };
        assert!(build_lp_args("Office", Path::new("/tmp/x.pdf"), &plain_opts, None, Some(&bad_tray), &CupsCaps::default(), false).is_err());
    }
    assert!(build_lp_args("-Office", Path::new("/tmp/x.pdf"), &plain_opts, None, None, &CupsCaps::default(), false).is_err());
    assert!(build_lp_args("Office\n", Path::new("/tmp/x.pdf"), &plain_opts, None, None, &CupsCaps::default(), false).is_err());
}

#[cfg(all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))]
fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
    use std::os::unix::fs::PermissionsExt;
    let p = dir.join(name);
    std::fs::write(&p, format!("#!/bin/sh\n{body}")).unwrap();
    let mut perms = std::fs::metadata(&p).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&p, perms).unwrap();
    p
}

#[cfg(all(any(target_os = "linux", target_os = "macos"), not(feature = "mas")))]
#[test]
fn print_spool_cups_fake_cli() {
    use reader_ops::print::spool::cups::{CupsBins, default_printer_with, list_printers_with, submit_document_with};
    use reader_ops::print::spool::{ColorMode, Duplex, PrinterTarget, SpoolErrorKind, SpoolOptions};

    let tmp = Tmp::new("print-spool-cups-fake");
    let record = tmp.path("lp-args.txt");
    let record_s = record.display().to_string();
    let lp = script(
        &tmp,
        "lp",
        &format!(
            ": > '{record_s}'\nfor a in \"$@\"; do printf '%s\\n' \"$a\" >> '{record_s}'; done\nprintf 'request id is Office_Printer-42 (1 file(s))\\n'\n"
        ),
    );
    let lpstat = script(
        &tmp,
        "lpstat",
        r#"case "$1" in
  -d) echo 'system default destination: Office_Printer'; exit 0;;
  -p)
    if [ -n "$2" ]; then
      case "$2" in
        Office_Printer|Lab_H-1|Off) exit 0;;
        *) echo "lpstat: Invalid destination name in list \"$2\"." >&2; exit 1;;
      esac
    fi
    printf 'printer Office_Printer is idle. enabled since today
printer Lab_H-1 now printing Lab_H-1-3.
printer Off disabled since today
'
    exit 0;;
esac
exit 1
"#,
    );
    let lpoptions = script(
        &tmp,
        "lpoptions",
        "printf 'PageSize/Page Size: *A4 Letter\nInputSlot/Input Slot: *Tray1 Tray2\nDuplex/Duplex: None *DuplexNoTumble\nColorModel/Color Model: *Gray RGB\n'\n",
    );
    let bins = CupsBins { lp, lpstat, lpoptions };

    let printers = list_printers_with(&bins).unwrap();
    assert_eq!(printers.len(), 3);
    assert_eq!(printers[0].name, "Office_Printer");
    assert!(printers[0].is_default);
    assert_eq!(printers[0].status.as_deref(), Some("idle"));
    assert_eq!(printers[0].papers.len(), 2);
    assert_eq!(printers[0].trays.len(), 2);
    assert_eq!(printers[0].duplex, Some(true));
    assert_eq!(printers[0].color, Some(true));
    assert_eq!(printers[1].name, "Lab_H-1");
    assert!(!printers[1].is_default);
    assert_eq!(printers[1].status.as_deref(), Some("printing"));
    assert_eq!(printers[2].name, "Off");
    assert_eq!(printers[2].status.as_deref(), Some("disabled"));

    let doc = open(&turned());
    let print_opts = PrintOptions::all(1);
    let spool_opts = SpoolOptions {
        printer: PrinterTarget::Default,
        title: "Batch\nTest".into(),
        copies: 2,
        duplex: Some(Duplex::Short),
        color: Some(ColorMode::Monochrome),
        paper: Some("A4".into()),
        tray: Some("Tray2".into()),
        ..Default::default()
    };
    let (receipt, report) = submit_document_with(&bins, &doc, &print_opts, &spool_opts).unwrap();
    assert_eq!(receipt.job_id, "Office_Printer-42");
    assert_eq!(receipt.printer, "Office_Printer");
    assert_eq!(receipt.pages, 1);
    assert_eq!(report.pages, 1);
    assert_eq!(receipt.copies, 2);
    assert_eq!(receipt.duplex, Some(Duplex::Short));
    assert_eq!(receipt.tray.as_deref(), Some("Tray2"));
    assert_eq!(receipt.color, Some(ColorMode::Monochrome));
    assert_eq!(receipt.paper.as_deref(), Some("A4"));

    let recorded = std::fs::read_to_string(&record).unwrap();
    let lines: Vec<&str> = recorded.lines().collect();
    let has_opt = |a: &str, b: &str| lines.windows(2).any(|w| w[0] == a && w[1] == b);
    assert!(has_opt("-d", "Office_Printer"));
    assert!(has_opt("-n", "2"));
    assert!(has_opt("-t", "Batch Test"));
    assert!(has_opt("-o", "sides=two-sided-short-edge"));
    assert!(has_opt("-o", "print-color-mode=monochrome"));
    assert!(has_opt("-o", "ColorModel=Gray"));
    assert!(has_opt("-o", "media=A4"));
    assert!(has_opt("-o", "InputSlot=Tray2"));
    assert!(has_opt("-o", "print-scaling=none"));
    let dash = lines.iter().position(|l| *l == "--").unwrap();
    let pdf_arg = lines[dash + 1];
    assert!(pdf_arg.ends_with(".pdf"));
    assert!(!Path::new(pdf_arg).exists(), "the temporary job is removed after submit");

    let missing = SpoolOptions { printer: PrinterTarget::Named("NoSuch".into()), title: "T".into(), ..Default::default() };
    let e = submit_document_with(&bins, &doc, &print_opts, &missing).unwrap_err();
    assert_eq!(e.kind, SpoolErrorKind::NotFound);

    let tmp_fail = Tmp::new("print-spool-cups-fail");
    let fail_bins = CupsBins {
        lp: script(&tmp_fail, "lp", "echo 'lp: scheduler is not running' >&2\nexit 1\n"),
        lpstat: script(&tmp_fail, "lpstat", "exit 0\n"),
        lpoptions: script(&tmp_fail, "lpoptions", "exit 0\n"),
    };
    let named = SpoolOptions { printer: PrinterTarget::Named("Office".into()), title: "T".into(), ..Default::default() };
    let e = submit_document_with(&fail_bins, &doc, &print_opts, &named).unwrap_err();
    assert_eq!(e.kind, SpoolErrorKind::Failed);
    assert!(e.message.contains("scheduler is not running"));

    // Real CUPS says "Invalid destination name in list" both for a missing printer and when the
    // scheduler is down; a bare `lpstat -p` tells them apart.
    let tmp_down = Tmp::new("print-spool-cups-down");
    let down_bins = CupsBins {
        lp: PathBuf::from("lp"),
        lpstat: script(
            &tmp_down,
            "lpstat",
            r#"case "$1" in
  -d) echo 'no system default destination'; exit 0;;
  -p)
    if [ -n "$2" ]; then
      echo "lpstat: Invalid destination name in list \"$2\"." >&2
      exit 1
    fi
    echo 'lpstat: Scheduler is not running' >&2
    exit 1;;
esac
exit 1
"#,
        ),
        lpoptions: PathBuf::from("lpoptions"),
    };
    let named_down = SpoolOptions { printer: PrinterTarget::Named("NoSuch".into()), title: "T".into(), ..Default::default() };
    let e = submit_document_with(&down_bins, &doc, &print_opts, &named_down).unwrap_err();
    assert_eq!(e.kind, SpoolErrorKind::Unavailable);
    let e = default_printer_with(&down_bins).unwrap_err();
    assert_eq!(e.kind, SpoolErrorKind::Unavailable);

    // Margins and orientation control fall back to a sized default paper, and refuse when the
    // printer reports no usable default size.
    let margins_opts = SpoolOptions {
        printer: PrinterTarget::Named("Office_Printer".into()),
        title: "T".into(),
        margins: Some([10.0, 10.0, 10.0, 10.0]),
        auto_rotate: false,
        ..Default::default()
    };
    submit_document_with(&bins, &doc, &print_opts, &margins_opts).unwrap();
    let tmp_unknown = Tmp::new("print-spool-cups-unknown-paper");
    let unknown_bins = CupsBins {
        lp: bins.lp.clone(),
        lpstat: bins.lpstat.clone(),
        lpoptions: script(&tmp_unknown, "lpoptions", "printf 'PageSize/Page Size: *Mystery\n'\n"),
    };
    let e = submit_document_with(&unknown_bins, &doc, &print_opts, &margins_opts).unwrap_err();
    assert_eq!(e.kind, SpoolErrorKind::InvalidOption);

    let tmp_none = Tmp::new("print-spool-cups-none");
    let none_bins = CupsBins {
        lp: PathBuf::from("lp"),
        lpstat: script(&tmp_none, "lpstat", "echo 'lpstat: No destinations added.' >&2\nexit 1\n"),
        lpoptions: PathBuf::from("lpoptions"),
    };
    assert!(list_printers_with(&none_bins).unwrap().is_empty());
    assert_eq!(default_printer_with(&none_bins).unwrap(), None);
    let e = submit_document_with(&none_bins, &doc, &print_opts, &SpoolOptions::default()).unwrap_err();
    assert_eq!(e.kind, SpoolErrorKind::NoDefaultPrinter);

    let missing_bins = CupsBins { lp: PathBuf::from("lp"), lpstat: tmp.path("no-such-lpstat"), lpoptions: PathBuf::from("lpoptions") };
    let e = list_printers_with(&missing_bins).unwrap_err();
    assert_eq!(e.kind, SpoolErrorKind::Unavailable);
}

#[test]
fn print_batch_merge_and_cancel() {
    use reader_ops::print::batch::{BatchItem, BatchOptions, BatchOutcome, BatchSource, prepare_batch};
    use std::sync::atomic::{AtomicBool, Ordering};

    let tmp = Tmp::new("print-batch");
    let s1 = stream("0.5 g 0 0 10 10 re f");
    let pdf1 = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 300] /Contents 4 0 R >>",
        &s1,
    ]);
    let s2a = stream("0 g 0 0 20 20 re f");
    let s2b = stream("1 g 0 0 30 30 re f");
    let pdf2 = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>",
        "<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 >>",
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 400] /Contents 4 0 R >>",
        &s2a,
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 500] /Contents 6 0 R >>",
        &s2b,
    ]);
    let p1 = tmp.path("one.pdf");
    let p2 = tmp.path("two.pdf");
    let corrupt = tmp.path("corrupt.pdf");
    let denied = tmp.path("denied.pdf");
    let low = tmp.path("low.pdf");
    std::fs::write(&p1, &pdf1).unwrap();
    std::fs::write(&p2, &pdf2).unwrap();
    std::fs::write(&corrupt, b"not a pdf").unwrap();
    std::fs::write(&denied, encrypted(false, false)).unwrap();
    std::fs::write(&low, encrypted(true, false)).unwrap();

    let scratch = tmp.path("scratch");
    let opts = BatchOptions { markups: true, as_image: None, scratch_dir: scratch.clone() };
    let items = vec![
        BatchItem { id: 1, title: "One".into(), source: BatchSource::File { path: p1.clone(), password: None } },
        BatchItem { id: 2, title: "Corrupt".into(), source: BatchSource::File { path: corrupt, password: None } },
        BatchItem { id: 3, title: "Gone".into(), source: BatchSource::Unavailable("locked tab".into()) },
        BatchItem { id: 4, title: "Two".into(), source: BatchSource::File { path: p2.clone(), password: None } },
        BatchItem { id: 5, title: "Denied".into(), source: BatchSource::File { path: denied, password: None } },
        BatchItem { id: 6, title: "Low".into(), source: BatchSource::File { path: low, password: None } },
    ];
    let out = tmp.path("out.pdf");
    let cancel = AtomicBool::new(false);
    let mut progress = Vec::new();
    let r = prepare_batch(items, &opts, &out, &cancel, |i, total, title| progress.push((i, total, title.to_string()))).unwrap();
    assert_eq!(progress.len(), 6);
    assert_eq!(progress[0], (1, 6, "One".to_string()));
    assert_eq!(progress[5], (6, 6, "Low".to_string()));
    assert!(!r.cancelled);
    assert_eq!(r.output, Some(out.clone()));
    assert_eq!(r.included, 3);
    assert_eq!(r.failed, 3);
    assert_eq!(r.total_pages, 4);
    assert!(matches!(&r.outcomes[0], BatchOutcome::Included { id: 1, pages: 1, bytes, low_quality: false, .. } if *bytes > 0));
    assert!(matches!(&r.outcomes[1], BatchOutcome::Failed { id: 2, .. }));
    assert!(matches!(&r.outcomes[2], BatchOutcome::Failed { id: 3, reason, .. } if reason == "locked tab"));
    assert!(matches!(&r.outcomes[3], BatchOutcome::Included { id: 4, pages: 2, low_quality: false, .. }));
    assert!(matches!(&r.outcomes[4], BatchOutcome::Failed { id: 5, reason, .. } if reason == "the document doesn't allow printing"));
    assert!(matches!(&r.outcomes[5], BatchOutcome::Included { id: 6, pages: 1, low_quality: true, .. }));

    let merged = Document::open(&out).unwrap();
    assert_eq!(merged.page_count(), 4);
    let size = |i| {
        let s = merged.page_size(i).unwrap();
        ((s.w * 100.0).round() / 100.0, (s.h * 100.0).round() / 100.0)
    };
    assert_eq!(size(0), (200.0, 300.0));
    assert_eq!(size(1), (300.0, 400.0));
    assert_eq!(size(2), (400.0, 500.0));
    drop(merged);
    assert!(std::fs::read_dir(&scratch).unwrap().next().is_none(), "scratch files are removed");
    let beside: Vec<String> = std::fs::read_dir(&tmp)
        .unwrap()
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.contains(".batch-"))
        .collect();
    assert!(beside.is_empty(), "{beside:?}");

    let out2 = tmp.path("single.pdf");
    let single_cancel = AtomicBool::new(false);
    let r2 = prepare_batch(
        vec![BatchItem { id: 7, title: "Only".into(), source: BatchSource::File { path: p1.clone(), password: None } }],
        &opts,
        &out2,
        &single_cancel,
        |_, _, _| {},
    )
    .unwrap();
    assert_eq!(r2.output, Some(out2.clone()));
    assert_eq!(r2.included, 1);
    assert_eq!(r2.total_pages, 1);
    assert_eq!(Document::open(&out2).unwrap().page_count(), 1);
    assert!(std::fs::read_dir(&scratch).unwrap().next().is_none());

    let out3 = tmp.path("cancelled.pdf");
    let cancel3 = AtomicBool::new(false);
    let items3 = vec![
        BatchItem { id: 1, title: "One".into(), source: BatchSource::File { path: p1.clone(), password: None } },
        BatchItem { id: 2, title: "Two".into(), source: BatchSource::File { path: p2, password: None } },
        BatchItem { id: 3, title: "Three".into(), source: BatchSource::File { path: p1.clone(), password: None } },
        BatchItem { id: 4, title: "Four".into(), source: BatchSource::File { path: p1, password: None } },
    ];
    let r3 = prepare_batch(items3, &opts, &out3, &cancel3, |i, _, _| {
        if i == 2 {
            cancel3.store(true, Ordering::Relaxed);
        }
    })
    .unwrap();
    assert!(r3.cancelled);
    assert_eq!(r3.output, None);
    assert!(!out3.exists());
    assert_eq!(r3.outcomes.len(), 4);
    assert!(matches!(r3.outcomes[0], BatchOutcome::Included { id: 1, .. }));
    assert!(matches!(r3.outcomes[1], BatchOutcome::Cancelled { id: 2, .. }));
    assert!(matches!(r3.outcomes[2], BatchOutcome::Cancelled { id: 3, .. }));
    assert!(matches!(r3.outcomes[3], BatchOutcome::Cancelled { id: 4, .. }));
    assert!(std::fs::read_dir(&scratch).unwrap().next().is_none(), "cancellation removes every scratch file");
}
