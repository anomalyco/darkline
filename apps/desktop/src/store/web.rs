//! Browser persistence backend:
//! - Small synchronous entries (`settings.toml` and `state.json`, plus non-document UI flags from
//!   the session) live in `localStorage` under versioned keys scoped to the app's pathname,
//!   matching the service worker's offline cache (`sw.js`: `reader-app:<scope.pathname>:`):
//!     - `reader-app:<scope>:settings:v1` — UTF-8 TOML, exact `settings.toml` format (`version = 1`)
//!     - `reader-app:<scope>:state:v1`    — UTF-8 JSON object of browser-local state
//! - Binary signature and stamp libraries (which may hold multi-megabyte PNG images beyond
//!   `localStorage`'s ~5 MiB quota) live in IndexedDB (`reader-app:<scope>:v1`, schema v1):
//!     - object store `signatures`: key = `<id>`, value = `{ json: Uint8Array, png: Uint8Array | null }`
//!     - object store `stamps`:     key = `stamps.json` | `<id>.png`, value = `Uint8Array`
//!
//!   Every mutation commits in one atomic `readwrite` transaction queued in FIFO order.
//! - On the first successful persistent write, `navigator.storage.persist()` is requested once so
//!   the browser protects both the offline PWA cache (#115) and the person's settings/libraries
//!   together under storage pressure (triggered on save, never passively on a read-only visit).
//! - Unavailable or full storage (blocked cookies/site data, quota exceeded) never crashes: values
//!   stay usable in memory for the current tab, and a dismissible notice says once that settings
//!   won't be kept.

use super::ConfigRead;
use crate::app::App;
use js_sys::{Array, Object, Reflect, Uint8Array};
use reader_i18n::t;
use reader_ops::edit::sign::{Ink, Signature};
use reader_ops::edit::stamps::{Library, Store as StampsStore};
use rune::dirs::AppDirs;
use rune::{El, Transition};
use rune_kit::{Kit, Toast};
use rune_theme_opencode::icons;
use serde::{Serialize, de::DeserializeOwned};
use serde_json::Value;
use std::collections::{BTreeMap, HashSet};
use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Mutex, OnceLock};
use wasm_bindgen::closure::Closure;
use wasm_bindgen::prelude::*;

/// Change stamp for browser settings: the raw TOML string stored under `settings:v1`.
pub type Stamp = String;

/// In the browser there is no text file for the person to open and repair, so a corrupt stored
/// entry is cleared and defaults apply without locking out future saves.
pub const CONFIG_KEEP_BROKEN: bool = false;

const MAX_SIG_JSON: usize = 4 << 20;
const MAX_STAMPS_JSON: usize = 16 << 20;
const MAX_PNG: usize = 8 << 20;
const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";

