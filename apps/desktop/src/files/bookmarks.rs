//! Security-scoped bookmarks for the macOS App Sandbox build (`feature = "mas"`).
//!
//! On macOS App Sandbox, a path chosen in `NSOpenPanel`, `NSSavePanel`, dropped on the window, or
//! delivered by Finder `odoc` carries a launch-lifetime sandbox extension on the process while the
//! app runs (Powerbox / LaunchServices), even though the UI bridge hands Rune a `PathBuf`. To keep
//! access across relaunches (session restore, recents, live reload), a path entering the app is
//! remembered as an app-scoped security-scoped bookmark (`NSURLBookmarkCreationWithSecurityScope`)
//! and persisted atomically in `bookmarks.json` under the app's config folder (mode 0600 via
//! `reader_core::private`). On demand a bookmark is resolved with
//! `NSURLBookmarkResolutionWithSecurityScope`.
//!
//! Each resolved `NSURL` is held in a process-wide refcounted registry keyed by path
//! (`Mutex<HashMap<PathBuf, Weak<ActiveScope>>>`): `startAccessingSecurityScopedResource` is
//! called once when the first guard acquires the scope, and `stopAccessingSecurityScopedResource`
//! is called once in `ActiveScope::drop` when the final guard drops. That keeps the calls strictly
//! balanced across tabs, open workers, the background file watcher and transient reads.

use std::path::{Path, PathBuf};

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
use std::collections::{BTreeMap, HashSet};
#[cfg(all(target_os = "macos", feature = "mas"))]
use std::collections::HashMap;

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
struct Store {
    #[serde(default = "store_version")]
    version: u32,
    #[serde(default)]
    entries: BTreeMap<String, String>,
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn store_version() -> u32 {
    1
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
impl Default for Store {
    fn default() -> Self {
        Self { version: 1, entries: BTreeMap::new() }
    }
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn encode_hex(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(HEX[(b >> 4) as usize] as char);
        out.push(HEX[(b & 0x0f) as usize] as char);
    }
    out
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn decode_hex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    let val = |c: u8| -> Option<u8> {
        match c {
            b'0'..=b'9' => Some(c - b'0'),
            b'a'..=b'f' => Some(c - b'a' + 10),
            b'A'..=b'F' => Some(c - b'A' + 10),
            _ => None,
        }
    };
    let mut out = Vec::with_capacity(s.len() / 2);
    for pair in s.as_bytes().as_chunks::<2>().0 {
        out.push((val(pair[0])? << 4) | val(pair[1])?);
    }
    Some(out)
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn abs_path(path: &Path) -> PathBuf {
    if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().map(|d| d.join(path)).unwrap_or_else(|_| path.to_path_buf())
    }
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn key_of(path: &Path) -> String {
    abs_path(path).to_string_lossy().into_owned()
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
impl Store {
    fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => match serde_json::from_str::<Store>(&text) {
                Ok(store) if store.version == 1 => store,
                Ok(store) => {
                    tracing::debug!("unsupported bookmarks version {} in {}", store.version, path.display());
                    store
                }
                Err(e) => {
                    tracing::debug!("can't parse bookmarks {}: {e}", path.display());
                    Self::default()
                }
            },
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Self::default(),
            Err(e) => {
                tracing::debug!("can't read bookmarks {}: {e}", path.display());
                Self::default()
            }
        }
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            reader_core::private::dir(dir)?;
        }
        let bytes = serde_json::to_vec_pretty(self).map_err(std::io::Error::other)?;
        reader_core::private::write(path, &bytes)
    }

    fn lookup_key(&self, path: &Path) -> Option<String> {
        let direct = key_of(path);
        if self.entries.contains_key(&direct) {
            return Some(direct);
        }
        let canon = std::fs::canonicalize(path).ok()?;
        let ck = canon.to_string_lossy().into_owned();
        if self.entries.contains_key(&ck) {
            return Some(ck);
        }
        for k in self.entries.keys() {
            if std::fs::canonicalize(k).is_ok_and(|p| p == canon) {
                return Some(k.clone());
            }
        }
        None
    }

    fn insert(&mut self, path: &Path, hex: String) -> bool {
        let key = key_of(path);
        if self.entries.get(&key).is_some_and(|old| old == &hex) {
            return false;
        }
        self.entries.insert(key, hex);
        true
    }

    fn remove(&mut self, path: &Path) -> bool {
        let Some(key) = self.lookup_key(path) else { return false };
        self.entries.remove(&key).is_some()
    }

    fn prune(&mut self, keep: &HashSet<PathBuf>) {
        let mut keys = HashSet::new();
        for p in keep {
            keys.insert(key_of(p));
            if let Ok(c) = std::fs::canonicalize(p) {
                keys.insert(c.to_string_lossy().into_owned());
            }
        }
        self.entries.retain(|k, _| keys.contains(k));
    }
}

#[cfg(all(target_os = "macos", feature = "mas"))]
use objc2::rc::Retained;
#[cfg(all(target_os = "macos", feature = "mas"))]
use objc2_foundation::{NSData, NSString, NSURL, NSURLBookmarkCreationOptions, NSURLBookmarkResolutionOptions};
#[cfg(all(target_os = "macos", feature = "mas"))]
use std::sync::{Arc, Mutex, MutexGuard, OnceLock, Weak};

#[cfg(all(target_os = "macos", feature = "mas"))]
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(all(target_os = "macos", feature = "mas"))]
struct ActiveScope {
    key: PathBuf,
    url: Retained<NSURL>,
}

