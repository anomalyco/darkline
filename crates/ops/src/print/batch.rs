//! Batch printing: prepare several documents as one print-ready PDF, or keep each one a part of
//! the result when only one prints.

use crate::edit::{self, AssembleOptions, EditDoc, Op, Pick, SaveMode, SaveOptions};
use crate::pdf::durable;
use crate::print::{self, PrintOptions, PrintPermission};
use crate::util::Bytes;
use reader_core::{Error, ErrorKind, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

/// Where a batch item's document comes from.
#[allow(clippy::large_enum_variant)]
pub enum BatchSource {
    /// An already-open editing document.
    Doc(EditDoc),
    /// A read-only format to convert to a PDF document in the worker.
    Convert(reader_core::Document),
    /// A file to open (with an optional password).
    File { path: PathBuf, password: Option<String> },
    /// A tab that can't print now (locked, corrupt, not open yet), with the reason.
    Unavailable(String),
}

/// One document in a batch.
pub struct BatchItem {
    pub id: u64,
    pub title: String,
    pub source: BatchSource,
}

/// What happened to one item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
pub enum BatchOutcome {
    Included { id: u64, title: String, pages: usize, bytes: u64, low_quality: bool },
    Failed { id: u64, title: String, reason: String },
    Cancelled { id: u64, title: String },
}

/// What a batch prepared.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct BatchResult {
    pub outcomes: Vec<BatchOutcome>,
    pub included: usize,
    pub failed: usize,
    pub total_pages: usize,
    pub cancelled: bool,
    pub output: Option<PathBuf>,
}

/// How to prepare the batch's documents and where its temporary parts go.
#[derive(Clone, Debug)]
pub struct BatchOptions {
    pub markups: bool,
    pub as_image: Option<f32>,
    pub scratch_dir: PathBuf,
}

struct TempFiles(Vec<PathBuf>);

impl Drop for TempFiles {
    fn drop(&mut self) {
        for p in &self.0 {
            durable::remove_temp(p);
        }
    }
}

fn io_err(path: &Path, e: std::io::Error) -> Error {
    Error::new(ErrorKind::Io, format!("{}: {e}", path.display()))
}

fn summarize(outcomes: Vec<BatchOutcome>, cancelled: bool, output: Option<PathBuf>) -> BatchResult {
    let mut included = 0;
    let mut failed = 0;
    let mut total_pages = 0;
    for o in &outcomes {
        match o {
            BatchOutcome::Included { pages, .. } => {
                included += 1;
                total_pages += *pages;
            }
            BatchOutcome::Failed { .. } => failed += 1,
            BatchOutcome::Cancelled { .. } => {}
        }
    }
    BatchResult { outcomes, included, failed, total_pages, cancelled, output }
}

fn cancel_rest(items: &[BatchItem], outcomes: &mut Vec<BatchOutcome>) {
    for item in items {
        outcomes.push(BatchOutcome::Cancelled { id: item.id, title: item.title.clone() });
    }
}

