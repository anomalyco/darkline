//! Windows: the setup's install updates itself with the release's setup. Hex stages its executable
//! in a version folder of its own; this app's setup already replaces an install in place, so the
//! update is that setup. The app is the setup's when it runs from the folder the setup's Apps &
//! features entry names (`apps/setup`'s `register.rs`); the portable app, or a copy elsewhere,
//! links to its download. The setup, after its size and SHA-256, must carry a valid Authenticode
//! signature from Anomaly's certificate (Azure Artifact Signing's, as Hex checks it) and be the
//! offered version's. When the app quits (Restart to update, or any quit), it spawns the verified
//! signed setup directly, with no PowerShell, no script interpreter and no job breakaway, passing
//! `--silent --dir <root> --log <log> --wait-pid <pid> --notify-error --language <tag>` (plus
//! `--relaunch` on Restart to update). Older setups without `SetupProtocol = "2"` (a rollback,
//! or switching back to 1.5.7) run on quit with `--silent` and their own close grace, and on
//! Restart to update they open their native one-click setup window so the user completes and
//! relaunches the app, still without any script interpreter. Protocol-2 setups show why if setup fails.
//! Administrators turn checks off with the `DisableUpdates` policy value.

use std::os::windows::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use super::{Applied, Fetch, Method, Why, protocol::Target};
use crate::brand::BUNDLE_ID;

/// The release's per-user setup (`release-service.sh`): what an install downloads, and the target
/// that stands for this build, which is identified by its version anyway.
#[cfg(target_arch = "aarch64")]
pub const TARGET: &str = "windows-arm64-setup";
#[cfg(not(target_arch = "aarch64"))]
pub const TARGET: &str = "windows-x64-setup";

pub fn download_target() -> Option<&'static str> {
    let arm = cfg!(target_arch = "aarch64");
    Some(match (crate::portable::on(), arm) {
        (true, true) => "windows-arm64-portable",
        (true, false) => "windows-x64-portable",
        (false, true) => "windows-arm64-setup",
        (false, false) => "windows-x64-setup",
    })
}

/// The organization (and common name) on the certificate Azure Artifact Signing issues to Anomaly,
/// which Hex checks too; a setup signed by anyone else isn't run.
const SIGNER: &str = "Anomaly Innovations, Inc https://anoma.ly/";

/// The `SetupProtocol` resource value of setups that take the app's native update arguments.
const NATIVE_SETUP_PROTOCOL: &str = "2";

/// A verified setup, and the install folder it updates as the Apps & features entry names it.
#[derive(Clone, Debug)]
pub struct Staged {
    setup: PathBuf,
    root: PathBuf,
    native_update: bool,
}

#[cfg(test)]
impl Staged {
    pub fn dummy() -> Self {
        Self { setup: PathBuf::new(), root: PathBuf::new(), native_update: true }
    }
}

/// The install folder the setup's Apps & features entry names (in `HKCU`: this user's install),
/// when this executable runs from it and isn't the portable app.
fn install_root() -> Option<PathBuf> {
    if crate::portable::on() {
        return None;
    }
    let key = format!(r"Software\Microsoft\Windows\CurrentVersion\Uninstall\{BUNDLE_ID}");
    let root = PathBuf::from(windows_registry::CURRENT_USER.open(key).and_then(|k| k.get_string("InstallLocation")).ok()?);
    let exe = std::env::current_exe().ok()?.canonicalize().ok()?;
    (exe.parent() == root.canonicalize().ok().as_deref()).then_some(root)
}

pub fn method() -> Method {
    if install_root().is_some() { Method::Direct } else { Method::DownloadOnly(Why::NotInstalled) }
}

/// `HKLM` (or `HKCU`) `\SOFTWARE\Policies\Anomaly\<name>`, value `DisableUpdates`.
pub fn updates_disabled_by_policy() -> bool {
    let key = format!(r"SOFTWARE\Policies\Anomaly\{}", crate::brand::NAME);
    [windows_registry::LOCAL_MACHINE, windows_registry::CURRENT_USER].into_iter().any(|hive| hive.open(&key).and_then(|k| k.get_u32("DisableUpdates")).is_ok_and(|v| v != 0))
}

pub fn finish_on_launch() {}

/// The signature is checked on the downloaded setup (`stage`).
pub fn check_signed(_: &Fetch, _url: &str, _target: &Target, _version: &str) -> Result<(), String> {
    Ok(())
}

