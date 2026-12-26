//! Desktop persistence backend: files in the platform folders (`rune::dirs::AppDirs`).

use super::ConfigRead;
use crate::app::App;
use crate::config::FILE;
use reader_i18n::t;
use reader_ops::edit::sign::{Ink, Signature};
use reader_ops::edit::stamps::Library;
use rune::{El, rune_json};
use rune::dirs::AppDirs;
use rune_kit::Kit;
use serde::{Serialize, de::DeserializeOwned};
use std::path::{Path, PathBuf};
use std::time::SystemTime;

/// Change stamp for `settings.toml`: its modified time on disk.
pub type Stamp = SystemTime;

/// Desktop keeps a hand-edited broken `settings.toml` intact until the person fixes it.
pub const CONFIG_KEEP_BROKEN: bool = true;

pub fn config_path() -> Option<PathBuf> {
    crate::app::app_dirs().map(|d| d.config().join(FILE))
}

fn modified(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).and_then(|m| m.modified()).ok()
}

pub fn config_stamp() -> Option<Stamp> {
    config_path().and_then(|p| modified(&p))
}

pub fn config_read() -> ConfigRead {
    let Some(path) = config_path() else { return ConfigRead::Missing };
    match std::fs::read_to_string(&path) {
        Ok(text) => ConfigRead::Ok(text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => ConfigRead::Missing,
        Err(e) => {
            tracing::warn!("can't read {}: {e}", path.display());
            ConfigRead::Err(e.to_string())
        }
    }
}

/// `bytes` to `path` through a temporary file beside it and a rename.
pub fn write_atomic(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let tmp = match path.file_name() {
        Some(name) => path.with_file_name(format!("{}.{}.tmp", name.to_string_lossy(), std::process::id())),
        None => path.with_extension(format!("tmp.{}", std::process::id())),
    };
    std::fs::write(&tmp, bytes).and_then(|()| std::fs::rename(&tmp, path)).inspect_err(|_| {
        let _ = std::fs::remove_file(&tmp);
    })
}

pub fn config_save(text: &str) -> Option<Stamp> {
    let path = config_path()?;
    match write_atomic(&path, text.as_bytes()) {
        Ok(()) => modified(&path),
        Err(e) => {
            tracing::warn!("can't save {}: {e}", path.display());
            None
        }
    }
}

pub fn config_import(text: &str) -> Result<Option<Stamp>, String> {
    match config_path() {
        Some(path) => {
            write_atomic(&path, text.as_bytes()).map_err(|e| e.to_string())?;
            Ok(modified(&path))
        }
        None if !cfg!(feature = "fs") => Ok(None),
        None => Err(t::settings_file_no_folder().to_string()),
    }
}

pub fn config_clear_corrupt() {}

// ---- Saved tools (`config/tool_palette.json`) ----

pub fn tool_palette_read(dirs: Option<&AppDirs>) -> Option<String> {
    std::fs::read_to_string(dirs?.config().join("tool_palette.json")).ok()
}

pub fn tool_palette_save(dirs: Option<&AppDirs>, json: &str) {
    let Some(d) = dirs else { return };
    let path = d.config().join("tool_palette.json");
    if let Err(e) = write_atomic(&path, json.as_bytes()) {
        tracing::warn!("can't save {}: {e}", path.display());
    }
}

/// Machine-local state (`state.json` in the state folder, in memory where there's no folder).
pub struct State(rune::prefs::Prefs);

pub fn state() -> State {
    state_at(crate::app::app_dirs().as_ref())
}

/// Machine-local state rooted at `dirs`, matching the other `AppDirs`-scoped store calls.
pub fn state_at(dirs: Option<&AppDirs>) -> State {
    State(match dirs {
        Some(d) => rune::prefs::Prefs::at(d.state().join("state.json")),
        None => rune::prefs::Prefs::memory(),
    })
}

impl State {
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        let value = self.0.get::<rune_json::Value>(key)?;
        serde_json::from_slice(&rune_json::to_vec(&value).ok()?).ok()
    }

    pub fn set<T: Serialize + ?Sized>(&mut self, key: &str, value: &T) -> Result<(), String> {
        // Keep serde records as objects in state.json so earlier builds can read them too.
        let json = serde_json::to_string(value).map_err(|e| e.to_string())?;
        let value = rune_json::parse_owned(&json).map_err(|e| e.to_string())?;
        self.0.set(key, &value).map_err(|e| e.to_string())
    }

    pub fn remove(&mut self, key: &str) -> Result<(), String> {
        self.0.remove(key).map_err(|e| e.to_string())
    }
}

// ---- Signatures (`data/signatures/<id>.{json,png}`) ----

fn sig_dir(dirs: Option<&AppDirs>) -> Option<PathBuf> {
    dirs.map(|d| d.data().join("signatures"))
}

pub fn signatures_load(dirs: Option<&AppDirs>) -> Vec<(String, Signature)> {
    let Some(dir) = sig_dir(dirs) else { return vec![] };
    let Ok(entries) = std::fs::read_dir(&dir) else { return vec![] };
    let mut ids: Vec<String> = entries
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.extension().is_some_and(|x| x == "json"))
        .filter_map(|p| p.file_stem().map(|n| n.to_string_lossy().into_owned()))
        .collect();
    ids.sort();
    ids.into_iter()
        .filter_map(|id| {
            let mut sig: Signature = serde_json::from_slice(&std::fs::read(dir.join(format!("{id}.json"))).ok()?).ok()?;
            if let Ink::Image { png } = &mut sig.ink {
                *png = std::fs::read(dir.join(format!("{id}.png"))).ok()?;
            }
            Some((id, sig))
        })
        .collect()
}

pub fn signature_save(dirs: Option<&AppDirs>, id: &str, sig: &Signature) -> std::io::Result<()> {
    let dir = sig_dir(dirs);
    if dir.is_none() && cfg!(feature = "fs") {
        return Err(std::io::Error::new(std::io::ErrorKind::NotFound, t::sign_no_folder()));
    }
    let Some(dir) = dir else { return Ok(()) };
    std::fs::create_dir_all(&dir)?;
    #[cfg(unix)]
    std::fs::set_permissions(&dir, std::os::unix::fs::PermissionsExt::from_mode(0o700))?;
    if let Ink::Image { png } = &sig.ink {
        std::fs::write(dir.join(format!("{id}.png")), png)?;
    }
    // The description last: a signature is there once it is.
    std::fs::write(dir.join(format!("{id}.json")), serde_json::to_vec(sig).unwrap_or_default())
}

pub fn signature_remove(dirs: Option<&AppDirs>, id: &str) {
    if let Some(dir) = sig_dir(dirs) {
        let _ = std::fs::remove_file(dir.join(format!("{id}.json")));
        let _ = std::fs::remove_file(dir.join(format!("{id}.png")));
    }
}

// ---- Stamps (`data/stamps/{stamps.json,<id>.png}`) ----

pub fn stamps_open(dirs: Option<&AppDirs>) -> Option<Library> {
    match dirs {
        Some(d) => Some(Library::open(&d.data().join("stamps"))),
        None if !cfg!(feature = "fs") => Some(Library::in_memory()),
        None => None,
    }
}

// ---- Lifecycle & notices (no-ops on desktop) ----

pub fn start() {}
pub fn take_config_changed() -> bool {
    false
}
pub fn take_blobs_ready() -> bool {
    false
}
pub fn blobs_generation() -> u64 {
    0
}
pub fn unavailable() -> bool {
    false
}
pub fn toast(_: &App, _: &Kit, _: Option<f32>) -> Option<El> {
    None
}