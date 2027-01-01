//! Reduce File Size (`compress::reduce`), as the desktop and the phones call it: the copy has
//! every page, Lossless draws every page exactly as before, an encrypted document's copy stays
//! encrypted, a copy that isn't smaller says so, and a cancelled one leaves nothing.
//!
//! Then, on a tagged report built by hand (`report`): every level keeps what a reader sees of it
//! (its text, links, form values, annotations, outline, attachments, metadata and tags, and where
//! searches find their words), scales down only the images drawn finer than its resolution, draws
//! every page as it was but for JPEG's loss, is no larger than the level before, and keeps an
//! encrypted document's password and permissions, and counts a signature its copy no longer
//! holds. The corpus's real files, when they're there.

use crate::common::Tmp;
use reader_core::{CancelToken, Document, RenderRequest};
use reader_ops::Bytes;
use reader_ops::edit::compress::{self, Level};
use reader_ops::edit::{self, EditDoc, EncryptOptions, Op, SaveMode, SaveOptions};
use reader_ops::inspect::Inspector;
use serde_json::Value;
use std::collections::HashSet;
use std::sync::{Arc, Mutex};

fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
    pdf_with(objs, "")
}

/// [`pdf`] with more trailer entries.
fn pdf_with(objs: &[Vec<u8>], trailer: &str) -> Vec<u8> {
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
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R {trailer} >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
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

/// An image XObject: `side` x `side` pixels of `cs`, unfiltered unless `extra` names a filter.
fn image(side: u32, cs: &str, extra: &str, px: &[u8]) -> Vec<u8> {
    stream(&format!("/Type /XObject /Subtype /Image /Width {side} /Height {side} /ColorSpace /{cs} /BitsPerComponent 8 {extra}"), px)
}

/// A tagged four-page report, every stream unfiltered, with what a reduced copy must keep: text
/// (a heading and a paragraph tagged), links (to a web page, to a page, to a named destination),
/// a highlight and a note, a text field and a checkbox with values, an outline (one entry by name),
/// an attachment, Info and XMP metadata, a turned page, and an OCR'd scan (invisible text over a
/// page-sized image). Its images, as drawn: page 1 a 450 px RGB gradient at 324 dpi; page 2 a
/// 140 px JPEG saved at quality 75 at 100.8 dpi; page 3, over a blue fill, a 300 px gray gradient with a round soft
/// mask at 108 dpi (two channels decoded) and a 300 px RGB one sharing that mask at 270 dpi (four);
/// page 4 the 600 px scan at 144 dpi.
fn report() -> Vec<u8> {
    let rgb = |side: u32, b: u8| -> Vec<u8> { (0..side * side).flat_map(|i| [(i % side * 255 / side) as u8, (i / side * 255 / side) as u8, b]).collect() };
    let round = |side: i64, i: i64| (i % side - side / 2).pow(2) + (i / side - side / 2).pow(2) < (side / 2 - 4).pow(2);
    let mut jpeg = Vec::new();
    jpeg_encoder::Encoder::new(&mut jpeg, 75).encode(&rgb(140, 200), 140, 140, jpeg_encoder::ColorType::Rgb).unwrap();
    let gray: Vec<u8> = (0..300 * 300).map(|i| ((i % 300 + i / 300) * 255 / 600) as u8).collect();
    let mask: Vec<u8> = (0..300 * 300).map(|i| if round(300, i) { 255 } else { 0 }).collect();
    // The scan: paper with a dark band where the words are.
    let scan: Vec<u8> = (0..600 * 600).map(|i| if (280..330).contains(&(i / 600)) && (60..520).contains(&(i % 600)) { 40 } else { 235 }).collect();
    let xmp = br#"<?xpacket begin="" id="W5M0MpCehiHzreSzNTczkc9d"?><x:xmpmeta xmlns:x="adobe:ns:meta/"><rdf:RDF xmlns:rdf="http://www.w3.org/1999/02/22-rdf-syntax-ns#"><rdf:Description rdf:about="" xmlns:dc="http://purl.org/dc/elements/1.1/"><dc:title><rdf:Alt><rdf:li xml:lang="x-default">Annual report</rdf:li></rdf:Alt></dc:title></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end="r"?>"#;
    let objs: Vec<Vec<u8>> = vec![
        // 1-6: catalog, pages.
        b"<< /Type /Catalog /Pages 2 0 R /Outlines 20 0 R /AcroForm << /Fields [16 0 R 17 0 R] >> /Names << /Dests 23 0 R /EmbeddedFiles 24 0 R >> /Metadata 26 0 R /MarkInfo << /Marked true >> /StructTreeRoot 27 0 R /Lang (en) >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R 6 0 R] /Count 4 /MediaBox [0 0 300 300] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 7 0 R /Resources << /Font << /F1 11 0 R >> /XObject << /Im1 12 0 R >> >> /Annots [14 0 R 15 0 R 18 0 R 19 0 R] /StructParents 0 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 8 0 R /Resources << /Font << /F1 11 0 R >> /XObject << /Im2 13 0 R >> >> /Annots [16 0 R 17 0 R 35 0 R] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 9 0 R /Rotate 90 /Resources << /Font << /F1 11 0 R >> /XObject << /Im3 30 0 R /Im4 31 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 10 0 R /Resources << /Font << /F1 11 0 R >> /XObject << /Im5 32 0 R >> >> >>".to_vec(),
        // 7-10: contents.
        stream("", b"/H1 << /MCID 0 >> BDC BT /F1 18 Tf 20 260 Td (Annual report) Tj ET EMC\n/P << /MCID 1 >> BDC BT /F1 10 Tf 20 240 Td (Revenue grew this year.) Tj ET EMC\nBT /F1 10 Tf 20 220 Td (See chapter two.) Tj ET\nq 100 0 0 100 180 20 cm /Im1 Do Q"),
        stream("", b"BT /F1 12 Tf 20 260 Td (Chapter two) Tj ET\nBT /F1 10 Tf 20 200 Td (Name:) Tj ET\nBT /F1 10 Tf 20 170 Td (Agree:) Tj ET\nq 100 0 0 100 180 20 cm /Im2 Do Q"),
        stream("", b"0.2 0.4 0.8 rg 0 0 300 300 re f\nq 200 0 0 200 10 10 cm /Im3 Do Q\nq 80 0 0 80 215 150 cm /Im4 Do Q\nBT /F1 10 Tf 20 280 Td (Turned page) Tj ET"),
        stream("", b"q 300 0 0 300 0 0 cm /Im5 Do Q\nBT 3 Tr /F1 14 Tf 30 140 Td (Invoice total 1234.56) Tj ET"),
        // 11-19: font, images, annotations.
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /Encoding /WinAnsiEncoding >>".to_vec(),
        image(450, "DeviceRGB", "", &rgb(450, 160)),
        image(140, "DeviceRGB", "/Filter /DCTDecode", &jpeg),
        b"<< /Type /Annot /Subtype /Link /Rect [18 256 160 278] /Border [0 0 0] /A << /S /URI /URI (https://example.com/report) >> >>".to_vec(),
        b"<< /Type /Annot /Subtype /Link /Rect [18 236 140 252] /Border [0 0 0] /Dest [4 0 R /XYZ 0 300 0] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Widget /FT /Tx /T (name) /V (Ada) /Rect [60 195 170 212] /P 4 0 R /F 4 >>".to_vec(),
        b"<< /Type /Annot /Subtype /Widget /FT /Btn /T (agree) /V /Yes /AS /Yes /Rect [60 165 75 180] /P 4 0 R /F 4 >>".to_vec(),
        b"<< /Type /Annot /Subtype /Link /Rect [18 216 120 232] /Border [0 0 0] /Dest (chapter2) >>".to_vec(),
        b"<< /Type /Annot /Subtype /Highlight /Rect [18 236 140 252] /QuadPoints [20 250 130 250 20 238 130 238] /C [1 1 0] /Contents (check the figure) /T (Reviewer) >>".to_vec(),
        // 20-29: outline, names, attachment, XMP, structure.
        b"<< /Type /Outlines /First 21 0 R /Last 22 0 R /Count 2 >>".to_vec(),
        b"<< /Title (Report) /Parent 20 0 R /Next 22 0 R /Dest [3 0 R /Fit] >>".to_vec(),
        b"<< /Title (Chapter 2) /Parent 20 0 R /Prev 21 0 R /Dest (chapter2) >>".to_vec(),
        b"<< /Names [(chapter2) [4 0 R /XYZ 0 300 0]] >>".to_vec(),
        b"<< /Names [(notes.txt) 25 0 R] >>".to_vec(),
        b"<< /Type /Filespec /F (notes.txt) /UF (notes.txt) /EF << /F 33 0 R >> >>".to_vec(),
        stream("/Type /Metadata /Subtype /XML", xmp),
        b"<< /Type /StructTreeRoot /K [28 0 R 29 0 R] /ParentTree 34 0 R >>".to_vec(),
        b"<< /Type /StructElem /S /H1 /P 27 0 R /Pg 3 0 R /K 0 >>".to_vec(),
        b"<< /Type /StructElem /S /P /P 27 0 R /Pg 3 0 R /K 1 >>".to_vec(),
        // 30-36: images, the attachment's bytes, the parent tree, a note, the Info dictionary.
        image(300, "DeviceGray", "/SMask 36 0 R", &gray),
        // Sharing the soft mask above: its alpha is dropped from the JPEG, kept by the /SMask.
        image(300, "DeviceRGB", "/SMask 36 0 R", &rgb(300, 90)),
        image(600, "DeviceGray", "", &scan),
        stream("/Type /EmbeddedFile /Params << /Size 18 >>", b"remember the milk\n"),
        b"<< /Nums [0 [28 0 R 29 0 R]] >>".to_vec(),
        b"<< /Type /Annot /Subtype /Text /Rect [250 260 270 280] /Contents (Sign here) /T (Ada) >>".to_vec(),
        image(300, "DeviceGray", "", &mask),
        b"<< /Title (Annual report) /Author (Ada) /Subject (Reduce file size) >>".to_vec(),
    ];
    pdf_with(&objs, "/Info 37 0 R")
}

/// `v` without object ids ("12 0"), which a rewrite renumbers.
fn without_ids(v: &mut Value) {
    match v {
        Value::Object(m) => {
            m.retain(|_, v| !v.as_str().is_some_and(|s| s.contains(' ') && s.split(' ').all(|n| n.parse::<u32>().is_ok())));
            m.values_mut().for_each(without_ids);
        }
        Value::Array(a) => a.iter_mut().for_each(without_ids),
        _ => {}
    }
}

/// What a reader gets from a document, by name: the summary's counts (links, form fields,
/// annotations by type, attachments, signatures, tags, XMP...), and the things themselves: each
/// page's size, rotation and text, its links (named destinations resolved) and annotations, the
/// form's fields and values, the outline, the attachments, the metadata (Info and XMP), the tagged
/// headings, and where searches find their words. Object ids and the file's layout aside.
fn parts(bytes: &[u8], password: Option<&str>) -> Vec<(String, Value)> {
    let insp = Inspector::open(Arc::new(Bytes::Owned(bytes.to_vec())), password).unwrap();
    let doc = Document::from_bytes(bytes.to_vec(), password).unwrap();
    let json = |v: Value| {
        let mut v = v;
        without_ids(&mut v);
        v
    };
    let mut summary = serde_json::to_value(insp.summary()).unwrap();
    // How the file is laid out, not what it holds: a rewrite changes them.
    for k in ["file_size", "objects", "incremental_updates", "linearized"] {
        summary.as_object_mut().unwrap().remove(k);
    }
    let mut out = vec![("summary".to_string(), json(summary))];
    for p in 0..doc.page_count() {
        let text = doc.text_page(p).unwrap().text();
        let page = serde_json::json!({ "facts": serde_json::to_value(insp.page_facts(p).unwrap()).unwrap(), "text": text, "links": insp.links(p).unwrap(), "annotations": insp.annotations(p).unwrap() });
        out.push((format!("page {}", p + 1), json(page)));
    }
    out.push(("form".into(), json(serde_json::to_value(insp.form()).unwrap())));
    out.push(("outline".into(), json(serde_json::to_value(insp.outline()).unwrap())));
    out.push(("attachments".into(), json(serde_json::to_value(insp.attachments()).unwrap())));
    out.push(("metadata".into(), serde_json::to_value(edit::get_metadata(&open(bytes.to_vec(), password), true)).unwrap()));
    out.push(("headings".into(), Value::String(format!("{:?}", doc.structure_headings()))));
    for q in ["Revenue grew", "Chapter two", "1234.56"] {
        let hits: Vec<String> = (0..doc.page_count()).flat_map(|p| doc.text_page(p).unwrap().find(q, Default::default())).map(|h| format!("{} {:?}", h.page, h.rects)).collect();
        out.push((format!("search {q:?}"), Value::from(hits)));
    }
    out
}

#[test]
fn every_level_keeps_what_a_reader_sees() {
    let original = report();
    let before = parts(&original, None);
    // Every part is there to keep (a fixture that lost one wouldn't test it).
    let summary = &before[0].1;
    assert_eq!((&summary["links"], &summary["form_fields"], &summary["attachments"], &summary["tagged"]), (&3.into(), &2.into(), &1.into(), &true.into()), "{summary}");
    let doc = open(original, None);
    for level in Level::ALL {
        let (bytes, _) = compress::reduce_to_bytes(&doc, level, &go()).unwrap();
        for ((what, a), (_, b)) in before.iter().zip(parts(&bytes, None)) {
            assert_eq!(*a, b, "{level:?}: {what} changed");
        }
    }
}


/// An image as drawn: page, pixels wide and high, filters, dpi drawn, bytes stored.
type Drawn = (usize, (u32, u32), Vec<String>, f32, usize);

/// Each image as drawn, in page order.
fn images(bytes: &[u8]) -> Vec<Drawn> {
    let insp = Inspector::open(Arc::new(Bytes::Owned(bytes.to_vec())), None).unwrap();
    (0..insp.page_count())
        .flat_map(|p| {
            let r = insp.page_images(p, None, &Mutex::new(HashSet::new())).unwrap();
            r.placements.iter().map(|pl| {
                let i = r.images.iter().find(|i| i.id == pl.image).unwrap();
                (pl.page, (i.width, i.height), i.filters.clone(), pl.dpi[0].max(pl.dpi[1]), i.encoded_bytes)
            }).collect::<Vec<_>>()
        })
        .collect()
}

/// Per page, the pixels of `b` more than `by` off `a`'s in a channel.
fn unlike(a: &[Vec<u8>], b: &[Vec<u8>], by: u8) -> Vec<usize> {
    a.iter().zip(b).map(|(a, b)| a.chunks(4).zip(b.chunks(4)).filter(|(p, q)| (0..3).any(|c| p[c].abs_diff(q[c]) > by)).count()).collect()
}

/// Balanced and Smallest scale the images drawn finer than their resolution down to it, and no
/// others: none is scaled up, and a JPEG already coarse enough, saved no finer than the level's
/// quality, is left as it was.
#[test]
fn lossy_levels_scale_down_only_images_finer_than_their_resolution() {
    let original = report();
    let before = images(&original);
    let doc = open(original, None);
    for level in [Level::Balanced, Level::Smallest] {
        let dpi = level.images().unwrap().0;
        let after = images(&compress::reduce_to_bytes(&doc, level, &go()).unwrap().0);
        assert_eq!(after.len(), before.len(), "{level:?}: images drawn");
        for (b, a) in before.iter().zip(&after) {
            let page = b.0;
            assert_eq!(a.0, page, "{level:?}: the pages drawing images");
            if b.3 > dpi * 1.1 {
                assert!(a.3 <= dpi * 1.02 && a.3 >= dpi * 0.9, "{level:?}: page {page}'s image, drawn at {} dpi, now {} dpi", b.3, a.3);
            } else {
                assert_eq!(a.1, b.1, "{level:?}: page {page}'s image, drawn at {} dpi, was scaled", b.3);
            }
            if b.3 <= dpi && b.2 == ["DCTDecode"] {
                assert_eq!((&a.2, a.4), (&b.2, b.4), "{level:?}: page {page}'s JPEG, drawn at {} dpi, was encoded again", b.3);
            }
        }
    }
}

#[test]
fn shared_image_resolution_follows_the_user_unit_of_each_page() {
    let same = "q 72 0 0 18 0 0 cm /Im Do Q";
    let sample = |unit: &str, drawing: &str| pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 72 72] /Resources << /XObject << /Im 6 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 8 0 R /UserUnit 7 0 R >>".to_vec(),
        stream("", same.as_bytes()),
        image(300, "DeviceGray", "", &vec![128; 300 * 300]),
        unit.as_bytes().to_vec(),
        stream("", drawing.as_bytes()),
    ]);
    // The same 72 units span one inch on the first page and 4 1/6 inches on the second.
    // At the largest supported unit, even 0.004 dpi must count. An invalid unit defaults to 1.
    for (unit, drawing, side) in [
        ("4.16666667", same, 300),
        ("75000", same, 300),
        // A 300 pt wide drawing whose corners all round to the same point in page space.
        ("75000", "q 0.004 0 0 0.002 0 0 cm /Im Do Q", 300),
        // Collinear axes still have no area, even after scaling them to individual pixels.
        ("75000", "q 1 3 3 9 0 0 cm /Im Do Q", 150),
        ("0", same, 150),
    ] {
        let out = compress::reduce_to_bytes(&open(sample(unit, drawing), None), Level::Balanced, &go()).unwrap().0;
        let drawn = images(&out);
        assert_eq!(drawn.len(), 2);
        assert_eq!(drawn[1].1, (side, side), "UserUnit {unit}, drawing {drawing}");
    }

    let doc = Document::from_bytes(sample("4.16666667", same), None).unwrap();
    let insp = Inspector::from_document(&doc).unwrap();
    let a = insp.page_image_hits(0).unwrap().remove(0);
    let b = insp.page_image_hits(1).unwrap().remove(0);
    assert_eq!(a.placement.dpi, [300.0, 1200.0]);
    assert_eq!(b.placement.dpi, [72.0, 288.0]);
    assert_eq!(a.placement.quad, b.placement.quad);
    assert_eq!(a.visible_bbox, b.visible_bbox);
    assert_eq!(a.pixels_per_unit, b.pixels_per_unit);
    assert_eq!(b.pixels_per_unit, 300.0 / 18.0);

    // Extreme scale/UserUnit edge cases: determinant overflow/underflow, f32 overflow on one
    // axis, and f32 subnormal underflow must all keep the valid low-DPI axis intact.
    let tiny_unit = format!("0.{}1", "0".repeat(199));
    let huge_draw = format!("q 3{} 0 0 3{} 0 0 cm /Im Do Q", "0".repeat(202), "0".repeat(202));
    let aniso_draw = format!("q 0.{}1 0 0 300 0 0 cm /Im Do Q", "0".repeat(37));
    let subnormal_draw = format!("q 1{} 0 0 1{} 0 0 cm /Im Do Q", "0".repeat(46), "0".repeat(46));
    for (unit, drawing, side) in [
        (tiny_unit.as_str(), huge_draw.as_str(), 300),
        ("1", aniso_draw.as_str(), 300),
        ("75000", subnormal_draw.as_str(), 300),
    ] {
        let out = compress::reduce_to_bytes(&open(sample(unit, drawing), None), Level::Balanced, &go()).unwrap().0;
        let drawn = images(&out);
        assert_eq!(drawn.len(), 2);
        assert_eq!(drawn[1].1, (side, side), "extreme UserUnit {unit}");
    }

    // Tiny UserUnit near f64 limits must not overflow 72.0 / UserUnit before scaling by axis length.
    let min_unit = format!("0.{}1", "0".repeat(307));
    let max_draw = format!("q 1{} 0 0 1{} 0 0 cm /Im Do Q", "0".repeat(308), "0".repeat(308));
    let tiny_pdf = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 72 72] /Resources << /XObject << /Im 5 0 R >> >> >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /Contents 4 0 R /UserUnit {min_unit} >>").into_bytes(),
        stream("", max_draw.as_bytes()),
        image(1, "DeviceGray", "", &[128]),
    ]);
    let tiny_doc = Document::from_bytes(tiny_pdf, None).unwrap();
    let tiny_insp = Inspector::from_document(&tiny_doc).unwrap();
    let tiny_imgs = tiny_insp.page_images(0, None, &std::sync::Mutex::new(std::collections::HashSet::new())).unwrap();
    assert_eq!(tiny_imgs.placements.len(), 1);
    assert_eq!(tiny_imgs.placements[0].dpi, [72.0, 72.0]);

    let warns = |page: &Value| page["issues"].as_array().unwrap().iter().any(|i| i["message"].as_str().is_some_and(|s| s.contains("Low resolution image")));
    let page = reader_ops::query::page(&doc, 1);
    assert_eq!(page["images"][0]["dpi"], 72.0);
    assert!(warns(&page));
    let at_limit = reader_ops::query::page(&Document::from_bytes(sample("2", same), None).unwrap(), 1);
    assert_eq!(at_limit["images"][0]["dpi"], 150.0);
    assert!(!warns(&at_limit));

    // Sub-0.01 dpi warnings use bounded scientific notation, and collinear placements are ignored.
    let sub_centi = reader_ops::query::page(&Document::from_bytes(sample("75000", same), None).unwrap(), 1);
    let msg = sub_centi["issues"][0]["message"].as_str().unwrap();
    assert_eq!(msg, "Low resolution image: 4.00e-3 dpi (below 150 dpi)");
    let collinear = reader_ops::query::page(&Document::from_bytes(sample("75000", "q 1 3 3 9 0 0 cm /Im Do Q"), None).unwrap(), 1);
    assert!(collinear["images"].as_array().unwrap().is_empty());
    assert!(!warns(&collinear));
}

