//! Durable plugin imports and scoped storage only: never grants, enabled flags or faults.
//! Native writes `plugins.json` on one detached thread; the browser uses IndexedDB futures.
//! One single-slot handoff, no locks or joins: the host saves only while `!busy()`.

use reader_plugins::{
    Capability, MAX_ASSETS_BYTES, MAX_PACKAGE_BYTES, MAX_STORAGE_BYTES, Package, Storage, validate_storage,
};
use serde::{Deserialize, Serialize};
use std::sync::mpsc::{self, Receiver, TryRecvError};

type Loaded = Result<Vec<(Package, Storage)>, ()>;
const VERSION: u32 = 1;
// Eight private imports plus the bundled reducers with nonempty settings.
const MAX_PACKAGES: usize = 16;
// Package assets are byte maps in JSON, so each raw byte can take five characters
// (a three-digit number and a separator) in the serialized store.
const MAX_FILE_BYTES: usize =
    MAX_PACKAGES * ((MAX_PACKAGE_BYTES + MAX_ASSETS_BYTES) * 5 + MAX_STORAGE_BYTES * 5 + 1024) + 1024;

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
        if cfg!(feature = "mas") && !reader_plugins::is_bundled(package.manifest.id.as_str()) {
            continue;
        }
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
    let saved: Saved = serde_json::from_slice(bytes).ok()?;
    let mut items: Vec<(Package, Storage)> = Vec::new();
    if bytes.len() > MAX_FILE_BYTES || saved.version != VERSION || saved.plugins.len() > MAX_PACKAGES {
        return None;
    }
    for Record { package, storage } in saved.plugins {
        if cfg!(feature = "mas") && !reader_plugins::is_bundled(package.manifest.id.as_str()) {
            continue;
        }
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
}

#[cfg(not(target_arch = "wasm32"))]
struct Job(Vec<Record>, mpsc::Sender<()>);

#[cfg(not(target_arch = "wasm32"))]
mod native {
    use super::*;
    use std::io::Read;
    use std::path::Path;

    fn load(path: &Path) -> Loaded {
        match std::fs::symlink_metadata(path) {
            Ok(meta) if meta.is_file() && meta.len() <= MAX_FILE_BYTES as u64 => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
            _ => return Err(()),
        }
        let mut bytes = Vec::new();
        let file = std::fs::File::open(path).map_err(|_| ())?;
        if file.take(MAX_FILE_BYTES as u64 + 1).read_to_end(&mut bytes).is_err() || bytes.len() > MAX_FILE_BYTES {
            return Err(());
        }
        parse_saved(&bytes).ok_or(())
    }

    impl Store {
        pub fn start(&mut self, dirs: Option<rune::dirs::AppDirs>) {
            let path = dirs.map(|dirs| dirs.data().join("plugins.json"));
            let (tx, rx) = mpsc::channel();
            self.load_rx = Some(rx);
            let (job_tx, job_rx) = mpsc::sync_channel::<Job>(1);
            let _ = std::thread::Builder::new().name("plugin-store".into()).spawn(move || {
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
            self.jobs = Some(job_tx);
        }

        pub fn save(&mut self, items: Vec<(Package, Storage)>) {
            let Some(jobs) = &self.jobs else { return };
            let (tx, rx) = mpsc::channel();
            if jobs.try_send(Job(prepare(items), tx)).is_ok() {
                self.save_rx = Some(rx);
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

        pub fn save(&mut self, items: Vec<(Package, Storage)>) {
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
        }
    }
}
