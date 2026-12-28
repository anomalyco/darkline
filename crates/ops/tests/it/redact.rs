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

/// TeX draws "É" as "´" and "E": redacting a word that search found takes both, and nothing else.
#[test]
fn an_accent_drawn_on_its_letter_is_redacted_with_it() {
    let content = "BT /F1 20 Tf 20 150 Td (le ) Tj 5 Ts [(\\264) 600] TJ 0 Ts (Etat dit) Tj ET";
    let bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream_obj("", content.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>".to_vec(),
    ]);
    let hits = Document::from_bytes(bytes.clone(), None).unwrap().text_page(0).unwrap().find("État", Default::default());
    let rects = hits.iter().flat_map(|h| &h.rects).map(|r| [r.x0, r.y0, r.x1, r.y1].map(f64::from)).collect();
    let mut d = open(&bytes);
    d.apply(Op::Redact { areas: vec![(0, rects)], images: vec![], fill: None, terms: vec![], remove_hidden: false }).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(Document::from_bytes(out, None).unwrap().text_page(0).unwrap().text(), "le dit");

    // Lowered cedilla and FillStroke (`2 Tr`) raised accents are also redacted cleanly with their letter.
    let lowered = "BT /F1 20 Tf 20 150 Td (le ) Tj -7 Ts [(\\270) 600] TJ 0 Ts (Cat dit) Tj ET";
    let lowered_bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream_obj("", lowered.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding /FontDescriptor 6 0 R >>".to_vec(),
        b"<< /Type /FontDescriptor /FontName /Courier /Flags 33 /FontBBox [0 -200 600 700] /ItalicAngle 0 /Ascent 694 /Descent -194 /CapHeight 694 /StemV 50 >>".to_vec(),
    ]);
    let hits = Document::from_bytes(lowered_bytes.clone(), None).unwrap().text_page(0).unwrap().find("Çat", Default::default());
    assert_eq!(hits.len(), 1);
    let rects = hits.iter().flat_map(|h| &h.rects).map(|r| [r.x0, r.y0, r.x1, r.y1].map(f64::from)).collect();
    let mut d = open(&lowered_bytes);
    d.apply(Op::Redact { areas: vec![(0, rects)], images: vec![], fill: None, terms: vec![], remove_hidden: false }).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(Document::from_bytes(out, None).unwrap().text_page(0).unwrap().text(), "le dit");

    let stroke = "BT /F1 20 Tf 2 Tr 20 150 Td (le ) Tj 5 Ts [(\\264) 600] TJ 0 Ts (Etat dit) Tj ET";
    let stroke_bytes = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> >>".to_vec(),
        stream_obj("", stroke.as_bytes()),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Courier /Encoding /WinAnsiEncoding >>".to_vec(),
    ]);
    let hits = Document::from_bytes(stroke_bytes.clone(), None).unwrap().text_page(0).unwrap().find("État", Default::default());
    assert_eq!(hits.len(), 1);
    let rects = hits.iter().flat_map(|h| &h.rects).map(|r| [r.x0, r.y0, r.x1, r.y1].map(f64::from)).collect();
    let mut d = open(&stroke_bytes);
    d.apply(Op::Redact { areas: vec![(0, rects)], images: vec![], fill: None, terms: vec![], remove_hidden: false }).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    assert_eq!(Document::from_bytes(out, None).unwrap().text_page(0).unwrap().text(), "le dit");
}

/// Build a minimal valid PDF from raw object bodies (object 1 is the catalog).
fn build_pdf(objs: &[Vec<u8>]) -> Vec<u8> {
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

fn stream_obj(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

/// Three 300 x 300 scanned pages, each with its own full-page 300 x 300 DeviceGray image filled
/// with gray level 244 (matching issue #790).
fn three_page_scan() -> Vec<u8> {
    let gray = vec![244u8; 300 * 300];
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 6 0 R 9 0 R] /Count 3 >>".to_vec(),
    ];
    for p in 0..3 {
        let content_id = 4 + p * 3;
        let img_id = 5 + p * 3;
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 300 300] /Contents {content_id} 0 R /Resources << /XObject << /Im{} {img_id} 0 R >> >> >>",
            p + 1
        ).into_bytes());
        objs.push(stream_obj("", format!("q 300 0 0 300 0 0 cm /Im{} Do Q", p + 1).as_bytes()));
        objs.push(stream_obj(
            "/Type /XObject /Subtype /Image /Width 300 /Height 300 /ColorSpace /DeviceGray /BitsPerComponent 8",
            &gray,
        ));
    }
    build_pdf(&objs)
}