/// Prepare a batch of documents into a single print-ready PDF at `out`.
///
/// Each document gets its own print-ready temporary PDF; one included document is moved to
/// `out`, several are merged page by page in order (ignoring the documents that failed or
/// weren't available). Cancellation stops between items and during the merge, and every
/// temporary file is removed before returning.
pub fn prepare_batch<F>(
    items: Vec<BatchItem>,
    opts: &BatchOptions,
    out: &Path,
    cancel: &AtomicBool,
    mut on_progress: F,
) -> Result<BatchResult>
where
    F: FnMut(usize, usize, &str),
{
    let total = items.len();
    reader_core::private::dir(&opts.scratch_dir).map_err(|e| io_err(&opts.scratch_dir, e))?;
    let mut temp_files = TempFiles(Vec::new());
    let mut outcomes: Vec<BatchOutcome> = Vec::with_capacity(total);
    let mut parts: Vec<PathBuf> = Vec::new();

    for (i, item) in items.iter().enumerate() {
        if cancel.load(Ordering::Relaxed) {
            cancel_rest(&items[i..], &mut outcomes);
            return Ok(summarize(outcomes, true, None));
        }
        on_progress(i + 1, total, &item.title);
        if cancel.load(Ordering::Relaxed) {
            cancel_rest(&items[i..], &mut outcomes);
            return Ok(summarize(outcomes, true, None));
        }

        let doc = match &item.source {
            BatchSource::Unavailable(reason) => {
                outcomes.push(BatchOutcome::Failed { id: item.id, title: item.title.clone(), reason: reason.clone() });
                continue;
            }
            BatchSource::Doc(d) => d.clone(),
            BatchSource::Convert(source) => {
                match crate::convert::to_edit_doc(source, &crate::convert::ConvertOptions::for_print(None), &reader_core::CancelToken::new()) {
                    Ok((d, _)) => d,
                    Err(e) => {
                        outcomes.push(BatchOutcome::Failed { id: item.id, title: item.title.clone(), reason: e.message });
                        continue;
                    }
                }
            }
            BatchSource::File { path, password } => {
                let opened = Bytes::open(path).and_then(|bytes| edit::open(Arc::new(bytes), password.as_deref(), Some(path)));
                match opened {
                    Ok(d) => d,
                    Err(e) => {
                        outcomes.push(BatchOutcome::Failed { id: item.id, title: item.title.clone(), reason: e.message });
                        continue;
                    }
                }
            }
        };

        if cancel.load(Ordering::Relaxed) {
            cancel_rest(&items[i..], &mut outcomes);
            return Ok(summarize(outcomes, true, None));
        }
        let mut low_quality = false;
        match print::permission(&doc) {
            PrintPermission::Denied => {
                outcomes.push(BatchOutcome::Failed { id: item.id, title: item.title.clone(), reason: "the document doesn't allow printing".into() });
                continue;
            }
            PrintPermission::LowQuality => low_quality = true,
            PrintPermission::Allowed => {}
        }
        let n = doc.page_count();
        if n == 0 {
            outcomes.push(BatchOutcome::Failed { id: item.id, title: item.title.clone(), reason: "no pages to print".into() });
            continue;
        }
        // The leading pid lets the desktop's stale-file sweep tell an in-flight batch's files
        // from leftovers of a dead process.
        let batch_prefix = format!("{}-batch-", std::process::id());
        let (tmp_path, tmp_file) = match reader_core::private::create_in(&opts.scratch_dir, &batch_prefix, ".pdf") {
            Ok(v) => v,
            Err(e) => {
                outcomes.push(BatchOutcome::Failed { id: item.id, title: item.title.clone(), reason: format!("could not create a temporary file: {e}") });
                continue;
            }
        };
        drop(tmp_file);
        temp_files.0.push(tmp_path.clone());
        let print_opts = PrintOptions {
            pages: (0..n).collect(),
            markups: opts.markups,
            sheet: None,
            as_image: opts.as_image,
            drawn_by_us: false,
        };
        let printed = print::print_document(&doc, &print_opts, &tmp_path);
        drop(doc);
        if cancel.load(Ordering::Relaxed) {
            durable::remove_temp(&tmp_path);
            cancel_rest(&items[i..], &mut outcomes);
            return Ok(summarize(outcomes, true, None));
        }
        match printed {
            Ok(report) => {
                parts.push(tmp_path);
                outcomes.push(BatchOutcome::Included {
                    id: item.id,
                    title: item.title.clone(),
                    pages: report.pages,
                    bytes: report.bytes,
                    low_quality,
                });
            }
            Err(e) => {
                durable::remove_temp(&tmp_path);
                outcomes.push(BatchOutcome::Failed { id: item.id, title: item.title.clone(), reason: e.message });
            }
        }
    }

    if cancel.load(Ordering::Relaxed) {
        return Ok(summarize(outcomes, true, None));
    }
    if parts.is_empty() {
        return Ok(summarize(outcomes, false, None));
    }
    if parts.len() == 1 {
        let part = &parts[0];
        match move_single(part, out) {
            Ok(()) => {
                durable::remove_temp(part);
                return Ok(summarize(outcomes, false, Some(out.to_path_buf())));
            }
            Err(e) => return Err(io_err(out, e)),
        }
    }
    if parts.len() > u16::MAX as usize {
        return Err(Error::new(ErrorKind::Limit, "too many documents to merge in one batch"));
    }
    match merge_parts(&parts, out, cancel)? {
        Some(path) => Ok(summarize(outcomes, false, Some(path))),
        None => Ok(summarize(outcomes, true, None)),
    }
}