pub fn stage(_: &Fetch, setup: &Path, version: &str) -> Result<Staged, String> {
    let root = install_root().ok_or("this install's Apps & features entry no longer names it")?;
    verify_setup(setup, version)?;
    let native_update = version_string(setup, "SetupProtocol").as_deref() == Some(NATIVE_SETUP_PROTOCOL);
    Ok(Staged { setup: setup.to_path_buf(), root, native_update })
}

/// Whether `setup` carries Anomaly's valid Authenticode signature and is `version`'s: the manifest
/// isn't signed, so an older signed setup mustn't pass for the new one.
fn verify_setup(setup: &Path, version: &str) -> Result<(), String> {
    crate::portable::signed_by(setup, SIGNER).map_err(|e| format!("the update isn't signed by Anomaly: {e}"))?;
    match product_version(setup) {
        Some(v) if v == version => Ok(()),
        other => Err(format!("the update is the setup of {}, not of {version}", other.as_deref().unwrap_or("no version"))),
    }
}

/// A string value from `file`'s version resource, in the English (US), Unicode block its build.rs
/// writes: the setup's `ProductVersion` is the release's version and `SetupProtocol` marks the
/// update arguments it accepts.
#[allow(unsafe_code)]
fn version_string(file: &Path, key: &str) -> Option<String> {
    use std::os::windows::ffi::OsStrExt;
    use windows_sys::Win32::Storage::FileSystem::{GetFileVersionInfoSizeW, GetFileVersionInfoW, VerQueryValueW};
    let wide = |s: &std::ffi::OsStr| s.encode_wide().chain([0]).collect::<Vec<u16>>();
    let path = wide(file.as_os_str());
    let query_text = format!(r"\StringFileInfo\040904B0\{key}");
    let query = wide(query_text.as_str().as_ref());
    // SAFETY: `path` and `query` are NUL-terminated and outlive the calls; the block is the size
    // Windows asked for, and the value it points into lies inside the block, `chars` UTF-16 units.
    unsafe {
        let len = GetFileVersionInfoSizeW(path.as_ptr(), std::ptr::null_mut());
        let mut block = vec![0u8; len as usize];
        if len == 0 || GetFileVersionInfoW(path.as_ptr(), 0, len, block.as_mut_ptr().cast()) == 0 {
            return None;
        }
        let (mut value, mut chars) = (std::ptr::null_mut(), 0u32);
        if VerQueryValueW(block.as_ptr().cast(), query.as_ptr(), &mut value, &mut chars) == 0 || value.is_null() {
            return None;
        }
        let text = std::slice::from_raw_parts(value.cast::<u16>(), chars as usize);
        Some(String::from_utf16_lossy(text).trim_end_matches('\0').to_owned())
    }
}

/// The `ProductVersion` in `file`'s version resource: the setup's is the release's version, in the
/// English (US), Unicode block its build.rs writes.
fn product_version(file: &Path) -> Option<String> {
    version_string(file, "ProductVersion")
}

/// The download's folder is the only one the check keeps (`transport::prune`).
pub fn remove_superseded(_: &Staged) {}

/// A verified setup that won't run: its download's folder.
pub fn discard(staged: &Staged) {
    if let Some(folder) = staged.setup.parent().filter(|f| !f.as_os_str().is_empty()) {
        let _ = std::fs::remove_dir_all(folder);
    }
}

fn setup_log(staged: &Staged) -> PathBuf {
    staged.setup.with_file_name("setup.log")
}

/// The setup's command: protocol-2 setups wait for `pid`, report errors natively and relay
/// `--relaunch`; older setups do not.
fn install_command(staged: &Staged, relaunch: bool, pid: u32, language: &str) -> Command {
    const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
    let mut c = Command::new(&staged.setup);
    let log = setup_log(staged);
    if staged.native_update {
        c.arg("--silent")
            .arg("--dir")
            .arg(&staged.root)
            .arg("--log")
            .arg(&log)
            .arg("--wait-pid")
            .arg(pid.to_string())
            .arg("--notify-error")
            .arg("--language")
            .arg(language);
        if relaunch {
            c.arg("--relaunch");
        }
    } else {
        // Older setups ignore `--wait-pid` and `--relaunch`: on quit `--silent` replaces the
        // install using its own close grace, while on Restart to update opening its native
        // one-click setup window lets the user complete and relaunch the app without any script
        // interpreter.
        if !relaunch {
            c.arg("--silent");
        }
        c.arg("--dir").arg(&staged.root).arg("--log").arg(&log);
    }
    c.current_dir(std::env::temp_dir())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NEW_PROCESS_GROUP);
    c
}

