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
//!
//! Lock order is strictly `SAVE -> STORE -> REGISTRY`. Never acquire `STORE` or `SAVE` while
//! holding `REGISTRY`, and never call `fs::canonicalize` while holding `REGISTRY` (all path
//! canonicalization happens before taking the registry lock).

use std::path::{Path, PathBuf};

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
use std::collections::{BTreeMap, HashMap, HashSet};
#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
use std::io::Read;
#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
use std::sync::{Arc, Mutex, MutexGuard, Weak};
#[cfg(all(target_os = "macos", feature = "mas"))]
use std::sync::OnceLock;

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
const STORE_VERSION: u32 = 1;
#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
const MAX_STORE_BYTES: usize = 4 * 1024 * 1024;
#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
const MAX_ENTRIES: usize = 2048;
#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
const MAX_BOOKMARK_HEX_LEN: usize = 128 * 1024;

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
    STORE_VERSION
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
impl Default for Store {
    fn default() -> Self {
        Self { version: STORE_VERSION, entries: BTreeMap::new() }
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
    if s.is_empty() || s.len() > MAX_BOOKMARK_HEX_LEN || !s.len().is_multiple_of(2) {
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

/// Resolve `.` and `..` lexically after making `path` absolute, without touching the filesystem.
#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn normalize_lexical(path: &Path) -> PathBuf {
    use std::path::Component;
    let absolute = abs_path(path);
    let mut out = PathBuf::new();
    for component in absolute.components() {
        match component {
            Component::Prefix(prefix) => out.push(prefix.as_os_str()),
            Component::RootDir => out.push(Component::RootDir.as_os_str()),
            Component::CurDir => {}
            Component::ParentDir => {
                if out.file_name().is_some() {
                    out.pop();
                }
            }
            Component::Normal(part) => out.push(part),
        }
    }
    if out.as_os_str().is_empty() {
        absolute
    } else {
        out
    }
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn string_of(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn key_of(path: &Path) -> String {
    string_of(&normalize_lexical(path))
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn normalize_key_string(key: &str) -> String {
    key_of(Path::new(key))
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn join_root(root: &str, rest: &Path) -> PathBuf {
    if rest.as_os_str().is_empty() {
        PathBuf::from(root)
    } else {
        Path::new(root).join(rest)
    }
}

/// Map `/var` <-> `/private/var`, `/tmp` <-> `/private/tmp` and `/etc` <-> `/private/etc`
/// without any filesystem I/O.
#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn private_alias(path: &Path) -> Option<PathBuf> {
    const PAIRS: [(&str, &str); 3] = [("/private/var", "/var"), ("/private/tmp", "/tmp"), ("/private/etc", "/etc")];
    for (private, public) in PAIRS {
        if let Ok(rest) = path.strip_prefix(private) {
            return Some(join_root(public, rest));
        }
        if let Ok(rest) = path.strip_prefix(public) {
            return Some(join_root(private, rest));
        }
    }
    None
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn push_candidate(out: &mut Vec<String>, value: String) {
    if !value.is_empty() && !out.contains(&value) {
        out.push(value);
    }
}

/// Lexical lookup candidates for a path: normalized key, raw absolute key, and private aliases.
/// No filesystem I/O.
#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn lookup_key_candidates(path: &Path) -> Vec<String> {
    let mut out = Vec::new();
    if path.as_os_str().is_empty() {
        return out;
    }
    let normalized = normalize_lexical(path);
    push_candidate(&mut out, string_of(&normalized));
    let raw = abs_path(path);
    push_candidate(&mut out, string_of(&raw));
    for base in [&normalized, &raw] {
        if let Some(alias) = private_alias(base) {
            push_candidate(&mut out, string_of(&normalize_lexical(&alias)));
        }
    }
    out
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn push_unique_path(out: &mut Vec<PathBuf>, path: PathBuf) {
    if !path.as_os_str().is_empty() && !out.contains(&path) {
        out.push(path);
    }
}

/// Path variants used for containment and registry matching: normalized, raw, private aliases,
/// and the canonical path/alias when the path exists.
#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn path_variants(path: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    if path.as_os_str().is_empty() {
        return out;
    }
    let normalized = normalize_lexical(path);
    push_unique_path(&mut out, normalized.clone());
    let raw = abs_path(path);
    push_unique_path(&mut out, raw.clone());
    for base in [&normalized, &raw] {
        if let Some(alias) = private_alias(base) {
            push_unique_path(&mut out, normalize_lexical(&alias));
        }
    }
    if let Ok(canon) = std::fs::canonicalize(path) {
        let cn = normalize_lexical(&canon);
        if let Some(alias) = private_alias(&cn) {
            push_unique_path(&mut out, normalize_lexical(&alias));
        }
        push_unique_path(&mut out, cn);
    }
    out
}

#[cfg(any(all(test, unix), all(target_os = "macos", feature = "mas")))]
fn path_has_prefix(path: &Path, base: &Path) -> bool {
    let bases = path_variants(base);
    path_variants(path).iter().any(|candidate| bases.iter().any(|b| candidate.starts_with(b)))
}

#[cfg(any(all(test, unix), all(target_os = "macos", feature = "mas")))]
fn home_looks_sandbox_container(home: &Path) -> bool {
    home.to_string_lossy().contains("/Library/Containers/")
}

#[cfg(any(all(test, unix), all(target_os = "macos", feature = "mas")))]
fn inside_app_or_container_with(
    abs: &Path,
    container_id: Option<&std::ffi::OsStr>,
    home: Option<&Path>,
    temp_dir: Option<&Path>,
    app_dirs: &[PathBuf],
) -> bool {
    if container_id.is_some()
        && let Some(home) = home
        && home_looks_sandbox_container(home)
        && path_has_prefix(abs, home)
    {
        return true;
    }
    if let Some(temp) = temp_dir
        && path_has_prefix(abs, temp)
    {
        return true;
    }
    app_dirs.iter().any(|base| path_has_prefix(abs, base))
}

#[cfg(any(all(test, unix), all(target_os = "macos", feature = "mas")))]
fn inside_app_or_container(abs: &Path) -> bool {
    let container = std::env::var_os("APP_SANDBOX_CONTAINER_ID");
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let temp = std::env::temp_dir();
    let mut dirs = Vec::new();
    if let Some(app_dirs) = crate::app::app_dirs() {
        dirs.push(app_dirs.cache().to_path_buf());
        dirs.push(app_dirs.data().to_path_buf());
        dirs.push(app_dirs.state().to_path_buf());
        dirs.push(app_dirs.config().to_path_buf());
    }
    inside_app_or_container_with(abs, container.as_deref(), home.as_deref(), Some(&temp), &dirs)
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
impl Store {
    fn load(path: &Path) -> Self {
        let file = match std::fs::File::open(path) {
            Ok(file) => file,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Self::default(),
            Err(e) => {
                tracing::debug!("can't read bookmarks {}: {e}", path.display());
                return Self::default();
            }
        };
        if let Ok(meta) = file.metadata()
            && meta.len() > MAX_STORE_BYTES as u64
        {
            tracing::warn!("bookmarks file {} is too large ({} bytes)", path.display(), meta.len());
            return Self::default();
        }
        let mut text = String::new();
        let mut limited = file.take((MAX_STORE_BYTES as u64).saturating_add(1));
        if let Err(e) = limited.read_to_string(&mut text) {
            tracing::debug!("can't read bookmarks {}: {e}", path.display());
            return Self::default();
        }
        if text.len() > MAX_STORE_BYTES {
            tracing::warn!("bookmarks file {} exceeds {} bytes", path.display(), MAX_STORE_BYTES);
            return Self::default();
        }
        let store: Store = match serde_json::from_str(&text) {
            Ok(store) => store,
            Err(e) => {
                tracing::debug!("can't parse bookmarks {}: {e}", path.display());
                return Self::default();
            }
        };
        if store.version != STORE_VERSION {
            tracing::warn!("unsupported bookmarks version {} in {}", store.version, path.display());
            return Self::default();
        }
        let mut entries = BTreeMap::new();
        let mut skipped = false;
        for (key, value) in store.entries {
            if key.is_empty() || value.len() > MAX_BOOKMARK_HEX_LEN || decode_hex(&value).is_none() {
                skipped = true;
                continue;
            }
            if entries.len() >= MAX_ENTRIES {
                skipped = true;
                break;
            }
            entries.insert(key, value);
        }
        if skipped {
            tracing::warn!("skipped invalid or excess bookmark entries in {}", path.display());
        }
        Self { version: STORE_VERSION, entries }
    }

    fn save(&self, path: &Path) -> std::io::Result<()> {
        if let Some(dir) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
            reader_core::private::dir(dir)?;
        }
        let bytes = serde_json::to_vec(self).map_err(std::io::Error::other)?;
        if bytes.len() > MAX_STORE_BYTES {
            return Err(std::io::Error::new(std::io::ErrorKind::InvalidData, "bookmarks store exceeds size cap"));
        }
        reader_core::private::write(path, &bytes)
    }

    /// Conservative upper bound on the compact JSON byte size of self, without allocating.
    fn approx_json_bytes(&self) -> usize {
        // {"version":1,"entries":{...}} plus per-entry quotes, colon, comma, and worst-case
        // JSON escaping margin for path keys (hex values contain only ASCII [0-9a-f]).
        let mut total = 32usize;
        for (k, v) in &self.entries {
            total = total.saturating_add(k.len().saturating_mul(2)).saturating_add(v.len()).saturating_add(8);
        }
        total
    }

    fn lookup_key(&self, path: &Path) -> Option<String> {
        if path.as_os_str().is_empty() {
            return None;
        }
        let candidates = lookup_key_candidates(path);
        for candidate in &candidates {
            if self.entries.contains_key(candidate) {
                return Some(candidate.clone());
            }
        }
        let canon = std::fs::canonicalize(path).ok()?;
        let canon_norm = normalize_lexical(&canon);
        lookup_key_candidates(&canon_norm).into_iter().find(|candidate| self.entries.contains_key(candidate))
    }

    fn matching_keys(&self, path: &Path) -> Vec<String> {
        if path.as_os_str().is_empty() {
            return Vec::new();
        }
        let mut keys = Vec::new();
        for candidate in lookup_key_candidates(path) {
            if self.entries.contains_key(&candidate) && !keys.contains(&candidate) {
                keys.push(candidate);
            }
        }
        if let Some(key) = self.lookup_key(path)
            && !keys.contains(&key)
        {
            keys.push(key);
        }
        keys
    }

    fn set_key(&mut self, key: &str, hex: String, active: &HashSet<String>) -> bool {
        if key.is_empty() || hex.len() > MAX_BOOKMARK_HEX_LEN || decode_hex(&hex).is_none() {
            return false;
        }
        if self.entries.get(key).is_some_and(|old| old == &hex) {
            return false;
        }
        let prev = self.entries.insert(key.to_string(), hex);
        let mut evicted = Vec::new();
        while self.entries.len() > MAX_ENTRIES || self.approx_json_bytes() > MAX_STORE_BYTES {
            let evict = self
                .entries
                .keys()
                .find(|candidate| candidate.as_str() != key && !active.contains(*candidate))
                .cloned();
            let Some(evict) = evict else {
                // Only active/protected entries remain and the new entry does not fit: roll back.
                if let Some(old) = prev {
                    self.entries.insert(key.to_string(), old);
                } else {
                    self.entries.remove(key);
                }
                for (k, v) in evicted {
                    self.entries.insert(k, v);
                }
                return false;
            };
            if let Some(val) = self.entries.remove(&evict) {
                evicted.push((evict, val));
            }
        }
        true
    }

    fn insert(&mut self, path: &Path, hex: String, active: &HashSet<String>) -> bool {
        self.set_key(&key_of(path), hex, active)
    }

    fn prune(&mut self, keep: &HashSet<PathBuf>, active: &HashSet<String>) {
        let mut keys = HashSet::new();
        for path in keep {
            for candidate in lookup_key_candidates(path) {
                keys.insert(candidate);
            }
            if let Ok(canon) = std::fs::canonicalize(path) {
                for candidate in lookup_key_candidates(&canon) {
                    keys.insert(candidate);
                }
            }
        }
        for key in active {
            keys.insert(key.clone());
            keys.insert(normalize_key_string(key));
        }
        self.entries.retain(|key, _| keys.contains(key) || keys.contains(&normalize_key_string(key)));
    }
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
trait Backend: Send + Sync + 'static {
    type Handle: Clone + 'static;

    fn resolve(&self, bytes: &[u8]) -> Option<(PathBuf, bool, Self::Handle)>;
    fn start(&self, handle: &Self::Handle) -> Option<Self::Handle>;
    fn stop(&self, handle: &Self::Handle);
    fn refresh(&self, handle: &Self::Handle) -> Option<Vec<u8>>;
    fn create_bookmark(&self, path: &Path, is_dir: bool, active: Option<&Self::Handle>) -> Option<Vec<u8>>;
    fn inside_app_or_container(&self, path: &Path) -> bool;
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
struct ActiveScope<B: Backend> {
    key: PathBuf,
    handle: B::Handle,
    registry: Arc<Mutex<HashMap<PathBuf, Weak<ActiveScope<B>>>>>,
    backend: Arc<B>,
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
impl<B: Backend> Drop for ActiveScope<B> {
    fn drop(&mut self) {
        {
            let mut reg = lock(&self.registry);
            if reg.get(&self.key).is_some_and(|weak| weak.strong_count() == 0) {
                reg.remove(&self.key);
            }
        }
        self.backend.stop(&self.handle);
    }
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
struct Guard<B: Backend>(Option<Arc<ActiveScope<B>>>);

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
impl<B: Backend> Default for Guard<B> {
    fn default() -> Self {
        Self(None)
    }
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
impl<B: Backend> Clone for Guard<B> {
    fn clone(&self) -> Self {
        Self(self.0.clone())
    }
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
#[allow(dead_code)]
impl<B: Backend> Guard<B> {
    fn is_active(&self) -> bool {
        self.0.is_some()
    }
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
struct StoreState {
    store: Store,
    dirty: bool,
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
struct Coordinator<B: Backend> {
    backend: Arc<B>,
    store_path: Option<PathBuf>,
    save: Mutex<()>,
    store: Mutex<Option<StoreState>>,
    registry: Arc<Mutex<HashMap<PathBuf, Weak<ActiveScope<B>>>>>,
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
fn ensure_store<'a>(guard: &'a mut Option<StoreState>, path: Option<&Path>) -> &'a mut StoreState {
    guard.get_or_insert_with(|| StoreState { store: path.map(Store::load).unwrap_or_default(), dirty: false })
}

#[cfg(any(test, all(target_os = "macos", feature = "mas")))]
impl<B: Backend> Coordinator<B> {
    fn new(backend: B, store_path: Option<PathBuf>) -> Self {
        Self {
            backend: Arc::new(backend),
            store_path,
            save: Mutex::new(()),
            store: Mutex::new(None),
            registry: Arc::new(Mutex::new(HashMap::new())),
        }
    }

    fn with_store<R>(&self, f: impl FnOnce(&mut StoreState) -> R) -> R {
        let store_path = self.store_path.clone();
        let mut guard = lock(&self.store);
        let state = ensure_store(&mut guard, store_path.as_deref());
        f(state)
    }

    fn persist_latest(&self) {
        let _save = lock(&self.save);
        let Some(path) = self.store_path.clone() else { return };
        let snapshot = {
            let mut guard = lock(&self.store);
            let Some(state) = guard.as_mut() else { return };
            if !state.dirty {
                return;
            }
            state.dirty = false;
            state.store.clone()
        };
        if let Err(e) = snapshot.save(&path) {
            tracing::warn!("can't save bookmarks {}: {e}", path.display());
            let mut guard = lock(&self.store);
            if let Some(state) = guard.as_mut() {
                state.dirty = true;
            }
        }
    }

    #[cfg_attr(not(all(target_os = "macos", feature = "mas")), allow(dead_code))]
    fn save_if_dirty(&self) {
        self.persist_latest();
    }

    fn active_key_set(&self) -> HashSet<String> {
        let reg = lock(&self.registry);
        let mut keys = HashSet::new();
        for (key, weak) in reg.iter() {
            if weak.strong_count() > 0 {
                keys.insert(key.to_string_lossy().into_owned());
            }
        }
        keys
    }

    fn find_active_scope(&self, path: &Path) -> Option<Arc<ActiveScope<B>>> {
        if path.as_os_str().is_empty() {
            return None;
        }
        let candidates = path_variants(path);
        let reg = lock(&self.registry);
        let mut found = None;
        for candidate in &candidates {
            if let Some(scope) = reg.get(candidate).and_then(Weak::upgrade) {
                found = Some(scope);
                break;
            }
        }
        found
    }

    fn acquire_inner(&self, path: &Path) -> (PathBuf, Guard<B>) {
        if path.as_os_str().is_empty() {
            return (path.to_path_buf(), Guard(None));
        }
        let normalized = normalize_lexical(path);
        if self.backend.inside_app_or_container(&normalized) {
            return (path.to_path_buf(), Guard(None));
        }
        if let Some(scope) = self.find_active_scope(&normalized) {
            return (path.to_path_buf(), Guard(Some(scope)));
        }
        let stored = self.with_store(|state| {
            let key = state.store.lookup_key(path)?;
            let hex = state.store.entries.get(&key)?.clone();
            Some((key, hex))
        });
        let mut resolved = None;
        let mut old_key = None;
        let mut old_hex = None;
        if let Some((key, hex)) = stored
            && let Some(bytes) = decode_hex(&hex)
            && let Some((resolved_path, stale, handle)) = self.backend.resolve(&bytes)
        {
            let resolved_path = if resolved_path.as_os_str().is_empty() {
                path.to_path_buf()
            } else {
                resolved_path
            };
            old_key = Some(key);
            old_hex = Some(hex);
            resolved = Some((resolved_path, stale, handle));
        }
        let Some((resolved_path, stale, handle)) = resolved else {
            return (path.to_path_buf(), Guard(None));
        };
        let key = key_of(&resolved_path);
        // Only refresh a non-stale moved alias when the new key is missing or holds different data,
        // avoiding redundant bookmark creation and disk writes on repeated lookups via the old path.
        let key_changed = old_key.as_deref() != Some(key.as_str())
            && (stale
                || self.with_store(|state| state.store.entries.get(&key).map(String::as_str) != old_hex.as_deref()));
        if let Some(existing) = self.find_active_scope(&resolved_path) {
            if stale || key_changed {
                self.refresh_bookmark(&existing.handle, path, &resolved_path, old_key.as_deref());
            }
            return (resolved_path, Guard(Some(existing)));
        }
        let Some(resource) = self.backend.start(&handle) else {
            tracing::warn!("can't access {}", resolved_path.display());
            if stale {
                self.refresh_bookmark(&handle, path, &resolved_path, old_key.as_deref());
            }
            return (path.to_path_buf(), Guard(None));
        };
        let candidates = path_variants(&resolved_path);
        let scope = {
            let mut reg = lock(&self.registry);
            let mut existing = None;
            for candidate in &candidates {
                if let Some(found) = reg.get(candidate).and_then(Weak::upgrade) {
                    existing = Some(found);
                    break;
                }
            }
            if let Some(existing) = existing {
                drop(reg);
                self.backend.stop(&resource);
                if stale || key_changed {
                    self.refresh_bookmark(&existing.handle, path, &resolved_path, old_key.as_deref());
                }
                return (resolved_path, Guard(Some(existing)));
            }
            let scope = Arc::new(ActiveScope {
                key: PathBuf::from(&key),
                handle: resource,
                registry: self.registry.clone(),
                backend: self.backend.clone(),
            });
            reg.insert(PathBuf::from(&key), Arc::downgrade(&scope));
            scope
        };
        if stale || key_changed {
            self.refresh_bookmark(&scope.handle, path, &resolved_path, old_key.as_deref());
        }
        (resolved_path, Guard(Some(scope)))
    }

    fn acquire(&self, path: &Path) -> Guard<B> {
        self.acquire_inner(path).1
    }

    #[cfg_attr(not(all(target_os = "macos", feature = "mas")), allow(dead_code))]
    fn resolve_and_acquire(&self, path: &Path) -> (PathBuf, Guard<B>) {
        self.acquire_inner(path)
    }

    fn remember(&self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let abs = normalize_lexical(path);
        let Ok(meta) = std::fs::metadata(&abs) else { return };
        if self.backend.inside_app_or_container(&abs) {
            return;
        }
        let active = self.find_active_scope(&abs);
        let Some(data) = self.backend.create_bookmark(&abs, meta.is_dir(), active.as_ref().map(|scope| &scope.handle)) else {
            tracing::warn!("can't create bookmark for {}", abs.display());
            return;
        };
        let hex = encode_hex(&data);
        let active_keys = self.active_key_set();
        let changed = self.with_store(|state| {
            let changed = state.store.insert(&abs, hex, &active_keys);
            if changed {
                state.dirty = true;
            }
            changed
        });
        if changed {
            self.persist_latest();
        }
    }

    /// Record a security-scoped bookmark for `to` after renaming `from` in place, reusing `from`'s
    /// active scoped handle when `to` does not have one yet. Returns `true` when `to` is now
    /// covered (inside the app/container or persisted in the store), so the caller may safely
    /// forget `from` once its old guards drop.
    #[cfg_attr(not(all(target_os = "macos", feature = "mas")), allow(dead_code))]
    fn remember_renamed(&self, from: &Path, to: &Path) -> bool {
        if to.as_os_str().is_empty() {
            return false;
        }
        let abs_to = normalize_lexical(to);
        let Ok(meta) = std::fs::metadata(&abs_to) else { return false };
        if self.backend.inside_app_or_container(&abs_to) {
            return true;
        }
        let abs_from = normalize_lexical(from);
        let active = self.find_active_scope(&abs_to).or_else(|| self.find_active_scope(&abs_from));
        let Some(data) = self.backend.create_bookmark(&abs_to, meta.is_dir(), active.as_ref().map(|scope| &scope.handle)) else {
            tracing::warn!("can't create bookmark for renamed {}", abs_to.display());
            return false;
        };
        let hex = encode_hex(&data);
        let active_keys = self.active_key_set();
        let changed = self.with_store(|state| {
            let changed = state.store.insert(&abs_to, hex, &active_keys);
            if changed {
                state.dirty = true;
            }
            changed
        });
        if changed {
            self.persist_latest();
        }
        true
    }

    fn forget(&self, path: &Path) {
        if path.as_os_str().is_empty() {
            return;
        }
        let changed = {
            let store_path = self.store_path.clone();
            let mut guard = lock(&self.store);
            let state = ensure_store(&mut guard, store_path.as_deref());
            let keys = state.store.matching_keys(path);
            if keys.is_empty() {
                false
            } else {
                let mut candidates = HashSet::new();
                for candidate in lookup_key_candidates(path) {
                    candidates.insert(candidate);
                }
                for key in &keys {
                    for variant in path_variants(Path::new(key)) {
                        candidates.insert(string_of(&variant));
                    }
                }
                let active = {
                    let reg = lock(&self.registry);
                    reg.iter().any(|(registry_key, weak)| {
                        weak.strong_count() > 0 && {
                            let name = string_of(registry_key);
                            candidates.contains(&name) || candidates.contains(&normalize_key_string(&name))
                        }
                    })
                };
                if active {
                    false
                } else {
                    let mut changed = false;
                    for key in keys {
                        if state.store.entries.remove(&key).is_some() {
                            changed = true;
                        }
                    }
                    if changed {
                        state.dirty = true;
                    }
                    changed
                }
            }
        };
        if changed {
            self.persist_latest();
        }
    }

    fn prune(&self, keep: &HashSet<PathBuf>) {
        let changed = {
            let store_path = self.store_path.clone();
            let mut guard = lock(&self.store);
            let state = ensure_store(&mut guard, store_path.as_deref());
            let active = {
                let reg = lock(&self.registry);
                reg.iter()
                    .filter(|(_, weak)| weak.strong_count() > 0)
                    .map(|(key, _)| string_of(key))
                    .collect::<HashSet<_>>()
            };
            let before = state.store.entries.len();
            state.store.prune(keep, &active);
            let changed = state.store.entries.len() != before;
            if changed {
                state.dirty = true;
            }
            changed
        };
        if changed {
            self.persist_latest();
        }
    }

    fn refresh_bookmark(&self, handle: &B::Handle, requested: &Path, resolved: &Path, old_key: Option<&str>) {
        let Some(data) = self.backend.refresh(handle) else {
            tracing::debug!("can't refresh bookmark for {}", resolved.display());
            return;
        };
        let hex = encode_hex(&data);
        let new_key = key_of(resolved);
        let active = self.active_key_set();
        let changed = self.with_store(|state| {
            let mut changed = false;
            let mut protected = active;
            protected.insert(new_key.clone());
            let mut keep_keys: Vec<String> = vec![new_key.clone()];
            if let Some(old) = old_key {
                let old_owned = old.to_string();
                protected.insert(old_owned.clone());
                if normalize_key_string(old) != new_key {
                    if !keep_keys.contains(&old_owned) {
                        keep_keys.push(old_owned);
                    }
                } else if old_owned != new_key && state.store.entries.remove(&old_owned).is_some() {
                    changed = true;
                }
            }
            for candidate in lookup_key_candidates(requested) {
                if !keep_keys.contains(&candidate)
                    && !protected.contains(&candidate)
                    && state.store.entries.remove(&candidate).is_some()
                {
                    changed = true;
                }
            }
            for key in keep_keys {
                if state.store.entries.get(&key).is_some_and(|existing| existing == &hex) {
                    continue;
                }
                if state.store.set_key(&key, hex.clone(), &protected) {
                    changed = true;
                }
            }
            if changed {
                state.dirty = true;
            }
            changed
        });
        if changed {
            self.persist_latest();
        }
    }
}

#[cfg(all(target_os = "macos", feature = "mas"))]
use objc2::rc::Retained;
#[cfg(all(target_os = "macos", feature = "mas"))]
use objc2_foundation::{NSData, NSString, NSURL, NSURLBookmarkCreationOptions, NSURLBookmarkResolutionOptions};

#[cfg(all(target_os = "macos", feature = "mas"))]
#[derive(Clone, Default)]
pub struct ScopeGuard(Option<Arc<ActiveScope<MasBackend>>>);

#[cfg(all(target_os = "macos", feature = "mas"))]
impl ScopeGuard {
    pub fn is_active(&self) -> bool {
        self.0.is_some()
    }
}

#[cfg(all(target_os = "macos", feature = "mas"))]
impl std::fmt::Debug for ScopeGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_tuple("ScopeGuard").field(&self.is_active()).finish()
    }
}

// SAFETY: The NSURL is immutable after resolution, and its security-scoped resource is started
// once on creation and stopped once when the last Arc drops.
#[cfg(all(target_os = "macos", feature = "mas"))]
#[allow(unsafe_code)]
unsafe impl Send for ActiveScope<MasBackend> {}

// SAFETY: The NSURL is immutable after resolution; the balanced start/stop lifecycle is owned by
// the Arc and never mutated through shared references.
#[cfg(all(target_os = "macos", feature = "mas"))]
#[allow(unsafe_code)]
unsafe impl Sync for ActiveScope<MasBackend> {}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
#[derive(Clone, Default, Debug)]
#[allow(dead_code)]
pub struct ScopeGuard(());

#[cfg(not(all(target_os = "macos", feature = "mas")))]
impl ScopeGuard {
    pub fn is_active(&self) -> bool {
        false
    }
}

#[cfg(all(target_os = "macos", feature = "mas"))]
struct MasBackend;

#[cfg(all(target_os = "macos", feature = "mas"))]
fn store_path() -> Option<PathBuf> {
    crate::app::app_dirs().map(|d| d.config().join("bookmarks.json"))
}

#[cfg(all(target_os = "macos", feature = "mas"))]
fn coordinator() -> &'static Coordinator<MasBackend> {
    static COORD: OnceLock<Coordinator<MasBackend>> = OnceLock::new();
    COORD.get_or_init(|| Coordinator::new(MasBackend, store_path()))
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
impl Backend for MasBackend {
    type Handle = Retained<NSURL>;

    fn resolve(&self, bytes: &[u8]) -> Option<(PathBuf, bool, Self::Handle)> {
        let (url, stale) = resolve_bookmark(bytes)?;
        let path = url.path().map(|p| PathBuf::from(p.to_string())).unwrap_or_default();
        Some((path, stale, url))
    }

    fn start(&self, handle: &Self::Handle) -> Option<Self::Handle> {
        // SAFETY: start/stop stay balanced through ActiveScope ownership.
        #[allow(unsafe_code)]
        let started = unsafe { handle.startAccessingSecurityScopedResource() };
        if started { Some(handle.clone()) } else { None }
    }

    fn stop(&self, handle: &Self::Handle) {
        // SAFETY: called only for a handle whose startAccessingSecurityScopedResource returned true.
        #[allow(unsafe_code)]
        unsafe {
            handle.stopAccessingSecurityScopedResource();
        }
    }

    fn refresh(&self, handle: &Self::Handle) -> Option<Vec<u8>> {
        match handle.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(NSURLBookmarkCreationOptions::WithSecurityScope, None, None) {
            Ok(data) => Some(data.to_vec()),
            Err(e) => {
                tracing::debug!("can't refresh bookmark: {e}");
                None
            }
        }
    }

    fn create_bookmark(&self, path: &Path, is_dir: bool, active: Option<&Self::Handle>) -> Option<Vec<u8>> {
        let url = match active {
            Some(url) => url.clone(),
            None => file_url(path, is_dir),
        };
        match url.bookmarkDataWithOptions_includingResourceValuesForKeys_relativeToURL_error(NSURLBookmarkCreationOptions::WithSecurityScope, None, None) {
            Ok(data) => Some(data.to_vec()),
            Err(e) => {
                tracing::debug!("can't create bookmark for {}: {e}", path.display());
                None
            }
        }
    }

    fn inside_app_or_container(&self, path: &Path) -> bool {
        inside_app_or_container(path)
    }
}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn acquire(path: &Path) -> ScopeGuard {
    ScopeGuard(coordinator().acquire(path).0)
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn acquire(_path: &Path) -> ScopeGuard {
    ScopeGuard(())
}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn resolve_and_acquire(path: &Path) -> (PathBuf, ScopeGuard) {
    let (resolved, guard) = coordinator().resolve_and_acquire(path);
    (resolved, ScopeGuard(guard.0))
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn resolve_and_acquire(path: &Path) -> (PathBuf, ScopeGuard) {
    (path.to_path_buf(), ScopeGuard(()))
}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn remember(path: &Path) {
    coordinator().remember(path);
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn remember(_path: &Path) {}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn remember_renamed(from: &Path, to: &Path) -> bool {
    coordinator().remember_renamed(from, to)
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn remember_renamed(_from: &Path, _to: &Path) -> bool {
    true
}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn forget(path: &Path) {
    coordinator().forget(path);
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn forget(_path: &Path) {}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn prune(keep: &std::collections::HashSet<PathBuf>) {
    coordinator().prune(keep);
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn prune(_keep: &std::collections::HashSet<PathBuf>) {}

#[cfg(all(target_os = "macos", feature = "mas"))]
pub fn save_if_dirty() {
    coordinator().save_if_dirty();
}

#[cfg(not(all(target_os = "macos", feature = "mas")))]
pub fn save_if_dirty() {}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;
    use std::path::PathBuf;

    struct TempDir(PathBuf);

    impl TempDir {
        fn new(tag: &str) -> Self {
            use std::sync::atomic::{AtomicU64, Ordering};
            static NEXT: AtomicU64 = AtomicU64::new(0);
            let id = NEXT.fetch_add(1, Ordering::Relaxed);
            let path = std::env::temp_dir().join(format!("bookmarks-{tag}-{}-{id}", std::process::id()));
            let _ = std::fs::remove_dir_all(&path);
            std::fs::create_dir_all(&path).expect("create temp dir");
            Self(path)
        }

        fn child(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TempDir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    #[derive(Clone, Debug, PartialEq, Eq)]
    struct FakeHandle {
        path: PathBuf,
    }

    struct FakeBookmark {
        path: PathBuf,
        stale: bool,
    }

    #[derive(Default)]
    struct FakeCounters {
        starts: usize,
        stops: usize,
        refreshes: usize,
        creates: usize,
        active: usize,
        active_reuses: usize,
        start_paths: Vec<PathBuf>,
        stop_paths: Vec<PathBuf>,
        refresh_paths: Vec<PathBuf>,
    }

    struct FakeState {
        next_id: u64,
        bookmarks: HashMap<u64, FakeBookmark>,
        bookmark_by_path: HashMap<PathBuf, u64>,
        start_ok: HashMap<PathBuf, bool>,
        inside: bool,
        counters: FakeCounters,
    }

    impl Default for FakeState {
        fn default() -> Self {
            Self {
                next_id: 1,
                bookmarks: HashMap::new(),
                bookmark_by_path: HashMap::new(),
                start_ok: HashMap::new(),
                inside: false,
                counters: FakeCounters::default(),
            }
        }
    }

    #[derive(Clone)]
    struct FakeBackend {
        state: Arc<Mutex<FakeState>>,
    }

    impl FakeBackend {
        fn new() -> Self {
            Self { state: Arc::new(Mutex::new(FakeState::default())) }
        }

        fn new_bookmark(state: &mut FakeState, path: &Path) -> Vec<u8> {
            let id = state.next_id;
            state.next_id += 1;
            let normalized = normalize_lexical(path);
            state.bookmarks.insert(id, FakeBookmark { path: normalized.clone(), stale: false });
            state.bookmark_by_path.insert(normalized, id);
            format!("fake:{id}").into_bytes()
        }

        fn mark_stale(&self, path: &Path, stale: bool) {
            let mut state = lock(&self.state);
            let key = normalize_lexical(path);
            if let Some(id) = state.bookmark_by_path.get(&key).copied()
                && let Some(bookmark) = state.bookmarks.get_mut(&id)
            {
                bookmark.stale = stale;
            }
        }

        fn move_bookmark(&self, from: &Path, to: &Path) {
            let mut state = lock(&self.state);
            let from_key = normalize_lexical(from);
            let to_key = normalize_lexical(to);
            if let Some(id) = state.bookmark_by_path.remove(&from_key) {
                if let Some(bookmark) = state.bookmarks.get_mut(&id) {
                    bookmark.path = to_key.clone();
                }
                state.bookmark_by_path.insert(to_key, id);
            }
        }

        fn set_start_ok(&self, path: &Path, ok: bool) {
            let mut state = lock(&self.state);
            state.start_ok.insert(normalize_lexical(path), ok);
        }

        fn with<R>(&self, f: impl FnOnce(&FakeState) -> R) -> R {
            let state = lock(&self.state);
            f(&state)
        }

        fn starts(&self) -> usize {
            self.with(|s| s.counters.starts)
        }

        fn stops(&self) -> usize {
            self.with(|s| s.counters.stops)
        }

        fn refreshes(&self) -> usize {
            self.with(|s| s.counters.refreshes)
        }

        fn active(&self) -> usize {
            self.with(|s| s.counters.active)
        }

        fn active_reuses(&self) -> usize {
            self.with(|s| s.counters.active_reuses)
        }

        fn creates(&self) -> usize {
            self.with(|s| s.counters.creates)
        }

        fn refresh_paths(&self) -> Vec<PathBuf> {
            self.with(|s| s.counters.refresh_paths.clone())
        }

        fn start_paths(&self) -> Vec<PathBuf> {
            self.with(|s| s.counters.start_paths.clone())
        }

        fn stop_paths(&self) -> Vec<PathBuf> {
            self.with(|s| s.counters.stop_paths.clone())
        }
    }

    impl Backend for FakeBackend {
        type Handle = FakeHandle;

        fn resolve(&self, bytes: &[u8]) -> Option<(PathBuf, bool, Self::Handle)> {
            let text = std::str::from_utf8(bytes).ok()?;
            let id = text.strip_prefix("fake:")?.parse::<u64>().ok()?;
            let state = lock(&self.state);
            let bookmark = state.bookmarks.get(&id)?;
            Some((bookmark.path.clone(), bookmark.stale, FakeHandle { path: bookmark.path.clone() }))
        }

        fn start(&self, handle: &Self::Handle) -> Option<Self::Handle> {
            let mut state = lock(&self.state);
            state.counters.starts += 1;
            state.counters.start_paths.push(handle.path.clone());
            if state.start_ok.get(&handle.path).copied().unwrap_or(true) {
                state.counters.active += 1;
                Some(handle.clone())
            } else {
                None
            }
        }

        fn stop(&self, handle: &Self::Handle) {
            let mut state = lock(&self.state);
            state.counters.stops += 1;
            state.counters.stop_paths.push(handle.path.clone());
            state.counters.active = state.counters.active.saturating_sub(1);
        }

        fn refresh(&self, handle: &Self::Handle) -> Option<Vec<u8>> {
            let mut state = lock(&self.state);
            state.counters.refreshes += 1;
            state.counters.refresh_paths.push(handle.path.clone());
            Some(Self::new_bookmark(&mut state, &handle.path))
        }

        fn create_bookmark(&self, path: &Path, _is_dir: bool, active: Option<&Self::Handle>) -> Option<Vec<u8>> {
            let mut state = lock(&self.state);
            state.counters.creates += 1;
            if active.is_some() {
                state.counters.active_reuses += 1;
            }
            Some(Self::new_bookmark(&mut state, path))
        }

        fn inside_app_or_container(&self, _path: &Path) -> bool {
            self.with(|s| s.inside)
        }
    }

    fn setup(tag: &str) -> (TempDir, FakeBackend, Coordinator<FakeBackend>) {
        let dir = TempDir::new(tag);
        let backend = FakeBackend::new();
        let coord = Coordinator::new(backend.clone(), Some(dir.child("bookmarks.json")));
        (dir, backend, coord)
    }

    fn touch(path: &Path) {
        std::fs::write(path, b"x").expect("write test file");
    }

    #[test]
    fn scope_guard_is_send_sync_static() {
        fn assert_bounds<T: Send + Sync + 'static>() {}
        assert_bounds::<ScopeGuard>();
    }

    #[test]
    fn refcounted_scope_start_stop_balance() {
        let (dir, backend, coord) = setup("refcount");
        let file = dir.child("a.pdf");
        touch(&file);
        coord.remember(&file);
        assert_eq!(backend.creates(), 1);

        let g1 = coord.acquire(&file);
        assert!(g1.is_active());
        assert_eq!(backend.starts(), 1);
        assert_eq!(backend.stops(), 0);
        assert_eq!(backend.active(), 1);

        let g2 = coord.acquire(&file);
        assert!(g2.is_active());
        assert_eq!(backend.starts(), 1, "second guard reuses the active scope");

        drop(g1);
        assert_eq!(backend.stops(), 0, "dropping one guard keeps the scope active");
        assert!(g2.is_active());
        assert_eq!(backend.active(), 1);

        drop(g2);
        assert_eq!(backend.stops(), 1);
        assert_eq!(backend.active(), 0);

        let g3 = coord.acquire(&file);
        assert!(g3.is_active());
        assert_eq!(backend.starts(), 2, "re-opening starts a fresh scope");
        drop(g3);
        assert_eq!(backend.stops(), 2);
        assert_eq!(backend.start_paths(), vec![normalize_lexical(&file), normalize_lexical(&file)]);
        assert_eq!(backend.stop_paths(), vec![normalize_lexical(&file), normalize_lexical(&file)]);
    }

    #[test]
    fn failed_start_is_inert_and_returns_requested_path() {
        let (dir, backend, coord) = setup("failstart");
        let file = dir.child("locked.pdf");
        touch(&file);
        coord.remember(&file);
        backend.set_start_ok(&file, false);

        let (resolved, guard) = coord.acquire_inner(&file);
        assert_eq!(resolved, file);
        assert!(!guard.is_active());
        assert_eq!(backend.starts(), 1);
        assert_eq!(backend.stops(), 0);

        drop(guard);
        assert_eq!(backend.stops(), 0);
        assert_eq!(backend.active(), 0);

        let (resolved2, guard2) = coord.acquire_inner(&file);
        assert_eq!(resolved2, file);
        assert!(!guard2.is_active());
        assert_eq!(backend.starts(), 2, "failed starts must not populate the registry");
        assert_eq!(backend.stops(), 0);
        drop(guard2);
        assert_eq!(backend.stops(), 0);
    }

    #[test]
    fn failed_start_still_refreshes_stale_bookmark() {
        let (dir, backend, coord) = setup("failstale");
        let file = dir.child("locked.pdf");
        touch(&file);
        coord.remember(&file);
        let key = key_of(&file);
        let before = coord.with_store(|s| s.store.entries.get(&key).cloned()).expect("bookmark stored");
        backend.set_start_ok(&file, false);
        backend.mark_stale(&file, true);

        let (resolved, guard) = coord.acquire_inner(&file);
        assert_eq!(resolved, file);
        assert!(!guard.is_active());
        assert_eq!(backend.starts(), 1);
        assert_eq!(backend.stops(), 0);
        assert_eq!(backend.refreshes(), 1);
        let after = coord.with_store(|s| s.store.entries.get(&key).cloned()).expect("refreshed bookmark stored");
        assert_ne!(before, after);
    }

    #[test]
    fn stale_bookmark_refreshes_and_persists() {
        let (dir, backend, coord) = setup("stale");
        let file = dir.child("doc.pdf");
        touch(&file);
        coord.remember(&file);
        let key = key_of(&file);
        let before = coord.with_store(|s| s.store.entries.get(&key).cloned()).expect("bookmark stored");
        backend.mark_stale(&file, true);

        let guard = coord.acquire(&file);
        assert!(guard.is_active());
        assert_eq!(backend.refreshes(), 1);
        assert_eq!(backend.refresh_paths(), vec![normalize_lexical(&file)]);
        let after = coord.with_store(|s| s.store.entries.get(&key).cloned()).expect("refreshed bookmark stored");
        assert_ne!(before, after);
        let entries = coord.with_store(|s| s.store.entries.len());
        assert_eq!(entries, 1, "stale refresh must not duplicate the same path");

        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.child("bookmarks.json")).expect("bookmarks saved")).expect("valid json");
        assert_eq!(saved["version"], 1);
        assert_eq!(saved["entries"].as_object().and_then(|e| e.get(&key)).and_then(|v| v.as_str()), Some(after.as_str()));
        drop(guard);
    }

    #[test]
    fn moved_bookmark_rekeys_and_keeps_old_alias() {
        let (dir, backend, coord) = setup("moved");
        let old = dir.child("old.pdf");
        let new = dir.child("new.pdf");
        touch(&old);
        touch(&new);
        coord.remember(&old);
        backend.move_bookmark(&old, &new);

        let (resolved, guard) = coord.acquire_inner(&old);
        assert_eq!(resolved, normalize_lexical(&new));
        assert!(guard.is_active());
        assert_eq!(backend.refreshes(), 1);

        let old_key = key_of(&old);
        let new_key = key_of(&new);
        let (old_hex, new_hex) = coord.with_store(|s| {
            (s.store.entries.get(&old_key).cloned(), s.store.entries.get(&new_key).cloned())
        });
        assert!(new_hex.is_some(), "moved path stored under new key");
        assert!(old_hex.is_some(), "old key kept as an alias");
        assert_eq!(old_hex, new_hex, "old alias points to the refreshed bookmark");
        assert_eq!(coord.with_store(|s| s.store.entries.len()), 2, "no duplicate raw/canonical entries");

        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.child("bookmarks.json")).expect("bookmarks saved")).expect("valid json");
        let entries = saved["entries"].as_object().expect("entries object");
        assert_eq!(entries.len(), 2);
        assert_eq!(entries.get(&old_key).and_then(|v| v.as_str()), new_hex.as_deref());
        assert_eq!(entries.get(&new_key).and_then(|v| v.as_str()), new_hex.as_deref());
        drop(guard);
    }

    #[test]
    fn remember_reuses_active_scope_handle() {
        let (dir, backend, coord) = setup("reuse");
        let file = dir.child("reuse.pdf");
        touch(&file);
        coord.remember(&file);
        let guard = coord.acquire(&file);
        assert!(guard.is_active());
        assert_eq!(backend.active_reuses(), 0);
        coord.remember(&file);
        assert_eq!(backend.creates(), 2);
        assert_eq!(backend.active_reuses(), 1, "remember should reuse the active security-scoped url");
        drop(guard);
    }

    #[test]
    fn forget_skips_active_guard_and_deletes_after_drop() {
        let (dir, _backend, coord) = setup("forget");
        let file = dir.child("f.pdf");
        touch(&file);
        coord.remember(&file);
        let key = key_of(&file);
        assert!(coord.with_store(|s| s.store.entries.contains_key(&key)));

        let guard = coord.acquire(&file);
        assert!(guard.is_active());
        coord.forget(&file);
        assert!(coord.with_store(|s| s.store.entries.contains_key(&key)), "active bookmark must not be forgotten");

        drop(guard);
        coord.forget(&file);
        assert!(!coord.with_store(|s| s.store.entries.contains_key(&key)), "inactive bookmark is forgotten");
        let saved: serde_json::Value = serde_json::from_str(&std::fs::read_to_string(dir.child("bookmarks.json")).expect("bookmarks saved")).expect("valid json");
        assert!(saved["entries"].as_object().expect("entries object").is_empty());
    }

    #[test]
    fn prune_keeps_active_and_retained_paths() {
        let (dir, _backend, coord) = setup("prune");
        let active = dir.child("active.pdf");
        let retained = dir.child("retained.pdf");
        let stale = dir.child("stale.pdf");
        for path in [&active, &retained, &stale] {
            touch(path);
            coord.remember(path);
        }
        let guard = coord.acquire(&active);
        assert!(guard.is_active());
        let keep: HashSet<PathBuf> = [retained.clone()].into_iter().collect();
        coord.prune(&keep);
        let keys: HashSet<String> = coord.with_store(|s| s.store.entries.keys().cloned().collect());
        assert!(keys.contains(&key_of(&active)), "active path kept");
        assert!(keys.contains(&key_of(&retained)), "retained path kept");
        assert!(!keys.contains(&key_of(&stale)), "unreferenced path pruned");
        drop(guard);
    }

    #[test]
    fn hex_validation_and_decode_limits() {
        let bytes = [0x00, 0x0f, 0xa5, 0xff];
        let hex = encode_hex(&bytes);
        assert_eq!(hex, "000fa5ff");
        assert_eq!(decode_hex(&hex), Some(bytes.to_vec()));
        assert_eq!(decode_hex("000FA5FF"), Some(bytes.to_vec()));
        assert_eq!(decode_hex(""), None);
        assert_eq!(decode_hex("abc"), None);
        assert_eq!(decode_hex("zz"), None);
        let too_long = "00".repeat(MAX_BOOKMARK_HEX_LEN / 2 + 1);
        assert_eq!(decode_hex(&too_long), None);
        let max = "00".repeat(MAX_BOOKMARK_HEX_LEN / 2);
        assert!(decode_hex(&max).is_some());
    }

    #[test]
    fn store_load_rejects_unsupported_corrupt_and_oversized() {
        let dir = TempDir::new("load");
        let path = dir.child("bookmarks.json");

        std::fs::write(&path, r#"{"version":2,"entries":{"/a":"00"}}"#).unwrap();
        let loaded = Store::load(&path);
        assert_eq!(loaded.version, 1);
        assert!(loaded.entries.is_empty(), "unsupported version must reset the store");

        std::fs::write(&path, "{not json").unwrap();
        assert!(Store::load(&path).entries.is_empty());

        let big_hex = "aa".repeat(MAX_BOOKMARK_HEX_LEN / 2 + 1);
        std::fs::write(&path, format!(r#"{{"version":1,"entries":{{"/big":"{big_hex}","/ok":"00ff"}}}}"#)).unwrap();
        let loaded = Store::load(&path);
        assert!(!loaded.entries.contains_key("/big"), "oversized hex entry skipped");
        assert_eq!(loaded.entries.get("/ok").map(String::as_str), Some("00ff"));

        std::fs::write(&path, r#"{"version":1,"entries":{"/bad":"zz","/odd":"abc","/empty":"","/ok":"0f"}}"#).unwrap();
        let loaded = Store::load(&path);
        assert_eq!(loaded.entries.len(), 1);
        assert_eq!(loaded.entries.get("/ok").map(String::as_str), Some("0f"));

        let oversized = dir.child("oversized.json");
        let file = std::fs::File::create(&oversized).unwrap();
        file.set_len(MAX_STORE_BYTES as u64 + 1).unwrap();
        drop(file);
        assert!(Store::load(&oversized).entries.is_empty(), "oversized file rejected");

        let mut entries = serde_json::Map::new();
        for i in 0..(MAX_ENTRIES + 10) {
            entries.insert(format!("/p/{i}"), serde_json::Value::String("00".into()));
        }
        let too_many = serde_json::json!({"version": 1, "entries": entries});
        std::fs::write(&path, serde_json::to_string(&too_many).unwrap()).unwrap();
        let loaded = Store::load(&path);
        assert_eq!(loaded.entries.len(), MAX_ENTRIES);

        assert!(Store::load(&dir.child("missing.json")).entries.is_empty());
    }

    #[test]
    fn store_insert_enforces_entry_cap_and_evicts_inactive() {
        let mut store = Store::default();
        let active_path = PathBuf::from("/active.pdf");
        let active_key = key_of(&active_path);
        let mut active = HashSet::new();
        active.insert(active_key.clone());

        assert!(store.insert(&active_path, "00".into(), &active));
        for i in 0..(MAX_ENTRIES - 1) {
            let path = PathBuf::from(format!("/p/{i}.pdf"));
            assert!(store.insert(&path, "00".into(), &active));
        }
        assert_eq!(store.entries.len(), MAX_ENTRIES);

        let extra = PathBuf::from("/z-extra.pdf");
        assert!(store.insert(&extra, "00".into(), &active));
        assert_eq!(store.entries.len(), MAX_ENTRIES);
        assert!(store.entries.contains_key(&active_key), "active key must not be evicted");
        assert!(store.entries.contains_key(&key_of(&extra)));
        assert!(!store.entries.contains_key(&key_of(&PathBuf::from("/p/0.pdf"))), "first inactive entry evicted");

        let before = store.entries.len();
        let oversized = "aa".repeat(MAX_BOOKMARK_HEX_LEN / 2 + 1);
        assert!(!store.insert(Path::new("/bad.pdf"), "zz".into(), &active));
        assert!(!store.insert(Path::new("/big.pdf"), oversized, &active));
        assert_eq!(store.entries.len(), before);

        let mut all_active = Store::default();
        let mut protected = HashSet::new();
        for i in 0..MAX_ENTRIES {
            let path = PathBuf::from(format!("/k/{i}"));
            protected.insert(key_of(&path));
            assert!(all_active.insert(&path, "00".into(), &HashSet::new()));
        }
        assert!(!all_active.insert(Path::new("/new"), "00".into(), &protected));
        assert_eq!(all_active.entries.len(), MAX_ENTRIES);
    }

    #[cfg(unix)]
    #[test]
    fn lexical_normalization_and_private_alias_lookup() {
        assert_eq!(normalize_lexical(Path::new("/a/b/../c/./d")), PathBuf::from("/a/c/d"));
        assert_eq!(normalize_lexical(Path::new("/../a")), PathBuf::from("/a"));
        assert_eq!(normalize_lexical(Path::new("/a/../../b")), PathBuf::from("/b"));
        assert_eq!(private_alias(Path::new("/var/folders/x")), Some(PathBuf::from("/private/var/folders/x")));
        assert_eq!(private_alias(Path::new("/private/var/folders/x")), Some(PathBuf::from("/var/folders/x")));
        assert_eq!(private_alias(Path::new("/tmp/x")), Some(PathBuf::from("/private/tmp/x")));
        assert_eq!(private_alias(Path::new("/private/etc/hosts")), Some(PathBuf::from("/etc/hosts")));
        assert_eq!(private_alias(Path::new("/various/x")), None);

        let mut store = Store::default();
        let stored = PathBuf::from("/private/var/folders/test/doc.pdf");
        assert!(store.insert(&stored, "00ff".into(), &HashSet::new()));
        let expected = key_of(&stored);
        let looked = store.lookup_key(Path::new("/var/folders/test/doc.pdf"));
        assert_eq!(looked.as_deref(), Some(expected.as_str()));

        let public = PathBuf::from("/tmp/bookmarks-alias.pdf");
        assert!(store.insert(&public, "aa".into(), &HashSet::new()));
        let expected = key_of(&public);
        let looked = store.lookup_key(Path::new("/private/tmp/bookmarks-alias.pdf"));
        assert_eq!(looked.as_deref(), Some(expected.as_str()));

        let normalized_target = PathBuf::from("/a/c/doc.pdf");
        assert!(store.insert(&normalized_target, "bb".into(), &HashSet::new()));
        let expected = key_of(&normalized_target);
        let looked = store.lookup_key(Path::new("/a/b/../c/./doc.pdf"));
        assert_eq!(looked.as_deref(), Some(expected.as_str()));
    }

    #[cfg(unix)]
    #[test]
    fn inside_app_or_container_checks_home_temp_and_aliases() {
        let container_id = std::ffi::OsStr::new("container");
        let container_home = Path::new("/Users/alice/Library/Containers/example/Data");
        assert!(inside_app_or_container_with(
            Path::new("/Users/alice/Library/Containers/example/Data/Documents/a.pdf"),
            Some(container_id),
            Some(container_home),
            Some(Path::new("/private/tmp")),
            &[],
        ));
        assert!(!inside_app_or_container_with(
            Path::new("/Users/alice/Documents/a.pdf"),
            Some(container_id),
            Some(Path::new("/Users/alice")),
            Some(Path::new("/private/tmp")),
            &[],
        ));
        assert!(inside_app_or_container_with(
            Path::new("/private/var/folders/x/T/a.pdf"),
            None,
            None,
            Some(Path::new("/var/folders/x/T")),
            &[],
        ));
        assert!(inside_app_or_container_with(
            Path::new("/Users/alice/Library/Caches/App/a.pdf"),
            None,
            None,
            None,
            &[PathBuf::from("/Users/alice/Library/Caches/App")],
        ));
        assert!(!inside_app_or_container_with(
            Path::new("/Users/alice/Documents/a.pdf"),
            None,
            None,
            None,
            &[PathBuf::from("/Users/alice/Library/Application Support/App")],
        ));
        assert!(!inside_app_or_container_with(
            Path::new("/Users/alice/Library/Containers/example/Data/a.pdf"),
            None,
            Some(container_home),
            Some(Path::new("/private/tmp")),
            &[],
        ));
        assert!(!inside_app_or_container(Path::new("/__bookmarks_nonexistent__/a.pdf")));
    }

    #[test]
    fn missing_empty_and_invalid_paths_are_inert() {
        let (dir, backend, coord) = setup("invalid");
        let (path, guard) = coord.acquire_inner(Path::new(""));
        assert!(path.as_os_str().is_empty());
        assert!(!guard.is_active());
        coord.remember(Path::new(""));
        coord.forget(Path::new(""));
        assert_eq!(backend.creates(), 0);
        assert_eq!(backend.starts(), 0);

        let missing = dir.child("missing.pdf");
        let (path, guard) = coord.acquire_inner(&missing);
        assert_eq!(path, missing);
        assert!(!guard.is_active());
        coord.remember(&missing);
        assert_eq!(backend.creates(), 0);

        let file = dir.child("ok.pdf");
        touch(&file);
        let key = key_of(&file);
        coord.with_store(|state| {
            state.store.entries.insert(key.clone(), "not-hex".into());
            state.dirty = false;
        });
        let (path, guard) = coord.acquire_inner(&file);
        assert_eq!(path, file);
        assert!(!guard.is_active());
        assert_eq!(backend.starts(), 0);

        coord.remember(&file);
        assert_eq!(backend.creates(), 1);
        let guard = coord.acquire(&file);
        assert!(guard.is_active());
        drop(guard);
    }

    #[test]
    fn store_insert_enforces_byte_cap_so_save_never_wedges() {
        let dir = TempDir::new("byte-cap");
        let path = dir.child("bookmarks.json");
        let mut store = Store::default();
        let active_path = PathBuf::from("/active/keep.pdf");
        let mut active = HashSet::new();
        active.insert(key_of(&active_path));
        let chunk = "ab".repeat(MAX_BOOKMARK_HEX_LEN / 2);
        assert!(store.insert(&active_path, chunk.clone(), &active));
        // 40 * 128 KiB > 4 MiB while staying far below MAX_ENTRIES (2048).
        for i in 0..40 {
            let p = PathBuf::from(format!("/doc/{i:03}.pdf"));
            assert!(store.insert(&p, chunk.clone(), &active));
        }
        assert!(store.entries.len() < 40);
        assert!(store.entries.contains_key(&key_of(&active_path)));
        assert!(store.save(&path).is_ok(), "store must remain saveable under MAX_STORE_BYTES");
    }
}
