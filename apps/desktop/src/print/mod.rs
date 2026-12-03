//! Printing: core writes the print-ready PDF
//! (`reader_ops::print`) and the system's own print path and dialog take it from there; there is
//! no print dialog of our own. macOS: the print panel as a sheet on the window, with a small
//! accessory for our two options (`macos.rs`). Linux: the desktop portal's dialog (`portal.rs`).
//! File ▸ Save as PDF… writes the same job to a file.
//!
//! Nothing is written before a dialog opens: macOS
//! previews pages made on demand and, on Print, hands the spooler the original (an APFS clone)
//! when it prints right as it is, else our writer's pages; Linux writes the job the dialog asked
//! for into a pipe the portal reads. Everything slow runs on a worker; the UI thread only shows
//! the dialog. Failures show in a pill for a few seconds, their time draining along its foot, and go
//! to the log.

#[cfg(target_os = "macos")]
mod macos;
#[cfg(target_os = "linux")]
mod portal;
#[cfg(target_os = "linux")]
mod parent;
#[cfg(windows)]
mod windows;

use reader_i18n::t;
use crate::app::App;
use reader_ops::edit::EditDoc;
use reader_ops::print::{PrintOptions, PrintPermission};
use crate::chrome::Countdown;
use rune::{El, FileDialogOptions, Tx};
use rune_kit::Kit;
use std::cell::RefCell;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{Receiver, Sender, channel};
use rune::time::Instant;
use std::time::Duration;

/// How long a print error stays in the pill.
const ERROR_FOR: Duration = Duration::from_secs(6);

/// A job on its way to the system: the tab's document as shown (edits included).
pub struct Job {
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
    /// Each page's size as shown, points (the tab's layout).
    #[cfg_attr(not(target_os = "macos"), allow(dead_code))]
    pub sizes: std::sync::Arc<Vec<reader_core::Size>>,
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

/// Make what the OS is handed for `doc` printed with `o`.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn prepare(doc: &EditDoc, o: &PrintOptions) -> Result<Handoff, String> {
    let out = job_path()?;
    let r = reader_ops::print::print_document(doc, o, &out).map_err(|e| reader_log::chain(&e))?;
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
    /// The dialog closed (printed or cancelled).
    Done,
    /// No system print dialog here (Linux without a portal): offer Save as PDF.
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    NoDialog(Failure),
}

/// A print failure: the words the pill shows, and for the log every cause and the document's
/// path (never its contents).
pub struct Failure {
    pub shown: String,
    /// The error and its causes, on one line (`reader_log::chain`).
    pub cause: String,
    pub path: PathBuf,
}

impl Failure {
    pub fn new(shown: impl Into<String>, cause: impl Into<String>, path: &Path) -> Failure {
        Failure { shown: shown.into(), cause: cause.into(), path: path.to_path_buf() }
    }

    /// What the pill says.
    fn pill(&self) -> String {
        if self.cause.is_empty() { self.shown.clone() } else { format!("{}: {}", self.shown, self.cause) }
    }

    /// Cold path: the failure in the log, at error level.
    fn log(&self) {
        reader_log::error!("printing: {} ({}): {}", self.shown, self.path.display(), self.cause);
    }
}

/// Sends events to the app and wakes it.
#[derive(Clone)]
pub struct Events {
    tx: Sender<Event>,
    wake: Option<rune::Waker>,
}

