//! Reduce File Size on the phones' editing session (reader_edit_reduce, the shared `reduce`), run
//! as the apps run it: off the main thread while the session goes on (notes added, a page taken
//! out, the file saved), up to three calls at once. A copy is saved beside the file, put in its
//! place (Replace: the file replaced and the session started again from it), or dropped (the
//! dialog cancelled, or a pick overtaken by the next); the file is encrypted on odd seeds. Each copy
//! must be the document as edited when it was made (its unsaved edits with it), open with the
//! file's password only and keep its permissions, and say truly whether it's smaller; the session,
//! the file on disk and the folder are checked after every step.
//!
//! A copy can also be asked to stop (reader_edit_reduce's cancel flag), from a call beside it in
//! the same step: it is cancelled only when its flag was pulled, and then it leaves nothing behind
//! and the file keeps what it had.
//!
//! A copy can be asked to fit a size instead of a level (reader_edit_reduce_to_target): one with
//! room for the lossless rewrite, ones a rung fits (the file encrypted or not, with notes added),
//! and one nothing fits. It must say truly whether it fits, name a rung of the shared ladder (or
//! none: the lossless rewrite, no image replaced), and leave nothing of the copies it tried.

use reader::{READER_MARKUP_NOTE, ReaderCancel, ReaderDocument, ReaderEdit, ReaderMarkupStyle, ReaderPageAnnot, ReaderReduceReport, ReaderReduceTargetReport, ReaderSaveReport, ReaderStatus};
use reader_ops::Bytes;
use reader_ops::edit::{self, EncryptOptions, SaveMode, SaveOptions};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

use crate::common;

/// Planted in this host, not in the core: the copy is made from the file as saved, as an app
/// reducing the file it has open would, so unsaved edits are left out. Proves the checks can fail.
const BUG: &str = "reduce-from-file";
const HOST: &str = "phone";
const WIDTHS: [u32; 3] = [200, 300, 400];
const PASSWORD: &str = "pw";
/// The encrypted file's permissions (/P): printing only.
const PRINT_ONLY: i64 = -3900;
/// Cancel flags a step shares, so a call can stop a copy another call of the step is making.
const TOKENS: usize = 2;
const STYLE: ReaderMarkupStyle = ReaderMarkupStyle { color: [0.9, 0.1, 0.1], opacity: 1.0, width: 2.0 };
/// Sizes a copy is asked to fit, in bytes. The fixture's lossless rewrite is about 136 KB, its
/// rungs 1.2-1.9 KB (0.6 KB more encrypted): room for Lossless; for the finest rung; for a middle
/// one, or only the last encrypted, or only 1% short of the aim; for nothing.
const TARGETS: [u64; 4] = [100_000_000, 4_000, 1_700, 500];

/// How a copy is asked for: at a level (READER_REDUCE_*), or to fit a size in bytes.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum How {
    Level(u32),
    Target(u64),
}

/// What happens to a copy once it's made.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum Then {
    /// Saved beside the file.
    Copy,
    /// Put in the file's place when it's smaller, the session started again from it.
    Replace,
    /// Dropped: the dialog cancelled, or the level picked again before it was done.
    Drop,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    Note { page: usize },
    Delete { page: usize },
    Save,
    /// `token`: the cancel flag it runs under, or none (never cancelled).
    Reduce { how: How, then: Then, token: Option<usize> },
    /// Pull a cancel flag, stopping a copy made under it.
    Cancel { token: usize },
}

/// Notes on each page.
type Pages = Vec<usize>;

/// reader_edit_reduce's report, or reader_edit_reduce_to_target's.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Report {
    pub before: u64,
    pub after: u64,
    pub smaller: bool,
    pub images: u32,
    pub target: Option<Fit>,
}

/// What reader_edit_reduce_to_target says besides: the size asked for, whether the copy fits it,
/// the resolution and quality chosen (0 and 0: the lossless rewrite).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct Fit {
    pub target_bytes: u64,
    pub met: bool,
    pub dpi: f32,
    pub quality: u32,
}