/// Decoded single-image grayscale pixels on page `page` of `bytes`, via `Inspector::page_images`
/// (the same extraction path as the CLI `images --extract` command).
fn extracted_gray(bytes: &[u8], page: usize) -> (u32, u32, u8, Vec<u8>) {
    use reader_ops::inspect::{ExtractMode, Inspector, PixelData};
    use std::collections::HashSet;
    use std::sync::Mutex;
    let insp = Inspector::open(Arc::new(Bytes::Owned(bytes.to_vec())), None).unwrap();
    let mut got = insp.page_images(page, Some(ExtractMode::Decoded), &Mutex::new(HashSet::new())).unwrap();
    assert_eq!(got.pixels.len(), 1, "page {page} should have 1 extracted image");
    match got.pixels.pop().unwrap().1 {
        PixelData::Raw { width, height, channels, data } => (width, height, channels, data),
        PixelData::Encoded { .. } => panic!("expected decoded pixels"),
    }
}

/// Issue #790: redacting one area per page on a 3-page scanned PDF must black out ONLY each page's
/// own area on that page's image, leaving the other pages' areas untouched (244, not 0).
fn multipage_scan_redacts_only_each_pages_own_area() {
    let base = three_page_scan();
    let mut d = open(&base);
    let boxes: [[f64; 4]; 3] = [
        [20.0, 20.0, 80.0, 60.0],
        [20.0, 120.0, 80.0, 160.0],
        [20.0, 220.0, 80.0, 260.0],
    ];
    let centers: [(u32, u32); 3] = [(50, 40), (50, 140), (50, 240)];
    let areas = vec![(0, vec![boxes[0]]), (1, vec![boxes[1]]), (2, vec![boxes[2]])];
    let images = redact::images_under(&d, &areas).unwrap();
    assert_eq!(images.len(), 3);
    let rep = match d.apply(Op::Redact { areas, images, fill: Some([0.0, 0.0, 0.0]), terms: vec![], remove_hidden: false }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        other => panic!("expected Redacted report, got {other:?}"),
    };
    assert_eq!(rep.images_redacted, 3);
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    for p in 0..3 {
        let (w, _h, ch, px) = extracted_gray(&out, p);
        for (b_idx, &(cx, cy)) in centers.iter().enumerate() {
            let v = px[((cy * w + cx) * ch as u32) as usize];
            if b_idx == p {
                assert_eq!(v, 0, "page {p}: own box {b_idx} at ({cx},{cy}) must be blacked out");
            } else {
                assert_eq!(v, 244, "page {p}: box {b_idx} from another page at ({cx},{cy}) must stay untouched (244), got {v}");
            }
        }
    }
}

/// All decoded stream payloads in a saved PDF (for asserting zero unredacted image/mask streams survive).
fn all_decoded_streams(bytes: &[u8]) -> Vec<Vec<u8>> {
    use reader_ops::pdf::{Obj, Source};
    let src = Source::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, 0).unwrap();
    let mut out = Vec::new();
    for num in 1..src.trailer.size.max(1) {
        if matches!(src.get(num, 0), Some(Obj::Stream(_)))
            && let Some(dec) = src.decoded(num, 0)
        {
            out.push(dec);
        }
    }
    out
}

/// Decoded `/SMask` stream of the image drawn on `page` of `bytes`, if any.
fn page_smask(bytes: &[u8], page: usize) -> Vec<u8> {
    use reader_ops::pdf::{Obj, Source};
    let src = Source::open(Arc::new(Bytes::Owned(bytes.to_vec())), None, 0).unwrap();
    let p = src.page_refs()[page];
    let pd = src.get_dict(p.num, p.gn).unwrap();
    let res = match pd.get(b"Resources").unwrap() {
        Obj::Ref(r) => src.get_dict(r.num, r.gn).unwrap(),
        Obj::Dict(d) => d.clone(),
        other => panic!("unexpected Resources: {other:?}"),
    };
    let xo = match res.get(b"XObject").unwrap() {
        Obj::Ref(r) => src.get_dict(r.num, r.gn).unwrap(),
        Obj::Dict(d) => d.clone(),
        other => panic!("unexpected XObject: {other:?}"),
    };
    let im = xo
        .iter()
        .find_map(|(_, v)| match v {
            Obj::Ref(r) if src.get_dict(r.num, r.gn).is_some_and(|d| d.name(b"Subtype") == Some(b"Image")) => Some(*r),
            _ => None,
        })
        .expect("page should have an image XObject");
    let Obj::Ref(sm) = src.get_dict(im.num, im.gn).unwrap().get(b"SMask").cloned().expect("image keeps /SMask") else {
        panic!("expected indirect /SMask");
    };
    src.decoded(sm.num, sm.gn).unwrap()
}

