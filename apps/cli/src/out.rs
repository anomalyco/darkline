//! Output: schema-tagged JSON, rounding for deterministic numbers, errors with stable codes,
//! exit statuses and hints, and per-thread capture so `batch` and `mcp` can run commands
//! in-process.

use reader_core::{Error, ErrorKind, Rect};
use serde::Serialize;
use std::cell::RefCell;
use std::io::Write;
use std::process::ExitCode;

/// The binary's name (set in Cargo.toml, the one place it is spelled; see AGENTS.md).
pub const BIN: &str = env!("CARGO_BIN_NAME");

/// Bumped when a schema changes incompatibly: scripts and agents parse this output, so a change
/// that would break them is a new version.
pub const SCHEMA_VERSION: u32 = 1;

pub fn schema(name: &str) -> String {
    format!("reader.{name}/{SCHEMA_VERSION}")
}

/// Round to 1/100 point so output doesn't churn on float noise.
pub fn r2(v: f32) -> f32 {
    // + 0.0 turns -0.0 into 0.0.
    (v * 100.0).round() / 100.0 + 0.0
}

pub fn rect(r: &Rect) -> [f32; 4] {
    [r2(r.x0), r2(r.y0), r2(r.x1), r2(r.y1)]
}

pub fn quad(q: &reader_core::Quad) -> [[f32; 2]; 4] {
    q.points.map(|p| [r2(p.x), r2(p.y)])
}

/// What a command printed, when it runs inside `batch` or `mcp`.
#[derive(Default)]
pub struct Captured {
    pub stdout: Vec<u8>,
    pub stderr: Vec<u8>,
    /// The command printed more than this thread's limit ([`set_capture_limit`]) and was stopped.
    pub over_limit: bool,
}

thread_local! {
    static CAPTURE: RefCell<Option<Captured>> = const { RefCell::new(None) };
    static QUIET: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static LIMIT: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The most this thread's captured commands may print (0: no limit); beyond it, printing fails.
pub fn set_capture_limit(bytes: usize) {
    LIMIT.with(|l| l.set(bytes));
}

/// Run `f` with this thread's output captured.
pub fn capture<R>(f: impl FnOnce() -> R) -> (R, Captured) {
    CAPTURE.with(|c| *c.borrow_mut() = Some(Captured::default()));
    let r = f();
    let got = CAPTURE.with(|c| c.borrow_mut().take()).unwrap_or_default();
    (r, got)
}

pub fn set_quiet(q: bool) {
    QUIET.with(|c| c.set(q));
}

pub fn quiet() -> bool {
    QUIET.with(|c| c.get())
}

/// Write to stdout (or this thread's capture).
pub fn emit(bytes: &[u8]) -> Result<(), Fail> {
    let limit = LIMIT.with(|l| l.get());
    let captured = CAPTURE.with(|c| {
        let mut c = c.borrow_mut();
        let c = c.as_mut()?;
        if limit > 0 && c.stdout.len() + bytes.len() > limit {
            c.over_limit = true;
            return Some(false);
        }
        c.stdout.extend_from_slice(bytes);
        Some(true)
    });
    match captured {
        Some(true) => return Ok(()),
        Some(false) => return Err(Fail::new("output_too_large", 6, format!("the result is over {} MiB", limit >> 20)).hint("ask for fewer pages, or write it to a file with -o")),
        None => {}
    }
    let mut out = std::io::stdout().lock();
    out.write_all(bytes).and_then(|_| out.flush()).map_err(Fail::write)
}

/// A line of human output.
pub fn line(s: impl AsRef<str>) -> Result<(), Fail> {
    let s = s.as_ref();
    let mut b = Vec::with_capacity(s.len() + 1);
    b.extend_from_slice(s.as_bytes());
    b.push(b'\n');
    emit(&b)
}

/// A note for people on stderr (dropped with `--quiet`).
pub fn note(s: impl AsRef<str>) {
    if quiet() {
        return;
    }
    err_line(s.as_ref());
}

fn err_line(s: &str) {
    let captured = CAPTURE.with(|c| {
        if let Some(c) = c.borrow_mut().as_mut() {
            c.stderr.extend_from_slice(s.as_bytes());
            c.stderr.push(b'\n');
            true
        } else {
            false
        }
    });
    if !captured {
        eprintln!("{s}");
    }
}

pub fn print_json<T: Serialize>(v: &T) -> Result<(), Fail> {
    let mut b = serde_json::to_vec(v).map_err(|e| Fail::io(e.to_string()))?;
    b.push(b'\n');
    emit(&b)
}

#[derive(Serialize)]
struct ErrorDoc<'a> {
    schema: String,
    error: ErrorBody<'a>,
}

