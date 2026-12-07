//! Logging for the app and the CLI. `tracing` events go to a log file, written
//! on a thread of its own so a log call never waits on the disk, and to stderr. Panics on any
//! thread are logged with their backtraces. The debug switch changes what our crates log at once,
//! without a restart.
//!
//! Log where something fails or changes state (a document that won't open, a save that failed,
//! the GPU giving up), never per frame, tile, glyph or scroll step: the level check is cheap, but
//! the line isn't, and a hot path has no use for one.

mod file;
mod system;

use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use tracing_subscriber::layer::SubscriberExt as _;
use tracing_subscriber::{EnvFilter, Layer as _, Registry, fmt, reload};

#[doc(hidden)]
pub use tracing as __tracing;

/// The commit this was built from (`build.rs`).
pub const COMMIT: &str = env!("READER_COMMIT");
/// That commit's date, `YYYY-MM-DD` (empty when unknown).
pub const COMMIT_DATE: &str = env!("READER_COMMIT_DATE");

/// The target panics are logged under. Stderr leaves them out: Rust's own report is there.
const PANIC: &str = "panic";

/// How a program logs.
pub struct Config {
    /// The folder for the log file; `None` writes no file.
    pub dir: Option<PathBuf>,
    /// The log file's name (`app.log`). Once it fills it moves to `app.1.log` (`file.rs`).
    pub file: &'static str,
    /// What runs (name, version, commit, renderer): the first line of each run, the OS after it.
    pub header: String,
    /// Our crates' target prefixes (`reader`): the switch sets their level. Everything else
    /// logs only warnings and errors.
    pub targets: Vec<&'static str>,
    /// The environment variable whose value replaces the filters, as `RUST_LOG` does
    /// (`READER_LOG`). While it's set the switch changes nothing.
    pub env: String,
    /// What stderr shows when `env` isn't set: `Some("warn")`, or `None` for nothing.
    pub stderr: Option<&'static str>,
    /// Open the file now (the app: every launch says what it runs on), rather than at the first
    /// line (the CLI: a run that logs nothing writes nothing).
    pub eager: bool,
    /// Whether debug logs start on.
    pub debug: bool,
    /// The saved switch, read on the log's thread so start-up never waits for it.
    pub saved: Option<fn() -> Option<bool>>,
    /// Where lines go when there's no log file (`dir` is `None`): the host's own, such as the
    /// browser's console. It gets each line the debug switch lets through, with its level and
    /// target, and nothing reads a clock for it (the browser build has none). `None` adds nothing.
    pub sink: Option<Sink>,
}

/// A host's own place for log lines (`Config::sink`): the level, the target and the line.
pub type Sink = fn(Level, &str, &str);

pub use tracing::Level;

struct State {
    filter: reload::Handle<EnvFilter, Registry>,
    targets: Vec<&'static str>,
    /// `Config::env` is set: the filters are the environment's.
    pinned: bool,
    file: Option<PathBuf>,
}

static STATE: OnceLock<State> = OnceLock::new();
static SINK: OnceLock<file::Sink> = OnceLock::new();
static DEBUG: AtomicBool = AtomicBool::new(false);

