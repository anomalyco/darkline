//! Private same-user SyncTeX IPC listener (`synctex.sock` / named pipe) and cached `SyncTexIndex` map.

use super::{FileStamp, UiCommand, file_stamp, submit_ui, wire};
use crate::edit::reload::Reload;
use crate::files::watch::Stamp;
use reader_core::synctex::{self, SyncTexIndex};
use serde::Deserialize;
use serde_json::{Value, json};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::sync_channel;
use std::sync::{Arc, OnceLock, RwLock};
use std::time::{Duration, Instant};

const MAX_LINE_BYTES: u64 = 64 * 1024;
const UI_REPLY_TIMEOUT: Duration = Duration::from_secs(10);
static RUNNING: AtomicBool = AtomicBool::new(false);

type CacheMap = HashMap<PathBuf, (PathBuf, FileStamp, Arc<SyncTexIndex>)>;
fn cache() -> &'static RwLock<CacheMap> { static C: OnceLock<RwLock<CacheMap>> = OnceLock::new(); C.get_or_init(|| RwLock::new(HashMap::new())) }

pub fn canonical_pdf(p: &Path) -> PathBuf { std::fs::canonicalize(p).unwrap_or_else(|_| std::path::absolute(p).unwrap_or_else(|_| p.to_path_buf())) }
pub fn evict(p: &Path) { cache().write().unwrap_or_else(|e| e.into_inner()).remove(&canonical_pdf(p)); }

pub fn get_or_load(pdf_path: &Path, force_reload: bool) -> Result<Option<Arc<SyncTexIndex>>, String> {
    let key = canonical_pdf(pdf_path);
    let Some(st_path) = synctex::discover(&key) else {
        if !synctex::is_busy(&key) {
            cache().write().unwrap_or_else(|e| e.into_inner()).remove(&key);
        }
        return Ok(None);
    };
    let stamp = file_stamp(&st_path);
    if !force_reload && let Some((p, s, idx)) = cache().read().unwrap_or_else(|e| e.into_inner()).get(&key) && *p == st_path && *s == stamp {
        return Ok(Some(idx.clone()));
    }
    let idx = Arc::new(SyncTexIndex::open(&st_path).map_err(|e| e.to_string())?);
    cache().write().unwrap_or_else(|e| e.into_inner()).insert(key, (st_path, stamp, idx.clone()));
    Ok(Some(idx))
}

pub fn start() {
    if RUNNING.swap(true, Ordering::SeqCst) { return; }
    if std::thread::Builder::new().name("synctex-ipc".into()).spawn(|| {
        if let Err(e) = listen() { tracing::warn!("synctex IPC listener failed: {e}"); RUNNING.store(false, Ordering::SeqCst); }
    }).is_err() { RUNNING.store(false, Ordering::SeqCst); }
}

pub fn stop() {
    if !RUNNING.swap(false, Ordering::SeqCst) { return; }
    #[cfg(unix)] if let Some(p) = wire::socket_path(crate::brand::BUNDLE_ID) { let _ = std::os::unix::net::UnixStream::connect(&p); let _ = std::fs::remove_file(&p); }
    #[cfg(windows)] let _ = std::fs::OpenOptions::new().read(true).write(true).open(wire::pipe_name(crate::brand::BUNDLE_ID));
}

pub fn try_forward_existing(pdf: &Path, source: &Path, line: u32, column: Option<u32>, reload: bool, background: bool) -> bool {
    let (pdf_abs, src_abs) = (canonical_pdf(pdf), canonical_pdf(source));
    let (Some(pdf_s), Some(src_s)) = (pdf_abs.to_str(), src_abs.to_str()) else { return false };
    let req = json!({"op": "forward", "pdf": pdf_s, "source": src_s, "line": line, "column": column.unwrap_or(0), "reload": reload, "background": background, "highlight": true});
    wire::send_json(crate::brand::BUNDLE_ID, &req, Duration::from_secs(5)).is_ok()
}

#[cfg(unix)]
fn listen() -> std::io::Result<()> {
    use std::os::unix::fs::{FileTypeExt, PermissionsExt};
    use std::os::unix::net::UnixListener;
    let path = wire::socket_path(crate::brand::BUNDLE_ID).ok_or_else(|| std::io::Error::other("no synctex socket directory"))?;
    reader_core::private::dir(path.parent().ok_or_else(|| std::io::Error::other("no synctex socket parent"))?)?;
    if let Ok(m) = std::fs::symlink_metadata(&path) {
        if !m.file_type().is_socket() { return Err(std::io::Error::other(format!("{} is not a socket", path.display()))); }
        std::fs::remove_file(&path)?;
    }
    let listener = UnixListener::bind(&path)?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))?;
    for stream in listener.incoming().flatten() {
        if !RUNNING.load(Ordering::SeqCst) { break; }
        if !wire::peer_is_us(&stream) { tracing::warn!("refused SyncTeX IPC connection from another user"); continue; }
        let _ = std::thread::Builder::new().name("synctex-conn".into()).spawn(move || {
            let _ = stream.set_read_timeout(Some(Duration::from_secs(5)));
            let _ = stream.set_write_timeout(Some(Duration::from_secs(5)));
            if let Ok(r) = stream.try_clone() { serve_connection(r, stream); }
        });
    }
    if wire::socket_path(crate::brand::BUNDLE_ID).is_some_and(|p| p == path) { let _ = std::fs::remove_file(&path); }
    Ok(())
}

