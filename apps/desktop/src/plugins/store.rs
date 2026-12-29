//! Durable plugin imports and scoped storage in `plugins.json` on desktop and IndexedDB in the
//! browser, never faults or enabled flags. Third-party consent grants live separately in private
//! app state (`plugin-grants.json` on desktop, `plugins.grants.v1` in browser state), pinned to
//! the package's SHA-256 and its exact declared capability list. Native writes on one detached
//! thread; the browser uses IndexedDB futures. One single-slot handoff, no locks or joins: the
//! host saves only while `!busy()`.

use reader_plugins::{
    Capability, Contributes, MAX_ASSETS_BYTES, MAX_PACKAGE_BYTES, MAX_STORAGE_BYTES, Manifest, Package, ShaderGraph,
    Storage, validate_storage,
};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use std::collections::BTreeMap;
use std::sync::mpsc::{self, Receiver, TryRecvError};

type Loaded = Result<Vec<(Package, Storage)>, ()>;
const VERSION: u32 = 1;
// Eight private imports plus the bundled reducers with nonempty settings.
const MAX_PACKAGES: usize = 16;
// Package assets are byte maps in JSON, so each raw byte can take five characters
// (a three-digit number and a separator) in the serialized store.
const MAX_FILE_BYTES: usize =
    MAX_PACKAGES * ((MAX_PACKAGE_BYTES + MAX_ASSETS_BYTES) * 5 + MAX_STORAGE_BYTES * 5 + 1024) + 1024;

pub const GRANTS_FILE: &str = "plugin-grants.json";
pub const GRANTS_STATE_KEY: &str = "plugins.grants.v1";
const GRANTS_VERSION: u32 = 1;
const MAX_GRANTS: usize = 8;
const MAX_GRANTS_BYTES: usize = 64 * 1024;
const MAX_CAPABILITIES: usize = 32;

const CONSENT_DOMAIN: &[u8] = b"reader.plugin-consent/1\0";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct Grant {
    pub sha256: String,
    pub capabilities: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct GrantsFile {
    version: u32,
    grants: BTreeMap<String, Grant>,
}

fn put_len(h: &mut Sha256, len: usize) {
    h.update((len as u64).to_be_bytes());
}

fn put_bytes(h: &mut Sha256, bytes: &[u8]) {
    put_len(h, bytes.len());
    h.update(bytes);
}

fn put_str(h: &mut Sha256, s: &str) {
    put_bytes(h, s.as_bytes());
}

fn put_list<T>(h: &mut Sha256, items: &[T], mut each: impl FnMut(&mut Sha256, &T)) {
    put_len(h, items.len());
    for item in items {
        each(h, item);
    }
}

fn put_map<V>(h: &mut Sha256, map: &BTreeMap<String, V>, mut each: impl FnMut(&mut Sha256, &V)) {
    put_len(h, map.len());
    for (key, value) in map {
        put_str(h, key);
        each(h, value);
    }
}

fn put_opt<T>(h: &mut Sha256, value: &Option<T>, each: impl FnOnce(&mut Sha256, &T)) {
    match value {
        None => h.update([0u8]),
        Some(inner) => {
            h.update([1u8]);
            each(h, inner);
        }
    }
}

fn hex(bytes: &[u8]) -> String {
    const LUT: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &byte in bytes {
        out.push(LUT[(byte >> 4) as usize] as char);
        out.push(LUT[(byte & 0x0f) as usize] as char);
    }
    out
}

fn ct_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (x, y) in a.iter().zip(b) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn canonical_capabilities(manifest: &Manifest) -> Vec<String> {
    let mut capabilities: Vec<String> = manifest.capabilities.iter().map(|cap| cap.code().to_owned()).collect();
    capabilities.sort();
    capabilities.dedup();
    capabilities
}

/// SHA-256 over the exact declared package: manifest, script, shader and asset bytes. Every
/// field is destructured so adding a field to any of these types is a compile error here too.
pub fn package_digest(package: &Package) -> String {
    let mut h = Sha256::new();
    h.update(CONSENT_DOMAIN);
    let Package {
        manifest,
        source,
        shader: package_shader,
        assets: package_assets,
    } = package;
    let Manifest {
        api_version,
        id,
        name,
        version,
        entry,
        capabilities,
        contributes,
        assets: manifest_assets,
        shader: manifest_shader,
    } = manifest;
    h.update(api_version.to_be_bytes());
    put_str(&mut h, id);
    put_str(&mut h, name);
    put_str(&mut h, version);
    put_str(&mut h, entry);
    put_list(&mut h, capabilities, |h, cap| put_str(h, cap.code()));
    let canonical = canonical_capabilities(manifest);
    put_list(&mut h, &canonical, |h, cap| put_str(h, cap));
    let Contributes {
        commands,
        tools,
        panels,
        signature_styles,
        export_actions,
        selection_actions,
    } = contributes;
    for list in [commands, tools, panels, signature_styles, export_actions, selection_actions] {
        put_list(&mut h, list, |h, item| put_str(h, item));
    }
    put_map(&mut h, manifest_assets, |h, value| put_str(h, value));
    put_opt(&mut h, manifest_shader, |h, shader| {
        let ShaderGraph {
            passes,
            hands,
            tabs,
            materials,
        } = shader;
        for list in [passes, hands, tabs, materials] {
            put_list(h, list, |h, item| put_str(h, item));
        }
    });
    put_str(&mut h, source);
    put_opt(&mut h, package_shader, |h, shader| put_str(h, shader));
    put_map(&mut h, package_assets, |h, bytes| put_bytes(h, bytes));
    hex(&h.finalize()[..])
}

impl Grant {
    pub fn for_package(package: &Package) -> Self {
        Self {
            sha256: package_digest(package),
            capabilities: canonical_capabilities(&package.manifest),
        }
    }

    pub fn is_well_formed(&self) -> bool {
        self.sha256.len() == 64
            && self
                .sha256
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
            && self.capabilities.len() <= MAX_CAPABILITIES
            && self.capabilities.windows(2).all(|pair| pair[0] < pair[1])
            && self
                .capabilities
                .iter()
                .all(|cap| !cap.is_empty() && cap.len() <= 64 && cap.is_ascii())
    }

    pub fn matches(&self, package: &Package) -> bool {
        !reader_plugins::is_bundled(&package.manifest.id)
            && package.validate().is_ok()
            && self.is_well_formed()
            && self.capabilities == canonical_capabilities(&package.manifest)
            && self.capabilities.len() == package.manifest.capabilities.len()
            && ct_eq(self.sha256.as_bytes(), package_digest(package).as_bytes())
    }
}

fn valid_grant_id(id: &str) -> bool {
    if id.is_empty() || id.len() > 64 || id.contains("..") {
        return false;
    }
    let bytes = id.as_bytes();
    if !bytes
        .iter()
        .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || matches!(b, b'.' | b'_' | b'-'))
    {
        return false;
    }
    bytes[0].is_ascii_alphanumeric() && bytes[bytes.len() - 1].is_ascii_alphanumeric()
}