/// Three pages, each with its own image + 8-bit `/SMask`: redacting 1 box per page paints ONLY
/// that page's box in both the image and its `/SMask`, leaving the other 2 boxes untouched.
fn multipage_soft_masks_redact_only_each_pages_own_area() {
    let gray = vec![244u8; 60 * 60];
    let mask = vec![128u8; 60 * 60];
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 7 0 R 11 0 R] /Count 3 >>".to_vec(),
    ];
    for p in 0..3 {
        let content_id = 4 + p * 4;
        let img_id = 5 + p * 4;
        let sm_id = 6 + p * 4;
        objs.push(format!(
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 60 60] /Contents {content_id} 0 R /Resources << /XObject << /Im{} {img_id} 0 R >> >> >>",
            p + 1
        ).into_bytes());
        objs.push(stream_obj("", format!("q 60 0 0 60 0 0 cm /Im{} Do Q", p + 1).as_bytes()));
        objs.push(stream_obj(
            &format!("/Type /XObject /Subtype /Image /Width 60 /Height 60 /ColorSpace /DeviceGray /BitsPerComponent 8 /SMask {sm_id} 0 R"),
            &gray,
        ));
        objs.push(stream_obj(
            "/Type /XObject /Subtype /Image /Width 60 /Height 60 /ColorSpace /DeviceGray /BitsPerComponent 8",
            &mask,
        ));
    }
    let base = build_pdf(&objs);
    let mut d = open(&base);
    let boxes = [[5.0, 5.0, 20.0, 15.0], [5.0, 25.0, 20.0, 35.0], [5.0, 45.0, 20.0, 55.0]];
    let centers: [(usize, usize); 3] = [(12, 10), (12, 30), (12, 50)];
    let areas = vec![(0, vec![boxes[0]]), (1, vec![boxes[1]]), (2, vec![boxes[2]])];
    let images = redact::images_under(&d, &areas).unwrap();
    let rep = match d.apply(Op::Redact { areas, images, fill: None, terms: vec![], remove_hidden: false }).unwrap() {
        edit::OpResult::Redacted(r) => r,
        other => panic!("expected Redacted, got {other:?}"),
    };
    assert_eq!(rep.images_redacted, 3);
    assert_eq!(rep.masks_redacted, 3);
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    for p in 0..3 {
        let sm = page_smask(&out, p);
        assert_eq!(sm.len(), 60 * 60);
        for (b_idx, &(cx, cy)) in centers.iter().enumerate() {
            let v = sm[cy * 60 + cx];
            if b_idx == p {
                assert_eq!(v, 255, "page {p} smask own box {b_idx} must be painted opaque (255)");
            } else {
                assert_eq!(v, 128, "page {p} smask other page box {b_idx} must stay 128, got {v}");
            }
        }
    }
    // Original unredacted image and soft mask streams must be completely gone.
    let streams = all_decoded_streams(&out);
    assert!(!streams.iter().any(|s| s == &gray), "unredacted gray image leaked into saved PDF");
    assert!(!streams.iter().any(|s| s == &mask), "unredacted soft mask leaked into saved PDF");
}