// SAFETY: The NSURL is immutable after resolution, and its security-scoped resource is started
// once on creation and stopped once when the last Arc drops.
#[cfg(all(target_os = "macos", feature = "mas"))]
#[allow(unsafe_code)]
unsafe impl Send for ActiveScope {}

// SAFETY: The NSURL is immutable after resolution; the balanced start/stop lifecycle is owned by
// the Arc and never mutated through shared references.
#[cfg(all(target_os = "macos", feature = "mas"))]
#[allow(unsafe_code)]
unsafe impl Sync for ActiveScope {}

#[cfg(all(target_os = "macos", feature = "mas"))]
impl Drop for ActiveScope {
    fn drop(&mut self) {
        {
            let mut reg = lock(registry());
            if reg.get(&self.key).is_some_and(|weak| weak.strong_count() == 0) {
                reg.remove(&self.key);
            }
        }
        // SAFETY: startAccessingSecurityScopedResource succeeded before this scope was created.
        #[allow(unsafe_code)]
        unsafe {
            self.url.stopAccessingSecurityScopedResource();
        }
    }
}

#[cfg(all(target_os = "macos", feature = "mas"))]
static REGISTRY: OnceLock<Mutex<HashMap<PathBuf, Weak<ActiveScope>>>> = OnceLock::new();

#[cfg(all(target_os = "macos", feature = "mas"))]
fn registry() -> &'static Mutex<HashMap<PathBuf, Weak<ActiveScope>>> {
    REGISTRY.get_or_init(|| Mutex::new(HashMap::new()))
}

#[cfg(all(target_os = "macos", feature = "mas"))]
#[derive(Clone, Default)]
#[allow(dead_code)]
pub struct ScopeGuard(Option<Arc<ActiveScope>>);

#[cfg(not(all(target_os = "macos", feature = "mas")))]
#[derive(Clone, Default)]
pub struct ScopeGuard(());

#[cfg(all(target_os = "macos", feature = "mas"))]
struct StoreState {
    store: Store,
    dirty: bool,
}

#[cfg(all(target_os = "macos", feature = "mas"))]
static STORE: Mutex<Option<StoreState>> = Mutex::new(None);