#[test]
fn a_thumbnail_does_not_set_the_resolution_of_a_shared_image() {
    // Both page orders: thumbnail first, then full page, and vice versa.
    for (p1, p2, full_idx) in [
        (b"q 36 0 0 36 0 0 cm /Im Do Q".as_slice(), b"q 144 0 0 144 0 0 cm /Im Do Q".as_slice(), 1usize),
        (b"q 144 0 0 144 0 0 cm /Im Do Q".as_slice(), b"q 36 0 0 36 0 0 cm /Im Do Q".as_slice(), 0usize),
    ] {
        let original = pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 144 144] /Resources << /XObject << /Im 7 0 R >> >> >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
            stream("", p1),
            stream("", p2),
            image(400, "DeviceGray", "", &vec![128; 400 * 400]),
        ]);
        let out = compress::reduce_to_bytes(&open(original, None), Level::Balanced, &go()).unwrap().0;
        let drawn = images(&out);
        // At 150 dpi the two-inch drawing needs 300 pixels, even though the thumbnail needs only 75.
        assert_eq!(drawn.len(), 2);
        assert_eq!(drawn[full_idx].1, (300, 300));
        assert_eq!(drawn[full_idx].3, 150.0);
    }

    // Stretched placement (100 dpi horizontally, 800 dpi vertically): Balanced (150 dpi) must not
    // use the squashed 800 dpi axis to destroy the 100 dpi horizontal resolution.
    let stretched = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 288 144] /Resources << /XObject << /Im 5 0 R >> >> >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>".to_vec(),
        stream("", b"q 288 0 0 36 0 0 cm /Im Do Q"),
        image(400, "DeviceGray", "", &vec![128; 400 * 400]),
    ]);
    let out = compress::reduce_to_bytes(&open(stretched, None), Level::Balanced, &go()).unwrap().0;
    let drawn = images(&out);
    assert_eq!(drawn.len(), 1);
    assert_eq!(drawn[0].1, (400, 400));

    // Degenerate zero-area placements (zero-width or collinear rank-1 CTM) alongside a normal one
    // do not block compression.
    for degen_cm in [b"q 0 0 0 144 0 0 cm /Im Do Q".as_slice(), b"q 1440 0 1440 0 0 0 cm /Im Do Q".as_slice()] {
        let degen = pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R 4 0 R] /Count 2 /MediaBox [0 0 144 144] /Resources << /XObject << /Im 7 0 R >> >> >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 5 0 R >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 6 0 R >>".to_vec(),
            stream("", degen_cm),
            stream("", b"q 144 0 0 144 0 0 cm /Im Do Q"),
            image(400, "DeviceGray", "", &vec![128; 400 * 400]),
        ]);
        let out = compress::reduce_to_bytes(&open(degen, None), Level::Balanced, &go()).unwrap().0;
        let drawn = images(&out);
        assert_eq!(drawn[1].1, (300, 300));
        assert_eq!(drawn[1].3, 150.0);
    }
}

