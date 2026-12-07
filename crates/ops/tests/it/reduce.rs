//! Reduce File Size (`compress::reduce`), as the desktop and the phones call it: the copy has
//! every page, Lossless draws every page exactly as before, an encrypted document's copy stays
//! encrypted, a copy that isn't smaller says so, and a cancelled one leaves nothing.

use crate::common::Tmp;
use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::compress::{self, Level};
use reader_ops::edit::{self, EditDoc, EncryptOptions, Op, SaveMode, SaveOptions};
use std::sync::Arc;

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
    [format!("<< {dict} /Length {} >>\nstream\n", data.len()).as_bytes(), data, b"\nendstream"].concat()
}

/// Three pages: text, an unfiltered `side` x `side` RGB image drawn 100 pt wide, and text again;
/// everything unfiltered, so even Lossless has something to save.
fn sample(side: u32) -> Vec<u8> {
    let px: Vec<u8> = (0..side * side).flat_map(|i| [(i % side) as u8, (i / side) as u8, 128]).collect();
    let text = "BT /F1 12 Tf 72 720 Td (A line of text on the page.) Tj ET\n".repeat(40);
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 300 300] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Resources << /Font << /F1 8 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 7 0 R /Resources << /XObject << /Im1 9 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R /Resources << /Font << /F1 8 0 R >> >> >>".to_vec(),
        stream("", text.as_bytes()),
        stream("", b"q 100 0 0 100 50 50 cm /Im1 Do Q"),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        stream(&format!("/Type /XObject /Subtype /Image /Width {side} /Height {side} /ColorSpace /DeviceRGB /BitsPerComponent 8"), &px),
    ])
}

fn open(bytes: Vec<u8>, password: Option<&str>) -> EditDoc {
    edit::open(Arc::new(Bytes::Owned(bytes)), password, None).unwrap()
}

/// A cancel never pulled.
fn go() -> CancelToken {
    CancelToken::new()
}

fn pixels(d: &Document) -> Vec<Vec<u8>> {
    (0..d.page_count()).map(|p| d.render(&RenderRequest::page(p, 1.0), &CancelToken::new()).unwrap().data).collect()
}

#[test]
fn lossless_keeps_every_page_drawn_exactly_as_before() {
    let tmp = Tmp::new("reduce-lossless");
    let to = tmp.path("reduced.pdf");
    let doc = open(sample(400), None);
    let r = compress::reduce(&doc, Level::Lossless, &to, &go()).unwrap();
    assert_eq!(r.images, 0, "Lossless replaced images");
    assert_eq!(r.after, std::fs::metadata(&to).unwrap().len());
    assert!(r.smaller(), "{r:?}");
    let (a, b) = (Document::from_bytes(sample(400), None).unwrap(), Document::open_with_password(&to, None).unwrap());
    assert_eq!(b.page_count(), 3);
    assert!(pixels(&a) == pixels(&b), "a page draws differently after Lossless");
}

#[test]
fn every_level_keeps_every_page_and_the_unsaved_edits() {
    let tmp = Tmp::new("reduce-pages");
    let mut doc = open(sample(400), None);
    // An unsaved edit: a page taken out. The copy is of the document as edited.
    doc.apply(Op::SetPages { picks: doc.picks()[..2].to_vec(), options: Default::default() }).unwrap();
    for level in Level::ALL {
        let to = tmp.path(&format!("{}.pdf", level.name()));
        let r = compress::reduce(&doc, level, &to, &go()).unwrap();
        assert_eq!(Document::open_with_password(&to, None).unwrap().page_count(), 2, "{level:?}");
        assert_eq!(r.images, if level == Level::Lossless { 0 } else { 1 }, "{level:?}");
        let (bytes, m) = compress::reduce_to_bytes(&doc, level, &go()).unwrap();
        assert_eq!((m.after, Document::from_bytes(bytes, None).unwrap().page_count()), (r.after, 2), "{level:?} in memory");
    }
}