pub fn encode_grants(grants: &BTreeMap<String, Grant>) -> Option<Vec<u8>> {
    if grants.len() > MAX_GRANTS {
        return None;
    }
    if !grants
        .iter()
        .all(|(id, grant)| valid_grant_id(id) && !reader_plugins::is_bundled(id) && grant.is_well_formed())
    {
        return None;
    }
    let bytes = serde_json::to_vec(&GrantsFile {
        version: GRANTS_VERSION,
        grants: grants.clone(),
    })
    .ok()?;
    (bytes.len() <= MAX_GRANTS_BYTES).then_some(bytes)
}

pub fn parse_grants(bytes: &[u8]) -> Option<BTreeMap<String, Grant>> {
    if bytes.len() > MAX_GRANTS_BYTES {
        return None;
    }
    let file: GrantsFile = serde_json::from_slice(bytes).ok()?;
    if file.version != GRANTS_VERSION || file.grants.len() > MAX_GRANTS {
        return None;
    }
    for (id, grant) in &file.grants {
        if !valid_grant_id(id) || reader_plugins::is_bundled(id) || !grant.is_well_formed() {
            return None;
        }
    }
    Some(file.grants)
}

pub fn load_grants_from_state(state: &crate::store::State) -> BTreeMap<String, Grant> {
    let Some(text) = state.get::<String>(GRANTS_STATE_KEY) else {
        return BTreeMap::new();
    };
    parse_grants(text.as_bytes()).unwrap_or_default()
}

