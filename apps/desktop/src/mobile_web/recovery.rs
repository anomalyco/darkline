//! Reload recovery for the touch surface: unsaved edits go to a per-document IndexedDB record
//! after a quiet period, with the document's base bytes kept once. A reload reopens every dirty
//! document with its edits; saving or discarding deletes its record. sessionStorage names the
//! browser tab, so parallel tabs never overwrite or clear each other's changes. Records written
//! by earlier builds under the tab's own key are still read and updated in place.

use crate::{boot, pwa};
use reader_mobile_view::MobileView;
use rune::Tx;
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::time::Duration;
use wasm_bindgen::prelude::*;

/// Delay after the last edit, and the longest a stream of edits waits (the desktop journal's).
const QUIET: f64 = 1.;
const MOST: f64 = 5.;

#[wasm_bindgen(inline_js = r#"
const mobileRecoveryScope = (() => {
  try { return new URL('./', globalThis.document?.baseURI || globalThis.location?.href || '/').pathname; } catch { return '/'; }
})();
const mobileRecoveryFallbackTab = 't' + Math.random().toString(16).slice(2) + Date.now().toString(16);
let mobileRecoveryTabId = null;
function mobileRecoveryTab() {
  if (mobileRecoveryTabId) return mobileRecoveryTabId;
  try {
    const storage = globalThis.sessionStorage;
    const key = 'reader-mobile-recovery-tab';
    let id = storage.getItem(key);
    if (!id || !/^[a-f0-9]{16,}$/.test(id)) {
      try {
        id = globalThis.crypto?.randomUUID?.().replace(/-/g, '');
      } catch {}
      if (!id) id = 't' + Math.random().toString(16).slice(2) + Date.now().toString(16);
      storage.setItem(key, id);
    }
    mobileRecoveryTabId = id;
  } catch {
    mobileRecoveryTabId = mobileRecoveryFallbackTab;
  }
  return mobileRecoveryTabId;
}
export function mobileRecoveryNewId() {
  try {
    const id = globalThis.crypto?.randomUUID?.();
    if (id) return id.replace(/-/g, '');
  } catch {}
  return 'r' + Math.random().toString(16).slice(2) + Date.now().toString(16);
}
function mobileRecoveryKeys(tab, id) {
  return id ? [tab + ':' + id + ':base', tab + ':' + id + ':journal'] : [tab + ':base', tab + ':journal'];
}
let mobileRecoveryDbPromise = null, mobileRecoveryDbName = null;
function mobileRecoveryDb() {
  const name = 'reader-mobile-recovery:' + mobileRecoveryScope + ':v1';
  if (mobileRecoveryDbPromise && mobileRecoveryDbName === name) return mobileRecoveryDbPromise;
  mobileRecoveryDbName = name;
  mobileRecoveryDbPromise = new Promise((resolve, reject) => {
    let idb;
    try { idb = globalThis.indexedDB; } catch (e) { reject(e); return; }
    if (!idb) { reject(new Error('IndexedDB unavailable')); return; }
    let req;
    try { req = idb.open(name, 1); } catch (e) { reject(e); return; }
    req.onupgradeneeded = () => {
      const db = req.result;
      if (!db.objectStoreNames.contains('recovery')) db.createObjectStore('recovery');
    };
    req.onblocked = () => reject(new Error('IndexedDB open blocked'));
    req.onsuccess = () => {
      const db = req.result;
      db.onversionchange = () => { db.close(); mobileRecoveryDbPromise = null; mobileRecoveryDbName = null; };
      resolve(db);
    };
    req.onerror = () => reject(req.error ?? new Error('IndexedDB open failed'));
  }).catch((e) => { mobileRecoveryDbPromise = null; mobileRecoveryDbName = null; throw e; });
  return mobileRecoveryDbPromise;
}
let mobileRecoveryQueue = Promise.resolve();
function mobileRecoveryRun(job) {
  const next = mobileRecoveryQueue.then(job, job);
  mobileRecoveryQueue = next.catch(() => {});
  return next;
}
export function mobileRecoveryLoad() {
  return mobileRecoveryRun(async () => {
    const db = await mobileRecoveryDb();
    const tab = mobileRecoveryTab();
    const prefix = tab + ':';
    return await new Promise((resolve, reject) => {
      const tx = db.transaction('recovery', 'readonly');
      const store = tx.objectStore('recovery');
      const records = new Map();
      const cursor = store.openCursor();
      cursor.onerror = () => reject(cursor.error ?? new Error('IndexedDB cursor failed'));
      cursor.onsuccess = () => {
        const c = cursor.result;
        if (!c) return;
        const key = String(c.key);
        if (key.startsWith(prefix)) {
          const rest = key.slice(prefix.length);
          let id = null;
          if (rest === 'base' || rest === 'journal') id = '';
          else {
            const m = /^([^:]+):(base|journal)$/.exec(rest);
            if (m) id = m[1];
          }
          if (id !== null) {
            const part = rest.endsWith(':base') || rest === 'base' ? 'base' : 'journal';
            const rec = records.get(id) ?? {};
            rec[part] = c.value;
            records.set(id, rec);
          }
        }
        c.continue();
      };
      tx.oncomplete = () => {
        const out = [];
        for (const [id, rec] of records) {
          const base = rec.base, journal = rec.journal;
          if (base && journal && base.name === journal.name && base.name && base.bytes?.byteLength > 0 && journal.bytes?.byteLength > 0)
            out.push([id, base.name, new Uint8Array(base.bytes), new Uint8Array(journal.bytes)]);
        }
        resolve(out);
      };
      tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'));
      tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
    });
  });
}
const mobileRecoveryMaxTabs = 8;
const mobileRecoveryMaxBytes = 64 << 20;
export function mobileRecoverySave(id, name, base, journal) {
  return mobileRecoveryRun(async () => {
    const db = await mobileRecoveryDb();
    const tab = mobileRecoveryTab();
    const [baseKey, journalKey] = mobileRecoveryKeys(tab, id);
    const now = Date.now();
    await new Promise((resolve, reject) => {
      const tx = db.transaction('recovery', 'readwrite');
      const store = tx.objectStore('recovery');
      tx.oncomplete = () => resolve();
      tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'));
      tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
      try {
        if (base.byteLength > 0) store.put({ name, bytes: base, at: now }, baseKey);
        store.put({ name, bytes: journal, at: now }, journalKey);
        const entries = [];
        const cursor = store.openCursor();
        cursor.onerror = () => reject(cursor.error ?? new Error('IndexedDB cursor failed'));
        cursor.onsuccess = () => {
          const c = cursor.result;
          if (c) {
            entries.push([String(c.key), c.value]);
            c.continue();
            return;
          }
          const groups = new Map();
          for (const [key, value] of entries) {
            const gid = key.replace(/:(base|journal)$/, '');
            const g = groups.get(gid) ?? { at: 0, bytes: 0 };
            g.at = Math.max(g.at, value.at || 0);
            g.bytes += value.bytes?.byteLength || 0;
            groups.set(gid, g);
          }
          const old = [...groups.entries()]
            .filter(([gid]) => gid !== tab && !gid.startsWith(tab + ':'))
            .sort((a, b) => a[1].at - b[1].at);
          let count = groups.size;
          let total = [...groups.values()].reduce((n, g) => n + g.bytes, 0);
          while (old.length && (count > mobileRecoveryMaxTabs || total > mobileRecoveryMaxBytes)) {
            const [gid, g] = old.shift();
            store.delete(gid + ':base');
            store.delete(gid + ':journal');
            count--;
            total -= g.bytes;
          }
        };
      } catch (e) { try { tx.abort(); } catch {} reject(e); }
    });
  });
}
export function mobileRecoveryClear(id) {
  return mobileRecoveryRun(async () => {
    const db = await mobileRecoveryDb();
    const tab = mobileRecoveryTab();
    const [baseKey, journalKey] = mobileRecoveryKeys(tab, id);
    await new Promise((resolve, reject) => {
      const tx = db.transaction('recovery', 'readwrite');
      const store = tx.objectStore('recovery');
      tx.oncomplete = () => resolve();
      tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'));
      tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
      try { store.delete(baseKey); store.delete(journalKey); } catch (e) { try { tx.abort(); } catch {} reject(e); }
    });
  });
}
"#)]
extern "C" {
    #[wasm_bindgen(catch, js_name=mobileRecoveryLoad)]
    async fn load() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name=mobileRecoverySave)]
    async fn save(id: &str, name: &str, base: js_sys::Uint8Array, journal: js_sys::Uint8Array) -> Result<(), JsValue>;
    #[wasm_bindgen(catch, js_name=mobileRecoveryClear)]
    async fn clear(id: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(js_name=mobileRecoveryNewId)]
    fn new_id() -> String;
}