#[derive(Serialize)]
struct ErrorBody<'a> {
    code: &'a str,
    message: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    hint: Option<&'a str>,
    #[serde(skip_serializing_if = "Option::is_none")]
    file: Option<&'a str>,
}

/// A failed command: a stable `code`, a message, an exit status and, where one helps, a hint
/// saying what to do instead.
#[derive(Debug, Clone)]
pub struct Fail {
    pub code: &'static str,
    pub message: String,
    pub exit: u8,
    pub hint: Option<String>,
    pub file: Option<String>,
    /// Already reported (per-file errors in a many-file run); only the exit status is left.
    pub reported: bool,
}

impl Fail {
    pub fn new(code: &'static str, exit: u8, message: impl Into<String>) -> Self {
        Self { code, message: message.into(), exit, hint: None, file: None, reported: false }
    }
    pub fn io(message: impl Into<String>) -> Self {
        Self::new("io", 3, message)
    }
    /// A failed write to stdout. A reader that went away (`| head`) is not an error.
    pub fn write(e: std::io::Error) -> Self {
        if e.kind() == std::io::ErrorKind::BrokenPipe { Self::new("broken_pipe", 0, "") } else { Self::io(e.to_string()) }
    }
    pub fn usage(message: impl Into<String>) -> Self {
        Self::new("invalid_argument", 2, message)
    }
    pub fn unsupported(message: impl Into<String>) -> Self {
        Self::new("unsupported", 6, message)
    }
    pub fn hint(mut self, h: impl Into<String>) -> Self {
        self.hint = Some(h.into());
        self
    }
    pub fn file(mut self, f: &str) -> Self {
        if self.file.is_none() {
            self.file = Some(f.to_string());
        }
        self
    }

    pub fn json(&self) -> serde_json::Value {
        serde_json::to_value(ErrorDoc {
            schema: schema("error"),
            error: ErrorBody { code: self.code, message: &self.message, hint: self.hint.as_deref(), file: self.file.as_deref() },
        })
        .unwrap_or_default()
    }

    /// Print the error (JSON on stderr with `--json`) and give the exit status.
    pub fn report(self, json: bool) -> ExitCode {
        ExitCode::from(self.report_code(json))
    }

    pub fn report_code(&self, json: bool) -> u8 {
        if self.code == "broken_pipe" {
            return 0;
        }
        if !self.reported {
            if json {
                err_line(&self.json().to_string());
            } else {
                let file = self.file.as_deref().map(|f| format!("{f}: ")).unwrap_or_default();
                err_line(&format!("error[{}]: {file}{}", self.code, self.message));
                if let Some(h) = &self.hint {
                    err_line(&format!("  hint: {h}"));
                }
            }
        }
        self.exit
    }
}

impl From<Error> for Fail {
    fn from(e: Error) -> Self {
        let exit = match e.kind {
            ErrorKind::InvalidArgument | ErrorKind::PageOutOfRange => 2,
            ErrorKind::Io | ErrorKind::Changed => 3,
            ErrorKind::InvalidPdf | ErrorKind::Truncated | ErrorKind::InvalidDocument => 4,
            ErrorKind::Encrypted => 5,
            ErrorKind::Render | ErrorKind::IncompleteRender | ErrorKind::Unsupported | ErrorKind::Cancelled | ErrorKind::Limit | ErrorKind::DrmProtected | ErrorKind::FormatDisabled => 6,
        };
        let hint = match e.kind {
            ErrorKind::Encrypted => Some("give its password with --password-file PATH or --password-stdin".to_string()),
            ErrorKind::PageOutOfRange => Some(format!("page numbers are 1-based; `{BIN} info FILE --no-analysis --json` gives page_count")),
            ErrorKind::InvalidPdf => Some(format!("the file may be truncated or not a PDF; `{BIN} info` reports what can be read")),
            ErrorKind::DrmProtected => Some("open a DRM-free copy instead".to_string()),
            ErrorKind::FormatDisabled => Some("turn on this format in Settings".to_string()),
            _ => None,
        };
        Fail { code: e.code(), message: e.message, exit, hint, file: None, reported: false }
    }
}

