//! The memory budget and trim (reader_set_memory_budget, reader_trim), over the core's own
//! mechanisms: the display-list budget the desktop sets, each document's text index budget, and
//! `trim_caches` (the desktop's idle trim, for every thread) with `Document::trim_text`.

use crate::{READER_TRIM_ALL, READER_TRIM_MODERATE};
use reader_core::Document;
use std::sync::Mutex;
use std::sync::atomic::{AtomicUsize, Ordering};

/// The open documents (reader_open_* to reader_close), for their text budgets and trims.
static OPEN: Mutex<Vec<Document>> = Mutex::new(Vec::new());

/// The open scans' text recognition engines (not kept here: a scan's goes with it), for trims.
#[cfg(not(target_os = "ios"))]
static ENGINES: Mutex<Vec<std::sync::Weak<crate::scan::Engine>>> = Mutex::new(Vec::new());

#[cfg(not(target_os = "ios"))]
pub(crate) fn scan_opened(e: &std::sync::Arc<crate::scan::Engine>) {
    let mut v = ENGINES.lock().unwrap_or_else(|e| e.into_inner());
    v.retain(|w| w.strong_count() > 0);
    v.push(std::sync::Arc::downgrade(e));
}

/// The budget set (0: none, the core's defaults).
static BUDGET: AtomicUsize = AtomicUsize::new(0);

fn open() -> std::sync::MutexGuard<'static, Vec<Document>> {
    OPEN.lock().unwrap_or_else(|e| e.into_inner())
}

pub(crate) fn opened(d: &Document) {
    let b = BUDGET.load(Ordering::Relaxed);
    if b > 0 {
        d.set_text_index_budget(b / 4);
    }
    open().push(d.clone());
}

pub(crate) fn closed(d: &Document) {
    open().retain(|o| o.id() != d.id());
}

pub(crate) fn set_budget(bytes: usize) {
    BUDGET.store(bytes, Ordering::Relaxed);
    reader_core::set_display_list_budget(bytes / 2);
    reader_core::set_decoded_image_budget(bytes / 8);
    reader_core::set_glyph_budget(bytes / 16);
    reader_core::set_default_text_index_budget(bytes / 4);
    for d in open().iter() {
        d.set_text_index_budget(bytes / 4);
    }
}

pub(crate) fn trim(level: u32) {
    match level {
        READER_TRIM_MODERATE => reader_core::trim_caches(false),
        READER_TRIM_ALL => {
            // The text first, so the release to the system at the end takes it too.
            for d in open().iter() {
                d.trim_text();
            }
            // An open scan's engine too: loaded again for its next page read.
            #[cfg(not(target_os = "ios"))]
            for e in ENGINES.lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(std::sync::Weak::upgrade) {
                *e.lock().unwrap_or_else(|e| e.into_inner()) = None;
            }
            reader_core::trim_caches(true);
        }
        _ => {}
    }
}