#[wasm_bindgen(inline_js = "
export function scopePath() {
  try {
    const base = globalThis.document?.baseURI || globalThis.location?.href;
    if (base) return new URL('./', base).pathname;
  } catch {}
  return '/';
}
function localStore() {
  const ls = globalThis.localStorage;
  if (!ls) throw new Error('localStorage unavailable');
  return ls;
}
export function lsGet(key) {
  return localStore().getItem(key);
}
export function lsSet(key, value) {
  localStore().setItem(key, value);
}
export function lsRemove(key) {
  try { localStore().removeItem(key); } catch {}
}
export function watchStorage(settingsKey, stateKey, onChange) {
  try {
    globalThis.addEventListener?.('storage', (event) => {
      const k = event?.key ?? null;
      if (k === null || k === settingsKey || k === stateKey) {
        onChange(k === null || k === settingsKey, k === null || k === stateKey);
      }
    });
  } catch {}
}
let persistAsked = false;
export function requestPersist() {
  if (persistAsked) return;
  persistAsked = true;
  try {
    const st = globalThis.navigator?.storage;
    if (!st || typeof st.persist !== 'function') return;
    const ask = () => Promise.resolve(st.persist()).catch(() => {});
    if (typeof st.persisted === 'function') {
      Promise.resolve(st.persisted()).then((yes) => { if (!yes) ask(); }).catch(() => {});
    } else {
      ask();
    }
  } catch {}
}
let dbPromise = null;
function openDb(name) {
  if (dbPromise) return dbPromise;
  dbPromise = new Promise((resolve, reject) => {
    let idb;
    try { idb = globalThis.indexedDB; } catch (e) { reject(e); return; }
    if (!idb) { reject(new Error('IndexedDB unavailable')); return; }
    let req;
    try { req = idb.open(name, 1); } catch (e) { reject(e); return; }
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains('signatures')) db.createObjectStore('signatures');
      if (!db.objectStoreNames.contains('stamps')) db.createObjectStore('stamps');
    };
    req.onblocked = () => reject(new Error('IndexedDB open blocked'));
    req.onsuccess = () => {
      const db = req.result;
      db.onversionchange = () => { db.close(); dbPromise = null; };
      resolve(db);
    };
    req.onerror = () => reject(req.error ?? new Error('IndexedDB open failed'));
  }).catch((e) => { dbPromise = null; throw e; });
  return dbPromise;
}
function readAllStore(tx, name) {
  return new Promise((resolve, reject) => {
    const out = [];
    const req = tx.objectStore(name).openCursor();
    req.onsuccess = () => {
      const cursor = req.result;
      if (cursor) {
        out.push([cursor.key, cursor.value]);
        cursor.continue();
      } else {
        resolve(out);
      }
    };
    req.onerror = () => reject(req.error ?? new Error('IndexedDB cursor failed'));
  });
}
export async function idbLoadAll(name) {
  const db = await openDb(name);
  const tx = db.transaction(['signatures', 'stamps'], 'readonly');
  const [signatures, stamps] = await Promise.all([
    readAllStore(tx, 'signatures'),
    readAllStore(tx, 'stamps'),
  ]);
  return { signatures, stamps };
}
let writeQueue = Promise.resolve();
export function idbCommit(name, storeName, puts, deletes) {
  const run = async () => {
    const db = await openDb(name);
    await new Promise((resolve, reject) => {
      const tx = db.transaction(storeName, 'readwrite');
      const store = tx.objectStore(storeName);
      tx.oncomplete = () => resolve();
      tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'));
      tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
      try {
        for (const [key, value] of puts) store.put(value, key);
        for (const key of deletes) store.delete(key);
      } catch (e) {
        try { tx.abort(); } catch {}
        reject(e);
      }
    });
  };
  const next = writeQueue.then(run, run);
  writeQueue = next.catch(() => {});
  return next;
}
")]
extern "C" {
    #[wasm_bindgen(js_name = scopePath)]
    fn scope_path() -> String;
    #[wasm_bindgen(catch, js_name = lsGet)]
    fn ls_get(key: &str) -> Result<Option<String>, JsValue>;
    #[wasm_bindgen(catch, js_name = lsSet)]
    fn ls_set(key: &str, value: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name = lsRemove)]
    fn ls_remove(key: &str);
    #[wasm_bindgen(js_name = watchStorage)]
    fn watch_storage(settings_key: &str, state_key: &str, on_change: &JsValue);
    #[wasm_bindgen(js_name = requestPersist)]
    fn request_persist();
    #[wasm_bindgen(catch, js_name = idbLoadAll)]
    async fn idb_load_all(name: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name = idbCommit)]
    async fn idb_commit(name: &str, store_name: &str, puts: &Array, deletes: &Array) -> Result<(), JsValue>;
}

struct Keys {
    settings: String,
    state: String,
    idb: String,
}

fn keys() -> &'static Keys {
    static KEYS: OnceLock<Keys> = OnceLock::new();
    KEYS.get_or_init(|| {
        let prefix = format!("reader-app:{}:", scope_path());
        Keys {
            settings: format!("{prefix}settings:v1"),
            state: format!("{prefix}state:v1"),
            idb: format!("{prefix}v1"),
        }
    })
}

fn js_error(e: JsValue) -> String {
    if let Some(s) = e.as_string() {
        return s;
    }
    let name = Reflect::get(&e, &JsValue::from_str("name")).ok().and_then(|v| v.as_string());
    let msg = Reflect::get(&e, &JsValue::from_str("message")).ok().and_then(|v| v.as_string());
    match (name, msg) {
        (Some(n), Some(m)) if !m.is_empty() => format!("{n}: {m}"),
        (Some(n), _) => n,
        (_, Some(m)) if !m.is_empty() => m,
        _ => format!("{e:?}"),
    }
}

