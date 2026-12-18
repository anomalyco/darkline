//! reader-core's integration tests: the OCR cache's security guards (H-5), a file truncated
//! underneath (L-5), the OCR text layer, pages read in any order or in parallel being the same
//! pages (a real bug, 4bbddbaa), the static look of media annotations, remote `/GoToR` security
//! guards, and hostile-file / allocation / decode limits.

mod actions;
mod gotor_security;
mod limits;
mod media;
mod media_appearance;
mod ocr_cache;
mod ocr_merge;
mod page_order;
mod transition;
mod truncated;