#[cfg(all(target_os = "macos", feature = "mas"))]
fn store_path() -> Option<PathBuf> {
    crate::app::app_dirs().map(|d| d.config().join("bookmarks.json"))
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn with_store<R>(f: impl FnOnce(&mut StoreState) -> R) -> R {
    if lock(&STORE).is_none() {
        let loaded = store_path().map(|p| Store::load(&p)).unwrap_or_default();
        let mut guard = lock(&STORE);
        guard.get_or_insert(StoreState { store: loaded, dirty: false });
    }
    let mut guard = lock(&STORE);
    f(guard.as_mut().expect("bookmark store initialized"))
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn persist_latest() {
    static SAVE: Mutex<()> = Mutex::new(());
    let _save = lock(&SAVE);
    let Some(path) = store_path() else { return };
    let snapshot = {
        let mut guard = lock(&STORE);
        let Some(state) = guard.as_mut() else { return };
        if !state.dirty {
            return;
        }
        state.dirty = false;
        state.store.clone()
    };
    if let Err(e) = snapshot.save(&path) {
        tracing::debug!("can't save bookmarks {}: {e}", path.display());
        let mut guard = lock(&STORE);
        if let Some(state) = guard.as_mut() {
            state.dirty = true;
        }
    }
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn registry_get(reg: &HashMap<PathBuf, Weak<ActiveScope>>, path: &Path) -> Option<Arc<ActiveScope>> {
    let abs = abs_path(path);
    if let Some(scope) = reg.get(&abs).and_then(Weak::upgrade) {
        return Some(scope);
    }
    let Ok(canon) = std::fs::canonicalize(path) else { return None };
    if canon != abs
        && let Some(scope) = reg.get(&canon).and_then(Weak::upgrade)
    {
        return Some(scope);
    }
    for (key, weak) in reg {
        if weak.strong_count() > 0 && std::fs::canonicalize(key).is_ok_and(|k| k == canon) && let Some(scope) = weak.upgrade() {
            return Some(scope);
        }
    }
    None
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn is_active(path: &Path) -> bool {
    // Drop the registry guard before the upgraded Arc: if the last external guard dropped
    // concurrently, ActiveScope::drop locks REGISTRY again and would deadlock this thread.
    let scope = {
        let reg = lock(registry());
        registry_get(&reg, path)
    };
    scope.is_some()
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn inside_app_or_container(abs: &Path) -> bool {
    if std::env::var_os("APP_SANDBOX_CONTAINER_ID").is_some()
        && let Some(home) = std::env::var_os("HOME")
        && abs.starts_with(abs_path(Path::new(&home)))
    {
        return true;
    }
    if abs.starts_with(abs_path(&std::env::temp_dir())) {
        return true;
    }
    if let Some(dirs) = crate::app::app_dirs() {
        for base in [dirs.cache(), dirs.data(), dirs.state(), dirs.config()] {
            if abs.starts_with(abs_path(base)) {
                return true;
            }
        }
    }
    false
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn file_url(path: &Path, is_dir: bool) -> Retained<NSURL> {
    let s = path.to_string_lossy();
    NSURL::fileURLWithPath_isDirectory(&NSString::from_str(&s), is_dir)
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn resolve_bookmark(bytes: &[u8]) -> Option<(Retained<NSURL>, bool)> {
    let data = NSData::with_bytes(bytes);
    let mut is_stale = objc2::runtime::Bool::NO;
    // SAFETY: `is_stale` is a valid, aligned out-pointer alive for the duration of the call.
    #[allow(unsafe_code)]
    let resolved = unsafe {
        NSURL::URLByResolvingBookmarkData_options_relativeToURL_bookmarkDataIsStale_error(
            &data,
            NSURLBookmarkResolutionOptions::WithSecurityScope | NSURLBookmarkResolutionOptions::WithoutUI,
            None,
            &raw mut is_stale,
        )
    };
    match resolved {
        Ok(url) => Some((url, is_stale.as_bool())),
        Err(e) => {
            tracing::debug!("can't resolve bookmark: {e}");
            None
        }
    }
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn refresh_bookmark(url: &NSURL, requested: &Path, resolved: &Path, old_key: Option<&str>) {
    let data = match url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(NSURLBookmarkCreationOptions::WithSecurityScope, None, None) {
        Ok(data) => data,
        Err(e) => {
            tracing::debug!("can't refresh bookmark for {}: {e}", resolved.display());
            return;
        }
    };
    let hex = encode_hex(&data.to_vec());
    let changed = with_store(|state| {
        let mut new_keys = vec![key_of(resolved)];
        if let Ok(c) = std::fs::canonicalize(resolved) {
            let ck = c.to_string_lossy().into_owned();
            if !new_keys.contains(&ck) {
                new_keys.push(ck);
            }
        }
        let mut old_keys = Vec::new();
        if let Some(k) = old_key {
            old_keys.push(k.to_string());
        }
        old_keys.push(key_of(requested));
        if let Ok(c) = std::fs::canonicalize(requested) {
            let ck = c.to_string_lossy().into_owned();
            if !old_keys.contains(&ck) {
                old_keys.push(ck);
            }
        }
        let mut changed = false;
        for k in &old_keys {
            if !new_keys.contains(k) && state.store.entries.remove(k).is_some() {
                changed = true;
            }
        }
        for k in new_keys {
            if state.store.entries.get(&k) != Some(&hex) {
                state.store.entries.insert(k, hex.clone());
                changed = true;
            }
        }
        if changed {
            state.dirty = true;
        }
        changed
    });
    if changed {
        persist_latest();
    }
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn acquire_inner(path: &Path) -> (PathBuf, Option<Arc<ActiveScope>>) {
    if path.as_os_str().is_empty() || inside_app_or_container(&abs_path(path)) {
        return (path.to_path_buf(), None);
    }
    {
        let reg = lock(registry());
        if let Some(scope) = registry_get(&reg, path) {
            return (path.to_path_buf(), Some(scope));
        }
    }
    let stored = with_store(|state| {
        let key = state.store.lookup_key(path)?;
        let hex = state.store.entries.get(&key)?.clone();
        Some((key, hex))
    });
    let mut resolved_path = path.to_path_buf();
    let mut bookmark = None;
    let mut stale = false;
    if let Some((key, hex)) = stored
        && let Some(bytes) = decode_hex(&hex)
        && let Some((url, is_stale)) = resolve_bookmark(&bytes)
    {
        if let Some(p) = url.path() {
            let p = PathBuf::from(p.to_string());
            if !p.as_os_str().is_empty() {
                resolved_path = p;
            }
        }
        bookmark = Some((url, key));
        stale = is_stale;
    }
    let Some((url, old_key)) = bookmark else {
        return (path.to_path_buf(), None);
    };
    let old_key = Some(old_key);
    {
        let reg = lock(registry());
        if let Some(scope) = registry_get(&reg, &resolved_path) {
            return (resolved_path, Some(scope));
        }
    }
    // SAFETY: start/stop of the security-scoped resource stay balanced through ActiveScope.
    #[allow(unsafe_code)]
    let started = unsafe { url.startAccessingSecurityScopedResource() };
    if !started {
        tracing::debug!("can't access {}", resolved_path.display());
        return (resolved_path, None);
    }
    let key = abs_path(&resolved_path);
    let scope = {
        let mut reg = lock(registry());
        if let Some(existing) = registry_get(&reg, &resolved_path) {
            drop(reg);
            // SAFETY: startAccessingSecurityScopedResource succeeded above and this URL isn't kept.
            #[allow(unsafe_code)]
            unsafe {
                url.stopAccessingSecurityScopedResource();
            }
            return (resolved_path, Some(existing));
        }
        let scope = Arc::new(ActiveScope { key: key.clone(), url });
        reg.insert(key, Arc::downgrade(&scope));
        scope
    };
    if stale || old_key.as_deref() != Some(key_of(&resolved_path).as_str()) {
        refresh_bookmark(&scope.url, path, &resolved_path, old_key.as_deref());
    }
    (resolved_path, Some(scope))
}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn acquire(path: &Path) -> ScopeGuard {
    let (_, scope) = acquire_inner(path);
    ScopeGuard(scope)
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn acquire(_path: &Path) -> ScopeGuard {
    ScopeGuard(())
}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn resolve_and_acquire(path: &Path) -> (PathBuf, ScopeGuard) {
    let (resolved, scope) = acquire_inner(path);
    (resolved, ScopeGuard(scope))
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn resolve_and_acquire(path: &Path) -> (PathBuf, ScopeGuard) {
    (path.to_path_buf(), ScopeGuard(()))
}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn remember(path: &Path) {
    if path.as_os_str().is_empty() {
        return;
    }
    let abs = abs_path(path);
    let Ok(meta) = std::fs::metadata(&abs) else { return };
    if inside_app_or_container(&abs) {
        return;
    }
    let url = file_url(&abs, meta.is_dir());
    let data = match url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(NSURLBookmarkCreationOptions::WithSecurityScope, None, None) {
        Ok(data) => data,
        Err(e) => {
            tracing::debug!("can't create bookmark for {}: {e}", abs.display());
            return;
        }
    };
    let hex = encode_hex(&data.to_vec());
    let changed = with_store(|state| {
        let changed = state.store.insert(&abs, hex);
        if changed {
            state.dirty = true;
        }
        changed
    });
    if changed {
        persist_latest();
    }
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn remember(_path: &Path) {}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn forget(path: &Path) {
    if path.as_os_str().is_empty() || is_active(path) {
        return;
    }
    let changed = with_store(|state| {
        let changed = state.store.remove(path);
        if changed {
            state.dirty = true;
        }
        changed
    });
    if changed {
        persist_latest();
    }
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn forget(_path: &Path) {}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn prune(keep: &std::collections::HashSet<PathBuf>) {
    let mut keep = keep.clone();
    {
        let reg = lock(registry());
        for (key, weak) in reg.iter() {
            if weak.strong_count() > 0 {
                keep.insert(key.clone());
            }
        }
    }
    let changed = with_store(|state| {
        let before = state.store.entries.len();
        state.store.prune(&keep);
        let changed = state.store.entries.len() != before;
        if changed {
            state.dirty = true;
        }
        changed
    });
    if changed {
        persist_latest();
    }
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn prune(_keep: &std::collections::HashSet<PathBuf>) {}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn save_if_dirty() {
    persist_latest();
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn save_if_dirty() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::PathBuf;

    #[test]
    fn store_hex_roundtrip_save_load_and_prune() {
        let bytes = [0x00, 0x0f, 0xa5, 0xff];
        let hex = encode_hex(&bytes);
        assert_eq!(hex, "000fa5ff");
        assert_eq!(decode_hex(&hex), Some(bytes.to_vec()));
        assert_eq!(decode_hex("abc"), None);
        assert_eq!(decode_hex("zz"), None);

        let a = abs_path(Path::new("/tmp/bookmark-a.pdf"));
        let b = abs_path(Path::new("/tmp/bookmark-b.pdf"));
        let mut store = Store::default();
        assert_eq!(store.version, 1);
        assert!(store.insert(&a, hex.clone()));
        assert!(!store.insert(&a, hex.clone()));
        assert!(store.insert(&b, "abcd".into()));
        assert_eq!(store.entries.get(&key_of(&a)).map(String::as_str), Some(hex.as_str()));

        let keep: HashSet<PathBuf> = [a.clone()].into_iter().collect();
        store.prune(&keep);
        assert!(!store.entries.contains_key(&key_of(&b)));
        assert_eq!(store.entries.get(&key_of(&a)).map(String::as_str), Some(hex.as_str()));

        assert!(store.remove(&a));
        assert!(store.lookup_key(&a).is_none());
        assert!(store.insert(&a, hex.clone()));

        let dir = std::env::temp_dir().join(format!("reader-bookmarks-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        reader_core::private::dir(&dir).unwrap();
        let path = dir.join("bookmarks.json");
        store.save(&path).unwrap();
        assert_eq!(Store::load(&path), store);
        let json: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(&path).unwrap()).unwrap();
        assert_eq!(json["version"], 1);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