/// A copy as a reader gets it: its size, its pages' notes (read with the file's password),
/// whether it opens without one, its permissions, and the lowest drawn DPI of its images.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Made {
    pub size: u64,
    pub pages: Result<Pages, String>,
    pub opens_without_password: bool,
    pub permissions: Option<i64>,
    pub min_drawn_dpi: Option<f32>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Reply {
    Done,
    Failed(String),
    /// Stopped by its flag; `left` when something was still at its path.
    Cancelled { left: bool },
    Copied { report: Report, made: Made },
    Dropped { report: Report, left: bool },
    Replaced { report: Report, replaced: bool },
}

/// The phone as it shows: the session's notes, the file's (read again from disk), whether the
/// file needs the password, what else is in its folder.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    pub session: Pages,
    pub file: Result<Pages, String>,
    pub file_needs_password: bool,
    pub stray: Vec<String>,
}

struct Handles {
    doc: *mut ReaderDocument,
    edit: *mut ReaderEdit,
}

pub struct Phone {
    /// Calls share the session (the interface locks it); Replace, which ends it and begins
    /// another, has it alone.
    h: RwLock<Handles>,
    /// This step's cancel flags, fresh each step.
    tokens: Mutex<Vec<*mut ReaderCancel>>,
    dir: PathBuf,
    home: PathBuf,
    password: Option<String>,
    bug: bool,
    calls: AtomicUsize,
}

// SAFETY: the interface's session and document may be used from several threads at once (it locks
// the session; reader_edit_reduce says so); the handles are swapped only under the write lock.
unsafe impl Send for Phone {}
unsafe impl Sync for Phone {}

fn cstr(s: &str) -> Result<CString, Failure> {
    CString::new(s).map_err(|e| Failure::assert("c-string", e.to_string()))
}

fn status(name: &str, s: ReaderStatus) -> Result<(), Failure> {
    if s == ReaderStatus::Ok {
        return Ok(());
    }
    // SAFETY: the interface's own message, NUL-terminated.
    let msg = unsafe { CStr::from_ptr(reader::reader_last_error()) }.to_string_lossy().into_owned();
    Err(Failure::assert(name, format!("{s:?}: {msg}")))
}

fn open_path(path: &Path, password: Option<&str>) -> Result<*mut ReaderDocument, Failure> {
    let c = cstr(&path.display().to_string())?;
    let (pw, len) = password.map_or((ptr::null(), 0), |p| (p.as_ptr(), p.len()));
    let mut d = ptr::null_mut();
    status("open", unsafe { reader::reader_open_path(c.as_ptr(), pw, len, &mut d) })?;
    Ok(d)
}

fn begin(doc: *mut ReaderDocument, password: Option<&str>) -> Result<*mut ReaderEdit, Failure> {
    let (pw, len) = password.map_or((ptr::null(), 0), |p| (p.as_ptr(), p.len()));
    let mut e = ptr::null_mut();
    status("edit-begin", unsafe { reader::reader_edit_begin(doc, pw, len, ptr::null(), ptr::null(), &mut e) })?;
    Ok(e)
}

/// The notes on each page of a document.
fn notes(d: *const ReaderDocument) -> Pages {
    let n = unsafe { reader::reader_page_count(d) } as usize;
    (0..n)
        .map(|p| {
            let k = unsafe { reader::reader_document_annots(d, p as u32, ptr::null_mut(), 0) };
            let mut list = vec![ReaderPageAnnot::default(); k];
            unsafe { reader::reader_document_annots(d, p as u32, list.as_mut_ptr(), k) };
            list.iter().filter(|a| a.kind == READER_MARKUP_NOTE).count()
        })
        .collect()
}

/// The notes of the file at `path`, opened with `password`.
fn file_notes(path: &Path, password: Option<&str>) -> Result<Pages, String> {
    let d = open_path(path, password).map_err(|f| f.message)?;
    let n = notes(d);
    unsafe { reader::reader_close(d) };
    Ok(n)
}

