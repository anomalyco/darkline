//! Per-user (`HKCU`) COM registration and safe unregistration for the Windows Explorer PDF
//! thumbnail provider and preview handler.
//!
//! Zero external dependencies so `apps/setup` can depend on it with `default-features = false`
//! and `tear` can run randomized install/upgrade/switch/uninstall sequences against
//! [`MemoryRegistry`] on any OS.

use std::collections::BTreeMap;

/// Deterministic CLSID for the PDF `IThumbnailProvider` (`{DC09B464-22DA-47F7-8884-12296D309045}`).
pub const CLSID_THUMBNAIL_PROVIDER: &str = "{DC09B464-22DA-47F7-8884-12296D309045}";
/// Numeric form of [`CLSID_THUMBNAIL_PROVIDER`] for `windows::core::GUID::from_u128`.
pub const CLSID_THUMBNAIL_PROVIDER_U128: u128 = 0xdc09b464_22da_47f7_8884_12296d309045;

/// Deterministic CLSID for the PDF `IPreviewHandler` (`{6A5C85D6-900D-420D-9200-666C1649E55F}`).
pub const CLSID_PREVIEW_HANDLER: &str = "{6A5C85D6-900D-420D-9200-666C1649E55F}";
/// Numeric form of [`CLSID_PREVIEW_HANDLER`] for `windows::core::GUID::from_u128`.
pub const CLSID_PREVIEW_HANDLER_U128: u128 = 0x6a5c85d6_900d_420d_9200_666c1649e55f;

/// Standard Windows `IThumbnailProvider` `ShellEx` key GUID.
pub const IID_THUMBNAIL_PROVIDER: &str = "{E357FCCD-A995-4576-B01F-234630154E96}";
/// Standard Windows `IPreviewHandler` `ShellEx` key GUID.
pub const IID_PREVIEW_HANDLER: &str = "{8895b1c6-b41f-4c1c-a562-0d564250836f}";

/// Standard Windows 64-bit `prevhost.exe` surrogate AppID (used on x64 and ARM64 Windows).
pub const APPID_PREVHOST_64: &str = "{6d2b5079-2f0b-48dd-ab7f-97cec514d30b}";

/// `HKCU` preview handler allowlist required by Explorer and Outlook.
pub const PREVIEW_HANDLERS_KEY: &str = r"Software\Microsoft\Windows\CurrentVersion\PreviewHandlers";

/// Resource ID of the fallback PDF document icon embedded in the desktop executable
/// (`apps/desktop/build.rs`: `2 ICON`). Negative index selects by `RT_GROUP_ICON` resource ID.
pub const PDF_DOC_ICON_RESOURCE_ID: u16 = 2;

/// Formats the `DefaultIcon` registry value for the PDF ProgID, pointing at the embedded PDF
/// document icon resource (`"<exe>",-2`) so Explorer shows a recognizable PDF icon whenever
/// thumbnails are disabled or unavailable.
pub fn default_icon_value(exe_path: &str) -> String {
    format!("\"{exe_path}\",-{PDF_DOC_ICON_RESOURCE_ID}")
}

/// Parameters identifying one installation of the shell extension.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ShellRegistration<'a> {
    /// Display name from `brand.rs` (used in CLSID descriptions).
    pub app_name: &'a str,
    /// Reverse-DNS bundle identifier from `brand.rs` (owns `Software\<bundle_id>`).
    pub bundle_id: &'a str,
    /// PDF ProgID (normally `<bundle_id>.pdf`).
    pub progid: &'a str,
    /// Full path to the installed shell extension DLL (unquoted, as `InprocServer32` expects).
    pub dll_path: &'a str,
}

impl<'a> ShellRegistration<'a> {
    pub fn backup_key(&self) -> String {
        format!(r"Software\{}\ShellExBackup", self.bundle_id)
    }

    pub fn thumbnail_description(&self) -> String {
        format!("{} PDF Thumbnail Provider", self.app_name)
    }

    pub fn preview_description(&self) -> String {
        format!("{} PDF Preview Handler", self.app_name)
    }
}