fn move_single(part: &Path, out: &Path) -> std::io::Result<()> {
    // Replace through the durable path so `out`'s permissions and extended attributes are kept
    // and its folder is synced (on all platforms, sandbox item replacement included).
    match durable::replace(part, out) {
        Ok(()) => Ok(()),
        Err(e) if matches!(e.kind(), std::io::ErrorKind::CrossesDevices | std::io::ErrorKind::PermissionDenied) => {
            // A different volume or a sandboxed parent folder: copy to a temporary file beside
            // `out` (or its item-replacement directory) and replace it atomically.
            let (tmp, mut file) = durable::create_beside(out, "batch")?;
            let copy = std::fs::File::open(part).and_then(|mut src| {
                std::io::copy(&mut src, &mut file)?;
                durable::sync_file(&file)
            });
            drop(file);
            let r = copy.and_then(|_| durable::replace(&tmp, out));
            if r.is_err() {
                durable::remove_temp(&tmp);
            }
            r
        }
        Err(e) => Err(e),
    }
}

fn merge_parts(parts: &[PathBuf], out: &Path, cancel: &AtomicBool) -> Result<Option<PathBuf>> {
    let first = &parts[0];
    let mut doc = edit::open(Arc::new(Bytes::open(first)?), None, Some(first))?;
    let n0 = doc.source(0).page_refs().len();
    let mut picks: Vec<Pick> = (0..n0).map(|page| Pick { source: 0, page, rotate: 0 }).collect();
    for (idx, part) in parts.iter().enumerate().skip(1) {
        if cancel.load(Ordering::Relaxed) {
            drop(doc);
            return Ok(None);
        }
        let bytes = match Bytes::open(part) {
            Ok(b) => b,
            Err(e) => {
                drop(doc);
                return Err(e);
            }
        };
        let src = match edit::source(Arc::new(bytes), None, Some(part), idx as u16) {
            Ok(s) => s,
            Err(e) => {
                drop(doc);
                return Err(e);
            }
        };
        let si = doc.add_source(Arc::new(src));
        let n = doc.source(si).page_refs().len();
        picks.extend((0..n).map(|page| Pick { source: si, page, rotate: 0 }));
    }
    if let Err(e) = doc.apply(Op::SetPages { picks, options: AssembleOptions::default() }) {
        drop(doc);
        return Err(e);
    }
    let (tmp, file) = durable::create_beside(out, "batch").map_err(|e| io_err(out, e))?;
    let save = SaveOptions { mode: SaveMode::Rewrite, object_streams: Some(false), new_file: true, ..Default::default() };
    let saved = doc.save_to(file, &save);
    drop(doc);
    if let Err(e) = saved {
        durable::remove_temp(&tmp);
        return Err(e);
    }
    if cancel.load(Ordering::Relaxed) {
        durable::remove_temp(&tmp);
        return Ok(None);
    }
    if let Err(e) = durable::replace(&tmp, out) {
        durable::remove_temp(&tmp);
        return Err(io_err(out, e));
    }
    if cancel.load(Ordering::Relaxed) {
        durable::remove_temp(out);
        return Ok(None);
    }
    Ok(Some(out.to_path_buf()))
}
