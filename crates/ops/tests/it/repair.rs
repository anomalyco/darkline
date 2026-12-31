//! A damaged file, read repaired: reported, never appended to, and written whole as a copy
//! that reads without repairs and shows the same pages.

use reader_ops::Bytes;
use reader_ops::edit::{self, EditDoc, Op, SaveOptions, repair};
use std::path::Path;
use std::sync::Arc;
use crate::common::Tmp;

/// Three pages, each with its own text; `startxref` pointing at `xref_at` when given (a broken
/// cross-reference offset), else at the real table.
fn three_pages(xref_at: Option<usize>) -> Vec<u8> {
    three_pages_with(xref_at, false)
}

/// `three_pages`; `lf_before`: laid out as Microsoft Print to PDF writes, each object after a
/// line feed of its own that its offset points at.
fn three_pages_with(xref_at: Option<usize>, lf_before: bool) -> Vec<u8> {
    let mut objs = vec![
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 /MediaBox [0 0 200 300] >>".to_string(),
    ];
    for p in 0..3 {
        objs.push(format!("<< /Type /Page /Parent 2 0 R /Contents {} 0 R >>", 6 + p));
    }
    for p in 0..3 {
        let content = format!("BT /F1 12 Tf 20 250 Td (page {p}) Tj ET");
        objs.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
    }
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        if lf_before {
            out.extend_from_slice(format!("\n{} 0 obj\n{o}\nendobj", i + 1).as_bytes());
        } else {
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
    }
    if lf_before {
        out.push(b'\n');
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{}\n%%EOF\n", objs.len() + 1, xref_at.unwrap_or(x)).as_bytes());
    out
}

fn open(path: &Path) -> EditDoc {
    edit::open(Arc::new(Bytes::open(path).unwrap()), None, Some(path)).unwrap()
}

fn a_damaged_file_is_rewritten_never_appended_to() {
    let dir = Tmp::new("repair-damaged");
    let f = dir.join("broken.pdf");
    let original = three_pages(Some(7));
    std::fs::write(&f, &original).unwrap();
    let mut doc = open(&f);
    let d = repair::check(&doc);
    assert!(d.damaged, "{d:?}");
    assert_eq!(d.repairs.iter().map(|r| r.kind.as_str()).collect::<Vec<_>>(), ["xref_rebuilt"]);
    assert_eq!(d.pages_found, 3);

    // Save after an edit: a rewrite, though an update could have been appended.
    doc.apply(Op::Rotate { pages: vec![1], degrees: 90, absolute: false }).unwrap();
    let r = doc.save(&f, true, &SaveOptions::default()).unwrap();
    assert_eq!(r.mode, "rewrite", "{}", r.reason);
    assert!(r.reason.contains("damaged"), "{}", r.reason);
    let again = open(&f);
    assert!(!repair::check(&again).damaged, "the rewrite reads without repairs");
    assert_eq!(again.page_count(), 3);
}

fn a_repaired_copy_reads_sound_with_the_same_pages() {
    let dir = Tmp::new("repair-copy");
    let f = dir.join("broken.pdf");
    let original = three_pages(Some(7));
    std::fs::write(&f, &original).unwrap();
    let doc = open(&f);
    let out = dir.join("fixed.pdf");
    let r = repair::write(&doc, &out, false).unwrap();
    assert_eq!(r.mode, "rewrite");
    assert_eq!(std::fs::read(&f).unwrap(), original, "the damaged file is left as it is");
    let copy = open(&out);
    assert!(!repair::check(&copy).damaged);
    repair::verify(&doc, &copy).unwrap();
    for p in 0..3 {
        let text = reader_core::Document::open(&out).unwrap().text_page(p).unwrap().text();
        assert!(text.contains(&format!("page {p}")), "page {p}: {text:?}");
    }
    // Nothing left beside it.
    assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 2);
}

