//! The C interface, called as C calls it: hostile input (garbage, a looping page tree, deep nesting,
//! null pointers, buffers too small, absurd sizes) fails cleanly with a status, never a panic
//! (a panic across the boundary takes the phone app down); a descriptor save never rewrites bytes
//! a document maps (H-6); a placed stamp moves (a real bug); a selection's ends say which way their
//! lines read (a real bug); the C header is cbindgen's.

// The crate is empty on Windows (src/lib.rs); these run on Linux and macOS.
#![cfg(not(windows))]

mod edit;
mod header;
mod js;
mod layers;
mod limits;
mod links;
mod media;
mod model3d;
mod presentation;
mod scan;
mod signatures;
mod stamps;
mod theme;

use reader::*;
use std::ptr;

/// A PDF of `objs` (the first the catalog), with its cross-reference table.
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

fn open(bytes: &[u8]) -> (ReaderStatus, *mut ReaderDocument) {
    static N: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!("reader-ffi-test-{}-{}.pdf", std::process::id(), N.fetch_add(1, std::sync::atomic::Ordering::Relaxed)));
    std::fs::write(&path, bytes).expect("write fixture");
    let c = std::ffi::CString::new(path.to_str().expect("utf8 path")).expect("c path");
    let mut d = ptr::null_mut();
    let s = unsafe { reader_open_path(c.as_ptr(), ptr::null(), 0, &mut d) };
    let _ = std::fs::remove_file(&path);
    (s, d)
}

