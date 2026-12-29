//! Pages from images. PNGs and JPEGs dropped in the page sidebar become new pages where they're
//! dropped, each sized to its image with the image on it unchanged (one edit; an incremental
//! update when saved); dropped on an empty window they become a new, untitled document, one page
//! each, which ⌘S asks where to save. Both make their pages with `reader_ops`' images code, as
//! `images-to-pdf` does.

use reader_i18n::t;
use crate::app::App;
use reader_ops::Bytes;
use reader_ops::edit::picture::ImageData;
use reader_ops::edit::{self, ImageInput, Op, PageSize, Pick, SaveOptions};
use std::path::{Path, PathBuf};
use std::sync::Arc;

pub fn is_image(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| super::picture::KINDS.iter().any(|k| k.eq_ignore_ascii_case(e)))
}

pub fn is_pdf(p: &Path) -> bool {
    p.extension().and_then(|e| e.to_str()).is_some_and(|e| e.eq_ignore_ascii_case("pdf"))
}

/// The files' bytes, in order; on a failure, why, in the sidebar.
fn read(s: &mut App, files: &[PathBuf]) -> Option<Vec<ImageData>> {
    let mut out = Vec::with_capacity(files.len());
    for f in files {
        let name = f.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        match crate::files::read(f) {
            Ok(b) => out.push(ImageData { name, bytes: Arc::new(b) }),
            Err(e) => {
                s.edit.error = Some(t::cant_read(name, e));
                return None;
            }
        }
    }
    Some(out)
}

/// New pages from the images in `files` (in the order given) before page `at` of the active
/// tab, selected. Into the document's own page tree, saved as an update, while its page list is
/// the file's; after pages were moved or added from other files, as another source of pages, the
/// way inserted PDFs come in (that document is rewritten when saved anyway).
pub fn insert(s: &mut App, files: &[PathBuf], at: usize) {
    let Some(images) = read(s, files) else { return };
    if images.is_empty() {
        return;
    }
    let n = images.len();
    let Some(ed) = super::editor(s) else { return };
    let at = at.min(ed.doc.page_count());
    if ed.doc.can_insert_pages_in_place() {
        if super::apply(s, Op::InsertImages { at, images }).is_some()
            && let Some(tab) = s.tab_mut()
        {
            tab.edit.anchor = Some(at);
            tab.edit.selected = (at..at + n).collect();
        }
    } else {
        let inputs: Vec<ImageInput> = images.iter().map(|i| ImageInput { name: i.name.clone(), bytes: (*i.bytes).clone() }).collect();
        let index = ed.doc.source_count();
        let src = edit::images_to_pdf(&inputs, PageSize::Natural)
            .and_then(|d| d.to_bytes(&SaveOptions::default()))
            .and_then(|b| edit::source(Arc::new(Bytes::Owned(b)), None, None, index as u16));
        let src = match src {
            Ok(src) => src,
            Err(e) => {
                s.edit.error = Some(t::cant_add_images(e));
                return;
            }
        };
        let k = ed.doc.add_source(Arc::new(src));
        let mut all = ed.doc.picks();
        all.splice(at..at, (0..n).map(|page| Pick { source: k, page, rotate: 0 }));
        super::set_pages(s, all, (at..at + n).collect());
    }
    if s.trace {
        eprintln!("trace: {n} image pages inserted at page {}", at + 1);
    }
}

/// A new document from the images in `files`, one page each in the order given, in a new
/// untitled tab. It lives in a file of its own under the app's cache until it's saved.
pub fn new_document(s: &mut App, files: &[PathBuf]) {
    let Some(images) = read(s, files) else { return };
    let inputs: Vec<ImageInput> = images.into_iter().map(|i| ImageInput { name: i.name, bytes: Arc::unwrap_or_clone(i.bytes) }).collect();
    let dir = s.dirs.as_ref().map(|d| d.cache().to_path_buf()).unwrap_or_else(std::env::temp_dir).join("untitled");
    let res = (|| -> Result<PathBuf, String> {
        let doc = edit::images_to_pdf(&inputs, PageSize::Natural).map_err(|e| e.to_string())?;
        // The cache's untitled documents are this user's only.
        reader_core::private::dir(&dir).map_err(|e| e.to_string())?;
        let path = dir.join(format!("{}-{}.pdf", std::process::id(), s.next_id));
        doc.save(&path, false, &SaveOptions::default()).map_err(|e| e.to_string())?;
        Ok(path)
    })();
    let path = match res {
        Ok(p) => p,
        Err(e) => {
            s.edit.error = Some(t::cant_make_from_images(e));
            return;
        }
    };
    let n = s.tabs.iter().filter(|t| t.edit.untitled).count();
    s.open_path(path);
    if let Some(tab) = s.tab_mut() {
        tab.edit.untitled = true;
        tab.title = if n == 0 { t::untitled().into() } else { t::untitled_n(n + 1) };
    }
    if s.trace {
        eprintln!("trace: new document from {} images", inputs.len());
    }
}

/// An untitled tab's file under the cache, once it's saved elsewhere or closed unsaved.
pub fn forget(path: &Path) {
    let _ = std::fs::remove_file(path);
}
