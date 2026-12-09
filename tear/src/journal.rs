//! The edit journal's promise through the phones' C interface: edits are never lost unless the
//! person discards them. Markups, undo and redo, saves, Save As and Replace, the app killed (no
//! reader_edit_end) or ended and started again, a crash in the middle of a journal write, the
//! journal folder made unwritable (chmod) and the disk full (a file size limit: a real EFBIG mid
//! write, no hooks), the document's file rewritten by another app, moved, renamed or deleted, a
//! save into a folder that can't be written, and an encrypted document, whose journal is sealed.
//!
//! The model keeps the bytes the session's edits are on (its base), its edits, what the file on
//! disk holds and what the journal on disk must hold, and checks after every step: the session
//! shows the base with the edits; the file changes only on a save, and only to what was saved; a
//! failed save leaves it and the journal as they were; the fit the session reports; the journal
//! read back from disk is the edits when the session says they're journaled, and otherwise what was
//! journaled before, untouched, the failure provoked; a kill brings back exactly that; an encrypted
//! document's typed text is nowhere in the journal folder in the clear.

use reader::{
    READER_FIT_CHANGED, READER_FIT_MISSING, READER_FIT_SAME, READER_MARKUP_INK, READER_MARKUP_NOTE, READER_MARKUP_OTHER, READER_MARKUP_SQUARE, READER_PAGE_SIZES_EXACT, ReaderDocument,
    ReaderEdit, ReaderEditState, ReaderInkPoint, ReaderMarkupStyle, ReaderPageAnnot, ReaderSaveReport, ReaderSize, ReaderStatus,
};
use reader_ops::Bytes;
use reader_ops::edit::annots::Shape;
use reader_ops::edit::journal::{self, Identity, Journal};
use reader_ops::edit::{Op, SaveMode, SaveOptions};
use reader_ops::pdf::crypt::EncryptOptions;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::ffi::{CStr, CString};
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Arc;
use tear_host::{Choice, ErasedTest, Failure, Host, HostCtx, Hosts, Sent, Test, TestInfo, World, expect_eq};

use crate::common;

/// Planted in this host, not in the core: Save writes over the file whatever the session says
/// about it (an app that ignores READER_STATUS_CHANGED), so another app's changes are lost.
const BUG: &str = "save-ignores-fit";
const HOST: &str = "phone";
const PASSWORD: &str = "tear-secret";
/// A note's words: never in the clear in an encrypted document's journal folder.
const SECRET: &str = "MARK-SECRET-7f3a";
const WIDTHS: [u32; 2] = [200, 300];
const STYLE: ReaderMarkupStyle = ReaderMarkupStyle { color: [0.9, 0.1, 0.1], opacity: 1.0, width: 2.0 };

/// What a document's file holds, as this test makes and reads it: its pages' widths and each
/// page's markups (READER_MARKUP_* kinds, bottom to top).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct FileM {
    pub widths: Vec<u32>,
    pub marks: Vec<Vec<u32>>,
}

impl FileM {
    fn fresh(widths: &[u32]) -> FileM {
        FileM { widths: widths.to_vec(), marks: vec![Vec::new(); widths.len()] }
    }

    /// With `edits` made on it.
    fn with(&self, edits: &[Mark]) -> FileM {
        let mut f = self.clone();
        for m in edits {
            f.marks[m.page].push(m.kind);
        }
        f
    }
}

