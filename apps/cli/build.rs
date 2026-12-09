//! Windows: the executable's DLL search order. It is shipped standalone and runs from the
//! Downloads folder, where a planted DLL named as one it imports (dnsapi, dwrite, oleaut32,
//! combase, ws2_32: not KnownDLLs) would load before System32's (tests/load_flags.rs).

fn main() {
    println!("cargo:rerun-if-changed=build.rs");
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") && std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
}