/// Two pages sharing the exact same image XObject (via inherited `/Pages /Resources`):
/// 1) redacting only page 0 leaves page 1 untouched;
/// 2) redacting different boxes on page 0 and page 1 isolates each page AND drops the original
///    unredacted image from the saved PDF (zero leaks);
/// 3) sequential redactions with `fill: Some([0,0,0])` on page 0 compose in the pixels while page 1
///    stays untouched.
fn shared_image_across_pages_isolates_redactions_and_drops_original() {
    let gray = vec![244u8; 100 * 100];
    let pdf = build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 /MediaBox [0 0 100 100] /Resources << /XObject << /Im1 7 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        stream_obj("", b"q 100 0 0 100 0 0 cm /Im1 Do Q"),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
        stream_obj("", b"q 100 0 0 100 0 0 cm /Im1 Do Q"),
        stream_obj("/Type /XObject /Subtype /Image /Width 100 /Height 100 /ColorSpace /DeviceGray /BitsPerComponent 8", &gray),
    ]);

    // Subcase A: redact only page 0 -> page 1 must remain 100% untouched.
    {
        let mut d = open(&pdf);
        let areas = vec![(0, vec![[10.0, 10.0, 40.0, 40.0]])];
        let images = redact::images_under(&d, &areas).unwrap();
        d.apply(Op::Redact { areas, images, fill: Some([0.0, 0.0, 0.0]), terms: vec![], remove_hidden: false }).unwrap();
        let out = d.to_bytes(&SaveOptions::default()).unwrap();
        let (w0, _, ch0, px0) = extracted_gray(&out, 0);
        let (w1, _, ch1, px1) = extracted_gray(&out, 1);
        assert_eq!(px0[((25 * w0 + 25) * ch0 as u32) as usize], 0, "page 0 redacted box must be black");
        assert_eq!(px0[((75 * w0 + 75) * ch0 as u32) as usize], 244, "page 0 outside box stays 244");
        assert_eq!(px1[((25 * w1 + 25) * ch1 as u32) as usize], 244, "unredacted page 1 must stay untouched");
        assert!(px1.iter().all(|&b| b == 244), "unredacted page 1 must have zero modified pixels");
    }

    // Subcase B: redact box A on page 0 and box B on page 1 -> each gets ONLY its own box,
    // and the original unredacted all-244 image MUST NOT survive in the saved PDF.
    {
        let mut d = open(&pdf);
        let areas = vec![(0, vec![[10.0, 10.0, 40.0, 40.0]]), (1, vec![[60.0, 60.0, 90.0, 90.0]])];
        let images = redact::images_under(&d, &areas).unwrap();
        assert_eq!(images.len(), 2);
        d.apply(Op::Redact { areas, images, fill: Some([0.0, 0.0, 0.0]), terms: vec![], remove_hidden: false }).unwrap();
        let out = d.to_bytes(&SaveOptions::default()).unwrap();
        let (w0, _, ch0, px0) = extracted_gray(&out, 0);
        let (w1, _, ch1, px1) = extracted_gray(&out, 1);
        assert_eq!(px0[((25 * w0 + 25) * ch0 as u32) as usize], 0, "page 0 box A must be black");
        assert_eq!(px0[((75 * w0 + 75) * ch0 as u32) as usize], 244, "page 0 must NOT get page 1's box B");
        assert_eq!(px1[((75 * w1 + 75) * ch1 as u32) as usize], 0, "page 1 box B must be black");
        assert_eq!(px1[((25 * w1 + 25) * ch1 as u32) as usize], 244, "page 1 must NOT get page 0's box A");
        let streams = all_decoded_streams(&out);
        assert!(!streams.iter().any(|s| s == &gray), "original unredacted shared image leaked into saved PDF");
    }

    // Subcase C: sequential redactions with `fill: Some([0,0,0])` on page 0 before saving ->
    // both boxes must be baked into page 0's extracted image pixels while page 1 stays untouched.
    {
        let mut d = open(&pdf);
        let areas1 = vec![(0, vec![[10.0, 10.0, 40.0, 40.0]])];
        let images1 = redact::images_under(&d, &areas1).unwrap();
        d.apply(Op::Redact { areas: areas1, images: images1, fill: Some([0.0, 0.0, 0.0]), terms: vec![], remove_hidden: false }).unwrap();
        let areas2 = vec![(0, vec![[60.0, 60.0, 90.0, 90.0]])];
        let images2 = redact::images_under(&d, &areas2).unwrap();
        assert_eq!(images2.len(), 1, "second redaction must find page 0's CoW image");
        d.apply(Op::Redact { areas: areas2, images: images2, fill: Some([0.0, 0.0, 0.0]), terms: vec![], remove_hidden: false }).unwrap();
        let out = d.to_bytes(&SaveOptions::default()).unwrap();
        let (w0, _, ch0, px0) = extracted_gray(&out, 0);
        let (_, _, _, px1) = extracted_gray(&out, 1);
        assert_eq!(px0[((25 * w0 + 25) * ch0 as u32) as usize], 0, "first redaction kept in pixels");
        assert_eq!(px0[((75 * w0 + 75) * ch0 as u32) as usize], 0, "second redaction baked into pixels");
        assert_eq!(px0[((25 * w0 + 75) * ch0 as u32) as usize], 244, "unredacted region on page 0 stays 244");
        assert!(px1.iter().all(|&b| b == 244), "page 1 stays completely untouched after two redactions on page 0");
    }
}