/// Offsets at the white space before their objects, as Microsoft Print to PDF's all are (at the
/// line feed ending the line before): sound, as qpdf and PDFium read them. Read as a broken table,
/// every such file was "repaired" on opening.
fn offsets_at_the_line_feed_before_objects_are_sound() {
    let dir = Tmp::new("repair-lf");
    let f = dir.join("printed.pdf");
    std::fs::write(&f, three_pages_with(None, true)).unwrap();
    let d = repair::check(&open(&f));
    assert!(!d.damaged, "{d:?}");
    assert_eq!(d.pages_found, 3);
}

/// The page Insert blank page adds (a source of its own) reads sound. Its cross-reference entries
/// were 19 bytes, not 20: read as a broken table, rebuilt by a scan.
fn a_blank_page_reads_sound() {
    let dir = Tmp::new("repair-blank");
    let f = dir.join("blank.pdf");
    std::fs::write(&f, edit::blank_pdf(612.0, 792.0)).unwrap();
    let d = repair::check(&open(&f));
    assert!(!d.damaged, "{d:?}");
    assert_eq!(d.pages_found, 1);
}

fn one_page_stream_pdf(stream_sep: &[u8], body: &str, extra_page_ref: Option<&str>) -> Vec<u8> {
    let mut stm = format!("<< /Length {} >>\nstream", body.len()).into_bytes();
    stm.extend_from_slice(stream_sep);
    stm.extend_from_slice(body.as_bytes());
    stm.extend_from_slice(b"\nendstream");
    let extra = extra_page_ref.unwrap_or("");
    let objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> {extra} >>").into_bytes(),
        stm,
        b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
    ];
    let mut out = b"%PDF-1.4\n".to_vec();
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

/// A PDF with horizontal whitespace after `stream` reads sound and preserves its page content
/// across repair, convert, and merge.
fn stream_with_trailing_space_reads_and_rewrites_intact() {
    let dir = Tmp::new("repair-stream-space");
    let body = "BT /F1 24 Tf 40 90 Td (Hello) Tj ET";
    let space_pdf = one_page_stream_pdf(b" \n", body, None);
    let other_pdf = one_page_stream_pdf(b"  \t\r\n", "BT /F1 24 Tf 40 90 Td (World) Tj ET", None);
    let f = dir.join("space.pdf");
    std::fs::write(&f, &space_pdf).unwrap();

    let doc = open(&f);
    let d = repair::check(&doc);
    assert!(!d.damaged, "{d:?}");
    assert_eq!(d.objects_lost, 0, "{d:?}");

    let out = dir.join("repaired.pdf");
    repair::write(&doc, &out, false).unwrap();
    let repaired_text = reader_core::Document::open(&out).unwrap().text_page(0).unwrap().text();
    assert!(repaired_text.contains("Hello"), "repaired: {repaired_text:?}");

    let core_doc = reader_core::Document::from_bytes(space_pdf.clone(), None).unwrap();
    let converted = reader_ops::convert::to_pdf(&core_doc, &reader_ops::convert::ConvertOptions::default(), &reader_core::CancelToken::new()).unwrap();
    let conv_text = reader_core::Document::from_bytes(converted, None).unwrap().text_page(0).unwrap().text();
    assert!(conv_text.contains("Hello"), "converted: {conv_text:?}");

    let (merged, pages) = edit::split_merge::merge_sources_to_bytes(&[
        edit::split_merge::MergeSource { bytes: Arc::new(Bytes::Owned(space_pdf)), password: None, pages: None },
        edit::split_merge::MergeSource { bytes: Arc::new(Bytes::Owned(other_pdf)), password: None, pages: None },
    ])
    .unwrap();
    assert_eq!(pages, 2);
    let mdoc = reader_core::Document::from_bytes(merged, None).unwrap();
    assert!(mdoc.text_page(0).unwrap().text().contains("Hello"));
    assert!(mdoc.text_page(1).unwrap().text().contains("World"));
}

