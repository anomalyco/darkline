//! Embed the same Markdown that the release workflow publishes. Sort numerically here
//! so development builds can pick the latest notes without parsing version numbers at runtime.
use std::{env, fs, path::PathBuf};

fn main() {
    const NOTES: &str = "../../docs/releases";
    const MANIFEST: &str = "../../apps/desktop/Cargo.toml";
    println!("cargo:rerun-if-changed={NOTES}");
    println!("cargo:rerun-if-changed={MANIFEST}");
    let manifest = fs::read_to_string(MANIFEST).expect(MANIFEST);
    let version = manifest.lines().find_map(|l| l.strip_prefix("version = \"")?.strip_suffix('"')).expect("desktop version");
    let mut files = Vec::new();
    for entry in fs::read_dir(NOTES).expect(NOTES) {
        let path = entry.unwrap().path();
        if path.extension().is_none_or(|ext| ext != "md") {
            continue;
        }
        let name = path.file_stem().unwrap().to_str().unwrap().to_owned();
        let parts: Vec<u64> = name.split('.').map(|n| n.parse().expect("expected X.Y.Z.md")).collect();
        files.push((parts, name, fs::read_to_string(path).unwrap()));
    }
    assert!(!files.is_empty(), "missing release notes");
    files.sort_by(|a, b| a.0.cmp(&b.0));
    let notes: Vec<_> = files.into_iter().map(|(_, name, text)| (name, text)).collect();
    let out = PathBuf::from(env::var_os("OUT_DIR").unwrap()).join("releases.rs");
    fs::write(out, format!("const CURRENT_VERSION: &str = {version:?};\nconst EMBEDDED: &[(&str, &str)] = &{notes:?};\n")).unwrap();
}