/// Another app's version of the file, the `n`th: a third page as wide as no other version's.
fn variant(n: u32) -> FileM {
    FileM::fresh(&[WIDTHS[0], WIDTHS[1], 100 + n])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Mark {
    pub page: usize,
    pub kind: u32,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub enum Action {
    /// The first step: the document encrypted or not, opened from its path (iOS) or a descriptor
    /// (Android's storage access framework: saved through a descriptor, written in place).
    Setup { encrypted: bool, fd: bool },
    Edit(Mark),
    /// The same, with a file size limit just above the journal's size: an append fails part way
    /// (EFBIG, as on a full disk). Written whole again after a failure, a sealed journal can come
    /// out smaller and fit: then it's journaled, which the journal read back must bear out.
    EditDiskFull(Mark),
    Undo,
    Redo,
    Save,
    /// Save with the document's folder made unwritable (a descriptor: one open read-only): it fails.
    SaveUnwritable,
    SaveAs,
    /// Save As into a folder that can't be written: it fails.
    SaveAsUnwritable,
    /// Replace: over the file that changed.
    SaveOver,
    Discard,
    /// The app killed (`end`: ended with reader_edit_end), `torn` in the middle of a journal write
    /// (a record cut short at its end, a temporary file half written beside it), started again on
    /// the document and its journal restored (`recover`) or discarded.
    Restart { end: bool, torn: bool, recover: bool },
    /// The journal folder made unwritable, or writable again.
    Block(bool),
    /// Another app writes the file: its `n`th version (`variant`), renamed over it (written in place
    /// over a descriptor's).
    External(u32),
    /// The file renamed, the session told (`tell`) or not.
    Rename { tell: bool },
    /// A descriptor's document renamed: a new key (its URI), which the session's journal follows.
    Rekey,
    Delete,
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct State {
    /// The bytes the session's edits are on.
    pub base: FileM,
    pub live: Vec<Mark>,
    pub redo: Vec<Mark>,
    /// What the session's file holds; none when it's gone from where the session knows it.
    pub file: Option<FileM>,
    /// The session began from its journal (the file gone): it has no file to save into.
    pub from_journal: bool,
    /// What the document's journal on disk holds: the base its edits are on, and the edits.
    pub journal: Option<(FileM, Vec<Mark>)>,
    pub blocked: bool,
    pub encrypted: bool,
    pub fd: bool,
    pub started: bool,
    pub versions: u32,
}

impl State {
    fn fit(&self) -> u32 {
        match &self.file {
            _ if self.from_journal => READER_FIT_MISSING,
            None => READER_FIT_MISSING,
            Some(f) if *f == self.base => READER_FIT_SAME,
            Some(_) => READER_FIT_CHANGED,
        }
    }

    /// Whether a restart has a document to come back to: its file, or its journal.
    fn restartable(&self) -> bool {
        (self.file.is_some() && !self.from_journal) || self.journal.as_ref().is_some_and(|j| !j.1.is_empty())
    }
}

pub struct App {
    dir: PathBuf,
    docs: PathBuf,
    journals: PathBuf,
    home: PathBuf,
    key: String,
    password: Option<String>,
    /// Opened and saved through descriptors.
    fd: bool,
    doc: *mut ReaderDocument,
    edit: *mut ReaderEdit,
    /// Sessions of the apps killed: never ended (the process died), let go of at the end.
    killed: Vec<(*mut ReaderDocument, *mut ReaderEdit)>,
    bug: bool,
    calls: usize,
}

// SAFETY: the handles are used from one thread at a time (tear calls hooks in turn), which the
// interface allows.
unsafe impl Send for App {}

fn cstr(s: &str) -> Result<CString, Failure> {
    CString::new(s).map_err(|e| Failure::assert("c-string", e.to_string()))
}

fn status_ok(name: &str, s: ReaderStatus) -> Result<(), Failure> {
    if s == ReaderStatus::Ok {
        return Ok(());
    }
    // SAFETY: the interface's own message, NUL-terminated.
    let msg = unsafe { CStr::from_ptr(reader::reader_last_error()) }.to_string_lossy().into_owned();
    Err(Failure::assert(name, format!("{s:?}: {msg}")))
}

/// A PDF of blank pages `widths` wide (500 high), encrypted with `PASSWORD` when `encrypted`.
fn fixture(widths: &[u32], encrypted: bool) -> Result<Vec<u8>, Failure> {
    let plain = common::pages_by_width(widths);
    if !encrypted {
        return Ok(plain);
    }
    let doc = common::ok("encrypt-open", reader_ops::edit::open(Arc::new(Bytes::Owned(plain)), None, None))?;
    let all = |user: &str| EncryptOptions {
        user_password: user.into(),
        owner_password: "tear-owner".into(),
        print: true,
        print_high_quality: true,
        modify: true,
        copy: true,
        annotate: true,
        fill_forms: true,
        accessibility: true,
        assemble: true,
        encrypt_metadata: true,
    };
    let mut out = Vec::new();
    common::ok("encrypt", doc.save_to(&mut out, &SaveOptions { mode: SaveMode::Rewrite, encrypt: Some(all(PASSWORD)), ..Default::default() }))?;
    Ok(out)
}

/// Another app's write: a new file beside it, renamed over it.
fn write_over(path: &Path, bytes: &[u8]) -> Result<(), Failure> {
    let tmp = path.with_extension("other-app.tmp");
    common::ok("external-write", std::fs::write(&tmp, bytes).and_then(|_| std::fs::rename(&tmp, path)))
}

fn bytes(path: &Path) -> Option<Vec<u8>> {
    std::fs::read(path).ok()
}

fn chmod(path: &Path, mode: u32) {
    use std::os::unix::fs::PermissionsExt;
    let _ = std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode));
}

/// Runs `f` with the process's file size limit at `limit` bytes: a write past it fails with EFBIG
/// (SIGXFSZ ignored), as a full disk fails it.
fn with_size_limit<T>(limit: u64, f: impl FnOnce() -> T) -> T {
    // SAFETY: plain calls on this process's limits and signal disposition.
    unsafe {
        libc::signal(libc::SIGXFSZ, libc::SIG_IGN);
        let mut was = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
        libc::getrlimit(libc::RLIMIT_FSIZE, &mut was);
        let squeezed = libc::rlimit { rlim_cur: limit as libc::rlim_t, rlim_max: was.rlim_max };
        libc::setrlimit(libc::RLIMIT_FSIZE, &squeezed);
        let r = f();
        libc::setrlimit(libc::RLIMIT_FSIZE, &was);
        r
    }
}

/// Each page of a document as this test reads it: its width and markups.
fn read(d: *const ReaderDocument) -> Result<FileM, Failure> {
    let n = unsafe { reader::reader_page_count(d) } as usize;
    let mut sizes = vec![ReaderSize::default(); n];
    let mut exact = 0;
    status_ok("page-sizes", unsafe { reader::reader_page_sizes(d, READER_PAGE_SIZES_EXACT, ptr::null(), 0, sizes.as_mut_ptr(), n, &mut exact) })?;
    let mut f = FileM::default();
    for (p, s) in sizes.iter().enumerate() {
        let k = unsafe { reader::reader_document_annots(d, p as u32, ptr::null_mut(), 0) };
        let mut list = vec![ReaderPageAnnot::default(); k];
        unsafe { reader::reader_document_annots(d, p as u32, list.as_mut_ptr(), k) };
        f.widths.push(s.width.round() as u32);
        f.marks.push(list.iter().map(|a| a.kind).filter(|&k| k != READER_MARKUP_OTHER).collect());
    }
    Ok(f)
}

impl App {
    fn pw(&self) -> (*const u8, usize) {
        self.password.as_deref().map_or((ptr::null(), 0), |p| (p.as_ptr(), p.len()))
    }

    fn open(&self, path: &Path) -> Result<*mut ReaderDocument, ReaderStatus> {
        let (p, n) = self.pw();
        let mut d = ptr::null_mut();
        let s = if self.fd {
            // The core duplicates it.
            let f = std::fs::OpenOptions::new().read(true).write(true).open(path).map_err(|_| ReaderStatus::Io)?;
            unsafe { reader::reader_open_fd(std::os::fd::AsRawFd::as_raw_fd(&f), p, n, &mut d) }
        } else {
            let c = CString::new(path.display().to_string()).map_err(|_| ReaderStatus::InvalidArgument)?;
            unsafe { reader::reader_open_path(c.as_ptr(), p, n, &mut d) }
        };
        if s == ReaderStatus::Ok { Ok(d) } else { Err(s) }
    }

    /// A descriptor on the document's file, as the storage access framework hands one over: read
    /// and write, or read only.
    fn descriptor(&self, path: &Path, write: bool) -> Result<std::fs::File, Failure> {
        common::ok("descriptor", std::fs::OpenOptions::new().read(true).write(write).create(write).truncate(false).open(path))
    }

    /// The file at `path` as a reader sees it.
    fn read_file(&self, path: &Path) -> Option<Result<FileM, String>> {
        if !path.exists() {
            return None;
        }
        Some(match self.open(path) {
            Ok(d) => {
                let f = read(d).map_err(|e| e.message);
                unsafe { reader::reader_close(d) };
                f
            }
            Err(s) => Err(format!("{s:?}")),
        })
    }

    /// Start the app on the document: its file when it's there, else its journal.
    fn begin(&mut self) -> Result<(), Failure> {
        let (j, k) = (cstr(&self.journals.display().to_string())?, cstr(&self.key)?);
        let (p, n) = self.pw();
        let mut e = ptr::null_mut();
        match self.open(&self.home) {
            Ok(d) => {
                self.doc = d;
                status_ok("edit-begin", unsafe { reader::reader_edit_begin(d, p, n, j.as_ptr(), k.as_ptr(), &mut e) })?;
            }
            Err(_) => status_ok("edit-begin-journal", unsafe { reader::reader_edit_begin_journal(j.as_ptr(), k.as_ptr(), p, n, &mut e) })?,
        }
        self.edit = e;
        Ok(())
    }

    fn state(&self) -> Result<ReaderEditState, Failure> {
        let mut st = ReaderEditState::default();
        status_ok("edit-state", unsafe { reader::reader_edit_state(self.edit, &mut st) })?;
        Ok(st)
    }

    fn shown(&self) -> Result<FileM, Failure> {
        let mut d = ptr::null_mut();
        status_ok("edit-document", unsafe { reader::reader_edit_document(self.edit, &mut d) })?;
        let f = read(d);
        unsafe { reader::reader_close(d) };
        f
    }

    fn journal_file(&self) -> PathBuf {
        self.journals.join(journal::file_name(Path::new(&format!("/{}", self.key))))
    }

    /// The document's journal as read back from disk: the base its edits are on (read as a
    /// document) and its edits, opened with the base's key when sealed.
    fn disk(&self) -> Result<Option<Disk>, String> {
        let file = self.journal_file();
        // Emptied where its folder couldn't be written to remove it: gone.
        if std::fs::metadata(&file).is_ok_and(|m| m.len() == 0) || !file.exists() {
            return Ok(None);
        }
        let mut j = Journal::read(&file).map_err(|e| e.to_string())?;
        let base = journal::base_of(&file);
        let base_ok = Identity::of(&base).is_ok_and(|id| id.same(&j.file));
        let sealed = j.seal.is_some();
        if j.sealed() {
            let src = Bytes::open(&base).map_err(|e| e.to_string()).and_then(|b| reader_ops::edit::source(Arc::new(b), self.password.as_deref(), None, 0).map_err(|e| e.to_string()))?;
            j.unseal(src.file_key().ok_or("a sealed journal's base has no key")?).map_err(|e| e.to_string())?;
        }
        let edits = j
            .ops
            .iter()
            .map(|op| match op {
                Op::AddMarkup { page, markup, .. } => Ok(Mark {
                    page: *page,
                    kind: match markup.shape {
                        Shape::Square(_) => READER_MARKUP_SQUARE,
                        Shape::Note(_) => READER_MARKUP_NOTE,
                        _ => READER_MARKUP_INK,
                    },
                }),
                other => Err(format!("an operation this test didn't make: {other:?}")),
            })
            .collect::<Result<Vec<_>, _>>()?;
        let base = base_ok.then(|| self.read_file(&base)).flatten().transpose()?;
        Ok(Some(Disk { base, edits, sealed }))
    }

    /// Whether the note's words are in the clear anywhere in the journal folder.
    fn leaked(&self) -> bool {
        let Ok(rd) = std::fs::read_dir(&self.journals) else { return false };
        rd.flatten().any(|e| std::fs::read(e.path()).is_ok_and(|b| b.windows(SECRET.len()).any(|w| w == SECRET.as_bytes())))
    }

    fn end(&mut self) {
        unsafe {
            reader::reader_edit_end(self.edit);
            reader::reader_close(self.doc);
        }
        (self.edit, self.doc) = (ptr::null_mut(), ptr::null_mut());
    }

    fn mark(&mut self, m: Mark) -> ReaderStatus {
        let e = self.edit;
        let null = ptr::null_mut();
        let page = m.page as u32;
        match m.kind {
            READER_MARKUP_SQUARE => unsafe { reader::reader_edit_add_shape(e, page, READER_MARKUP_SQUARE, 30.0, 50.0, 120.0, 80.0, &STYLE, null) },
            READER_MARKUP_NOTE => {
                let t = CString::new(SECRET).unwrap_or_default();
                unsafe { reader::reader_edit_add_note(e, page, 50.0, 100.0, t.as_ptr(), &STYLE, null) }
            }
            _ => {
                let pts: Vec<ReaderInkPoint> = (0..12).map(|i| ReaderInkPoint { x: 20.0 + i as f32 * 9.0, y: 200.0 + (i % 3) as f32 * 7.0, pressure: 1.0 }).collect();
                unsafe { reader::reader_edit_add_ink(e, page, pts.as_ptr(), [pts.len() as u32].as_ptr(), 1, &STYLE, null) }
            }
        }
    }

    /// Save As into `dir`, which can't be written unless `writable` (a descriptor: the new file
    /// the picker made handed over read only).
    fn save_as(&mut self, dir: &Path, writable: bool) -> Result<ReaderStatus, Failure> {
        let path = dir.join(format!("copy-{}.pdf", self.calls));
        let key = format!("copy-{}", self.calls);
        let (p, k) = (cstr(&path.display().to_string())?, cstr(&key)?);
        let mut rep = ReaderSaveReport::default();
        let f = if self.fd { Some(self.descriptor(&path, true).and_then(|_| self.descriptor(&path, writable))?) } else { None };
        if !writable {
            chmod(dir, 0o500);
        }
        let s = match &f {
            Some(f) => unsafe { reader::reader_edit_save_as(self.edit, ptr::null(), std::os::fd::AsRawFd::as_raw_fd(f), k.as_ptr(), &mut rep, ptr::null_mut()) },
            None => unsafe { reader::reader_edit_save_as(self.edit, p.as_ptr(), -1, k.as_ptr(), &mut rep, ptr::null_mut()) },
        };
        chmod(dir, 0o700);
        if s == ReaderStatus::Ok {
            (self.home, self.key) = (path, key);
        }
        Ok(s)
    }
}

/// The journal on disk, read back.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Disk {
    /// The base its edits are on, as a reader sees it; none when it isn't kept.
    base: Option<FileM>,
    edits: Vec<Mark>,
    sealed: bool,
}