type Found = (String, String, Vec<u8>, Vec<u8>);

fn reason(e: &JsValue) -> String {
    pwa::string(e, "message").unwrap_or_else(|| "storage unavailable".into())
}

fn clear_record(record: String) {
    wasm_bindgen_futures::spawn_local(async move {
        if let Err(e) = clear(&record).await {
            tracing::warn!("can't clear recovery changes: {}", reason(&e));
        }
    });
}

fn save_record(record: String, name: String, base: Vec<u8>, journal: Vec<u8>) {
    wasm_bindgen_futures::spawn_local(async move {
        let base = js_sys::Uint8Array::from(base.as_slice());
        let journal = js_sys::Uint8Array::from(journal.as_slice());
        if let Err(e) = save(&record, &name, base, journal).await {
            tracing::warn!("can't keep changes for recovery: {}", reason(&e));
        }
    });
}

struct Entry {
    record: String,
    stored: bool,
    base_saved: bool,
    last_mark: Option<u64>,
    last_dirty: bool,
    due: Option<f64>,
    first: Option<f64>,
}

impl Entry {
    fn new(record: String) -> Self {
        Self { record, stored: false, base_saved: false, last_mark: None, last_dirty: false, due: None, first: None }
    }

    fn recovered(record: String, mark: u64, dirty: bool) -> Self {
        Self { record, stored: true, base_saved: true, last_mark: Some(mark), last_dirty: dirty, due: None, first: None }
    }

