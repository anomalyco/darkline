//! Recent files for the touch surface: path-scoped IndexedDB, bytes and metadata in separate stores
//! changed atomically. LRU caps 8 docs / 64 MiB total / 32 MiB single (larger originals aren't cached).
use crate::{boot, pwa};
use reader_mobile_view::{MobileView, RecentChange, RecentFile};
use std::{cell::RefCell, future::Future, rc::Rc};
use wasm_bindgen::prelude::*;
#[wasm_bindgen(inline_js = r#"
const recentsScope = (() => { try { return new URL('./', globalThis.document?.baseURI || globalThis.location?.href || '/').pathname; } catch { return '/'; } })();
let recentsDbPromise = null;
function recentsDb() {
  if (recentsDbPromise) return recentsDbPromise;
  return recentsDbPromise = new Promise((resolve, reject) => {
    let idb, req;
    try { idb = globalThis.indexedDB; if (!idb) throw new Error('IndexedDB unavailable'); req = idb.open('reader-mobile-recents:' + recentsScope + ':v1', 1); } catch (e) { reject(e); return; }
    req.onupgradeneeded = () => { const db = req.result; for (const s of ['meta', 'files']) if (!db.objectStoreNames.contains(s)) db.createObjectStore(s); };
    req.onblocked = () => reject(new Error('IndexedDB open blocked'));
    req.onsuccess = () => { const db = req.result; db.onversionchange = () => { db.close(); recentsDbPromise = null; }; resolve(db); };
    req.onerror = () => reject(req.error ?? new Error('IndexedDB open failed'));
  }).catch((e) => { recentsDbPromise = null; throw e; });
}
let recentsQueue = Promise.resolve();
function recentsRun(job) { const next = recentsQueue.then(job, job); recentsQueue = next.catch(() => {}); return next; }
function recentsTx(db, stores, mode, work) {
  return new Promise((resolve, reject) => {
    let tx;
    try { tx = db.transaction(stores, mode); work(tx); } catch (e) { try { tx?.abort(); } catch {} reject(e); return; }
    tx.oncomplete = () => resolve(); tx.onabort = () => reject(tx.error ?? new Error('IndexedDB transaction aborted')); tx.onerror = () => reject(tx.error ?? new Error('IndexedDB transaction failed'));
  });
}
const recentsMaxDocs = 8, recentsMaxTotal = 64 << 20, recentsMaxSingle = 32 << 20;
function recentsRecord(id, name, page, px, py, zoom, timestamp, size) {
  return { id: String(id), name: String(name), page: Number(page) || 0, point: [Number(px) || 0, Number(py) || 0], zoom: Number(zoom) || 1, timestamp: Number(timestamp) || 0, size: Number(size) || 0 };
}
export function mobileRecentsList() {
  return recentsRun(async () => {
    const db = await recentsDb(), rows = [];
    await recentsTx(db, 'meta', 'readonly', (tx) => {
      const req = tx.objectStore('meta').openCursor();
      req.onsuccess = () => {
        const c = req.result;
        if (c) { const v = c.value || {}, p = Array.isArray(v.point) ? v.point : [0, 0]; rows.push([String(c.key), String(v.name ?? ''), Number(v.page) || 0, Number(p[0]) || 0, Number(p[1]) || 0, Number(v.zoom) || 1, Number(v.timestamp) || 0, Number(v.size) || 0]); c.continue(); }
      };
    });
    rows.sort((a, b) => b[6] - a[6]); return rows;
  });
}
export function mobileRecentsGet(id) {
  return recentsRun(async () => {
    const db = await recentsDb();
    let found = null;
    await recentsTx(db, 'files', 'readonly', (tx) => { const req = tx.objectStore('files').get(String(id)); req.onsuccess = () => { found = req.result ? new Uint8Array(req.result) : null; }; });
    return found;
  });
}
export function mobileRecentsPut(id, name, page, px, py, zoom, timestamp, size, bytes) {
  return recentsRun(async () => {
    const db = await recentsDb(), key = String(id), data = bytes instanceof Uint8Array ? bytes : new Uint8Array(bytes);
    const keep = data.byteLength > 0 && data.byteLength <= recentsMaxSingle, meta = keep ? recentsRecord(key, name, page, px, py, zoom, timestamp, data.byteLength) : null;
    await recentsTx(db, ['meta', 'files'], 'readwrite', (tx) => {
      const metas = tx.objectStore('meta'), files = tx.objectStore('files');
      if (!keep) { metas.delete(key); files.delete(key); return; }
      metas.put(meta, key); files.put(data, key);
      const rows = [], req = metas.openCursor();
      req.onsuccess = () => {
        const c = req.result;
        if (!c) {
          rows.push([key, meta.timestamp, data.byteLength]); rows.sort((a, b) => a[1] - b[1]);
          let count = rows.length, total = rows.reduce((n, r) => n + r[2], 0);
          while (rows.length > 1 && (count > recentsMaxDocs || total > recentsMaxTotal)) { const [old, , oldSize] = rows.shift(); metas.delete(old); files.delete(old); count--; total -= oldSize; }
          return;
        }
        const v = c.value || {};
        if (String(c.key) !== key) rows.push([String(c.key), Number(v.timestamp) || 0, Number(v.size) || 0]);
        c.continue();
      };
    });
  });
}
export function mobileRecentsPosition(id, name, page, px, py, zoom, timestamp, size) {
  return recentsRun(async () => {
    const db = await recentsDb(), key = String(id);
    await recentsTx(db, 'meta', 'readwrite', (tx) => { const metas = tx.objectStore('meta'), req = metas.get(key); req.onsuccess = () => { const old = req.result; if (old) metas.put(recentsRecord(key, name || old.name, page, px, py, zoom, timestamp, old.size ?? size), key); }; });
  });
}
export function mobileRecentsRemove(id) {
  return recentsRun(async () => {
    const db = await recentsDb(), key = String(id);
    await recentsTx(db, ['meta', 'files'], 'readwrite', (tx) => { tx.objectStore('meta').delete(key); tx.objectStore('files').delete(key); });
  });
}
export function mobileRecentsClear() {
  return recentsRun(async () => {
    const db = await recentsDb();
    await recentsTx(db, ['meta', 'files'], 'readwrite', (tx) => { tx.objectStore('meta').clear(); tx.objectStore('files').clear(); });
  });
}
"#)]
extern "C" {
    #[wasm_bindgen(catch, js_name=mobileRecentsList)]
    async fn list() -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name=mobileRecentsGet)]
    async fn get(id: &str) -> Result<JsValue, JsValue>;
    #[wasm_bindgen(catch, js_name=mobileRecentsPut)]
    async fn put(
        id: &str,
        name: &str,
        page: f64,
        px: f64,
        py: f64,
        zoom: f64,
        timestamp: f64,
        size: f64,
        bytes: js_sys::Uint8Array,
    ) -> Result<(), JsValue>;
    #[wasm_bindgen(catch, js_name=mobileRecentsPosition)]
    async fn position(id: &str, name: &str, page: f64, px: f64, py: f64, zoom: f64, timestamp: f64, size: f64) -> Result<(), JsValue>;
    #[wasm_bindgen(catch, js_name=mobileRecentsRemove)]
    async fn remove(id: &str) -> Result<(), JsValue>;
    #[wasm_bindgen(catch, js_name=mobileRecentsClear)]
    async fn clear() -> Result<(), JsValue>;
}
enum Event {
    Hydrated(Vec<RecentFile>),
    Opened(String, Result<Option<Vec<u8>>, String>),
}
#[derive(Default)]
pub(super) struct Store {
    started: bool,
    events: Rc<RefCell<Vec<Event>>>,
}
fn reason(e: &JsValue) -> String {
    pwa::string(e, "message").unwrap_or_else(|| "storage unavailable".into())
}
fn parse_recent(row: &JsValue) -> Option<RecentFile> {
    let a = js_sys::Array::from(row);
    if a.length() < 8 {
        return None;
    }
    Some(RecentFile {
        id: a.get(0).as_string()?,
        name: a.get(1).as_string()?,
        page: a.get(2).as_f64().unwrap_or(0.) as usize,
        point: [a.get(3).as_f64().unwrap_or(0.) as f32, a.get(4).as_f64().unwrap_or(0.) as f32],
        zoom: a.get(5).as_f64().unwrap_or(1.) as f32,
        timestamp: a.get(6).as_f64().unwrap_or(0.) as u64,
        size: a.get(7).as_f64().unwrap_or(0.) as usize,
    })
}
fn spawn(what: &'static str, id: String, fut: impl Future<Output = Result<(), JsValue>> + 'static) {
    wasm_bindgen_futures::spawn_local(async move {
        if let Err(e) = fut.await {
            tracing::warn!("can't {what} recent file {id}: {}", reason(&e));
        }
    });
}
fn save(meta: RecentFile, bytes: Vec<u8>) {
    let key = meta.id.clone();
    let bytes = js_sys::Uint8Array::from(bytes.as_slice());
    spawn("keep", key, async move {
        put(
            &meta.id,
            &meta.name,
            meta.page as f64,
            meta.point[0] as f64,
            meta.point[1] as f64,
            meta.zoom as f64,
            meta.timestamp as f64,
            meta.size as f64,
            bytes,
        )
        .await
    });
}
fn update(meta: RecentFile) {
    let key = meta.id.clone();
    spawn("update", key, async move {
        position(
            &meta.id,
            &meta.name,
            meta.page as f64,
            meta.point[0] as f64,
            meta.point[1] as f64,
            meta.zoom as f64,
            meta.timestamp as f64,
            meta.size as f64,
        )
        .await
    });
}
impl Store {
    fn start(&mut self) {
        self.started = true;
        let events = self.events.clone();
        wasm_bindgen_futures::spawn_local(async move {
            let files = match list().await {
                Ok(v) if js_sys::Array::is_array(&v) => js_sys::Array::from(&v).iter().filter_map(|r| parse_recent(&r)).collect(),
                Ok(_) => Vec::new(),
                Err(e) => {
                    tracing::warn!("can't load recent files: {}", reason(&e));
                    Vec::new()
                }
            };
            events.borrow_mut().push(Event::Hydrated(files));
            boot::wake();
        });
    }
    /// Hydrate metadata once, apply results and pending changes, each change serialized in storage.
    pub(super) fn poll(&mut self, s: &mut MobileView) -> bool {
        if !self.started {
            self.start();
        }
        let mut changed = false;
        let arrived: Vec<Event> = self.events.borrow_mut().drain(..).collect();
        for event in arrived {
            changed = true;
            match event {
                Event::Hydrated(files) => {
                    s.hydrate_recents(files);
                }
                Event::Opened(id, Ok(Some(bytes))) => {
                    if let Err(e) = s.reopen_recent(&id, bytes) {
                        s.report(format!("Couldn’t open this PDF. {e}"));
                    }
                }
                Event::Opened(id, Ok(None)) => {
                    s.report("Couldn’t open this PDF. It isn’t kept on this device anymore.");
                    s.remove_recent(&id);
                }
                Event::Opened(_, Err(e)) => s.report(format!("Couldn’t open this PDF. {e}")),
            }
        }
        while let Some(change) = s.take_recent_change() {
            changed = true;
            match change {
                RecentChange::Put(meta, bytes) => save(meta, bytes),
                RecentChange::Position(meta) => update(meta),
                RecentChange::Remove(id) => {
                    let key = id.clone();
                    spawn("remove", id, async move { remove(&key).await });
                }
                RecentChange::Clear => spawn("clear", String::new(), clear()),
                RecentChange::Open(id) => {
                    let events = self.events.clone();
                    wasm_bindgen_futures::spawn_local(async move {
                        let result = match get(&id).await {
                            Ok(v) if !v.is_null() && !v.is_undefined() => Ok(Some(js_sys::Uint8Array::new(&v).to_vec())),
                            Ok(_) => Ok(None),
                            Err(e) => Err(reason(&e)),
                        };
                        events.borrow_mut().push(Event::Opened(id, result));
                        boot::wake();
                    });
                }
            }
        }
        changed
    }
}