/// Minimal `HKCU`-relative registry abstraction used by [`register_shell_handlers`] and
/// [`unregister_shell_handlers`].
pub trait RegistryStore {
    /// Reads a string value; returns `Ok(None)` when the key or value does not exist.
    fn get_string(&self, key: &str, name: &str) -> Result<Option<String>, String>;
    /// Creates `key` (and any missing parents) and writes a `REG_SZ` value.
    fn set_string(&mut self, key: &str, name: &str, value: &str) -> Result<(), String>;
    /// Creates `key` (and any missing parents) and writes a `REG_DWORD` value.
    fn set_u32(&mut self, key: &str, name: &str, value: u32) -> Result<(), String>;
    /// Removes `name` from `key` without creating `key`. Missing key or value is `Ok(())`.
    fn remove_value(&mut self, key: &str, name: &str) -> Result<(), String>;
    /// Recursively removes `key` and all subkeys. Missing key is `Ok(())`.
    fn remove_tree(&mut self, key: &str) -> Result<(), String>;
    /// Removes `key` only if it exists and contains neither values nor subkeys.
    fn remove_key_if_empty(&mut self, key: &str) -> Result<(), String>;
}

pub fn clsid_key(clsid: &str) -> String {
    format!(r"Software\Classes\CLSID\{clsid}")
}

pub fn pdf_shellex_key(iid: &str) -> String {
    format!(r"Software\Classes\.pdf\ShellEx\{iid}")
}

pub fn progid_shellex_key(progid: &str, iid: &str) -> String {
    format!(r"Software\Classes\{progid}\ShellEx\{iid}")
}

fn same_guid(a: &str, b: &str) -> bool {
    a.trim().eq_ignore_ascii_case(b.trim())
}

/// Registers the thumbnail provider and preview handler under `HKCU`.
///
/// - Both CLSIDs keep process isolation enabled (`DisableProcessIsolation = 0`, and
///   `DisableLowILProcessIsolation = 0` + `AppID = {6d2b5079-...}` for `prevhost.exe`).
/// - On a **fresh install** (neither of our CLSIDs is registered yet), if
///   `HKCU\Software\Classes\.pdf\ShellEx\{IID}` already names a different, non-empty handler,
///   that prior CLSID is saved under `Software\<bundle_id>\ShellExBackup` so uninstalling can
///   restore it (provided no third app replaced ours in the meantime).
/// - On an **upgrade** (our CLSID's `InprocServer32` already exists), if the user has since
///   switched `.pdf\ShellEx\{IID}` to another non-empty foreign CLSID, that choice is left
///   untouched and any stale backup for that IID is cleared. When our own CLSID is still active,
///   the existing backup is preserved. When the value is missing or empty, any stale backup is
///   cleared before registering ours.
///
/// Note: per-user `HKCU` registration requires no elevation; an elevated (high-integrity)
/// Explorer process ignores `HKCU\Software\Classes` COM classes per Windows UAC design.
pub fn register_shell_handlers(store: &mut impl RegistryStore, cfg: &ShellRegistration<'_>) -> Result<(), String> {
    if cfg.dll_path.trim().is_empty() {
        return Err("shell extension DLL path is empty".into());
    }
    if cfg.bundle_id.trim().is_empty() || cfg.progid.trim().is_empty() {
        return Err("bundle id and progid must not be empty".into());
    }

    // Detect an upgrade before writing our CLSID keys so we never reclaim a handler the user
    // switched to another app after the initial install.
    let thumb_inproc_check = format!(r"{}\InprocServer32", clsid_key(CLSID_THUMBNAIL_PROVIDER));
    let prev_inproc_check = format!(r"{}\InprocServer32", clsid_key(CLSID_PREVIEW_HANDLER));
    let is_upgrade = store.get_string(&thumb_inproc_check, "")?.is_some_and(|s| !s.trim().is_empty())
        || store.get_string(&prev_inproc_check, "")?.is_some_and(|s| !s.trim().is_empty());

    // 1. Thumbnail provider CLSID (runs isolated in dllhost.exe).
    let thumb_key = clsid_key(CLSID_THUMBNAIL_PROVIDER);
    let thumb_desc = cfg.thumbnail_description();
    store.set_string(&thumb_key, "", &thumb_desc)?;
    store.set_u32(&thumb_key, "DisableProcessIsolation", 0)?;
    let thumb_inproc = format!(r"{thumb_key}\InprocServer32");
    store.set_string(&thumb_inproc, "", cfg.dll_path)?;
    store.set_string(&thumb_inproc, "ThreadingModel", "Both")?;

    // 2. Preview handler CLSID (runs isolated in low-integrity 64-bit prevhost.exe).
    let prev_key = clsid_key(CLSID_PREVIEW_HANDLER);
    let prev_desc = cfg.preview_description();
    store.set_string(&prev_key, "", &prev_desc)?;
    store.set_string(&prev_key, "DisplayName", &prev_desc)?;
    store.set_string(&prev_key, "AppID", APPID_PREVHOST_64)?;
    store.set_u32(&prev_key, "DisableProcessIsolation", 0)?;
    store.set_u32(&prev_key, "DisableLowILProcessIsolation", 0)?;
    let prev_inproc = format!(r"{prev_key}\InprocServer32");
    store.set_string(&prev_inproc, "", cfg.dll_path)?;
    store.set_string(&prev_inproc, "ThreadingModel", "Apartment")?;

    // 3. PreviewHandlers allowlist.
    store.set_string(PREVIEW_HANDLERS_KEY, CLSID_PREVIEW_HANDLER, &prev_desc)?;

    // 4. ProgID ShellEx (used when our ProgID is the user's chosen default).
    for (iid, clsid) in [
        (IID_THUMBNAIL_PROVIDER, CLSID_THUMBNAIL_PROVIDER),
        (IID_PREVIEW_HANDLER, CLSID_PREVIEW_HANDLER),
    ] {
        store.set_string(&progid_shellex_key(cfg.progid, iid), "", clsid)?;
    }

    // 5. Per-user .pdf\ShellEx, preserving any prior non-empty foreign HKCU handler on fresh
    // install and respecting a user's switch to another app across upgrades.
    let backup_key = cfg.backup_key();
    for (iid, clsid) in [
        (IID_THUMBNAIL_PROVIDER, CLSID_THUMBNAIL_PROVIDER),
        (IID_PREVIEW_HANDLER, CLSID_PREVIEW_HANDLER),
    ] {
        let key = pdf_shellex_key(iid);
        match store.get_string(&key, "")? {
            Some(existing) if !existing.trim().is_empty() => {
                let trimmed = existing.trim();
                if same_guid(trimmed, clsid) {
                    // Ours is still active: keep any existing backup intact.
                    store.set_string(&key, "", clsid)?;
                } else if is_upgrade {
                    // User switched to another app since we installed: do not take it back, and
                    // drop any stale backup so uninstall cannot resurrect an older handler.
                    store.remove_value(&backup_key, iid)?;
                } else {
                    store.set_string(&backup_key, iid, trimmed)?;
                    store.set_string(&key, "", clsid)?;
                }
            }
            _ => {
                // Missing or empty: clear any stale backup before claiming the slot.
                store.remove_value(&backup_key, iid)?;
                store.set_string(&key, "", clsid)?;
            }
        }
    }
    store.remove_key_if_empty(&backup_key)?;

    Ok(())
}