pub fn save_grants_to_state(state: &mut crate::store::State, grants: &BTreeMap<String, Grant>) {
    if grants.is_empty() {
        let _ = state.remove(GRANTS_STATE_KEY);
        return;
    }
    let Some(bytes) = encode_grants(grants) else {
        tracing::warn!("refusing to save invalid plugin grants");
        return;
    };
    let Ok(text) = String::from_utf8(bytes) else {
        return;
    };
    let _ = state.set(GRANTS_STATE_KEY, &text);
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Record {
    package: Package,
    storage: Storage,
}
#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
struct Saved {
    version: u32,
    plugins: Vec<Record>,
}
/// Only valid packages (bundled included), one per id, each with valid storage.
fn prepare(items: Vec<(Package, Storage)>) -> Vec<Record> {
    let mut out: Vec<Record> = Vec::new();
    for (package, storage) in items {
        let storage = if package.manifest.has(Capability::StorageLocal) {
            storage
        } else {
            Storage::new()
        };
        if out.len() < MAX_PACKAGES
            && package.validate().is_ok()
            && validate_storage(&storage).is_ok()
            && !out.iter().any(|r| r.package.manifest.id == package.manifest.id)
        {
            out.push(Record { package, storage });
        }
    }
    out
}

fn encode(records: &[Record]) -> Option<Vec<u8>> {
    let bytes = serde_json::to_vec(&Saved {
        version: VERSION,
        plugins: records.to_vec(),
    })
    .ok()?;
    (bytes.len() <= MAX_FILE_BYTES).then_some(bytes)
}
fn parse_saved(bytes: &[u8]) -> Option<Vec<(Package, Storage)>> {
    if bytes.len() > MAX_FILE_BYTES {
        return None;
    }
    let saved: Saved = serde_json::from_slice(bytes).ok()?;
    let mut items: Vec<(Package, Storage)> = Vec::new();
    if saved.version != VERSION || saved.plugins.len() > MAX_PACKAGES {
        return None;
    }
    for Record { package, storage } in saved.plugins {
        package.validate().ok()?;
        if validate_storage(&storage).is_err() || items.iter().any(|(p, _)| p.manifest.id == package.manifest.id) {
            return None;
        }
        let storage = if package.manifest.has(Capability::StorageLocal) {
            storage
        } else {
            Storage::new()
        };
        items.push((package, storage));
    }
    Some(items)
}
#[derive(Default)]
pub struct Store {
    load_rx: Option<Receiver<Loaded>>,
    save_rx: Option<Receiver<()>>,
    #[cfg(not(target_arch = "wasm32"))]
    jobs: Option<mpsc::SyncSender<Job>>,
}

impl Store {
    pub fn poll(&mut self) -> Option<Loaded> {
        let rx = self.load_rx.take()?;
        match rx.try_recv() {
            Err(TryRecvError::Empty) => {
                self.load_rx = Some(rx);
                None
            }
            Ok(result) => Some(result),
            Err(TryRecvError::Disconnected) => Some(Err(())),
        }
    }

    pub fn busy(&mut self) -> bool {
        let pending = self
            .save_rx
            .as_ref()
            .is_some_and(|rx| matches!(rx.try_recv(), Err(TryRecvError::Empty)));
        if pending {
            return true;
        }
        self.save_rx = None;
        self.load_rx.is_some()
    }

    pub fn loading(&self) -> bool {
        self.load_rx.is_some()
    }

    #[cfg(not(target_arch = "wasm32"))]
    pub fn can_save(&self) -> bool {
        self.jobs.is_some()
    }

    #[cfg(target_arch = "wasm32")]
    pub fn can_save(&self) -> bool {
        true
    }
}

#[cfg(not(target_arch = "wasm32"))]
struct Job(Vec<Record>, mpsc::Sender<()>);

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use std::path::Path;

    fn load(path: &Path) -> Loaded {
        match std::fs::symlink_metadata(path) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            Ok(_) => {}
            Err(_) => return Err(()),
        }
        let bytes = reader_plugins::read_bounded_file(path, MAX_FILE_BYTES).map_err(|_| ())?;
        parse_saved(&bytes).ok_or(())
    }

    impl Store {
        pub fn start(&mut self, dirs: Option<rune::dirs::AppDirs>) {
            let path = dirs.map(|dirs| dirs.data().join("plugins.json"));
            let (tx, rx) = mpsc::channel();
            self.load_rx = Some(rx);
            let (job_tx, job_rx) = mpsc::sync_channel::<Job>(1);
            let spawned = std::thread::Builder::new().name("plugin-store".into()).spawn(move || {
                let _ = tx.send(path.as_deref().map_or(Ok(Vec::new()), load));
                crate::boot::wake();
                while let Ok(job) = job_rx.recv() {
                    if let Some(path) = &path
                        && let Some(bytes) = encode(&job.0)
                    {
                        let dir = path.parent().unwrap_or(Path::new("."));
                        let _ = reader_core::private::dir(dir).and_then(|()| reader_core::private::write(path, &bytes));
                    }
                    let _ = job.1.send(());
                    crate::boot::wake();
                }
            });
            match spawned {
                Ok(_) => self.jobs = Some(job_tx),
                Err(error) => {
                    tracing::warn!("can't start plugin store: {error}");
                    self.jobs = None;
                }
            }
        }

        pub fn save(&mut self, items: Vec<(Package, Storage)>) -> bool {
            let Some(jobs) = &self.jobs else { return false };
            let (tx, rx) = mpsc::channel();
            if jobs.try_send(Job(prepare(items), tx)).is_ok() {
                self.save_rx = Some(rx);
                true
            } else {
                false
            }
        }
    }
}

