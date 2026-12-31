//! Files on disk, by their paths (the `fs` feature).

use crate::app::App;
use reader_core::{Document, Result};
use reader_ops::Bytes;
use reader_ops::edit::compress::{Failed, Level, Reduced, Targeted};
use reader_ops::edit::{EditDoc, SaveOptions, SaveReport};
use rune::{El, FileDialogOptions, Tx};
use std::cell::RefCell;
use std::path::{Path, PathBuf};

/// Where a save goes.
pub type Target = PathBuf;

/// Folders are real directories on disk (the web build exports a ZIP instead).
pub const SUPPORTS_FOLDERS: bool = true;

/// The file at `path`, whole.
pub fn read(path: &Path) -> std::io::Result<Vec<u8>> {
    let _scope = super::acquire_scope(path);
    std::fs::read(path)
}

pub fn read_text(path: &Path) -> std::io::Result<String> {
    let _scope = super::acquire_scope(path);
    std::fs::read_to_string(path)
}

pub fn bytes(path: &Path) -> Result<Bytes> {
    let _scope = super::acquire_scope(path);
    Bytes::open(path)
}

pub fn open_document(path: &Path, password: Option<&str>) -> Result<Document> {
    let _scope = super::acquire_scope(path);
    Document::open_with_password(path, password)
}

/// Tabs up to this size are copied into memory on open so an in-place rewrite or truncation by
/// another app (such as a typesetter) cannot fault a mapping on Unix or fail with
/// `ERROR_USER_MAPPED_FILE` on Windows. Larger files are memory-mapped through `Document::open_file`
/// so large PDFs do not consume their full file size in private RAM or pay a full-file copy on open.
pub(crate) const TAB_COPY_MAX: u64 = 64 << 20;

/// Trailing bytes inspected to verify `%%EOF` on a large mapped file without reading the whole file
/// (matching the last-1024-byte trailer window in PDF 1.7 Appendix H and `hayro`).
const EOF_TAIL_LEN: u64 = 1024;

fn read_exact_file(file: std::fs::File, len: u64) -> std::io::Result<Vec<u8>> {
    use std::io::{ErrorKind, Read};
    let mut bytes = Vec::new();
    bytes.try_reserve_exact(usize::try_from(len).map_err(|_| ErrorKind::FileTooLarge)?).map_err(|_| ErrorKind::OutOfMemory)?;
    file.take(len).read_to_end(&mut bytes)?;
    if bytes.len() as u64 != len {
        return Err(ErrorKind::UnexpectedEof.into());
    }
    Ok(bytes)
}

pub(crate) fn open_tab(path: &Path, password: Option<&str>) -> Result<Document> {
    open_tab_with_limit(path, password, false, TAB_COPY_MAX)
}

/// Like `open_tab`, but requires a trailing `%%EOF` marker so an interrupted rewrite is rejected
/// with `InvalidPdf` instead of opening via repair during live reload.
pub(crate) fn open_tab_complete(path: &Path, password: Option<&str>) -> Result<Document> {
    open_tab_with_limit(path, password, true, TAB_COPY_MAX)
}