/// `side` x `side` RGB pixels with grain: gradients under a fixed pseudo-random noise, so how
/// finely a JPEG of them was saved shows in its size.
fn grain(side: u32) -> Vec<u8> {
    let mut seed = 0x2545_f491u32;
    (0..side * side)
        .flat_map(|i| {
            seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
            let n = seed >> 24 & 31;
            [(i % side * 200 / side + n) as u8, (i / side * 200 / side + n) as u8, (120 + n) as u8]
        })
        .collect()
}

fn jpeg(px: &[u8], side: u32, quality: u8) -> Vec<u8> {
    let mut out = Vec::new();
    jpeg_encoder::Encoder::new(&mut out, quality).encode(px, side as u16, side as u16, jpeg_encoder::ColorType::Rgb).unwrap();
    out
}

/// One page drawing each of `jpegs` (240 px, DCTDecode) 144 pt wide: 120 dpi, under Balanced's 150.
fn jpegs_at_120_dpi(jpegs: &[&[u8]]) -> Vec<u8> {
    let names: String = (0..jpegs.len()).map(|i| format!("/Im{i} {} 0 R ", 5 + i)).collect();
    let draw: String = (0..jpegs.len()).map(|i| format!("q 144 0 0 144 {} 20 cm /Im{i} Do Q\n", 20 + 160 * i)).collect();
    let mut objs = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        format!("<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 {} 200] >>", 40 + 160 * jpegs.len()).into_bytes(),
        format!("<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << {names}>> >> >>").into_bytes(),
        stream("", draw.as_bytes()),
    ];
    objs.extend(jpegs.iter().map(|j| image(240, "DeviceRGB", "/Filter /DCTDecode", j)));
    pdf(&objs)
}