/// Removes everything [`register_shell_handlers`] wrote, returning any non-fatal error messages.
///
/// Never clobbers another app's `.pdf\ShellEx` or `PreviewHandlers` entry:
/// - If `.pdf\ShellEx\{IID}` currently points to our CLSID, a saved foreign backup (if any) is
///   restored; otherwise our default value is removed and the `{IID}` subkey is removed only if
///   empty (so any `HKLM` handler shows through `HKCR` again).
/// - If `.pdf\ShellEx\{IID}` currently points to another app's CLSID (the user switched handlers
///   after installing), it is left untouched.
///
/// Callers that also remove `Software\<bundle_id>` must call this **before** deleting that tree
/// so `ShellExBackup` is still readable.
pub fn unregister_shell_handlers(store: &mut impl RegistryStore, cfg: &ShellRegistration<'_>) -> Vec<String> {
    let mut errors = Vec::new();
    let mut note = |what: &str, r: Result<(), String>| {
        if let Err(e) = r {
            errors.push(format!("{what}: {e}"));
        }
    };

    let backup_key = cfg.backup_key();
    for (iid, clsid) in [
        (IID_THUMBNAIL_PROVIDER, CLSID_THUMBNAIL_PROVIDER),
        (IID_PREVIEW_HANDLER, CLSID_PREVIEW_HANDLER),
    ] {
        let key = pdf_shellex_key(iid);
        match store.get_string(&key, "") {
            Ok(Some(current)) if same_guid(&current, clsid) => {
                let backup = match store.get_string(&backup_key, iid) {
                    Ok(v) => v.filter(|s| !s.trim().is_empty() && !same_guid(s, clsid)),
                    Err(e) => {
                        note(&format!("ShellEx backup read ({iid})"), Err(e));
                        None
                    }
                };
                if let Some(prev) = backup {
                    note("restore .pdf ShellEx", store.set_string(&key, "", prev.trim()));
                } else {
                    note("remove .pdf ShellEx value", store.remove_value(&key, ""));
                    note("remove .pdf ShellEx key", store.remove_key_if_empty(&key));
                }
            }
            Ok(_) => {
                // Missing, empty, or owned by another app: leave completely untouched.
            }
            Err(e) => note(&format!("read .pdf ShellEx ({iid})"), Err(e)),
        }

        let pkey = progid_shellex_key(cfg.progid, iid);
        match store.get_string(&pkey, "") {
            Ok(Some(current)) if same_guid(&current, clsid) => {
                note("remove ProgID ShellEx value", store.remove_value(&pkey, ""));
                note("remove ProgID ShellEx key", store.remove_key_if_empty(&pkey));
            }
            Ok(_) => {}
            Err(e) => note(&format!("read ProgID ShellEx ({iid})"), Err(e)),
        }
    }

    note("remove empty .pdf ShellEx", store.remove_key_if_empty(r"Software\Classes\.pdf\ShellEx"));
    note("remove empty ProgID ShellEx", store.remove_key_if_empty(&format!(r"Software\Classes\{}\ShellEx", cfg.progid)));
    note("remove PreviewHandlers entry", store.remove_value(PREVIEW_HANDLERS_KEY, CLSID_PREVIEW_HANDLER));
    note("remove thumbnail CLSID", store.remove_tree(&clsid_key(CLSID_THUMBNAIL_PROVIDER)));
    note("remove preview CLSID", store.remove_tree(&clsid_key(CLSID_PREVIEW_HANDLER)));
    note("remove ShellEx backup", store.remove_tree(&backup_key));
    errors
}