/// Three blank pages told apart by their widths, a 150 px image drawn on the first both as a
/// 25 pt thumbnail (432 dpi) and 50 pt wide (216 dpi: Balanced and Smallest scale it down to the
/// larger drawing's resolution, not the thumbnail's); encrypted, printing only, when asked.
fn fixture(encrypted: bool) -> Result<Vec<u8>, Failure> {
    // Hex, so the fixture is text: unfiltered pixels, as far as reducing is concerned.
    let hex: String = (0..150 * 150).flat_map(|i| [(i % 150) as u8, (i / 150) as u8, 128]).map(|b| format!("{b:02x}")).collect();
    // At 2.5 points per user unit the two drawings are 25 and 50 points wide.
    let content = "q 10 0 0 10 120 300 cm /Im1 Do Q\nq 20 0 0 20 50 300 cm /Im1 Do Q";
    let mut objs = vec!["<< /Type /Catalog /Pages 2 0 R >>".to_string(), "<< /Type /Pages /Kids [3 0 R 4 0 R 5 0 R] /Count 3 >>".to_string()];
    for (i, w) in WIDTHS.iter().enumerate() {
        let extra = if i == 0 { "/UserUnit 2.5 /Contents 6 0 R /Resources << /XObject << /Im1 7 0 R >> >>" } else { "" };
        objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 {w} 500] {extra} >>"));
    }
    objs.push(format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()));
    objs.push(format!("<< /Type /XObject /Subtype /Image /Width 150 /Height 150 /ColorSpace /DeviceRGB /BitsPerComponent 8 /Filter /ASCIIHexDecode /Length {} >>\nstream\n{hex}>\nendstream", hex.len() + 1));
    let bytes = common::pdf(&objs);
    let doc = common::ok("fixture-open", edit::open(Arc::new(Bytes::Owned(bytes)), None, None))?;
    let encrypt = encrypted.then(|| EncryptOptions {
        user_password: PASSWORD.into(),
        owner_password: "owner".into(),
        print: true,
        print_high_quality: false,
        modify: false,
        copy: false,
        annotate: false,
        fill_forms: false,
        accessibility: false,
        assemble: false,
        encrypt_metadata: true,
    });
    common::ok("fixture-write", doc.to_bytes(&SaveOptions { mode: SaveMode::Rewrite, encrypt, ..Default::default() }))
}

impl Phone {
    fn pw(&self) -> Option<&str> {
        self.password.as_deref()
    }

    /// Fresh flags for the step about to run: a step's calls have all answered before the next
    /// begins, so none is in use when the old ones go.
    fn renew_tokens(&mut self) {
        let mut t = self.tokens.lock().unwrap();
        for &c in t.iter() {
            // SAFETY: a flag from reader_cancel_new, freed once, with no call still using it.
            unsafe { reader::reader_cancel_free(c) };
        }
        *t = (0..TOKENS).map(|_| reader::reader_cancel_new()).collect();
    }

    fn flag(&self, token: Option<usize>) -> *const ReaderCancel {
        token.map_or(ptr::null(), |i| self.tokens.lock().unwrap()[i % TOKENS])
    }

    /// reader_edit_reduce (or reader_edit_reduce_to_target) from `edit` to `to`; `None` when its
    /// flag stopped it.
    fn reduce(&self, edit: *const ReaderEdit, how: How, to: &Path, cancel: *const ReaderCancel) -> Result<Option<Report>, String> {
        let c = cstr(&to.display().to_string()).map_err(|f| f.message)?;
        let (s, report) = match how {
            How::Level(level) => {
                let mut r = ReaderReduceReport::default();
                let s = unsafe { reader::reader_edit_reduce(edit, level, c.as_ptr(), -1, cancel, &mut r) };
                (s, Report { before: r.before, after: r.after, smaller: r.smaller == 1, images: r.images, target: None })
            }
            How::Target(max) => {
                let mut r = ReaderReduceTargetReport::default();
                let s = unsafe { reader::reader_edit_reduce_to_target(edit, max, c.as_ptr(), -1, cancel, &mut r) };
                let fit = Fit { target_bytes: r.target_bytes, met: r.met == 1, dpi: r.dpi, quality: r.quality };
                (s, Report { before: r.before, after: r.after, smaller: r.smaller == 1, images: r.images, target: Some(fit) })
            }
        };
        if s == ReaderStatus::Cancelled {
            return Ok(None);
        }
        status("reduce", s).map_err(|f| f.message)?;
        Ok(Some(report))
    }

