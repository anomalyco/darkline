//! Reload recovery for the touch surface: unsaved edits go to a per-tab IndexedDB record after a
//! quiet period, with the document's base bytes kept once. A reload reopens the document with its
//! edits; saving or discarding deletes the record. sessionStorage names the tab, so parallel tabs
//! never overwrite or clear each other's changes.

use crate::{boot, pwa};
use reader_mobile_view::MobileView;
use rune::Tx;
use std::cell::RefCell;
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
    return await new Promise((resolve, reject) => {
      const tx = db.transaction('recovery', 'readonly');
      const store = tx.objectStore('recovery');
      const baseReq = store.get(tab + ':base');
      const journalReq = store.get(tab + ':journal');
      tx.oncomplete = () => {
        const base = baseReq.result, journal = journalReq.result;
        if (!base || !journal || base.name !== journal.name || !(base.bytes?.byteLength > 0) || !(journal.bytes?.byteLength > 0)) resolve(null);
        else resolve([base.name, new Uint8Array(base.bytes), new Uint8Array(journal.bytes)]);
      };
      tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'));
      tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
    });
  });
}
const mobileRecoveryMaxTabs = 8;
const mobileRecoveryMaxBytes = 64 << 20;
export function mobileRecoverySave(name, base, journal) {
  return mobileRecoveryRun(async () => {
    const db = await mobileRecoveryDb();
    const tab = mobileRecoveryTab();
    const now = Date.now();
    await new Promise((resolve, reject) => {
      const tx = db.transaction('recovery', 'readwrite');
      const store = tx.objectStore('recovery');
      tx.oncomplete = () => resolve();
      tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'));
      tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
      try {
        if (base.byteLength > 0) store.put({ name, bytes: base, at: now }, tab + ':base');
        store.put({ name, bytes: journal, at: now }, tab + ':journal');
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
            const id = key.replace(/:(base|journal)$/, '');
            const g = groups.get(id) ?? { at: 0, bytes: 0 };
            g.at = Math.max(g.at, value.at || 0);
            g.bytes += value.bytes?.byteLength || 0;
            groups.set(id, g);
          }
          const old = [...groups.entries()].filter(([id]) => id !== tab).sort((a, b) => a[1].at - b[1].at);
          let count = groups.size;
          let total = [...groups.values()].reduce((n, g) => n + g.bytes, 0);
          while (old.length && (count > mobileRecoveryMaxTabs || total > mobileRecoveryMaxBytes)) {
            const [id, g] = old.shift();
            store.delete(id + ':base');
            store.delete(id + ':journal');
            count--;
            total -= g.bytes;
          }
        };
      } catch (e) { try { tx.abort(); } catch {} reject(e); }
    });
  });
}
export function mobileRecoveryClear() {
  return mobileRecoveryRun(async () => {
    const db = await mobileRecoveryDb();
    const tab = mobileRecoveryTab();
    await new Promise((resolve, reject) => {
      const tx = db.transaction('recovery', 'readwrite');
      const store = tx.objectStore('recovery');
      tx.oncomplete = () => resolve();
      tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted'));
      tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
      try { store.delete(tab + ':base'); store.delete(tab + ':journal'); } catch (e) { try { tx.abort(); } catch {} reject(e); }
    });
  });
}
"#)]
extern "C" {
    #[wasm_bindgen(catch, js_name=mobileRecoveryLoad)]
    async fn load() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name=mobileRecoverySave)]
    async fn save(name: &str, base: js_sys::Uint8Array, journal: js_sys::Uint8Array) -> Result<(), JsValue>;
    #[wasm_bindgen(catch, js_name=mobileRecoveryClear)]
    async fn clear() -> Result<(), JsValue>;
}

type Found = (String, Vec<u8>, Vec<u8>);

fn reason(e: &JsValue) -> String {
    pwa::string(e, "message").unwrap_or_else(|| "storage unavailable".into())
}

fn clear_record() {
    wasm_bindgen_futures::spawn_local(async move {
        if let Err(e) = clear().await {
            tracing::warn!("can't clear recovery changes: {}", reason(&e));
        }
    });
}