/// What a call answered: its status, whether the session's file changed (its bytes before and
/// after), whether the edits are journaled after it; a restart's offer (how many edits, the fit).
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Reply {
    status: i32,
    file_changed: bool,
    journaled: bool,
    restart: Option<(u32, u32)>,
}

/// The session and the files as the app and a person see them.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Shown {
    shown: FileM,
    unsaved: bool,
    journaled: bool,
    can_undo: bool,
    can_redo: bool,
    fit: u32,
    file: Option<Result<FileM, String>>,
    disk: Result<Option<Disk>, String>,
    leaked: bool,
    /// Journals with content under any other key: left behind.
    strays: usize,
}

pub struct JournalHost;

impl Host for JournalHost {
    type App = App;
    type Action = Action;
    type Reply = Reply;
    type Snap = Result<Shown, String>;

    fn open(&self, ctx: &HostCtx) -> Result<App, Failure> {
        let dir = common::trial_dir(ctx, "journal")?;
        let (docs, journals) = (dir.join("docs"), dir.join("journals"));
        common::ok("dirs", std::fs::create_dir_all(&docs).and_then(|_| std::fs::create_dir_all(&journals)))?;
        let home = docs.join("doc.pdf");
        common::ok("fixture", std::fs::write(&home, fixture(&WIDTHS, false)?))?;
        let mut app = App {
            dir,
            docs,
            journals,
            home,
            key: "doc".into(),
            password: None,
            fd: false,
            doc: ptr::null_mut(),
            edit: ptr::null_mut(),
            killed: Vec::new(),
            bug: ctx.bug.as_deref() == Some(BUG),
            calls: 0,
        };
        app.begin()?;
        Ok(app)
    }

