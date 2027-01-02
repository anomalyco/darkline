//! Printing: core writes the print-ready PDF
//! (`reader_ops::print`) and the system's own print path and dialog take it from there; we ask for
//! the job's orientation first. macOS: the print panel as a sheet on the window, with a small
//! accessory for our two options (`macos.rs`). Linux: the desktop portal's dialog (`portal.rs`).
//! File ▸ Export ▸ Print-ready PDF… writes the same job to a file.
//!
//! Nothing is written before a dialog opens: macOS
//! previews pages made on demand and, on Print, hands the spooler the original (an APFS clone)
//! when it prints right as it is, else our writer's pages; Linux writes the job the dialog asked
//! for into a pipe the portal reads. Everything slow runs on a worker; the UI thread only shows
//! the dialog. Failures show in an error pill that stays until it's closed or Save as PDF… is
//! picked (DESIGN.md: errors), the engine's words under Details, and go to the log.

mod orientation;
pub use orientation::{Layout, Orientation};

/// The orientation dialog belongs to the window that opened it (or to any live window once that
/// window has closed).
fn dialog_in_window(s: &App) -> bool {
    s.print.window.as_deref().is_none_or(|k| k == s.windows.current || !s.windows.contains(k))
}

pub fn dialog_open(s: &App) -> bool {
    dialog_in_window(s) && orientation::dialog_open(s)
}

pub fn dialog(s: &App, k: &Kit, layer: &mut Vec<El>) {
    if dialog_in_window(s) {
        orientation::dialog(s, k, layer);
    }
}

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod parent;
#[cfg(windows)]
mod windows;
#[cfg(any(windows, test))]
#[path = "windows/outcome.rs"]
mod windows_outcome;

use reader_i18n::t;
use crate::app::App;
use reader_ops::edit::EditDoc;
use reader_ops::print::batch::{BatchItem, BatchOptions, BatchOutcome, BatchSource};
use reader_ops::print::{PrintOptions, PrintPermission};
use rune::{El, FileDialogOptions, Tx, row, text};
use rune_kit::{Button, ButtonVariant, ControlSize, Kit};
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use rune::time::Instant;
use std::time::Duration;

/// A job on its way to the system: the tab's document as shown (edits included).
pub struct Job {
    pub layout: Layout,
    pub doc: EditDoc,
    /// The document's file (for the log when printing fails).
    pub path: PathBuf,
    pub title: String,
    /// The page the view is on (0-based): the dialogs' "current page" and macOS's "Selection".
    pub current: usize,
    /// Pages selected in the sidebar, when more than one is (macOS's "Selection").
    pub selected: Vec<usize>,
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub permission: PrintPermission,
    /// Exact displayed sizes in points, for checking the macOS pass-through.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub sizes: Vec<reader_core::Size>,
    /// The file as it was at ⌘P (macOS: an APFS clone), which `doc` reads.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub snapshot: Option<Snapshot>,
    /// Why the file can't print as it is (`reader_ops::print::needs_rewrite`), worked out on a
    /// worker while the dialog is up.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub rewrite: Option<std::thread::JoinHandle<Option<&'static str>>>,
}

/// A copy of the document's file made at ⌘P, so saving while the job spools can't change what
/// prints: an APFS clone (`clonefile`: no data copied, 8 ms for the Arm manual). Removed when
/// dropped.
pub struct Snapshot(PathBuf);

impl Snapshot {
    #[cfg(target_os = "macos")]
    fn take(of: &Path) -> Option<Snapshot> {
        use std::os::unix::ffi::OsStrExt;
        let to = job_path().ok()?;
        let c = |p: &Path| std::ffi::CString::new(p.as_os_str().as_bytes()).ok();
        let (a, b) = (c(of)?, c(&to)?);
        // SAFETY: two valid C paths; a clone needs both on one APFS volume, else it fails cleanly.
        (unsafe { libc::clonefile(a.as_ptr(), b.as_ptr(), 0) } == 0).then_some(Snapshot(to))
    }

    #[cfg(not(target_os = "macos"))]
    fn take(_: &Path) -> Option<Snapshot> {
        None
    }

    pub fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for Snapshot {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.0);
    }
}

/// What the OS's print path is handed for a job, decided at Print (`macos.rs`, `hand_off`). A
/// clone plus an incremental update (the research's third case) would slot in here.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum Handoff {
    /// The document's own file (its snapshot): all pages, nothing to change.
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    Original(PathBuf, Option<Snapshot>),
    /// A print-ready PDF in the temporary folder (`reader_ops::print::print_document`).
    Written(PathBuf),
}

#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
impl Handoff {
    /// The PDF to give the system.
    pub fn path(&self) -> &Path {
        match self {
            Handoff::Original(p, _) | Handoff::Written(p) => p,
        }
    }

    /// The job is spooled or cancelled: let go of what was made for it.
    pub fn done(self) {
        match self {
            Handoff::Original(_, snapshot) => drop(snapshot),
            Handoff::Written(p) => {
                let _ = std::fs::remove_file(p);
            }
        }
    }
}

fn print_error(e: reader_core::Error) -> String {
    if e.kind == reader_core::ErrorKind::IncompleteRender {
        return t::page_incomplete().into();
    }
    reader_log::chain(&e)
}

