//! What makes the install the user's app: the Start menu shortcut, the Apps & features entry
//! (whose uninstall runs `uninstall.exe`), the CLI's folder on the user's PATH, and PDF and EPUB
//! files: "Open with" and a capable handler in Default apps (`RegisteredApplications`). Nothing
//! is made the default: Windows leaves that to the user, and the app offers it once.
// Shell links, known folders and the environment broadcast are COM and Win32; each block says
// what it relies on.
#![allow(unsafe_code)]

use std::ffi::OsString;
use std::os::windows::ffi::OsStringExt;
use std::path::{Path, PathBuf};

use windows::Win32::Foundation::{LPARAM, WPARAM};
use windows::Win32::Storage::EnhancedStorage::PKEY_AppUserModel_ID;
use windows::Win32::System::Com::StructuredStorage::{PROPVARIANT, PROPVARIANT_0, PROPVARIANT_0_0, PROPVARIANT_0_0_0, PropVariantClear};
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, IPersistFile};
use windows::Win32::System::Variant::VT_LPWSTR;
use windows::Win32::UI::Shell::PropertiesSystem::IPropertyStore;
use windows::Win32::UI::Shell::{FOLDERID_Programs, IShellLinkW, KF_FLAG_CREATE, KF_FLAG_DEFAULT, SHCNE_ASSOCCHANGED, SHCNF_IDLIST, SHChangeNotify, SHGetKnownFolderPath, SHStrDupW, ShellLink};
use windows::Win32::UI::WindowsAndMessaging::{HWND_BROADCAST, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_SETTINGCHANGE};
use windows::core::{GUID, HSTRING, Interface, w};
use windows_registry::CURRENT_USER;

use reader_win_shell::registry::{
    RegistryStore, ShellRegistration, default_icon_value, register_shell_handlers, unregister_shell_handlers,
};

use crate::install::{ID, MAKER, NAME, VERSION, WEBSITE, app_exe, shell_dll};

/// `HKCU` adapter for `reader_win_shell::registry`.
struct HkcuStore;

fn is_not_found(e: &windows::core::Error) -> bool {
    matches!(e.code().0 as u32, 0x8007_0002 | 0x8007_0003)
}

impl RegistryStore for HkcuStore {
    fn get_string(&self, key: &str, name: &str) -> Result<Option<String>, String> {
        let k = match CURRENT_USER.open(key) {
            Ok(k) => k,
            Err(e) if is_not_found(&e) => return Ok(None),
            Err(e) => return Err(e.message()),
        };
        match k.get_string(name) {
            Ok(v) => Ok(Some(v)),
            Err(e) if is_not_found(&e) => Ok(None),
            Err(e) => Err(e.message()),
        }
    }

    fn set_string(&mut self, key: &str, name: &str, value: &str) -> Result<(), String> {
        CURRENT_USER.create(key).and_then(|k| k.set_string(name, value)).map_err(|e| e.message())
    }

    fn set_u32(&mut self, key: &str, name: &str, value: u32) -> Result<(), String> {
        CURRENT_USER.create(key).and_then(|k| k.set_u32(name, value)).map_err(|e| e.message())
    }

    fn remove_value(&mut self, key: &str, name: &str) -> Result<(), String> {
        let k = match CURRENT_USER.options().read().write().open(key) {
            Ok(k) => k,
            Err(e) if is_not_found(&e) => return Ok(()),
            Err(e) => return Err(e.message()),
        };
        match k.remove_value(name) {
            Ok(()) => Ok(()),
            Err(e) if is_not_found(&e) => Ok(()),
            Err(e) => Err(e.message()),
        }
    }

    fn remove_tree(&mut self, key: &str) -> Result<(), String> {
        match CURRENT_USER.remove_tree(key) {
            Ok(()) => Ok(()),
            Err(e) if is_not_found(&e) => Ok(()),
            Err(e) => Err(e.message()),
        }
    }