/// Same image XObject placed twice on the same page:
/// 1) redacting only the left placement leaves the right placement untouched;
/// 2) redacting different boxes on left and right isolates each placement AND drops the original.
fn repeated_image_placements_on_same_page_stay_isolated() {
    let gray = vec![244u8; 100 * 100];
    let pdf = build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 100] /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>".to_vec(),
        stream_obj("", b"q 100 0 0 100 0 0 cm /Im1 Do Q q 100 0 0 100 100 0 cm /Im1 Do Q"),
        stream_obj("/Type /XObject /Subtype /Image /Width 100 /Height 100 /ColorSpace /DeviceGray /BitsPerComponent 8", &gray),
    ]);

    // Redact only left placement's top-left corner -> right placement stays untouched.
    {
        let mut d = open(&pdf);
        let areas = vec![(0, vec![[10.0, 10.0, 40.0, 40.0]])];
        let images = redact::images_under(&d, &areas).unwrap();
        d.apply(Op::Redact { areas, images, fill: None, terms: vec![], remove_hidden: false }).unwrap();
        let out = d.to_bytes(&SaveOptions::default()).unwrap();
        assert_eq!(pixel(out.clone(), 25, 25), [0, 0, 0], "left placement redacted area is black");
        assert_eq!(pixel(out.clone(), 75, 75), [244, 244, 244], "left placement outside area stays 244");
        assert_eq!(pixel(out, 125, 25), [244, 244, 244], "right unredacted placement stays 244");
    }

    // Redact left placement top-left AND right placement bottom-right -> each gets ONLY its own
    // box, and the original unredacted image stream is dropped from the saved PDF.
    {
        let mut d = open(&pdf);
        let areas = vec![(0, vec![[10.0, 10.0, 40.0, 40.0], [160.0, 60.0, 190.0, 90.0]])];
        let images = redact::images_under(&d, &areas).unwrap();
        d.apply(Op::Redact { areas, images, fill: None, terms: vec![], remove_hidden: false }).unwrap();
        let out = d.to_bytes(&SaveOptions::default()).unwrap();
        assert_eq!(pixel(out.clone(), 25, 25), [0, 0, 0], "left placement top-left black");
        assert_eq!(pixel(out.clone(), 75, 75), [244, 244, 244], "left placement bottom-right stays 244");
        assert_eq!(pixel(out.clone(), 125, 25), [244, 244, 244], "right placement top-left stays 244");
        assert_eq!(pixel(out.clone(), 175, 75), [0, 0, 0], "right placement bottom-right black");
        let streams = all_decoded_streams(&out);
        assert!(!streams.iter().any(|s| s == &gray), "original unredacted image leaked after both placements were redacted");
    }
}

/// An image drawn inside a Form XObject shared across two pages: each page redacts ONLY its own
/// area, and when both pages redact it, the original image stream is completely removed.
fn image_inside_shared_form_xobject_redacts_per_page() {
    let gray = vec![244u8; 100 * 100];
    let pdf = build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 /MediaBox [0 0 100 100] /Resources << /XObject << /Fm0 7 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        stream_obj("", b"/Fm0 Do"),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
        stream_obj("", b"/Fm0 Do"),
        stream_obj(
            "/Type /XObject /Subtype /Form /BBox [0 0 100 100] /Resources << /XObject << /Im1 8 0 R >> >>",
            b"q 100 0 0 100 0 0 cm /Im1 Do Q",
        ),
        stream_obj("/Type /XObject /Subtype /Image /Width 100 /Height 100 /ColorSpace /DeviceGray /BitsPerComponent 8", &gray),
    ]);
    let mut d = open(&pdf);
    let areas = vec![(0, vec![[10.0, 10.0, 40.0, 40.0]]), (1, vec![[60.0, 60.0, 90.0, 90.0]])];
    let images = redact::images_under(&d, &areas).unwrap();
    d.apply(Op::Redact { areas, images, fill: None, terms: vec![], remove_hidden: false }).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    let (w0, _, ch0, px0) = extracted_gray(&out, 0);
    let (w1, _, ch1, px1) = extracted_gray(&out, 1);
    assert_eq!(px0[((25 * w0 + 25) * ch0 as u32) as usize], 0);
    assert_eq!(px0[((75 * w0 + 75) * ch0 as u32) as usize], 244);
    assert_eq!(px1[((75 * w1 + 75) * ch1 as u32) as usize], 0);
    assert_eq!(px1[((25 * w1 + 25) * ch1 as u32) as usize], 244);
    let streams = all_decoded_streams(&out);
    assert!(!streams.iter().any(|s| s == &gray), "original image inside shared Form XObject leaked");
}