/// A JPEG drawn no finer than a level's resolution but saved far finer than the level's quality
/// (98 at Balanced's 75) is saved again at the level's quality and at its size, a tenth or more
/// smaller, and the page still looks the same; one saved coarser (50) is left byte for byte.
#[test]
fn a_jpeg_saved_finer_than_the_level_is_saved_again_at_its_size() {
    let px = grain(240);
    let (fine, coarse) = (jpeg(&px, 240, 98), jpeg(&px, 240, 50));
    let original = jpegs_at_120_dpi(&[&fine, &coarse]);
    let before = images(&original);
    let out = compress::reduce_to_bytes(&open(original.clone(), None), Level::Balanced, &go()).unwrap().0;
    let after = images(&out);
    assert_eq!(after.len(), 2);
    for (b, a) in before.iter().zip(&after) {
        assert_eq!((a.1, &a.2), (b.1, &b.2), "an image was scaled or isn't a JPEG now");
    }
    assert!(after[0].4 * 10 <= before[0].4 * 9, "the quality 98 JPEG: {} bytes from {}", after[0].4, before[0].4);
    assert!(has(&out, &coarse), "the quality 50 JPEG was saved again");
    let (a, b) = (pixels(&Document::from_bytes(original, None).unwrap()), pixels(&Document::from_bytes(out, None).unwrap()));
    let n = unlike(&a, &b, 48)[0];
    assert!(n < 50, "{n} pixels unlike the original's");
}