/// Make what the OS is handed for `doc` printed with `o`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn prepare(doc: &EditDoc, o: &PrintOptions) -> Result<Handoff, String> {
    let out = job_path()?;
    let r = reader_ops::print::print_document(doc, o, &out).map_err(print_error)?;
    let t = &r.timings;
    trace(&format!(
        "print job: {} pages, {} bytes in {:.1} ms (fields {:.1}, pages {:.1}, write {:.1}, images {:.1})",
        r.pages, r.bytes, t.total_ms, t.fields_ms, t.pages_ms, t.write_ms, t.images_ms
    ));
    Ok(Handoff::Written(out))
}

/// What a platform's print path tells the app.
pub enum Event {
    /// The job is open: show the dialog.
    Ready(Box<Job>),
    /// Something went wrong; the words to show.
    Failed(Failure),
    /// Saving to a file failed; independent of any print job in progress.
    SaveFailed(Failure),
    /// The dialog closed (printed or cancelled).
    Done,
    /// No system print dialog here (Linux without a portal): offer Save as PDF.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    NoDialog(Failure),
    /// A batch job's progress: done of total tabs prepared.
    BatchProgress { generation: u64, done: usize, total: usize },
    /// The batch job was cancelled before it reached the printer.
    BatchCancelled { generation: u64 },
    /// The batch job couldn't be prepared or had no printable tab.
    BatchFailed { generation: u64, failure: Failure },
    /// The combined batch job is ready for the system dialog; partial names the tabs left out.
    BatchReady { generation: u64, job: Box<Job>, partial: Option<Failure> },
}

/// A print failure: the words the pill shows, and for the log every cause and the document's
/// path (never its contents).
pub struct Failure {
    pub shown: String,
    /// The error and its causes, on one line (`reader_log::chain`): under the pill's Details.
    pub cause: String,
    pub path: PathBuf,
    /// What to do, when Save as PDF… isn't it (`about`).
    about: Option<String>,
    /// Save as PDF… would fail the same way (a document that doesn't allow printing).
    no_fix: bool,
}

impl Failure {
    pub fn new(shown: impl Into<String>, cause: impl Into<String>, path: &Path) -> Failure {
        Failure { shown: shown.into(), cause: cause.into(), path: path.to_path_buf(), about: None, no_fix: false }
    }

    fn about(self, about: impl Into<String>) -> Failure {
        Failure { about: Some(about.into()), ..self }
    }

    /// What the pill shows.
    fn error(self) -> Error {
        let about = self.about.or_else(|| (!self.no_fix).then(|| t::print_failed_about().to_string()));
        Error { title: self.shown, about, details: (!self.cause.is_empty()).then_some(self.cause), shown: false, fix: !self.no_fix }
    }

    /// Cold path: the failure in the log, at error level.
    fn log(&self) {
        reader_log::error!("printing: {} ({}): {}", self.shown, self.path.display(), self.cause);
    }
}

/// Sends events to the app and wakes it.
#[derive(Clone)]
pub struct Events {
    tx: Sender<(u64, Event)>,
    job_id: u64,
    wake: Option<rune::Waker>,
}

impl Events {
    pub fn send(&self, e: Event) {
        let _ = self.tx.send((self.job_id, e));
        if let Some(w) = &self.wake {
            w();
        }
    }
}

/// A platform's print path. Windows slots in here.
pub trait PrintPath {
    /// Show the system's print dialog for `job` on the window, from the UI thread, returning at
    /// once; what happens next goes to `events`.
    fn print(&self, job: Job, window: Option<&rune::WindowHandle>, events: Events);
}

#[cfg(target_os = "macos")]
fn system() -> Option<impl PrintPath> {
    Some(macos::Panel)
}

#[cfg(target_os = "linux")]
fn system() -> Option<impl PrintPath> {
    Some(portal::Portal)
}