    fn act(&self, app: &mut App, action: Action, _ctx: &HostCtx) -> Result<Reply, Failure> {
        app.calls += 1;
        let watched = app.home.clone();
        let before = bytes(&watched);
        let null = ptr::null_mut();
        let mut restart = None;
        let s = match action {
            Action::Setup { encrypted, fd } => {
                app.end();
                (app.password, app.fd) = (encrypted.then(|| PASSWORD.to_string()), fd);
                common::ok("fixture", std::fs::write(&app.home, fixture(&WIDTHS, encrypted)?))?;
                app.begin()?;
                ReaderStatus::Ok
            }
            Action::Edit(m) => app.mark(m),
            Action::EditDiskFull(m) => {
                let room = std::fs::metadata(app.journal_file()).map_or(0, |m| m.len()) + 16;
                with_size_limit(room, || app.mark(m))
            }
            Action::Undo => unsafe { reader::reader_edit_undo(app.edit, null) },
            Action::Redo => unsafe { reader::reader_edit_redo(app.edit, null) },
            Action::Save | Action::SaveUnwritable | Action::SaveOver => {
                let unwritable = matches!(action, Action::SaveUnwritable);
                // A descriptor handed over for the save, as Android opens one ("rw"; read only:
                // it can't be written); else the path, in a folder that can't be written.
                let f = if app.fd && app.home.exists() { Some(app.descriptor(&app.home, !unwritable)?) } else { None };
                let fd = f.as_ref().map_or(-1, std::os::fd::AsRawFd::as_raw_fd);
                if unwritable && !app.fd {
                    chmod(&app.docs, 0o500);
                }
                let mut rep = ReaderSaveReport::default();
                let over = app.bug || matches!(action, Action::SaveOver);
                let s = if over { unsafe { reader::reader_edit_save_over(app.edit, fd, &mut rep, null) } } else { unsafe { reader::reader_edit_save(app.edit, fd, &mut rep, null) } };
                chmod(&app.docs, 0o700);
                s
            }
            Action::SaveAs => {
                let docs = app.docs.clone();
                app.save_as(&docs, true)?
            }
            Action::SaveAsUnwritable => {
                let ro = app.dir.join("read-only");
                common::ok("read-only-dir", std::fs::create_dir_all(&ro))?;
                app.save_as(&ro, false)?
            }
            Action::Discard => unsafe { reader::reader_edit_discard(app.edit, null) },
            Action::Restart { end, torn, recover } => {
                if end {
                    app.end();
                } else {
                    app.killed.push((app.doc, app.edit));
                    (app.doc, app.edit) = (ptr::null_mut(), ptr::null_mut());
                }
                if torn {
                    // What a write the kill cut short leaves: a record half appended, and a whole
                    // journal half written beside it.
                    let file = app.journal_file();
                    // Only a journal being written is appended to (not one emptied to remove it).
                    let live = std::fs::metadata(&file).is_ok_and(|m| m.len() > 0);
                    if let Some(mut f) = live.then(|| std::fs::OpenOptions::new().append(true).open(&file).ok()).flatten() {
                        use std::io::Write;
                        let _ = f.write_all(b"+ 0123456789abcdef 4096\n{\"ops\":[{\"op\":{\"AddMarkup\"");
                    }
                    let tmp = app.journals.join(format!(".{}.w-999999-torn.tmp", file.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()));
                    let _ = std::fs::write(tmp, b"reader.journal/1 00 99999\n{\"file\":");
                }
                app.begin()?;
                let offered = unsafe { reader::reader_edit_recoverable(app.edit) };
                let fit = unsafe { reader::reader_edit_fit(app.edit) };
                restart = Some((offered, fit));
                if recover {
                    unsafe { reader::reader_edit_recover(app.edit, null) }
                } else {
                    unsafe { reader::reader_edit_discard(app.edit, null) }
                }
            }
            Action::Block(on) => {
                chmod(&app.journals, if on { 0o500 } else { 0o700 });
                ReaderStatus::Ok
            }
            Action::External(n) => {
                let bytes = fixture(&variant(n).widths, app.password.is_some())?;
                if app.fd {
                    // Written in place, as a document provider may: the descriptor sees it.
                    common::ok("external-write", std::fs::write(&app.home, bytes))?;
                } else {
                    write_over(&app.home, &bytes)?;
                }
                ReaderStatus::Ok
            }
            Action::Rename { tell } => {
                let to = app.docs.join(format!("moved-{}.pdf", app.calls));
                common::ok("rename", std::fs::rename(&app.home, &to))?;
                if tell {
                    let c = cstr(&to.display().to_string())?;
                    status_ok("moved", unsafe { reader::reader_edit_moved(app.edit, c.as_ptr()) })?;
                    app.home = to;
                }
                ReaderStatus::Ok
            }
            Action::Delete => {
                common::ok("delete", std::fs::remove_file(&app.home))?;
                ReaderStatus::Ok
            }
            Action::Rekey => {
                // The descriptor the session has stays on the file; saves open the new name.
                let to = app.docs.join(format!("renamed-{}.pdf", app.calls));
                common::ok("rename", std::fs::rename(&app.home, &to))?;
                app.home = to;
                let key = format!("renamed-{}", app.calls);
                let c = cstr(&key)?;
                let s = unsafe { reader::reader_edit_rekey(app.edit, c.as_ptr()) };
                if s == ReaderStatus::Ok {
                    app.key = key;
                }
                s
            }
        };
        let journaled = app.state()?.journaled == 1;
        Ok(Reply { status: s as i32, file_changed: bytes(&watched) != before, journaled, restart })
    }