#[test]
fn hostile_input_fails_with_a_status_and_never_panics() {
    let not_internal = |s: ReaderStatus| assert_ne!(s, ReaderStatus::Internal, "a panic reached the boundary");
    unsafe {
        // Garbage, and nothing at all.
        let (s, d) = open(b"%PDF-1.7\n\x00\xff garbage");
        assert!(s == ReaderStatus::InvalidPdf && d.is_null(), "{s:?}");
        assert!(!std::ffi::CStr::from_ptr(reader_last_error()).to_bytes().is_empty());
        assert_eq!(reader_open_path(ptr::null(), ptr::null(), 0, &mut ptr::null_mut()), ReaderStatus::InvalidArgument);
        // A page tree that points back at itself, and a page drawing 100,000 nested saves.
        let deep = "q ".repeat(100_000);
        let looped = pdf(&[
            "<< /Type /Catalog /Pages 2 0 R >>".into(),
            "<< /Type /Pages /Kids [2 0 R 3 0 R] /Count 2 >>".into(),
            "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 1e30 -1e30] /Contents 4 0 R >>".into(),
            format!("<< /Length {} >>\nstream\n{deep}\nendstream", deep.len()),
        ]);
        let (s, d) = open(&looped);
        not_internal(s);
        if s == ReaderStatus::Ok {
            let n = reader_page_count(d);
            let mut sizes = vec![ReaderSize::default(); n as usize];
            let mut exact = 0;
            not_internal(reader_page_sizes(d, READER_PAGE_SIZES_EXACT, ptr::null(), 0, sizes.as_mut_ptr(), sizes.len(), &mut exact));
            let mut px = vec![0u8; 64 * 64 * 4];
            for p in 0..n + 1 {
                not_internal(reader_render(d, p, 1.0, 0, 0, 64, 64, px.as_mut_ptr(), 256, px.len(), ptr::null(), 0, ptr::null_mut()));
                let mut t = ptr::null_mut();
                not_internal(reader_text_open(d, p, &mut t));
                reader_text_free(t);
            }
            // A buffer too small, a stride too short, absurd sizes and scales, a page past the end.
            assert_eq!(reader_render(d, 0, 1.0, 0, 0, 64, 64, px.as_mut_ptr(), 256, px.len() - 1, ptr::null(), 0, ptr::null_mut()), ReaderStatus::InvalidArgument);
            assert_eq!(reader_render(d, 0, 1.0, 0, 0, 64, 64, px.as_mut_ptr(), 255, px.len(), ptr::null(), 0, ptr::null_mut()), ReaderStatus::InvalidArgument);
            assert_eq!(reader_render(d, 0, 1.0, 0, 0, 70_000, 1, px.as_mut_ptr(), 280_000, px.len(), ptr::null(), 0, ptr::null_mut()), ReaderStatus::InvalidArgument);
            assert_eq!(reader_render(d, 0, f32::NAN, 0, 0, 64, 64, px.as_mut_ptr(), 256, px.len(), ptr::null(), 0, ptr::null_mut()), ReaderStatus::InvalidArgument);
            assert_eq!(reader_render(d, 0, 1.0, 0, 0, 64, 64, ptr::null_mut(), 256, px.len(), ptr::null(), 0, ptr::null_mut()), ReaderStatus::InvalidArgument);
            assert_eq!(reader_render(d, 99, 1.0, 0, 0, 64, 64, px.as_mut_ptr(), 256, px.len(), ptr::null(), 0, ptr::null_mut()), ReaderStatus::PageOutOfRange);
            // A selection given points that aren't numbers, pages past the end, ends and
            // granularities that don't exist; and everything selected on a hostile page.
            let mut sel = ptr::null_mut();
            assert_eq!(reader_selection_new(d, &mut sel), ReaderStatus::Ok);
            assert_eq!(reader_selection_start(sel, 0, f32::NAN, 0.0, READER_SELECT_CHAR), ReaderStatus::InvalidArgument);
            assert_eq!(reader_selection_start(sel, 99, 0.0, 0.0, READER_SELECT_CHAR), ReaderStatus::PageOutOfRange);
            assert_eq!(reader_selection_start(sel, 0, 0.0, 0.0, 7), ReaderStatus::InvalidArgument);
            not_internal(reader_selection_start(sel, 0, 1e30, -1e30, READER_SELECT_LINE));
            not_internal(reader_selection_all(sel));
            not_internal(reader_selection_move(sel, 5, 0, 0.0, 0.0));
            let mut h = ptr::null_mut();
            not_internal(reader_selection_rects(sel, 0, u32::MAX, &mut h));
            reader_search_free(h);
            let mut s = ptr::null_mut();
            not_internal(reader_selection_text(sel, &mut s));
            reader_string_free(s);
            reader_selection_free(sel);
            reader_close(d);
        }
        // No document: every call says so.
        assert_eq!(reader_page_count(ptr::null()), 0);
        assert_eq!(reader_search(ptr::null(), c"x".as_ptr(), 0, 0, 1, 0, ptr::null(), &mut ptr::null_mut()), ReaderStatus::InvalidArgument);
        assert!(reader_text_chars(ptr::null(), &mut 0).is_null());
        assert_eq!(reader_selection_new(ptr::null(), &mut ptr::null_mut()), ReaderStatus::InvalidArgument);
        assert_eq!(reader_selection_extend(ptr::null_mut(), 0, 0.0, 0.0), ReaderStatus::InvalidArgument);
        assert_eq!(reader_selection_range(ptr::null(), ptr::null_mut()), 0);
        reader_selection_free(ptr::null_mut());
        reader_trim(READER_TRIM_ALL);
        reader_trim(99);
        reader_close(ptr::null_mut());
        reader_text_free(ptr::null_mut());
    }
}

