//! Copies of the app running from an install. Asked as the close button asks, so they save their
//! windows; never ended by force: a copy still open after the grace is the person's to close.
// Process walks and window messages are Win32; each block says what it relies on.
#![allow(unsafe_code)]

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use windows::Win32::Foundation::{CloseHandle, HANDLE, HWND, LPARAM, WAIT_OBJECT_0, WAIT_TIMEOUT, WPARAM};
use windows::Win32::System::Diagnostics::ToolHelp::{CreateToolhelp32Snapshot, PROCESSENTRY32W, Process32FirstW, Process32NextW, TH32CS_SNAPPROCESS};
use windows::Win32::System::Threading::{
    GetCurrentProcessId, OpenProcess, PROCESS_NAME_WIN32, PROCESS_QUERY_LIMITED_INFORMATION, PROCESS_SYNCHRONIZE, QueryFullProcessImageNameW, WaitForSingleObject,
};
use windows::Win32::UI::WindowsAndMessaging::{EnumWindows, GW_OWNER, GetWindow, GetWindowThreadProcessId, IsWindowVisible, PostMessageW, WM_CLOSE};
use windows::core::{BOOL, PWSTR};

/// Owns a process handle so every early return closes it.
struct OwnedHandle(HANDLE);

impl Drop for OwnedHandle {
    fn drop(&mut self) {
        // SAFETY: closes the handle owned by this guard once.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

fn strip_verbatim(s: &str) -> String {
    if let Some(rest) = s.strip_prefix(r"\\?\UNC\") {
        format!(r"\\{rest}")
    } else if let Some(rest) = s.strip_prefix(r"\\?\") {
        rest.to_string()
    } else {
        s.to_string()
    }
}

/// Canonical, non-verbatim, lowercase form so a path from the process table and one from the
/// install compare equal regardless of case, shortcuts or the \\?\ prefix.
fn normalize_path(path: &Path) -> PathBuf {
    let canonical = std::fs::canonicalize(path).or_else(|_| {
        let parent = path.parent().ok_or(())?;
        let name = path.file_name().ok_or(())?;
        std::fs::canonicalize(parent).map(|p| p.join(name)).map_err(|_| ())
    });
    let path = canonical.unwrap_or_else(|_| path.to_path_buf());
    PathBuf::from(strip_verbatim(&path.to_string_lossy()).to_lowercase())
}

fn plain_lower(path: &Path) -> PathBuf {
    PathBuf::from(strip_verbatim(&path.to_string_lossy()).to_lowercase())
}

/// `program` under `root` itself, or under one of its `.old-<id>` backups. All are normalized.
fn matches_program_norm(image: &Path, root: &Path, program: &Path) -> bool {
    let Ok(inside) = image.strip_prefix(root) else { return false };
    let mut rest = inside.components();
    inside == program || (rest.next().is_some_and(|dir| backup(Path::new(dir.as_os_str()))) && rest.as_path() == program)
}

fn same_program_image_norm(image: &Path, root: &Path, program: &Path) -> bool {
    let plain = plain_lower(image);
    if matches_program_norm(&plain, root, program) {
        return true;
    }
    // Avoid synchronous SMB I/O on an unrelated UNC process when the install is local.
    let is_unc = |p: &Path| p.to_string_lossy().starts_with(r"\\");
    if is_unc(&plain) && !is_unc(root) {
        return false;
    }
    matches_program_norm(&normalize_path(image), root, program)
}

/// The program installed at `root\<program>`, or the copy a swap left in `root\.old-<id>\<program>`.
/// QueryFullProcessImageNameW follows a mapped image's rename on a previous upgrade.
fn same_program_image(image: &Path, root: &Path, program: &Path) -> bool {
    same_program_image_norm(image, &normalize_path(root), &plain_lower(program))
}

/// The desktop image itself, or its backup.
fn same_desktop_image(image: &Path, exe: &Path) -> bool {
    let (Some(root), Some(name)) = (exe.parent(), exe.file_name()) else { return false };
    same_program_image(image, root, Path::new(name))
}

/// Every other process whose program lives under one of `roots`.
pub fn under(roots: &[PathBuf]) -> Vec<u32> {
    // Canonicalize only the install roots once so scanning the process table stays in memory with
    // no CreateFileW I/O on unrelated or UNC-backed processes. Fall back to `normalize_path` only
    // when an image path carries a `~` (Windows 8.3 short-name segments like `RUNNER~1`, which
    // QueryFullProcessImageNameW can preserve).
    let prefixes: Vec<String> = roots.iter().map(|r| format!("{}\\", normalize_path(r).to_string_lossy().trim_end_matches('\\'))).collect();
    let has_unc_root = prefixes.iter().any(|pre| pre.starts_with(r"\\"));
    // SAFETY: GetCurrentProcessId has no preconditions.
    let me = unsafe { GetCurrentProcessId() };
    let mut found = Vec::new();
    // SAFETY: walks a snapshot this function owns and closes; each entry is read into `entry`,
    // whose size field is set as the API asks.
    unsafe {
        let Ok(snap) = CreateToolhelp32Snapshot(TH32CS_SNAPPROCESS, 0) else { return found };
        let mut entry = PROCESSENTRY32W { dwSize: std::mem::size_of::<PROCESSENTRY32W>() as u32, ..Default::default() };
        let mut more = Process32FirstW(snap, &mut entry).is_ok();
        while more {
            let pid = entry.th32ProcessID;
            if pid != me && image(pid).is_some_and(|p| {
                let lower = strip_verbatim(&p).to_lowercase();
                if prefixes.iter().any(|pre| lower.starts_with(pre.as_str())) {
                    return true;
                }
                if lower.contains('~') && (!lower.starts_with(r"\\") || has_unc_root) {
                    let norm = normalize_path(Path::new(&p)).to_string_lossy().into_owned();
                    return prefixes.iter().any(|pre| norm.starts_with(pre.as_str()));
                }
                false
            }) {
                found.push(pid);
            }
            more = Process32NextW(snap, &mut entry).is_ok();
        }
        let _ = CloseHandle(snap);
    }
    found
}

fn image_of(process: HANDLE) -> Option<String> {
    let mut buf = [0u16; 1024];
    let mut len = buf.len() as u32;
    // SAFETY: queries an open process handle into a stack buffer that outlives the call.
    let ok = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut len) }.is_ok();
    ok.then(|| String::from_utf16_lossy(&buf[..len as usize]))
}