fn save_record(name: String, base: Vec<u8>, journal: Vec<u8>) {
    wasm_bindgen_futures::spawn_local(async move {
        let base = js_sys::Uint8Array::from(base.as_slice());
        let journal = js_sys::Uint8Array::from(journal.as_slice());
        if let Err(e) = save(&name, base, journal).await {
            tracing::warn!("can't keep changes for recovery: {}", reason(&e));
        }
    });
}

pub struct Recovery {
    started: bool,
    ready: bool,
    arrived: Rc<RefCell<Option<Option<Found>>>>,
    stored: bool,
    base_key: u64,
    base_saved: bool,
    last_mark: Option<u64>,
    last_dirty: bool,
    due: Option<f64>,
    first: Option<f64>,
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
            stored: false,
            base_key: 0,
            base_saved: false,
            last_mark: None,
            last_dirty: false,
            due: None,
            first: None,
        }
    }

    fn start(&mut self) {
        self.started = true;
        let arrived = self.arrived.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let found = match load().await {
                Ok(v) if js_sys::Array::is_array(&v) => {
                    let a = js_sys::Array::from(&v);
                    let name = a.get(0).as_string().unwrap_or_default();
                    let base = js_sys::Uint8Array::new(&a.get(1)).to_vec();
                    let journal = js_sys::Uint8Array::new(&a.get(2)).to_vec();
                    (!name.is_empty() && !base.is_empty() && !journal.is_empty()).then_some((name, base, journal))
                }
                Ok(_) => None,
                Err(e) => {
                    tracing::warn!("can't read recovery changes: {}", reason(&e));
                    None
                }
            };
            *arrived.borrow_mut() = Some(found);
            boot::wake();
        });
    }

    fn reset(&mut self) {
        self.stored = false;
        self.base_saved = false;
        self.base_key = 0;
        self.due = None;
        self.first = None;
    }

    fn apply(&mut self, s: &mut MobileView, found: Option<Found>) -> bool {
        self.ready = true;
        let Some((name, base, journal)) = found else { return false };
        self.stored = true;
        if s.document().is_some() {
            return false;
        }
        match s.recover(&name, base, &journal) {
            Ok(()) => {
                self.base_key = s.document_key();
                self.base_saved = true;
                self.last_mark = Some(s.revision());
                self.last_dirty = s.dirty();
            }
            Err(e) => {
                clear_record();
                self.reset();
                s.report(format!("Couldn’t recover this PDF. {e}"));
            }
        }
        true
    }

    /// Load once, reopen recovered work, then keep unsaved edits for a reload after a quiet period
    /// (and delete the record as soon as the document becomes clean or closes). Returns whether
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
        let dirty = s.dirty();
        let key = s.document_key();
        let mark = s.revision();
        if !dirty {
            if self.last_dirty || self.stored || self.base_saved {
                clear_record();
                self.reset();
            }
            self.last_mark = Some(mark);
            self.last_dirty = false;
            return changed;
        }
        if self.base_key != key {
            if self.stored || self.base_saved {
                clear_record();
            }
            self.reset();
            self.base_key = key;
            self.last_mark = None;
        }
        if self.last_mark != Some(mark) || !self.last_dirty {
            if !self.last_dirty || self.first.is_none() {
                self.first = Some(now);
            }
            let earliest = self.first.unwrap_or(now) + MOST;
            self.due = Some((now + QUIET).min(earliest));
            self.last_mark = Some(mark);
            self.last_dirty = true;
        }
        let Some(due) = self.due else { return changed };
        if now < due {
            tx.wake_after(Duration::from_millis((((due - now) * 1000.).ceil().max(16.)) as u64));
            return changed;
        }
        self.due = None;
        self.first = None;
        if let Some(journal) = s.recovery_journal() {
            let base = if self.base_saved && self.base_key == key {
                Vec::new()
            } else {
                match s.recovery_base() {
                    Some(base) => base,
                    None => {
                        if self.stored || self.base_saved {
                            clear_record();
                        }
                        self.reset();
                        return changed;
                    }
                }
            };
            save_record(s.name().to_owned(), base, journal);
            self.base_saved = true;
            self.stored = true;
        } else if self.stored || self.base_saved {
            clear_record();
            self.reset();
        }
        changed
    }
}