pub(crate) fn open_tab_with_limit(path: &Path, password: Option<&str>, require_eof: bool, copy_max: u64) -> Result<Document> {
    use std::io::{ErrorKind, Read, Seek, SeekFrom};
    let _scope = super::acquire_scope(path);
    let io = |e: std::io::Error| reader_core::Error::new(reader_core::ErrorKind::Io, format!("{}: {e}", path.display()));
    let mut file = reader_ops::pdf::durable::open_nofollow(path).map_err(io)?;
    let len = file.metadata().map_err(io)?.len();
    let file_name = path.file_name().and_then(|n| n.to_str());
    if len <= copy_max {
        let bytes = read_exact_file(file, len).map_err(io)?;
        if require_eof
            && !bytes.trim_ascii_end().ends_with(b"%%EOF")
            && (super::has_pdf_header(&bytes)
                || (reader_core::FormatRegistry::global().probe_bytes(&bytes, file_name).is_none()
                    && file_name.and_then(super::registered_format_for_name).is_none()))
        {
            return Err(reader_core::Error::new(reader_core::ErrorKind::InvalidPdf, "missing %%EOF trailer"));
        }
        return Document::from_bytes_named(bytes, file_name, password);
    }
    if require_eof {
        let registry = reader_core::FormatRegistry::global();
        let mut skip_eof = false;
        if !registry.is_empty() {
            let mut head = vec![0u8; super::PDF_HEADER_SNIFF_LEN];
            let n = file.read(&mut head).map_err(io)?;
            if !super::has_pdf_header(&head[..n])
                && (registry.probe_bytes(&head[..n], file_name).is_some() || file_name.and_then(super::registered_format_for_name).is_some())
            {
                skip_eof = true;
            }
        }
        if !skip_eof {
            let tail_start = len.saturating_sub(EOF_TAIL_LEN);
            let expect = (len - tail_start) as usize;
            file.seek(SeekFrom::Start(tail_start)).map_err(io)?;
            let mut tail = Vec::with_capacity(expect);
            file.by_ref().take(expect as u64).read_to_end(&mut tail).map_err(io)?;
            if tail.len() != expect || file.metadata().map_err(io)?.len() != len {
                return Err(io(std::io::Error::from(ErrorKind::UnexpectedEof)));
            }
            if !tail.trim_ascii_end().ends_with(b"%%EOF") {
                return Err(reader_core::Error::new(reader_core::ErrorKind::InvalidPdf, "missing %%EOF trailer"));
            }
        }
    }
    Document::open_file(file, &path.display().to_string(), password)
}

/// Quick inspection of `path`'s leading bytes to classify an open failure.
pub fn probe(path: &Path) -> super::Probe {
    use std::io::{ErrorKind, Read};
    let _scope = super::acquire_scope(path);
    match std::fs::metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => return super::Probe::Missing,
        Err(e) if e.kind() == ErrorKind::PermissionDenied => return super::Probe::Denied,
        Ok(m) if m.is_dir() => return super::Probe::Folder,
        Ok(m) if m.len() == 0 => return super::Probe::Empty,
        _ => {}
    }
    let mut head = [0u8; super::PDF_HEADER_SNIFF_LEN];
    match std::fs::File::open(path).and_then(|mut f| f.read(&mut head)) {
        Err(e) if e.kind() == ErrorKind::PermissionDenied => super::Probe::Denied,
        Err(_) => super::Probe::Unreadable,
        Ok(0) => super::Probe::Empty,
        Ok(n) if super::has_pdf_header(&head[..n]) => super::Probe::Pdf,
        Ok(n) => {
            let name = path.file_name().and_then(|n| n.to_str());
            if let Some((meta, _)) = reader_core::FormatRegistry::global().probe_bytes(&head[..n], name) {
                super::Probe::Document(meta.id)
            } else if let Some(meta) = name.and_then(super::registered_format_for_name) {
                super::Probe::Document(meta.id)
            } else {
                super::Probe::NotPdf
            }
        }
    }
}

/// `EditDoc::save`: written beside `path`, read back, renamed over it.
pub fn save_doc(doc: &EditDoc, path: &Path, in_place: bool, o: &SaveOptions) -> Result<SaveReport> {
    let _scope = super::acquire_scope(path);
    let result = doc.save(path, in_place, o);
    if result.is_ok() {
        super::remember_scope(path);
    }
    result
}

/// `compress::reduce`: `doc` reduced at `level`, written to `to` and checked.
pub fn reduce(doc: &EditDoc, level: Level, to: &Path, cancel: &reader_core::CancelToken) -> std::result::Result<Reduced, Failed> {
    let _scope = super::acquire_scope(to);
    let r = reader_ops::edit::compress::reduce(doc, level, to, cancel);
    if r.is_ok() { super::remember_scope(to); }
    r
}