/// Collects per-file failures in a many-file run: each is reported as it happens, and the run
/// exits with the first one's status.
/// A failure in the log, with the command line that met it (passwords left out).
pub fn log_failure(f: &Fail) {
    if f.reported || f.code == "broken_pipe" {
        return;
    }
    let file = f.file.as_deref().map(|f| format!("{f}: ")).unwrap_or_default();
    tracing::warn!("{}: error[{}]: {file}{}", command_line(std::env::args_os().map(|a| a.to_string_lossy().into_owned())), f.code, f.message);
}

/// Timestamp services can carry credentials in the URL path or query.
fn command_line(args: impl Iterator<Item = String>) -> String {
    let mut out = Vec::new();
    let mut secret = false;
    for a in args {
        let flag = a.starts_with('-') && a.contains("password") || matches!(a.split('=').next(), Some("--timestamp" | "--tsa"));
        out.push(match a.split_once('=') {
            Some((k, _)) if flag => format!("{k}=…"),
            _ if secret => "…".to_string(),
            _ => a,
        });
        secret = flag && !out.last().is_some_and(|l| l.contains('='));
    }
    out.join(" ")
}

#[derive(Default)]
pub struct Failures {
    first: Option<u8>,
}

impl Failures {
    pub fn add(&mut self, f: Fail, json: bool) {
        log_failure(&f);
        let code = f.report_code(json);
        if code != 0 && self.first.is_none() {
            self.first = Some(code);
        }
    }
    pub fn finish(self) -> Result<(), Fail> {
        match self.first {
            None => Ok(()),
            Some(exit) => Err(Fail { reported: true, ..Fail::new("failed", exit, "") }),
        }
    }
}

pub use reader_ops::par_map;

/// Run `f` over `items` on `threads` workers and hand each result to `sink` in input order as
/// soon as it and everything before it are done (streaming output for long runs).
///
/// The sliding window is `(n * 4).max(16)` where `n` is the active worker count, so it stays
/// bounded in `O(threads)` while absorbing uneven item times. Because `want` advances before
/// `sink` runs, workers stay pipelined while `sink` runs, so up to `window` items may be in
/// flight or buffered plus 1 currently in `sink` (`window + 1` total).
pub fn par_stream<T: Sync, R: Send>(items: &[T], threads: usize, f: impl Fn(&T) -> R + Sync, mut sink: impl FnMut(usize, R) -> bool) {
    let n = if threads == 0 { std::thread::available_parallelism().map(|n| n.get()).unwrap_or(4) } else { threads };
    let n = n.min(items.len()).max(1);
    if n == 1 {
        for (i, it) in items.iter().enumerate() {
            if !sink(i, f(it)) {
                return;
            }
        }
        return;
    }
    struct State<R> {
        next: usize,
        want: usize,
        stop: bool,
        pending: std::collections::BTreeMap<usize, R>,
        waiting_workers: usize,
        consumer_waiting: bool,
    }
    struct Stop<'a, R> {
        state: &'a std::sync::Mutex<State<R>>,
        ready: &'a std::sync::Condvar,
        space: &'a std::sync::Condvar,
        always: bool,
    }
    impl<R> Drop for Stop<'_, R> {
        fn drop(&mut self) {
            if self.always || std::thread::panicking() {
                let mut st = self.state.lock().unwrap_or_else(|e| e.into_inner());
                st.stop = true;
                self.ready.notify_all();
                self.space.notify_all();
            }
        }
    }
    let state = std::sync::Mutex::new(State::<R> {
        next: 0,
        want: 0,
        stop: false,
        pending: std::collections::BTreeMap::new(),
        waiting_workers: 0,
        consumer_waiting: false,
    });
    let ready = std::sync::Condvar::new();
    let space = std::sync::Condvar::new();
    let window = n.saturating_mul(4).max(16);
    std::thread::scope(|s| {
        // Bound before spawning so if `s.spawn` panics mid-loop, already-spawned workers wake and
        // exit instead of blocking forever on a full window when the scope joins them.
        let _stop = Stop { state: &state, ready: &ready, space: &space, always: true };
        for _ in 0..n {
            let (state, ready, space, f) = (&state, &ready, &space, &f);
            s.spawn(move || {
                let _stop = Stop { state, ready, space, always: false };
                loop {
                    let i = {
                        let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                        loop {
                            if st.stop || st.next >= items.len() {
                                return;
                            }
                            if st.next < st.want.saturating_add(window) {
                                let i = st.next;
                                st.next += 1;
                                if st.next >= items.len() && st.waiting_workers > 0 {
                                    space.notify_all();
                                }
                                break i;
                            }
                            st.waiting_workers += 1;
                            st = space.wait(st).unwrap_or_else(|e| e.into_inner());
                            st.waiting_workers -= 1;
                        }
                    };
                    let r = f(&items[i]);
                    let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                    if st.stop {
                        return;
                    }
                    st.pending.insert(i, r);
                    if i == st.want && st.consumer_waiting {
                        ready.notify_one();
                    }
                }
            });
        }
        loop {
            let (i, r) = {
                let mut st = state.lock().unwrap_or_else(|e| e.into_inner());
                loop {
                    let want = st.want;
                    if let Some(r) = st.pending.remove(&want) {
                        st.want = want + 1;
                        if st.waiting_workers > 0 {
                            space.notify_one();
                        }
                        break (want, r);
                    }
                    if st.stop || st.want >= items.len() {
                        return;
                    }
                    st.consumer_waiting = true;
                    st = ready.wait(st).unwrap_or_else(|e| e.into_inner());
                    st.consumer_waiting = false;
                }
            };
            if !sink(i, r) {
                return;
            }
        }
    });
}