    fn observe(&self, app: &App, _ctx: &HostCtx) -> Option<Result<Shown, String>> {
        let shown = (|| {
            let st = app.state()?;
            Ok(Shown {
                shown: app.shown()?,
                unsaved: st.unsaved == 1,
                journaled: st.journaled == 1,
                can_undo: st.can_undo == 1,
                can_redo: st.can_redo == 1,
                fit: unsafe { reader::reader_edit_fit(app.edit) },
                file: app.read_file(&app.home),
                disk: app.disk(),
                leaked: app.leaked(),
                strays: journal::list(&app.journals).iter().filter(|f| **f != app.journal_file() && std::fs::metadata(f).is_ok_and(|m| m.len() > 0)).count(),
            })
        })();
        Some(shown.map_err(|f: Failure| format!("{}: {}", f.name.unwrap_or_default(), f.message)))
    }

    fn close(&self, mut app: App, _ctx: &HostCtx) {
        app.end();
        for (d, e) in app.killed.drain(..) {
            unsafe {
                reader::reader_edit_end(e);
                reader::reader_close(d);
            }
        }
        chmod(&app.journals, 0o700);
        chmod(&app.docs, 0o700);
        let _ = std::fs::remove_dir_all(&app.dir);
    }
}

pub struct JournalTest;