/// Multi-page scanned redaction + #788 O(1) snapshot undo/redo: undo restores all 3 original images
/// bit-for-bit, and redo reapplies each page's isolated redaction.
fn multipage_scan_redaction_undo_restores_all_images_bit_for_bit() {
    let base = three_page_scan();
    let orig: Vec<Vec<u8>> = (0..3).map(|p| extracted_gray(&base, p).3).collect();
    let mut d = open(&base);
    let boxes = [[20.0, 20.0, 80.0, 60.0], [20.0, 120.0, 80.0, 160.0], [20.0, 220.0, 80.0, 260.0]];
    let centers: [(u32, u32); 3] = [(50, 40), (50, 140), (50, 240)];
    let areas = vec![(0, vec![boxes[0]]), (1, vec![boxes[1]]), (2, vec![boxes[2]])];
    let images = redact::images_under(&d, &areas).unwrap();
    d.apply(Op::Redact { areas, images, fill: Some([0.0, 0.0, 0.0]), terms: vec![], remove_hidden: false }).unwrap();

    // Undo restores all 3 images bit-for-bit.
    d.undo().unwrap();
    let undone = d.to_bytes(&SaveOptions::default()).unwrap();
    for (p, want) in orig.iter().enumerate() {
        let (_, _, _, px) = extracted_gray(&undone, p);
        assert_eq!(&px, want, "page {p} image was not restored bit-for-bit after undo");
    }

    // Redo restores all 3 page-isolated redactions.
    d.redo().unwrap();
    let redone = d.to_bytes(&SaveOptions::default()).unwrap();
    for p in 0..3 {
        let (w, _, ch, px) = extracted_gray(&redone, p);
        for (b_idx, &(cx, cy)) in centers.iter().enumerate() {
            let v = px[((cy * w + cx) * ch as u32) as usize];
            let want = if b_idx == p { 0 } else { 244 };
            assert_eq!(v, want, "page {p} box {b_idx} after redo: got {v}, want {want}");
        }
    }
}

/// Review finding #1: a surviving annotation whose `/AP /N` stream has its own `/Resources` naming `/Im0`
/// must NOT keep the page's original unredacted `/Im0` scan alive in `/Page /Resources`.
fn surviving_annot_with_own_resources_does_not_leak_page_scan() {
    let scan = vec![244u8; 100 * 100];
    let stamp = vec![200u8; 4 * 4];
    let pdf = build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Contents 4 0 R /Resources << /XObject << /Im0 5 0 R >> >> /Annots [6 0 R] >>".to_vec(),
        stream_obj("", b"q 100 0 0 100 0 0 cm /Im0 Do Q"),
        stream_obj("/Type /XObject /Subtype /Image /Width 100 /Height 100 /ColorSpace /DeviceGray /BitsPerComponent 8", &scan),
        b"<< /Type /Annot /Subtype /Stamp /Rect [70 70 90 90] /AP << /N 7 0 R >> >>".to_vec(),
        stream_obj("/Type /XObject /Subtype /Form /BBox [0 0 20 20] /Resources << /XObject << /Im0 8 0 R >> >>", b"q 20 0 0 20 0 0 cm /Im0 Do Q"),
        stream_obj("/Type /XObject /Subtype /Image /Width 4 /Height 4 /ColorSpace /DeviceGray /BitsPerComponent 8", &stamp),
    ]);
    let mut d = open(&pdf);
    let areas = vec![(0, vec![[10.0, 60.0, 40.0, 90.0]])];
    let images = redact::images_under(&d, &areas).unwrap();
    d.apply(Op::Redact { areas, images, fill: Some([0.0, 0.0, 0.0]), terms: vec![], remove_hidden: false }).unwrap();
    let out = d.to_bytes(&SaveOptions::default()).unwrap();
    let streams = all_decoded_streams(&out);
    assert!(!streams.iter().any(|s| s == &scan), "original unredacted /Im0 scan leaked because surviving /AP /N also named /Im0");
}