impl Events {
    pub fn send(&self, e: Event) {
        let _ = self.tx.send(e);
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
    /// The window, for parenting the dialogs (`App::on_window`).
    static WINDOW: RefCell<Option<rune::WindowHandle>> = const { RefCell::new(None) };
}

/// Keep the window's handle for the dialogs as it opens.
pub fn attach(app: rune::App<App>) -> rune::App<App> {
    app.on_window(on_window)
}

/// `App::on_window`: keep the window's handle for the dialogs.
fn on_window(w: &rune::WindowHandle) {
    WINDOW.with(|c| *c.borrow_mut() = Some(w.clone()));
}

/// The app's printing state.
pub struct Printing {
    tx: Sender<Event>,
    rx: Receiver<Event>,
    /// A job is being prepared or its dialog is open (a second ⌘P waits for it).
    pub busy: bool,
    /// Shown since.
    pub preparing: Option<Instant>,
    pub error: Option<(String, Countdown)>,
}

impl Default for Printing {
    fn default() -> Self {
        let (tx, rx) = channel();
        Printing { tx, rx, busy: false, preparing: None, error: None }
    }
}

/// What the status pill says about printing a job, if anything.
pub fn pill(s: &App) -> Option<String> {
    // Only a job that takes a moment to write says so (a long document).
    s.print.preparing.filter(|t| t.elapsed() > Duration::from_millis(250)).map(|_| t::print_preparing().to_string())
}

/// A print failure said, in its pill for `ERROR_FOR`.
fn fail(s: &mut App, words: String, tx: &mut Tx) {
    s.print.error = Some((words, Countdown::new(ERROR_FOR, Instant::now())));
    tx.wake_after(ERROR_FOR);
}

/// The failure, in a status pill of its own that leaves on its own: its time draining along its
/// foot, held while the pointer is on it (DESIGN.md).
pub fn notice(s: &App, k: &Kit) -> Option<El> {
    let (words, time) = s.print.error.as_ref()?;
    // The note's 10 pt either side of its words, its corners 12.
    let w = rune::text::measure(words, &[], k.ty.small_medium, None).0.ceil() + 20.0;
    let pill = crate::chrome::note("print-error".into(), words, k).child(time.line("print-error-time", w, 12.0, k)).on_hover_change(|s: &mut App, over: bool, tx: &mut Tx| {
        if let Some((_, time)) = &mut s.print.error {
            time.hover(over, tx);
        }
    });
    Some(crate::chrome::lifted(pill, k))
}

/// The failure's time: gone once it's up, else a wake when it's due.
pub fn tick(s: &mut App, tx: &mut Tx) -> bool {
    let Some(until) = s.print.error.as_ref().and_then(|(_, t)| t.until) else { return false };
    let now = Instant::now();
    if now >= until {
        s.print.error = None;
        return true;
    }
    tx.wake_after(until - now);
    false
}

fn events(s: &App) -> Events {
    Events { tx: s.print.tx.clone(), wake: s.waker.clone() }
}

/// The active tab as printing sees it.
struct Source {
    /// The editor's document, when the tab has edits (else the file is opened on the worker).
    doc: Option<EditDoc>,
    path: PathBuf,
    title: String,
    current: usize,
    selected: Vec<usize>,
    sizes: std::sync::Arc<Vec<reader_core::Size>>,
}

fn source(s: &App) -> Option<Source> {
    let tab = s.tab()?;
    tab.doc.as_ref()?;
    let doc = tab.edit.editor.as_ref().map(|e| e.doc.clone());
    let selected = crate::edit::page_commands::for_dialog(s).unwrap_or_default();
    Some(Source { doc, path: tab.path.clone(), title: tab.title.clone(), current: tab.view.current_page(s.viewport), selected, sizes: tab.view.layout.sizes.clone() })
}

fn open_doc(doc: Option<EditDoc>, path: &Path) -> Result<EditDoc, String> {
    match doc {
        Some(d) => Ok(d),
        None => reader_ops::Bytes::open(path).and_then(|b| reader_ops::edit::open(std::sync::Arc::new(b), None, Some(path))).map_err(|e| reader_log::chain(&e)),
    }
}

fn refused() -> String {
    t::print_refused().into()
}

/// File ▸ Print… (⌘P).
pub fn open(s: &mut App, tx: &mut Tx) {
    if s.print.busy {
        return;
    }
    let Some(Source { doc, path, title, current, selected, sizes }) = source(s) else { return };
    trace("print asked");
    // A headless run says why first, on every system (one without a print path yet too).
    if let Some(why) = headless_refusal(rune::is_headless()) {
        trace(&format!("print skipped: {why}"));
        fail(s, why.into(), tx);
        return;
    }
    if system().is_none() {
        fail(s, t::print_unavailable().into(), tx);
        return;
    }
    s.print.busy = true;
    s.print.preparing = Some(Instant::now());
    s.print.error = None;
    let ev = events(s);
    let _ = std::thread::Builder::new().name("print-job".into()).spawn(move || {
        reader_core::memtag::set(reader_core::memtag::Tag::Edit);
        sweep();
        let t0 = Instant::now();
        // An unedited document is read from a snapshot of its file (macOS), so the job is the
        // file as it was at ⌘P whatever happens to it later.
        let snapshot = if doc.is_none() { Snapshot::take(&path) } else { None };
        let doc = match open_doc(doc, snapshot.as_ref().map_or(path.as_path(), |s| s.path())) {
            Ok(d) => d,
            Err(e) => return ev.send(Event::Failed(Failure::new(t::cant_print(&title), e, &path))),
        };
        let permission = reader_ops::print::permission(&doc);
        if permission == PrintPermission::Denied {
            return ev.send(Event::Failed(Failure::new(refused(), "", &path)));
        }
        trace(&format!("print document open in {:.1} ms (snapshot: {})", t0.elapsed().as_secs_f64() * 1000.0, snapshot.is_some()));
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
        ev.send(Event::Ready(Box::new(Job { doc, path, title, current, selected, permission, sizes, snapshot, rewrite })));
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
    while let Ok(e) = s.print.rx.try_recv() {
        changed = true;
        match e {
            Event::Ready(job) => {
                s.print.preparing = None;
                trace("print dialog opening");
                if let Some(sys) = system() {
                    let window = WINDOW.with(|w| w.borrow().clone());
                    sys.print(*job, window.as_ref(), events(s));
                }
            }
            Event::Failed(f) => {
                f.log();
                s.print.busy = false;
                s.print.preparing = None;
                fail(s, f.pill(), tx);
            }
            Event::Done => {
                #[cfg(target_os = "macos")]
                macos::release();
                s.print.busy = false;
                s.print.preparing = None;
            }
            Event::NoDialog(f) => {
                s.print.busy = false;
                s.print.preparing = None;
                f.log();
                fail(s, t::print_no_dialog().into(), tx);
                save_as_pdf(s, tx);
            }
        }
    }
    if s.print.preparing.is_some() {
        // The pill appears if writing takes a while.
        tx.wake_after(Duration::from_millis(260));
    }
    changed
}

/// File ▸ Save as PDF…: the print-ready PDF of every page (annotations flattened by their Print
/// flag, form values drawn, nothing interactive left) written to a file.
pub fn save_as_pdf(s: &mut App, tx: &mut Tx) {
    let Some(Source { doc, path, title, .. }) = source(s) else { return };
    let stem = path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| t::print_document().into());
    let options = FileDialogOptions { title: t::print_save_title().into(), file_name: Some(t::print_file_name(stem)), directory: path.parent().map(Path::to_path_buf), ..Default::default() }.filter("PDF", &["pdf"]);
    let ev = events(s);
    tx.save_file(options, move |s: &mut App, result, tx| {
        let Ok(Some(out)) = result else { return };
        if same_file(&out, &path) {
            fail(s, t::print_same_file().into(), tx);
            return;
        }
        let ev = ev.clone();
        let _ = std::thread::Builder::new().name("print-save".into()).spawn(move || {
            reader_core::memtag::set(reader_core::memtag::Tag::Edit);
            let r = open_doc(doc, &path).and_then(|d| {
                if reader_ops::print::permission(&d) == PrintPermission::Denied {
                    return Err(refused());
                }
                let o = PrintOptions::all(d.page_count());
                let tmp = out.with_extension("pdf.tmp");
                let r = reader_ops::print::print_document(&d, &o, &tmp).map_err(|e| reader_log::chain(&e)).and_then(|_| std::fs::rename(&tmp, &out).map_err(|e| reader_log::chain(&e)));
                if r.is_err() {
                    let _ = std::fs::remove_file(&tmp);
                }
                r
            });
            if let Err(e) = r {
                ev.send(Event::Failed(Failure::new(t::print_cant_save(&title), e, &path)));
            }
        });
    });
}

fn same_file(a: &Path, b: &Path) -> bool {
    match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    }
}

#[cfg(test)]
mod tests {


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
        let mut pdf = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(pdf.len());
            pdf.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = pdf.len();
        pdf.extend_from_slice(b"xref\n0 5\n0000000000 65535 f\r\n");
        for o in offs {
            pdf.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n").as_bytes());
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
