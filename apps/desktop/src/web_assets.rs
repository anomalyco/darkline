//! The browser build's files beside `app_bg.wasm`: the interface's non-English words, the
//! standard fonts and the cmaps a PDF without its own needs. They are fetched by `boot.js` in
//! parallel with the module (the page's loading screen already waits for the download) and
//! installed here, before the first frame when they have arrived and as they arrive otherwise:
//! never blocking the start, and a missing or corrupt file only means fewer words drawn.
//!
//! `boot.js` keeps what it fetched in `globalThis.__webAssets`; this module reads it once here,
//! so the app never waits for a network call it could have started earlier.

use wasm_bindgen::{JsCast, JsValue};
use wasm_bindgen::prelude::wasm_bindgen;

#[wasm_bindgen(inline_js = "
export function takeWebAsset(name) {
  const assets = globalThis.__webAssets;
  if (!assets || assets[name] == null) return null;
  const value = assets[name];
  assets[name] = null;
  return value;
}
export function takeWebAssetLocale() {
  const assets = globalThis.__webAssets;
  if (!assets || !assets.locale) return null;
  const value = assets.locale;
  assets.locale = null;
  return value;
}
export function webAssetsReady() {
  const assets = globalThis.__webAssets;
  if (!assets || !assets.ready) return Promise.resolve();
  const ready = assets.ready;
  assets.ready = null;
  return ready;
}
export function readerImport(path) {
  return import(new URL(path, document.baseURI).href);
}
export function readerFetchBytes(url) {
  return fetch(new URL(url, document.baseURI)).then((response) => {
    if (!response.ok) throw new Error(`${response.status} ${response.statusText}`);
    return response.arrayBuffer();
  }).then((buffer) => new Uint8Array(buffer));
}
")]
extern "C" {
    #[wasm_bindgen(js_name = takeWebAsset)]
    fn web_asset(name: &str) -> JsValue;
    #[wasm_bindgen(js_name = takeWebAssetLocale)]
    fn web_asset_locale() -> JsValue;
    #[wasm_bindgen(js_name = webAssetsReady)]
    fn web_assets_ready() -> js_sys::Promise;
    /// A module beside the page, imported only when it's needed (src/drive: drive.js).
    #[wasm_bindgen(js_name = readerImport)]
    pub(crate) fn import(path: &str) -> js_sys::Promise;
    #[wasm_bindgen(js_name = readerFetchBytes)]
    fn reader_fetch_bytes(url: &str) -> js_sys::Promise;
}

/// A `Uint8Array` as bytes (`None` for `null` or anything else).
fn bytes(value: &JsValue) -> Option<Vec<u8>> {
    if value.is_null() || value.is_undefined() {
        return None;
    }
    if let Some(arr) = value.dyn_ref::<js_sys::Uint8Array>() {
        return Some(arr.to_vec());
    }
    Some(js_sys::Uint8Array::new(value).to_vec())
}

/// The locale blob `boot.js` fetched, and its language tag, when it has arrived.
pub(crate) fn preloaded_locale() -> Option<(String, Vec<u8>)> {
    let locale = web_asset_locale();
    if locale.is_null() || locale.is_undefined() {
        return None;
    }
    let tag = js_sys::Reflect::get(&locale, &JsValue::from_str("tag")).ok()?.as_string()?;
    let value = js_sys::Reflect::get(&locale, &JsValue::from_str("bytes")).ok()?;
    Some((tag, bytes(&value)?))
}

/// Fetch a file beside the page (`locales/de.bin`, `assets/DancingScript.ttf`), or `None` when
/// the network or the host fails it: callers say so and go on.
pub(crate) async fn fetch_bytes(url: &str) -> Option<Vec<u8>> {
    let promise = reader_fetch_bytes(url);
    match wasm_bindgen_futures::JsFuture::from(promise).await {
        Ok(value) => bytes(&value),
        Err(_) => None,
    }
}

/// Installs what `boot.js` has already fetched. Returns whether the locale landed (the caller
/// re-applies it), if it was there at all.
fn install() -> bool {
    if let Some(cmaps) = bytes(&web_asset("cmaps")) {
        reader_core::install_web_cmaps(&cmaps);
    }
    if let Some(fonts) = bytes(&web_asset("standardFonts")) {
        reader_core::install_web_standard_fonts(&fonts);
    }
    match preloaded_locale() {
        Some((tag, bytes)) => reader_i18n::install_locale(&tag, &bytes).is_ok(),
        None => false,
    }
}

/// Called in `main` right before `i18n::init`: installs anything that has already arrived (the
/// usual case, since the page started the fetches before `app_bg.wasm`), and gets whatever
/// arrives later without holding up the first frame.
pub(crate) fn start() {
    install();
    wasm_bindgen_futures::spawn_local(async {
        let _ = wasm_bindgen_futures::JsFuture::from(web_assets_ready()).await;
        if install() {
            crate::i18n::reapply_loaded();
        }
        crate::boot::wake();
    });
}