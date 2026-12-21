//! Shared same-user SyncTeX IPC address, peer-UID verification, and single-line JSON client.
//! Included by both `reader-desktop` and `reader-cli` (via `#[path]`, like `brand.rs`).

use serde_json::Value;
use std::io::{BufRead, BufReader, Read, Write};
#[cfg(unix)]
use std::path::PathBuf;
use std::time::Duration;

pub const MAX_LINE: u64 = 128 * 1024;

#[cfg(unix)]
pub fn socket_path(app_id: &str) -> Option<PathBuf> {
    use std::os::unix::ffi::OsStrExt;
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    let cand = if let Some(root) = var("RUNE_DIRS_ROOT") { root.join("cache").join(app_id).join("synctex/synctex.sock") }
        else if cfg!(target_os = "linux") && let Some(rt) = var("XDG_RUNTIME_DIR") { rt.join(app_id).join("synctex.sock") }
        else {
            let home = var("HOME")?;
            let base = if cfg!(target_vendor = "apple") { home.join("Library/Caches").join(app_id) }
                else { var("XDG_CACHE_HOME").filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".cache")).join(app_id) };
            base.join("synctex/synctex.sock")
        };
    if cand.as_os_str().as_bytes().len() < 100 { return Some(cand); }
    let h = cand.as_os_str().as_bytes().iter().fold(0xcbf2_9ce4_8422_2325u64, |a, &b| (a ^ u64::from(b)).wrapping_mul(0x0100_0000_01b3));
    Some(PathBuf::from(format!("/tmp/reader-st-{}", unsafe { libc::geteuid() })).join(format!("{h:016x}.sock")))
}

#[cfg(windows)]
pub fn pipe_name(app_id: &str) -> String {
    let user: String = std::env::var("USERNAME").unwrap_or_default().chars().filter(|c| c.is_ascii_alphanumeric()).collect();
    if let Some(root) = std::env::var_os("RUNE_DIRS_ROOT").filter(|v| !v.is_empty()) {
        use std::hash::{DefaultHasher, Hash, Hasher};
        let mut h = DefaultHasher::new();
        root.hash(&mut h);
        return format!(r"\\.\pipe\{app_id}-synctex-{user}-{:016x}", h.finish());
    }
    format!(r"\\.\pipe\{app_id}-synctex-{user}")
}

#[cfg(unix)]
pub fn peer_is_us(stream: &std::os::unix::net::UnixStream) -> bool {
    use std::os::fd::AsRawFd;
    let me = unsafe { libc::geteuid() };
    #[cfg(target_os = "linux")]
    {
        let (mut cred, mut len) = (libc::ucred { pid: 0, uid: u32::MAX, gid: 0 }, std::mem::size_of::<libc::ucred>() as libc::socklen_t);
        unsafe { libc::getsockopt(stream.as_raw_fd(), libc::SOL_SOCKET, libc::SO_PEERCRED, (&mut cred as *mut libc::ucred).cast(), &mut len) == 0 && cred.uid == me }
    }
    #[cfg(not(target_os = "linux"))]
    {
        let (mut uid, mut gid) = (u32::MAX, u32::MAX);
        unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) == 0 && uid == me }
    }
}

#[cfg(windows)]
pub fn same_user_pid(pid: u32) -> bool {
    use windows_sys::Win32::Foundation::{CloseHandle, HANDLE};
    use windows_sys::Win32::Security::{EqualSid, GetTokenInformation, TOKEN_QUERY, TOKEN_USER, TokenUser};
    use windows_sys::Win32::System::Threading::{GetCurrentProcess, OpenProcess, OpenProcessToken, PROCESS_QUERY_LIMITED_INFORMATION};
    let user_of = |p: HANDLE| -> Option<Vec<u8>> {
        let (mut tok, mut sz): (HANDLE, u32) = (std::ptr::null_mut(), 0);
        if unsafe { OpenProcessToken(p, TOKEN_QUERY, &mut tok) } == 0 { return None; }
        unsafe { GetTokenInformation(tok, TokenUser, std::ptr::null_mut(), 0, &mut sz) };
        let mut buf = vec![0u8; sz as usize];
        let ok = unsafe { GetTokenInformation(tok, TokenUser, buf.as_mut_ptr().cast(), sz, &mut sz) } != 0;
        unsafe { CloseHandle(tok) };
        ok.then_some(buf)
    };
    let other = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid) };
    if other.is_null() { return false; }
    let theirs = user_of(other);
    unsafe { CloseHandle(other) };
    match (theirs, user_of(unsafe { GetCurrentProcess() })) {
        (Some(a), Some(b)) => unsafe { EqualSid((*(a.as_ptr() as *const TOKEN_USER)).User.Sid, (*(b.as_ptr() as *const TOKEN_USER)).User.Sid) != 0 },
        _ => false,
    }
}

#[cfg(windows)]
fn server_is_us(f: &std::fs::File) -> bool {
    use std::os::windows::io::AsRawHandle;
    use windows_sys::Win32::Foundation::HANDLE;
    use windows_sys::Win32::System::Pipes::GetNamedPipeServerProcessId;
    let mut pid = 0u32;
    unsafe { GetNamedPipeServerProcessId(f.as_raw_handle() as HANDLE, &mut pid) != 0 } && same_user_pid(pid)
}

fn exchange<S: Read + Write>(mut stream: S, req: &Value) -> std::io::Result<String> {
    let mut payload = serde_json::to_vec(req).map_err(std::io::Error::other)?;
    payload.push(b'\n');
    stream.write_all(&payload)?;
    stream.flush()?;
    let mut reply = String::new();
    if BufReader::new(stream).take(MAX_LINE).read_line(&mut reply)? == 0 {
        return Err(std::io::Error::new(std::io::ErrorKind::UnexpectedEof, "SyncTeX IPC closed without reply"));
    }
    Ok(reply)
}

#[cfg(unix)]
pub fn send_json(app_id: &str, req: &Value, timeout: Duration) -> std::io::Result<String> {
    let stream = std::os::unix::net::UnixStream::connect(socket_path(app_id).ok_or_else(|| std::io::Error::other("no SyncTeX socket path"))?)?;
    if !peer_is_us(&stream) { return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "SyncTeX socket belongs to another user")); }
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
    exchange(stream, req)
}

#[cfg(windows)]
pub fn send_json(app_id: &str, req: &Value, _timeout: Duration) -> std::io::Result<String> {
    let pipe = std::fs::OpenOptions::new().read(true).write(true).open(pipe_name(app_id))?;
    if !server_is_us(&pipe) { return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, "SyncTeX pipe belongs to another user")); }
    exchange(pipe, req)
}

#[cfg(not(any(unix, windows)))]
pub fn send_json(_app_id: &str, _req: &Value, _timeout: Duration) -> std::io::Result<String> {
    Err(std::io::Error::other("SyncTeX IPC is unsupported on this platform"))
}