/// Base64 (standard alphabet, padded), for binary output inside JSON.
pub fn base64(data: &[u8]) -> String {
    const T: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let mut s = String::with_capacity(data.len().div_ceil(3) * 4);
    for c in data.chunks(3) {
        let n = (c[0] as u32) << 16 | (*c.get(1).unwrap_or(&0) as u32) << 8 | *c.get(2).unwrap_or(&0) as u32;
        s.push(T[(n >> 18) as usize & 63] as char);
        s.push(T[(n >> 12) as usize & 63] as char);
        s.push(if c.len() > 1 { T[(n >> 6) as usize & 63] as char } else { '=' });
        s.push(if c.len() > 2 { T[n as usize & 63] as char } else { '=' });
    }
    s
}

#[cfg(test)]
mod tests {
    #[test]
    fn passwords_stay_out_of_the_log() {
        let args = ["cli", "decrypt", "x.pdf", "--password", "hunter2", "--owner-password=s3cret", "-o", "y.pdf"].map(String::from);
        assert_eq!(super::command_line(args.into_iter()), "cli decrypt x.pdf --password … --owner-password=… -o y.pdf");
        let args = ["cli", "sign", "--timestamp", "https://example.org/?token=secret", "--timestamp=https://user:secret@example.org"].map(String::from);
        assert_eq!(super::command_line(args.into_iter()), "cli sign --timestamp … --timestamp=…");
    }

    use super::par_stream;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::{Condvar, Mutex};

    #[test]
    fn par_stream_delivers_in_order_for_all_thread_counts() {
        for threads in [0, 1, 4] {
            let items: Vec<usize> = (0..64).collect();
            let mut got = Vec::new();
            par_stream(&items, threads, |&i| i * 2, |i, r| {
                got.push((i, r));
                true
            });
            assert_eq!(got, items.iter().map(|&i| (i, i * 2)).collect::<Vec<_>>());

            let empty: &[usize] = &[];
            let mut called = false;
            par_stream(empty, threads, |_| 0usize, |_, _| {
                called = true;
                true
            });
            assert!(!called);

            let mut got = Vec::new();
            par_stream(&[42usize], threads, |&x| x + 1, |i, r| {
                got.push((i, r));
                true
            });
            assert_eq!(got, vec![(0, 43)]);
        }
    }

    #[test]
    fn par_stream_holds_order_when_later_items_finish_first() {
        let items: Vec<usize> = (0..64).collect();
        let done = Mutex::new(false);
        let cv = Condvar::new();
        let finish_order = Mutex::new(Vec::new());
        let mut got = Vec::new();
        par_stream(&items, 4, |&i| {
            if i == 0 {
                let mut d = done.lock().unwrap();
                while !*d {
                    d = cv.wait(d).unwrap();
                }
            }
            finish_order.lock().unwrap().push(i);
            if i == 1 {
                let mut d = done.lock().unwrap();
                *d = true;
                cv.notify_all();
            }
            i
        }, |i, r| {
            got.push((i, r));
            true
        });
        assert_eq!(got, items.iter().map(|&i| (i, i)).collect::<Vec<_>>());
        let order = finish_order.into_inner().unwrap();
        let pos1 = order.iter().position(|&i| i == 1).unwrap();
        let pos0 = order.iter().position(|&i| i == 0).unwrap();
        assert!(pos1 < pos0);
    }