fn image(pid: u32) -> Option<String> {
    // SAFETY: a query-only handle, closed by the guard.
    let process = OwnedHandle(unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }.ok()?);
    image_of(process.0)
}

/// Waits for `pid` to exit, but only while it is still `exe` (or its backup): a recycled PID
/// belonging to another program is not waited on. Returns true when it exited, wasn't ours, or
/// couldn't be inspected.
pub fn wait_pid(pid: u32, exe: &Path, timeout: Duration) -> bool {
    // SAFETY: GetCurrentProcessId has no preconditions.
    if pid == 0 || pid == unsafe { GetCurrentProcessId() } {
        return true;
    }
    // SAFETY: a synchronize-and-query handle, closed by the guard.
    let Ok(process) = (unsafe { OpenProcess(PROCESS_SYNCHRONIZE | PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }) else {
        return true;
    };
    let process = OwnedHandle(process);
    let Some(path) = image_of(process.0) else {
        return true;
    };
    if !same_desktop_image(Path::new(&path), exe) {
        crate::install::log(&format!("pid {pid} is {path}, not {}; continuing", exe.display()));
        return true;
    }
    let ms = timeout.as_millis().min((u32::MAX - 1) as u128) as u32;
    // SAFETY: waits on a handle this function owns; u32::MAX (INFINITE) is never passed.
    let waited = unsafe { WaitForSingleObject(process.0, ms) };
    if waited == WAIT_TIMEOUT {
        return false;
    }
    debug_assert_eq!(waited, WAIT_OBJECT_0);
    true
}

/// An install, which passes its folder as `updating`, can leave the CLI and windowless copies of
/// the desktop program (the stdio MCP servers) running. An uninstall needs every program gone.
/// Always wait for a GUI we asked to close to exit, even after it hides its window to finish saving.
pub fn close(roots: &[PathBuf], grace: Duration, updating: Option<&Path>) -> bool {
    let mut pids = under(roots);
    if pids.is_empty() {
        return true;
    }
    // Windows reports a console window as its program's: closing it would end the CLI for nothing.
    if let Some(root) = updating {
        let root_norm = normalize_path(root);
        let cli = plain_lower(&crate::install::cli_exe());
        pids.retain(|&pid| !image(pid).is_some_and(|p| same_program_image_norm(Path::new(&p), &root_norm, &cli)));
    }
    let closing = windows_of(&pids);
    for &(_, hwnd) in &closing {
        // SAFETY: posts a message to a window; a window that went meanwhile just fails the call.
        let _ = unsafe { PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    }
    let ready = || {
        let pids = under(roots);
        pids.is_empty() || updating.is_some_and(|root| closing.iter().all(|(pid, _)| !pids.contains(pid)) && replaceable(&pids, root))
    };
    let deadline = Instant::now() + grace;
    while Instant::now() < deadline {
        if ready() {
            return true;
        }
        std::thread::sleep(Duration::from_millis(100));
    }
    ready()
}

/// The visible top-level windows of `pids` that no other window owns.
fn windows_of(pids: &[u32]) -> Vec<(u32, HWND)> {
    if pids.is_empty() {
        return Vec::new();
    }
    struct Walk<'a> {
        pids: &'a [u32],
        found: Vec<(u32, HWND)>,
    }
    unsafe extern "system" fn each(hwnd: HWND, walk: LPARAM) -> BOOL {
        // SAFETY: `walk` points at the `Walk` `windows_of` passed, alive for the enumeration.
        unsafe {
            let walk = &mut *(walk.0 as *mut Walk);
            let mut pid = 0;
            GetWindowThreadProcessId(hwnd, Some(&mut pid));
            let owned = GetWindow(hwnd, GW_OWNER).is_ok_and(|o| !o.is_invalid());
            if walk.pids.contains(&pid) && IsWindowVisible(hwnd).as_bool() && !owned {
                walk.found.push((pid, hwnd));
            }
            BOOL(1)
        }
    }
    let mut walk = Walk { pids, found: Vec::new() };
    // SAFETY: the callback only touches `walk`, which outlives the enumeration.
    let _ = unsafe { EnumWindows(Some(each), LPARAM(&mut walk as *mut Walk as isize)) };
    walk.found
}

/// Whether the install at `root` can be replaced under `pids`: each is its CLI, or its desktop
/// program without a window.
pub fn replaceable(pids: &[u32], root: &Path) -> bool {
    let root = normalize_path(root);
    let cli = plain_lower(&crate::install::cli_exe());
    let app = plain_lower(Path::new(&crate::install::app_exe()));
    let mut desktop = Vec::new();
    for &pid in pids {
        let Some(path) = image(pid) else { return false };
        let path = Path::new(&path);
        if same_program_image_norm(path, &root, &cli) {
            continue;
        }
        if same_program_image_norm(path, &root, &app) {
            desktop.push(pid);
            continue;
        }
        return false;
    }
    windows_of(&desktop).is_empty()
}

pub fn backup(dir: &Path) -> bool {
    dir.file_name().and_then(|n| n.to_str()).and_then(|s| s.strip_prefix(".old-")).is_some_and(|id| id.parse::<u32>().is_ok())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};

    const CREATE_NO_WINDOW: u32 = 0x0800_0000;

    #[test]
    fn same_desktop_image_matches_direct_and_backup_paths_only() {
        let exe = Path::new(r"C:\Apps\Reader-Test-694\app-desktop.exe");
        assert!(same_desktop_image(exe, exe));
        assert!(same_desktop_image(Path::new(r"C:\apps\reader-test-694\APP-DESKTOP.EXE"), exe));
        assert!(same_desktop_image(Path::new(r"C:\Apps\Reader-Test-694\.old-1234\app-desktop.exe"), exe));
        assert!(same_desktop_image(Path::new(r"\\?\C:\Apps\Reader-Test-694\app-desktop.exe"), exe));
        assert!(!same_desktop_image(Path::new(r"C:\Apps\Other-Test-694\app-desktop.exe"), exe));
        assert!(!same_desktop_image(Path::new(r"C:\Apps\Reader-Test-694\temp\app-desktop.exe"), exe));
        assert!(!same_desktop_image(Path::new(r"C:\Apps\Reader-Test-694\.old-1234\other.exe"), exe));
        assert!(!same_desktop_image(Path::new(r"C:\Apps\Other-Test-694\.old-1234\app-desktop.exe"), exe));
    }

    #[test]
    fn same_program_image_matches_cli_direct_and_backup_paths_only() {
        let root = Path::new(r"C:\Apps\Reader-Test-1161");
        let cli = Path::new(r"bin\app.exe");
        assert!(same_program_image(Path::new(r"C:\Apps\Reader-Test-1161\bin\app.exe"), root, cli));
        assert!(same_program_image(Path::new(r"c:\apps\reader-test-1161\BIN\APP.EXE"), root, cli));
        assert!(same_program_image(Path::new(r"\\?\C:\Apps\Reader-Test-1161\bin\app.exe"), root, cli));
        assert!(same_program_image(Path::new(r"C:\Apps\Reader-Test-1161\.old-1234\bin\app.exe"), root, cli));
        assert!(same_program_image(Path::new(r"\\?\C:\Apps\Reader-Test-1161\.old-99\BIN\APP.EXE"), root, cli));
        assert!(!same_program_image(Path::new(r"C:\Apps\Reader-Test-1161\app.exe"), root, cli));
        assert!(!same_program_image(Path::new(r"C:\Apps\Reader-Test-1161\.old-1234\app.exe"), root, cli));
        assert!(!same_program_image(Path::new(r"C:\Apps\Reader-Test-1161\bin\.old-1234\app.exe"), root, cli));
        assert!(!same_program_image(Path::new(r"C:\Apps\Reader-Test-1161\.old-1234\bin\other.exe"), root, cli));
        assert!(!same_program_image(Path::new(r"C:\Apps\Reader-Test-1161\.old-abc\bin\app.exe"), root, cli));
        assert!(!same_program_image(Path::new(r"C:\Apps\Other-Test-1161\bin\app.exe"), root, cli));
        assert!(!same_program_image(Path::new(r"C:\Apps\Other-Test-1161\.old-1234\bin\app.exe"), root, cli));
        assert!(!same_program_image(Path::new(r"\\server\share\bin\app.exe"), root, cli));
        assert!(!same_program_image(Path::new(r"\\?\UNC\server\share\bin\app.exe"), root, cli));
    }

    #[test]
    fn wait_pid_verifies_image_and_waits_for_exit() {
        let system = std::env::var_os("SystemRoot")
            .filter(|v| !v.is_empty())
            .map_or_else(|| PathBuf::from(r"C:\Windows"), PathBuf::from)
            .join("System32");
        let ping_exe = system.join("ping.exe");
        let cmd_exe = system.join("cmd.exe");

        // PID reuse: a running process that is not the desktop image isn't waited on.
        let mut child = Command::new(&ping_exe)
            .args(["-n", "6", "127.0.0.1"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        let t = Instant::now();
        assert!(wait_pid(child.id(), Path::new(r"C:\nonexistent\app-desktop.exe"), Duration::from_secs(30)));
        assert!(t.elapsed() < Duration::from_secs(2), "{:?}", t.elapsed());
        // The same process, matched as the desktop image: the short timeout runs out first.
        assert!(!wait_pid(child.id(), &ping_exe, Duration::from_millis(40)));
        let _ = child.kill();
        let _ = child.wait();

        // An exiting process completes the wait.
        let mut quick = Command::new(&cmd_exe)
            .args(["/d", "/c", "exit 0"])
            .creation_flags(CREATE_NO_WINDOW)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .unwrap();
        assert!(wait_pid(quick.id(), &cmd_exe, Duration::from_secs(5)));
        let _ = quick.kill();
        let _ = quick.wait();
        assert!(wait_pid(0, &cmd_exe, Duration::from_secs(1)));
    }
}