    fn remove_key_if_empty(&mut self, key: &str) -> Result<(), String> {
        let empty = {
            let k = match CURRENT_USER.open(key) {
                Ok(k) => k,
                Err(e) if is_not_found(&e) => return Ok(()),
                Err(e) => return Err(e.message()),
            };
            let has_values = k.values().map_err(|e| e.message())?.next().is_some();
            let has_keys = k.keys().map_err(|e| e.message())?.next().is_some();
            !has_values && !has_keys
        };
        if empty {
            // Non-recursive RegDeleteKeyW so a subkey created concurrently between the check and
            // the delete is never wiped out (unlike remove_tree / RegDeleteTreeW).
            use windows::Win32::Foundation::{ERROR_ACCESS_DENIED, ERROR_FILE_NOT_FOUND, ERROR_PATH_NOT_FOUND, ERROR_SUCCESS};
            use windows::Win32::System::Registry::{HKEY_CURRENT_USER, RegDeleteKeyW};
            let wide = HSTRING::from(key);
            // SAFETY: `wide` is a valid NUL-terminated UTF-16 subkey path under HKEY_CURRENT_USER.
            let status = unsafe { RegDeleteKeyW(HKEY_CURRENT_USER, &wide) };
            if !matches!(status, ERROR_SUCCESS | ERROR_FILE_NOT_FOUND | ERROR_PATH_NOT_FOUND | ERROR_ACCESS_DENIED) {
                return Err(windows::core::Error::from_hresult(status.to_hresult()).message());
            }
        }
        Ok(())
    }
}

const UNINSTALL: &str = r"Software\Microsoft\Windows\CurrentVersion\Uninstall";
const START_MENU_REL: &str = r"Microsoft\Windows\Start Menu\Programs";

fn uninstall_key() -> String {
    format!(r"{UNINSTALL}\{ID}")
}

fn progid() -> String {
    format!("{ID}.pdf")
}

fn epub_progid() -> String {
    format!("{ID}.epub")
}

fn shortcut_name() -> String {
    format!("{NAME}.lnk")
}

/// Joins this thread to STA COM and balances a successful init (`S_OK` / `S_FALSE`) with
/// `CoUninitialize` on drop; if COM is already active in another mode (`RPC_E_CHANGED_MODE`),
/// drop leaves it untouched.
struct ComGuard(bool);

impl ComGuard {
    fn init() -> Self {
        // SAFETY: `CoInitializeEx` has no preconditions; drop calls `CoUninitialize` iff `is_ok()`.
        Self(unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).is_ok() })
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balances the successful `CoInitializeEx` on this thread.
            unsafe { CoUninitialize() };
        }
    }
}

/// Resolves a Windows known folder path, optionally creating it when missing (`KF_FLAG_CREATE`).
/// Always frees the shell-allocated buffer and preserves arbitrary UTF-16 paths.
pub(crate) fn known_folder(id: &GUID, create: bool) -> Option<PathBuf> {
    // SAFETY: initializes COM on this thread for shell folder providers, copies the NUL-terminated
    // UTF-16 path out of the buffer `SHGetKnownFolderPath` allocates, and always frees it.
    unsafe {
        let _com = ComGuard::init();
        let raw = if create {
            SHGetKnownFolderPath(id, KF_FLAG_CREATE, None).or_else(|_| SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None))
        } else {
            SHGetKnownFolderPath(id, KF_FLAG_DEFAULT, None)
        }
        .ok()?;
        if raw.is_null() {
            return None;
        }
        let os = OsString::from_wide(raw.as_wide());
        CoTaskMemFree(Some(raw.0 as *const _));
        (!os.is_empty()).then(|| PathBuf::from(os))
    }
}