    #[test]
    fn par_stream_bounds_lookahead_and_parallelism() {
        const ITEMS: usize = 64;
        const WINDOW: usize = 16;
        let items: Vec<usize> = (0..ITEMS).collect();
        let gate = Mutex::new(false);
        let gate_cv = Condvar::new();
        let progress = Mutex::new(());
        let progress_cv = Condvar::new();
        let started = AtomicUsize::new(0);
        let max_index = AtomicUsize::new(0);
        let finished_non_zero = AtomicUsize::new(0);
        let active = AtomicUsize::new(0);
        let max_active = AtomicUsize::new(0);
        let running = AtomicUsize::new(0);
        let max_running = AtomicUsize::new(0);
        let got = std::thread::scope(|s| {
            let worker = s.spawn(|| {
                let mut got = Vec::new();
                par_stream(&items, 4, |&i| {
                    let now_running = running.fetch_add(1, Ordering::SeqCst) + 1;
                    max_running.fetch_max(now_running, Ordering::SeqCst);
                    let now_active = active.fetch_add(1, Ordering::SeqCst) + 1;
                    max_active.fetch_max(now_active, Ordering::SeqCst);
                    started.fetch_add(1, Ordering::SeqCst);
                    max_index.fetch_max(i, Ordering::SeqCst);
                    if i == 0 {
                        {
                            let _guard = progress.lock().unwrap();
                            progress_cv.notify_all();
                        }
                        let mut g = gate.lock().unwrap();
                        while !*g {
                            g = gate_cv.wait(g).unwrap();
                        }
                    }
                    running.fetch_sub(1, Ordering::SeqCst);
                    if i > 0 {
                        finished_non_zero.fetch_add(1, Ordering::SeqCst);
                        let _guard = progress.lock().unwrap();
                        progress_cv.notify_all();
                    }
                    i
                }, |i, r| {
                    got.push((i, r));
                    active.fetch_sub(1, Ordering::SeqCst);
                    true
                });
                got
            });
            let mut guard = progress.lock().unwrap();
            while finished_non_zero.load(Ordering::SeqCst) < 15 || started.load(Ordering::SeqCst) < 16 {
                guard = progress_cv.wait(guard).unwrap();
            }
            drop(guard);
            let observed_started = started.load(Ordering::SeqCst);
            let observed_max = max_index.load(Ordering::SeqCst);
            {
                let mut g = gate.lock().unwrap();
                *g = true;
                gate_cv.notify_all();
            }
            let got = worker.join().unwrap();
            assert_eq!(observed_started, 16);
            assert_eq!(observed_max, 15);
            got
        });
        assert_eq!(got, items.iter().map(|&i| (i, i)).collect::<Vec<_>>());
        assert!(max_running.load(Ordering::SeqCst) <= 4);
        assert!(max_active.load(Ordering::SeqCst) <= WINDOW + 1);
    }

    #[test]
    fn par_stream_stops_on_early_sink_false() {
        let items: Vec<usize> = (0..200).collect();
        let started = AtomicUsize::new(0);
        let mut got = Vec::new();
        par_stream(&items, 4, |&i| {
            started.fetch_add(1, Ordering::SeqCst);
            i
        }, |i, r| {
            got.push((i, r));
            i < 2
        });
        assert_eq!(got, vec![(0, 0), (1, 1), (2, 2)]);
        let started = started.load(Ordering::SeqCst);
        assert!(started < 64, "started {started}");
    }

    #[test]
    fn par_stream_propagates_worker_panics() {
        for bad in [0usize, 5usize] {
            let items: Vec<usize> = (0..64).collect();
            let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                par_stream(&items, 4, |&i| {
                    if i == bad {
                        panic!("worker panic on {i}");
                    }
                    i
                }, |_, _| true);
            }));
            assert!(result.is_err());
        }
    }

    #[test]
    fn par_stream_reports_errors_in_input_order() {
        let items: Vec<usize> = (0..64).collect();
        let failed_three = Mutex::new(false);
        let cv = Condvar::new();
        let mut seen = Vec::new();
        let mut first_err = None;
        par_stream(&items, 4, |&i| -> Result<usize, usize> {
            if i == 1 {
                let mut done = failed_three.lock().unwrap();
                while !*done {
                    done = cv.wait(done).unwrap();
                }
                Err(1)
            } else if i == 3 {
                let mut done = failed_three.lock().unwrap();
                *done = true;
                cv.notify_all();
                Err(3)
            } else {
                Ok(i)
            }
        }, |i, r| {
            seen.push((i, r));
            if let Err(e) = r {
                first_err = Some(e);
                return false;
            }
            true
        });
        assert_eq!(first_err, Some(1));
        assert_eq!(seen, vec![(0, Ok(0)), (1, Err(1))]);
    }
}
