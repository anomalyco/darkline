//! macOS: embed an Info.plist in the executable (`__TEXT,__info_plist`) with the name and bundle id
//! from src/brand.rs, so a bare `reader-desktop` (not in a .app) shows the product's name in the
//! menu bar and the Dock instead of its file name. A bundle's own Info.plist takes precedence.
//! Windows: the executable's icon, name and manifest, and the DLLs it loads late (`windows_resources`).
//! Every platform: the crates About's Acknowledgements lists (`acknowledgements`).
//! Windows: the DXC the app carries (`dxc`).
//! Every platform: whether the Release workflow stamped this build (`release_build`).

fn main() {
    acknowledgements();
    release_build();
    ocr_models();
    #[cfg(windows)]
    dxc();
    println!("cargo:rerun-if-changed=src/brand.rs");
    let brand = std::fs::read_to_string("src/brand.rs").expect("src/brand.rs");
    let constant = |name: &str| {
        let line = brand.lines().find(|l| l.starts_with(&format!("pub const {name}: &str = "))).unwrap_or_else(|| panic!("{name} in brand.rs"));
        line.split('"').nth(1).unwrap_or_else(|| panic!("{name} value")).to_string()
    };
    #[cfg(windows)]
    windows_resources(&constant("NAME"), &constant("MAKER"));
    if std::env::var("CARGO_CFG_TARGET_OS").as_deref() != Ok("macos") {
        return;
    }
    let (name, id) = (constant("NAME"), constant("BUNDLE_ID"));
    let plist = format!(
        "<?xml version=\"1.0\" encoding=\"UTF-8\"?>\n<!DOCTYPE plist PUBLIC \"-//Apple//DTD PLIST 1.0//EN\" \"http://www.apple.com/DTDs/PropertyList-1.0.dtd\">\n<plist version=\"1.0\"><dict>\n<key>CFBundleName</key><string>{name}</string>\n<key>CFBundleDisplayName</key><string>{name}</string>\n<key>CFBundleIdentifier</key><string>{id}</string>\n<key>NSHighResolutionCapable</key><true/>\n<key>NSLocalNetworkUsageDescription</key><string>{name} looks for scanners on your network, to scan pages into a PDF.</string>\n<key>NSBonjourServices</key><array><string>_uscan._tcp</string><string>_uscans._tcp</string></array>\n</dict></plist>\n"
    );
    let path = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("Info.plist");
    std::fs::write(&path, plist).expect("write Info.plist");
    println!("cargo:rustc-link-arg-bins=-Wl,-sectcreate,__TEXT,__info_plist,{}", path.display());
}

/// `READER_RELEASE_BUILD` when the Release workflow's `READER_VERSION` stamped this build's version
/// (scripts/set-crate-version.sh): only such a build checks for updates (src/updater).
/// `READER_RELEASE_SEQUENCE`, when stamped with a valid manifest sequence (`1..=2^53-1`), seeds a
/// fresh install's home-channel rollback floor at birth (T07-001).
fn release_build() {
    println!("cargo:rerun-if-env-changed=READER_VERSION");
    println!("cargo:rerun-if-env-changed=READER_RELEASE_SEQUENCE");
    if std::env::var("READER_VERSION").is_ok_and(|v| v == std::env::var("CARGO_PKG_VERSION").unwrap()) {
        println!("cargo:rustc-env=READER_RELEASE_BUILD=1");
        if let Ok(seq) = std::env::var("READER_RELEASE_SEQUENCE") {
            let seq = seq.trim();
            if seq.parse::<u64>().is_ok_and(|n| (1..=((1u64 << 53) - 1)).contains(&n)) {
                println!("cargo:rustc-env=READER_RELEASE_SEQUENCE={seq}");
            }
        }
    }
}

/// `OUT_DIR/ocr_models.rs`: where text recognition's default models come from (the release
/// service's content-addressed files) and their SHA-256, as crates/ocr/scripts/fetch-models.sh
/// pins them (`src/ocr_models.rs` fetches them on Windows).
fn ocr_models() {
    let script = "../../crates/ocr/scripts/fetch-models.sh";
    println!("cargo:rerun-if-changed={script}");
    let text = std::fs::read_to_string(script).expect("crates/ocr/scripts/fetch-models.sh");
    let base = text.lines().find_map(|l| l.strip_prefix("BASE=")).expect("BASE= in fetch-models.sh");
    let files: Vec<String> = text
        .lines()
        .filter_map(|l| l.strip_prefix("fetch PP-OCRv6_small_"))
        .map(|l| {
            let mut w = l.split_whitespace();
            let (kind, file, sha, remote) = (w.next().unwrap(), w.next().unwrap(), w.next().unwrap(), w.next().unwrap());
            format!("(\"PP-OCRv6_small_{kind}\", \"{file}\", \"{sha}\", \"{remote}\")")
        })
        .collect();
    assert_eq!(files.len(), 4, "fetch-models.sh pins PP-OCRv6 small's four files");
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("ocr_models.rs");
    std::fs::write(out, format!("const BASE: &str = \"{base}\";\nconst FILES: [(&str, &str, &str, &str); 4] = [{}];\n", files.join(", "))).unwrap();
}