    /// A copy of what's open; with the planted bug, of the file as saved.
    fn reduce_open(&self, edit: *const ReaderEdit, how: How, to: &Path, cancel: *const ReaderCancel) -> Result<Option<Report>, String> {
        if !self.bug {
            return self.reduce(edit, how, to, cancel);
        }
        let d = open_path(&self.home, self.pw()).map_err(|f| f.message)?;
        let e = begin(d, self.pw()).map_err(|f| f.message)?;
        let r = self.reduce(e, how, to, cancel);
        unsafe {
            reader::reader_edit_end(e);
            reader::reader_close(d);
        }
        r
    }

    /// What a cancelled copy answers: nothing may be left at its path.
    fn cancelled(to: &Path) -> Reply {
        let left = to.exists();
        let _ = std::fs::remove_file(to);
        Reply::Cancelled { left }
    }

    fn made(&self, path: &Path) -> Made {
        let raw = std::fs::read(path).ok();
        let permissions = raw.as_ref().and_then(|b| edit::open(Arc::new(Bytes::Owned(b.clone())), self.pw(), None).ok()).and_then(|d| d.source(0).trailer.permissions);
        let min_drawn_dpi = raw.and_then(|b| {
            let insp = reader_ops::inspect::Inspector::open(Arc::new(Bytes::Owned(b)), self.pw()).ok()?;
            let none = Mutex::new(std::collections::HashSet::new());
            let mut min: Option<f32> = None;
            for p in 0..insp.page_count() {
                let r = insp.page_images(p, None, &none).ok()?;
                // Check the stored pixels against the known 50 pt drawing independently of
                // the inspector's DPI, which the compressor itself uses to choose the size.
                for im in r.images {
                    let d = im.width.min(im.height) as f32 * 72.0 / 50.0;
                    min = Some(min.map_or(d, |cur| cur.min(d)));
                }
            }
            min
        });
        Made {
            size: std::fs::metadata(path).map_or(0, |m| m.len()),
            pages: file_notes(path, self.pw()),
            opens_without_password: file_notes(path, None).is_ok(),
            permissions,
            min_drawn_dpi,
        }
    }

    fn act(&self, action: Action) -> Result<Reply, Failure> {
        let k = self.calls.fetch_add(1, Ordering::Relaxed);
        if let Action::Reduce { how, then: Then::Replace, token } = action {
            return self.replace(how, k, self.flag(token));
        }
        let h = self.h.read().unwrap();
        let e = h.edit;
        let failed = |f: Failure| Ok(Reply::Failed(format!("{}: {}", f.name.unwrap_or_default(), f.message)));
        match action {
            Action::Note { page } => {
                let text = cstr("checked")?;
                if let Err(f) = status("add-note", unsafe { reader::reader_edit_add_note(e, page as u32, 40.0, 60.0, text.as_ptr(), &STYLE, ptr::null_mut()) }) {
                    return failed(f);
                }
            }
            Action::Delete { page } => {
                let n = unsafe { reader::reader_edit_page_map(e, ptr::null_mut(), 0) } as u32;
                let order: Vec<u32> = (0..n).filter(|&i| i as usize != page).collect();
                if let Err(f) = status("set-pages", unsafe { reader::reader_edit_set_pages(e, order.as_ptr(), order.len(), ptr::null_mut()) }) {
                    return failed(f);
                }
            }
            Action::Save => {
                let mut rep = ReaderSaveReport::default();
                if let Err(f) = status("save", unsafe { reader::reader_edit_save(e, -1, &mut rep, ptr::null_mut()) }) {
                    return failed(f);
                }
            }
            Action::Cancel { token } => {
                let c = self.tokens.lock().unwrap()[token % TOKENS];
                // SAFETY: a flag from reader_cancel_new, this step's, not yet freed.
                unsafe { reader::reader_cancel_cancel(c) };
            }
            Action::Reduce { how, then, token } => {
                let to = self.dir.join(if then == Then::Copy { format!("copy-{k}.pdf") } else { format!(".reduce-{k}.tmp") });
                let report = match self.reduce_open(e, how, &to, self.flag(token)) {
                    Ok(Some(r)) => r,
                    Ok(None) => return Ok(Self::cancelled(&to)),
                    Err(m) => return Ok(Reply::Failed(m)),
                };
                if then == Then::Copy {
                    return Ok(Reply::Copied { report, made: self.made(&to) });
                }
                let _ = std::fs::remove_file(&to);
                return Ok(Reply::Dropped { report, left: to.exists() });
            }
        }
        Ok(Reply::Done)
    }