fn non_empty_env(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

/// Candidate Start menu Programs folders in priority order, deduplicated case-insensitively:
/// 1. Win32 known folder (`FOLDERID_Programs`)
/// 2. `%APPDATA%\Microsoft\Windows\Start Menu\Programs`
/// 3. `%USERPROFILE%\AppData\Roaming\Microsoft\Windows\Start Menu\Programs`
fn start_menu_candidates(known: Option<PathBuf>, appdata: Option<PathBuf>, userprofile: Option<PathBuf>) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = Vec::new();
    let mut push = |p: PathBuf| {
        if p.as_os_str().is_empty() {
            return;
        }
        let key = p.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase();
        if !out.iter().any(|e| e.to_string_lossy().trim_end_matches(['\\', '/']).to_lowercase() == key) {
            out.push(p);
        }
    };
    if let Some(dir) = known {
        push(dir);
    }
    if let Some(dir) = appdata.filter(|p| !p.as_os_str().is_empty()) {
        push(dir.join(START_MENU_REL));
    }
    if let Some(dir) = userprofile.filter(|p| !p.as_os_str().is_empty()) {
        push(dir.join("AppData").join("Roaming").join(START_MENU_REL));
    }
    out
}

fn start_menu_dirs(create: bool) -> Vec<PathBuf> {
    start_menu_candidates(known_folder(&FOLDERID_Programs, create), non_empty_env("APPDATA"), non_empty_env("USERPROFILE"))
}

/// Tries each candidate Start menu folder in order, creating missing directories on disk, until
/// one shortcut succeeds.
fn install_shortcut_in(dirs: &[PathBuf], mut create_link: impl FnMut(&Path) -> Result<(), String>) -> Result<PathBuf, String> {
    if dirs.is_empty() {
        return Err("no Start menu folder".into());
    }
    let name = shortcut_name();
    let mut last_err = String::new();
    for dir in dirs {
        if let Err(e) = std::fs::create_dir_all(dir) {
            last_err = format!("{}: {e}", dir.display());
            continue;
        }
        let link = dir.join(&name);
        match create_link(&link) {
            Ok(()) => return Ok(link),
            Err(e) => last_err = e,
        }
    }
    Err(last_err)
}

/// Removes `<Name>.lnk` from every candidate Start menu folder where it exists, ignoring missing
/// folders or files.
fn remove_shortcuts_in(dirs: &[PathBuf]) -> Vec<String> {
    let name = shortcut_name();
    let mut errors = Vec::new();
    for dir in dirs {
        let link = dir.join(&name);
        match std::fs::remove_file(&link) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => errors.push(format!("{}: {e}", link.display())),
        }
    }
    errors
}