#[cfg(windows)]
fn system() -> Option<impl PrintPath> {
    Some(windows::Dialog)
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
fn system() -> Option<Unsupported> {
    None
}

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
struct Unsupported;

#[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
impl PrintPath for Unsupported {
    fn print(&self, _: Job, _: Option<&rune::WindowHandle>, _: Events) {}
}

thread_local! {
    /// Each live window's handle, for parenting the dialogs (`App::on_window`). A short list:
    /// there are only a handful of windows.
    static WINDOWS: RefCell<Vec<(String, rune::WindowHandle)>> = const { RefCell::new(Vec::new()) };
}

/// Keep every window's handle for the dialogs as it opens.
pub fn attach(app: rune::App<App>) -> rune::App<App> {
    app.on_window(on_window).on_window_released(on_window_released)
}

/// The same hooks for a peer window opened later through a `SharedWindowSpec`.
#[cfg(not(target_arch = "wasm32"))]
pub fn attach_shared(spec: rune::SharedWindowSpec<App>) -> rune::SharedWindowSpec<App> {
    spec.on_window(on_window).on_window_released(on_window_released)
}

/// `App::on_window`: keep this window's handle for the dialogs.
fn on_window(w: &rune::WindowHandle) {
    WINDOWS.with(|c| {
        let mut windows = c.borrow_mut();
        let key = w.key();
        if let Some(slot) = windows.iter_mut().find(|(k, _)| k.as_str() == key) {
            slot.1 = w.clone();
        } else {
            windows.push((key.to_string(), w.clone()));
        }
    });
}

/// `App::on_window_released`: forget the closed window's handle.
fn on_window_released(w: &rune::WindowHandle) {
    WINDOWS.with(|c| c.borrow_mut().retain(|(k, _)| k.as_str() != w.key()));
}

/// The window to parent a dialog to: the window that started the print job, else the focused
/// window, else the current window, else any live handle.
fn current_window(s: &App) -> Option<rune::WindowHandle> {
    WINDOWS.with(|c| {
        let windows = c.borrow();
        let live = |key: &str| windows.iter().find(|(k, h)| k.as_str() == key && !h.is_closed()).map(|(_, h)| h.clone());
        s.print.window.as_deref().and_then(live)
            .or_else(|| live(&s.windows.focused))
            .or_else(|| live(&s.windows.current))
            .or_else(|| windows.iter().find(|(_, h)| !h.is_closed()).map(|(_, h)| h.clone()))
    })
}

/// A batch print job being prepared: its generation (to ignore stale events), how many tabs
/// were prepared, how many there are, and its cancel flag.
pub struct BatchProgress {
    pub generation: u64,
    pub done: usize,
    pub total: usize,
    pub cancel: Arc<AtomicBool>,
}

/// The app's printing state.
pub struct Printing {
    /// The window that opened the dialog or started the job.
    pub window: Option<String>,
    /// The tab that asked to print and the choice for this invocation only.
    pub choice: Option<(u64, Orientation)>,
    /// The orientation choice for File ▸ Print all tabs… while its dialog is open.
    pub batch_choice: Option<Orientation>,
    tx: Sender<(u64, Event)>,
    rx: Receiver<(u64, Event)>,
    /// A job is being prepared or its dialog is open (a second ⌘P waits for it).
    pub busy: bool,
    /// Shown since.
    pub preparing: Option<Instant>,
    pub error: Option<Error>,
    /// The batch job being prepared, while it is.
    pub batch: Option<BatchProgress>,
    /// The print job whose dialog is being prepared or shown: events tagged with another job are
    /// ignored.
    active_job: Option<u64>,
    /// Incremented for every job or batch run: events of an earlier run are ignored.
    next_gen: u64,
    /// The print dialog open is the combined batch job: closing it doesn't run the active tab's
    /// Did Print scripts, and no dialog doesn't offer Save as PDF for the active tab.
    pub batch_is_active_job: bool,
}

/// A print that failed, in its error pill until it's closed or Save as PDF… is picked.
pub struct Error {
    /// "Couldn't print …".
    title: String,
    /// What to do.
    about: Option<String>,
    /// The engine's words, under Details.
    details: Option<String>,
    shown: bool,
    /// Save as PDF… is the fix.
    fix: bool,
}

impl Default for Printing {
    fn default() -> Self {
        let (tx, rx) = channel();
        Printing { window: None, tx, rx, choice: None, batch_choice: None, busy: false, preparing: None, error: None, batch: None, active_job: None, next_gen: 0, batch_is_active_job: false }
    }
}

/// What the status pill says about printing a job, if anything.
pub fn pill(s: &App) -> Option<String> {
    // The batch's own progress pill replaces the status note while it prepares.
    if s.print.batch.is_some() {
        return None;
    }
    // Only a job that takes a moment to write says so (a long document).
    s.print.preparing.filter(|t| t.elapsed() > Duration::from_millis(250)).map(|_| t::print_preparing().to_string())
}

/// A print failure said, in its error pill.
fn fail(s: &mut App, f: Failure) {
    s.print.error = Some(f.error());
}

/// The failure, in an error pill that stays (DESIGN.md: errors): "Couldn't print …", what to do,
/// Save as PDF… as its fix, the engine's words under Details, and Close.
pub fn notice(s: &App, k: &Kit) -> Option<El> {
    if let Some(b) = &s.print.batch {
        let c = &k.c;
        let p = row()
            .key("print-batch-progress")
            .role("status")
            .min_h(28.0)
            .pl(12.0)
            .pr(4.0)
            .gap(6.0)
            .radius(14.0)
            .center_y()
            .shrink()
            .fill(c.bg_base)
            .child(
                text(t::print_all_tabs_preparing(b.done.max(1).min(b.total), b.total))
                    .font(k.ty.small_medium)
                    .color(c.text_muted)
                    .wrap()
                    .shrink()
                    .min_w(0.0)
                    .py(5.0),
            )
            .child(
                Button::new(t::cancel())
                    .variant(ButtonVariant::Ghost)
                    .control_size(ControlSize::Small)
                    .on_press(cancel_batch)
                    .build(crate::chrome::capsule_kit(k.dark))
                    .key("print-batch-cancel"),
            );
        return Some(row().w_full().px(16.0).justify_center().child(k.elevate(p, &k.elevation.floating)));
    }
    let e = s.print.error.as_ref()?;
    let fix = e.fix.then(|| {
        crate::chrome::fix("print-error-fix", t::save_as_pdf(), |s: &mut App, tx: &mut Tx| {
            s.print.error = None;
            save_as_pdf(s, tx);
        }, k)
    });
    let details = e.details.clone().map(|why| crate::chrome::Details {
        why,
        shown: e.shown,
        toggle: |s: &mut App| {
            if let Some(e) = &mut s.print.error {
                e.shown = !e.shown;
            }
        },
    });
    Some(crate::chrome::error_pill(crate::chrome::Failed { key: "print-error", title: e.title.clone(), about: e.about.clone(), fix, details, close: |s: &mut App| s.print.error = None }, k))
}

fn events(s: &App, job_id: u64) -> Events {
    Events { tx: s.print.tx.clone(), job_id, wake: s.waker.clone() }
}

/// The active tab as printing sees it.
struct Source {
    /// The editor's document, when the tab has edits (else the file is opened on the worker).
    doc: Option<EditDoc>,
    path: PathBuf,
    title: String,
    current: usize,
    selected: Vec<usize>,
    displayed: reader_core::Document,
}

fn source(s: &App) -> Option<Source> {
    let tab = s.tab()?;
    let displayed = tab.doc.clone()?;
    let doc = tab.edit.editor.as_ref().map(|e| e.doc.clone());
    let selected = crate::edit::page_commands::for_dialog(s).unwrap_or_default();
    Some(Source { doc, path: tab.path.clone(), title: tab.title.clone(), current: tab.view.current_page(s.viewport), selected, displayed })
}

fn open_doc(doc: Option<EditDoc>, displayed: Option<&reader_core::Document>, path: &Path, password: Option<&str>) -> Result<EditDoc, String> {
    if let Some(d) = doc {
        return Ok(d);
    }
    // A read-only format that converts prints from its rendered PDF.
    if let Some(shown) = displayed.filter(|d| !d.is_pdf() && d.capabilities().can_convert_to_pdf()) {
        return reader_ops::convert::to_edit_doc(shown, &reader_ops::convert::ConvertOptions::for_print(None), &reader_core::CancelToken::new())
            .map(|(d, _)| d)
            .map_err(|e| reader_log::chain(&e));
    }
    let _scope = crate::files::acquire_scope(path);
    reader_ops::Bytes::open(path)
        .and_then(|b| reader_ops::edit::open(Arc::new(b), password, Some(path)))
        .map_err(|e| reader_log::chain(&e))
}

/// A document that doesn't allow printing, named `title`: Save as PDF… is refused too.
fn refused(title: &str, path: &Path) -> Failure {
    Failure { no_fix: true, ..Failure::new(t::cant_print(title), "", path).about(t::print_refused()) }
}

/// File ▸ Print… (⌘P).
pub fn open(s: &mut App, _tx: &mut Tx) {
    if !s.print.busy && !dialog_open(s)
        && let Some(tab_id) = s.tab().filter(|tab| tab.doc.is_some()).map(|tab| tab.id)
    {
        s.print.window = Some(s.windows.current.clone());
        s.print.batch_choice = None;
        s.print.choice = Some((tab_id, Orientation::configured()));
    }
}

/// File ▸ Print all tabs…: ask the orientation for every open PDF tab.
pub fn open_all(s: &mut App, _tx: &mut Tx) {
    if !s.print.busy && !dialog_open(s) && has_printable_tabs(s) {
        s.print.window = Some(s.windows.current.clone());
        s.print.choice = None;
        s.print.batch_choice = Some(Orientation::configured());
    }
}

/// Whether any non-start tab has a loaded document to print.
pub fn has_printable_tabs(s: &App) -> bool {
    s.tabs.iter().any(|t| !t.start && t.doc.is_some())
}

/// How many non-start tabs the batch dialog counts.
pub fn printable_tab_count(s: &App) -> usize {
    s.tabs.iter().filter(|t| !t.start).count()
}

/// Every non-start tab, in tab order, with its edits or file (never mutating the app).
pub fn collect_batch_items(s: &App) -> Vec<BatchItem> {
    s.tabs
        .iter()
        .filter(|tab| !tab.start)
        .map(|tab| {
            let source = if tab.doc.is_none() {
                BatchSource::Unavailable(tab.error.clone().unwrap_or_else(|| t::print_all_tabs_not_open().to_string()))
            } else if let Some(ed) = &tab.edit.editor {
                BatchSource::Doc(ed.doc.clone())
            } else if let Some(shown) = tab.doc.as_ref().filter(|d| !d.is_pdf() && d.capabilities().can_convert_to_pdf()) {
                BatchSource::Convert(shown.clone())
            } else {
                BatchSource::File { path: tab.path.clone(), password: crate::edit::document::password(&tab.path) }
            };
            BatchItem { id: tab.id, title: tab.title.clone(), source }
        })
        .collect()
}

/// Stop preparing the batch job: its worker notices and doesn't reach the printer.
pub fn cancel_batch(s: &mut App) {
    if let Some(b) = s.print.batch.take() {
        b.cancel.store(true, Ordering::Relaxed);
        s.print.busy = false;
        s.print.preparing = None;
        s.print.batch_is_active_job = false;
        s.print.active_job = None;
    }
}

fn start(s: &mut App) {
    let Some((tab, mode)) = s.print.choice.take() else { return };
    if s.tab().is_none_or(|t| t.id != tab) {
        return;
    }
    s.print.window = Some(s.windows.current.clone());
    // What's being typed goes into the job, then the document's Will Print scripts (their change
    // too); the job is written without scripts (`reader_ops::print`), and Did Print runs once the
    // dialog closes.
    crate::edit::commit_typing(s);
    crate::js::will_print(s);
    let Some(Source { doc, path, title, current, selected, displayed }) = source(s) else { return };
    trace("print asked");
    // A headless run says why first, on every system (one without a print path yet too).
    if let Some(why) = headless_refusal(rune::is_headless()) {
        trace(&format!("print skipped: {why}"));
        fail(s, Failure::new(t::cant_print(&title), "", &path).about(why));
        return;
    }
    if system().is_none() {
        fail(s, Failure::new(t::cant_print(&title), "", &path).about(t::print_unavailable()));
        return;
    }
    s.print.next_gen += 1;
    let job_id = s.print.next_gen;
    s.print.active_job = Some(job_id);
    s.print.busy = true;
    s.print.preparing = Some(Instant::now());
    s.print.error = None;
    let ev = events(s, job_id);
    let src_scope = crate::files::acquire_scope(&path);
    let _ = std::thread::Builder::new().name("print-job".into()).spawn(move || {
        let _src_scope = src_scope;
        reader_core::memtag::set(reader_core::memtag::Tag::Edit);
        sweep();
        let t0 = Instant::now();
        // An unedited document is read from a snapshot of its file (macOS), so the job is the
        // file as it was at ⌘P whatever happens to it later. A converted one has no file to clone.
        let converting = doc.is_none() && !displayed.is_pdf() && displayed.capabilities().can_convert_to_pdf();
        let snapshot = if doc.is_none() && !converting { Snapshot::take(&path) } else { None };
        let password = crate::edit::document::password(&path);
        let doc = match open_doc(doc, Some(&displayed), snapshot.as_ref().map_or(path.as_path(), |s| s.path()), password.as_deref()) {
            Ok(d) => d,
            Err(e) => return ev.send(Event::Failed(Failure::new(t::cant_print(&title), e, &path))),
        };
        let permission = reader_ops::print::permission(&doc);
        if permission == PrintPermission::Denied {
            return ev.send(Event::Failed(refused(&title, &path)));
        }
        trace(&format!("print document open in {:.1} ms (snapshot: {})", t0.elapsed().as_secs_f64() * 1000.0, snapshot.is_some()));
        let check = doc.clone();
        let rewrite = std::thread::Builder::new()
            .name("print-check".into())
            .spawn(move || {
                // A converted document must never be handed off as its own file: the source isn't a PDF.
                if converting {
                    return Some("converted");
                }
                let t = Instant::now();
                let r = reader_ops::print::needs_rewrite(&check);
                trace(&format!("print check: {} in {:.1} ms", r.unwrap_or("prints as it is"), t.elapsed().as_secs_f64() * 1000.0));
                r
            })
            .ok();
        // The view may still have provisional sizes (every page like the first).
        // Resolve them here on the worker, including edits, before choosing paper.
        let sizes = if converting {
            (0..doc.page_count())
                .filter_map(|p| doc.page(p).ok())
                .map(|r| {
                    let (w, h) = reader_ops::edit::PageGeom::of(&doc, r).size();
                    reader_core::Size { w: w as f32, h: h as f32 }
                })
                .collect()
        } else {
            displayed.page_sizes()
        };
        let layout = mode.layout(&sizes, &selected);
        ev.send(Event::Ready(Box::new(Job { layout, doc, path, title, current, selected, permission, sizes, snapshot, rewrite })));
    });
}

/// File ▸ Print all tabs… ▸ Continue: prepare every non-start tab as one print-ready PDF.
pub(super) fn start_all(s: &mut App) {
    let Some(mode) = s.print.batch_choice.take() else { return };
    s.print.window = Some(s.windows.current.clone());
    crate::edit::commit_typing(s);
    let items = collect_batch_items(s);
    if items.is_empty() || !has_printable_tabs(s) {
        return;
    }
    let total = items.len();
    if let Some(why) = headless_refusal(rune::is_headless()) {
        trace(&format!("print skipped: {why}"));
        fail(s, Failure { no_fix: true, ..Failure::new(t::print_all_tabs_failed(), "", Path::new("")).about(why) });
        return;
    }
    if system().is_none() {
        fail(s, Failure { no_fix: true, ..Failure::new(t::print_all_tabs_failed(), "", Path::new("")).about(t::print_unavailable()) });
        return;
    }
    s.print.next_gen += 1;
    let generation = s.print.next_gen;
    let cancel = Arc::new(AtomicBool::new(false));
    s.print.busy = true;
    s.print.preparing = Some(Instant::now());
    s.print.error = None;
    s.print.batch = Some(BatchProgress { generation, done: 0, total, cancel: cancel.clone() });
    s.print.batch_is_active_job = true;
    s.print.active_job = Some(generation);
    let ev = events(s, generation);
    let item_scopes: Vec<_> = items
        .iter()
        .filter_map(|item| match &item.source {
            reader_ops::print::batch::BatchSource::File { path, .. } => Some(crate::files::acquire_scope(path)),
            _ => None,
        })
        .collect();
    let _ = std::thread::Builder::new().name("print-batch".into()).spawn(move || {
        let _item_scopes = item_scopes;
        reader_core::memtag::set(reader_core::memtag::Tag::Edit);
        sweep();
        let out = match job_path() {
            Ok(p) => p,
            Err(e) => {
                return ev.send(Event::BatchFailed {
                    generation,
                    failure: Failure { no_fix: true, ..Failure::new(t::print_all_tabs_failed(), e, Path::new("")) },
                });
            }
        };
        let scratch_dir = job_dir();
        let opts = BatchOptions { markups: true, as_image: None, scratch_dir };
        let res = reader_ops::print::batch::prepare_batch(items, &opts, &out, &cancel, |done, total, _title| {
            ev.send(Event::BatchProgress { generation, done, total });
        });
        let res = match res {
            Ok(res) => res,
            Err(e) => {
                let _ = std::fs::remove_file(&out);
                return ev.send(Event::BatchFailed {
                    generation,
                    failure: Failure { no_fix: true, ..Failure::new(t::print_all_tabs_failed(), reader_log::chain(&e), Path::new("")) },
                });
            }
        };
        if res.cancelled {
            let _ = std::fs::remove_file(&out);
            ev.send(Event::BatchCancelled { generation });
            return;
        }
        let failed_details = res
            .outcomes
            .iter()
            .filter_map(|o| match o {
                BatchOutcome::Failed { title, reason, .. } => Some(format!("{title}: {reason}")),
                _ => None,
            })
            .collect::<Vec<_>>()
            .join("\n");
        let Some(combined) = res.output else {
            ev.send(Event::BatchFailed {
                generation,
                failure: Failure { no_fix: true, ..Failure::new(t::print_all_tabs_failed(), failed_details, Path::new("")) },
            });
            return;
        };
        let opened = reader_ops::Bytes::open(&combined)
            .and_then(|b| reader_ops::edit::open(Arc::new(b), None, Some(&combined)))
            .map_err(|e| reader_log::chain(&e))
            .and_then(|doc| reader_core::Document::open(&combined).map(|d| (doc, d.page_sizes())).map_err(|e| reader_log::chain(&e)));
        let (doc, sizes) = match opened {
            Ok(v) => v,
            Err(e) => {
                let _ = std::fs::remove_file(&combined);
                return ev.send(Event::BatchFailed {
                    generation,
                    failure: Failure { no_fix: true, ..Failure::new(t::print_all_tabs_failed(), e, Path::new("")) },
                });
            }
        };
        let check = doc.clone();
        let rewrite = std::thread::Builder::new()
            .name("print-check".into())
            .spawn(move || {
                let t = Instant::now();
                let r = reader_ops::print::needs_rewrite(&check);
                trace(&format!("print check: {} in {:.1} ms", r.unwrap_or("prints as it is"), t.elapsed().as_secs_f64() * 1000.0));
                r
            })
            .ok();
        let job_title = t::print_all_tabs_job_title(res.included);
        let layout = mode.layout(&sizes, &[]);
        let partial = (res.failed > 0).then(|| Failure {
            no_fix: true,
            ..Failure::new(t::print_all_tabs_partial(res.included, total, res.failed), failed_details, Path::new("")).about(t::print_all_tabs_partial_about())
        });
        ev.send(Event::BatchReady {
            generation,
            job: Box::new(Job {
                layout,
                doc,
                path: combined.clone(),
                title: job_title,
                current: 0,
                selected: Vec::new(),
                permission: PrintPermission::Allowed,
                sizes,
                snapshot: Some(Snapshot(combined)),
                rewrite,
            }),
            partial,
        });
    });
}

/// Why a headless run (`--snap`, scripts) doesn't print, when it is one: nobody can answer the
/// system's dialog, which would wait for a reply that never comes (macOS's panel: some 1,000 s,
/// then "printed: false"; Linux's portal would ask on the desktop), so a headless run never
/// starts it. A real window always gets the dialog.
fn headless_refusal(headless: bool) -> Option<&'static str> {
    headless.then_some("A headless run doesn't print: there's no print dialog to answer")
}

