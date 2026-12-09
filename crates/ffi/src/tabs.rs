//! The tablet tab strip through the C interface: `reader_core::tabs` behind one opaque handle,
//! events in and effects out as JSON, the shape the apps decode (Codable on iOS, org.json on
//! Android) and `tear`'s tablet_tabs suite drives.
//!
//! A step's reply is `{"effects": [...], "view": {...} | null}`. `view` (the strip: tabs with
//! their titles, dots and speakers, the active tab, Recently Closed's count) is written only when
//! the step changed it, so the most frequent event, a camera report, writes none of it; the saved
//! form is written only when asked for, after a `persist` effect. A handle is used from one
//! thread at a time.

use crate::*;
use reader_core::tabs::{self, Event, Tabs, View};

/// One window's tabs. Opaque.
pub struct ReaderTabs {
    tabs: Tabs,
}

unsafe fn bytes_arg<'a>(p: *const u8, len: usize) -> &'a [u8] {
    if p.is_null() || len == 0 {
        return &[];
    }
    // SAFETY: `len` readable bytes at `p`, the caller's.
    unsafe { std::slice::from_raw_parts(p, len) }
}

unsafe fn give(json: Vec<u8>, out_json: *mut *mut ReaderString) -> Result<(), Fail> {
    unsafe { out(out_json, Box::into_raw(Box::new(ReaderString { utf8: json }))) }
}

/// A window's tabs from the `len` bytes of saved JSON at `saved` (reader_tabs_saved's), or none
/// (null or empty): an empty strip. Saved JSON that doesn't read also starts empty, and says so
/// on stderr: a launch never fails over a lost tab list. Free it with reader_tabs_free.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_tabs_new(saved: *const u8, len: usize, out_tabs: *mut *mut ReaderTabs) -> ReaderStatus {
    call(|| unsafe {
        let saved = bytes_arg(saved, len);
        let tabs = if saved.is_empty() {
            Tabs::new()
        } else {
            serde_json::from_slice::<Tabs>(saved).map(Tabs::restored).unwrap_or_else(|e| {
                eprintln!("reader_tabs_new: the saved tabs don't read ({e}); starting with none");
                Tabs::new()
            })
        };
        out(out_tabs, Box::into_raw(Box::new(ReaderTabs { tabs })))
    })
}

/// Step the tabs by one event, `len` bytes of JSON (`{"type": "open", ...}`); `out_json` gets
/// `{"effects": [...], "view": {...} | null}` to free with reader_string_free. An event that
/// doesn't read is READER_STATUS_INVALID_ARGUMENT and changes nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_tabs_step(tabs: *mut ReaderTabs, event: *const u8, len: usize, out_json: *mut *mut ReaderString) -> ReaderStatus {
    call(|| unsafe {
        let t = tabs.as_mut().ok_or_else(|| bad("no tabs"))?;
        let event: Event = serde_json::from_slice(bytes_arg(event, len)).map_err(|e| bad(&format!("the event: {e}")))?;
        let step = tabs::step(&mut t.tabs, event);
        let mut json = Vec::with_capacity(64);
        json.extend_from_slice(b"{\"effects\":");
        let fail = |e: serde_json::Error| Fail(ReaderStatus::Internal, e.to_string());
        serde_json::to_writer(&mut json, &step.effects).map_err(fail)?;
        json.extend_from_slice(b",\"view\":");
        if step.view {
            serde_json::to_writer(&mut json, &View(&t.tabs)).map_err(fail)?;
        } else {
            json.extend_from_slice(b"null");
        }
        json.push(b'}');
        give(json, out_json)
    })
}

/// The tabs as JSON to persist (iOS SceneStorage, Android preferences) and hand back to
/// reader_tabs_new; free with reader_string_free. Ask for it after a `persist` effect.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_tabs_saved(tabs: *const ReaderTabs, out_json: *mut *mut ReaderString) -> ReaderStatus {
    call(|| unsafe {
        let t = tabs.as_ref().ok_or_else(|| bad("no tabs"))?;
        give(serde_json::to_vec(&t.tabs).map_err(|e| Fail(ReaderStatus::Internal, e.to_string()))?, out_json)
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_tabs_free(tabs: *mut ReaderTabs) {
    if !tabs.is_null() {
        // SAFETY: from reader_tabs_new, freed once.
        drop(unsafe { Box::from_raw(tabs) });
    }
}