/// A JPEG whose header is broken where its quantization tables are (a crafted file) is left as
/// it is and the copy is made, with no read past the stream; one whose header reads but whose
/// image data is cut short is decoded as far as it goes, and the copy is made.
#[test]
fn a_jpeg_with_a_broken_header_is_left_alone() {
    let fine = jpeg(&grain(240), 240, 98);
    let soi = |rest: &[u8]| [&[0xFF, 0xD8][..], rest].concat();
    let table = [0x40u8; 64];
    for (what, data, kept) in [
        ("a table cut short", soi(&[&[0xFF, 0xDB, 0x00, 0x43, 0x00][..], &table[..10]].concat()), true),
        ("a length past the end", soi(&[&[0xFF, 0xDB, 0xFF, 0xFF, 0x00][..], &table].concat()), true),
        ("a length under two", soi(&[&[0xFF, 0xDB, 0x00, 0x01][..], &fine[2..]].concat()), true),
        ("16-bit entries cut short", soi(&[&[0xFF, 0xDB, 0x00, 0x83, 0x10][..], &table, &[0xFF, 0xD9]].concat()), true),
        ("a precision that isn't one", soi(&[&[0xFF, 0xDB, 0x00, 0x43, 0x70][..], &table, &fine[2..]].concat()), true),
        ("no table", soi(&[0xFF, 0xD9]), true),
        ("not a JPEG", b"not a JPEG at all".to_vec(), true),
        ("the image data cut short", fine[..fine.len() / 2].to_vec(), false),
    ] {
        let original = jpegs_at_120_dpi(&[&data]);
        let out = compress::reduce_to_bytes(&open(original, None), Level::Balanced, &go()).unwrap_or_else(|e| panic!("{what}: {e}")).0;
        assert_eq!(Document::from_bytes(out.clone(), None).unwrap().page_count(), 1, "{what}");
        assert!(!kept || has(&out, &data), "{what}: the JPEG was changed");
    }
}

/// Lossy, but every page still looks like the original (Lossless draws them exactly the same,
/// above): no page blank, turned or swapped, nothing missing, and a soft-masked image still
/// see-through. A pixel more than 48 off in a channel is a wrong colour or a lost mask, not
/// JPEG's loss.
#[test]
fn every_page_still_looks_like_the_original() {
    let original = report();
    let a = pixels(&Document::from_bytes(original.clone(), None).unwrap());
    let doc = open(original, None);
    for level in [Level::Balanced, Level::Smallest] {
        let b = pixels(&Document::from_bytes(compress::reduce_to_bytes(&doc, level, &go()).unwrap().0, None).unwrap());
        for (p, n) in unlike(&a, &b, 48).into_iter().enumerate() {
            assert!(n < 50, "{level:?}: page {} has {n} pixels unlike the original's", p + 1);
        }
    }
}

/// On a file built to shrink, every level is smaller than the file and no level larger than
/// the one before it: Smallest <= Balanced <= Lossless.
#[test]
fn each_level_is_no_larger_than_the_one_before() {
    let original = report();
    let doc = open(original.clone(), None);
    let mut last = original.len() as u64;
    for level in Level::ALL {
        let r = compress::reduce_to_bytes(&doc, level, &go()).unwrap().1;
        assert!(r.smaller() && r.before == original.len() as u64, "{level:?}: {r:?}");
        assert!(r.after <= last, "{level:?}: {} bytes, more than the level before's {last}", r.after);
        last = r.after;
    }
}

/// An encrypted document opened with its user password keeps that password and its permissions in
/// the reduced copy.
#[test]
fn an_encrypted_documents_copy_keeps_its_password_and_permissions() {
    let tmp = Tmp::new("reduce-permissions");
    let e = EncryptOptions {
        user_password: "pw".into(),
        owner_password: "own".into(),
        print: true,
        print_high_quality: false,
        modify: false,
        copy: false,
        annotate: true,
        fill_forms: true,
        accessibility: false,
        assemble: false,
        encrypt_metadata: true,
    };
    let locked = open(sample(100), None).to_bytes(&SaveOptions { mode: SaveMode::Rewrite, encrypt: Some(e), ..Default::default() }).unwrap();
    let to = tmp.path("reduced.pdf");
    compress::reduce(&open(locked.clone(), Some("pw")), Level::Smallest, &to, &go()).unwrap();
    assert!(Document::open_with_password(&to, None).is_err(), "the copy opens without the password");
    let security = |b: Vec<u8>| serde_json::to_value(Inspector::open(Arc::new(Bytes::Owned(b)), Some("pw")).unwrap().security().unwrap().permissions).unwrap();
    assert_eq!(security(std::fs::read(&to).unwrap()), security(locked));
}

/// The corpus's form (fields with values, links, metadata) and scanned book (pages of JPEG 2000
/// images under an OCR text layer), public domain both, when corpus/ is there
/// (scripts/fetch-corpus.sh), in release builds: everything a reader sees kept at every level, the
/// form drawn the same at Lossless, no level larger than the one before, and the book smaller at
/// Smallest (its 500 dpi pages are already smaller than JPEGs at 150 dpi).
#[test]
fn real_files_keep_everything_at_every_level() {
    let root = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("../../corpus");
    if cfg!(debug_assertions) || !root.join("f1040.pdf").exists() {
        eprintln!("reduce: corpus/ and a release build only");
        return;
    }
    for name in ["f1040.pdf", "scan_harryallen.pdf"] {
        let original = std::fs::read(root.join(name)).unwrap();
        let before = parts(&original, None);
        let doc = open(original.clone(), None);
        let mut last = original.len() as u64;
        for level in Level::ALL {
            let (bytes, r) = compress::reduce_to_bytes(&doc, level, &go()).unwrap();
            for ((what, a), (_, b)) in before.iter().zip(parts(&bytes, None)) {
                assert_eq!(*a, b, "{name}, {level:?}: {what} changed");
            }
            if name == "f1040.pdf" && level == Level::Lossless {
                assert!(pixels(&Document::from_bytes(original.clone(), None).unwrap()) == pixels(&Document::from_bytes(bytes.clone(), None).unwrap()), "{name}: Lossless drew a page differently");
            }
            assert!(r.after <= last, "{name}, {level:?}: {} bytes, more than {last}", r.after);
            if name.starts_with("scan") && level == Level::Smallest {
                assert!(r.after < r.before * 9 / 10, "{name}: {r:?}");
            }
            last = r.after;
        }
    }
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

/// One page drawing a `side` x `side` grainy RGB image (`grain`), unfiltered, 50 pt wide: at
/// 240 px, 346 dpi, so every rung of `LADDER` scales it down, each to a different size.
fn grainy(side: u32) -> Vec<u8> {
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 300] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>".to_vec(),
        stream("", b"q 50 0 0 50 50 50 cm /Im1 Do Q"),
        image(side, "DeviceRGB", "", &grain(side)),
    ])
}