#[cfg(target_arch = "wasm32")]
mod web {
    use super::*;
    use js_sys::Uint8Array;
    use wasm_bindgen::{JsCast, prelude::*};

    #[wasm_bindgen(inline_js = "
export function pluginStoreScope() {
  try { const base = globalThis.document?.baseURI || globalThis.location?.href; if (base) return new URL('./', base).pathname; } catch {}
  return '/';
}
function pluginStoreOpen(name) {
  return new Promise((resolve, reject) => {
    const req = globalThis.indexedDB?.open(name, 1);
    if (!req) { reject(new Error('IndexedDB unavailable')); return; }
    req.onupgradeneeded = () => { const db = req.result; if (!db.objectStoreNames.contains('state')) db.createObjectStore('state'); };
    req.onsuccess = () => resolve(req.result);
    req.onerror = () => reject(req.error);
  });
}
export async function pluginStoreLoad(name) {
  const db = await pluginStoreOpen(name);
  try { return await new Promise((resolve, reject) => { const req = db.transaction('state', 'readonly').objectStore('state').get('plugins'); req.onsuccess = () => resolve(req.result ?? null); req.onerror = () => reject(req.error); }); } finally { db.close(); }
}
export async function pluginStoreSave(name, bytes) {
  const db = await pluginStoreOpen(name);
  try { await new Promise((resolve, reject) => { const tx = db.transaction('state', 'readwrite'); tx.oncomplete = () => resolve(); tx.onabort = tx.onerror = () => reject(tx.error); tx.objectStore('state').put(bytes, 'plugins'); }); } finally { db.close(); }
}
")]
    extern "C" {
        #[wasm_bindgen(js_name = pluginStoreScope)]
        fn scope_path() -> String;
        #[wasm_bindgen(catch, js_name = pluginStoreLoad)]
        async fn idb_load(name: &str) -> Result<JsValue, JsValue>;
        #[wasm_bindgen(catch, js_name = pluginStoreSave)]
        async fn idb_save(name: &str, bytes: &[u8]) -> Result<(), JsValue>;
    }

    fn db_name() -> String {
        format!("reader-app:{}plugins:v1", scope_path())
    }

    async fn load() -> Loaded {
        let value = idb_load(&db_name()).await.map_err(|_| ())?;
        if value.is_null() || value.is_undefined() {
            return Ok(Vec::new());
        }
        let bytes = value.dyn_into::<Uint8Array>().map_err(|_| ())?;
        if bytes.byte_length() as usize > MAX_FILE_BYTES {
            return Err(());
        }
        parse_saved(&bytes.to_vec()).ok_or(())
    }

    impl Store {
        pub fn start(&mut self, _dirs: Option<rune::dirs::AppDirs>) {
            let (tx, rx) = mpsc::channel();
            self.load_rx = Some(rx);
            wasm_bindgen_futures::spawn_local(async move {
                let _ = tx.send(load().await);
                crate::boot::wake();
            });
        }

        pub fn save(&mut self, items: Vec<(Package, Storage)>) -> bool {
            let records = prepare(items);
            let (tx, rx) = mpsc::channel();
            self.save_rx = Some(rx);
            wasm_bindgen_futures::spawn_local(async move {
                if let Some(bytes) = encode(&records) {
                    let _ = idb_save(&db_name(), &bytes).await;
                }
                let _ = tx.send(());
                crate::boot::wake();
            });
            true
        }
    }
}

#[cfg(all(not(target_arch = "wasm32"), windows))]
fn reparse_point(metadata: &std::fs::Metadata) -> bool {
    use std::os::windows::fs::MetadataExt;
    const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x400;
    metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0
}

#[cfg(all(not(target_arch = "wasm32"), not(windows)))]
fn reparse_point(_metadata: &std::fs::Metadata) -> bool {
    false
}

#[cfg(not(target_arch = "wasm32"))]
pub fn has_grants(dirs: Option<&rune::dirs::AppDirs>) -> bool {
    let Some(dirs) = dirs else { return false };
    match std::fs::symlink_metadata(dirs.state().join(GRANTS_FILE)) {
        Ok(meta) => {
            meta.is_file()
                && !meta.file_type().is_symlink()
                && !reparse_point(&meta)
                && meta.len() > 0
                && meta.len() <= MAX_GRANTS_BYTES as u64
        }
        Err(_) => false,
    }
}

