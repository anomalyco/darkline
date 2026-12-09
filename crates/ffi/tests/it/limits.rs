//! The bulk page-size call's cap: a forged page-tree `/Count` (up to the parser's
//! MAX_LAZY_PAGES = 1 << 24) must not make the interface size buffers from a count a tiny file
//! can claim; that is how a legitimately small PDF becomes an out-of-memory kill on a phone.

use super::{open, pdf};
use reader::*;
use std::ptr;

#[test]
fn a_forged_page_count_is_past_the_bulk_page_sizes_cap() {
    // Real documents are far below the cap; the count a tiny file can forge is far above it.
    assert!(bulk_page_sizes_fit(1));
    assert!(bulk_page_sizes_fit(10_000));
    assert!(bulk_page_sizes_fit(1 << 20));
    assert!(!bulk_page_sizes_fit((1 << 20) + 1));
    assert!(!bulk_page_sizes_fit(1 << 24));
}

#[test]
fn a_small_document_still_gets_its_page_sizes() {
    let file = pdf(&[
        "<< /Type /Catalog /Pages 2 0 R >>".into(),
        "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".into(),
        "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] >>".into(),
    ]);
    let (s, d) = open(&file);
    assert_eq!(s, ReaderStatus::Ok);
    let n = unsafe { reader_page_count(d) } as usize;
    assert_eq!(n, 1);
    assert!(bulk_page_sizes_fit(n));
    let mut sizes = vec![ReaderSize::default(); n];
    let mut exact = 0;
    let st = unsafe {
        reader_page_sizes(d, READER_PAGE_SIZES_EXACT, ptr::null(), 0, sizes.as_mut_ptr(), n, &mut exact)
    };
    assert_eq!(st, ReaderStatus::Ok);
    assert_eq!((sizes[0].width, sizes[0].height), (612.0, 792.0));
    unsafe { reader_close(d) };
}
