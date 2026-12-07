//! The page's side of the browser build (assets/web/pwa.js, `globalThis.__readerPwa`): its service
//! worker's updates (`updater/web.rs`) and the PDFs an installed copy is opened with
//! (`files/memory.rs`). The page says when either changes through one listener, which wakes the
//! window; a page without pwa.js (tear's, say) has no bridge, and every call here does nothing.

use js_sys::{Array, Function, Reflect, Uint8Array};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::{JsCast, JsValue};

fn bridge() -> Option<JsValue> {
    Reflect::get(&js_sys::global(), &JsValue::from_str("__readerPwa")).ok().filter(JsValue::is_object)
}

/// The bridge's `name`, called with `args`: what it returned, or None without a bridge or when it threw.
pub fn call(name: &str, args: &[JsValue]) -> Option<JsValue> {
    let bridge = bridge()?;
    let f: Function = Reflect::get(&bridge, &JsValue::from_str(name)).ok()?.dyn_into().ok()?;
    f.apply(&bridge, &args.iter().collect::<Array>()).map_err(|e| tracing::warn!("pwa.js {name}: {e:?}")).ok()
}

/// A string field of what the bridge returned.
pub fn string(of: &JsValue, field: &str) -> Option<String> {
    Reflect::get(of, &JsValue::from_str(field)).ok()?.as_string()
}

/// `then` whenever the page has news (the update's state, files to open). Once: the page keeps one
/// listener, and this one lives as long as the page.
pub fn listen(then: impl Fn() + 'static) {
    let f = Closure::<dyn Fn()>::new(then);
    call("listen", &[f.as_ref().clone()]);
    f.forget();
}

/// The files an installed copy was opened with since the last call: names and bytes.
pub fn launched() -> Vec<(String, Vec<u8>)> {
    let Some(list) = call("takeLaunched", &[]).and_then(|l| l.dyn_into::<Array>().ok()) else { return Vec::new() };
    list.iter()
        .filter_map(|pair| {
            let pair = pair.dyn_into::<Array>().ok()?;
            Some((pair.get(0).as_string()?, pair.get(1).dyn_into::<Uint8Array>().ok()?.to_vec()))
        })
        .collect()
}