pub fn register(root: &Path) -> Result<(), String> {
    let exe = root.join(app_exe());
    // A missing, redirected, or locked-down Start menu folder should not abort an otherwise
    // working install: log any failure and keep registering the app, PATH and file associations.
    let dirs = start_menu_dirs(true);
    if let Err(e) = install_shortcut_in(&dirs, |link| make_shortcut(link, &exe, root)) {
        crate::install::log(&format!("Start menu shortcut skipped: {e}"));
    }
    let r = |e: windows::core::Error| e.message();
    let key = CURRENT_USER.create(uninstall_key()).map_err(r)?;
    let uninstaller = root.join("uninstall.exe");
    let size_kb = folder_size(root) / 1024;
    let today = {
        // SAFETY: GetLocalTime fills the struct it returns.
        let t = unsafe { windows::Win32::System::SystemInformation::GetLocalTime() };
        format!("{:04}{:02}{:02}", t.wYear, t.wMonth, t.wDay)
    };
    for (name, value) in [
        ("DisplayName", NAME.to_string()),
        ("DisplayVersion", VERSION.to_string()),
        ("Publisher", MAKER.to_string()),
        ("DisplayIcon", format!("\"{}\",0", exe.display())),
        ("InstallLocation", root.display().to_string()),
        ("InstallDate", today),
        ("URLInfoAbout", WEBSITE.to_string()),
        ("UninstallString", format!("\"{}\" --uninstall --dir \"{}\"", uninstaller.display(), root.display())),
        ("QuietUninstallString", format!("\"{}\" --uninstall --silent --dir \"{}\"", uninstaller.display(), root.display())),
    ] {
        key.set_string(name, value).map_err(r)?;
    }
    for (name, value) in [("NoModify", 1u32), ("NoRepair", 1), ("EstimatedSize", size_kb.min(u32::MAX as u64) as u32)] {
        key.set_u32(name, value).map_err(r)?;
    }
    add_to_path(&root.join("bin")).map_err(r)?;
    // PDF and EPUB files: "Open with", and capable handlers Default apps lists.
    let icon = default_icon_value(&exe.display().to_string());
    let command = open_command(&exe);
    register_pdf_progid(&mut HkcuStore, &progid(), &icon, &command)?;
    let epub_classes = format!(r"Software\Classes\{}", epub_progid());
    CURRENT_USER.create(&epub_classes).and_then(|k| k.set_string("", "EPUB publication")).map_err(r)?;
    CURRENT_USER.create(format!(r"{epub_classes}\DefaultIcon")).and_then(|k| k.set_string("", icon.as_str())).map_err(r)?;
    CURRENT_USER.create(format!(r"{epub_classes}\shell\open\command")).and_then(|k| k.set_string("", command.as_str())).map_err(r)?;
    CURRENT_USER.create(r"Software\Classes\.epub\OpenWithProgids").and_then(|k| k.set_string(epub_progid(), "")).map_err(r)?;
    let caps = format!(r"Software\{ID}\Capabilities");
    let k = CURRENT_USER.create(&caps).map_err(r)?;
    k.set_string("ApplicationName", NAME).map_err(r)?;
    k.set_string("ApplicationDescription", reader_i18n::t::setup_tagline()).map_err(r)?;
    let assoc = CURRENT_USER.create(format!(r"{caps}\FileAssociations")).map_err(r)?;
    assoc.set_string(".pdf", progid()).map_err(r)?;
    assoc.set_string(".epub", epub_progid()).map_err(r)?;
    CURRENT_USER.create(r"Software\RegisteredApplications").and_then(|k| k.set_string(NAME, &caps)).map_err(r)?;
    // Explorer PDF thumbnail provider and preview handler (per-user HKCU, isolated in
    // dllhost.exe / prevhost.exe). Only registered when the DLL is present in the install.
    let dll = root.join(shell_dll());
    if dll.is_file() {
        let pid = progid();
        let dll_str = dll.display().to_string();
        let cfg = ShellRegistration { app_name: NAME, bundle_id: ID, progid: &pid, dll_path: &dll_str };
        // Like the Start menu shortcut, a locked-down PreviewHandlers key or malformed existing
        // registry value must not abort an otherwise complete install or skip SHChangeNotify.
        if let Err(e) = register_shell_handlers(&mut HkcuStore, &cfg) {
            crate::install::log(&format!("Shell handler registration skipped: {e}"));
        }
    }
    // SAFETY: tells the shell file associations changed; no pointers.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    Ok(())
}

/// Everything `register` made, as far as it can; what it couldn't, as lines for the log.
pub fn unregister(root: &Path) -> Vec<String> {
    let mut errors = Vec::new();
    let mut note = |what: &str, r: Result<(), String>| {
        if let Err(e) = r {
            errors.push(format!("{what}: {e}"));
        }
    };
    let gone = |r: windows::core::Result<()>| r.or_else(|e| if e.code().0 as u32 == 0x8007_0002 { Ok(()) } else { Err(e.message()) });
    for e in remove_shortcuts_in(&start_menu_dirs(false)) {
        note("Start menu", Err(e));
    }
    note("Apps & features", gone(CURRENT_USER.remove_tree(uninstall_key())));
    note("PATH", remove_from_path(&root.join("bin")).map_err(|e| e.message()));
    // Unregister shell handlers before removing Software\{ID} so ShellExBackup can restore any
    // prior HKCU handler, and before removing the ProgID tree.
    {
        let pid = progid();
        let dll_str = root.join(shell_dll()).display().to_string();
        let cfg = ShellRegistration { app_name: NAME, bundle_id: ID, progid: &pid, dll_path: &dll_str };
        for e in unregister_shell_handlers(&mut HkcuStore, &cfg) {
            note("Shell handlers", Err(e));
        }
    }
    for (what, ext, pid) in [("PDF files", ".pdf", progid()), ("EPUB files", ".epub", epub_progid())] {
        note(what, gone(CURRENT_USER.remove_tree(format!(r"Software\Classes\{pid}"))));
        let key = format!(r"Software\Classes\{ext}\OpenWithProgids");
        note("Open with", gone(CURRENT_USER.options().read().write().open(&key).and_then(|k| k.remove_value(pid.as_str()))));
    }
    // The app's own key holds only the setup's Capabilities: all of it goes.
    note("Default apps", gone(CURRENT_USER.remove_tree(format!(r"Software\{ID}"))));
    note("Default apps", CURRENT_USER.create(r"Software\RegisteredApplications").map_or(Ok(()), |k| gone(k.remove_value(NAME))));
    // SAFETY: as in `register`.
    unsafe { SHChangeNotify(SHCNE_ASSOCCHANGED, SHCNF_IDLIST, None, None) };
    errors
}