// ---- One-time unavailability notice ----

static UNAVAILABLE: AtomicBool = AtomicBool::new(false);
static NOTICE_SHOWN: AtomicBool = AtomicBool::new(false);
static NOTICE_OPEN: AtomicBool = AtomicBool::new(false);
static FIRST_REASON: Mutex<Option<String>> = Mutex::new(None);
static LOGGED_BOOT_REASON: AtomicBool = AtomicBool::new(false);

fn mark_unavailable(why: impl Into<String>) {
    let why = why.into();
    UNAVAILABLE.store(true, Ordering::Release);
    if !NOTICE_SHOWN.swap(true, Ordering::AcqRel) {
        if let Ok(mut slot) = FIRST_REASON.lock() {
            *slot = Some(why.clone());
        }
        tracing::warn!("browser storage unavailable; settings won't be kept ({why})");
        NOTICE_OPEN.store(true, Ordering::Release);
        crate::boot::wake();
    }
}

pub fn unavailable() -> bool {
    UNAVAILABLE.load(Ordering::Acquire)
}

pub fn toast(_: &App, k: &Kit, window_w: Option<f32>) -> Option<El> {
    if !NOTICE_OPEN.load(Ordering::Acquire) {
        return None;
    }
    let toast = Toast::new("storage-unavailable", t::settings_storage_unavailable())
        .lead(rune::icon(&icons::WARNING, 16.0).color(k.c.danger.fg))
        .description(t::settings_storage_unavailable_about())
        .on_close(|_: &mut App| NOTICE_OPEN.store(false, Ordering::Release))
        .build(k)
        .transition(Transition::asymmetric(Transition::none(), Transition::opacity()));
    Some(match window_w.filter(|w| *w <= 600.0) {
        Some(w) => toast.w((w - 32.0).max(0.0)).pin(Some(16.0), None, None, Some(16.0)),
        None => toast.pin(None, None, Some(32.0), Some(48.0)),
    })
}

// ---- Settings (`localStorage["reader-app:<scope>:settings:v1"]`) ----

pub fn config_path() -> Option<PathBuf> {
    None
}

pub fn config_stamp() -> Option<Stamp> {
    ls_get(&keys().settings).ok().flatten()
}

pub fn config_read() -> ConfigRead {
    match ls_get(&keys().settings) {
        Ok(Some(text)) => ConfigRead::Ok(text),
        Ok(None) => ConfigRead::Missing,
        Err(e) => {
            let why = js_error(e);
            mark_unavailable(&why);
            ConfigRead::Err(why)
        }
    }
}

pub fn config_save(text: &str) -> Option<Stamp> {
    match ls_set(&keys().settings, text) {
        Ok(()) => {
            request_persist();
            Some(text.to_owned())
        }
        Err(e) => {
            mark_unavailable(js_error(e));
            // Keep the stored entry's current stamp so focus-time reload doesn't overwrite the
            // in-memory setting unless another tab actually changed storage.
            config_stamp()
        }
    }
}

pub fn config_import(text: &str) -> Result<Option<Stamp>, String> {
    Ok(config_save(text))
}

pub fn config_clear_corrupt() {
    ls_remove(&keys().settings);
}

// ---- Saved tools (`localStorage["reader-app:<scope>:tool_palette:v1"]`) ----

fn tool_palette_key() -> String {
    format!("reader-app:{}:tool_palette:v1", scope_path())
}

pub fn tool_palette_read(_dirs: Option<&AppDirs>) -> Option<String> {
    ls_get(&tool_palette_key()).ok().flatten()
}

pub fn tool_palette_save(_dirs: Option<&AppDirs>, json: &str) {
    match ls_set(&tool_palette_key(), json) {
        Ok(()) => request_persist(),
        Err(e) => mark_unavailable(js_error(e)),
    }
}

// ---- Browser-local state (`localStorage["reader-app:<scope>:state:v1"]`) ----

static STATE_MEM: Mutex<Option<BTreeMap<String, Value>>> = Mutex::new(None);
/// Once a state write fails (quota / blocked storage), serve reads from `STATE_MEM` so changes
/// made during this visit stay visible instead of reverting to the stale stored copy.
static STATE_FALLBACK: AtomicBool = AtomicBool::new(false);