/// A value inside [`MemoryRegistry`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum RegValue {
    String(String),
    Dword(u32),
}

/// Case-insensitive in-memory model of `HKCU` for cross-platform tests and `tear`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct MemoryRegistry {
    /// Normalized lowercase key path -> (normalized lowercase value name -> value).
    keys: BTreeMap<String, BTreeMap<String, RegValue>>,
}

fn norm_key(key: &str) -> String {
    key.trim_matches('\\').replace('/', "\\").to_ascii_lowercase()
}

fn norm_name(name: &str) -> String {
    name.to_ascii_lowercase()
}

impl MemoryRegistry {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn has_key(&self, key: &str) -> bool {
        self.keys.contains_key(&norm_key(key))
    }

    pub fn get_u32(&self, key: &str, name: &str) -> Option<u32> {
        match self.keys.get(&norm_key(key))?.get(&norm_name(name))? {
            RegValue::Dword(v) => Some(*v),
            RegValue::String(_) => None,
        }
    }

    pub fn get_value(&self, key: &str, name: &str) -> Option<&RegValue> {
        self.keys.get(&norm_key(key))?.get(&norm_name(name))
    }

    pub fn ensure_key(&mut self, key: &str) {
        let nk = norm_key(key);
        if nk.is_empty() {
            return;
        }
        let mut cur = String::new();
        for part in nk.split('\\') {
            if !cur.is_empty() {
                cur.push('\\');
            }
            cur.push_str(part);
            self.keys.entry(cur.clone()).or_default();
        }
    }

    fn has_subkeys(&self, nk: &str) -> bool {
        let prefix = format!("{nk}\\");
        self.keys.keys().any(|k| k.starts_with(&prefix))
    }

    pub fn keys(&self) -> impl Iterator<Item = &str> {
        self.keys.keys().map(String::as_str)
    }
}

impl RegistryStore for MemoryRegistry {
    fn get_string(&self, key: &str, name: &str) -> Result<Option<String>, String> {
        Ok(match self.keys.get(&norm_key(key)).and_then(|m| m.get(&norm_name(name))) {
            Some(RegValue::String(s)) => Some(s.clone()),
            _ => None,
        })
    }

    fn set_string(&mut self, key: &str, name: &str, value: &str) -> Result<(), String> {
        self.ensure_key(key);
        self.keys.entry(norm_key(key)).or_default().insert(norm_name(name), RegValue::String(value.to_string()));
        Ok(())
    }

    fn set_u32(&mut self, key: &str, name: &str, value: u32) -> Result<(), String> {
        self.ensure_key(key);
        self.keys.entry(norm_key(key)).or_default().insert(norm_name(name), RegValue::Dword(value));
        Ok(())
    }

    fn remove_value(&mut self, key: &str, name: &str) -> Result<(), String> {
        if let Some(map) = self.keys.get_mut(&norm_key(key)) {
            map.remove(&norm_name(name));
        }
        Ok(())
    }

    fn remove_tree(&mut self, key: &str) -> Result<(), String> {
        let nk = norm_key(key);
        let prefix = format!("{nk}\\");
        self.keys.retain(|k, _| k != &nk && !k.starts_with(&prefix));
        Ok(())
    }

    fn remove_key_if_empty(&mut self, key: &str) -> Result<(), String> {
        let nk = norm_key(key);
        let empty = self.keys.get(&nk).is_some_and(BTreeMap::is_empty);
        if empty && !self.has_subkeys(&nk) {
            self.keys.remove(&nk);
        }
        Ok(())
    }
}