/// A selection's ends say which way their lines read, so the phones put a handle at the right side
/// (a real bug: in Hebrew and Arabic both apps drew the handles where left-to-right text ends).
#[test]
fn a_selections_ends_say_which_way_their_lines_read() {
    // A Hebrew line (Helvetica's "abc def", read back as Hebrew letters by its ToUnicode map) over an
    // English one.
    let cmap = "/CIDInit /ProcSet findresource begin 12 dict begin begincmap /CMapName /Hebrew def /CMapType 2 def \
        1 begincodespacerange <00> <FF> endcodespacerange 2 beginbfrange <20> <20> <0020> <61> <66> <05D0> endbfrange \
        endcmap CMapName currentdict /CMap defineresource pop end end";
    let text = "BT /F1 24 Tf 72 700 Td (abc def) Tj ET BT /F2 24 Tf 72 650 Td (abc def) Tj ET";
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Contents 4 0 R /Resources << /Font << /F1 5 0 R /F2 6 0 R >> >> >>".into(),
        format!("<< /Length {} >>\nstream\n{text}\nendstream", text.len()),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica /ToUnicode 7 0 R >>".into(),
        "<< /Type /Font /Subtype /Type1 /BaseFont /Helvetica >>".into(),
        format!("<< /Length {} >>\nstream\n{cmap}\nendstream", cmap.len()),
    ]);
    let (s, d) = open(&bytes);
    assert_eq!(s, ReaderStatus::Ok);
    unsafe {
        let mut sel = ptr::null_mut();
        assert_eq!(reader_selection_new(d, &mut sel), ReaderStatus::Ok);
        let ends = |sel: *mut ReaderSelection| {
            let mut r = ReaderSelectionRange::default();
            assert_eq!(reader_selection_range(sel, &mut r), 1);
            (r.start_rtl, r.end_rtl)
        };
        // Everything: from the Hebrew line's start to the English line's end.
        assert_eq!(reader_selection_all(sel), ReaderStatus::Ok);
        let mut t = ptr::null_mut();
        assert_eq!(reader_selection_text(sel, &mut t), ReaderStatus::Ok);
        let mut n = 0;
        let copied = String::from_utf8_lossy(std::slice::from_raw_parts(reader_string_utf8(t, &mut n), n)).into_owned();
        reader_string_free(t);
        assert!(copied.starts_with('\u{05D5}') && copied.ends_with("def"), "{copied:?}");
        assert_eq!(ends(sel), (1, 0));
        // Each line on its own (page space from the top: the Hebrew line about 85 down, the English 135).
        assert_eq!(reader_selection_start(sel, 0, 100.0, 85.0, READER_SELECT_LINE), ReaderStatus::Ok);
        assert_eq!(ends(sel), (1, 1));
        assert_eq!(reader_selection_start(sel, 0, 100.0, 135.0, READER_SELECT_LINE), ReaderStatus::Ok);
        assert_eq!(ends(sel), (0, 0));
        reader_selection_free(sel);
        reader_close(d);
    }
}

/// The format and capability getters describe a PDF: fixed pages, editable, no conversion.
#[test]
fn a_pdf_document_reports_its_format_and_capabilities() {
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".into(),
    ]);
    let (s, d) = open(&bytes);
    assert_eq!(s, ReaderStatus::Ok);
    unsafe {
        assert_eq!(reader_document_format(d), READER_FORMAT_PDF);
        let caps = reader_document_capabilities(d);
        assert!(caps & READER_CAP_FIXED_PAGE != 0 && caps & READER_CAP_EDITABLE != 0);
        assert_eq!(caps & READER_CAP_CONVERT_TO_PDF, 0);
        assert!(reader_document_is_editable(d));
        let n = reader_document_format_name(d, ptr::null_mut(), 0);
        let mut b = vec![0u8; n];
        assert_eq!(reader_document_format_name(d, b.as_mut_ptr(), b.len()), n);
        assert_eq!(&b, b"PDF");
        assert_eq!(reader_document_format(ptr::null()), READER_FORMAT_PDF);
        assert_eq!(reader_document_capabilities(ptr::null()), 0);
        assert!(!reader_document_is_editable(ptr::null()));
        assert_eq!(reader_document_format_name(ptr::null(), ptr::null_mut(), 0), 0);
        assert_eq!((ReaderStatus::DrmProtected as i32, ReaderStatus::InvalidDocument as i32, ReaderStatus::FormatDisabled as i32), (16, 17, 18));
        reader_close(d);
    }
}
