//! Text recognition's shared prompt states (`reader_view_core::ocr`), the automatic-recognition
//! setting, and the searchable-PDF builder used by both the desktop and browser builds.

pub use reader_view_core::ocr::{WebOcrErrorKind, WebOcrPrompt};

/// `settings.toml` key for automatic background text recognition (on by default).
pub const AUTO_SETTING: &str = "auto-ocr";

/// How long the searchable-PDF confirmation pill stays, unless the pointer rests on it.
#[cfg(any(feature = "ocr-native", target_arch = "wasm32"))]
pub(crate) const DONE_LIFE: std::time::Duration = std::time::Duration::from_secs(4);

/// How long the post-recognition toast stays while offering a one-click `Save searchable PDF…`
/// button, unless the pointer rests on it.
#[cfg(any(feature = "ocr-native", target_arch = "wasm32"))]
pub(crate) const DONE_RECOGNIZED_LIFE: std::time::Duration = std::time::Duration::from_secs(8);

/// What finished for the OCR completion toast (`ocr_view::done_pill`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DoneKind {
    /// `Save searchable PDF…` finished writing a searchable copy.
    Saved,
    /// `Recognise all pages` finished on `doc_id`; shows an action to save a searchable copy.
    Recognized { doc_id: u64 },
}

/// Whether scanned pages in view are recognised automatically in the background.
pub fn auto_enabled() -> bool {
    crate::config::switch(AUTO_SETTING).unwrap_or(true)
}

/// The Save dialog's options for `Save searchable PDF…`, suggesting `<stem>-searchable.pdf`.
#[cfg(any(feature = "ocr-native", target_arch = "wasm32"))]
pub(crate) fn save_dialog_options(path: &std::path::Path, title: &str) -> rune::FileDialogOptions {
    let stem = path.file_stem().map(|name| name.to_string_lossy().into_owned()).unwrap_or_else(|| title.to_string());
    let directory = path.parent().map(std::path::Path::to_path_buf);
    rune::FileDialogOptions {
        title: reader_i18n::t::save_as_title().into(),
        file_name: Some(format!("{stem}-searchable.pdf")),
        directory,
        ..Default::default()
    }
    .filter("PDF", &["pdf"])
}

/// Step-by-step builder for a copy of `doc` with every recognised page's words embedded as an
/// invisible (`Tr 3`) text layer, preserving original images, vectors, outlines, metadata, unsaved
/// edits (`snapshot`) and encryption. Words that overlap readable text already in the snapshot or
/// source file are dropped via [`reader_core::TextPage::new_ocr_lines`] so forced whole-page OCR or
/// an already-saved scan never duplicates text.
///
/// Shared by `src/ocr.rs` (driven to completion on a background thread with per-page progress) and
/// `src/ocr_web.rs` (stepped within each frame's budget so the progress bar paints and Cancel stays
/// responsive on the browser's single thread).
#[cfg(any(feature = "ocr-native", target_arch = "wasm32"))]
pub struct SearchableBuild {
    doc: reader_core::Document,
    edit: reader_ops::edit::EditDoc,
    base: Option<reader_core::Document>,
    next_page: usize,
    total: usize,
}

#[cfg(any(feature = "ocr-native", target_arch = "wasm32"))]
impl SearchableBuild {
    pub fn open(
        doc: reader_core::Document,
        snapshot: Option<&reader_ops::edit::EditDoc>,
        source: &std::path::Path,
        cancel: &reader_core::CancelToken,
    ) -> Result<Self, String> {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let password = crate::edit::document::password(source);
        // Export from the tab's current editor snapshot when present so unsaved edits (annotations,
        // rotations, page edits, forms) are preserved alongside the recognised text layer.
        let edit = match snapshot {
            Some(ed) => ed.clone(),
            None => {
                let bytes = crate::files::bytes(source).map_err(|error| error.to_string())?;
                // The password the tab was opened with, so a protected scan is read (and its text
                // layer written) rather than failing as damaged.
                reader_ops::edit::open(std::sync::Arc::new(bytes), password.as_deref(), Some(source)).map_err(|error| error.to_string())?
            }
        };
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let total = doc.page_count();
        let has_ocr = (0..total).any(|p| doc.ocr_page(p).is_some());
        // Open the base PDF being saved (without `doc`'s in-memory OCR overlay) so words
        // overlapping existing readable text (including a text layer a prior Save already added to
        // `snapshot`) are not embedded a second time.
        let base = if has_ocr {
            match snapshot {
                Some(ed) => {
                    let mut raw = Vec::new();
                    let opts = reader_ops::edit::SaveOptions { new_file: true, ..Default::default() };
                    ed.save_to(&mut raw, &opts).ok().and_then(|_| reader_core::Document::from_bytes(raw, None).ok())
                }
                None => crate::files::open_document(source, password.as_deref()).ok(),
            }
        } else {
            None
        };
        Ok(Self { doc, edit, base, next_page: 0, total })
    }

    pub fn done(&self) -> usize {
        self.next_page
    }

    pub fn total(&self) -> usize {
        self.total
    }

    pub fn has_pages(&self) -> bool {
        self.next_page < self.total
    }

    /// Embed the next page's non-overlapping recognised words, if it has any.
    pub fn step_page(&mut self) -> Result<(), String> {
        if self.next_page >= self.total {
            return Ok(());
        }
        let page = self.next_page;
        self.next_page += 1;
        let Some(ocr) = self.doc.ocr_page(page) else { return Ok(()) };
        let words: Vec<reader_ops::edit::LayerWord> = match self.base.as_ref().and_then(|b| b.text_page(page).ok()) {
            Some(tp) => tp.new_ocr_lines(&ocr).iter().flat_map(|l| &l.words).map(reader_ops::edit::LayerWord::from).collect(),
            None => reader_ops::edit::LayerWord::from_ocr(&ocr),
        };
        if words.is_empty() {
            return Ok(());
        }
        self.edit.apply(reader_ops::edit::Op::AddTextLayer { page, words }).map(|_| ()).map_err(|error| error.to_string())
    }

    /// Serialise the searchable PDF, keeping a protected source's encryption and permissions.
    pub fn finish(self) -> Result<Vec<u8>, String> {
        // A protected document's copy keeps its encryption and permissions (crypt::kept); saving
        // without it writes the document decrypted.
        let mut options = reader_ops::edit::SaveOptions { new_file: true, ..Default::default() };
        options.encrypt = reader_ops::pdf::crypt::kept(self.edit.source(0)).map_err(|error| error.to_string())?;
        let mut out = Vec::new();
        self.edit.save_to(&mut out, &options).map_err(|error| error.to_string())?;
        Ok(out)
    }
}

/// Drive [`SearchableBuild`] to completion on a worker thread, calling `on_page(done, total)` after
/// each page is processed and stopping promptly when `cancel` is set.
#[cfg(feature = "ocr-native")]
pub fn build_searchable(
    doc: &reader_core::Document,
    snapshot: Option<&reader_ops::edit::EditDoc>,
    source: &std::path::Path,
    cancel: &reader_core::CancelToken,
    mut on_page: impl FnMut(usize, usize),
) -> Result<Vec<u8>, String> {
    let mut build = SearchableBuild::open(doc.clone(), snapshot, source, cancel)?;
    while build.has_pages() {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        build.step_page()?;
        on_page(build.done(), build.total());
    }
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    build.finish()
}