/// An active xref object referenced by a page that cannot be parsed is reported as damaged and
/// refused by rewrite/repair/convert/merge instead of silently replacing it with null; an
/// undefined/free reference (ISO 32000-1 §7.3.10) remains valid.
fn unreadable_referenced_object_is_damaged_and_refused_on_rewrite() {
    let dir = Tmp::new("repair-unreadable-obj");
    // Stream keyword followed by non-EOL bytes: present in xref (4 0 n), unreadable by parser.
    let broken_bytes = one_page_stream_pdf(b"BAD", "BT /F1 24 Tf 40 90 Td (Lost) Tj ET", None);
    let broken_path = dir.join("broken.pdf");
    std::fs::write(&broken_path, &broken_bytes).unwrap();

    let doc = open(&broken_path);
    let d = repair::check(&doc);
    assert!(d.damaged, "unreadable active xref object must mark damaged: {d:?}");
    assert_eq!(d.objects_lost, 1, "{d:?}");
    assert!(
        d.repairs.iter().any(|f| f.kind == "unreadable_object" && f.count == Some(1)),
        "expected unreadable_object fix: {d:?}"
    );

    let out = dir.join("repaired.pdf");
    let err = repair::write(&doc, &out, false).unwrap_err();
    assert!(err.message.contains("4 0 R"), "unexpected error: {err:?}");
    assert!(!out.exists(), "refused repair must not leave output file behind");

    // Linearized rewrite refuses the same unreadable object.
    let lin_err = doc
        .to_bytes(&SaveOptions { mode: edit::SaveMode::Rewrite, linearize: true, ..Default::default() })
        .unwrap_err();
    assert!(lin_err.message.contains("4 0 R"), "unexpected linearized error: {lin_err:?}");

    // Convert refuses instead of silently dropping page content.
    let core_doc = reader_core::Document::from_bytes(broken_bytes.clone(), None).unwrap();
    let conv_err = reader_ops::convert::to_pdf(&core_doc, &reader_ops::convert::ConvertOptions::default(), &reader_core::CancelToken::new()).unwrap_err();
    assert!(conv_err.message.contains("4 0 R"), "unexpected convert error: {conv_err:?}");

    // Merge refuses when pulling the page with the unreadable stream.
    let good_bytes = one_page_stream_pdf(b"\n", "BT /F1 24 Tf 40 90 Td (Good) Tj ET", None);
    let merge_err = edit::split_merge::merge_sources_to_bytes(&[
        edit::split_merge::MergeSource { bytes: Arc::new(Bytes::Owned(broken_bytes)), password: None, pages: None },
        edit::split_merge::MergeSource { bytes: Arc::new(Bytes::Owned(good_bytes)), password: None, pages: None },
    ])
    .unwrap_err();
    assert!(merge_err.message.contains("4 0 R"), "unexpected merge error: {merge_err:?}");

    // Unskippable active xref entry (triggers XRef::repair() and is absent from the rebuilt map):
    // must still be detected as unreadable_object and refused on rewrite/repair/merge.
    let unskippable_bytes = {
        let objs: Vec<&[u8]> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>",
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>",
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R >>",
            b"<< /Length 5",
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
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
    };
    let unskippable_path = dir.join("unskippable.pdf");
    std::fs::write(&unskippable_path, &unskippable_bytes).unwrap();
    let unskippable_doc = open(&unskippable_path);
    let urep = repair::check(&unskippable_doc);
    assert!(urep.damaged, "{urep:?}");
    assert!(
        urep.repairs.iter().any(|f| f.kind == "unreadable_object" && f.count == Some(1)),
        "expected unreadable_object after xref repair: {urep:?}"
    );
    let unskippable_err = repair::write(&unskippable_doc, &dir.join("unskippable-out.pdf"), false).unwrap_err();
    assert!(unskippable_err.message.contains("4 0 R"), "unexpected error: {unskippable_err:?}");

    // Unreadable active-xref /Annots entry must not be stripped by assemble::plan during merge/split.
    let bad_annot_bytes = {
        let body = "BT /F1 12 Tf 20 80 Td (Page) Tj ET";
        let objs: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Annots [5 0 R] >>".to_vec(),
            format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()).into_bytes(),
            b"<< /Length 3 >>\nstreamBADabc\nendstream".to_vec(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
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
    };
    let annot_merge_err = edit::split_merge::merge_sources_to_bytes(&[
        edit::split_merge::MergeSource { bytes: Arc::new(Bytes::Owned(bad_annot_bytes)), password: None, pages: None },
        edit::split_merge::MergeSource { bytes: Arc::new(Bytes::Owned(one_page_stream_pdf(b"\n", "BT /F1 12 Tf 20 80 Td (Two) Tj ET", None))), password: None, pages: None },
    ])
    .unwrap_err();
    assert!(annot_merge_err.message.contains("5 0 R"), "assemble::plan dropped unreadable /Annots: {annot_merge_err:?}");

    // A sound PDF with a dangling reference to an undefined object (not in xref) or an explicit
    // free xref entry reads sound and rewrites cleanly per ISO 32000-1 §7.3.10.
    let undef_bytes = one_page_stream_pdf(b"\n", "BT /F1 24 Tf 40 90 Td (Valid) Tj ET", Some("/Metadata 99 0 R"));
    let undef_path = dir.join("undef.pdf");
    std::fs::write(&undef_path, &undef_bytes).unwrap();
    let undef_doc = open(&undef_path);
    let ud = repair::check(&undef_doc);
    assert!(!ud.damaged, "undefined reference must not mark a sound file damaged: {ud:?}");
    let undef_out = dir.join("undef-out.pdf");
    repair::write(&undef_doc, &undef_out, false).unwrap();
    assert!(reader_core::Document::open(&undef_out).unwrap().text_page(0).unwrap().text().contains("Valid"));

    // Explicit free entry (6 0 f) referenced from page dict.
    let free_ref_bytes = {
        let body = "BT /F1 24 Tf 40 90 Td (FreeRef) Tj ET";
        let objs: Vec<Vec<u8>> = vec![
            b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
            b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
            b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Contents 4 0 R /Resources << /Font << /F1 5 0 R >> >> /Metadata 6 0 R >>".to_vec(),
            format!("<< /Length {} >>\nstream\n{body}\nendstream", body.len()).into_bytes(),
            b"<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".to_vec(),
        ];
        let mut out = b"%PDF-1.4\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
            out.extend_from_slice(o);
            out.extend_from_slice(b"\nendobj\n");
        }
        let x = out.len();
        out.extend_from_slice(b"xref\n0 7\n0000000000 65535 f\r\n");
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(b"0000000000 00001 f\r\n");
        out.extend_from_slice(format!("trailer\n<< /Size 7 /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n").as_bytes());
        out
    };
    let free_path = dir.join("free-ref.pdf");
    std::fs::write(&free_path, &free_ref_bytes).unwrap();
    let free_doc = open(&free_path);
    assert!(!repair::check(&free_doc).damaged);
    let free_out = dir.join("free-ref-out.pdf");
    repair::write(&free_doc, &free_out, false).unwrap();
    assert!(reader_core::Document::open(&free_out).unwrap().text_page(0).unwrap().text().contains("FreeRef"));
}

/// Repair: a damaged file is rewritten, never appended to; its repaired copy reads sound with the
/// same pages; offsets at the white space before objects are no damage; a blank page made to
/// insert reads sound; horizontal whitespace after `stream` stays intact; unreadable active xref
/// objects are flagged damaged and refused on rewrite.
#[test]
fn a_damaged_file_is_repaired() {
    let cases: &[(&str, fn())] = &[
        ("a_damaged_file_is_rewritten_never_appended_to", a_damaged_file_is_rewritten_never_appended_to),
        ("a_repaired_copy_reads_sound_with_the_same_pages", a_repaired_copy_reads_sound_with_the_same_pages),
        ("offsets_at_the_line_feed_before_objects_are_sound", offsets_at_the_line_feed_before_objects_are_sound),
        ("a_blank_page_reads_sound", a_blank_page_reads_sound),
        ("stream_with_trailing_space_reads_and_rewrites_intact", stream_with_trailing_space_reads_and_rewrites_intact),
        ("unreadable_referenced_object_is_damaged_and_refused_on_rewrite", unreadable_referenced_object_is_damaged_and_refused_on_rewrite),
    ];
    for (name, case) in cases {
        eprintln!("case: {name}");
        case();
    }
}
