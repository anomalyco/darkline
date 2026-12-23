//! The product's names and version (from where they're spelled: apps/desktop/src/brand.rs and
//! apps/desktop/Cargo.toml) as `SETUP_*` variables; the exe's icon, version
//! and manifest; and the app to install (`READER_SETUP_PAYLOAD`: the install folder, packed and
//! compressed here, `archive.rs` reads it). Without a payload the setup builds and installs
//! nothing: that build is the uninstaller the payload carries.

use std::io::Write as _;
use std::path::{Path, PathBuf};

fn main() {
    let dir = PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let out = PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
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
    payload(&out);
    #[cfg(windows)]
    resources(&dir, &out, &name, &constant("MAKER"), &version);
}

/// `OUT_DIR/payload.zst` from `READER_SETUP_PAYLOAD` (empty without), and `SETUP_PAYLOAD_BYTES`,
/// its files' size, for the progress bar.
fn payload(out: &Path) {
    println!("cargo:rerun-if-env-changed=READER_SETUP_PAYLOAD");
    let packed = out.join("payload.zst");
    let Some(root) = std::env::var_os("READER_SETUP_PAYLOAD").filter(|v| !v.is_empty()).map(PathBuf::from) else {
        std::fs::write(&packed, b"").unwrap();
        println!("cargo:rustc-env=SETUP_PAYLOAD_BYTES=0");
        return;
    };
    let mut files = Vec::new();
    walk(&root, &root, &mut files);
    files.sort();
    // zstd at its strongest with a 64 MiB window (the decoder's default limit is 128 MiB): the
    // app (DXC inside it, already compressed) and its CLI compress to what the setup reports.
    let mut enc = zstd::stream::Encoder::new(std::fs::File::create(&packed).unwrap(), 19).unwrap();
    enc.long_distance_matching(true).unwrap();
    enc.window_log(26).unwrap();
    enc.multithread(std::thread::available_parallelism().map_or(1, |n| n.get() as u32)).unwrap();
    enc.write_all(MAGIC).unwrap();
    let mut total = 0u64;
    for rel in &files {
        let path = root.join(rel);
        println!("cargo:rerun-if-changed={}", path.display());
        let data = std::fs::read(&path).unwrap_or_else(|e| panic!("{}: {e}", path.display()));
        let name = rel.to_string_lossy().replace('\\', "/");
        enc.write_all(&(name.len() as u32).to_le_bytes()).unwrap();
        enc.write_all(name.as_bytes()).unwrap();
        enc.write_all(&(data.len() as u64).to_le_bytes()).unwrap();
        enc.write_all(&data).unwrap();
        total += data.len() as u64;
    }
    enc.write_all(&0u32.to_le_bytes()).unwrap();
    enc.finish().unwrap();
    println!("cargo:rustc-env=SETUP_PAYLOAD_BYTES={total}");
}

/// Must match `archive::MAGIC`.
const MAGIC: &[u8; 8] = b"RDRPACK1";

fn walk(root: &Path, dir: &Path, files: &mut Vec<PathBuf>) {
    for e in std::fs::read_dir(dir).unwrap_or_else(|e| panic!("{}: {e}", dir.display())).flatten() {
        let p = e.path();
        if p.is_dir() {
            walk(root, &p, files);
        } else {
            files.push(p.strip_prefix(root).unwrap().to_path_buf());
        }
    }
}

#[cfg(windows)]
fn resources(dir: &Path, out: &Path, name: &str, maker: &str, version: &str) {
    let icon = dir.join("../desktop/assets/icon/icon.ico");
    let manifest = dir.join("setup.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let numeric = version.split(['.', '-']).take(3).map(|p| p.parse::<u16>().unwrap_or(0).to_string()).chain(std::iter::repeat("0".into())).take(4).collect::<Vec<_>>().join(",");
    let slash = |p: &Path| p.display().to_string().replace('\\', "/");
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