#[cfg(windows)]
fn listen() -> std::io::Result<()> {
    loop {
        let pipe = win_pipe::Pipe::serve(&wire::pipe_name(crate::brand::BUNDLE_ID))?;
        if !RUNNING.load(Ordering::SeqCst) { break; }
        if !pipe.client_pid().is_some_and(wire::same_user_pid) { tracing::warn!("refused SyncTeX IPC connection from another user"); continue; }
        let (r, w) = pipe.into_ends();
        let _ = std::thread::Builder::new().name("synctex-conn".into()).spawn(move || serve_connection(r, w));
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn listen() -> std::io::Result<()> { Ok(()) }

/// Self-contained owner-ACL Windows named-pipe server so SyncTeX does not depend on `feature = "agents"`.
#[cfg(windows)]
mod win_pipe {
    use std::os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle};
    use std::sync::Arc;
    use windows_sys::Win32::Foundation::{CloseHandle, ERROR_BROKEN_PIPE, ERROR_IO_PENDING, ERROR_OPERATION_ABORTED, ERROR_PIPE_CONNECTED, ERROR_PIPE_NOT_CONNECTED, GetLastError, HANDLE, INVALID_HANDLE_VALUE, LocalFree};
    use windows_sys::Win32::Security::Authorization::{ConvertStringSecurityDescriptorToSecurityDescriptorW, SDDL_REVISION_1};
    use windows_sys::Win32::Security::SECURITY_ATTRIBUTES;
    use windows_sys::Win32::Storage::FileSystem::{FILE_FLAG_OVERLAPPED, PIPE_ACCESS_DUPLEX, ReadFile, WriteFile};
    use windows_sys::Win32::System::IO::{GetOverlappedResult, OVERLAPPED};
    use windows_sys::Win32::System::Pipes::{ConnectNamedPipe, CreateNamedPipeW, GetNamedPipeClientProcessId, PIPE_READMODE_BYTE, PIPE_REJECT_REMOTE_CLIENTS, PIPE_TYPE_BYTE, PIPE_UNLIMITED_INSTANCES, PIPE_WAIT};
    use windows_sys::Win32::System::Threading::CreateEventW;

    pub struct Pipe(Arc<OwnedHandle>);
    pub struct Io(Arc<OwnedHandle>);

    impl Io {
        fn run(&self, start: impl FnOnce(HANDLE, *mut OVERLAPPED) -> i32) -> std::io::Result<usize> {
            unsafe {
                let event = CreateEventW(std::ptr::null(), 1, 0, std::ptr::null());
                if event.is_null() { return Err(std::io::Error::last_os_error()); }
                let mut ov: OVERLAPPED = std::mem::zeroed();
                ov.hEvent = event;
                let h = self.0.as_raw_handle() as HANDLE;
                let mut n = 0u32;
                let started = start(h, &mut ov) != 0 || GetLastError() == ERROR_IO_PENDING;
                let r = if started && GetOverlappedResult(h, &ov, &mut n, 1) != 0 { Ok(n as usize) } else { Err(std::io::Error::last_os_error()) };
                CloseHandle(event);
                r
            }
        }
    }

    impl std::io::Read for Io {
        fn read(&mut self, buf: &mut [u8]) -> std::io::Result<usize> {
            let len = buf.len().min(u32::MAX as usize) as u32;
            match self.run(|h, ov| unsafe { ReadFile(h, buf.as_mut_ptr(), len, std::ptr::null_mut(), ov) }) {
                Err(e) if [ERROR_BROKEN_PIPE, ERROR_PIPE_NOT_CONNECTED, ERROR_OPERATION_ABORTED].map(|c| c as i32).contains(&e.raw_os_error().unwrap_or(0)) => Ok(0),
                r => r,
            }
        }
    }

    impl std::io::Write for Io {
        fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
            let len = buf.len().min(u32::MAX as usize) as u32;
            self.run(|h, ov| unsafe { WriteFile(h, buf.as_ptr(), len, std::ptr::null_mut(), ov) })
        }
        fn flush(&mut self) -> std::io::Result<()> { Ok(()) }
    }

    fn wide(s: &str) -> Vec<u16> { s.encode_utf16().chain(std::iter::once(0)).collect() }

    impl Pipe {
        pub fn serve(name: &str) -> std::io::Result<Self> {
            let mut sd = std::ptr::null_mut();
            let sddl = wide("D:P(A;;GA;;;OW)");
            if unsafe { ConvertStringSecurityDescriptorToSecurityDescriptorW(sddl.as_ptr(), SDDL_REVISION_1, &mut sd, std::ptr::null_mut()) } == 0 {
                return Err(std::io::Error::last_os_error());
            }
            let sa = SECURITY_ATTRIBUTES { nLength: std::mem::size_of::<SECURITY_ATTRIBUTES>() as u32, lpSecurityDescriptor: sd, bInheritHandle: 0 };
            let name = wide(name);
            let h = unsafe { CreateNamedPipeW(name.as_ptr(), PIPE_ACCESS_DUPLEX | FILE_FLAG_OVERLAPPED, PIPE_TYPE_BYTE | PIPE_READMODE_BYTE | PIPE_WAIT | PIPE_REJECT_REMOTE_CLIENTS, PIPE_UNLIMITED_INSTANCES, 64 << 10, 64 << 10, 0, &sa) };
            unsafe { LocalFree(sd) };
            if h == INVALID_HANDLE_VALUE { return Err(std::io::Error::last_os_error()); }
            let pipe = Self(Arc::new(unsafe { OwnedHandle::from_raw_handle(h) }));
            match Io(pipe.0.clone()).run(|h, ov| unsafe { ConnectNamedPipe(h, ov) }) {
                Err(e) if e.raw_os_error() == Some(ERROR_PIPE_CONNECTED as i32) => Ok(pipe),
                Err(e) => Err(e),
                Ok(_) => Ok(pipe),
            }
        }

        pub fn client_pid(&self) -> Option<u32> {
            let mut pid = 0u32;
            (unsafe { GetNamedPipeClientProcessId(self.0.as_raw_handle() as HANDLE, &mut pid) } != 0).then_some(pid)
        }

        pub fn into_ends(self) -> (Io, Io) { (Io(self.0.clone()), Io(self.0)) }
    }
}