/// The user's PATH (`HKCU\Environment`), with `dir` added or removed; every open program learns
/// of it, so a new terminal finds the CLI without signing out.
fn add_to_path(dir: &Path) -> windows::core::Result<()> {
    edit_path(dir, true)
}

fn remove_from_path(dir: &Path) -> windows::core::Result<()> {
    edit_path(dir, false)
}

fn edit_path(dir: &Path, add: bool) -> windows::core::Result<()> {
    let env = CURRENT_USER.create("Environment")?;
    let current = env.get_hstring("Path").map(|h| h.to_string_lossy()).unwrap_or_default();
    let dir = dir.display().to_string();
    let same = |p: &str| p.trim_end_matches('\\').eq_ignore_ascii_case(dir.trim_end_matches('\\'));
    let mut parts: Vec<&str> = current.split(';').filter(|p| !p.is_empty() && !same(p)).collect();
    if add {
        parts.push(&dir);
    }
    let next = parts.join(";");
    if next == current {
        return Ok(());
    }
    env.set_expand_string("Path", &next)?;
    // SAFETY: broadcasts a static string; waits at most 2 s on programs that don't answer.
    unsafe {
        SendMessageTimeoutW(HWND_BROADCAST, WM_SETTINGCHANGE, WPARAM(0), LPARAM(w!("Environment").as_ptr() as isize), SMTO_ABORTIFHUNG, 2000, None);
    }
    Ok(())
}

fn folder_size(root: &Path) -> u64 {
    std::fs::read_dir(root).into_iter().flatten().flatten().map(|e| {
        let p = e.path();
        if p.is_dir() { folder_size(&p) } else { e.metadata().map_or(0, |m| m.len()) }
    }).sum()
}

/// A shortcut at `path` to `target`, with its icon and the app's AppUserModelID, so the taskbar
/// groups the app's window with it.
fn make_shortcut(path: &Path, target: &Path, workdir: &Path) -> Result<(), String> {
    let err = |what: &'static str| move |e: windows::core::Error| format!("{}: {what}: {e}", path.display());
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    // SAFETY: joins this thread to COM (declared first so COM objects drop before CoUninitialize);
    // COM calls on an object this function made, with strings that outlive each call.
    unsafe {
        let _com = ComGuard::init();
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER).map_err(err("create"))?;
        link.SetPath(&HSTRING::from(target.as_os_str())).map_err(err("target"))?;
        link.SetWorkingDirectory(&HSTRING::from(workdir.as_os_str())).map_err(err("working folder"))?;
        link.SetIconLocation(&HSTRING::from(target.as_os_str()), 0).map_err(err("icon"))?;
        link.SetDescription(&HSTRING::from(reader_i18n::t::setup_tagline())).map_err(err("description"))?;
        let store: IPropertyStore = link.cast().map_err(err("properties"))?;
        let id = SHStrDupW(&HSTRING::from(ID)).map_err(err("app id"))?;
        let string = PROPVARIANT_0_0 { vt: VT_LPWSTR, Anonymous: PROPVARIANT_0_0_0 { pwszVal: id }, ..Default::default() };
        let mut value = PROPVARIANT { Anonymous: PROPVARIANT_0 { Anonymous: std::mem::ManuallyDrop::new(string) } };
        let set = store.SetValue(&PKEY_AppUserModel_ID, &value);
        let _ = PropVariantClear(&mut value);
        set.map_err(err("app id"))?;
        store.Commit().map_err(err("app id"))?;
        let file: IPersistFile = link.cast().map_err(err("file"))?;
        file.Save(&HSTRING::from(path.as_os_str()), true).map_err(err("save"))?;
    }
    Ok(())
}