    fn reset(&mut self) {
        self.stored = false;
        self.base_saved = false;
        self.due = None;
        self.first = None;
    }
}

pub struct Recovery {
    started: bool,
    ready: bool,
    arrived: Rc<RefCell<Option<Vec<Found>>>>,
    docs: HashMap<u64, Entry>,
}

impl Default for Recovery {
    fn default() -> Self {
        Self::new()
    }
}

impl Recovery {
    pub fn new() -> Self {
        Self {
            started: false,
            ready: false,
            arrived: Default::default(),
            docs: HashMap::new(),
        }
    }

    fn start(&mut self) {
        self.started = true;
        let arrived = self.arrived.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let found = match load().await {
                Ok(v) if js_sys::Array::is_array(&v) => {
                    let all = js_sys::Array::from(&v);
                    let mut records = Vec::new();
                    for item in all.iter() {
                        if !js_sys::Array::is_array(&item) {
                            continue;
                        }
                        let a = js_sys::Array::from(&item);
                        if a.length() < 4 {
                            continue;
                        }
                        let id = a.get(0).as_string().unwrap_or_default();
                        let name = a.get(1).as_string().unwrap_or_default();
                        let base = js_sys::Uint8Array::new(&a.get(2)).to_vec();
                        let journal = js_sys::Uint8Array::new(&a.get(3)).to_vec();
                        if !name.is_empty() && !base.is_empty() && !journal.is_empty() {
                            records.push((id, name, base, journal));
                        }
                    }
                    records
                }
                Ok(_) => Vec::new(),
                Err(e) => {
                    tracing::warn!("can't read recovery changes: {}", reason(&e));
                    Vec::new()
                }
            };
            *arrived.borrow_mut() = Some(found);
            boot::wake();
        });
    }

    fn apply(&mut self, s: &mut MobileView, found: Vec<Found>) -> bool {
        self.ready = true;
        let mut changed = false;
        let mut error = None;
        // Multiple journals prove this was a multi-document window even if the user
        // reloaded in portrait before the first landscape layout was measured.
        if found.len() > 1 || (!found.is_empty() && s.document().is_some()) {
            s.set_tablet_hint(true);
        }
        for (record, name, base, journal) in found {
            match s.recover(&name, base, &journal) {
                Ok(()) => {
                    let key = s.document_key();
                    let mark = s.revision();
                    let dirty = s.dirty();
                    self.docs.insert(key, Entry::recovered(record, mark, dirty));
                    changed = true;
                }
                Err(e) => {
                    clear_record(record);
                    error = Some(reader_i18n::t::recovery_cant(&name, &e));
                    changed = true;
                }
            }
        }
        if let Some(e) = error {
            s.report(e);
        }
        changed
    }

    /// Load once, reopen recovered work, then keep unsaved edits for a reload after a quiet period
    /// (and delete each record as soon as its document becomes clean or closes). Returns whether
    /// the view changed (a recovered document or error was shown).
    pub fn poll(&mut self, s: &mut MobileView, now: f64, tx: &mut Tx) -> bool {
        if !self.started {
            self.start();
        }
        let mut changed = false;
        let arrived = self.arrived.borrow_mut().take();
        if let Some(found) = arrived {
            changed = self.apply(s, found);
        }
        if !self.ready {
            return changed;
        }
        let docs = s.recovery_documents();
        let live: HashSet<u64> = docs.iter().map(|doc| doc.0).collect();
        let gone: Vec<u64> = self.docs.keys().copied().filter(|key| !live.contains(key)).collect();
        for key in gone {
            if let Some(entry) = self.docs.remove(&key)
                && (entry.stored || entry.base_saved)
            {
                clear_record(entry.record);
            }
        }
        let mut wake: Option<f64> = None;
        for (key, mark, dirty) in docs {
            if !dirty {
                if let Some(entry) = self.docs.remove(&key)
                    && (entry.last_dirty || entry.stored || entry.base_saved)
                {
                    clear_record(entry.record);
                }
                continue;
            }
            let entry = self.docs.entry(key).or_insert_with(|| Entry::new(new_id()));
            if entry.last_mark != Some(mark) || !entry.last_dirty {
                if !entry.last_dirty || entry.first.is_none() {
                    entry.first = Some(now);
                }
                let earliest = entry.first.unwrap_or(now) + MOST;
                entry.due = Some((now + QUIET).min(earliest));
                entry.last_mark = Some(mark);
                entry.last_dirty = true;
            }
            let Some(due) = entry.due else { continue };
            if now < due {
                wake = Some(wake.map_or(due, |earlier| earlier.min(due)));
                continue;
            }
            entry.due = None;
            entry.first = None;
            if let Some((name, journal)) = s.recovery_journal_for(key) {
                let base = if entry.base_saved {
                    Vec::new()
                } else {
                    match s.recovery_base_for(key) {
                        Some(base) => base,
                        None => {
                            if entry.stored || entry.base_saved {
                                clear_record(entry.record.clone());
                            }
                            entry.reset();
                            continue;
                        }
                    }
                };
                save_record(entry.record.clone(), name, base, journal);
                entry.base_saved = true;
                entry.stored = true;
            } else if entry.stored || entry.base_saved {
                clear_record(entry.record.clone());
                entry.reset();
            }
        }
        if let Some(due) = wake {
            tx.wake_after(Duration::from_millis((((due - now) * 1000.).ceil().max(16.)) as u64));
        }
        changed
    }
}
