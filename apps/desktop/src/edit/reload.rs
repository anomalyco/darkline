//! Replace a tab's document after an external change, preserving its views.

use super::{bookmarks, document, forms, markup, picture, text_box, text_edit};
use crate::app::App;
use reader_core::Document;
use std::path::Path;
use std::sync::Arc;

/// Discard was chosen in the conflict dialog. Read the latest build again before letting the
/// edits or their journal go: the file could have been replaced while the question was up.
pub(crate) fn from_disk(s: &mut App, i: usize) -> bool {
    let tab = &mut s.tabs[i];
    #[cfg(feature = "fs")]
    let Some(stamp) = crate::files::watch::Stamp::read(&tab.path) else { return false };
    let Some(reload) = Reload::read(&tab.path) else { return false };
    #[cfg(feature = "fs")]
    {
        if Some(stamp) != crate::files::watch::Stamp::read(&tab.path) {
            return false;
        }
        s.watcher.follow(tab, Some(stamp));
    }
    reload.apply(s, i);
    true
}

/// Prepared together, off the UI thread for automatic reloads, from the same file contents.
pub(crate) struct Reload {
    doc: Document,
    fields: Vec<reader_ops::edit::forms::FormField>,
    scripts: bool,
    rows: Vec<crate::tab::OutlineRow>,
    sizes: Arc<Vec<reader_core::Size>>,
}

impl Reload {
    pub fn read(path: &Path) -> Option<Self> {
        // A writer interrupted before the trailer can still produce a PDF that opens via repair.
        // Keep showing the last complete build instead.
        let bytes = crate::files::tab_bytes(path).ok()?;
        if !bytes.trim_ascii_end().ends_with(b"%%EOF") {
            return None;
        }
        let doc = Document::from_bytes(bytes, document::password(path).as_deref()).ok()?;
        if doc.page_count() == 0 {
            return None;
        }
        let (fields, scripts) = forms::load(&doc, path);
        let rows = crate::app::outline_rows(&doc.outline());
        let sizes = Arc::new(doc.page_sizes());
        Some(Self { doc, fields, scripts, rows, sizes })
    }

    /// Unlike `reopen`, pages may have been added, removed, resized or rewritten by another app, so
    /// all derived state (CPU/GPU tiles, thumbnails, OCR, layout, outline, form fields, search) is
    /// discarded and rebuilt from the fresh document.
    pub fn apply(self, s: &mut App, i: usize) {
        let Reload { doc, fields, scripts, rows, sizes } = self;
        let tab_id = s.tabs[i].id;
        let viewport = crate::split::viewport_of(s, tab_id).unwrap_or(s.viewport);
        let scale = s.scale;
        if s.tabs[i].edit.editor.is_some() {
            crate::recovery::discard(s, i);
        }
        if i == s.active {
            picture::reset(s);
            markup::discard_note(s);
            bookmarks::clear_selection(s);
            s.edit.ol.renaming = None;
            s.edit.ol.applied = None;
            s.edit.fm.hover = None;
        }
        if s.edit.fm.focus.is_some_and(|f| f.0 == tab_id) {
            s.edit.fm.focus = None;
        }
        if s.edit.rd.marked(tab_id) {
            s.edit.rd = Default::default();
        }
        s.edit.te.manual.remove(&tab_id);
        text_edit::discard_tab(s, tab_id);
        text_box::discard_tab(s, tab_id);
        let tab = &mut s.tabs[i];
        tab.edit.revs = tab.edit.rev() + 1;
        tab.edit.editor = None;
        tab.edit.selected.clear();
        tab.edit.anchor = None;
        tab.edit.fields = fields;
        s.agents.steps.remove(&tab.id);
        tab.hints = None;
        tab.approved_gotor.clear();
        tab.view.nav.clear_links();
        tab.damaged = None;
        tab.outline = rows;
        tab.outline_loaded = true;
        tab.ov.rebuild(&tab.outline, false);
        let query = tab.search.query.clone();
        tab.search.stop();
        tab.search = crate::tab::Search::default();
        let old = tab.doc.replace(doc.clone());
        tab.scene3d.on_doc_change();
        tab.js = Default::default();
        if scripts {
            crate::js::found(tab);
        }
        crate::js::opened(tab);
        crate::repair::check(tab);
        crate::media::replaced(&mut s.media, old.as_ref(), &doc);
        let last = sizes.len().saturating_sub(1);
        tab.view.selection = None;
        tab.view.relay(sizes.clone(), |p| p.min(last), viewport, scale);
        if let Some(v) = &mut tab.second {
            let vp = if v.viewport[0] > 0.0 { v.viewport } else { viewport };
            v.selection = None;
            v.nav.clear_links();
            v.relay(sizes, |p| p.min(last), vp, scale);
        }
        if let Some(old) = old {
            let o = old.id();
            s.staged.retain(|k, _| k.doc != o);
            s.renderer.forget(o);
            if let Some(g) = &s.gpu {
                g.forget(o);
            }
            s.tiles.retain(|k, _| k.doc != o);
            s.edit.thumbs.retain(|k, _| k.doc != o);
            s.ocr.forget(o);
            s.prefetch.forget(o);
            s.prefetched.retain(|(d, _)| *d != o);
        }
        if !query.trim().is_empty() {
            s.start_search_in(i, query);
        }
        if i == s.active {
            super::sync_panel(s);
        }
        s.mark_dirty();
        crate::tiles::sync(s);
    }
}