fn load_state_map() -> BTreeMap<String, Value> {
    if STATE_FALLBACK.load(Ordering::Acquire) {
        return STATE_MEM.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
    }
    let map = match ls_get(&keys().state) {
        Ok(Some(text)) => match serde_json::from_str::<BTreeMap<String, Value>>(&text) {
            Ok(m) => m,
            Err(why) => {
                tracing::warn!("stored browser state is corrupt, resetting to defaults: {why}");
                ls_remove(&keys().state);
                BTreeMap::new()
            }
        },
        Ok(None) => BTreeMap::new(),
        Err(e) => {
            mark_unavailable(js_error(e));
            STATE_FALLBACK.store(true, Ordering::Release);
            return STATE_MEM.lock().unwrap_or_else(|e| e.into_inner()).clone().unwrap_or_default();
        }
    };
    *STATE_MEM.lock().unwrap_or_else(|e| e.into_inner()) = Some(map.clone());
    map
}

pub struct State(BTreeMap<String, Value>);

pub fn state() -> State {
    State(load_state_map())
}

pub fn state_at(_: Option<&AppDirs>) -> State {
    state()
}

impl State {
    pub fn get<T: DeserializeOwned>(&self, key: &str) -> Option<T> {
        serde_json::from_value(self.0.get(key)?.clone()).ok()
    }

    pub fn set<T: Serialize + ?Sized>(&mut self, key: &str, value: &T) -> Result<(), String> {
        let val = serde_json::to_value(value).map_err(|e| e.to_string())?;
        self.0.insert(key.to_owned(), val);
        *STATE_MEM.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.0.clone());
        let json = serde_json::to_string(&self.0).map_err(|e| e.to_string())?;
        match ls_set(&keys().state, &json) {
            Ok(()) => {
                STATE_FALLBACK.store(false, Ordering::Release);
                // A passive visit must not ask the browser for persistent storage permission.
                if key != crate::whats_new::LAST_SEEN {
                    request_persist();
                }
            }
            Err(e) => {
                STATE_FALLBACK.store(true, Ordering::Release);
                mark_unavailable(js_error(e));
            }
        }
        Ok(())
    }

    pub fn remove(&mut self, key: &str) -> Result<(), String> {
        if self.0.remove(key).is_none() {
            return Ok(());
        }
        *STATE_MEM.lock().unwrap_or_else(|e| e.into_inner()) = Some(self.0.clone());
        let json = serde_json::to_string(&self.0).map_err(|e| e.to_string())?;
        match ls_set(&keys().state, &json) {
            Ok(()) => STATE_FALLBACK.store(false, Ordering::Release),
            Err(e) => {
                STATE_FALLBACK.store(true, Ordering::Release);
                mark_unavailable(js_error(e));
            }
        }
        Ok(())
    }
}

// ---- IndexedDB-backed binary stores (`signatures` and `stamps`) ----

#[derive(Default)]
struct Blobs {
    signatures: BTreeMap<String, Signature>,
    /// Signature ids written or removed locally before the initial IndexedDB load finished.
    sig_dirty: HashSet<String>,
    stamps: BTreeMap<String, Vec<u8>>,
    /// Stamp file names written or removed locally before the initial IndexedDB load finished.
    stamp_dirty: HashSet<String>,
    loaded: bool,
}

static BLOBS: Mutex<Option<Blobs>> = Mutex::new(None);
static BLOBS_GEN: AtomicU64 = AtomicU64::new(0);
static BLOBS_READY: AtomicBool = AtomicBool::new(false);
static IN_FLIGHT: AtomicUsize = AtomicUsize::new(0);
static CONFIG_CHANGED: AtomicBool = AtomicBool::new(false);
static STARTED: AtomicBool = AtomicBool::new(false);

fn with_blobs<R>(f: impl FnOnce(&mut Blobs) -> R) -> R {
    let mut guard = BLOBS.lock().unwrap_or_else(|e| e.into_inner());
    f(guard.get_or_insert_with(Blobs::default))
}

fn valid_sig_id(id: &str) -> bool {
    !id.is_empty() && id.len() <= 64 && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_')
}