#[derive(Deserialize)]
struct IpcReq {
    op: String, pdf: Option<String>, source: Option<String>, line: Option<u32>, column: Option<u32>,
    page: Option<usize>, x: Option<f32>, y: Option<f32>, reload: Option<bool>, background: Option<bool>,
    highlight: Option<bool>, open_editor: Option<bool>,
}

fn err(code: &str, msg: impl Into<String>) -> Value { json!({"ok": false, "code": code, "error": msg.into()}) }

fn serve_connection<R: Read, W: Write>(reader: R, mut writer: W) {
    let (mut buf, mut br) = (String::new(), BufReader::new(reader));
    loop {
        buf.clear();
        let Ok(n) = (&mut br).take(MAX_LINE_BYTES + 1).read_line(&mut buf) else { break };
        if n == 0 { break; }
        let resp = if buf.len() as u64 > MAX_LINE_BYTES { err("invalid_argument", "request too large") }
            else if buf.trim().is_empty() { continue; }
            else { match serde_json::from_str::<IpcReq>(buf.trim()) { Ok(r) => handle_request(r), Err(e) => err("invalid_argument", format!("invalid json: {e}")) } };
        let mut out = serde_json::to_vec(&resp).unwrap_or_else(|_| b"{\"ok\":false}".to_vec());
        out.push(b'\n');
        if writer.write_all(&out).is_err() || writer.flush().is_err() { break; }
    }
}

type PreparedReload = (Reload, Stamp);
type IndexResult = Result<Option<Arc<SyncTexIndex>>, String>;

/// Read an owned-bytes snapshot via the unified reloader (`Reload::read`) and verify the file
/// stamp did not change during the read, avoiding mmap `SIGBUS` and torn builds.
fn read_reload(pdf: &Path) -> Option<PreparedReload> {
    let stamp = Stamp::read(pdf)?;
    let reload = Reload::read(pdf).ok()?;
    (Stamp::read(pdf) == Some(stamp)).then_some((reload, stamp))
}

pub(super) fn preload_both(pdf: &Path) -> (Option<PreparedReload>, IndexResult) {
    std::thread::scope(|s| { let job = s.spawn(|| read_reload(pdf)); (job.join().ok().flatten(), get_or_load(pdf, true)) })
}

