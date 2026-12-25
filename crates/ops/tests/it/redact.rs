//! Redaction through the shared engine: images found under areas (on pages turned since), painted
//! again without undoing an earlier redaction, and the text under areas proven gone.

use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::{self, EditDoc, Op, Pick, SaveOptions, redact};
use std::sync::Arc;

/// A 200 x 200 page: a 4 x 4 white image over the whole page, then "SECRET" and "public" in
/// Helvetica.
fn doc() -> Vec<u8> {
    let img: Vec<u8> = vec![255; 4 * 4 * 3];
    let text = "BT /F1 20 Tf 20 150 Td (SECRET) Tj 0 -100 Td (public) Tj ET";
    let content = format!("q 200 0 0 200 0 0 cm /Im1 Do Q {text}");
    let mut objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> /Font << /F1 6 0 R >> >> >>".to_vec(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
    ];
    let mut im = format!("<< /Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Length {} >>\nstream\n", img.len()).into_bytes();
    im.extend_from_slice(&img);
    im.extend_from_slice(b"\nendstream");
    objs.push(im);
    objs.push(b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec());
    pdf(&objs)
}

/// The file of these objects, numbered from 1, the first its catalog.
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

fn open(b: &[u8]) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(b.to_vec())), None, None).unwrap()
}

fn apply(d: &mut EditDoc, areas: Vec<(usize, Vec<[f64; 4]>)>) {
    let images = redact::images_under(d, &areas).unwrap();
    assert_eq!(images.len(), 1, "the page image is under the area");
    d.apply(Op::Redact { areas, images, fill: None, terms: vec![], remove_hidden: false }).unwrap();
}

/// The saved page's pixel at a page point (1 px per point), with no boxes drawn (fill none).
fn pixel(bytes: Vec<u8>, x: u32, y: u32) -> [u8; 3] {
    let doc = Document::from_bytes(bytes, None).unwrap();
    let b = doc.render(&RenderRequest { annotations: false, ..RenderRequest::page(0, 1.0) }, &CancelToken::new()).unwrap();
    let i = ((y * b.width + x) * 4) as usize;
    [b.data[i], b.data[i + 1], b.data[i + 2]]
}

fn a_second_redaction_keeps_the_first_ones_pixels() {
    let base = doc();
    let mut d = open(&base);
    apply(&mut d, vec![(0, vec![[0.0, 0.0, 100.0, 100.0]])]);
    apply(&mut d, vec![(0, vec![[100.0, 100.0, 200.0, 200.0]])]);
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(pixel(out.clone(), 25, 25), [0, 0, 0], "the first area stays painted");
    assert_eq!(pixel(out.clone(), 175, 175), [0, 0, 0]);
    assert_eq!(pixel(out, 175, 25), [255, 255, 255]);
}

/// Two pages with one resources dictionary, the first drawing an image whose name is written with
/// an escape: redacting the second, which doesn't use it, once took it from the first.
fn a_shared_resource_named_with_an_escape_stays() {
    let stream = |s: &str| format!("<< /Length {} >>\nstream\n{s}\nendstream", s.len()).into_bytes();
    let mut d = open(&pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] /Resources << /XObject << /Im#201 7 0 R >> /Font << /F1 8 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
        stream("q 200 0 0 200 0 0 cm /Im#201 Do Q"),
        stream("BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
        b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\0\nendstream".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ]));
    d.apply(Op::Redact { areas: vec![(1, vec![[0.0, 20.0, 200.0, 60.0]])], images: vec![], fill: None, terms: vec![], remove_hidden: false }).unwrap();
    assert_eq!(pixel(d.to_bytes(&SaveOptions::default()).unwrap(), 100, 100), [0, 0, 0], "the first page still draws its image");
}

/// Shared resources drawn only through an inheriting Form XObject on an unredacted page, or
/// through a surviving annotation's `/AP /N` stream on a redacted page during a multi-page
/// redaction, stay intact.
fn inheriting_forms_and_surviving_appearances_keep_shared_resources() {
    let stream = |d: &str, s: &str| format!("<< {d} /Length {} >>\nstream\n{s}\nendstream", s.len()).into_bytes();
    // 1. Unredacted page 0 draws /FmKeep which omits /Resources and draws /Im#201 from /Pages.
    let mut d = open(&pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] /Resources << /XObject << /Im#201 7 0 R /FmKeep 9 0 R >> /Font << /F1 8 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
        stream("", "q /FmKeep Do Q"),
        stream("", "BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
        b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\0\nendstream".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200]", "q 200 0 0 200 0 0 cm /Im#201 Do Q"),
    ]));
    d.apply(Op::Redact { areas: vec![(1, vec![[0.0, 20.0, 200.0, 60.0]])], images: vec![], fill: None, terms: vec![], remove_hidden: false }).unwrap();
    assert_eq!(pixel(d.to_bytes(&SaveOptions::default()).unwrap(), 100, 100), [0, 0, 0], "inheriting Form XObject kept /Im#201");

    // 2. Both pages redacted in one Op::Redact; page 0 has a surviving stamp annotation whose
    // /AP /N omits /Resources and draws /Im#201.
    let mut d = open(&pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] /Resources << /XObject << /Im#201 7 0 R >> /Font << /F1 8 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R /Annots [9 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
        stream("", "BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
        stream("", "BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
        b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\0\nendstream".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        b"<< /Type /Annot /Subtype /Stamp /Rect [0 0 80 80] /AP << /N 10 0 R >> >>".to_vec(),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 80 80]", "q 80 0 0 80 0 0 cm /Im#201 Do Q"),
    ]));
    d.apply(Op::Redact {
        areas: vec![(0, vec![[0.0, 20.0, 200.0, 60.0]]), (1, vec![[0.0, 20.0, 200.0, 60.0]])],
        images: vec![],
        fill: None,
        terms: vec![],
        remove_hidden: false,
    })
    .unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    let doc = Document::from_bytes(out, None).unwrap();
    let b = doc.render(&RenderRequest { annotations: true, ..RenderRequest::page(0, 1.0) }, &CancelToken::new()).unwrap();
    let i = ((160 * b.width + 40) * 4) as usize;
    assert_eq!([b.data[i], b.data[i + 1], b.data[i + 2]], [0, 0, 0], "surviving annotation appearance kept /Im#201");
}

