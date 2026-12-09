//! PP-OCR's model files through the C interface: the four the Windows app fetches (PP-OCRv6
//! small's detection and recognition, each `.onnx` and `.yml`), where each goes, where it comes
//! from (Anomaly's release service, addressed by its SHA-256) and that a download that isn't the
//! pinned bytes is refused before the app moves it into place.

use reader::*;
use std::ffi::{CStr, CString, c_char};
use std::ptr;
use std::sync::atomic::{AtomicU64, Ordering};

/// crates/ocr/scripts/fetch-models.sh is the one place the files, their hashes and the release
/// service's base are pinned (`build.rs` and src/scan.rs read it too, so nothing spells the
/// service's path here).
fn pinned() -> &'static str {
    include_str!("../../../ocr/scripts/fetch-models.sh")
}

fn base() -> &'static str {
    pinned().lines().find_map(|l| l.strip_prefix("BASE=")).expect("BASE= in fetch-models.sh")
}

/// A field of a `ReaderOcrModel` as a string (the app's own copy until the next call).
unsafe fn field(p: *const c_char) -> String {
    // SAFETY: reader_ocr_model hands out static, NUL-terminated strings.
    unsafe { CStr::from_ptr(p) }.to_str().expect("ASCII").to_owned()
}

#[test]
fn the_app_is_told_of_the_four_small_model_files() {
    let base = base();
    assert_eq!(reader_ocr_model_count(), 4, "detection and recognition, each .onnx and .yml");
    let mut paths = Vec::new();
    for i in 0..reader_ocr_model_count() {
        let mut m = ReaderOcrModel { path: ptr::null(), url: ptr::null(), sha256: ptr::null() };
        assert_eq!(unsafe { reader_ocr_model(i, &mut m) }, ReaderStatus::Ok, "model {i}");
        // SAFETY: the call filled every field with a static string.
        let (path, url, sha) = unsafe { (field(m.path), field(m.url), field(m.sha256)) };
        let (model, file) = path.split_once('/').unwrap_or_else(|| panic!("{path} isn't model/file"));
        assert!(matches!(model, "PP-OCRv6_small_det" | "PP-OCRv6_small_rec"), "{path}");
        assert!(matches!(file, "inference.onnx" | "inference.yml"), "{path}");
        // The script's line for this file names the hash and the published name.
        let line = pinned()
            .lines()
            .find_map(|l| l.strip_prefix("fetch ")?.strip_prefix(&format!("{model} {file} ")))
            .unwrap_or_else(|| panic!("{path} in fetch-models.sh"));
        let (want_sha, remote) = line.split_once(' ').unwrap_or_else(|| panic!("{path}: sha and a published name"));
        assert_eq!(sha, want_sha, "{path}");
        assert_eq!(sha.len(), 64, "{path}: a SHA-256 in hex");
        assert!(sha.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)), "{path}: lowercase hex");
        assert_eq!(url, format!("{base}/{sha}/{remote}"), "{path}");
        assert!(url.starts_with("https://anoma.ly/release/"), "{url}");
        assert!(url.contains("/files/"), "{url}");
        assert!(!url.contains("huggingface"), "{url}");
        assert!(url.ends_with(&format!("/{sha}/{remote}")), "{url}");
        paths.push(path);
    }
    paths.sort();
    assert_eq!(
        paths,
        ["PP-OCRv6_small_det/inference.onnx", "PP-OCRv6_small_det/inference.yml", "PP-OCRv6_small_rec/inference.onnx", "PP-OCRv6_small_rec/inference.yml"]
    );
}

#[test]
fn a_download_that_isnt_the_pinned_file_is_refused() {
    static N: AtomicU64 = AtomicU64::new(0);
    let path = std::env::temp_dir().join(format!("reader-ocr-model-{}-{}.onnx", std::process::id(), N.fetch_add(1, Ordering::Relaxed)));
    std::fs::write(&path, b"not the pinned bytes").expect("write the fixture");
    let c = CString::new(path.to_str().expect("UTF-8 path")).expect("a C path");
    unsafe {
        assert_eq!(reader_ocr_check_model(0, c.as_ptr()), ReaderStatus::InvalidArgument);
        assert_eq!(reader_ocr_check_model(reader_ocr_model_count() - 1, c.as_ptr()), ReaderStatus::InvalidArgument);
        assert_eq!(reader_ocr_check_model(0, ptr::null()), ReaderStatus::InvalidArgument);
        assert_eq!(reader_ocr_check_model(reader_ocr_model_count(), c.as_ptr()), ReaderStatus::InvalidArgument);
    }
    let _ = std::fs::remove_file(&path);
}
