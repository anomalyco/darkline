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

/// Print layout: pages land on the paper turned and scaled once; the print permission is honoured.
#[test]
fn print_layout() {
    let cases: &[(&str, fn())] = &[
        ("pages_land_on_the_paper_turned_and_scaled_once", pages_land_on_the_paper_turned_and_scaled_once),
        ("the_print_permission_is_honoured", the_print_permission_is_honoured),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}