/// At quit: starts the verified setup directly, which installs once this process has gone, and
/// with `relaunch` opens the app again. Its working folder is the temporary one: the setup renames
/// the install folder, which a process working in it would hold (the Start menu's shortcut starts
/// the app there).
pub fn install(staged: &Staged, relaunch: bool) -> Result<Applied, String> {
    let title = reader_i18n::t::setup_title(crate::brand::NAME);
    let log = setup_log(staged);
    let mut c = install_command(staged, relaunch, std::process::id(), reader_i18n::Language::current().tag());
    c.spawn().map(|_| Applied::HandedOff { relaunched: relaunch && staged.native_update, setup_log: log }).map_err(|e| {
        use windows::Win32::UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW};
        use windows::core::HSTRING;
        // SAFETY: both strings live through the synchronous dialog; the app window is closing.
        #[allow(unsafe_code)]
        unsafe { MessageBoxW(None, &HSTRING::from(reader_i18n::t::setup_failed(e.to_string())), &HSTRING::from(title), MB_ICONERROR) };
        e.to_string()
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Only a setup with Anomaly's valid Authenticode signature, of the offered version, is run (a
    /// security check: the manifest isn't signed). An unsigned program is refused, and so is
    /// Windows' own (signed in a catalog, not by Anomaly); a version is read from the resource.
    #[test]
    fn only_anomalys_signature_passes() {
        let unsigned = std::env::current_exe().unwrap();
        assert!(verify_setup(&unsigned, "9.9.9").unwrap_err().contains("signed"));
        let windows = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\cmd.exe");
        assert!(verify_setup(&windows, "9.9.9").unwrap_err().contains("signed"));
        assert!(product_version(&windows).is_some_and(|v| v.starts_with("10.")));
        assert!(version_string(&windows, "SetupProtocol").is_none());
    }

    fn command_args(c: &Command) -> Vec<String> {
        c.get_args().map(|a| a.to_string_lossy().into_owned()).collect()
    }

    #[test]
    fn install_spawns_verified_setup_directly_without_powershell() {
        let pid = 4242;
        let language = "en";
        let staged = Staged {
            setup: PathBuf::from(r"C:\Temp\updates\app-setup.exe"),
            root: PathBuf::from(r"C:\Users\me\AppData\Local\Programs\App"),
            native_update: true,
        };
        let log = setup_log(&staged);
        assert_eq!(log, staged.setup.with_file_name("setup.log"));
        for relaunch in [false, true] {
            let c = install_command(&staged, relaunch, pid, language);
            assert_eq!(c.get_program(), staged.setup.as_os_str());
            let mut expected = vec![
                "--silent".to_owned(),
                "--dir".to_owned(),
                staged.root.to_string_lossy().into_owned(),
                "--log".to_owned(),
                log.to_string_lossy().into_owned(),
                "--wait-pid".to_owned(),
                pid.to_string(),
                "--notify-error".to_owned(),
                "--language".to_owned(),
                language.to_owned(),
            ];
            if relaunch {
                expected.push("--relaunch".to_owned());
            }
            assert_eq!(command_args(&c), expected);
            assert_eq!(c.get_current_dir(), Some(std::env::temp_dir().as_path()));
            assert!(c.get_envs().all(|(k, _)| !k.to_string_lossy().starts_with("READER_UPDATE_")));
        }

        let staged = Staged { native_update: false, ..staged };
        for relaunch in [false, true] {
            let c = install_command(&staged, relaunch, pid, language);
            assert_eq!(c.get_program(), staged.setup.as_os_str());
            let mut expected = Vec::new();
            if !relaunch {
                expected.push("--silent".to_owned());
            }
            expected.extend([
                "--dir".to_owned(),
                staged.root.to_string_lossy().into_owned(),
                "--log".to_owned(),
                log.to_string_lossy().into_owned(),
            ]);
            let args = command_args(&c);
            assert_eq!(args, expected);
            assert!(!args.contains(&"--wait-pid".to_owned()) && !args.contains(&"--relaunch".to_owned()));
            assert_eq!(c.get_current_dir(), Some(std::env::temp_dir().as_path()));
            assert!(c.get_envs().all(|(k, _)| !k.to_string_lossy().starts_with("READER_UPDATE_")));
        }
    }
}
