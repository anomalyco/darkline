//! The product's names and version (from where they're spelled: apps/desktop/src/brand.rs and
//! apps/desktop/Cargo.toml) as `SETUP_*` variables, and the exe's icon, version and manifest.
//!
//! The compiled binary carries no payload of its own: it serves directly as `uninstall.exe`, and
//! `.github/release/setup-payload.py` appends the compressed payload as a PE overlay (read by
//! `archive.rs`) so the release workflow can sign every inner binary before packing and then sign
//! the finished setup without running cargo.

use std::path::PathBuf;

fn main() {
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let read = |p: &str| {
        println!("cargo:rerun-if-changed={p}");
        std::fs::read_to_string(dir.join(p)).unwrap_or_else(|e| panic!("{p}: {e}"))
    };
    let brand = read("../desktop/src/brand.rs");
    let constant = |name: &str| {
        let line = brand.lines().find(|l| l.starts_with(&format!("pub const {name}: &str = "))).unwrap_or_else(|| panic!("{name} in brand.rs"));
        line.split('"').nth(1).unwrap_or_else(|| panic!("{name} value")).to_string()
    };
    let desktop = read("../desktop/Cargo.toml");
    let version = desktop.lines().find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"')).expect("apps/desktop/Cargo.toml version").to_string();
    let name = constant("NAME");
    for (key, value) in [("NAME", name.clone()), ("ID", constant("BUNDLE_ID")), ("MAKER", constant("MAKER")), ("WEBSITE", constant("WEBSITE")), ("VERSION", version.clone())] {
        println!("cargo:rustc-env=SETUP_{key}={value}");
    }
    #[cfg(windows)]
    {
        let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
        resources(&dir, &out, &name, &constant("MAKER"), &version);
    }
}

#[cfg(windows)]
fn resources(dir: &std::path::Path, out: &std::path::Path, name: &str, maker: &str, version: &str) {
    let icon = dir.join("../desktop/assets/icon/icon.ico");
    let manifest = dir.join("setup.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let numeric = version.split(['.', '-']).take(3).map(|p| p.parse::<u16>().unwrap_or(0).to_string()).chain(std::iter::repeat("0".into())).take(4).collect::<Vec<_>>().join(",");
    let slash = |p: &std::path::Path| p.display().to_string().replace('\\', "/");
    // apps/desktop/src/updater/windows.rs reads SetupProtocol from this verified setup's version
    // resource to know it supports --wait-pid, --relaunch, --notify-error and --language natively
    // (a protocol number, not a version string, so dev and stable builds both advertise it).
    let script = format!(
        r#"#include <winver.h>
1 ICON "{icon}"
1 24 "{manifest}"
1 VERSIONINFO
FILEVERSION {numeric}
PRODUCTVERSION {numeric}
FILEOS VOS_NT_WINDOWS32
FILETYPE VFT_APP
BEGIN
  BLOCK "StringFileInfo"
  BEGIN
    BLOCK "040904B0"
    BEGIN
      VALUE "CompanyName", "{maker}"
      VALUE "FileDescription", "{name} Setup"
      VALUE "ProductName", "{name}"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
      VALUE "SetupProtocol", "2"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        icon = slash(&icon),
        manifest = slash(&manifest),
    );
    let rc = out.join("setup.rc");
    std::fs::write(&rc, script).unwrap();
    embed_resource::compile(&rc, embed_resource::NONE).manifest_required().unwrap();
    // Run from the Downloads folder: the DLLs it imports come from System32 only, never one
    // planted beside it (tests/load_flags.rs).
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
}