    /// The copy written beside the file and, when smaller, renamed over it; the session ended
    /// and begun again from the file, as the apps reopen a document replaced.
    fn replace(&self, how: How, k: usize, cancel: *const ReaderCancel) -> Result<Reply, Failure> {
        let mut h = self.h.write().unwrap();
        let temp = self.dir.join(format!(".reduce-{k}.tmp"));
        let report = match self.reduce_open(h.edit, how, &temp, cancel) {
            Ok(Some(r)) => r,
            Ok(None) => return Ok(Self::cancelled(&temp)),
            Err(m) => return Ok(Reply::Failed(m)),
        };
        if !report.smaller {
            let _ = std::fs::remove_file(&temp);
            return Ok(Reply::Replaced { report, replaced: false });
        }
        common::ok("replace", std::fs::rename(&temp, &self.home))?;
        unsafe {
            reader::reader_edit_end(h.edit);
            reader::reader_close(h.doc);
        }
        h.doc = open_path(&self.home, self.pw())?;
        h.edit = begin(h.doc, self.pw())?;
        Ok(Reply::Replaced { report, replaced: true })
    }
}

pub struct PhoneHost;

impl Host for PhoneHost {
    type App = Phone;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<Phone, Failure> {
        let dir = common::trial_dir(ctx, "reduce")?;
        let home = dir.join("doc.pdf");
        let encrypted = ctx.seed % 2 == 1;
        common::ok("fixture", std::fs::write(&home, fixture(encrypted)?))?;
        let password = encrypted.then(|| PASSWORD.to_string());
        let doc = open_path(&home, password.as_deref())?;
        let edit = begin(doc, password.as_deref())?;
        let tokens = Mutex::new((0..TOKENS).map(|_| reader::reader_cancel_new()).collect());
        Ok(Phone { h: RwLock::new(Handles { doc, edit }), tokens, dir, home, password, bug: ctx.bug.as_deref() == Some(BUG), calls: AtomicUsize::new(0) })
    }

    fn act(&self, app: &mut Phone, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.renew_tokens();
        app.act(action)
    }

    // A step's calls start together, each on a thread of its own, as the apps run Reduce off the
    // main thread while the person goes on.
    fn round(&self, app: &mut Phone, actions: Vec<Action>, _ctx: &HostCtx) -> Result<Vec<Reply>, Failure> {
        app.renew_tokens();
        tear_host::parallel_round(app, actions, |app, a| app.act(a))
    }

    fn observe(&self, app: &Phone, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let h = app.h.read().unwrap();
        let mut d = ptr::null_mut();
        let session = match status("edit-document", unsafe { reader::reader_edit_document(h.edit, &mut d) }) {
            Ok(()) => {
                let n = notes(d);
                unsafe { reader::reader_close(d) };
                n
            }
            Err(f) => return Some(Err(f.message)),
        };
        let stray = std::fs::read_dir(&app.dir)
            .map(|r| r.flatten().map(|e| e.file_name().to_string_lossy().into_owned()).filter(|n| n != "doc.pdf" && !(n.starts_with("copy-") && n.ends_with(".pdf"))).collect())
            .unwrap_or_default();
        Some(Ok(Shown { session, file: file_notes(&app.home, app.pw()), file_needs_password: file_notes(&app.home, None).is_err(), stray }))
    }