/// Starts logging for this process: once, first thing in `main`. A second call does nothing.
pub fn init(cfg: Config) {
    if STATE.get().is_some() {
        return;
    }
    let env = std::env::var(&cfg.env).ok().filter(|v| !v.is_empty());
    let pinned = env.as_deref().filter(|v| EnvFilter::try_new(v).is_ok());
    DEBUG.store(cfg.debug, Ordering::Relaxed);
    let file_filter = match pinned {
        // Panics are always kept, whatever the environment asks for.
        Some(v) => EnvFilter::new(format!("{v},{PANIC}=error")),
        None => levels(&cfg.targets, cfg.debug),
    };
    let (filter, handle) = reload::Layer::new(file_filter);
    let path = cfg.dir.as_ref().map(|d| d.join(cfg.file));
    let saved = cfg.saved.filter(|_| pinned.is_none());
    // The debug switch's filter goes with the file, else with the host's sink.
    let to_log: Option<Box<dyn tracing_subscriber::Layer<Registry> + Send + Sync>> = match (&path, cfg.sink) {
        (Some(p), _) => {
            let first: Box<dyn FnOnce() + Send> = Box::new(move || {
                if let Some(on) = saved.and_then(|f| f()) {
                    set_debug(on);
                }
            });
            let header = format!("{}; {}; pid {}", cfg.header, system::os(), std::process::id());
            let _ = SINK.set(file::Sink::new(p.clone(), header, first));
            Some(fmt::layer().with_ansi(false).with_thread_names(true).with_writer(ToFile).with_filter(filter).boxed())
        }
        (None, Some(sink)) => Some(ToSink(sink).with_filter(filter).boxed()),
        (None, None) => None,
    };
    let sink_saved = (path.is_none() && cfg.sink.is_some()).then_some(saved).flatten();
    let stderr = match (pinned, cfg.stderr) {
        (Some(v), _) => Some(EnvFilter::new(v)),
        (None, Some(d)) => Some(EnvFilter::new(format!("{d},{PANIC}=off"))),
        (None, None) => None,
    };
    let to_stderr = stderr.map(|f| fmt::layer().with_ansi(false).with_writer(std::io::stderr).with_filter(f));
    if tracing::subscriber::set_global_default(Registry::default().with(to_log).with(to_stderr)).is_err() {
        return;
    }
    // `log` records (Rune, wgpu): warnings and errors only, unless the environment asks for
    // more, so their debug lines stay a level check.
    let most = if pinned.is_some() { tracing_log::log::LevelFilter::Trace } else { tracing_log::log::LevelFilter::Warn };
    // This thread's sentinel now, so it's destroyed with the rest at exit (one first touched after
    // that would be made anew).
    LIVE.with(|_| ());
    if tracing_log::log::set_boxed_logger(Box::new(FromLog(tracing_log::LogTracer::new()))).is_ok() {
        tracing_log::log::set_max_level(most);
    }
    log_panics();
    let _ = STATE.set(State { filter: handle, targets: cfg.targets, pinned: pinned.is_some(), file: path });
    // Without a file there's no log thread to read the saved switch on: it's read now.
    if let Some(on) = sink_saved.and_then(|f| f()) {
        set_debug(on);
    }
    if env.is_some() && pinned.is_none() {
        tracing::warn!("{} isn't a filter tracing understands; ignored", cfg.env);
    }
    if cfg.eager
        && let Some(s) = SINK.get()
    {
        s.start();
    }
}

/// `warn` for everything, `debug` or `info` for our crates.
fn levels(targets: &[&str], debug: bool) -> EnvFilter {
    let level = if debug { "debug" } else { "info" };
    let mut d = String::from("warn");
    for t in targets {
        let _ = write!(d, ",{t}={level}");
    }
    EnvFilter::new(d)
}

/// Whether debug logs are on.
pub fn debug() -> bool {
    DEBUG.load(Ordering::Relaxed)
}

/// Turns debug logs on or off, at once (the caller saves the choice).
pub fn set_debug(on: bool) {
    let Some(st) = STATE.get() else { return };
    if DEBUG.swap(on, Ordering::Relaxed) == on || st.pinned {
        return;
    }
    if let Err(e) = st.filter.reload(levels(&st.targets, on)) {
        tracing::warn!("can't change the log level: {e}");
    }
    tracing::info!("debug logs {}", if on { "on" } else { "off" });
}

/// The log file, once logging has started with one.
pub fn file() -> Option<&'static Path> {
    STATE.get()?.file.as_deref()
}

/// Waits (up to a second) until every line logged so far is in the file: before the process
/// exits, and after a panic.
pub fn flush() {
    if let Some(s) = SINK.get() {
        s.flush(Duration::from_secs(1));
    }
}

/// Where the log folder is without Rune (the CLI): Rune's `AppDirs::logs`, which the app uses,
/// for the same id. `RUNE_DIRS_ROOT` moves it under that root, as it does Rune's.
pub fn logs_dir(id: &str) -> Option<PathBuf> {
    let var = |k: &str| std::env::var_os(k).filter(|v| !v.is_empty()).map(PathBuf::from);
    if let Some(root) = var("RUNE_DIRS_ROOT") {
        return Some(root.join("logs").join(id));
    }
    let home = if cfg!(windows) { var("USERPROFILE").or_else(|| var("HOME")) } else { var("HOME") }?;
    Some(if cfg!(any(target_os = "macos", target_os = "ios")) {
        home.join("Library").join("Logs").join(id)
    } else if cfg!(windows) {
        var("LOCALAPPDATA").unwrap_or_else(|| home.join("AppData").join("Local")).join(id).join("Logs")
    } else {
        var("XDG_STATE_HOME").filter(|p| p.is_absolute()).unwrap_or_else(|| home.join(".local").join("state")).join(id).join("logs")
    })
}