fn unwrap_idx(pdf: &Path, r: Result<Option<Arc<SyncTexIndex>>, String>) -> Result<Arc<SyncTexIndex>, Value> {
    match r { Ok(Some(i)) => Ok(i), Ok(None) => Err(err("io", format!("no SyncTeX file found beside {}", pdf.display()))), Err(e) => Err(err("io", e)) }
}

fn ask_ui(make: impl FnOnce(std::sync::mpsc::SyncSender<Result<bool, String>>) -> UiCommand) -> Result<bool, Value> {
    let (tx, rx) = sync_channel(1);
    submit_ui(make(tx));
    match rx.recv_timeout(UI_REPLY_TIMEOUT) { Ok(Ok(r)) => Ok(r), Ok(Err(e)) => Err(err("io", e)), Err(_) => Err(err("internal", "timed out waiting for desktop UI")) }
}

fn handle_request(req: IpcReq) -> Value {
    let t0 = Instant::now();
    let us = || t0.elapsed().as_micros() as u64;
    match req.op.as_str() {
        "ping" => json!({"ok": true, "pid": std::process::id(), "elapsed_us": us()}),
        "inverse" => {
            let Some(pdf) = req.pdf.as_deref().map(|p| canonical_pdf(Path::new(p))) else { return err("invalid_argument", "missing pdf") };
            let Some(page_1) = req.page.filter(|&p| p >= 1) else { return err("invalid_argument", "page must be >= 1") };
            let (Some(x), Some(y)) = (req.x.filter(|v| v.is_finite()), req.y.filter(|v| v.is_finite())) else {
                return err("invalid_argument", "missing or non-finite x or y");
            };
            let idx = match unwrap_idx(&pdf, get_or_load(&pdf, false)) { Ok(i) => i, Err(v) => return v };
            let Some(m) = idx.inverse(page_1 - 1, x, y) else { return err("no_match", format!("no SyncTeX match on page {page_1} at ({x:.2}, {y:.2})")) };
            let opened_editor = req.open_editor.unwrap_or(false)
                && crate::config::string("synctex.editor").filter(|s| !s.trim().is_empty())
                    .is_some_and(|ed| super::editor::launch(&ed, crate::config::list("synctex.editor-args").as_deref(), &pdf, &m.raw_file, &m.file, m.line, m.column).is_ok());
            json!({"ok": true, "file": m.file.to_string_lossy(), "raw_file": m.raw_file, "line": m.line, "column": m.column, "tag": m.tag, "opened_editor": opened_editor, "elapsed_us": us()})
        }
        "forward" => {
            let Some(pdf) = req.pdf.as_deref().map(|p| canonical_pdf(Path::new(p))) else { return err("invalid_argument", "missing pdf") };
            let Some(source) = req.source.as_deref().map(PathBuf::from) else { return err("invalid_argument", "missing source") };
            let Some(line) = req.line.filter(|&l| l >= 1) else { return err("invalid_argument", "line must be >= 1") };
            let want_reload = req.reload.unwrap_or(false);
            let (prepared, idx_res) = if want_reload { preload_both(&pdf) } else { (None, get_or_load(&pdf, false)) };
            let idx = match unwrap_idx(&pdf, idx_res) { Ok(i) => i, Err(v) => return v };
            let Some(matched) = idx.forward(&source, line, req.column.filter(|&c| c > 0)) else { return err("no_match", format!("no SyncTeX match for {}:{line}", source.display())) };
            let rects: Vec<[f32; 4]> = matched.rects.iter().map(|r| [r.x0, r.y0, r.x1, r.y1]).collect();
            let (point, page_1, matched_line, exact) = ([matched.point.x, matched.point.y], matched.page + 1, matched.line, matched.exact);
            match ask_ui(|tx| UiCommand::Forward { pdf, matched, prepared, background: req.background.unwrap_or(false), highlight: req.highlight.unwrap_or(true), reply: Some(tx) }) {
                Ok(reloaded) => json!({"ok": true, "page": page_1, "point": point, "rects": rects, "matched_line": matched_line, "exact": exact, "reloaded": reloaded, "elapsed_us": us()}),
                Err(v) => v,
            }
        }
        "reload" => {
            let Some(pdf) = req.pdf.as_deref().map(|p| canonical_pdf(Path::new(p))) else { return err("invalid_argument", "missing pdf") };
            let (prepared, idx_res) = preload_both(&pdf);
            let Some((reload, stamp)) = prepared else { return err("io", format!("couldn't read {}", pdf.display())) };
            match ask_ui(|tx| UiCommand::Reload { pdf, reload, stamp, has_index: idx_res.ok().flatten().is_some(), reply: Some(tx) }) {
                Ok(reloaded) => json!({"ok": true, "reloaded": reloaded, "elapsed_us": us()}),
                Err(v) => v,
            }
        }
        other => err("invalid_argument", format!("unknown op: {other}")),
    }
}
