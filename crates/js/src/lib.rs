//! PDF JavaScript, on a confined engine.
//!
//! Psychoscript is linked here and nowhere else: `reader-core` and `reader-ops` stay without an
//! engine, so a document with no scripts pays no VM, no prelude and no heap.

#![forbid(unsafe_code)]

use std::sync::OnceLock;

use psychoscript::{CompiledModule, Runtime};

/// The Psychoscript revision this crate is pinned to (`Cargo.toml`). A precompiled prelude is
/// valid only for the build that made it.
pub const ENGINE_REV: &str = "89d52cdab09778d2ebe0b30e9bd7a4711a9288d4";

/// Whether the engine in this build compiles and decodes its own bytecode: the path a precompiled
/// prelude takes at startup.
pub fn engine_ready() -> bool {
    static READY: OnceLock<bool> = OnceLock::new();
    *READY.get_or_init(|| {
        let Ok(module) = Runtime::make().compile_module("0;", "engine-check") else {
            return false;
        };
        CompiledModule::from_bytes(&module.to_bytes()).is_ok()
    })
}