/// An error and every error under it, on one line: `can't save: Permission denied (os error 13)`.
pub fn chain(e: &(dyn std::error::Error + 'static)) -> String {
    let mut s = e.to_string();
    let mut cause = e.source();
    while let Some(c) = cause {
        let _ = write!(s, ": {c}");
        cause = c.source();
    }
    s
}

/// The stack where it's made, printed with `{}` (`error!`).
#[doc(hidden)]
pub fn stack() -> std::backtrace::Backtrace {
    std::backtrace::Backtrace::force_capture()
}

/// `tracing::error!` with the stack it was called from after the message: for failures that
/// shouldn't happen (a save, a redaction, the GPU). Cold paths only: capturing the stack and
/// printing it takes milliseconds.
#[macro_export]
macro_rules! error {
    ($($arg:tt)+) => {
        $crate::__tracing::error!("{}\nstack backtrace:\n{}", format_args!($($arg)+), $crate::stack())
    };
}

/// Every panic, on any thread, goes to the log with its backtrace before Rust's own report.
fn log_panics() {
    let report = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        let thread = std::thread::current();
        let name = thread.name().unwrap_or("unnamed");
        let at = info.location().map(|l| l.to_string()).unwrap_or_default();
        let what = info.payload_as_str().unwrap_or("Box<dyn Any>");
        let backtrace = std::backtrace::Backtrace::force_capture();
        tracing::error!(target: PANIC, "thread '{name}' panicked at {at}: {what}\nstack backtrace:\n{backtrace}");
        // The log's own thread can't wait for itself.
        if name != file::THREAD {
            flush();
        }
        report(info);
    }));
}

thread_local! {
    /// Destroyed with the thread's other thread-locals, the fmt layers' buffer among them.
    static LIVE: Live = const { Live };
}

struct Live;

impl Drop for Live {
    fn drop(&mut self) {}
}

/// `log` records on to tracing while the thread's thread-locals live. Exit handlers run after the
/// exiting thread's are destroyed, and a driver's can still log: NVIDIA's GLX library destroys
/// its EGL contexts there, and wgpu's EGL debug callback (debug builds) logs the error. The fmt
/// layer's buffer is gone by then; a panic there aborted every debug run on Linux at its exit.
struct FromLog(tracing_log::LogTracer);

impl tracing_log::log::Log for FromLog {
    fn enabled(&self, metadata: &tracing_log::log::Metadata<'_>) -> bool {
        self.0.enabled(metadata)
    }
    fn log(&self, record: &tracing_log::log::Record<'_>) {
        if LIVE.try_with(|_| ()).is_ok() {
            self.0.log(record);
        }
    }
    fn flush(&self) {
        self.0.flush();
    }
}

/// The host's sink as a layer (`Config::sink`): each event's message, then its other fields.
struct ToSink(Sink);

impl<S: tracing::Subscriber> tracing_subscriber::Layer<S> for ToSink {
    fn on_event(&self, event: &tracing::Event<'_>, _: tracing_subscriber::layer::Context<'_, S>) {
        let mut line = Line(String::new());
        event.record(&mut line);
        let m = event.metadata();
        (self.0)(*m.level(), m.target(), &line.0);
    }
}

/// An event's fields as one line: the message as it reads, the rest as `name=value`.
struct Line(String);

impl tracing::field::Visit for Line {
    fn record_debug(&mut self, field: &tracing::field::Field, value: &dyn std::fmt::Debug) {
        let gap = if self.0.is_empty() { "" } else { " " };
        let _ = match field.name() {
            "message" => write!(self.0, "{gap}{value:?}"),
            name => write!(self.0, "{gap}{name}={value:?}"),
        };
    }
}

/// The file layer's writer: each event's line goes to the log's thread.
struct ToFile;

impl<'a> fmt::MakeWriter<'a> for ToFile {
    type Writer = ToFile;
    fn make_writer(&'a self) -> ToFile {
        ToFile
    }
}

impl std::io::Write for ToFile {
    fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
        if let Some(s) = SINK.get() {
            s.send(buf);
        }
        Ok(buf.len())
    }
    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

