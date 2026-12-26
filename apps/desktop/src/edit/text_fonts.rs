//! The browser build's fallback fonts for editing page text and reading mode's serif face
//! (reader-ops' bundled faces: Liberation, Carlito and Caladea), fetched from beside the page,
//! where scripts/web.sh puts them (`fonts/`), rather than carried in app_bg.wasm: they were
//! 1.56 MB of it that no compression shrinks, 17.7% of its download. The full set is asked for
//! once the first page is up (on browser idle, so nothing runs before the first frame —
//! DESIGN.md), and at once when the Edit tool starts or its “Try again” is pressed, for those that
//! haven't come; reading mode asks for the four
//! Caladea serif faces immediately without waiting for idle. The service worker keeps them with
//! the build, so they're there offline.

use reader_ops::edit::text as engine;
use std::sync::atomic::{AtomicBool, Ordering};
use wasm_bindgen::prelude::*;

#[wasm_bindgen(inline_js = "export function idle() {
  return new Promise((done) => (globalThis.requestIdleCallback ?? ((f) => setTimeout(f, 100)))(() => done()));
}
export async function fetchFont(url) {
  const response = await fetch(new URL(url, document.baseURI));
  if (!response.ok) throw new Error(`${url}: ${response.status} ${response.statusText}`);
  return new Uint8Array(await response.arrayBuffer());
}")]
extern "C" {
    async fn idle();
    #[wasm_bindgen(catch, js_name = fetchFont)]
    async fn fetch_font(url: &str) -> Result<JsValue, JsValue>;
}

const TOTAL: usize = 20;
/// Per-file in-flight or completed guard across `fetch()` and `fetch_serif()`, in
/// `BUNDLED_FILES` flattened order. Cleared on error so a later attempt retries only what failed.
static CLAIMED: [AtomicBool; TOTAL] = [const { AtomicBool::new(false) }; TOTAL];
/// Whether an idle `fetch()` is already waiting to start.
static IDLE_QUEUED: AtomicBool = AtomicBool::new(false);
/// A face couldn't be fetched, and hasn't been asked for since.
static FAILED: AtomicBool = AtomicBool::new(false);

fn file_index(file: &str) -> Option<usize> {
    engine::BUNDLED_FILES.iter().flatten().position(|&f| f == file)
}

fn spawn_one(file: &'static str) {
    let Some(idx) = file_index(file) else { return };
    if CLAIMED[idx].swap(true, Ordering::AcqRel) {
        return;
    }
    let is_serif = engine::SERIF_FILES.contains(&file);
    wasm_bindgen_futures::spawn_local(async move {
        match fetch_font(&format!("fonts/{file}")).await {
            Ok(bytes) => {
                let mut wake = engine::add_bundled(file, js_sys::Uint8Array::new(&bytes).to_vec());
                if is_serif {
                    wake |= crate::reading::sync_serif_fonts();
                }
                if wake {
                    crate::boot::wake();
                }
            }
            Err(e) => {
                CLAIMED[idx].store(false, Ordering::Release);
                FAILED.store(true, Ordering::Release);
                crate::boot::wake();
                tracing::warn!("can't fetch the font {file}: {e:?}");
            }
        }
    });
}

/// Fetch all twenty bundled faces the chain hasn't got, starting once the browser is idle.
pub fn fetch() {
    if engine::bundled_ready() || IDLE_QUEUED.swap(true, Ordering::AcqRel) {
        return;
    }
    wasm_bindgen_futures::spawn_local(async {
        idle().await;
        IDLE_QUEUED.store(false, Ordering::Release);
        for &file in engine::BUNDLED_FILES.iter().flatten() {
            spawn_one(file);
        }
    });
}

/// Fetch the bundled faces that haven't come, now: text is about to be typed that may need them.
pub fn fetch_now() {
    FAILED.store(false, Ordering::Release);
    if engine::bundled_ready() {
        return;
    }
    for &file in engine::BUNDLED_FILES.iter().flatten() {
        spawn_one(file);
    }
}

/// Some faces couldn't be fetched.
pub fn failed() -> bool {
    FAILED.load(Ordering::Acquire)
}

/// Fetch reading mode's four Caladea serif faces immediately (no idle wait), reusing any already
/// fetched or in flight from `fetch()`.
pub fn fetch_serif() {
    for file in engine::SERIF_FILES {
        spawn_one(file);
    }
}