fn to_bytes(v: &JsValue, max: usize) -> Option<Vec<u8>> {
    let arr = if v.is_instance_of::<Uint8Array>() {
        Uint8Array::from(v.clone())
    } else if v.is_instance_of::<js_sys::ArrayBuffer>() {
        Uint8Array::new(v)
    } else {
        return None;
    };
    let len = arr.byte_length() as usize;
    if len > max {
        return None;
    }
    Some(arr.to_vec())
}

fn queue_commit(store_name: &'static str, puts: Array, deletes: Array) {
    let db_name = keys().idb.clone();
    IN_FLIGHT.fetch_add(1, Ordering::AcqRel);
    wasm_bindgen_futures::spawn_local(async move {
        match idb_commit(&db_name, store_name, &puts, &deletes).await {
            Ok(()) => request_persist(),
            Err(e) => mark_unavailable(js_error(e)),
        }
        if IN_FLIGHT.fetch_sub(1, Ordering::AcqRel) == 1 {
            crate::boot::wake();
        }
    });
}

pub fn signatures_load(_: Option<&AppDirs>) -> Vec<(String, Signature)> {
    with_blobs(|b| b.signatures.iter().map(|(id, sig)| (id.clone(), sig.clone())).collect())
}

pub fn signature_save(_: Option<&AppDirs>, id: &str, sig: &Signature) -> std::io::Result<()> {
    let json = serde_json::to_vec(sig).map_err(std::io::Error::other)?;
    let record = Object::new();
    let _ = Reflect::set(&record, &JsValue::from_str("json"), &Uint8Array::from(json.as_slice()));
    let png_val = match &sig.ink {
        Ink::Image { png } => Uint8Array::from(png.as_slice()).into(),
        _ => JsValue::NULL,
    };
    let _ = Reflect::set(&record, &JsValue::from_str("png"), &png_val);

    with_blobs(|b| {
        b.signatures.insert(id.to_owned(), sig.clone());
        if !b.loaded {
            b.sig_dirty.insert(id.to_owned());
        }
    });

    let pair = Array::of2(&JsValue::from_str(id), &record);
    let puts = Array::of1(&pair);
    queue_commit("signatures", puts, Array::new());
    Ok(())
}

pub fn signature_remove(_: Option<&AppDirs>, id: &str) {
    with_blobs(|b| {
        b.signatures.remove(id);
        if !b.loaded {
            b.sig_dirty.insert(id.to_owned());
        }
    });
    let deletes = Array::of1(&JsValue::from_str(id));
    queue_commit("signatures", Array::new(), deletes);
}

struct WebStampsStore;

impl StampsStore for WebStampsStore {
    fn read(&self, name: &str) -> Option<Vec<u8>> {
        with_blobs(|b| b.stamps.get(name).cloned())
    }

    fn commit(&self, writes: &[(&str, &[u8])], remove: &[&str]) -> reader_core::Result<()> {
        let puts = Array::new();
        for (name, bytes) in writes {
            let pair = Array::of2(&JsValue::from_str(name), &Uint8Array::from(*bytes));
            puts.push(&pair);
        }
        let deletes = Array::new();
        for name in remove {
            deletes.push(&JsValue::from_str(name));
        }

        with_blobs(|b| {
            for (name, bytes) in writes {
                b.stamps.insert((*name).to_owned(), bytes.to_vec());
                if !b.loaded {
                    b.stamp_dirty.insert((*name).to_owned());
                }
            }
            for name in remove {
                b.stamps.remove(*name);
                if !b.loaded {
                    b.stamp_dirty.insert((*name).to_owned());
                }
            }
        });

        queue_commit("stamps", puts, deletes);
        Ok(())
    }
}

pub fn stamps_open(_: Option<&AppDirs>) -> Option<Library> {
    Some(Library::open_with(Box::new(WebStampsStore)))
}

// ---- Startup, cross-tab sync & Update now flush ----