const KINDS: [u32; 3] = [READER_MARKUP_SQUARE, READER_MARKUP_NOTE, READER_MARKUP_INK];

impl Test for JournalTest {
    type State = State;
    type Action = Action;

    fn info(&self) -> TestInfo {
        TestInfo {
            id: "edit-journal".into(),
            description: Some("Edits are never lost unless discarded: the phones' edit session through kills, torn journal writes, full disks, failed saves, files changed, moved or deleted, and encrypted documents".into()),
            max_steps: Some(30),
            bug: Some(BUG.into()),
            ..Default::default()
        }
    }

    fn hosts(&self) -> Hosts {
        Hosts::new().host(HOST, JournalHost)
    }

    fn state(&self) -> State {
        let f = FileM::fresh(&WIDTHS);
        State { base: f.clone(), file: Some(f), ..Default::default() }
    }

    fn choices(&self, w: &World<'_, State>) -> Vec<Choice<Action>> {
        let s = &*w.state;
        if !s.started {
            return [(false, false), (true, false), (false, true), (true, true)].map(|(encrypted, fd)| Choice::exact(Action::Setup { encrypted, fd })).into();
        }
        let mut c = Vec::new();
        for page in 0..WIDTHS.len() {
            for kind in KINDS {
                c.push(Choice::exact(Action::Edit(Mark { page, kind })).weight(3));
            }
        }
        c.push(Choice::exact(Action::EditDiskFull(Mark { page: 0, kind: READER_MARKUP_NOTE })));
        if !s.live.is_empty() {
            c.push(Choice::exact(Action::Undo).weight(3));
        }
        if !s.redo.is_empty() {
            c.push(Choice::exact(Action::Redo).weight(2));
        }
        c.push(Choice::exact(Action::Save).weight(2));
        c.push(Choice::exact(Action::SaveUnwritable));
        c.push(Choice::exact(Action::SaveAs));
        c.push(Choice::exact(Action::SaveAsUnwritable));
        if s.fit() == READER_FIT_CHANGED {
            c.push(Choice::exact(Action::SaveOver).weight(2));
        }
        c.push(Choice::exact(Action::Discard));
        if s.restartable() {
            for (end, torn) in [(false, false), (false, true), (true, false)] {
                c.push(Choice::exact(Action::Restart { end, torn, recover: true }).weight(2));
                // Discarding at the offer needs the file to show after: not from a journal alone.
                if s.file.is_some() && !s.from_journal {
                    c.push(Choice::exact(Action::Restart { end, torn, recover: false }));
                }
            }
        }
        c.push(Choice::exact(Action::Block(!s.blocked)));
        if s.file.is_some() && !s.from_journal {
            c.push(Choice::exact(Action::External(s.versions + 1)).weight(2));
            // A descriptor's file moved or deleted is the provider's to tell (the app's `gone`).
            if s.fd {
                c.push(Choice::exact(Action::Rekey));
            } else {
                c.push(Choice::exact(Action::Rename { tell: true }));
                c.push(Choice::exact(Action::Rename { tell: false }));
                c.push(Choice::exact(Action::Delete));
            }
        }
        c
    }

