//! Text recognition's shared prompt states (`reader_view_core::ocr`), the automatic-recognition
//! setting, and the searchable-PDF builder used by both the desktop and browser builds.

pub use reader_view_core::ocr::{WebOcrErrorKind, WebOcrPrompt};

/// `settings.toml` key for automatic background text recognition (on by default).
pub const AUTO_SETTING: &str = "auto-ocr";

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

/// Build a copy of `doc` with every recognised page's words embedded as an invisible (`Tr 3`)
/// text layer, preserving original images, vectors, outlines, metadata, unsaved edits (`snapshot`)
/// and encryption. Shared by `src/ocr.rs` and `src/ocr_web.rs`.
#[cfg(any(feature = "ocr-native", target_arch = "wasm32"))]
pub fn build_searchable(
    doc: &reader_core::Document,
    snapshot: Option<&reader_ops::edit::EditDoc>,
    source: &std::path::Path,
    cancel: &reader_core::CancelToken,
) -> Result<Vec<u8>, String> {
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    // Export from the tab's current editor snapshot when present so unsaved edits (annotations,
    // rotations, page edits, forms) are preserved alongside the recognised text layer.
    let mut edit = match snapshot {
        Some(ed) => ed.clone(),
        None => {
            let bytes = crate::files::bytes(source).map_err(|error| error.to_string())?;
            // The password the tab was opened with, so a protected scan is read (and its text layer
            // written) rather than failing as damaged.
            let password = crate::edit::document::password(source);
            reader_ops::edit::open(std::sync::Arc::new(bytes), password.as_deref(), Some(source)).map_err(|error| error.to_string())?
        }
    };
    for page in 0..doc.page_count() {
        if cancel.is_cancelled() {
            return Err("cancelled".into());
        }
        let Some(ocr) = doc.ocr_page(page) else { continue };
        let words = reader_ops::edit::LayerWord::from_ocr(&ocr);
        if words.is_empty() {
            continue;
        }
        edit.apply(reader_ops::edit::Op::AddTextLayer { page, words }).map_err(|error| error.to_string())?;
    }
    if cancel.is_cancelled() {
        return Err("cancelled".into());
    }
    // A protected document's copy keeps its encryption and permissions (crypt::kept); saving
    // without it writes the document decrypted.
    let mut options = reader_ops::edit::SaveOptions { new_file: true, ..Default::default() };
    options.encrypt = reader_ops::pdf::crypt::kept(edit.source(0)).map_err(|error| error.to_string())?;
    let mut out = Vec::new();
    edit.save_to(&mut out, &options).map_err(|error| error.to_string())?;
    Ok(out)
}