/// Remove job files a run that ended before cleaning up left behind (a crash, a kill).
fn sweep() {
    let Ok(dir) = std::fs::read_dir(job_dir()) else { return };
    for e in dir.flatten() {
        let name = e.file_name();
        let pid: Option<u32> = name.to_str().and_then(|n| n.split('-').next()).and_then(|p| p.parse().ok());
        if !pid.is_some_and(|p| p == std::process::id() || crate::recovery::alive(p)) {
            let _ = std::fs::remove_file(e.path());
        }
    }
}

/// Where jobs are spooled: a folder of this user's own (a job can be a decrypted copy of an
/// encrypted document), in the app's cache, or the temporary folder when there's none.
fn job_dir() -> PathBuf {
    match crate::app::app_dirs() {
        Some(d) => d.cache().join("print"),
        #[cfg(unix)]
        // SAFETY: geteuid can't fail.
        None => std::env::temp_dir().join(format!("{}-print-{}", crate::brand::BUNDLE_ID, unsafe { libc::geteuid() })),
        #[cfg(not(unix))]
        None => std::env::temp_dir().join(format!("{}-print", crate::brand::BUNDLE_ID)),
    }
}

/// Where a job's print-ready PDF goes (removed after printing): a random name in `job_dir`,
/// made this user's only first (0700, its own, or refused: (security audit) H-6).
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn job_path() -> Result<PathBuf, String> {
    let dir = job_dir();
    reader_core::private::dir(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let token = reader_core::private::token().map_err(|e| e.to_string())?;
    Ok(dir.join(format!("{}-{token}.pdf", std::process::id())))
}

fn trace(what: &str) {
    if std::env::var_os(crate::brand::env_var("TRACE")).is_some() {
        eprintln!("trace: {:>7.1} ms {what}", crate::app::process_ms());
    }
}

/// From the app's poll: show a dialog whose job is ready, take failures. True when something changed.
pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let mut changed = false;
    while let Ok((job_id, e)) = s.print.rx.try_recv() {
        changed = true;
        match e {
            Event::Ready(job) => {
                if s.print.active_job != Some(job_id) {
                    drop(job);
                    continue;
                }
                s.print.preparing = None;
                trace("print dialog opening");
                if let Some(sys) = system() {
                    let window = current_window(s);
                    sys.print(*job, window.as_ref(), events(s, job_id));
                }
            }
            Event::SaveFailed(f) => {
                f.log();
                fail(s, f);
            }
            Event::Failed(mut f) => {
                f.log();
                if s.print.active_job == Some(job_id) {
                    if s.print.batch_is_active_job {
                        f.no_fix = true;
                    }
                    s.print.active_job = None;
                    s.print.busy = false;
                    s.print.preparing = None;
                    s.print.batch_is_active_job = false;
                    fail(s, f);
                } else if !s.print.busy {
                    fail(s, f);
                }
            }
            Event::Done => {
                if s.print.active_job != Some(job_id) {
                    continue;
                }
                #[cfg(target_os = "macos")]
                macos::release();
                s.print.active_job = None;
                s.print.busy = false;
                s.print.preparing = None;
                if !s.print.batch_is_active_job {
                    crate::js::printed(s);
                }
                s.print.batch_is_active_job = false;
            }
            Event::NoDialog(mut f) => {
                if s.print.active_job != Some(job_id) {
                    continue;
                }
                let was_batch = std::mem::take(&mut s.print.batch_is_active_job);
                s.print.active_job = None;
                s.print.busy = false;
                s.print.preparing = None;
                f.log();
                if was_batch {
                    f.no_fix = true;
                    fail(s, f);
                } else {
                    fail(s, f.about(t::print_no_dialog()));
                    save_as_pdf(s, tx);
                }
            }
            Event::BatchProgress { generation, done, total } => {
                if let Some(b) = s.print.batch.as_mut().filter(|b| b.generation == generation) {
                    b.done = done;
                    b.total = total;
                }
            }
            Event::BatchCancelled { generation } => {
                if s.print.batch.as_ref().is_some_and(|b| b.generation == generation) {
                    s.print.batch = None;
                    s.print.busy = false;
                    s.print.preparing = None;
                    s.print.batch_is_active_job = false;
                    s.print.active_job = None;
                }
            }
            Event::BatchFailed { generation, failure } => {
                if s.print.batch.as_ref().is_some_and(|b| b.generation == generation) {
                    s.print.batch = None;
                    s.print.busy = false;
                    s.print.preparing = None;
                    s.print.batch_is_active_job = false;
                    s.print.active_job = None;
                    failure.log();
                    fail(s, failure);
                }
            }
            Event::BatchReady { generation, job, partial } => {
                if s.print.batch.as_ref().is_none_or(|b| b.generation != generation) {
                    drop(job);
                    continue;
                }
                s.print.batch = None;
                s.print.preparing = None;
                if let Some(p) = partial {
                    p.log();
                    fail(s, p);
                }
                if let Some(sys) = system() {
                    let window = current_window(s);
                    sys.print(*job, window.as_ref(), events(s, generation));
                }
            }
        }
    }
    if s.print.preparing.is_some() {
        // The pill appears if writing takes a while.
        tx.wake_after(Duration::from_millis(260));
    }
    changed
}

