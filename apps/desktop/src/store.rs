//! Where the app's own settings, machine state, signatures and stamps are kept.
//!
//! On desktop (`not(target_arch = "wasm32")`), every store stays in its platform folder under
//! `AppDirs` (`settings.toml`, `state.json`, `signatures/`, `stamps/`), untouched (`disk`). In
//! the browser (`target_arch = "wasm32"`), the same persistence callers go through `web`: small
//! synchronous values (`settings.toml`, `state.json` and the non-document UI flags from the
//! session) in `localStorage`, and binary signature/stamp libraries in IndexedDB, all scoped
//! under `reader-app:<scope.pathname>:` to match the service worker's offline cache (`sw.js`).
//! No documents or document paths are ever stored in the browser.

/// What reading the settings text returned.
pub enum ConfigRead {
    Missing,
    Ok(String),
    Err(String),
}

#[cfg(not(target_arch = "wasm32"))]
mod disk;
#[cfg(not(target_arch = "wasm32"))]
pub use disk::*;

#[cfg(target_arch = "wasm32")]
mod web;
#[cfg(target_arch = "wasm32")]
pub use web::*;