    fn close(&self, app: Phone, _ctx: &HostCtx) {
        for &c in app.tokens.lock().unwrap().iter() {
            // SAFETY: a flag from reader_cancel_new, freed once, every call answered.
            unsafe { reader::reader_cancel_free(c) };
        }
        let h = app.h.into_inner().unwrap();
        unsafe {
            reader::reader_edit_end(h.edit);
            reader::reader_close(h.doc);
        }
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

/// A call of this step: what it was, its name, its answer once it came.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Pending {
    pub action: Action,
    pub sent: String,
    pub answer: Option<Reply>,
}

/// What a person expects: each page's notes in the session and in the file, where the shared
/// image lives and the lowest effective DPI its larger drawing still holds, and this step's calls.
#[derive(Default, Serialize)]
pub struct State {
    pub pages: Pages,
    pub saved: Pages,
    pub image_page: Option<usize>,
    pub min_dpi: f32,
    pub pending: Vec<Pending>,
}

pub struct ReduceTest;

fn judge_report(report: &Report, how: How) -> Result<(), Failure> {
    expect_eq!("smaller-says-so", report.smaller, report.after < report.before);
    match how {
        How::Level(level) => {
            if level == reader::READER_REDUCE_LOSSLESS {
                expect_eq!("lossless-keeps-images", report.images, 0);
            }
        }
        How::Target(max) => {
            let fit = report.target.ok_or_else(|| Failure::assert("target-reported", "no fit in a target's report"))?;
            expect_eq!("target-reported", fit.target_bytes, max);
            expect_eq!("target-met-when-said", fit.met, report.after <= max);
            if fit.dpi == 0.0 {
                expect_eq!("lossless-keeps-images", (report.images, fit.quality), (0, 0));
            } else if !reader_ops::edit::compress::LADDER.iter().any(|&(d, q)| d == fit.dpi && q as u32 == fit.quality) {
                return Err(Failure::assert("rung-on-the-ladder", format!("{} dpi at quality {} isn't a rung", fit.dpi, fit.quality)));
            }
        }
    }
    Ok(())
}

fn target_cap(how: How, report: &Report) -> f32 {
    match how {
        How::Level(l) if l == reader::READER_REDUCE_BALANCED => 150.0,
        How::Level(l) if l == reader::READER_REDUCE_SMALLEST => 72.0,
        How::Level(_) => f32::INFINITY,
        How::Target(_) => report.target.filter(|f| f.dpi > 0.0).map_or(f32::INFINITY, |f| f.dpi),
    }
}

/// The step's calls run one after the other in `order` from `(pages, saved)`: each answer
/// what that call gives there (a note or a removal on a page gone fails), each copy the document as
/// it was then, Replace replacing the file exactly when its copy is smaller.
fn in_order(mut pages: Pages, mut saved: Pages, mut image_page: Option<usize>, mut min_dpi: f32, pending: &[Pending], order: &[usize], encrypted: bool) -> Result<(Pages, Pages, Option<usize>, f32), Failure> {
    // The flags pulled somewhere in this step: a copy under one of them may be cancelled, whenever
    // the two met.
    let pulled: Vec<usize> = pending.iter().filter_map(|p| if let Action::Cancel { token } = p.action { Some(token) } else { None }).collect();
    for &i in order {
        let p = &pending[i];
        let answer = p.answer.as_ref().unwrap();
        match (&p.action, answer) {
            (Action::Note { page }, Reply::Failed(_)) if *page >= pages.len() => {}
            (Action::Delete { page }, Reply::Failed(_)) if *page < pages.len() && pages.len() == 1 => {}
            // The page list read, then sent with another removal between: refused, nothing changed.
            (Action::Delete { .. }, Reply::Failed(m)) if m.contains("out of range") && pending.iter().filter(|q| matches!(q.action, Action::Delete { .. })).count() > 1 => {}
            // The page list sent as it is: nothing to take out.
            (Action::Delete { page }, Reply::Done) if *page >= pages.len() => {}
            (Action::Note { page }, Reply::Done) if *page < pages.len() => pages[*page] += 1,
            (Action::Delete { page }, Reply::Done) if *page < pages.len() && pages.len() > 1 => {
                pages.remove(*page);
                image_page = match image_page {
                    Some(img) if img == *page => None,
                    Some(img) if img > *page => Some(img - 1),
                    other => other,
                };
            }
            (Action::Save, Reply::Done) => saved = pages.clone(),
            (Action::Cancel { .. }, Reply::Done) => {}
            (Action::Reduce { token, .. }, Reply::Cancelled { left }) => {
                expect_eq!("cancelled-copy-leaves-nothing", *left, false);
                if !token.is_some_and(|t| pulled.contains(&t)) {
                    return Err(Failure::assert("cancelled-only-when-asked", format!("a copy under flag {token:?} was cancelled, with no cancel for it")));
                }
            }
            (Action::Reduce { how, then: Then::Copy, .. }, Reply::Copied { report, made }) => {
                let got = made.pages.clone().map_err(|e| Failure::assert("copy-opens", e))?;
                expect_eq!("copy-is-the-document-as-edited", &got, &pages);
                expect_eq!("copy-size-reported", made.size, report.after);
                judge_report(report, *how)?;
                expect_eq!("copy-needs-the-password", made.opens_without_password, !encrypted);
                expect_eq!("copy-keeps-permissions", made.permissions, encrypted.then_some(PRINT_ONLY));
                if image_page.is_some() {
                    let floor = min_dpi.min(target_cap(*how, report));
                    let got_dpi = made.min_drawn_dpi.ok_or_else(|| Failure::assert("shared-image-present", "reduced copy lost its shared image"))?;
                    if got_dpi < floor * 0.9 {
                        return Err(Failure::assert("shared-image-detail", format!("larger drawing dropped to {got_dpi:.1} dpi, below floor {floor:.1} dpi ({how:?})")));
                    }
                }
            }
            (Action::Reduce { how, then: Then::Drop, .. }, Reply::Dropped { report, left }) => {
                judge_report(report, *how)?;
                expect_eq!("dropped-copy-removed", *left, false);
            }
            (Action::Reduce { how, then: Then::Replace, .. }, Reply::Replaced { report, replaced }) => {
                judge_report(report, *how)?;
                expect_eq!("replaced-only-when-smaller", *replaced, report.smaller);
                if *replaced {
                    saved = pages.clone();
                    if image_page.is_some() {
                        min_dpi = min_dpi.min(target_cap(*how, report));
                    }
                }
            }
            (a, Reply::Failed(m)) => return Err(Failure::assert(format!("{}-works", tag(a)), m.clone())),
            (a, r) => return Err(Failure::assert("answer-fits", format!("{a:?} answered {r:?}"))),
        }
    }
    Ok((pages, saved, image_page, min_dpi))
}

/// Every order of `n` calls, the one they were drawn in first.
fn orders(n: usize) -> Vec<Vec<usize>> {
    if n == 0 {
        return vec![vec![]];
    }
    let mut out = Vec::new();
    for rest in orders(n - 1) {
        for at in (0..=rest.len()).rev() {
            let mut o = rest.clone();
            o.insert(at, n - 1);
            out.push(o);
        }
    }
    out
}

fn shown(w: &World<'_, State>) -> Result<Shown, Failure> {
    let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
    shown.map_err(|e| Failure::assert("read-phone", e))
}

impl Test for ReduceTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "reduce".into(),
            description: Some("Reduce File Size on the phones' session: copies at a level or to fit a size, made while notes, page removals and saves go on, saved, replacing the file or dropped, encrypted files too".into()),
            max_steps: Some(12),
            bug: Some(BUG.into()),
            concurrency: Some(3),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, PhoneHost)
    }

    fn state(&self) -> State {
        let pages = vec![0; WIDTHS.len()];
        State { saved: pages.clone(), pages, image_page: Some(0), min_dpi: 216.0, pending: vec![] }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        let mut c = Vec::new();
        for (i, _) in s.pages.iter().enumerate() {
            c.push(Choice::exact(Action::Note { page: i }).weight(3));
            if s.pages.len() > 1 {
                c.push(Choice::exact(Action::Delete { page: i }));
            }
        }
        c.push(Choice::exact(Action::Save).weight(2));
        let levels = [reader::READER_REDUCE_LOSSLESS, reader::READER_REDUCE_BALANCED, reader::READER_REDUCE_SMALLEST].map(How::Level);
        for how in levels.into_iter().chain(TARGETS.map(How::Target)) {
            for (then, weight) in [(Then::Copy, 3), (Then::Replace, 2), (Then::Drop, 2)] {
                c.push(Choice::exact(Action::Reduce { how, then, token: None }).weight(weight));
                // Under a flag a call beside it may pull.
                for token in 0..TOKENS {
                    c.push(Choice::exact(Action::Reduce { how, then, token: Some(token) }));
                }
            }
        }
        // Often enough to land in a round beside a copy made under the same flag.
        for token in 0..TOKENS {
            c.push(Choice::exact(Action::Cancel { token }).weight(6));
        }
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        let sent = w.send(HOST, action.clone());
        w.state.pending.push(Pending { action, sent: sent.id, answer: None });
        Ok(())
    }

    // Once every call of the step has answered: some order of them, one after the other, gives
    // each its answer and leaves the session and the file as the phone shows them. The order they
    // were drawn in is tried first, and its failure is the step's when none does.
    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let encrypted = w.seed % 2 == 1;
        let answer: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        let p = w.state.pending.iter_mut().find(|p| p.sent == sent.id).ok_or_else(|| Failure::assert("reply", format!("no call {}", sent.id)))?;
        p.answer = Some(answer);
        if w.state.pending.iter().any(|p| p.answer.is_none()) {
            return Ok(());
        }
        let now = shown(w)?;
        let s = &mut *w.state;
        let pending = std::mem::take(&mut s.pending);
        let mut first = None;
        for order in orders(pending.len()) {
            let r = in_order(s.pages.clone(), s.saved.clone(), s.image_page, s.min_dpi, &pending, &order, encrypted).and_then(|(pages, saved, image_page, min_dpi)| {
                expect_eq!("session-shows-the-edits", &now.session, &pages);
                expect_eq!("file-holds-what-was-saved", now.file.clone().map_err(|e| Failure::assert("file-opens", e))?, saved.clone());
                Ok((pages, saved, image_page, min_dpi))
            });
            match r {
                Ok((pages, saved, image_page, min_dpi)) => {
                    (s.pages, s.saved, s.image_page, s.min_dpi) = (pages, saved, image_page, min_dpi);
                    return Ok(());
                }
                Err(e) => {
                    first.get_or_insert(e);
                }
            }
        }
        Err(first.unwrap_or_else(|| Failure::assert("reply", "no calls")))
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let shown = shown(w)?;
        expect_eq!("session-shows-the-edits", &shown.session, &s.pages);
        expect_eq!("file-holds-what-was-saved", shown.file.map_err(|e| Failure::assert("file-opens", e))?, s.saved.clone());
        expect_eq!("file-stays-encrypted", shown.file_needs_password, w.seed % 2 == 1);
        expect_eq!("nothing-left-beside-the-file", shown.stray, Vec::<String>::new());
        Ok(())
    }
}

fn tag(a: &Action) -> &'static str {
    match a {
        Action::Note { .. } => "note",
        Action::Delete { .. } => "delete",
        Action::Save => "save",
        Action::Cancel { .. } => "cancel",
        Action::Reduce { then: Then::Copy, .. } => "reduce-copy",
        Action::Reduce { then: Then::Replace, .. } => "reduce-replace",
        Action::Reduce { then: Then::Drop, .. } => "reduce-drop",
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(ReduceTest)]
}