/// `compress::reduce_to_target`: `doc` reduced as finely as fits in `max_bytes`, written to `to` and checked.
pub fn reduce_to_target(doc: &EditDoc, max_bytes: u64, to: &Path, cancel: &reader_core::CancelToken) -> std::result::Result<Targeted, Failed> {
    let _scope = super::acquire_scope(to);
    let r = reader_ops::edit::compress::reduce_to_target(doc, max_bytes, to, cancel);
    if r.is_ok() { super::remember_scope(to); }
    r
}

/// `compress::reduce_with_options`: `doc` reduced at `level` (optionally linearized), written to `to` and checked.
pub fn reduce_with_options(doc: &EditDoc, level: Level, linearize: bool, to: &Path, cancel: &reader_core::CancelToken) -> std::result::Result<Reduced, Failed> {
    let _scope = super::acquire_scope(to);
    let r = reader_ops::edit::compress::reduce_with_options(doc, level, linearize, to, cancel);
    if r.is_ok() { super::remember_scope(to); }
    r
}

/// `compress::reduce_to_target_with_options`: `doc` reduced as finely as fits in `max_bytes` (optionally linearized), written to `to` and checked.
pub fn reduce_to_target_with_options(doc: &EditDoc, max_bytes: u64, linearize: bool, to: &Path, cancel: &reader_core::CancelToken) -> std::result::Result<Targeted, Failed> {
    let _scope = super::acquire_scope(to);
    let r = reader_ops::edit::compress::reduce_to_target_with_options(doc, max_bytes, linearize, to, cancel);
    if r.is_ok() { super::remember_scope(to); }
    r
}

pub fn temp_beside(path: &Path, tag: &str) -> PathBuf {
    let _scope = super::acquire_scope(path);
    reader_ops::pdf::durable::temp_beside(path, tag)
}

pub fn replace(from: &Path, to: &Path) -> std::io::Result<()> {
    let _scope_from = super::acquire_scope(from);
    let _scope_to = super::acquire_scope(to);
    let r = reader_ops::pdf::durable::replace(from, to);
    if r.is_ok() {
        super::remember_scope(to);
    }
    r
}

/// Rename…: never over another file, though one made between the check and the rename could be.
/// `to` may be `from` itself in other letter case (a case-insensitive disk): the same inode, as
/// macOS's realpath keeps the case it's given.
pub fn rename_file(from: &Path, to: &Path) -> std::io::Result<()> {
    let _scopes = (super::acquire_scope(from), super::acquire_scope(to));
    #[cfg(unix)]
    let same = || {
        use std::os::unix::fs::MetadataExt;
        matches!((from.symlink_metadata(), to.symlink_metadata()), (Ok(a), Ok(b)) if (a.dev(), a.ino()) == (b.dev(), b.ino()))
    };
    #[cfg(not(unix))]
    let same = || super::same_file(from, to);
    if to.symlink_metadata().is_ok() && !same() {
        return Err(std::io::ErrorKind::AlreadyExists.into());
    }
    std::fs::rename(from, to)
}

pub fn remove(path: &Path) {
    let _scope = super::acquire_scope(path);
    reader_ops::pdf::durable::remove_temp(path);
}

/// A file picked only to be read, once read: the person's file, left as it is.
pub fn release(_path: &Path) {}

/// `bytes` as the file at `target`: a new file beside it (never through anything planted
/// there), renamed over it.
pub fn write(target: &Target, bytes: &[u8]) -> std::result::Result<(), String> {
    let _scope = super::acquire_scope(target);
    let (temp, mut f) = reader_ops::pdf::durable::create_beside(target, "export").map_err(|e| e.to_string())?;
    let result = std::io::Write::write_all(&mut f, bytes)
        .and_then(|_| reader_ops::pdf::durable::sync_file(&f))
        .and_then(|_| {
            drop(f);
            reader_ops::pdf::durable::replace(&temp, target)
        })
        .map_err(|e| {
            reader_ops::pdf::durable::remove_temp(&temp);
            e.to_string()
        });
    if result.is_ok() {
        super::remember_scope(target);
    }
    result
}