/// File ▸ Export ▸ Print-ready PDF…: the print-ready PDF of every page (annotations flattened by their Print
/// flag, form values drawn, nothing interactive left) written to a file.
pub fn save_as_pdf(s: &mut App, tx: &mut Tx) {
    s.print.window = Some(s.windows.current.clone());
    crate::edit::commit_typing(s);
    let Some(Source { doc, path, title, displayed, .. }) = source(s) else { return };
    let stem = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| t::print_document().into());
    let options = FileDialogOptions { title: t::print_save_title().into(), file_name: Some(t::print_file_name(stem)), directory: path.parent().map(Path::to_path_buf), ..Default::default() }.filter("PDF", &["pdf"]);
    let ev = events(s, 0);
    let src_scope = crate::files::acquire_scope(&path);
    crate::files::ask_save(tx, options, move |s: &mut App, out, _tx| {
        if crate::files::same_file(&out, &path) {
            fail(s, Failure::new(t::print_cant_save(&title), "", &path).about(t::print_same_file()));
            return;
        }
        let ev = ev.clone();
        let _ = std::thread::Builder::new().name("print-save".into()).spawn(move || {
            let _src_scope = src_scope;
            reader_core::memtag::set(reader_core::memtag::Tag::Edit);
            let password = crate::edit::document::password(&path);
            let r = open_doc(doc, Some(&displayed), &path, password.as_deref()).map_err(|e| Failure::new(t::print_cant_save(&title), e, &path)).and_then(|d| {
                if reader_ops::print::permission(&d) == PrintPermission::Denied {
                    return Err(Failure { no_fix: true, ..Failure::new(t::print_cant_save(&title), "", &path).about(t::print_refused()) });
                }
                let o = PrintOptions::all(d.page_count());
                // Made new beside the target, this user's only, and renamed over it: a fixed name
                // could be planted ahead, and a rename loses the target's permissions.
                let _scope = crate::files::acquire_scope(&out);
                let tmp = match reader_ops::pdf::durable::create_beside(&out, "print") {
                    Ok((tmp, _)) => tmp,
                    Err(e) => return Err(Failure::new(t::print_cant_save(&title), reader_log::chain(&e), &path)),
                };
                let r = reader_ops::print::print_document(&d, &o, &tmp).map_err(print_error).and_then(|_| reader_ops::pdf::durable::replace(&tmp, &out).map_err(|e| reader_log::chain(&e)));
                if r.is_err() {
                    reader_ops::pdf::durable::remove_temp(&tmp);
                } else {
                    crate::files::remember_scope(&out);
                }
                r.map_err(|e| Failure::new(t::print_cant_save(&title), e, &path))
            });
            if let Err(f) = r {
                ev.send(Event::SaveFailed(f));
            }
        });
    });
}