/// `OUT_DIR/acknowledgements.tsv`: every third-party crate this build links (for the target being
/// built, normal dependencies, with this build's features), its version and licence, a crate a
/// line, from `cargo tree`. Made again whenever Cargo.lock changes, so it can't drift from what's
/// built. `cargo tree` reads only the crates it lists, which this build has fetched (`cargo
/// metadata` reads every crate in Cargo.lock, other platforms' and dev-dependencies too, so offline
/// it failed in a fresh CARGO_HOME: the Docker and CI release builds). Vendored crates (`vendor/`)
/// count as third-party; the workspace's own don't. If cargo can't say, the list is empty and About
/// names no count.
fn acknowledgements() {
    let root = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap()).join("../..");
    println!("cargo:rerun-if-changed={}", root.join("Cargo.lock").display());
    let out = std::path::Path::new(&std::env::var("OUT_DIR").unwrap()).join("acknowledgements.tsv");
    let target = std::env::var("TARGET").unwrap();
    // This build's features (CARGO_FEATURE_ALLOC_STATS is alloc-stats).
    let features: Vec<String> = std::env::vars()
        .filter_map(|(k, _)| k.strip_prefix("CARGO_FEATURE_").map(|f| f.to_lowercase().replace('_', "-")))
        .collect();
    let tree = std::process::Command::new(std::env::var("CARGO").unwrap_or_else(|_| "cargo".into()))
        .args(["tree", "--locked", "--offline", "-p", "reader-desktop", "-e", "normal", "--target", &target])
        .args(["--no-default-features", "--features", &features.join(","), "--prefix", "none", "-f", "{p}\t{l}"])
        .current_dir(&root)
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    let rows = tree.map(|t| third_party(&t, &root)).unwrap_or_else(|| {
        println!("cargo:warning=cargo tree failed: About's Acknowledgements will be empty");
        Vec::new()
    });
    std::fs::write(&out, rows.iter().map(|r| format!("{r}\n")).collect::<String>()).expect("write acknowledgements.tsv");
}

/// `cargo tree`'s lines (`name vX.Y.Z (source)\tlicence`, ` (*)` after a crate shown before) as
/// `name\tversion\tlicence`, sorted, without the workspace's own crates: a path source counts only
/// under vendor/; registry crates have none, git ones a URL.
fn third_party(tree: &str, root: &std::path::Path) -> Vec<String> {
    let vendor = root.join("vendor").canonicalize().ok();
    let rows: std::collections::BTreeSet<String> = tree
        .lines()
        .filter_map(|line| {
            let (p, licence) = line.trim_end().trim_end_matches(" (*)").split_once('\t').unwrap_or((line, ""));
            let p = p.trim_end_matches(" (proc-macro)");
            let (name, rest) = p.split_once(" v")?;
            let (version, source) = rest.split_once(' ').map_or((rest, ""), |(v, s)| (v, s.trim_start_matches('(').trim_end_matches(')')));
            let path = !source.is_empty() && !source.contains("://") && !source.starts_with("registry");
            if path && !std::path::Path::new(source).canonicalize().is_ok_and(|s| vendor.as_ref().is_some_and(|v| s.starts_with(v))) {
                return None;
            }
            let licence = licence.trim();
            let licence = if licence.is_empty() { "see its licence file".into() } else { licence.replace('/', " OR ") };
            Some(format!("{name}\t{version}\t{licence}"))
        })
        .collect();
    rows.into_iter().collect()
}

