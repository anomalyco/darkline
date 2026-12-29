//! Signature verification through the C interface: an unsigned document reports an empty list,
//! null inputs fail with a status, and a missing or corrupt trust list fails closed.

use super::pdf;
use reader::*;
use std::ffi::CString;
use std::ptr;

fn c(p: &std::path::Path) -> CString {
    CString::new(p.to_str().unwrap()).unwrap()
}

fn setup(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
    let dir = std::env::temp_dir().join(format!("reader-signatures-{name}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let bytes = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".into(),
    ]);
    let file = dir.join("doc.pdf");
    std::fs::write(&file, bytes).unwrap();
    (dir, file)
}

#[test]
fn edit_verify_signatures_reports_unsigned_and_refuses_bad_eutl() {
    assert_eq!(reader_abi_version(), 55);
    let (dir, file) = setup("edit-verify");
    let file_c = c(&file);
    unsafe {
        let mut d = ptr::null_mut();
        assert_eq!(reader_open_path(file_c.as_ptr(), ptr::null(), 0, &mut d), ReaderStatus::Ok);
        let mut e = ptr::null_mut();
        assert_eq!(reader_edit_begin(d, ptr::null(), 0, ptr::null(), ptr::null(), &mut e), ReaderStatus::Ok);

        let mut out = ptr::null_mut();
        assert_ne!(reader_edit_verify_signatures(ptr::null(), ptr::null(), &mut out), ReaderStatus::Ok);
        assert!(out.is_null());
        assert_ne!(reader_edit_verify_signatures(e, ptr::null(), ptr::null_mut()), ReaderStatus::Ok);

        assert_eq!(reader_edit_verify_signatures(e, ptr::null(), &mut out), ReaderStatus::Ok);
        assert!(!out.is_null());
        let mut len = 0;
        let text = String::from_utf8(std::slice::from_raw_parts(reader_string_utf8(out, &mut len), len).to_vec()).unwrap();
        reader_string_free(out);
        assert_eq!(text, "[]");

        let missing = c(&dir.join("missing-eutl"));
        let mut out = ptr::null_mut();
        assert_ne!(reader_edit_verify_signatures(e, missing.as_ptr(), &mut out), ReaderStatus::Ok);
        assert!(out.is_null());

        let corrupt_dir = dir.join("corrupt-eutl");
        std::fs::create_dir_all(&corrupt_dir).unwrap();
        std::fs::write(corrupt_dir.join("eutl-v1.bin"), b"not a trust list").unwrap();
        let corrupt = c(&corrupt_dir);
        let mut out = ptr::null_mut();
        assert_ne!(reader_edit_verify_signatures(e, corrupt.as_ptr(), &mut out), ReaderStatus::Ok);
        assert!(out.is_null());

        reader_edit_end(e);
        reader_close(d);
    }
    let _ = std::fs::remove_dir_all(&dir);
}