/// Reduce to a size (an upload limit) picks the finest copy that fits it, 1% under it: Lossless
/// when that fits, a rung of `LADDER` finer than the last when one does, and when nothing does,
/// the last rung, saying the size isn't met. Written to a file as in memory, nothing else left in
/// the folder; an encrypted document's copy keeps its password and permissions; a cancelled one
/// leaves nothing. And the sizes the CLI and the agent tools take.
#[test]
fn target_size_picks_highest_quality_rung_and_reports_unmet_honestly() {
    let tmp = Tmp::new("reduce-target");
    let doc = open(grainy(240), None);
    let size = |level| compress::reduce_to_bytes(&doc, level, &go()).unwrap().1.after;
    let last = compress::LADDER.len() - 1;
    let rung = |i: usize| Level::Custom { max_dpi: compress::LADDER[i].0, quality: compress::LADDER[i].1 };
    let (lossless, mid, smallest) = (size(Level::Lossless), size(rung(4)), size(rung(last)));
    assert!(smallest < mid && mid < lossless, "{smallest} {mid} {lossless}");
    let to_target = |max: u64| {
        let to = tmp.path(&format!("{max}.pdf"));
        let t = compress::reduce_to_target(&doc, max, &to, &go()).unwrap();
        assert_eq!(t.reduced.after, std::fs::metadata(&to).unwrap().len(), "{max}: {t:?}");
        assert_eq!(Document::open_with_password(&to, None).unwrap().page_count(), 1);
        assert_eq!(t.met, t.reduced.after <= max, "{max}: {t:?}");
        assert_eq!(t.target_bytes, max);
        t
    };
    // (a) Room for Lossless.
    let t = to_target(lossless * 2);
    assert_eq!((t.rung, t.met, t.reduced.after, t.reduced.images), (None, true, lossless, 0), "{t:?}");
    // (b) Room for the middle rung, 1% spare: it or a finer one, not the last.
    let t = to_target(mid * 100 / 99 + 1);
    let at = compress::LADDER.iter().position(|r| Some(*r) == t.rung).unwrap_or_else(|| panic!("{t:?}"));
    assert!(t.met && at <= 4 && t.reduced.after < lossless && t.reduced.images == 1, "{t:?}");
    let (bytes, m) = compress::reduce_to_target_bytes(&doc, t.target_bytes, &go()).unwrap();
    assert_eq!((m.reduced.after, m.rung, m.met), (bytes.len() as u64, t.rung, t.met), "in memory");
    // (c) Room for nothing: the smallest readable copy, said not to fit.
    let t = to_target(1000);
    assert_eq!((t.rung, t.met, t.reduced.after), (Some(compress::LADDER[last]), false, smallest), "{t:?}");
    // (d) Lossless fits exactly, but not 1% under: a lossy rung that is.
    let t = to_target(lossless);
    assert!(t.rung.is_some() && t.met && t.reduced.after <= lossless - lossless / 100, "{t:?}");
    // Only the copies kept: nothing tried left beside them.
    let mut left: Vec<String> = std::fs::read_dir(tmp.path("")).unwrap().map(|e| e.unwrap().file_name().to_string_lossy().into_owned()).collect();
    left.sort();
    let mut want: Vec<String> = [lossless * 2, mid * 100 / 99 + 1, 1000, lossless].iter().map(|m| format!("{m}.pdf")).collect();
    want.sort();
    assert_eq!(left, want);

    // (e) Encrypted: the password and permissions kept, whichever rung.
    let e = EncryptOptions {
        user_password: "pw".into(),
        owner_password: "own".into(),
        print: true,
        print_high_quality: false,
        modify: false,
        copy: false,
        annotate: true,
        fill_forms: true,
        accessibility: false,
        assemble: false,
        encrypt_metadata: true,
    };
    let locked = open(grainy(100), None).to_bytes(&SaveOptions { mode: SaveMode::Rewrite, encrypt: Some(e), ..Default::default() }).unwrap();
    let to = tmp.path("locked.pdf");
    let t = compress::reduce_to_target(&open(locked.clone(), Some("pw")), 1000, &to, &go()).unwrap();
    assert!(t.rung.is_some() && !t.met, "{t:?}");
    assert!(Document::open_with_password(&to, None).is_err(), "the copy opens without the password");
    let security = |b: Vec<u8>| serde_json::to_value(Inspector::open(Arc::new(Bytes::Owned(b)), Some("pw")).unwrap().security().unwrap().permissions).unwrap();
    assert_eq!(security(std::fs::read(&to).unwrap()), security(locked));

    // (f) Cancelled: nothing at or beside where it was going.
    let gone = Tmp::new("reduce-target-cancelled");
    let cancel = CancelToken::new();
    cancel.cancel();
    assert!(matches!(compress::reduce_to_target(&doc, 1000, &gone.path("copy.pdf"), &cancel), Err(compress::Failed::Cancelled)));
    assert!(matches!(compress::reduce_to_target_bytes(&doc, 1000, &cancel), Err(compress::Failed::Cancelled)));
    assert_eq!(std::fs::read_dir(gone.path("")).unwrap().count(), 0, "a cancelled copy left a file");

    // Sizes in binary units, as file managers count them.
    for (s, want) in [("2M", 2 << 20), ("2 MB", 2 << 20), ("2mib", 2 << 20), ("500K", 500 << 10), ("1.5MB", 3 << 19), ("0.5g", 1 << 29), ("1024", 1024), ("7b", 7), (" 3 KiB ", 3 << 10)] {
        assert_eq!(compress::parse_target_size(s), Ok(want), "{s}");
    }
    for s in ["", "0", "0M", "-1M", "M", "1.2.3M", "2X", "1e6", "inf", "NaN", "0.0001", "99999999999G", "18446744073709551616"] {
        assert!(compress::parse_target_size(s).is_err(), "{s:?} taken as a size");
    }
}
/// Bytes that appear only if a stream was written as it is, not compressed.
fn has(bytes: &[u8], needle: &[u8]) -> bool {
    bytes.windows(needle.len()).any(|w| w == needle)
}

/// XMP holding `marker` repeated, so that finding the marker in a written file says the stream
/// wasn't compressed, and `extra` before it (the PDF/A identification, where asked for).
fn xmp(marker: &str, extra: &str) -> Vec<u8> {
    let filler = format!("{marker} ").repeat(40);
    format!("<?xpacket begin='' id='W5M0MpCehiHzreSzNTczkc9d'?><x:xmpmeta xmlns:x='adobe:ns:meta/'><rdf:RDF xmlns:rdf='http://www.w3.org/1999/02/22-rdf-syntax-ns#'>{extra}<rdf:Description><dc:title>{filler}</dc:title></rdf:Description></rdf:RDF></x:xmpmeta><?xpacket end='w'?>").into_bytes()
}

/// One page of text with XMP on the catalog and XMP of its own on the page; the catalog's says
/// the file is PDF/A when `pdfa`.
fn with_metadata(pdfa: bool) -> Vec<u8> {
    let id = if pdfa { "<rdf:Description xmlns:pdfaid='http://www.aiim.org/pdfa/ns/id/'><pdfaid:part>1</pdfaid:part><pdfaid:conformance>B</pdfaid:conformance></rdf:Description>" } else { "" };
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R /Metadata 5 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 300] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Metadata 6 0 R /Resources << /Font << /F1 7 0 R >> >> >>".to_vec(),
        stream("", "BT /F1 12 Tf 72 240 Td (A line of text on the page.) Tj ET\n".repeat(20).as_bytes()),
        stream("/Type /Metadata /Subtype /XML", &xmp("catalog-xmp-filler", id)),
        stream("/Type /Metadata /Subtype /XML", &xmp("object-xmp-filler", "")),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ])
}