/// Windows: `OUT_DIR/dxcompiler.dll.zst`, DXC compressed for the app to carry (src/portable.rs), and
/// `OUT_DIR/dxc.rs`, its length and SHA-256. From `READER_DXC` (scripts/release-windows.sh names
/// the copy it checked is Microsoft's), else the Windows SDK's for the target's architecture;
/// without that, none (length 0): the app's DX12 compiles with FXC, as it did without DXC beside it.
#[cfg(windows)]
fn dxc() {
    use sha2::Digest;
    println!("cargo:rerun-if-env-changed=READER_DXC");
    let arch = if std::env::var("CARGO_CFG_TARGET_ARCH").as_deref() == Ok("aarch64") { "arm64" } else { "x64" };
    let named = std::env::var_os("READER_DXC").map(std::path::PathBuf::from);
    let dll = named.clone().unwrap_or_else(|| format!(r"C:\Program Files (x86)\Windows Kits\10\Redist\D3D\{arch}\dxcompiler.dll").into());
    println!("cargo:rerun-if-changed={}", dll.display());
    let bytes = match std::fs::read(&dll) {
        Ok(bytes) => bytes,
        Err(e) if named.is_some() => panic!("{}: {e} (READER_DXC names the dxcompiler.dll the app carries)", dll.display()),
        Err(_) => {
            println!("cargo:warning=no Windows SDK dxcompiler.dll at {}: the app carries no DXC (FXC compiles its shaders)", dll.display());
            Vec::new()
        }
    };
    assert!(bytes.is_empty() || bytes.starts_with(b"MZ"), "{} isn't a DLL", dll.display());
    let out = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap());
    let packed = std::fs::File::create(out.join("dxcompiler.dll.zst")).expect("write dxcompiler.dll.zst");
    if !bytes.is_empty() {
        let mut enc = zstd::stream::Encoder::new(packed, 19).expect("compress DXC");
        enc.multithread(std::thread::available_parallelism().map_or(1, |n| n.get() as u32)).expect("compress DXC");
        std::io::Write::write_all(&mut enc, &bytes).expect("compress DXC");
        enc.finish().expect("compress DXC");
    }
    let sum = sha2::Sha256::digest(&bytes);
    let rs = format!("/// DXC's length (0: none) and SHA-256 (build.rs).\nconst DXC_LEN: u64 = {};\nconst DXC_SHA256: [u8; 32] = {:?};\n", bytes.len(), sum.as_slice());
    std::fs::write(out.join("dxc.rs"), rs).expect("write dxc.rs");
}

/// Windows: the executable's icon, resource 1 (assets/icon/icon.ico; src/main.rs hands it to Rune
/// for the windows), and the name Explorer and Task Manager show, as Hex's build.rs gives its own.
#[cfg(windows)]
fn windows_resources(name: &str, maker: &str) {
    let dir = std::path::PathBuf::from(std::env::var_os("CARGO_MANIFEST_DIR").unwrap());
    let icon = dir.join("assets/icon/icon.ico");
    println!("cargo:rerun-if-changed={}", icon.display());
    // Resource 2: fallback PDF document icon for Explorer's ProgID DefaultIcon ("<exe>",-2),
    // matching reader_win_shell::registry::PDF_DOC_ICON_RESOURCE_ID.
    let doc_icon = dir.join("assets/icon/pdf-doc.ico");
    println!("cargo:rerun-if-changed={}", doc_icon.display());
    // The segment heap and per-monitor DPI (app.manifest).
    let manifest = dir.join("app.manifest");
    println!("cargo:rerun-if-changed={}", manifest.display());
    let version = std::env::var("CARGO_PKG_VERSION").unwrap();
    let numeric = version
        .split(['.', '-'])
        .take(3)
        .map(|part| part.parse::<u16>().unwrap_or(0).to_string())
        .chain(std::iter::repeat("0".to_string()))
        .take(4)
        .collect::<Vec<_>>()
        .join(",");
    let script = format!(
        r#"#include <winver.h>
1 ICON "{icon}"
2 ICON "{doc_icon}"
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
      VALUE "FileDescription", "{name}"
      VALUE "ProductName", "{name}"
      VALUE "FileVersion", "{version}"
      VALUE "ProductVersion", "{version}"
    END
  END
  BLOCK "VarFileInfo"
  BEGIN
    VALUE "Translation", 0x409, 1200
  END
END
"#,
        icon = icon.display().to_string().replace('\\', "/"),
        doc_icon = doc_icon.display().to_string().replace('\\', "/"),
        manifest = manifest.display().to_string().replace('\\', "/"),
    );
    let resource = std::path::PathBuf::from(std::env::var_os("OUT_DIR").unwrap()).join("app.rc");
    std::fs::write(&resource, script).expect("write the Windows resource script");
    // Required: a host without rc.exe fails instead of shipping a binary without the manifest
    // (per-monitor DPI, the segment heap and asInvoker).
    embed_resource::compile(&resource, embed_resource::NONE).manifest_required().expect("compile the Windows resources");
    if std::env::var("CARGO_CFG_TARGET_ENV").as_deref() == Ok("msvc") {
        // Delay only the OpenGL fallback. MSVC can split Winsock imports from windows-sys
        // (ws2_32.dll) and the SDK (WS2_32.dll) across two tables but emit just one delay
        // descriptor. The first WSAStartup then crashes in __delayLoadHelper2.
        println!("cargo:rustc-link-lib=delayimp");
        println!("cargo:rustc-link-arg-bins=/DELAYLOAD:opengl32.dll");
        // Search only System32 for dependencies.
        println!("cargo:rustc-link-arg-bins=/DEPENDENTLOADFLAG:0x800");
    }
}
