//! The tablet tab strip through the C interface: `reader_core::tabs` behind one opaque handle per
//! window, events in and effects out as JSON, the shape the apps decode (Codable on iOS, org.json
//! on Android) and `tear`'s tablet_tabs suite drives.
//!
//! A step's reply is `{"effects": [...], "view": {...} | null}`. `view` (the strip: tabs with
//! their titles, dots, speakers and groups, the groups, the active tab, Recently Closed's count
//! and the layout) is written only when
//! the step changed it, so the most frequent event, a camera report, writes none of it; the saved
//! form is written only when asked for, after a `persist` effect.
//!
//! At most one clip is heard in the app, not only in a window: when a step starts a tab playing,
//! the same call silences every other live window (`Event::Silence`) and the reply carries what
//! that did to each, `"others": [{"window": W, "effects": [...], "view": {...} | null}]` (absent
//! when nothing else changed), for the app to hand to that window (reader_tabs_window names it).
//! The decision is here so no app can forget it: iOS's audio session would pause a second player,
//! Android and the desktop have no such backstop. Each window's model has its own lock; a step
//! holds one at a time (its own, then each other window's in turn, the registry's only to list
//! them), so two windows stepping at once can't deadlock.

use crate::*;
use reader_core::tabs::{self, Event, Step, Tabs, View};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{MutexGuard, PoisonError};

/// One window's tabs. Opaque.
pub struct ReaderTabs {
    window: u64,
    tabs: Arc<Mutex<Tabs>>,
}

/// Every live window's tabs, by window id.
static WINDOWS: Mutex<Vec<(u64, Arc<Mutex<Tabs>>)>> = Mutex::new(Vec::new());
static NEXT_WINDOW: AtomicU64 = AtomicU64::new(1);

/// A lock a panic left poisoned still holds a whole model: every step writes it at its end.
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(PoisonError::into_inner)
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

fn json_fail(e: serde_json::Error) -> Fail {
    Fail(ReaderStatus::Internal, e.to_string())
}

/// `"effects": [...], "view": {...} | null` for a step on `tabs`.
fn write_step(json: &mut Vec<u8>, step: &Step, tabs: &Tabs) -> Result<(), Fail> {
    json.extend_from_slice(b"\"effects\":");
    serde_json::to_writer(&mut *json, &step.effects).map_err(json_fail)?;
    json.extend_from_slice(b",\"view\":");
    if step.view {
        serde_json::to_writer(&mut *json, &View(tabs)).map_err(json_fail)?;
    } else {
        json.extend_from_slice(b"null");
    }
    Ok(())
}

/// A window's tabs from the `len` bytes of saved JSON at `saved` (reader_tabs_saved's), or none
/// (null or empty): an empty strip. Saved JSON that doesn't read also starts empty, and says so
/// on stderr: a launch never fails over a lost tab list. The window joins the app's (one clip
/// heard among them) until reader_tabs_free.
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
        let window = NEXT_WINDOW.fetch_add(1, Ordering::Relaxed);
        let tabs = Arc::new(Mutex::new(tabs));
        lock(&WINDOWS).push((window, tabs.clone()));
        out(out_tabs, Box::into_raw(Box::new(ReaderTabs { window, tabs })))
    })
}

/// The window's id in a reply's `others` (0 for null): unique in the process, never reused.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_tabs_window(tabs: *const ReaderTabs) -> u64 {
    get(0, || unsafe { tabs.as_ref() }.map_or(0, |t| t.window))
}

/// Step the tabs by one event, `len` bytes of JSON (`{"type": "open", ...}`); `out_json` gets
/// `{"effects": [...], "view": {...} | null, "others": [...]}` (others only when the step started
/// a clip and that paused another window's) to free with reader_string_free. An event that
/// doesn't read is READER_STATUS_INVALID_ARGUMENT and changes nothing.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_tabs_step(tabs: *mut ReaderTabs, event: *const u8, len: usize, out_json: *mut *mut ReaderString) -> ReaderStatus {
    call(|| unsafe {
        let t = tabs.as_ref().ok_or_else(|| bad("no tabs"))?;
        let event: Event = serde_json::from_slice(bytes_arg(event, len)).map_err(|e| bad(&format!("the event: {e}")))?;
        let mut json = Vec::with_capacity(64);
        json.push(b'{');
        let started = {
            let mut m = lock(&t.tabs);
            let step = tabs::step(&mut m, event);
            write_step(&mut json, &step, &m)?;
            step.started
        };
        if started {
            let others: Vec<(u64, Arc<Mutex<Tabs>>)> = lock(&WINDOWS).iter().filter(|(w, _)| *w != t.window).cloned().collect();
            let mut any = false;
            for (window, other) in others {
                let mut m = lock(&other);
                let step = tabs::step(&mut m, Event::Silence);
                if step.effects.is_empty() && !step.view {
                    continue;
                }
                json.extend_from_slice(if any { b",{" } else { b",\"others\":[{" });
                any = true;
                json.extend_from_slice(format!("\"window\":{window},").as_bytes());
                write_step(&mut json, &step, &m)?;
                json.push(b'}');
            }
            if any {
                json.push(b']');
            }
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
        give(serde_json::to_vec(&*lock(&t.tabs)).map_err(json_fail)?, out_json)
    })
}

/// Free a window's tabs; it leaves the app's windows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_tabs_free(tabs: *mut ReaderTabs) {
    if !tabs.is_null() {
        // SAFETY: from reader_tabs_new, freed once.
        let t = unsafe { Box::from_raw(tabs) };
        let _ = catch_unwind(AssertUnwindSafe(|| lock(&WINDOWS).retain(|(w, _)| *w != t.window)));
    }
}