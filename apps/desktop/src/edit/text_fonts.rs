//! The browser build's fallback fonts for editing page text (reader-ops' bundled faces:
//! Liberation, Carlito and Caladea), fetched from beside the page, where scripts/web.sh puts them
//! (`fonts/`), rather than carried in app_bg.wasm: they were 1.56 MB of it that no compression
//! shrinks, 17.7% of its download. They're asked for once the first page is up and again when
//! Edit text starts if they haven't all come; the service worker keeps them with the build, so
//! they're there offline. The first round waits for the browser to be idle, so it doesn't run
//! before the first frame is on screen (DESIGN.md: slow work starts after it). Until all of them
//! are in, the open text says nothing about characters its font lacks (`engine::fonts_ready`),
//! and redraws when they arrive.

use reader_ops::edit::text as engine;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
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

/// Whether a round of fetches is under way, and how many of its files are still to come.
static FETCHING: AtomicBool = AtomicBool::new(false);
static LEFT: AtomicUsize = AtomicUsize::new(0);

/// Fetch the faces the chain hasn't got, unless they're on their way.
pub fn fetch() {
    if engine::bundled_ready() || FETCHING.swap(true, Ordering::AcqRel) {
        return;
    }
    let files: Vec<&'static str> = engine::BUNDLED_FILES.iter().flatten().copied().collect();
    LEFT.store(files.len(), Ordering::Release);
    wasm_bindgen_futures::spawn_local(async move {
        idle().await;
        for file in files {
            wasm_bindgen_futures::spawn_local(async move {
                match fetch_font(&format!("fonts/{file}")).await {
                    Ok(bytes) => {
                        if engine::add_bundled(file, js_sys::Uint8Array::new(&bytes).to_vec()) {
                            crate::boot::wake();
                        }
                    }
                    Err(e) => tracing::warn!("can't fetch the edit font {file}: {e:?}"),
                }
                // The last to finish lets a later Edit text ask again for any that failed.
                if LEFT.fetch_sub(1, Ordering::AcqRel) == 1 {
                    FETCHING.store(false, Ordering::Release);
                }
            });
        }
    });
}