/// An object's XMP is compressed like any other stream, which is most of what some documents
/// weigh; the catalog's own stays as it is, so a tool that reads a file's metadata without
/// parsing the PDF still finds it. In a file that says it is PDF/A, neither is touched: ISO
/// 19005-1 6.7.2 forbids a filter on a metadata stream.
#[test]
fn object_metadata_is_compressed_but_not_the_catalogs_and_not_in_a_pdfa_file() {
    let doc = open(with_metadata(false), None);
    let out = compress::reduce_to_bytes(&doc, Level::Lossless, &go()).unwrap().0;
    assert!(has(&out, b"catalog-xmp-filler"), "the catalog's XMP was compressed");
    assert!(!has(&out, b"object-xmp-filler"), "an object's XMP wasn't compressed");
    let pdfa = compress::reduce_to_bytes(&open(with_metadata(true), None), Level::Lossless, &go()).unwrap().0;
    assert!(has(&pdfa, b"catalog-xmp-filler"), "the catalog's XMP was compressed in a PDF/A file");
    assert!(has(&pdfa, b"object-xmp-filler"), "an object's XMP was compressed in a PDF/A file");
}

/// An encrypted save that leaves the XMP readable (`EncryptMetadata false`) doesn't compress it
/// either: a reader without the password is meant to find it as it is.
#[test]
fn metadata_left_readable_on_an_encrypted_save_isnt_compressed() {
    let mut o = compress::options();
    o.encrypt = Some(EncryptOptions {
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
        encrypt_metadata: false,
    });
    let out = open(with_metadata(false), None).to_bytes(&o).unwrap();
    assert!(has(&out, b"object-xmp-filler"), "the XMP meant to stay readable was compressed");
}

/// A document with a signature: a field with a value, as a signed file has.
fn signed() -> Vec<u8> {
    pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R /AcroForm << /Fields [5 0 R] /SigFlags 3 >> >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 300] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Annots [5 0 R] /Resources << /Font << /F1 6 0 R >> >> >>".to_vec(),
        stream("", b"BT /F1 12 Tf 72 240 Td (Signed on the dotted line.) Tj ET\n"),
        b"<< /Type /Annot /Subtype /Widget /FT /Sig /T (sig) /Rect [72 100 272 140] /P 3 0 R /V << /Type /Sig /Filter /Adobe.PPKLite /SubFilter /adbe.pkcs7.detached /Contents <00> /ByteRange [0 1 2 3] >> >>".to_vec(),
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ])
}

/// A copy is written whole, so a signed document's signatures no longer hold over it — and the
/// copy still carries the signature field with its value, so `signatures` counts it as before.
/// Nothing in the file says the signature went stale, which is why the CLI, the desktop and MCP
/// say it (compress's warning, `reduce-signed`, the `warnings` of an MCP compress).
#[test]
fn a_signed_documents_copy_still_counts_the_signature_it_no_longer_holds() {
    let tmp = Tmp::new("reduce-signed");
    let doc = open(signed(), None);
    assert_eq!(doc.signatures(), 1, "the fixture isn't signed");
    for level in Level::ALL {
        let to = tmp.path(&format!("{}.pdf", level.name()));
        compress::reduce(&doc, level, &to, &go()).unwrap();
        let copy = open(std::fs::read(&to).unwrap(), None);
        assert_eq!(copy.signatures(), 1, "{level:?}: the copy no longer counts the signature");
        assert_eq!(Document::open_with_password(&to, None).unwrap().page_count(), 1, "{level:?}");
    }
}

/// A page of black and white: its image is re-encoded as JBIG2 or CCITT G4, which beat Flate by a
/// lot on a scanned page, and the page draws exactly as it did. The samples are kept as they were,
/// so a /Decode array that turns black and white around holds its meaning too.
#[test]
fn a_bilevel_image_is_re_encoded_losslessly_whatever_its_decode_array_says() {
    // Words of glyph-like blocks, their lengths and shapes from a fixed sequence: long white runs
    // for the codecs, and little for Flate to repeat. Regular stripes compress to nothing and
    // neither codec is asked for.
    let (w, h) = (1200u32, 1600u32);
    let row = (w as usize).div_ceil(8);
    let mut bits = vec![0xffu8; row * h as usize];
    let mut seed = 0x2545_f491u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed >> 8
    };
    for line in 0..38usize {
        let top = 24 + line * 41;
        let mut x = 40usize;
        while x < w as usize - 60 {
            for _ in 0..2 + next() as usize % 8 {
                let shape = next();
                for dy in 0..14usize {
                    for dx in 0..9usize {
                        if shape >> ((dy * 3 + dx) % 24) & 1 == 1 && x + dx < w as usize && top + dy < h as usize {
                            bits[(top + dy) * row + (x + dx) / 8] &= !(0x80 >> ((x + dx) % 8));
                        }
                    }
                }
                x += 11;
            }
            x += 9;
        }
    }
    let mut flate = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(9));
    std::io::Write::write_all(&mut flate, &bits).unwrap();
    let packed = flate.finish().unwrap();
    for decode in ["", "/Decode [1 0]"] {
        let original = pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>".to_vec(),
            stream("", b"q 300 0 0 400 0 0 cm /Im1 Do Q"),
            stream(&format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /FlateDecode {decode}"), &packed),
        ]);
        let before = pixels(&Document::from_bytes(original.clone(), None).unwrap());
        let out = compress::reduce_to_bytes(&open(original.clone(), None), Level::Lossless, &go()).unwrap().0;
        assert!(has(&out, b"/JBIG2Decode") || has(&out, b"/CCITTFaxDecode"), "{decode:?}: neither codec was used ({} bytes from {})", out.len(), original.len());
        assert!(out.len() < original.len(), "{decode:?}: {} bytes from {}", out.len(), original.len());
        let after = pixels(&Document::from_bytes(out, None).unwrap());
        assert_eq!(before, after, "{decode:?}: the page is drawn differently");
    }
}

/// A Flate image is packed again with a PNG predictor where that is smaller, and the page is drawn
/// exactly as it was. Two fixtures: one stored without a predictor, and one already stored with
/// one, which has to be undone before the rows can be filtered afresh.
#[test]
fn a_flate_image_is_repacked_with_a_predictor_and_drawn_exactly_as_before() {
    let (w, h) = (300u32, 400u32);
    // Rows that resemble the one above: a predictor earns its keep, Flate alone sees little.
    let px: Vec<u8> = (0..w * h)
        .flat_map(|i| {
            let (x, y) = (i % w, i / w);
            let v = (x * 7 / 5 + y * 3 / 2) % 256;
            [v as u8, (v * 2 % 256) as u8, ((x ^ y) % 256) as u8]
        })
        .collect();
    let row = w as usize * 3;
    let deflate = |data: &[u8]| {
        let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(6));
        std::io::Write::write_all(&mut e, data).unwrap();
        e.finish().unwrap()
    };
    // The same samples with a PNG Up filter on every row, as a writer that predicts would store.
    let mut filtered = Vec::with_capacity(h as usize * (row + 1));
    for y in 0..h as usize {
        filtered.push(2u8);
        for x in 0..row {
            let up = if y > 0 { px[(y - 1) * row + x] } else { 0 };
            filtered.push(px[y * row + x].wrapping_sub(up));
        }
    }
    let plain = deflate(&px);
    let predicted = deflate(&filtered);
    for (what, extra, data) in [
        ("no predictor", String::new(), &plain),
        ("a predictor already", format!("/DecodeParms << /Predictor 15 /Colors 3 /BitsPerComponent 8 /Columns {w} >>"), &predicted),
    ] {
        let original = pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>".to_vec(),
            stream("", b"q 300 0 0 400 0 0 cm /Im1 Do Q"),
            stream(&format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /FlateDecode {extra}"), data),
        ]);
        let before = pixels(&Document::from_bytes(original.clone(), None).unwrap());
        let out = compress::reduce_to_bytes(&open(original.clone(), None), Level::Lossless, &go()).unwrap().0;
        assert!(out.len() < original.len(), "{what}: {} bytes from {}", out.len(), original.len());
        assert!(has(&out, b"/Predictor"), "{what}: no predictor in the copy");
        let after = pixels(&Document::from_bytes(out, None).unwrap());
        assert_eq!(before, after, "{what}: the page is drawn differently");
    }
}