#[test]
fn an_encrypted_documents_copy_stays_encrypted() {
    let tmp = Tmp::new("reduce-encrypted");
    let e = EncryptOptions {
        user_password: "pw".into(),
        owner_password: "pw".into(),
        print: true,
        print_high_quality: true,
        modify: true,
        copy: true,
        annotate: true,
        fill_forms: true,
        accessibility: true,
        assemble: true,
        encrypt_metadata: true,
    };
    // A small image: encrypting and decrypting a big one is slow in a debug build.
    let locked = open(sample(100), None).to_bytes(&SaveOptions { mode: SaveMode::Rewrite, encrypt: Some(e), ..Default::default() }).unwrap();
    let doc = open(locked, Some("pw"));
    let to = tmp.path("reduced.pdf");
    let r = compress::reduce(&doc, Level::Balanced, &to, &go()).unwrap();
    assert_eq!(r.images, 1, "the image wasn't read with the password");
    assert!(Document::open_with_password(&to, None).is_err(), "the copy opens without the password");
    let d = Document::open_with_password(&to, Some("pw")).unwrap();
    assert!(d.is_encrypted());
    assert_eq!(d.page_count(), 3);
}

#[test]
fn a_copy_that_isnt_smaller_says_so() {
    let tmp = Tmp::new("reduce-not-smaller");
    let (first, second) = (tmp.path("first.pdf"), tmp.path("second.pdf"));
    let r = compress::reduce(&open(sample(400), None), Level::Smallest, &first, &go()).unwrap();
    assert!(r.smaller() && r.percent_smaller() > 0.0, "{r:?}");
    // Reduced already: nothing more to take out.
    let again = compress::reduce(&open(std::fs::read(&first).unwrap(), None), Level::Smallest, &second, &go()).unwrap();
    assert_eq!(again.before, r.after);
    assert!(!again.smaller(), "{again:?}");
}

/// An image made see-through by a colour key (`/Mask [0 0 0 0 0 0]`: its black isn't drawn)
/// stays see-through at the lossy levels. Encoded as JPEG it lost its key, and its black corners
/// covered the page.
#[test]
fn a_colour_keyed_image_stays_see_through() {
    let round = |i: u32| (i % 200).abs_diff(100).pow(2) + (i / 200).abs_diff(100).pow(2) < 90 * 90;
    let px: Vec<u8> = (0..200 * 200).flat_map(|i| if round(i) { [230, 140, 40] } else { [0, 0, 0] }).collect();
    let original = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 300] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>".to_vec(),
        stream("", b"0.2 0.4 0.8 rg 0 0 300 300 re f q 100 0 0 100 100 100 cm /Im1 Do Q"),
        stream("/Type /XObject /Subtype /Image /Width 200 /Height 200 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Mask [0 0 0 0 0 0]", &px),
    ]);
    let a = pixels(&Document::from_bytes(original.clone(), None).unwrap());
    let doc = open(original, None);
    for level in [Level::Balanced, Level::Smallest] {
        let b = pixels(&Document::from_bytes(compress::reduce_to_bytes(&doc, level, &go()).unwrap().0, None).unwrap());
        let black = a[0].chunks(4).zip(b[0].chunks(4)).filter(|(p, q)| p[2] > 150 && q[..3].iter().all(|&c| c < 60)).count();
        assert_eq!(black, 0, "{level:?}: {black} pixels of the page drawn black");
    }
}

#[test]
fn a_cancelled_reduce_leaves_nothing() {
    let tmp = Tmp::new("reduce-cancelled");
    let to = tmp.path("reduced.pdf");
    let cancel = CancelToken::new();
    cancel.cancel();
    let doc = open(sample(400), None);
    for level in Level::ALL {
        assert!(matches!(compress::reduce(&doc, level, &to, &cancel), Err(compress::Failed::Cancelled)), "{level:?}");
        assert!(!to.exists(), "{level:?} left a copy");
        assert!(matches!(compress::reduce_to_bytes(&doc, level, &cancel), Err(compress::Failed::Cancelled)), "{level:?} in memory");
    }
}