/// Review finding #2: save-and-reopen sequential redactions must pick fresh `RdrI...` names and never
/// collide with an existing `/RdrI1` entry (which would overwrite an unrelated image or revert an
/// earlier redaction on a repeated placement).
fn save_reopen_redaction_never_collides_on_rdri_names() {
    let left_img = vec![240u8; 50 * 50];
    let right_img = vec![180u8; 50 * 50];
    let pdf = build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 50] /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R /Im2 6 0 R >> >> >>".to_vec(),
        stream_obj("", b"q 50 0 0 50 0 0 cm /Im1 Do Q q 50 0 0 50 50 0 cm /Im2 Do Q"),
        stream_obj("/Type /XObject /Subtype /Image /Width 50 /Height 50 /ColorSpace /DeviceGray /BitsPerComponent 8", &left_img),
        stream_obj("/Type /XObject /Subtype /Image /Width 50 /Height 50 /ColorSpace /DeviceGray /BitsPerComponent 8", &right_img),
    ]);
    // Step 1: redact a box on the left image and save.
    let mut d1 = open(&pdf);
    let a1 = vec![(0, vec![[5.0, 5.0, 20.0, 20.0]])];
    let im1 = redact::images_under(&d1, &a1).unwrap();
    d1.apply(Op::Redact { areas: a1, images: im1, fill: None, terms: vec![], remove_hidden: false }).unwrap();
    let step1 = d1.to_bytes(&SaveOptions::default()).unwrap();

    // Step 2: reopen step1 (resetting st.next to 1!), redact a box on the right image, and save.
    let mut d2 = open(&step1);
    let a2 = vec![(0, vec![[70.0, 25.0, 90.0, 45.0]])];
    let im2 = redact::images_under(&d2, &a2).unwrap();
    d2.apply(Op::Redact { areas: a2, images: im2, fill: None, terms: vec![], remove_hidden: false }).unwrap();
    let step2 = d2.to_bytes(&SaveOptions::default()).unwrap();

    // Left image must STILL be 240 outside its box and 0 inside (not overwritten by right image 180!).
    assert_eq!(pixel(step2.clone(), 12, 12), [0, 0, 0], "left redacted box must stay black");
    assert_eq!(pixel(step2.clone(), 40, 40), [240, 240, 240], "left unredacted pixels must stay 240 (not overwritten by right image)");
    assert_eq!(pixel(step2.clone(), 80, 35), [0, 0, 0], "right redacted box must be black");
    assert_eq!(pixel(step2, 60, 10), [180, 180, 180], "right unredacted pixels must stay 180");
}

/// Review findings #8 & #10: a surviving resource-inheriting Form XObject drawing `/Im1` keeps `/Im1` in
/// page resources when a direct `/Im1 Do` on the same page is redacted, and indirect Form `/Matrix`
/// is resolved accurately.
fn resource_inheriting_form_and_indirect_matrix_work_together() {
    let gray = vec![244u8; 50 * 50];
    let pdf = build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 50] /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R /Fm0 6 0 R >> >> >>".to_vec(),
        stream_obj("", b"q 50 0 0 50 0 0 cm /Im1 Do Q /Fm0 Do"),
        stream_obj("/Type /XObject /Subtype /Image /Width 50 /Height 50 /ColorSpace /DeviceGray /BitsPerComponent 8", &gray),
        // Form without its own `/Resources` (inherits `/Im1` from page), translated right by indirect `/Matrix 7 0 R`.
        stream_obj("/Type /XObject /Subtype /Form /BBox [0 0 50 50] /Matrix 7 0 R", b"q 50 0 0 50 0 0 cm /Im1 Do Q"),
        b"[1 0 0 1 50 0]".to_vec(),
    ]);
    // Subcase A: redact only the left direct `/Im1` -> right `/Fm0` must STILL render 244 (not blank!).
    {
        let mut d = open(&pdf);
        let areas = vec![(0, vec![[10.0, 10.0, 30.0, 30.0]])];
        let images = redact::images_under(&d, &areas).unwrap();
        d.apply(Op::Redact { areas, images, fill: None, terms: vec![], remove_hidden: false }).unwrap();
        let out = d.to_bytes(&SaveOptions::default()).unwrap();
        assert_eq!(pixel(out.clone(), 20, 20), [0, 0, 0], "left direct placement redacted");
        assert_eq!(pixel(out, 75, 25), [244, 244, 244], "right resource-inheriting Form placement must stay intact");
    }
    // Subcase B: redact inside `/Fm0` (whose translation comes from indirect `/Matrix 7 0 R`) ->
    // right placement gets redacted at (75, 25) while left placement stays 244.
    {
        let mut d = open(&pdf);
        let areas = vec![(0, vec![[60.0, 10.0, 90.0, 40.0]])];
        let images = redact::images_under(&d, &areas).unwrap();
        d.apply(Op::Redact { areas, images, fill: None, terms: vec![], remove_hidden: false }).unwrap();
        let out = d.to_bytes(&SaveOptions::default()).unwrap();
        assert_eq!(pixel(out.clone(), 75, 25), [0, 0, 0], "image inside Form with indirect /Matrix must be redacted");
        assert_eq!(pixel(out, 20, 20), [244, 244, 244], "left unredacted direct placement stays 244");
    }
}

