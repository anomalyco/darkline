//! Windows DLL link hardening for the `cdylib` target only.
//!
//! Intentionally does not embed a `VERSIONINFO` resource via `embed-resource`: this crate is both
//! `cdylib` and `lib` (`apps/setup` links the `rlib` for `registry`), and `embed-resource` emits
//! `cargo:rustc-link-lib` for all targets, which would collide with `reader-setup.exe`'s own
//! `1 VERSIONINFO` (`CVT1100: duplicate resource`) under MSVC.

fn main() {
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows")
        && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc")
    {
        // Loaded inside dllhost.exe / prevhost.exe: resolve imported DLLs from System32 only,
        // matching apps/desktop and apps/setup. `rustc-link-arg-cdylib` applies only to the DLL.
        println!("cargo:rustc-link-arg-cdylib=/DEPENDENTLOADFLAG:0x800");
    }
}
