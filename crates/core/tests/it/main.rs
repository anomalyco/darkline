//! reader-core's integration tests: the OCR cache's security guards (H-5), a file truncated
//! underneath (L-5), the OCR text layer, pages read in any order or in parallel being the same
//! pages (a real bug, 4bbddbaa), and the static look of media annotations.

mod actions;
mod media;
mod media_appearance;
mod ocr_cache;
mod ocr_merge;
mod page_order;
mod transition;
mod truncated;