    fn act(&self, w: &mut World<'_, State>, action: Action) -> Result<(), Failure> {
        w.send(HOST, action);
        Ok(())
    }

    fn reply(&self, w: &mut World<'_, State>, sent: &Sent, reply: Value) -> Result<(), Failure> {
        let s = &mut *w.state;
        let action: Action = sent.decode()?;
        let r: Reply = serde_json::from_value(reply).map_err(|e| Failure::assert("reply", e.to_string()))?;
        s.started = true;
        let ok = ReaderStatus::Ok as i32;
        let fit = s.fit();
        // Whether the session's history changed (so the journal was written, or removed).
        let mut wrote = false;
        // The status the call must give, and whether it may write the session's file.
        let (want, may_write) = match &action {
            Action::Setup { encrypted, fd } => {
                (s.encrypted, s.fd) = (*encrypted, *fd);
                (ok, true)
            }
            Action::Edit(m) | Action::EditDiskFull(m) => {
                s.live.push(*m);
                s.redo.clear();
                wrote = true;
                (ok, false)
            }
            Action::Undo => {
                let m = s.live.pop().ok_or_else(|| Failure::assert("undo-offered", "nothing to undo"))?;
                s.redo.push(m);
                wrote = true;
                (ok, false)
            }
            Action::Redo => {
                let m = s.redo.pop().ok_or_else(|| Failure::assert("redo-offered", "nothing to redo"))?;
                s.live.push(m);
                wrote = true;
                (ok, false)
            }
            Action::Save | Action::SaveUnwritable | Action::SaveOver => {
                let want = match (fit, &action) {
                    (READER_FIT_MISSING, _) => ReaderStatus::Gone,
                    (READER_FIT_CHANGED, Action::Save | Action::SaveUnwritable) => ReaderStatus::Changed,
                    (_, Action::SaveUnwritable) => ReaderStatus::Io,
                    _ => ReaderStatus::Ok,
                } as i32;
                // Through a descriptor the file is written in place: the base is kept first, and
                // where it can't be (the journal folder unwritable, none kept for these bytes yet)
                // the save is refused, nothing written.
                let kept = s.journal.as_ref().is_some_and(|j| j.0 == s.base);
                let refused = want == ok && s.fd && s.blocked && !kept && r.status == ReaderStatus::Io as i32;
                if want == ok && !refused {
                    let saved = s.base.with(&s.live);
                    (s.base, s.file) = (saved.clone(), Some(saved));
                    s.live.clear();
                    s.redo.clear();
                    wrote = true;
                }
                (if refused { r.status } else { want }, want == ok && !refused)
            }
            Action::SaveAs => {
                let saved = s.base.with(&s.live);
                (s.base, s.file) = (saved.clone(), Some(saved));
                s.live.clear();
                s.redo.clear();
                s.from_journal = false;
                // A new key: no journal yet.
                s.journal = None;
                (ok, false)
            }
            Action::SaveAsUnwritable => (ReaderStatus::Io as i32, false),
            Action::Discard => {
                s.live.clear();
                s.redo.clear();
                if fit == READER_FIT_CHANGED {
                    s.base = s.file.clone().unwrap_or_default();
                }
                s.journal = None;
                (ok, false)
            }
            Action::Restart { recover, .. } => {
                let (offered, said) = r.restart.ok_or_else(|| Failure::assert("restart-reply", "no offer"))?;
                let found = s.journal.clone().filter(|j| !j.1.is_empty());
                // Whether the journal was there, the file is what the person expects.
                let begun_from_journal = s.file.is_none() || s.from_journal;
                let fit = match (&found, &s.file) {
                    (_, None) => READER_FIT_MISSING,
                    _ if s.from_journal => READER_FIT_MISSING,
                    (Some(j), Some(f)) if j.0 != *f => READER_FIT_CHANGED,
                    _ => READER_FIT_SAME,
                };
                let n = found.as_ref().map_or(0, |j| j.1.len());
                if s.encrypted {
                    // A sealed journal's offer counts its records: some whenever there are edits.
                    expect_eq!("restart-offers-edits", offered > 0, n > 0);
                } else {
                    expect_eq!("restart-offers-every-journaled-edit", offered as usize, n);
                }
                if found.is_some() {
                    expect_eq!("restart-fit", said, fit);
                }
                s.redo.clear();
                s.from_journal = begun_from_journal;
                match (found, recover) {
                    (Some((base, edits)), true) => {
                        s.base = base;
                        s.live = edits;
                    }
                    (_, _) => {
                        s.base = s.file.clone().unwrap_or_else(|| s.base.clone());
                        s.live.clear();
                        if !*recover {
                            s.journal = None;
                        }
                    }
                }
                (ok, false)
            }
            Action::Block(on) => {
                s.blocked = *on;
                (ok, false)
            }
            Action::External(n) => {
                s.versions = *n;
                s.file = Some(variant(*n));
                (ok, true)
            }
            Action::Rename { tell } => {
                if !tell {
                    s.file = None;
                }
                (ok, true)
            }
            Action::Delete => {
                s.file = None;
                (ok, true)
            }
            Action::Rekey => {
                // With edits the journal moves, written whole: refused where its folder can't be
                // written (all of it left under the old key).
                if !s.live.is_empty() {
                    if s.blocked {
                        (ReaderStatus::Io as i32, true)
                    } else {
                        s.journal = Some((s.base.clone(), s.live.clone()));
                        (ok, true)
                    }
                } else {
                    (ok, true)
                }
            }
        };
        expect_eq!("status", r.status, want);
        if r.file_changed && !may_write {
            return Err(Failure::assert("file-written-only-by-a-save", format!("{action:?} changed the file")));
        }
        // The journal on disk: the edits when the session says they're journaled; otherwise what
        // was journaled before, untouched, and only because the disk or folder was made to fail.
        if wrote || matches!(action, Action::Restart { recover: true, .. }) {
            if s.live.is_empty() {
                s.journal = None;
            } else if r.journaled {
                s.journal = Some((s.base.clone(), s.live.clone()));
            } else if !(s.blocked || matches!(action, Action::EditDiskFull(_))) {
                return Err(Failure::assert("journaled", format!("{action:?} wasn't journaled, and nothing made it fail")));
            }
        }

        Ok(())
    }