/// Undo and redo across a shared-resource redaction restore and re-retire the shared dictionary
/// identically through snapshot undo (#788).
fn undo_and_redo_restore_shared_resources_after_redaction() {
    let stream = |d: &str, s: &str| format!("<< {d} /Length {} >>\nstream\n{s}\nendstream", s.len()).into_bytes();
    let mut d = open(&pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 200 200] /Resources 9 0 R >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
        stream("", "q 200 0 0 200 0 0 cm /Im#201 Do Q"),
        stream("", "q /Fm#200 Do Q"),
        b"<< /Type /XObject /Subtype /Image /Width 1 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length 1 >>\nstream\n\0\nendstream".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        b"<< /XObject << /Im#201 7 0 R /Fm#200 10 0 R >> /Font << /F1 8 0 R >> >>".to_vec(),
        stream("/Type /XObject /Subtype /Form /BBox [0 0 200 200]", "BT /F1 20 Tf 20 150 Td (SECRET) Tj ET"),
    ]));
    d.apply(Op::Redact { areas: vec![(1, vec![[0.0, 20.0, 200.0, 60.0]])], images: vec![], fill: None, terms: vec!["SECRET".into()], remove_hidden: false }).unwrap();
    let after1 = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(pixel(after1.clone(), 100, 100), [0, 0, 0]);
    assert!(!Document::from_bytes(after1, None).unwrap().text_page(1).unwrap().text().contains("SECRET"));

    d.undo().unwrap();
    let undone = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(pixel(undone.clone(), 100, 100), [0, 0, 0]);
    assert!(Document::from_bytes(undone, None).unwrap().text_page(1).unwrap().text().contains("SECRET"));

    d.redo().unwrap();
    let after2 = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(pixel(after2.clone(), 100, 100), [0, 0, 0]);
    assert!(!Document::from_bytes(after2, None).unwrap().text_page(1).unwrap().text().contains("SECRET"));
}

fn images_are_found_on_pages_turned_since() {
    let mut d = open(&doc());
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    // Turned 90 degrees clockwise: the image's top-left pixel is now at the page's top right.
    let images = redact::images_under(&d, &[(0, vec![[150.0, 0.0, 200.0, 50.0]])]).unwrap();
    assert_eq!(images.len(), 1);
    let tl = images[0].quad[0];
    assert!((tl[0] - 200.0).abs() < 0.01 && tl[1].abs() < 0.01, "{:?}", images[0].quad);
}

fn text_goes_on_a_page_turned_in_a_page_list() {
    let mut d = open(&doc());
    d.apply(Op::SetPages { picks: vec![Pick { source: 0, page: 0, rotate: 0 }], options: Default::default() }).unwrap();
    d.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    // Turned 90 degrees clockwise, SECRET runs down the page near its right edge.
    let areas = vec![(0, vec![[140.0, 10.0, 175.0, 110.0]])];
    let images = redact::images_under(&d, &areas).unwrap();
    d.apply(Op::Redact { areas, images, fill: None, terms: vec![], remove_hidden: false }).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    let text = Document::from_bytes(out, None).unwrap().text_page(0).unwrap().text();
    assert!(!text.contains("SECRET") && text.contains("public"), "{text:?}");
}

/// H-4: a second redaction keeps the first one's pixels; images are found on pages turned since;
/// text goes on a page turned after the page list changed.
#[test]
fn redaction_holds_on_edited_pages() {
    let cases: &[(&str, fn())] = &[
        ("a_second_redaction_keeps_the_first_ones_pixels", a_second_redaction_keeps_the_first_ones_pixels),
        ("images_are_found_on_pages_turned_since", images_are_found_on_pages_turned_since),
        ("a_shared_resource_named_with_an_escape_stays", a_shared_resource_named_with_an_escape_stays),
        ("inheriting_forms_and_surviving_appearances_keep_shared_resources", inheriting_forms_and_surviving_appearances_keep_shared_resources),
        ("undo_and_redo_restore_shared_resources_after_redaction", undo_and_redo_restore_shared_resources_after_redaction),
        ("text_goes_on_a_page_turned_in_a_page_list", text_goes_on_a_page_turned_in_a_page_list),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}