/// `bytes` written to `target`, reporting the result on the UI thread at the next `poll`.
pub fn write_target(target: &Target, bytes: Vec<u8>, on_done: impl FnOnce(&mut App, std::result::Result<(), String>) + 'static) {
    let result = write(target, &bytes);
    if let Err(e) = &result {
        tracing::warn!("can't write {}: {e}", name(target));
    }
    WRITTEN.with(|w| w.borrow_mut().push((result, Box::new(on_done))));
}

type WriteCallback = Box<dyn FnOnce(&mut App, std::result::Result<(), String>)>;

thread_local! {
    /// Completed writes waiting for `poll` to hand their outcome to the UI thread's callback.
    static WRITTEN: RefCell<Vec<(std::result::Result<(), String>, WriteCallback)>> = const { RefCell::new(Vec::new()) };
}

/// The file at `from` (one of `temp_beside`'s) moved to `target`: renamed; on another volume,
/// copied beside it first and renamed from there, so `target` is never half written. The path
/// that stands for it.
pub fn put(from: &Path, target: &Target) -> std::io::Result<PathBuf> {
    let _scope_from = super::acquire_scope(from);
    let _scope_to = super::acquire_scope(target);
    reader_ops::pdf::durable::replace(from, target).or_else(|_| {
        let (near, mut f) = reader_ops::pdf::durable::create_beside(target, "copy")?;
        let r = std::fs::File::open(from).and_then(|mut from| std::io::copy(&mut from, &mut f)).and_then(|_| reader_ops::pdf::durable::sync_file(&f)).and_then(|_| {
            drop(f);
            reader_ops::pdf::durable::replace(&near, target)
        });
        if r.is_err() {
            reader_ops::pdf::durable::remove_temp(&near);
        }
        r
    })?;
    super::remember_scope(target);
    Ok(target.clone())
}

/// A repaired document's copy (`reader_ops::edit::repair::write`).
pub fn write_repaired(doc: &EditDoc, path: &Path, in_place: bool) -> Result<SaveReport> {
    let _scope = super::acquire_scope(path);
    let result = reader_ops::edit::repair::write(doc, path, in_place);
    if result.is_ok() {
        super::remember_scope(path);
    }
    result
}

/// How the target is named in messages.
pub fn name(target: &Target) -> String {
    target.display().to_string()
}

/// The target's file name alone.
pub fn file_name(target: &Target) -> String {
    target.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default()
}

/// A file on disk is always somewhere saves can go.
pub fn has_place(_path: &Path) -> bool {
    true
}

/// How many of `names` already exist in `dir`.
pub fn existing_in_folder(dir: &Path, names: &[String]) -> usize {
    let _scope = super::acquire_scope(dir);
    names.iter().filter(|name| dir.join(name.as_str()).exists()).count()
}

/// `bytes` written durably to `name` inside `dir`. `name` must be a single normal file name.
pub fn write_in_folder(dir: &Path, name: &str, bytes: &[u8]) -> std::result::Result<(), String> {
    let _scope = super::acquire_scope(dir);
    let mut parts = Path::new(name).components();
    let valid = !name.is_empty()
        && !name.contains('/')
        && !name.contains('\\')
        && !name.contains("..")
        && matches!(parts.next(), Some(std::path::Component::Normal(_)))
        && parts.next().is_none();
    if !valid {
        return Err(format!("invalid file name: {name}"));
    }
    write(&dir.join(name), bytes)
}

/// Reveal `dir` in the system's file manager, without blocking.
pub fn open_folder_in_shell(dir: &Path) {
    #[cfg(all(target_os = "macos", feature = "mas"))]
    {
        let _scope = super::acquire_scope(dir);
        if let Some(s) = dir.to_str() {
            let url = objc2_foundation::NSURL::fileURLWithPath_isDirectory(&objc2_foundation::NSString::from_str(s), true);
            if !objc2_app_kit::NSWorkspace::sharedWorkspace().openURL(&url) {
                tracing::warn!("can't open folder {}", dir.display());
            }
        }
    }
    #[cfg(not(all(target_os = "macos", feature = "mas")))]
    {
        #[cfg(target_os = "macos")]
        let mut cmd = std::process::Command::new("open");
        #[cfg(windows)]
        let mut cmd = std::process::Command::new("explorer");
        #[cfg(not(any(target_os = "macos", windows)))]
        let mut cmd = std::process::Command::new("xdg-open");
        if let Err(e) = cmd.arg(dir).spawn() {
            tracing::warn!("can't open folder {}: {e}", dir.display());
        }
    }
}

