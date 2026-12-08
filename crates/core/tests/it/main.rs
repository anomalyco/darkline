//! reader-core's integration tests: the OCR cache's security guards (H-5), a file truncated
//! underneath (L-5), the OCR text layer, and pages read in any order or in parallel being the same
//! pages (a real bug, 4bbddbaa).

mod media;
mod ocr_cache;
mod ocr_merge;
mod page_order;
mod truncated;