#[cfg(target_arch = "wasm32")]
pub fn has_grants(dirs: Option<&rune::dirs::AppDirs>) -> bool {
    !load_grants_from_state(&crate::store::state_at(dirs)).is_empty()
}

#[cfg(not(target_arch = "wasm32"))]
enum GrantsLoad {
    Missing,
    Ok(BTreeMap<String, Grant>),
    Symlink,
    Invalid,
}

#[cfg(not(target_arch = "wasm32"))]
fn read_grants(dirs: Option<&rune::dirs::AppDirs>) -> GrantsLoad {
    let Some(dirs) = dirs else { return GrantsLoad::Missing };
    let path = dirs.state().join(GRANTS_FILE);
    match std::fs::symlink_metadata(&path) {
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return GrantsLoad::Missing,
        Err(_) => {
            tracing::warn!("can't read plugin grants");
            return GrantsLoad::Invalid;
        }
        Ok(meta) => {
            if meta.file_type().is_symlink() || !meta.is_file() || reparse_point(&meta) {
                tracing::warn!("plugin grants path is not a regular file; ignoring");
                return GrantsLoad::Symlink;
            }
        }
    }
    match reader_plugins::read_bounded_file(&path, MAX_GRANTS_BYTES) {
        Ok(bytes) => match parse_grants(&bytes) {
            Some(grants) => GrantsLoad::Ok(grants),
            None => {
                tracing::warn!("plugin grants are invalid; ignoring");
                GrantsLoad::Invalid
            }
        },
        Err(_) => {
            tracing::warn!("can't read plugin grants");
            GrantsLoad::Invalid
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
pub fn load_grants(dirs: Option<&rune::dirs::AppDirs>) -> BTreeMap<String, Grant> {
    match read_grants(dirs) {
        GrantsLoad::Ok(grants) => grants,
        GrantsLoad::Missing | GrantsLoad::Symlink | GrantsLoad::Invalid => BTreeMap::new(),
    }
}

#[cfg(target_arch = "wasm32")]
pub fn load_grants(dirs: Option<&rune::dirs::AppDirs>) -> BTreeMap<String, Grant> {
    load_grants_from_state(&crate::store::state_at(dirs))
}

#[cfg(not(target_arch = "wasm32"))]
pub fn save_grants(dirs: Option<&rune::dirs::AppDirs>, grants: &BTreeMap<String, Grant>) {
    let Some(dirs) = dirs else { return };
    let path = dirs.state().join(GRANTS_FILE);
    if grants.is_empty() {
        let _ = std::fs::remove_file(&path);
        return;
    }
    let Some(bytes) = encode_grants(grants) else {
        tracing::warn!("refusing to save invalid plugin grants");
        return;
    };
    if let Err(error) = reader_core::private::dir(dirs.state()).and_then(|()| reader_core::private::write(&path, &bytes)) {
        tracing::warn!("can't save plugin grants: {error}");
    }
}

#[cfg(target_arch = "wasm32")]
pub fn save_grants(dirs: Option<&rune::dirs::AppDirs>, grants: &BTreeMap<String, Grant>) {
    let mut state = crate::store::state_at(dirs);
    save_grants_to_state(&mut state, grants);
}

pub fn set_grant(dirs: Option<&rune::dirs::AppDirs>, id: &str, grant: Option<Grant>) {
    #[cfg(not(target_arch = "wasm32"))]
    let mut grants = match read_grants(dirs) {
        GrantsLoad::Ok(grants) => grants,
        GrantsLoad::Invalid => {
            tracing::warn!("refusing to overwrite unreadable or corrupt plugin grants");
            return;
        }
        GrantsLoad::Missing | GrantsLoad::Symlink => BTreeMap::new(),
    };
    #[cfg(target_arch = "wasm32")]
    let mut grants = load_grants(dirs);
    let changed = match grant {
        Some(grant) => {
            if reader_plugins::is_bundled(id) || !valid_grant_id(id) || !grant.is_well_formed() {
                return;
            }
            if grants.get(id) == Some(&grant) {
                false
            } else if grants.contains_key(id) || grants.len() < MAX_GRANTS {
                grants.insert(id.to_owned(), grant);
                true
            } else {
                false
            }
        }
        None => grants.remove(id).is_some(),
    };
    if changed {
        save_grants(dirs, &grants);
    }
}