#[cfg(test)]
mod tests {
    fn pdf(objs: &[&str]) -> Vec<u8> {
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
        for o in offs {
            pdf.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        pdf
    }

    mod orientation;
    mod batch;
    mod windows_modern;

    /// H-6 (security audit): print jobs (a decrypted copy of an encrypted document,
    /// say) are spooled in a folder that is this user's only, never a shared one.
    #[cfg(unix)]
    fn print_jobs_are_spooled_where_only_this_user_can_reach() {
        use std::os::unix::fs::{MetadataExt, PermissionsExt};
        let job = super::job_path().unwrap();
        let dir = job.parent().unwrap();
        let m = std::fs::symlink_metadata(dir).unwrap();
        assert!(m.is_dir());
        // SAFETY: geteuid can't fail.
        assert_eq!(m.uid(), unsafe { libc::geteuid() });
        assert_eq!(m.permissions().mode() & 0o777, 0o700, "{} is reachable by others", dir.display());
    }

    /// H-6: a print job is never written through a symlink planted at a name it could take.
    #[cfg(unix)]
    fn a_print_job_is_never_written_through_a_planted_symlink() {
        let dir = super::job_path().unwrap().parent().unwrap().to_path_buf();
        let scratch = std::env::temp_dir().join(format!("reader-print-victim-{}", std::process::id()));
        std::fs::create_dir_all(&scratch).unwrap();
        let victim = scratch.join("victim");
        std::fs::write(&victim, b"the victim's file").unwrap();
        let pid = std::process::id();
        let planted: Vec<_> = (0..500).map(|n| dir.join(format!("{pid}-{n}.pdf"))).filter(|p| std::os::unix::fs::symlink(&victim, p).is_ok()).collect();
        let objs = ["<< /Type /Catalog /Pages 2 0 R >>", "<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 200 200] >>", "<< /Type /Page /Parent 2 0 R /Contents 4 0 R >>", "<< /Length 13 >>\nstream\n(secret text)\nendstream"];
        let pdf = pdf(&objs);
        let doc = reader_ops::edit::open(std::sync::Arc::new(reader_ops::Bytes::Owned(pdf)), None, None).unwrap();
        let r = super::prepare(&doc, &reader_ops::print::PrintOptions::all(1));
        let followed = std::fs::read(&victim).unwrap() != b"the victim's file";
        for p in planted {
            let _ = std::fs::remove_file(p);
        }
        if let Ok(super::Handoff::Written(p)) = &r {
            let _ = std::fs::remove_file(p);
        }
        let _ = std::fs::remove_dir_all(&scratch);
        assert!(!followed, "the print job was written through a planted symlink");
        assert!(r.is_ok(), "{:?}", r.err());
    }

    /// H-6 (security audit): print jobs are spooled in a folder that is this user's only, and never written through a planted symlink.
    #[cfg(unix)]
    #[test]
    fn print_jobs_are_private() {
        let cases: &[(&str, fn())] = &[
            ("print_jobs_are_spooled_where_only_this_user_can_reach", print_jobs_are_spooled_where_only_this_user_can_reach),
            ("a_print_job_is_never_written_through_a_planted_symlink", a_print_job_is_never_written_through_a_planted_symlink),
        ];
        for (name, case) in cases {
            eprintln!("case: {name}");
            case();
        }
    }
}