/// An image whose header declares a width no real image has (a crafted file of a few hundred
/// bytes) is left as it is, and the copy is made: the row buffers were sized from the header
/// before a byte of the stream was read, gigabytes for /Width 2000000000, and past what can be
/// asked for at all for 2^62 RGB pixels (a panic). A colour space of no components walked rows of
/// nothing, one per /Height, without end.
#[test]
fn an_image_declaring_a_huge_width_is_left_alone() {
    let mut e = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::none());
    std::io::Write::write_all(&mut e, &[0x55u8; 256]).unwrap();
    let data = e.finish().unwrap();
    for image in [
        "/Width 2000000000 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 1",
        "/Width 2000000000 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        "/Width 4611686018427387904 /Height 1 /ColorSpace /DeviceRGB /BitsPerComponent 8",
        "/Width 1 /Height 4611686018427387904 /ColorSpace [/DeviceN [] /DeviceGray null] /BitsPerComponent 8",
    ] {
        let original = pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>".to_vec(),
            stream("", b"q 300 0 0 400 0 0 cm /Im1 Do Q"),
            stream(&format!("/Type /XObject /Subtype /Image {image} /Filter /FlateDecode"), &data),
        ]);
        let out = compress::reduce_to_bytes(&open(original, None), Level::Lossless, &go()).unwrap_or_else(|e| panic!("{image}: {e}")).0;
        assert_eq!(Document::from_bytes(out, None).unwrap().page_count(), 1, "{image}");
    }
}

/// A scan already stored as CCITT G4 is re-encoded as lossless JBIG2, which packs the same pixels
/// smaller, and the page is drawn exactly as it was. The samples are kept as they were, so each way
/// a G4 image can say which of them is black keeps its meaning: the default, a /Decode array that
/// turns it round, BlackIs1, and the two of those together, which cancel out.
#[test]
fn a_ccitt_scan_is_re_encoded_as_jbig2_whichever_sample_it_calls_black() {
    // Words of glyph-like blocks, as in the bi-level test above.
    let (w, h) = (1200u32, 1600u32);
    let mut ink = vec![false; (w * h) as usize];
    let mut seed = 0x2545_f491u32;
    let mut next = move || {
        seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
        seed >> 8
    };
    for line in 0..38usize {
        let top = 24 + line * 41;
        let mut x = 40usize;
        while x < w as usize - 60 {
            for _ in 0..2 + next() as usize % 8 {
                let shape = next();
                for dy in 0..14usize {
                    for dx in 0..9usize {
                        if shape >> ((dy * 3 + dx) % 24) & 1 == 1 && x + dx < w as usize && top + dy < h as usize {
                            ink[(top + dy) * w as usize + x + dx] = true;
                        }
                    }
                }
                x += 11;
            }
            x += 9;
        }
    }
    let mut e = fax::encoder::Encoder::new(fax::VecWriter::new());
    for row in ink.chunks_exact(w as usize) {
        e.encode_line(row.iter().map(|&b| if b { fax::Color::Black } else { fax::Color::White }), w).unwrap();
    }
    let g4 = e.finish().unwrap().finish();
    let mut drawn = Vec::new();
    for (what, black_is_1, decode) in [("the default", "", ""), ("/Decode [1 0]", "", "/Decode [1 0]"), ("BlackIs1", "/BlackIs1 true", ""), ("BlackIs1 and /Decode [1 0]", "/BlackIs1 true", "/Decode [1 0]")] {
        let original = pdf(&[
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 400] >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /Im1 5 0 R >> >> >>".to_vec(),
            stream("", b"q 300 0 0 400 0 0 cm /Im1 Do Q"),
            stream(&format!("/Type /XObject /Subtype /Image /Width {w} /Height {h} /ColorSpace /DeviceGray /BitsPerComponent 1 /Filter /CCITTFaxDecode /DecodeParms << /K -1 /Columns {w} /Rows {h} {black_is_1} >> {decode}"), &g4),
        ]);
        let before = pixels(&Document::from_bytes(original.clone(), None).unwrap());
        let out = compress::reduce_to_bytes(&open(original.clone(), None), Level::Lossless, &go()).unwrap().0;
        assert!(has(&out, b"/JBIG2Decode") && !has(&out, b"/CCITTFaxDecode"), "{what}: not re-encoded ({} bytes from {})", out.len(), original.len());
        assert!(out.len() < original.len(), "{what}: {} bytes from {}", out.len(), original.len());
        let after = pixels(&Document::from_bytes(out, None).unwrap());
        assert_eq!(before, after, "{what}: the page is drawn differently");
        drawn.push(before);
    }
    // Were BlackIs1 drawn as the default is, losing it would go unseen here.
    assert_ne!(drawn[0], drawn[2], "BlackIs1 draws as the default does");
}

/// An image XObject a page's resources name but its content no longer draws is dropped at every
/// level, before any re-encoding, and the copy is smaller for it.
#[test]
fn an_orphaned_image_xobject_is_dropped_at_every_level() {
    let drawn = jpeg(&grain(240), 240, 92);
    let orphan = jpeg(&grain(241), 241, 92);
    let original = pdf(&[
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 300 300] >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /Contents 4 0 R /Resources << /XObject << /A 5 0 R /Dead 6 0 R >> >> >>".to_vec(),
        stream("", b"q 200 0 0 200 20 20 cm /A Do Q"),
        image(240, "DeviceRGB", "/Filter /DCTDecode", &drawn),
        image(241, "DeviceRGB", "/Filter /DCTDecode", &orphan),
    ]);
    let before = original.len();
    let doc = open(original, None);
    for level in [Level::Lossless, Level::Balanced, Level::Smallest, Level::Custom { max_dpi: 100.0, quality: 80 }] {
        let (bytes, _) = compress::reduce_to_bytes(&doc, level, &go()).unwrap();
        let insp = Inspector::open(Arc::new(Bytes::Owned(bytes.clone())), None).unwrap();
        let named = insp.image_objects(&[0]);
        assert_eq!(named.len(), 1, "{level:?}: the orphaned image is still named in the page");
        assert!(bytes.len() < before - orphan.len() / 2, "{level:?}: the orphan's pixels are still in the file");
    }
}
