//! Where documents come from and go to.
//!
//! With the `fs` feature, files on disk by their paths, as ever: copied into snapshots for small
//! tabs and memory-mapped when large, saved beside the target and renamed over it, chosen in the
//! system's dialogs (`disk`). Without it (the browser), files arrive as handles from the browser's
//! file picker or a drop and are held in memory under a name that stands in for their path; a save
//! goes back through the browser's save picker, or as a download (`memory`). The rest of the app
//! goes through these and doesn't know which.

use crate::app::App;
use rune::{FileDialogOptions, Tx};
use std::path::Path;

/// A save dialog can return the open document itself, including through a link or `..`.
#[cfg(any(feature = "fs", feature = "printing"))]
pub fn same_file(a: &Path, b: &Path) -> bool {
    a == b || matches!((a.canonicalize(), b.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

/// Export a document or an image from it without replacing the document itself.
pub fn ask_export(s: &App, tx: &mut Tx, options: FileDialogOptions, then: impl FnOnce(&mut App, Result<Target, String>) + 'static) {
    let Some(tab) = s.tab() else { return };
    let id = tab.id;
    ask_save(tx, options, move |s, target, _| {
        let Some(tab) = s.tab() else { return };
        if tab.id != id {
            return;
        }
        #[cfg(feature = "fs")]
        if same_file(&target, &tab.path) {
            return then(s, Err(reader_i18n::t::print_same_file().into()));
        }
        then(s, Ok(target));
    });
}

/// Save an already rendered export and report its file name or the error to display.
pub fn export_bytes(s: &App, tx: &mut Tx, options: FileDialogOptions, bytes: Vec<u8>, failed: String, done: impl FnOnce(&mut App, Result<String, String>) + 'static) {
    ask_export(s, tx, options, move |s, result| {
        let target = match result {
            Ok(target) => target,
            Err(e) => return done(s, Err(e)),
        };
        let name = file_name(&target);
        write_target(&target, bytes, move |s, result| done(s, result.map(|()| name).map_err(|_| failed)));
    });
}

/// Number of leading bytes inspected for the `%PDF-` header (per ISO 32000-1, the header may
/// appear anywhere within the first 1024 bytes of a PDF file).
pub const PDF_HEADER_SNIFF_LEN: usize = 1024;

/// What a quick look at a file's start finds, for classifying an open failure (`chrome::Failure`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Probe {
    Missing,
    Denied,
    Folder,
    Empty,
    NotPdf,
    Pdf,
    /// A registered built-in format's file (EPUB, DjVu, OFD or a plugin's own).
    Document(reader_core::FormatId),
    Unreadable,
}

/// Whether `name` ends with `.pdf` (ASCII case-insensitive).
pub fn has_pdf_extension(name: &str) -> bool {
    Path::new(name).extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// Whether `bytes` contains a `%PDF-` header within the first [`PDF_HEADER_SNIFF_LEN`] bytes.
pub fn has_pdf_header(bytes: &[u8]) -> bool {
    let n = bytes.len().min(PDF_HEADER_SNIFF_LEN);
    bytes[..n].windows(5).any(|w| w == b"%PDF-")
}

/// Whether a file named `name` with leading bytes `head` should be accepted as a PDF candidate:
/// either its filename ends in `.pdf` or its content starts with a `%PDF-` header within the
/// first 1024 bytes.
pub fn is_pdf_candidate(name: &str, head: &[u8]) -> bool {
    has_pdf_extension(name) || has_pdf_header(head)
}

/// Whether a file named `name` with leading bytes `head` is a document this reader may open:
/// a PDF, a registered format's extension, or bytes a format plugin recognises. Disabled formats
/// still count so they open the honest off notice with its one-click enable.
pub fn is_document_candidate(name: &str, head: &[u8]) -> bool {
    if is_pdf_candidate(name, head) {
        return true;
    }
    let registry = reader_core::FormatRegistry::global();
    if registry.probe_bytes(head, Some(name)).is_some() {
        return true;
    }
    registry.accepts_path(Path::new(name), false)
}

/// The registered format owning `name`'s extension, if any (PDF is built in, not a plugin format).
pub fn registered_format_for_name(name: &str) -> Option<&'static reader_core::FormatMeta> {
    let ext = Path::new(name).extension().and_then(|e| e.to_str())?;
    reader_core::FormatRegistry::global().find_by_extension(ext).map(|(meta, _)| meta)
}

/// Ensure a suggested save filename ends with `.pdf` without doubling an existing `.pdf` suffix
/// (ASCII case-insensitive), so saving an opened extensionless PDF proposes `<name>.pdf`.
pub fn pdf_file_name(name: &str) -> String {
    if name.is_empty() || has_pdf_extension(name) {
        name.to_string()
    } else {
        format!("{name}.pdf")
    }
}

fn is_pdf_filter_entry(raw: &str) -> bool {
    let s = raw.trim();
    s.eq_ignore_ascii_case("application/pdf") || s.trim_start_matches(['*', '.']).eq_ignore_ascii_case("pdf")
}

fn is_document_filter_entry(raw: &str) -> bool {
    if is_pdf_filter_entry(raw) {
        return true;
    }
    let s = raw.trim();
    let registry = reader_core::FormatRegistry::global();
    if registry.find_by_mime(s).is_some() {
        return true;
    }
    let ext = s.trim_start_matches(['*', '.']);
    registry.has_extension(ext, false)
}

/// Whether every filter entry in `options` is a PDF filter (and at least one entry is present).
pub fn is_pdf_only_options(options: &rune::FileDialogOptions) -> bool {
    let mut any = false;
    for (_, exts) in &options.filters {
        for raw in exts {
            any = true;
            if !is_pdf_filter_entry(raw) {
                return false;
            }
        }
    }
    any
}

/// Whether every filter entry in `options` names a document this reader opens (a PDF filter or a
/// registered format's extension or MIME type) and at least one entry is present.
pub fn is_document_only_options(options: &rune::FileDialogOptions) -> bool {
    let mut any = false;
    for (_, exts) in &options.filters {
        for raw in exts {
            any = true;
            if !is_document_filter_entry(raw) {
                return false;
            }
        }
    }
    any
}

/// Options for the system's Open dialog: PDF only while no built-in format is enabled, else a
/// leading Documents filter holding every enabled format's extensions (PDFs and EPUBs together on
/// Windows and Linux by default), then PDF and one filter per enabled format. Rune's
/// `FileDialogOptions` has no multiple-selection flag (that comes from `Tx::open_files` /
/// `Tx::pick_files`), so `_multiple` is unused here.
pub fn open_document_options(_multiple: bool) -> rune::FileDialogOptions {
    let registry = reader_core::FormatRegistry::global();
    let enabled = registry.enabled_meta();
    if enabled.is_empty() {
        return rune::FileDialogOptions { title: reader_i18n::t::open_dialog_title().into(), ..Default::default() }
            .filter("PDF", &["pdf"]);
    }
    let options = rune::FileDialogOptions { title: reader_i18n::t::open_dialog_title_document().into(), ..Default::default() }
        .filter(reader_i18n::t::open_filter_documents(), &registry.enabled_extensions())
        .filter("PDF", &["pdf"]);
    enabled
        .iter()
        .filter(|meta| !meta.id.is_pdf() && !meta.extensions.is_empty())
        .fold(options, |o, meta| o.filter(meta.display_name, meta.extensions))
}

fn accepts_pdf(options: &rune::FileDialogOptions) -> bool {
    options.filters.iter().any(|(_, exts)| exts.iter().any(|raw| is_pdf_filter_entry(raw)))
}

fn has_wildcard_filter(options: &rune::FileDialogOptions) -> bool {
    options.filters.iter().any(|(_, exts)| exts.iter().any(|raw| matches!(raw.trim(), "*" | "*.*" | "*/*")))
}

/// On desktop native open dialogs, append a wildcard (`"*"`) filter whenever the dialog accepts
/// PDFs (including document dialogs that also list registered formats) so extensionless PDF files
/// remain selectable across every OS: macOS `NSOpenPanel` lifts its strict extension filter, while
/// Windows (`*.*`) and Linux's XDG portal (`*`) keep PDF as the default filter and expose an
/// all-files fallback in the format menu.
pub fn native_open_options(mut options: rune::FileDialogOptions) -> rune::FileDialogOptions {
    if accepts_pdf(&options) && !has_wildcard_filter(&options) {
        options = options.filter("", &["*"]);
    }
    options
}

/// On macOS browsers, `<input type="file" accept=".pdf">` configures `NSOpenPanel` to grey out
/// PDF files that have no `.pdf` extension, and Rune's web bridge drops wildcard entries so adding
/// `"*"` still emits `accept=".pdf"`. Drop the filter on web open dialogs that accept PDFs
/// (including registered document formats) so extensionless PDFs remain selectable; non-documents
/// are still rejected cleanly on open.
pub fn web_open_options(mut options: rune::FileDialogOptions) -> rune::FileDialogOptions {
    if accepts_pdf(&options) {
        options.filters.clear();
    }
    options
}

/// Filter already-read files (such as PWA launch-queue files) for PDF intake: keep every file that
/// ends in `.pdf` or contains `%PDF-` within its first 1024 bytes. If none match, return the first
/// rejected file truncated to its sniffed header so the viewer displays a clear "not a PDF" error
/// without retaining a huge non-PDF payload in memory.
pub fn filter_pdf_intake(files: Vec<(String, Vec<u8>)>) -> Vec<(String, Vec<u8>)> {
    let mut accepted = Vec::new();
    let mut first_rejected: Option<(String, Vec<u8>)> = None;
    for (name, mut bytes) in files {
        if is_document_candidate(&name, &bytes) {
            accepted.push((name, bytes));
        } else if first_rejected.is_none() {
            bytes.truncate(PDF_HEADER_SNIFF_LEN);
            first_rejected = Some((name, bytes));
        }
    }
    if !accepted.is_empty() { accepted } else { first_rejected.into_iter().collect() }
}

#[cfg(feature = "fs")]
pub mod bookmarks;
#[cfg(feature = "fs")]
pub mod watch;
#[cfg(feature = "fs")]
mod disk;
#[cfg(feature = "fs")]
pub use bookmarks::{ScopeGuard, acquire as acquire_scope, forget as forget_scope, prune as prune_scopes, remember as remember_scope, remember_renamed as remember_renamed_scope, resolve_and_acquire as resolve_scope, save_if_dirty as flush_scopes};
#[cfg(feature = "fs")]
pub use disk::*;

#[cfg(not(feature = "fs"))]
mod memory;
#[cfg(not(feature = "fs"))]
pub use memory::*;

#[cfg(not(feature = "fs"))]
#[derive(Clone, Default, Debug)]
#[allow(dead_code)]
pub struct ScopeGuard(());

#[cfg(not(feature = "fs"))]
impl ScopeGuard {
    pub fn is_active(&self) -> bool {
        false
    }
}

#[cfg(not(feature = "fs"))]
pub fn acquire_scope(_path: &Path) -> ScopeGuard {
    ScopeGuard(())
}

#[cfg(not(feature = "fs"))]
pub fn resolve_scope(path: &Path) -> (std::path::PathBuf, ScopeGuard) {
    (path.to_path_buf(), ScopeGuard(()))
}

#[cfg(not(feature = "fs"))]
pub fn remember_scope(_path: &Path) {}

#[cfg(not(feature = "fs"))]
pub fn forget_scope(_path: &Path) {}

#[cfg(not(feature = "fs"))]
pub fn prune_scopes(_keep: &std::collections::HashSet<std::path::PathBuf>) {}

#[cfg(not(feature = "fs"))]
pub fn flush_scopes() {}

#[cfg(test)]
mod tests {
    use super::*;

    fn minimal_pdf() -> Vec<u8> {
        let mut out = Vec::new();
        out.extend_from_slice(b"%PDF-1.4\n");
        let o1 = out.len();
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        let o2 = out.len();
        out.extend_from_slice(b"2 0 obj\n<< /Type /Pages /Kids [3 0 R] /Count 1 >>\nendobj\n");
        let o3 = out.len();
        out.extend_from_slice(b"3 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] >>\nendobj\n");
        let xref = out.len();
        out.extend_from_slice(
            format!("xref\n0 4\n0000000000 65535 f \n{o1:010} 00000 n \n{o2:010} 00000 n \n{o3:010} 00000 n \ntrailer\n<< /Size 4 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes(),
        );
        out
    }

    #[test]
    fn extensionless_pdf_intake_sniffing_and_picker_options() {
        let pdf = minimal_pdf();

        // Extensionless valid PDF is accepted and opens cleanly through core.
        assert!(!has_pdf_extension("quarterly-report"));
        assert!(is_pdf_candidate("quarterly-report", &pdf));
        assert!(is_pdf_candidate("2026.04.report", &pdf));
        let doc = reader_core::Document::from_bytes(pdf.clone(), None).expect("extensionless pdf opens");
        assert_eq!(doc.page_count(), 1);

        // Leading preamble before %PDF- within first 1024 bytes is accepted; past 1024 is rejected.
        let mut with_preamble = vec![b' '; 512];
        with_preamble.extend_from_slice(&pdf);
        assert!(is_pdf_candidate("report-no-ext", &with_preamble));

        let mut past_limit = vec![b'x'; 1024];
        past_limit.extend_from_slice(&pdf);
        assert!(!is_pdf_candidate("report-no-ext", &past_limit));

        // Non-PDF garbage and empty files without .pdf extension are rejected.
        let garbage = vec![b'A'; 4096];
        assert!(!is_pdf_candidate("notes", &garbage));
        assert!(!is_pdf_candidate("empty", b""));
        assert!(reader_core::Document::from_bytes(garbage.clone(), None).is_err());

        // Mixed intake keeps extensionless PDF and skips non-PDF sidecars.
        let mixed = filter_pdf_intake(vec![("notes.txt".into(), b"hello".to_vec()), ("quarterly-report".into(), pdf.clone())]);
        assert_eq!(mixed.len(), 1);
        assert_eq!(mixed[0].0, "quarterly-report");
        assert_eq!(mixed[0].1, pdf);

        // Non-PDF-only intake returns the first rejected file truncated to 1024 bytes for error reporting.
        let rejected = filter_pdf_intake(vec![("blob".into(), garbage)]);
        assert_eq!(rejected.len(), 1);
        assert_eq!(rejected[0].0, "blob");
        assert_eq!(rejected[0].1.len(), PDF_HEADER_SNIFF_LEN);
        assert!(!has_pdf_header(&rejected[0].1));

        // Web picker strips PDF filters so macOS doesn't grey out extensionless PDFs, while keeping non-PDF filters.
        let pdf_opts = rune::FileDialogOptions::new().filter("PDF", &["pdf"]);
        assert!(is_pdf_only_options(&pdf_opts));
        assert!(web_open_options(pdf_opts).filters.is_empty());

        let stamp_opts = rune::FileDialogOptions::new().filter("Images", &["png", "jpg", "pdf"]);
        assert!(!is_pdf_only_options(&stamp_opts));
        assert!(web_open_options(stamp_opts).filters.is_empty());

        let toml_opts = rune::FileDialogOptions::new().filter("TOML", &["toml"]);
        assert!(!is_pdf_only_options(&toml_opts));
        assert_eq!(web_open_options(toml_opts.clone()).filters.len(), 1);

        // Native picker adds wildcard fallback for PDF dialogs without breaking default PDF filter or non-PDF dialogs.
        let native_pdf = native_open_options(rune::FileDialogOptions::new().filter("PDF", &["pdf"]));
        assert_eq!(native_pdf.filters.len(), 2);
        assert_eq!(native_pdf.filters[0].1, vec!["pdf"]);
        assert_eq!(native_pdf.filters[1].1, vec!["*"]);
        assert_eq!(native_open_options(native_pdf).filters.len(), 2);
        assert_eq!(native_open_options(toml_opts).filters.len(), 1);

        // Save filename helper appends .pdf for extensionless PDFs without doubling .pdf.
        assert_eq!(pdf_file_name("quarterly-report"), "quarterly-report.pdf");
        assert_eq!(pdf_file_name("2026.04.report"), "2026.04.report.pdf");
        assert_eq!(pdf_file_name("report.pdf"), "report.pdf");
        assert_eq!(pdf_file_name("REPORT.PDF"), "REPORT.PDF");
        assert_eq!(pdf_file_name(""), "");
    }

    #[cfg(feature = "fs")]
    #[test]
    fn desktop_opens_extensionless_pdf_and_rejects_non_pdf_cleanly() {
        let dir = std::env::temp_dir().join(format!("reader-extless-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let pdf_path = dir.join("quarterly-report");
        let bad_path = dir.join("not-a-pdf");
        std::fs::write(&pdf_path, minimal_pdf()).unwrap();
        std::fs::write(&bad_path, b"plain text, not a pdf").unwrap();

        assert!(is_pdf_file(&pdf_path));
        assert_eq!(probe(&pdf_path), Probe::Pdf);
        assert!(!is_pdf_file(&bad_path));
        assert_eq!(probe(&bad_path), Probe::NotPdf);

        let mut app = crate::app::init_headless();
        app.open_path(pdf_path.clone());
        let tab = app.tab().expect("extensionless pdf tab");
        assert!(tab.error.is_none(), "unexpected open error: {:?}", tab.error);
        assert_eq!(tab.doc.as_ref().expect("opened doc").page_count(), 1);
        assert_eq!(tab.title, "quarterly-report");

        app.open_path(bad_path.clone());
        let bad_tab = app.tab().expect("non-pdf tab");
        assert!(bad_tab.doc.is_none());
        assert_eq!(bad_tab.failure, Some(crate::chrome::Failure::NotPdf));

        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(feature = "fs")]
    fn pdf_with_unused_stream(pages: usize, stream_len: usize, marker: &[u8]) -> (Vec<u8>, usize) {
        let mut out = Vec::with_capacity(stream_len + 1024);
        out.extend_from_slice(b"%PDF-1.7\n");
        let mut offs = Vec::new();
        offs.push(out.len());
        out.extend_from_slice(b"1 0 obj\n<< /Type /Catalog /Pages 2 0 R >>\nendobj\n");
        offs.push(out.len());
        let kids: String = (0..pages).map(|i| format!("{} 0 R ", i + 3)).collect();
        out.extend_from_slice(format!("2 0 obj\n<< /Type /Pages /Kids [{kids}] /Count {pages} >>\nendobj\n").as_bytes());
        for i in 0..pages {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n<< /Type /Page /Parent 2 0 R /MediaBox [0 0 612 792] /Resources << >> >>\nendobj\n", i + 3).as_bytes());
        }
        let stream_obj = pages + 3;
        offs.push(out.len());
        out.extend_from_slice(format!("{stream_obj} 0 obj\n<< /Length {stream_len} >>\nstream\n").as_bytes());
        let marker_offset = out.len();
        out.extend_from_slice(marker);
        out.resize(marker_offset + stream_len, b' ');
        out.extend_from_slice(b"\nendstream\nendobj\n");
        let xref = out.len();
        let total = offs.len() + 1;
        out.extend_from_slice(format!("xref\n0 {total}\n0000000000 65535 f \n").as_bytes());
        for off in offs {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {total} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n").as_bytes());
        (out, marker_offset)
    }

    #[cfg(feature = "fs")]
    #[test]
    fn tab_open_copies_small_maps_large_and_preserves_reload_and_save() {
        use std::io::Write;

        const { assert!(TAB_COPY_MAX > reader_core::document::MAP_ABOVE); }

        let dir = std::env::temp_dir().join(format!("reader-tab-mem-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // 1. Small file (<= TAB_COPY_MAX): copied into owned memory, survives in-place truncation
        //    and overwrite without fault (#576).
        let small = dir.join("small.pdf");
        let (small_bytes, small_marker_off) = pdf_with_unused_stream(1, 1024, b"MARKER_OLD");
        std::fs::write(&small, &small_bytes).unwrap();
        let small_doc = open_tab(&small, None).expect("open small tab");
        let small_complete = open_tab_complete(&small, None).expect("open small complete");
        assert_eq!(small_doc.page_count(), 1);
        assert_eq!(small_complete.page_count(), 1);
        std::fs::OpenOptions::new().write(true).open(&small).unwrap().set_len(0).unwrap();
        std::fs::write(&small, b"not a pdf anymore").unwrap();
        let cancel = reader_core::CancelToken::new();
        let bmp = small_doc.render(&reader_core::RenderRequest::page(0, 1.0), &cancel).expect("small copied doc still renders after truncation");
        assert!(bmp.width > 0 && bmp.height > 0);
        assert_eq!(&small_doc.engine_file().unwrap().data().as_ref()[small_marker_off..small_marker_off + 10], b"MARKER_OLD");

        // 2. Large file (> copy_max, using MAP_ABOVE as copy_max with a ~4.1 MiB PDF so the test
        //    stays fast while exercising the real Document::open_file mmap path):
        let big = dir.join("big.pdf");
        let stream_len = reader_core::document::MAP_ABOVE as usize + 4096;
        let (big_bytes, big_marker_off) = pdf_with_unused_stream(1, stream_len, b"MARKER_OLD");
        std::fs::write(&big, &big_bytes).unwrap();
        let copy_max = reader_core::document::MAP_ABOVE;

        let big_doc = open_tab_with_limit(&big, None, false, copy_max).expect("open large mapped tab");
        assert_eq!(big_doc.page_count(), 1);

        // On Unix, page-cache coherence proves the large document is backed by an mmap rather than
        // a private Vec<u8> copy (same-length write in the unused stream, no truncation).
        #[cfg(unix)]
        {
            use std::io::{Seek, SeekFrom};
            let mut f = std::fs::OpenOptions::new().write(true).open(&big).unwrap();
            f.seek(SeekFrom::Start(big_marker_off as u64)).unwrap();
            f.write_all(b"MARKER_NEW").unwrap();
            drop(f);
            assert_eq!(
                &big_doc.engine_file().unwrap().data().as_ref()[big_marker_off..big_marker_off + 10],
                b"MARKER_NEW",
                "large tab document must be memory-mapped, not copied into a Vec<u8>"
            );
        }
        #[cfg(not(unix))]
        let _ = big_marker_off;

        // 3. Symlink safety: open_nofollow rejects a symlink even on the large mapped path.
        #[cfg(unix)]
        {
            let link = dir.join("big-link.pdf");
            std::os::unix::fs::symlink(&big, &link).unwrap();
            let err = open_tab_with_limit(&link, None, false, copy_max).expect_err("open_nofollow must reject symlink");
            assert_eq!(err.kind, reader_core::ErrorKind::Io);
        }

        // 4. require_eof on the large mapped path rejects a missing %%EOF trailer as InvalidPdf,
        //    and accepts a complete large file.
        let incomplete = dir.join("big-incomplete.pdf");
        std::fs::write(&incomplete, &big_bytes[..big_bytes.len() - 8]).unwrap();
        let err = open_tab_with_limit(&incomplete, None, true, copy_max).expect_err("incomplete large file must be rejected");
        assert_eq!(err.kind, reader_core::ErrorKind::InvalidPdf);
        let complete = open_tab_with_limit(&big, None, true, copy_max).expect("complete large file opens");
        assert_eq!(complete.page_count(), 1);

        // 5. In-place save over an open mapped large file succeeds and preserves the edit.
        let mut ed = reader_ops::edit::open_engine(big_doc.engine_file().unwrap(), None, Some(&big)).unwrap();
        ed.apply(reader_ops::edit::Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
        save_doc(&ed, &big, true, &reader_ops::edit::SaveOptions::default()).expect("in-place save over mapped large file");
        let saved = open_tab_with_limit(&big, None, false, copy_max).expect("reopen saved large file");
        let sz = saved.page_size(0).unwrap();
        assert!(sz.w > sz.h, "rotation saved to disk (got {sz:?})");
        drop(ed);
        drop(saved);

        // 6. External atomic reload of a large mapped tab swaps in the fresh mapped document.
        let (two_page_big, _) = pdf_with_unused_stream(2, stream_len, b"MARKER_TWO");
        let (tmp, mut tf) = reader_ops::pdf::durable::create_beside(&big, "reload").unwrap();
        tf.write_all(&two_page_big).unwrap();
        reader_ops::pdf::durable::sync_file(&tf).unwrap();
        drop(tf);
        reader_ops::pdf::durable::replace(&tmp, &big).unwrap();

        let mut app = crate::app::init_headless();
        app.tabs.clear();
        app.open_path(big.clone());
        let tab = app.tab_mut().expect("opened big tab");
        tab.doc = Some(big_doc);
        let reload = crate::edit::reload::Reload::read_with_limit(&big, copy_max).expect("reload large mapped file");
        reload.apply(&mut app, 0);
        assert_eq!(app.tabs[0].doc.as_ref().unwrap().page_count(), 2);

        drop(app);
        drop(complete);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