/// An untitled document's first save asks where (only the browser's Google Drive knows already).
pub fn new_place(_path: &Path) -> bool {
    false
}

/// The target's file, standing for the document saved there.
pub fn path_of(target: &Target) -> PathBuf {
    target.clone()
}

/// Windows' own recent files (Quick access, the jump list) learn of no file chosen here while
/// the app keeps none itself (recents.rs). Elsewhere the flag does nothing.
fn recents(mut options: FileDialogOptions) -> FileDialogOptions {
    options.add_to_recent &= crate::recents::enabled();
    options
}

/// The system's Save dialog; `then` on every outcome, with `None` when cancelled or failed.
pub fn ask_save_result(tx: &mut Tx, options: FileDialogOptions, then: impl FnOnce(&mut App, Option<Target>, &mut Tx) + 'static) {
    tx.save_file(recents(options), move |s: &mut App, result, tx| {
        let target = result.ok().flatten();
        if let Some(path) = &target {
            super::remember_scope(path);
        }
        then(s, target, tx);
    });
}

/// The system's Save dialog; `then` when a place was chosen.
pub fn ask_save(tx: &mut Tx, options: FileDialogOptions, then: impl FnOnce(&mut App, Target, &mut Tx) + 'static) {
    ask_save_result(tx, options, move |s, target, tx| {
        if let Some(target) = target {
            then(s, target, tx);
        }
    });
}

/// The system's folder picker; `then` when a folder was chosen.
pub fn ask_folder(tx: &mut Tx, options: FileDialogOptions, then: impl FnOnce(&mut App, PathBuf, &mut Tx) + 'static) {
    tx.open_folder(recents(options), move |s: &mut App, result, tx| {
        if let Ok(Some(path)) = result {
            super::remember_scope(&path);
            then(s, path, tx);
        }
    });
}

/// Whether `path` is a PDF candidate on disk: either it ends in `.pdf` (case-insensitive) or
/// its first 1024 bytes contain a `%PDF-` header.
pub fn is_pdf_file(path: &Path) -> bool {
    super::has_pdf_extension(&path.to_string_lossy()) || matches!(probe(path), super::Probe::Pdf)
}

/// Whether `path` is a document this reader may open: a PDF by name or header, a registered
/// format's extension, or bytes a plugin recognises.
pub fn is_document_file(path: &Path) -> bool {
    let _scope = super::acquire_scope(path);
    let name = path.to_string_lossy();
    super::has_pdf_extension(&name)
        || path.extension().and_then(|e| e.to_str()).is_some_and(|ext| reader_core::FormatRegistry::global().has_extension(ext, false))
        || matches!(probe(path), super::Probe::Pdf | super::Probe::Document(_))
}

/// The system's Open dialog; `then` with the files chosen (none when it was cancelled).
pub fn ask_open(tx: &mut Tx, options: FileDialogOptions, then: impl FnOnce(&mut App, Vec<PathBuf>, &mut Tx) + 'static) {
    tx.open_files(recents(super::native_open_options(options)), move |s: &mut App, result, tx| {
        let files = result.ok().flatten().unwrap_or_default();
        for p in &files {
            super::remember_scope(p);
        }
        then(s, files, tx);
    });
}

/// Files dropped on the window come by path (`on_drop_files`, in main.rs).
pub fn drop_target(root: El) -> El {
    root
}

pub fn poll(s: &mut App, tx: &mut Tx) -> bool {
    let written = WRITTEN.with(|w| std::mem::take(&mut *w.borrow_mut()));
    let any = !written.is_empty();
    for (result, on_done) in written {
        on_done(s, result);
    }
    any | super::watch::poll(s, tx)
}