pub fn start() {
    if UNAVAILABLE.load(Ordering::Acquire)
        && !LOGGED_BOOT_REASON.swap(true, Ordering::AcqRel)
        && let Some(why) = FIRST_REASON.lock().ok().and_then(|g| g.clone())
    {
        tracing::warn!("browser storage unavailable at startup; settings won't be kept ({why})");
    }
    if STARTED.swap(true, Ordering::AcqRel) {
        return;
    }
    let k = keys();
    let cb = Closure::<dyn Fn(bool, bool)>::new(|settings_changed: bool, state_changed: bool| {
        if settings_changed {
            CONFIG_CHANGED.store(true, Ordering::Release);
            crate::boot::wake();
        }
        if state_changed {
            STATE_FALLBACK.store(false, Ordering::Release);
        }
    });
    watch_storage(&k.settings, &k.state, cb.as_ref());
    cb.forget();

    let db_name = k.idb.clone();
    wasm_bindgen_futures::spawn_local(async move {
        match idb_load_all(&db_name).await {
            Ok(all) => {
                let mut sigs = Vec::new();
                if let Ok(list) = Reflect::get(&all, &JsValue::from_str("signatures"))
                    && let Ok(arr) = list.dyn_into::<Array>()
                {
                    for entry in arr.iter() {
                        let Ok(pair) = entry.dyn_into::<Array>() else { continue };
                        let Some(id) = pair.get(0).as_string().filter(|id| valid_sig_id(id)) else {
                            tracing::warn!("skipping corrupt signature key in IndexedDB");
                            continue;
                        };
                        let val = pair.get(1);
                        let parsed = (|| -> Option<Signature> {
                            let json = to_bytes(&Reflect::get(&val, &JsValue::from_str("json")).ok()?, MAX_SIG_JSON)?;
                            let mut sig: Signature = serde_json::from_slice(&json).ok()?;
                            if let Ink::Image { png } = &mut sig.ink {
                                let bytes = to_bytes(&Reflect::get(&val, &JsValue::from_str("png")).ok()?, MAX_PNG)?;
                                if !bytes.starts_with(PNG_MAGIC) {
                                    return None;
                                }
                                *png = bytes;
                            }
                            Some(sig)
                        })();
                        match parsed {
                            Some(sig) => sigs.push((id, sig)),
                            None => tracing::warn!("skipping corrupt signature {id} in IndexedDB"),
                        }
                    }
                }
                let mut stamps = Vec::new();
                if let Ok(list) = Reflect::get(&all, &JsValue::from_str("stamps"))
                    && let Ok(arr) = list.dyn_into::<Array>()
                {
                    for entry in arr.iter() {
                        let Ok(pair) = entry.dyn_into::<Array>() else { continue };
                        let Some(name) = pair.get(0).as_string() else { continue };
                        let limit = if name == "stamps.json" { MAX_STAMPS_JSON } else { MAX_PNG };
                        if let Some(bytes) = to_bytes(&pair.get(1), limit) {
                            stamps.push((name, bytes));
                        } else {
                            tracing::warn!("skipping corrupt stamp blob {name} in IndexedDB");
                        }
                    }
                }
                let any = with_blobs(|b| {
                    let mut changed = false;
                    for (id, sig) in sigs {
                        if !b.sig_dirty.contains(&id) {
                            b.signatures.insert(id, sig);
                            changed = true;
                        }
                    }
                    for (name, bytes) in stamps {
                        if !b.stamp_dirty.contains(&name) {
                            b.stamps.insert(name, bytes);
                            changed = true;
                        }
                    }
                    b.sig_dirty.clear();
                    b.stamp_dirty.clear();
                    b.loaded = true;
                    changed
                });
                if any {
                    BLOBS_GEN.fetch_add(1, Ordering::AcqRel);
                    BLOBS_READY.store(true, Ordering::Release);
                    crate::boot::wake();
                }
            }
            Err(e) => {
                // Only log on preload; if IndexedDB is blocked, a write to signatures or stamps
                // triggers the one-time notice without bothering people who only change settings.
                tracing::warn!("can't read IndexedDB libraries ({})", js_error(e));
                with_blobs(|b| b.loaded = true);
            }
        }
    });
}

pub fn take_config_changed() -> bool {
    CONFIG_CHANGED.swap(false, Ordering::AcqRel)
}

pub fn take_blobs_ready() -> bool {
    BLOBS_READY.swap(false, Ordering::AcqRel)
}

pub fn blobs_generation() -> u64 {
    BLOBS_GEN.load(Ordering::Acquire)
}

/// Whether an IndexedDB write transaction is still committing (`Update now` waits before reloading).
pub fn writing() -> bool {
    IN_FLIGHT.load(Ordering::Acquire) > 0
}