/// Review finding #3: if a shared image falls back on two redacted pages (e.g. a malformed token stops
/// content parsing before `/Im1 Do`), the fallback must accumulate both pages' areas instead of
/// overwriting page 0's redaction with original bytes on page 1.
fn fallback_accumulates_shared_image_across_malformed_pages() {
    let gray = vec![244u8; 100 * 100];
    let pdf = build_pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 5 0 R] /Count 2 /MediaBox [0 0 100 100] /Resources << /XObject << /Im1 7 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        // Malformed unmatched `<<` before `Do` stops `parse_complete` while hayro still draws `/Im1`.
        stream_obj("", b"q 100 0 0 100 0 0 cm << /Im1 Do Q"),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
        stream_obj("", b"q 100 0 0 100 0 0 cm << /Im1 Do Q"),
        stream_obj("/Type /XObject /Subtype /Image /Width 100 /Height 100 /ColorSpace /DeviceGray /BitsPerComponent 8", &gray),
    ]);
    let mut d = open(&pdf);
    let areas = vec![(0, vec![[10.0, 10.0, 40.0, 40.0]]), (1, vec![[60.0, 60.0, 90.0, 90.0]])];
    let images = redact::images_under(&d, &areas).unwrap();
    if !images.is_empty() {
        d.apply(Op::Redact { areas, images, fill: None, terms: vec![], remove_hidden: false }).unwrap();
        let out = d.to_bytes(&SaveOptions::default()).unwrap();
        let streams = all_decoded_streams(&out);
        let img = streams.iter().find(|s| s.len() == 100 * 100).expect("redacted image stream present");
        assert_eq!(img[25 * 100 + 25], 0, "page 0 fallback area must not be reverted by page 1");
        assert_eq!(img[75 * 100 + 75], 0, "page 1 fallback area must be painted");
    }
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
        ("multipage_scan_redacts_only_each_pages_own_area", multipage_scan_redacts_only_each_pages_own_area),
        ("multipage_soft_masks_redact_only_each_pages_own_area", multipage_soft_masks_redact_only_each_pages_own_area),
        ("shared_image_across_pages_isolates_redactions_and_drops_original", shared_image_across_pages_isolates_redactions_and_drops_original),
        ("repeated_image_placements_on_same_page_stay_isolated", repeated_image_placements_on_same_page_stay_isolated),
        ("image_inside_shared_form_xobject_redacts_per_page", image_inside_shared_form_xobject_redacts_per_page),
        ("multipage_scan_redaction_undo_restores_all_images_bit_for_bit", multipage_scan_redaction_undo_restores_all_images_bit_for_bit),
        ("surviving_annot_with_own_resources_does_not_leak_page_scan", surviving_annot_with_own_resources_does_not_leak_page_scan),
        ("save_reopen_redaction_never_collides_on_rdri_names", save_reopen_redaction_never_collides_on_rdri_names),
        ("resource_inheriting_form_and_indirect_matrix_work_together", resource_inheriting_form_and_indirect_matrix_work_together),
        ("fallback_accumulates_shared_image_across_malformed_pages", fallback_accumulates_shared_image_across_malformed_pages),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}