/// Registers the PDF ProgID and OpenWithProgids entry, writing an empty `TypeOverlay` so
/// Explorer does not draw the app's icon over the corner of PDF thumbnails.
fn register_pdf_progid(store: &mut impl RegistryStore, progid: &str, icon: &str, command: &str) -> Result<(), String> {
    let classes = format!(r"Software\Classes\{progid}");
    store.set_string(&classes, "", "PDF document")?;
    // Empty, not missing: without the value Explorer draws the app's icon over the corner of
    // every PDF thumbnail, hiding part of the page.
    store.set_string(&classes, "TypeOverlay", "")?;
    store.set_string(&format!(r"{classes}\DefaultIcon"), "", icon)?;
    store.set_string(&format!(r"{classes}\shell\open\command"), "", command)?;
    store.set_string(r"Software\Classes\.pdf\OpenWithProgids", progid, "")?;
    Ok(())
}

/// PDF and EPUB files' open command: the file after `--`, so a name starting with `-` isn't an option.
fn open_command(exe: &Path) -> String {
    format!("\"{}\" -- \"%1\"", exe.display())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn unique_temp_dir(tag: &str) -> PathBuf {
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_nanos());
        let dir = std::env::temp_dir().join(format!("reader-setup-{tag}-{}-{nanos}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir
    }

    /// Security (H-2): the file Explorer opens comes after `--`, so a name starting with `-` is
    /// a file to the app, never an option.
    #[test]
    fn the_opened_file_comes_after_a_double_dash() {
        assert_eq!(open_command(Path::new(r"C:\D\app.exe")), r#""C:\D\app.exe" -- "%1""#);
    }

    #[test]
    fn start_menu_fallback_chain_handles_missing_known_folder_and_appdata() {
        let known = PathBuf::from(r"C:\Users\alice\AppData\Roaming\Microsoft\Windows\Start Menu\Programs");
        let appdata = PathBuf::from(r"C:\Users\alice\AppData\Roaming");
        let profile = PathBuf::from(r"C:\Users\alice");

        // All three resolve to the same path: deduplicated to one entry.
        assert_eq!(start_menu_candidates(Some(known.clone()), Some(appdata.clone()), Some(profile.clone())), vec![known.clone()]);

        // Known folder fails, APPDATA succeeds, USERPROFILE points elsewhere: both kept in order.
        let redirected = PathBuf::from(r"D:\Roaming");
        assert_eq!(
            start_menu_candidates(None, Some(redirected.clone()), Some(profile.clone())),
            vec![redirected.join(START_MENU_REL), profile.join("AppData").join("Roaming").join(START_MENU_REL)]
        );

        // Known folder fails and APPDATA is missing or empty: falls back to USERPROFILE.
        let expected_from_profile = vec![profile.join("AppData").join("Roaming").join(START_MENU_REL)];
        assert_eq!(start_menu_candidates(None, None, Some(profile.clone())), expected_from_profile);
        assert_eq!(start_menu_candidates(None, Some(PathBuf::new()), Some(profile)), expected_from_profile);

        // Nothing available: empty list (caller logs and continues without aborting install).
        assert!(start_menu_candidates(None, None, None).is_empty());
        assert!(start_menu_candidates(Some(PathBuf::new()), Some(PathBuf::new()), Some(PathBuf::new())).is_empty());
    }

    #[test]
    fn install_shortcut_creates_missing_directory_and_falls_back_on_failure() {
        let base = unique_temp_dir("startmenu-create");
        let blocked = base.join("blocked").join(START_MENU_REL);
        let target_dir = base.join("fallback").join(START_MENU_REL);
        assert!(!target_dir.exists());

        // First candidate fails during shortcut creation; second missing directory is created and succeeds.
        let created = install_shortcut_in(&[blocked.clone(), target_dir.clone()], |link| {
            if link.starts_with(&blocked) {
                Err("access denied".into())
            } else {
                std::fs::write(link, b"lnk").map_err(|e| e.to_string())
            }
        })
        .expect("fallback candidate should succeed");

        assert!(target_dir.is_dir(), "missing Start menu directory should be created");
        assert_eq!(created, target_dir.join(shortcut_name()));
        assert!(created.is_file());

        // End-to-end check with real COM `make_shortcut` into a missing directory, followed by removal.
        let com_dir = base.join("com-real").join(START_MENU_REL);
        let dummy_root = base.join("app");
        let dummy_exe = dummy_root.join("app.exe");
        std::fs::create_dir_all(&dummy_root).unwrap();
        std::fs::write(&dummy_exe, b"").unwrap();
        let real_link = install_shortcut_in(std::slice::from_ref(&com_dir), |link| make_shortcut(link, &dummy_exe, &dummy_root))
            .expect("real shell link creation into missing dir should succeed");
        assert!(real_link.is_file());
        assert!(remove_shortcuts_in(std::slice::from_ref(&com_dir)).is_empty());
        assert!(!real_link.exists());

        // Empty candidate list returns an error rather than panicking.
        assert!(install_shortcut_in(&[], |_| Ok(())).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn uninstall_ignores_missing_start_menu_folder_and_missing_shortcut() {
        let base = unique_temp_dir("startmenu-remove");
        let missing_dir = base.join("does-not-exist").join(START_MENU_REL);
        let empty_dir = base.join("exists-empty").join(START_MENU_REL);
        std::fs::create_dir_all(&empty_dir).unwrap();

        assert!(remove_shortcuts_in(&[]).is_empty());
        assert!(remove_shortcuts_in(&[missing_dir, empty_dir.clone()]).is_empty());

        // When a shortcut does exist, it is removed cleanly.
        let link = empty_dir.join(shortcut_name());
        std::fs::write(&link, b"lnk").unwrap();
        assert!(remove_shortcuts_in(std::slice::from_ref(&empty_dir)).is_empty());
        assert!(!link.exists());
        // Removing again after it's gone still succeeds without error.
        assert!(remove_shortcuts_in(&[empty_dir]).is_empty());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn pdf_progid_sets_empty_type_overlay_idempotently_and_cleans_up() {
        use reader_win_shell::registry::MemoryRegistry;

        let mut reg = MemoryRegistry::default();
        let pid = progid();
        let classes = format!(r"Software\Classes\{pid}");
        let icon = r#""C:\D\app.exe",0"#;
        let cmd = open_command(Path::new(r"C:\D\app.exe"));

        // Fresh install: TypeOverlay is present and empty (not missing).
        register_pdf_progid(&mut reg, &pid, icon, &cmd).unwrap();
        assert_eq!(reg.get_string(&classes, "").unwrap().as_deref(), Some("PDF document"));
        assert_eq!(reg.get_string(&classes, "TypeOverlay").unwrap().as_deref(), Some(""));
        assert_eq!(reg.get_string(&format!(r"{classes}\DefaultIcon"), "").unwrap().as_deref(), Some(icon));
        assert_eq!(reg.get_string(&format!(r"{classes}\shell\open\command"), "").unwrap().as_deref(), Some(cmd.as_str()));
        assert_eq!(reg.get_string(r"Software\Classes\.pdf\OpenWithProgids", &pid).unwrap().as_deref(), Some(""));

        // Upgrade over an existing install (even with a non-empty stale TypeOverlay) restores "".
        reg.set_string(&classes, "TypeOverlay", icon).unwrap();
        register_pdf_progid(&mut reg, &pid, icon, &cmd).unwrap();
        assert_eq!(reg.get_string(&classes, "TypeOverlay").unwrap().as_deref(), Some(""));

        // Uninstall removes the whole ProgID tree including TypeOverlay.
        reg.remove_tree(&classes).unwrap();
        assert_eq!(reg.get_string(&classes, "TypeOverlay").unwrap(), None);
        assert_eq!(reg.get_string(&classes, "").unwrap(), None);
    }
}