    fn check(&self, w: &World<'_, State>) -> Result<(), Failure> {
        let s = &*w.state;
        let shown: Result<Shown, String> = serde_json::from_value(w.snapshot(HOST).cloned().unwrap_or_default()).map_err(|e| Failure::assert("snapshot", e.to_string()))?;
        let app = shown.map_err(|e| Failure::assert("read-session", e))?;
        expect_eq!("session-shows-base-with-edits", app.shown, s.base.with(&s.live));
        expect_eq!("unsaved", app.unsaved, !s.live.is_empty());
        expect_eq!("can-undo", app.can_undo, !s.live.is_empty());
        expect_eq!("can-redo", app.can_redo, !s.redo.is_empty());
        expect_eq!("fit", app.fit, s.fit());
        let file = app.file.transpose().map_err(|e| Failure::assert("read-file", e))?;
        if !s.from_journal {
            expect_eq!("file-on-disk", file, s.file);
        }
        let disk = app.disk.map_err(|e| Failure::assert("read-journal", e))?;
        let disk = disk.filter(|d| !d.edits.is_empty() || d.sealed);
        match (&s.journal, disk) {
            (None, None) => {}
            (Some((_, edits)), None) if edits.is_empty() => {}
            (Some((base, edits)), Some(d)) => {
                expect_eq!("journal-edits", &d.edits, edits);
                expect_eq!("journal-base", d.base.as_ref(), Some(base));
                expect_eq!("journal-sealed", d.sealed, s.encrypted);
            }
            (want, got) => return Err(Failure::mismatch("journal-on-disk", format!("{want:?}"), format!("{got:?}"))),
        }
        expect_eq!("no-journal-left-behind", app.strays, 0);
        if s.encrypted && app.leaked {
            return Err(Failure::assert("sealed", "an encrypted document's note is in the clear in the journal folder"));
        }
        Ok(())
    }
}

pub fn tests() -> Vec<Box<dyn ErasedTest>> {
    vec![Box::new(JournalTest)]
}