//! Editing: pages (reorder, rotate, delete, duplicate, insert from other files, extract), undo
//! and redo, and saving. The edits are reader-ops' (`EditDoc`, values applied to the file);
//! the tab shows them through a preview, the original document with the edits' objects in place
//! (`Document::with_overlay`), so nothing is written until the user saves.

pub mod bookmarks;
pub mod crop;
pub mod document;
pub mod forms;
pub mod image_pages;
pub mod interleave;
pub mod markup;
pub mod notes;
pub mod page_commands;
pub mod pages;
pub mod picture;
pub mod redact;
pub mod replace;
pub mod sign;
pub mod stamping;
pub mod stamps;
pub mod text_box;
pub mod text_edit;
#[cfg(target_arch = "wasm32")]
pub mod text_fonts;

use reader_i18n::t;
use crate::app::App;
use crate::tiles::Shown;
use reader_core::{Document, TileKey};
use reader_ops::Bytes;
use reader_ops::edit::{self, EditDoc, Op, Pick, SaveOptions, redact as engine};
use rune::{El, FileDialogOptions, Tx, col, row};
use rune_kit::{Kit, SegmentedControl};
use rune_theme_opencode::icons as ic;
use std::collections::{BTreeSet, HashMap};
use std::path::{Path, PathBuf};
use std::sync::Arc;

/// A tab's edits: the operations so far and the original document previews are made over.
pub struct Editor {
    pub doc: EditDoc,
    pub base: Document,
    /// The state (`EditDoc::state_mark`) the file on disk holds: the clean point. Undo back to
    /// it makes the tab clean again; a new edit from before it gets a mark of its own, so it can
    /// never pass for the saved state.
    saved: u64,
    /// The file on disk no longer begins with the document as opened (a save wrote it whole, or
    /// to another file): saves write it whole too, and the recovery journal keeps the document's
    /// bytes as opened beside it (`recovery`).
    pub(crate) rebased: bool,
    /// The file as the last save left it (its length and modified time): an update may be
    /// appended over that save's own update, never over another program's write.
    saved_file: Option<(u64, i128)>,
    /// `EditDoc::page_keys` of what the tab shows: pages whose key an edit keeps keep their
    /// rendered pixels.
    keys: Vec<u64>,
    /// `EditDoc::content_keys`: pages whose key an edit keeps keep their recognised text.
    ckeys: Vec<u64>,
    /// Operations undone and redone together, as history ranges: a scan run's pages, one step.
    groups: Vec<std::ops::Range<usize>>,
}

/// A tab's editing state.
#[derive(Default)]
pub struct TabEdit {
    pub editor: Option<Editor>,
    /// Pages selected in the sidebar (indices into the shown document).
    pub selected: BTreeSet<usize>,
    pub anchor: Option<usize>,
    /// The document's form fields (none without a form), read again after each edit.
    pub fields: Vec<reader_ops::edit::forms::FormField>,
    /// Made from dropped images and not saved yet: its file is under the app's cache, saving asks
    /// where, and closing asks to save.
    pub untitled: bool,
    /// An untitled document its owner chose not to save (closing goes on without asking again).
    pub discarded: bool,
    /// Revisions of editors before this one (a save starts the history again), so the document's
    /// rev never comes round to one an agent read before.
    revs: u64,
}

impl TabEdit {
    /// The document's revision, as agents read it: every change, undo and save moves it on.
    pub fn rev(&self) -> u64 {
        self.revs + self.editor.as_ref().map_or(0, |e| e.doc.revision())
    }

    pub fn dirty(&self) -> bool {
        (self.untitled && !self.discarded) || self.editor.as_ref().is_some_and(|e| e.doc.state_mark() != e.saved)
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Panel {
    #[default]
    Pages,
    Outline,
    /// A comparison's changes (compare.rs).
    Changes,
    /// The document's layers (layers.rs), listed only when it has some.
    Layers,
}

/// What to do once unsaved changes are settled.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Closing {
    Tab(u64),
    Window,
    /// The app is quitting (⌘Q, the Dock, logout).
    Quit,
}

/// The app's editing state.
#[derive(Default)]
pub struct Edit {
    pub panel: Panel,
    /// The thumbnails' right-click menu or the strip's ⋯, while one is open (`pages::layers`).
    pub page_menu: Option<pages::PageMenu>,
    /// The gap between two thumbnails under the pointer (an insertion index), and the row whose
    /// edge said so: its line and + show.
    pub gap: Option<(usize, usize)>,
    /// A gap's menu, while it's open (`pages::layers`).
    pub gap_menu: Option<pages::GapMenu>,
    /// Where Insert from file… puts its pages while its dialog is open: the gap's line stays.
    pub inserting: Option<usize>,
    /// Thumbnails shown in the sidebar.
    pub thumbs: HashMap<TileKey, Shown>,
    /// The sidebar's visible rows.
    pub rows: std::ops::Range<usize>,
    /// The modifier keys held when a thumbnail was pressed.
    pub press: rune::Mods,
    /// Pages being dragged in the sidebar: where they would go (an insertion index).
    pub drag: Option<usize>,
    /// Files dragged over the sidebar: where their pages would go, and the row (or `usize::MAX`
    /// for below the last page) that said so.
    pub drop_at: Option<usize>,
    pub drop_row: Option<usize>,
    /// The unsaved-changes question is open.
    pub closing: Option<Closing>,
    /// The last edit or save that failed, shown in the sidebar until the next one.
    pub error: Option<String>,
    /// Marking up: the tool armed, the colours, the picked annotation.
    pub mk: markup::State,
    /// The notes sidebar, its search, a note pointed at.
    pub nt: notes::State,
    /// Areas marked for redaction.
    pub rd: redact::State,
    /// The form field being filled.
    pub fm: forms::State,
    /// Compress, passwords, properties.
    pub dc: document::State,
    /// Stamps and page numbers.
    pub st: stamps::State,
    /// Signatures: saved, being made, being placed.
    pub sg: sign::State,
    /// Stamps (the Stamp tool): the library, one being made, placed or turned.
    pub sp: stamping::State,
    /// A line of text being edited.
    pub te: text_edit::State,
    /// A text box being typed in.
    pub tb: text_box::State,
    /// Added images: the picked one, and files dragged over a page.
    pub pi: picture::State,
    /// The outline being edited: the picked row, a rename, a drag, a generated outline.
    pub ol: bookmarks::State,
    /// Crop mode and the Page Size dialog.
    pub cr: crop::State,
    /// The find bar's replace field, and what the last replace did.
    pub rp: replace::State,
    /// The keyboard is on the page sidebar's thumbnails (Select All selects pages there).
    pub pages_focused: bool,
}

/// Work finished off the main thread (a compressed copy, a stamp's preview, the fonts a text edit
/// can use). True when the view changed.
pub fn poll(s: &mut App) -> bool {
    document::poll(s) | stamps::poll(s) | bookmarks::poll(s) | text_edit::poll(s) | replace::poll(s)
}

/// The document dialogs, over everything else.
/// One of the editing dialogs is open: stamps, a document operation, the redaction question, a
/// new signature or stamp, the page size.
pub fn dialog_open(s: &App) -> bool {
    let e = &s.edit;
    e.st.open.is_some() || e.dc.open.is_some() || e.rd.confirm || e.sg.create.is_some() || stamping::dialog_open(s) || e.cr.size_open
}

pub fn dialogs(s: &App, k: &Kit, layer: &mut Vec<El>) {
    stamps::layers(s, k, layer);
    crop::layers(s, k, layer);
    document::layers(s, k, layer);
}

// ---- The sidebar ----

/// Whether the sidebar shows the outline (picked; empty, it offers to add or generate one).
pub fn shows_outline(s: &App) -> bool {
    s.edit.panel == Panel::Outline && s.tab().is_some_and(|t| t.doc.is_some())
}

pub fn toggle_sidebar(s: &mut App) {
    s.sidebar = !s.sidebar;
    // A narrow window has room for one sidebar.
    if s.sidebar && notes::cramped(s) {
        s.edit.nt.open = false;
    }
    s.mark_dirty();
    crate::tiles::sync(s);
}

pub fn show_panel(s: &mut App, panel: Panel) {
    s.edit.panel = panel;
    if !s.sidebar && notes::cramped(s) {
        s.edit.nt.open = false;
    }
    s.sidebar = true;
    s.mark_dirty();
    crate::tiles::sync(s);
}

/// The sidebar's column: the switch between its panels (in a row level with the frame's
/// toolbar) over the pages, or over `outline` (the outline, the layers or the changes).
pub fn sidebar(s: &App, k: &Kit, dark: bool, outline: Option<El>) -> El {
    // F6's region for the pages and the outline.
    let mut side = col().key("sidebar").role("navigation").label(t::sidebar()).w(crate::chrome::SIDEBAR_W).h_full().min_h(0.0);
    {
        // Pages and Outline; Layers for a document that has some; comparing, the changes. Each
        // with its icon for where the words don't fit, and its command's shortcut.
        let comparing = crate::compare::active(s);
        let layered = crate::layers::available(s);
        let mut panels: Vec<(Panel, &str, &'static rune::Icon, &str)> = vec![(Panel::Pages, t::pages(), &ic::FILE_DOCUMENT, "pages"), (Panel::Outline, t::outline(), &ic::BULLET_LIST, "outline")];
        if layered {
            panels.push((Panel::Layers, t::layers(), &crate::layers::ICON, "layers"));
        }
        if comparing {
            panels.push((Panel::Changes, t::changes(), &ic::REVIEW, ""));
        }
        let shown = match s.edit.panel {
            _ if outline.is_none() => Panel::Pages,
            Panel::Changes if comparing => Panel::Changes,
            Panel::Layers if layered => Panel::Layers,
            _ => Panel::Outline,
        };
        let picked = panels.iter().position(|p| p.0 == shown).unwrap_or(0);
        let mut order = [Panel::Pages; 4];
        for (o, p) in order.iter_mut().zip(&panels) {
            *o = p.0;
        }
        let last = panels.len() - 1;
        let labels: Vec<&str> = panels.iter().map(|p| p.1).collect();
        let tabs = |labels: &[&str]| {
            let mut pick = SegmentedControl::new(labels, Some(picked)).width(Some(crate::chrome::SIDEBAR_W - 16.0)).label(t::sidebar());
            for (i, p) in panels.iter().enumerate().filter(|(_, p)| !p.3.is_empty()) {
                pick = pick.shortcut(i, crate::keymap::label(p.3));
            }
            pick.on_pick(move |s: &mut App, i, _tx: &mut Tx| show_panel(s, order[i.min(last)]))
        };
        // Words, each tab as wide as its own needs, where they all read whole; where they
        // wouldn't (three tabs in German), icons for all, each named in its tooltip and to
        // assistive technology.
        let mut pick = tabs(&labels);
        if !pick.labels_fit(k) {
            pick = tabs(&["", "", "", ""][..labels.len()]);
            for (i, p) in panels.iter().enumerate() {
                pick = pick.icon(i, p.2).help(i, p.1);
            }
        }
        side = side.child(row().key("sidebar-switch").w_full().h(40.0).px(8.0).center_y().child(pick.build(k)));
    }
    match outline {
        Some(o) => side.child(o),
        None => side.child(pages::panel(s, k, dark)),
    }
}

/// Insert a blank page after the selection or the page in view (`page_commands::insert_gap`).
pub fn insert_blank(s: &mut App) {
    insert_blank_at(s, page_commands::insert_gap(s));
}

/// Insert a blank page before page `at`, the size of the one before it (the first page's at the
/// start).
pub fn insert_blank_at(s: &mut App, at: usize) {
    let Some(tab) = s.tab() else { return };
    let sz = tab.view.layout.sizes.get(at.saturating_sub(1)).copied().unwrap_or(reader_core::Size::new(612.0, 792.0));
    let Some(ed) = editor(s) else { return };
    let index = ed.doc.source_count();
    let src = match edit::source(Arc::new(Bytes::Owned(edit::blank_pdf(sz.w as f64, sz.h as f64))), None, None, index as u16) {
        Ok(src) => src,
        Err(e) => {
            s.edit.error = Some(e.to_string());
            return;
        }
    };
    let k = ed.doc.add_source(Arc::new(src));
    let mut all = ed.doc.picks();
    let at = at.min(all.len());
    all.insert(at, Pick { source: k, page: 0, rotate: 0 });
    set_pages(s, all, [at].into());
}

fn open_bytes(path: &Path) -> reader_core::Result<Arc<Bytes>> {
    crate::files::bytes(path).map(Arc::new)
}

/// The active tab's editor, opened on its first edit.
pub(crate) fn editor(s: &mut App) -> Option<&mut Editor> {
    editor_at(s, s.active)
}

/// Tab `i`'s editor, opened on its first edit.
pub(crate) fn editor_at(s: &mut App, i: usize) -> Option<&mut Editor> {
    let tab = s.tabs.get_mut(i)?;
    if tab.edit.editor.is_none() {
        let base = tab.doc.clone()?;
        let t0 = rune::time::now();
        // The file the tab shows, as read for it: not read again.
        let password = document::password(&tab.path);
        let doc = match base.engine_file() {
            Some(pdf) => edit::open_engine(pdf, password.as_deref(), Some(&tab.path)),
            None => open_bytes(&tab.path).and_then(|b| edit::open(b, password.as_deref(), Some(&tab.path))),
        };
        let doc = match doc {
            Ok(d) => d,
            Err(e) => {
                s.edit.error = Some(t::cant_edit(&tab.title, e));
                return None;
            }
        };
        let (keys, ckeys) = (doc.page_keys(), doc.content_keys());
        // The first press on a page opens it (to pick annotations), so it's timed.
        if s.trace {
            eprintln!("trace: editor opened for {} in {:.1} ms", tab.title, t0.elapsed().as_secs_f32() * 1000.0);
        }
        tab.edit.editor = Some(Editor { doc, base, saved: 0, rebased: false, saved_file: None, keys, ckeys, groups: Vec::new() });
    }
    tab.edit.editor.as_mut()
}

/// Give tab `i` an editor holding `doc`'s edits (restored from a recovery journal), unsaved,
/// and show them. `keys` and `ckeys` are the unedited document's (`EditDoc::page_keys`);
/// `rebased` says the tab's file no longer begins with the bytes the edits replay on.
pub fn restore(s: &mut App, i: usize, doc: EditDoc, rebased: bool, saved_file: Option<(u64, i128)>, keys: Vec<u64>, ckeys: Vec<u64>) -> bool {
    // The journal's own base, not the tab's file: a save may have written that whole since the
    // edits were made, renumbering its objects.
    let Ok(base) = doc.engine_document(0) else { return false };
    let Some(tab) = s.tabs.get_mut(i) else { return false };
    tab.edit.editor = Some(Editor { doc, base, saved: 0, rebased, saved_file, keys, ckeys, groups: Vec::new() });
    show(s, i);
    true
}

impl Editor {
    /// The file now holds this state (a save wrote it, `rewritten` when it wrote every object
    /// rather than appending; `file` is the file as it was left, for a later append): it's the
    /// clean point from here, and undo back to it makes the tab clean again.
    fn mark_saved(&mut self, rewritten: bool, file: Option<(u64, i128)>) {
        self.saved = self.doc.state_mark();
        self.rebased = rewritten;
        self.saved_file = file;
    }

    /// Operations from history index `from` to now are one step for undo and redo (a scan run's
    /// pages as they came; a replace's edits); called again as the run grows.
    pub fn join(&mut self, from: usize) {
        let end = self.doc.history().len();
        self.groups.retain(|g| g.end <= from);
        if end > from + 1 {
            self.groups.push(from..end);
        }
    }

    /// How many operations the next undo takes back, or redo puts back.
    fn step(&self, undo: bool) -> usize {
        let at = self.doc.history().len();
        let g = self.groups.iter().find(|g| if undo { g.end == at } else { g.start == at });
        g.map_or(1, |g| g.len())
    }
}

/// Apply an operation to tab `i`'s editor without showing it yet (a scanned page waits for its
/// journal, `scan`). The tab's editor must be open.
#[cfg(any(feature = "scanner", feature = "agents"))]
pub(crate) fn apply_to(s: &mut App, i: usize, op: Op) -> Result<reader_ops::edit::OpResult, String> {
    let Some(ed) = s.tabs.get_mut(i).and_then(|t| t.edit.editor.as_mut()) else { return Err("no editor".into()) };
    let before = ed.doc.history().len();
    let r = ed.doc.apply(op).map_err(|e| e.to_string())?;
    // A new operation ends what could be redone, and the groups among it.
    ed.groups.retain(|g| g.end <= before);
    Ok(r)
}

/// Tab `i`'s edits replaced by `doc`: a copy of them with operations applied since (off the UI
/// thread), left as applying those operations here (`apply_to`) would. The history's length
/// before them.
pub(crate) fn take_applied(s: &mut App, i: usize, doc: EditDoc) -> Option<usize> {
    let ed = s.tabs.get_mut(i)?.edit.editor.as_mut()?;
    let before = ed.doc.history().len();
    ed.groups.retain(|g| g.end <= before);
    ed.doc = doc;
    Some(before)
}

/// A document tool's work (an agent's, or the find bar's replace) as one undo step: `after`, the
/// copy of the document's edits it ran on (its operations, and the files it added as sources,
/// applied off the UI thread), takes the document's place if the document is as it was read (its
/// rev, and the files its pages come from). Replaying the operations here instead set each changed paragraph or run again on the UI
/// thread: an agent's replace of 87 matches in attention.pdf (60 operations) held the window
/// 840–880 ms; the swap takes under 0.1 ms. The step's start and end in the history.
pub(crate) fn apply_ops(s: &mut App, i: usize, rev: u64, first_source: usize, after: EditDoc) -> Result<(usize, usize), String> {
    let now = s.tabs[i].edit.rev();
    let changed = || format!("the document changed since you read it (its rev is now {now}); look again");
    if now != rev {
        return Err(changed());
    }
    let Some(ed) = editor_at(s, i) else { return Err(s.edit.error.clone().unwrap_or_else(|| "it can't be edited".into())) };
    if ed.doc.source_count() != first_source {
        return Err(changed());
    }
    let before = take_applied(s, i, after).ok_or("no editor")?;
    let ed = s.tabs[i].edit.editor.as_mut().ok_or("no editor")?;
    ed.join(before);
    let end = ed.doc.history().len();
    show(s, i);
    Ok((before, end))
}

/// Apply an operation to the active tab and show the result.
pub fn apply(s: &mut App, op: Op) -> Option<reader_ops::edit::OpResult> {
    // A new edit ends the generated outline's Undo note (`bookmarks::accept` sets it after).
    s.edit.ol.applied = None;
    let ed = editor(s)?;
    let before = ed.doc.history().len();
    match ed.doc.apply(op) {
        Ok(r) => {
            ed.groups.retain(|g| g.end <= before);
            s.edit.error = None;
            show(s, s.active);
            Some(r)
        }
        Err(e) => {
            s.edit.error = Some(e.to_string());
            None
        }
    }
}

/// Apply an operation to tab `i` (a document script's form change, which may come from a tab in
/// the background) as one undo step, and show it. False when it failed (said as `apply` says it).
pub(crate) fn apply_at(s: &mut App, i: usize, op: Op) -> bool {
    s.edit.ol.applied = None;
    let Some(ed) = editor_at(s, i) else { return false };
    let before = ed.doc.history().len();
    match ed.doc.apply(op) {
        Ok(_) => {
            ed.groups.retain(|g| g.end <= before);
            s.edit.error = None;
            show(s, i);
            true
        }
        Err(e) => {
            s.edit.error = Some(e.to_string());
            false
        }
    }
}

/// Apply an operation to tab `i` without recording an undo step or clearing redo (a document
/// script timer tick updating a live field), and show it.
pub(crate) fn apply_unrecorded_at(s: &mut App, i: usize, op: Op) -> bool {
    let Some(ed) = editor_at(s, i) else { return false };
    match ed.doc.apply_unrecorded(op) {
        Ok(_) => {
            s.edit.error = None;
            show(s, i);
            true
        }
        Err(e) => {
            s.edit.error = Some(e.to_string());
            false
        }
    }
}

/// Tab `i`'s document as it is now is its clean point: what its open scripts drew into its form
/// as it opened isn't a change to save (closing doesn't ask about it).
pub(crate) fn settle_clean(s: &mut App, i: usize) {
    if let Some(ed) = s.tabs.get_mut(i).and_then(|t| t.edit.editor.as_mut()) {
        ed.saved = ed.doc.state_mark();
    }
}

/// Something to undo or redo in the document in view (Undo and Redo show, and run, only then).
pub fn can_undo(s: &App) -> bool {
    s.tab().and_then(|t| t.edit.editor.as_ref()).is_some_and(|ed| ed.doc.can_undo())
}

pub fn can_redo(s: &App) -> bool {
    s.tab().and_then(|t| t.edit.editor.as_ref()).is_some_and(|ed| ed.doc.can_redo())
}

pub fn undo(s: &mut App) {
    s.edit.ol.applied = None;
    let Some(ed) = s.tab_mut().and_then(|t| t.edit.editor.as_mut()) else { return };
    if !ed.doc.can_undo() {
        return;
    }
    let n = ed.step(true);
    if let Err(e) = if n > 1 { ed.doc.undo_many(n) } else { ed.doc.undo() } {
        s.edit.error = Some(e.to_string());
    }
    clamp_selection(s);
    show(s, s.active);
    // Undo never runs a document's scripts again: the step holds what they made.
    crate::js::undone(s);
}

pub fn redo(s: &mut App) {
    s.edit.ol.applied = None;
    let Some(ed) = s.tab_mut().and_then(|t| t.edit.editor.as_mut()) else { return };
    if !ed.doc.can_redo() {
        return;
    }
    for _ in 0..ed.step(false) {
        if let Err(e) = ed.doc.redo() {
            s.edit.error = Some(e.to_string());
            break;
        }
    }
    clamp_selection(s);
    show(s, s.active);
    crate::js::undone(s);
}

fn clamp_selection(s: &mut App) {
    let Some(tab) = s.tab_mut() else { return };
    let n = tab.edit.editor.as_ref().map_or(0, |e| e.doc.page_count());
    tab.edit.selected.retain(|p| *p < n);
}

/// Show tab `i`'s edits: a new preview replaces the shown document, keeping what was rendered
/// (and recognised) for pages the edit didn't change, and the page in view.
pub(crate) fn show(s: &mut App, i: usize) {
    let (viewport, scale) = (s.viewport, s.scale);
    let Some(tab) = s.tabs.get_mut(i) else { return };
    let Some(ed) = tab.edit.editor.as_mut() else { return };
    let t0 = rune::time::now();
    let doc = if !ed.doc.has_overlay() {
        Ok(ed.base.clone())
    } else {
        ed.doc.overlay().and_then(|o| ed.base.with_overlay(o))
    };
    let doc = match doc {
        Ok(d) => d,
        Err(e) => {
            s.edit.error = Some(t::cant_show_edit(e));
            return;
        }
    };
    let keys = ed.doc.page_keys();
    let mut first: HashMap<u64, usize> = HashMap::new();
    for (p, k) in ed.keys.iter().enumerate() {
        first.entry(*k).or_insert(p);
    }
    let pairs: Vec<(usize, usize)> = keys.iter().enumerate().filter_map(|(j, k)| first.get(k).map(|&p| (p, j))).collect();
    let ckeys = ed.doc.content_keys();
    let mut cfirst: HashMap<u64, usize> = HashMap::new();
    for (p, k) in ed.ckeys.iter().enumerate() {
        cfirst.entry(*k).or_insert(p);
    }
    let ocr_pairs: Vec<(usize, usize)> = ckeys.iter().enumerate().filter_map(|(j, k)| cfirst.get(k).map(|&p| (p, j))).collect();
    ed.ckeys = ckeys;
    ed.keys = keys;
    tab.edit.fields = edit::forms::fields(&ed.doc);
    let old = tab.doc.replace(doc.clone());
    // Another document: its annotations may have moved, so the 3D viewport and the page's model
    // cache are for a file that is no longer on screen.
    tab.scene3d.on_doc_change();
    let old_sizes = tab.view.layout.sizes.clone();
    let sizes = Arc::new(doc.page_sizes());
    // Pages the edit changed in place (an annotation added): their old pixels stay up, marked
    // provisional, until the new ones land, so the page doesn't flash white.
    let kept: std::collections::HashSet<usize> = pairs.iter().map(|&(_, j)| j).collect();
    let redrawn: std::collections::HashSet<usize> = (0..sizes.len()).filter(|j| !kept.contains(j) && old_sizes.get(*j) == sizes.get(*j)).collect();
    relay(&mut tab.view, sizes.clone(), &pairs, viewport, scale);
    // A document split against itself: its other view too, in its own pane.
    if let Some(v) = &mut tab.second {
        let vp = if v.viewport[0] > 0.0 { v.viewport } else { viewport };
        relay(v, sizes, &pairs, vp, scale);
    }
    let query = tab.search.query.clone();
    // The outline follows page edits and its own (`Op::SetOutline`), and their undoing.
    let rows = crate::app::outline_rows(&doc.outline());
    // A page edit leaves the entries as they were, and the reader's folding with them.
    let keep = crate::outline::same(&tab.outline, &rows);
    tab.outline = rows;
    tab.ov.rebuild(&tab.outline, keep);
    let rows = tab.outline.len();
    s.edit.ol.selected = s.edit.ol.selected.filter(|i| *i < rows);
    s.edit.ol.renaming = s.edit.ol.renaming.filter(|i| *i < rows);
    // The edit shows a new document: the old one's clips stop (their keys name it).
    crate::media::replaced(&mut s.media, old.as_ref(), &doc);
    if let Some(old) = old {
        let (o, n) = (old.id(), doc.id());
        s.renderer.replace_doc(o, n, &pairs);
        if let Some(g) = &s.gpu {
            g.replace_doc(o, n, &pairs, &redrawn);
        }
        let to: HashMap<usize, Vec<usize>> = pairs.iter().fold(HashMap::new(), |mut m, &(a, b)| {
            m.entry(a).or_default().push(b);
            m
        });
        for map in [&mut s.tiles, &mut s.edit.thumbs] {
            let moved: Vec<(TileKey, Shown)> = map.extract_if(|k, _| k.doc == o).collect();
            for (k, sh) in moved {
                // Pixels are shared handles: a duplicated page shows the same ones twice.
                for &p in to.get(&(k.page as usize)).into_iter().flatten() {
                    map.insert(TileKey { doc: n, page: p as u32, ..k }, Shown { px: sh.px.clone(), lent: sh.lent.clone(), ..sh });
                }
                // Not lent: a lent tile isn't rendered again (`tiles::sync`), and these are the
                // page as it was, to be replaced (the edit never showed until the page was let go).
                if redrawn.contains(&(k.page as usize)) && !map.contains_key(&TileKey { doc: n, ..k }) {
                    map.insert(TileKey { doc: n, ..k }, Shown { provisional: true, lent: None, ..sh });
                }
            }
        }
        for &(p, j) in &ocr_pairs {
            if let Some(ocr) = old.ocr_page(p) {
                let _ = doc.set_ocr(j, (*ocr).clone());
            }
        }
        s.ocr.carry(o, n, &ocr_pairs);
        s.prefetched.retain(|(d, _)| *d != o);
    }
    if s.trace {
        eprintln!("trace: {:>7.1} ms edit shown: {} pages in {:.1} ms, {} kept", crate::app::process_ms(), doc.page_count(), t0.elapsed().as_secs_f32() * 1000.0, pairs.len());
    }
    if !query.trim().is_empty() {
        s.start_search(query);
    }
    crate::tiles::sync(s);
}

// ---- Page operations on the active tab's selection ----

/// The selected pages, or the page in view when none is selected.
/// A view of an edited document laid out for its new pages, the page in view kept in view
/// (where it went, if it moved).
fn relay(v: &mut crate::tab::View, sizes: Arc<Vec<reader_core::Size>>, pairs: &[(usize, usize)], viewport: [f32; 2], scale: f32) {
    let last = sizes.len().saturating_sub(1);
    v.selection = None;
    v.relay(sizes, |p| pairs.iter().find(|(o, _)| *o == p).map_or(p.min(last), |(_, j)| *j), viewport, scale);
}

/// What a selection command acts on: the pages selected where they show, else the page in view.
pub(crate) fn targets(s: &App) -> Vec<usize> {
    let Some(tab) = s.tab() else { return vec![] };
    match page_commands::selected(s) {
        Some(sel) => sel.iter().copied().collect(),
        None => vec![tab.view.vis.current.min(tab.view.layout.len().saturating_sub(1))],
    }
}

fn picks(s: &mut App) -> Option<Vec<Pick>> {
    editor(s).map(|e| e.doc.picks())
}

pub(crate) fn set_pages(s: &mut App, picks: Vec<Pick>, select: BTreeSet<usize>) {
    if apply(s, Op::SetPages { picks, options: Default::default() }).is_some()
        && let Some(tab) = s.tab_mut()
    {
        tab.edit.anchor = select.first().copied();
        tab.edit.selected = select;
    }
}

pub fn rotate(s: &mut App, degrees: i32) {
    let pages = targets(s);
    if !pages.is_empty() {
        apply(s, Op::Rotate { pages, degrees, absolute: false });
    }
}

pub fn delete(s: &mut App) {
    let pages = targets(s);
    let Some(all) = picks(s) else { return };
    if pages.len() >= all.len() {
        s.edit.error = Some(t::needs_a_page().into());
        return;
    }
    let first = pages[0];
    let kept: Vec<Pick> = all.into_iter().enumerate().filter(|(i, _)| !pages.contains(i)).map(|(_, p)| p).collect();
    let at = first.min(kept.len() - 1);
    set_pages(s, kept, [at].into());
}

pub fn duplicate(s: &mut App) {
    let pages = targets(s);
    let Some(all) = picks(s) else { return };
    let mut out = Vec::with_capacity(all.len() + pages.len());
    let mut copies = BTreeSet::new();
    for (i, p) in all.into_iter().enumerate() {
        out.push(p);
        if pages.contains(&i) {
            copies.insert(out.len());
            out.push(p);
        }
    }
    set_pages(s, out, copies);
}

/// Move the selected pages to before page `to` (`to` = the page count: to the end).
pub fn move_to(s: &mut App, to: usize) {
    let pages = targets(s);
    let Some(all) = picks(s) else { return };
    let to = to.min(all.len());
    let moving: Vec<Pick> = pages.iter().map(|&i| all[i]).collect();
    let at = to - pages.iter().filter(|&&i| i < to).count();
    let mut rest: Vec<Pick> = all.iter().enumerate().filter(|(i, _)| !pages.contains(i)).map(|(_, p)| *p).collect();
    let n = moving.len();
    rest.splice(at..at, moving);
    if rest == all {
        return;
    }
    set_pages(s, rest, (at..at + n).collect());
}

/// Insert every page of `files` before page `at`.
pub fn insert_files(s: &mut App, files: &[PathBuf], at: usize) {
    let Some(mut all) = picks(s) else { return };
    let at = at.min(all.len());
    let mut new = Vec::new();
    for f in files {
        let Some(ed) = s.tab_mut().and_then(|t| t.edit.editor.as_mut()) else { return };
        let index = ed.doc.source_count();
        match open_bytes(f).and_then(|b| edit::source(b, None, Some(f), index as u16)) {
            Ok(src) => {
                let n = src.page_refs().len();
                let k = ed.doc.add_source(Arc::new(src));
                new.extend((0..n).map(|page| Pick { source: k, page, rotate: 0 }));
            }
            Err(e) => {
                s.edit.error = Some(t::cant_insert(f.display(), e));
                return;
            }
        }
    }
    let n = new.len();
    all.splice(at..at, new);
    set_pages(s, all, (at..at + n).collect());
}

/// Insert from file… after the selection or the page in view (`page_commands::insert_gap`).
pub fn insert_dialog(s: &mut App, tx: &mut Tx) {
    insert_dialog_at(s, page_commands::insert_gap(s), tx);
}

/// Insert from file… before page `at`; the gap's line shows while the dialog is open.
pub fn insert_dialog_at(s: &mut App, at: usize, tx: &mut Tx) {
    s.edit.inserting = Some(at);
    let options = FileDialogOptions { title: t::insert_dialog_title().into(), ..Default::default() }.filter("PDF", &["pdf"]);
    crate::files::ask_open(tx, options, move |s: &mut App, paths, _tx| {
        s.edit.inserting = None;
        if !paths.is_empty() {
            insert_files(s, &paths, at);
        }
        paths.iter().for_each(|p| crate::files::release(p));
    });
}

/// The file at `path` as a save left it: its length and modified time, or none where it can't
/// be read (the browser holds files in memory).
fn file_stamp(path: &Path) -> Option<(u64, i128)> {
    let m = std::fs::metadata(path).ok()?;
    let at = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos() as i128);
    Some((m.len(), at))
}

/// Write the selected pages (as edited) to a new file.
pub fn extract_dialog(s: &mut App, tx: &mut Tx) {
    let Some(tab) = s.tab() else { return };
    let stem = tab.path.file_stem().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let options = FileDialogOptions { title: t::extract_dialog_title().into(), file_name: Some(t::extract_file_name(stem)), ..Default::default() }.filter("PDF", &["pdf"]);
    let pages = targets(s);
    crate::files::ask_save(tx, options, move |s: &mut App, target, _tx| extract(s, &pages, &crate::files::path_of(&target)));
}

pub fn extract(s: &mut App, pages: &[usize], path: &Path) {
    let Some(ed) = editor(s) else { return };
    let mut doc = ed.doc.clone();
    let all = doc.picks();
    let picks: Vec<Pick> = pages.iter().filter_map(|&i| all.get(i).copied()).collect();
    let res = doc.apply(Op::SetPages { picks, options: Default::default() }).map_err(|e| e.to_string()).and_then(|_| {
        // A new file: no other app's version to meet.
        write(&doc, path, false, false, None).map_err(|e| match e {
            Unsaved::Failed(why) => why,
            Unsaved::Changed => t::cant_save(path.display(), "changed"),
        })
    });
    s.edit.error = res.err();
}

/// Download…: a copy of the active tab's document through the browser's save picker (a
/// download where it has none), written as Save As writes, while the tab stays on its own file
/// (a Google Drive file's tab, src/drive).
#[cfg(target_arch = "wasm32")]
pub fn download_copy(s: &mut App, tx: &mut Tx) {
    let Some(tab) = s.tab().filter(|t| t.doc.is_some()) else { return };
    let (id, name) = (tab.id, tab.path.file_name().map(|n| n.to_string_lossy().into_owned()));
    let options = FileDialogOptions { title: t::save_as_title().into(), file_name: name, ..Default::default() }.filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, move |s: &mut App, target, _tx| {
        let Some(i) = s.tabs.iter().position(|t| t.id == id) else { return };
        if i == s.active {
            commit_typing(s);
        }
        let active = s.active;
        s.active = i;
        let ok = editor(s).is_some();
        s.active = active;
        let Some(ed) = s.tabs[i].edit.editor.as_ref().filter(|_| ok) else { return };
        let path = crate::files::path_of(&target);
        // A new file: no other app's version to meet.
        let res = write(&ed.doc, &path, false, true, None).map(|_| ()).map_err(|e| match e {
            Unsaved::Failed(why) => why,
            Unsaved::Changed => t::cant_save(path.display(), "changed"),
        });
        s.edit.error = res.err();
    });
}

// ---- Saving ----

/// Areas the document's redactions removed, where they still are: those not followed by an edit
/// that moves pages or changes their geometry (those were checked when applied).
fn redactions(doc: &EditDoc) -> Vec<(usize, Vec<[f64; 4]>)> {
    let h = doc.history();
    let mut out = Vec::new();
    for (i, op) in h.iter().enumerate() {
        if let Op::Redact { areas, .. } = op
            && !h[i + 1..].iter().any(|o| matches!(o, Op::SetPages { .. } | Op::Rotate { .. } | Op::Crop { .. } | Op::Uncrop { .. } | Op::Resize { .. }))
        {
            out.extend(areas.iter().cloned());
        }
    }
    out
}

/// Save with redactions: always a full rewrite, to a file beside the target, whose text is
/// extracted again (nothing may be left under a redaction) before it replaces the target.
fn write_redacted(doc: &EditDoc, path: &Path, in_place: bool, areas: &[(usize, Vec<[f64; 4]>)]) -> Result<reader_ops::edit::SaveReport, String> {
    // A random name beside the target (the save renames over it): nothing can be planted there ahead.
    let tmp = crate::files::temp_beside(path, "redacted");
    let mut o = SaveOptions { mode: reader_ops::edit::SaveMode::Rewrite, new_file: !in_place, ..Default::default() };
    document::keep_encrypted(doc, doc.source(0).path.as_deref().unwrap_or(path), &mut o).map_err(|e| t::cant_save(path.display(), e))?;
    let res = (|| {
        let report = crate::files::save_doc(doc, &tmp, false, &o).map_err(|e| t::cant_save(path.display(), e))?;
        if report.mode != "rewrite" {
            return Err(t::not_saved_appended(path.display()));
        }
        let check = crate::files::open_document(&tmp, o.encrypt.as_ref().map(|e| e.user_password.as_str())).map_err(t::not_saved_doesnt_open)?;
        if check.page_count() != doc.page_count() {
            return Err(t::not_saved_page_count(check.page_count() as u64, doc.page_count()));
        }
        match engine::leftover(&check, areas) {
            Ok((0, _)) => {}
            Ok((n, sample)) => return Err(t::not_saved_redactions(n as u64, sample)),
            Err(e) => return Err(t::not_saved_unchecked(e)),
        }
        drop(check);
        crate::files::replace(&tmp, path).map_err(|e| t::cant_save(path.display(), e))?;
        Ok(report)
    })();
    if res.is_err() {
        crate::files::remove(&tmp);
    }
    res
}

/// Save atomically, checked before it replaces the file. `whole` writes every object instead of
/// appending: a file read repaired needs it (an update would carry the damage forward, and the
/// read-back that checks the save would trip on the original's own cross-reference data), and so
/// does a file that no longer begins with the document as opened (a save wrote it whole, or to
/// another file): an update appended to the document's own bytes would drop what that file holds.
fn write(doc: &EditDoc, path: &Path, in_place: bool, whole: bool, saved_file: Option<(u64, i128)>) -> Result<reader_ops::edit::SaveReport, Unsaved> {
    if doc.history().iter().any(|o| matches!(o, Op::Redact { .. })) {
        // Written beside it and renamed over it, past `EditDoc::save`'s own question.
        if in_place && !doc.file_fits(path, saved_file) {
            return Err(Unsaved::Changed);
        }
        return write_redacted(doc, path, in_place, &redactions(doc)).map_err(Unsaved::Failed);
    }
    let mode = if whole { reader_ops::edit::SaveMode::Rewrite } else { Default::default() };
    let mut o = SaveOptions { new_file: !in_place, mode, saved_file, ..Default::default() };
    document::keep_encrypted(doc, doc.source(0).path.as_deref().unwrap_or(path), &mut o).map_err(|e| Unsaved::Failed(t::cant_save(path.display(), e)))?;
    // `EditDoc::save` reads the new file back (it parses, with every page) before it replaces
    // the old one, so a bad write never reaches the file; nor over one another app changed.
    crate::files::save_doc(doc, path, in_place, &o).map_err(|e| match e.kind {
        reader_core::ErrorKind::Changed => Unsaved::Changed,
        _ => Unsaved::Failed(t::cant_save(path.display(), e)),
    })
}

/// Why a save didn't write the file.
enum Unsaved {
    /// Another app changed the file since: the person chooses what to do (recovery::changed_dialog).
    Changed,
    Failed(String),
}

/// What's being typed into a form field, a text edit, a text box or a note, taken into the
/// document before a save. (A note's or text box's text was left out: saved empty, and the
/// editor went with the reload, its text lost.)
pub(crate) fn commit_typing(s: &mut App) {
    let _ = forms::commit(s);
    text_edit::commit(s);
    text_box::commit(s);
    markup::close_note(s);
}

/// Save tab `i` to its file (an incremental update where the save policy allows, else a
/// rewrite), or to `to` (Save As: a compact rewrite). The tab keeps its editor: the edits, the
/// undo and redo of them, and the pages already rendered stay, and the saved state becomes the
/// clean point (undoing back to it makes the tab clean, a new edit from before it doesn't). A
/// save that wrote redactions starts the history again: what they removed is gone once saved.
pub fn save(s: &mut App, i: usize, to: Option<PathBuf>) -> bool {
    save_to(s, i, to, false)
}

/// Save tab `i` over its file that another app changed since: the person's version replaces
/// that app's (Save anyway), written whole.
pub fn save_over(s: &mut App, i: usize) -> bool {
    save_to(s, i, None, true)
}

fn save_to(s: &mut App, i: usize, to: Option<PathBuf>, over: bool) -> bool {
    if i == s.active {
        commit_typing(s);
    }
    // The document's Will Save scripts: what they change is saved with it.
    crate::js::will_save(s, i);
    // A scan still coming in, or its text still being read: saved once they're done.
    if crate::scan::wait_to_save(s, i, &to) {
        return false;
    }
    // One file, one tab: Save As over a file another tab shows closes that tab once it's written
    // (its document is the file replaced); one with unsaved changes isn't saved over, which would
    // leave its changes on a file that's gone (the tablet tabs' rename keeps the same rule).
    let other = to.as_ref().and_then(|p| {
        let p = std::fs::canonicalize(p).unwrap_or_else(|_| p.clone());
        s.tabs.iter().enumerate().find(|&(j, t)| j != i && t.path == p).map(|(_, t)| (t.id, t.edit.dirty()))
    });
    if let Some((_, true)) = other {
        let why = t::cant_save(to.as_deref().unwrap_or(Path::new("")).display(), t::save_as_open_elsewhere());
        crate::recovery::save_failed(s, i, &why);
        s.edit.error = Some(why);
        return false;
    }
    let Some(tab) = s.tabs.get_mut(i) else { return false };
    let path = to.clone().unwrap_or_else(|| tab.path.clone());
    let in_place = to.as_ref().is_none_or(|p| *p == tab.path);
    // Google Drive's New: an untitled document whose first save makes the file, edited or not.
    let new_place = tab.edit.untitled && crate::files::new_place(&tab.path);
    if (tab.edit.editor.is_none() || !tab.edit.dirty()) && in_place && !new_place {
        return true;
    }
    if tab.edit.editor.is_none() {
        let active = s.active;
        s.active = i;
        let ok = editor(s).is_some();
        s.active = active;
        if !ok {
            return false;
        }
    }
    let tab = &mut s.tabs[i];
    if tab.edit.untitled && in_place && !new_place {
        // It has no place of its own yet: Save asks (save_command).
        return false;
    }
    // Scanned pages' recognised text, laid over them in the file.
    crate::scan::text_layers(s, i);
    let tab = &mut s.tabs[i];
    let ed = tab.edit.editor.as_ref().expect("editor");
    let (id, texts) = (tab.id, ed.doc.history().iter().any(|o| matches!(o, Op::EditText { .. } | Op::EditBlock { .. } | Op::CloseUp { .. })));
    let redacted = ed.doc.history().iter().any(|o| matches!(o, Op::Redact { .. }));
    let whole = ed.rebased || tab.damaged.is_some();
    let saved_file = ed.saved_file;
    let t0 = rune::time::now();
    let mode = match write(&ed.doc, &path, in_place && !over, whole || over, saved_file) {
        Ok(r) => {
            if s.trace {
                eprintln!("trace: {:>7.1} ms saved {} ({}: {}) in {:.1} ms", crate::app::process_ms(), path.display(), r.mode, r.reason, t0.elapsed().as_secs_f32() * 1000.0);
            }
            r.mode
        }
        Err(Unsaved::Changed) => {
            // Nothing written, the edits stay (journaled): the person chooses.
            crate::recovery::file_changed(s, i);
            return false;
        }
        Err(Unsaved::Failed(e)) => {
            // The file is as it was and the edits stay, journaled (recovery.rs).
            reader_log::error!("can't save {}: {e}", path.display());
            crate::recovery::save_failed(s, i, &e);
            s.edit.error = Some(e);
            return false;
        }
    };
    s.edit.error = None;
    if let Some((other, _)) = other {
        s.close_tab_id(other);
    }
    let Some(i) = s.tabs.iter().position(|t| t.id == id) else { return true };
    // (A signed file is appended to: text replaced stays in it, and that's said.)
    text_edit::saved(s, id, texts, mode == "incremental");
    crate::recovery::saved(s, i);
    if std::mem::take(&mut s.tabs[i].edit.untitled) {
        image_pages::forget(&s.tabs[i].path);
    }
    if redacted {
        // What redactions removed is gone once saved, as their confirmation says: the history
        // starts again, so undo can't bring the content back. (A compressed, encrypted or
        // repaired copy starts it again too, `reopen`.)
        reopen(s, i, path);
        return true;
    }
    // The file holds the document's state now: its history stays, so undo goes back before the
    // save; the clean point is that state's mark. A rewrite (Save As, a repaired file) leaves the
    // file no longer beginning with the document as opened: the next save writes it whole too.
    let tab = &mut s.tabs[i];
    tab.damaged = None;
    if let Some(ed) = tab.edit.editor.as_mut() {
        // The file as this save left it, appended or whole: the next save over it knows it as
        // its own (`EditDoc::file_fits`), not another app's.
        ed.mark_saved(mode == "rewrite", file_stamp(&path));
    }
    if tab.path != path {
        tab.title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        tab.path = path;
    }
    // After the clean point: what the Did Save scripts change is an edit after the save.
    crate::js::did_save(s, i);
    s.mark_dirty();
    true
}

/// ⌘S: save the active tab where it is, or ask where for an untitled one.
pub fn save_command(s: &mut App, tx: &mut Tx) {
    // In the browser a file opened has nowhere to be written back: Save asks where (files.rs).
    // A Google Drive file the person can only view is saved as a new file of theirs in Drive.
    #[cfg(target_arch = "wasm32")]
    if s.tab().is_some_and(|t| crate::drive::read_only(&t.path)) {
        crate::drive::save_as(s);
        return;
    }
    if s.tab().is_some_and(|t| (t.edit.untitled && !crate::files::new_place(&t.path)) || !crate::files::has_place(&t.path)) {
        save_as_dialog(s, tx);
    } else {
        let i = s.active;
        save(s, i, None);
    }
}

/// A save that never reached its place (the browser's upload to Google Drive failed, or its
/// sign-in was cancelled, src/drive): the tab's changes count as unsaved again, so closing asks
/// and Save sends them once more.
#[cfg(target_arch = "wasm32")]
pub(crate) fn not_saved(s: &mut App, path: &Path) {
    for tab in s.tabs.iter_mut().filter(|t| t.path == path) {
        if let Some(ed) = tab.edit.editor.as_mut() {
            // No state's mark: the document is at none the file holds.
            ed.saved = u64::MAX;
        }
    }
    s.mark_dirty();
}

/// Show a file an operation wrote whole (a compressed, encrypted or repaired copy, which the
/// edits' history no longer describes): same pages, so everything rendered stays; the history
/// starts again. A save keeps the editor instead (`save`).
pub(crate) fn reopen(s: &mut App, i: usize, path: PathBuf) {
    let Ok(doc) = crate::files::open_document(&path, document::password(&path).as_deref()) else { return };
    s.edit.mk.picked = None;
    let tab = &mut s.tabs[i];
    tab.edit.revs = tab.edit.rev() + 1;
    tab.edit.editor = None;
    // Agents' steps were ranges of the history that's gone.
    s.agents.steps.remove(&tab.id);
    if tab.path != path {
        tab.title = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_else(|| path.display().to_string());
        tab.path = path;
    }
    let n = doc.page_count();
    // The file written reads without repairs (or, saved over a damaged one, is checked again).
    tab.damaged = None;
    let old = tab.doc.replace(doc.clone());
    tab.scene3d.on_doc_change();
    crate::repair::check(tab);
    crate::media::replaced(&mut s.media, old.as_ref(), &doc);
    if let Some(old) = old {
        let pairs: Vec<(usize, usize)> = (0..n).map(|p| (p, p)).collect();
        let (o, nid) = (old.id(), doc.id());
        s.renderer.replace_doc(o, nid, &pairs);
        if let Some(g) = &s.gpu {
            g.replace_doc(o, nid, &pairs, &Default::default());
        }
        for map in [&mut s.tiles, &mut s.edit.thumbs] {
            let moved: Vec<(TileKey, Shown)> = map.extract_if(|k, _| k.doc == o).collect();
            map.extend(moved.into_iter().map(|(k, sh)| (TileKey { doc: nid, ..k }, sh)));
        }
        for p in 0..n {
            if let Some(ocr) = old.ocr_page(p) {
                let _ = doc.set_ocr(p, (*ocr).clone());
            }
        }
        s.ocr.carry(o, nid, &pairs);
        s.prefetched.retain(|(d, _)| *d != o);
    }
    s.mark_dirty();
    crate::tiles::sync(s);
}

pub fn save_as_dialog(s: &mut App, tx: &mut Tx) {
    save_as_then(s, tx, |_, _| {});
}

/// Save As, then `then` once the file is written (a picker cancelled, or a save that failed,
/// doesn't go on).
pub fn save_as_then(s: &mut App, tx: &mut Tx, then: fn(&mut App, &mut Tx)) {
    let Some(tab) = s.tab() else { return };
    if tab.doc.is_none() {
        return;
    }
    let (id, name) = (tab.id, tab.path.file_name().map(|n| n.to_string_lossy().into_owned()));
    // An untitled document's file is under the cache: the dialog starts where it likes.
    let (name, directory) = if tab.edit.untitled { (Some(format!("{}.pdf", tab.title)), None) } else { (name, tab.path.parent().map(Path::to_path_buf)) };
    let options = FileDialogOptions { title: t::save_as_title().into(), file_name: name, directory, ..Default::default() }.filter("PDF", &["pdf"]);
    crate::files::ask_save(tx, options, move |s: &mut App, target, tx| {
        if let Some(i) = s.tabs.iter().position(|t| t.id == id)
            && save(s, i, Some(crate::files::path_of(&target)))
        {
            then(s, tx);
        }
    });
}

// ---- Unsaved changes ----

/// "Save changes to …?" while closing a tab or the window with unsaved edits.
pub fn closing_dialog(s: &App, k: &rune_kit::Kit, layer: &mut Vec<rune::El>) {
    use rune_kit::{Button, ButtonVariant, Dialog};
    let Some(closing) = s.edit.closing else { return };
    // Its Save met a file another app changed: that question first (recovery::changed_dialog).
    if s.recovery.changed.is_some() {
        return;
    }
    let Some(tab) = asked(s, closing).and_then(|i| s.tabs.get(i)) else { return };
    let title = t::save_changes(&tab.title);
    let actions = rune::row()
        .w_full()
        .padding(16.0)
        .gap(8.0)
        .child(Button::new(t::dont_save()).variant(ButtonVariant::Ghost).on_press(|s: &mut App, tx: &mut Tx| settle(s, Some(false), tx)).build(k).key("dont-save"))
        .child(rune::el().grow(1.0))
        .child(Button::new(t::cancel()).variant(ButtonVariant::Ghost).on_press(|s: &mut App, tx: &mut Tx| settle(s, None, tx)).build(k).key("cancel"))
        .child(Button::new(t::save()).variant(ButtonVariant::Submit).shortcut("↩").on_press(|s: &mut App, tx: &mut Tx| settle(s, Some(true), tx)).build(k).key("save").default_button());
    let mut d = Dialog::new("closing", title).close_button(false).description(t::save_changes_about()).width(420.0).fit().open(true).on_close(|s: &mut App| {
        // Esc or a click outside cancels as Cancel does (`settle`).
        if matches!(s.edit.closing.take(), Some(Closing::Quit)) {
            crate::updater::view::quit_cancelled(s);
        }
    }).child(actions);
    if let Some(e) = &s.edit.error {
        d = d.child(rune::row().w_full().px(16.0).child(crate::chrome::inline_error("closing-error", e.clone(), k).grow(1.0)));
    }
    d.build(k, layer);
}

/// Closing tab `i` with unsaved changes asks first: true when it asked.
pub fn ask_before_closing(s: &mut App, i: usize) -> bool {
    if i == s.active {
        let _ = forms::commit(s);
        text_edit::commit(s);
        text_box::commit(s);
    }
    match s.tabs.get(i) {
        Some(t) if t.edit.dirty() => {
            s.edit.closing = Some(Closing::Tab(t.id));
            if i != s.active {
                s.activate(i);
            }
            true
        }
        _ => false,
    }
}

/// The window's close button: ask when any tab has unsaved changes.
pub fn on_close_request(s: &mut App, _tx: &mut Tx) -> rune::CloseResponse {
    match s.tabs.iter().position(|t| t.edit.dirty()) {
        Some(i) => {
            s.edit.closing = Some(Closing::Window);
            s.activate(i);
            rune::CloseResponse::Defer
        }
        None => rune::CloseResponse::Close,
    }
}

/// Quitting (⌘Q, the Dock's Quit, logout; macOS) asks about each edited tab first, as closing
/// the window does.
pub fn on_quit_request(s: &mut App, _tx: &mut Tx) -> rune::QuitResponse {
    match s.tabs.iter().position(|t| t.edit.dirty()) {
        Some(i) => {
            s.edit.closing = Some(Closing::Quit);
            s.activate(i);
            rune::QuitResponse::Defer
        }
        None => rune::QuitResponse::Quit,
    }
}

/// The answer to the unsaved-changes question: save (`Some(true)`), discard (`Some(false)`) or
/// cancel (`None`).
pub fn settle(s: &mut App, save_first: Option<bool>, tx: &mut Tx) {
    let Some(closing) = s.edit.closing.take() else { return };
    let Some(keep) = save_first else {
        if matches!(closing, Closing::Quit) {
            crate::updater::view::quit_cancelled(s);
        }
        return;
    };
    let Some(i) = asked(s, closing) else { return };
    if keep && (s.tabs[i].edit.untitled || !crate::files::has_place(&s.tabs[i].path)) {
        // Where to, first; the closing goes on once it's saved (cancelling keeps the tab).
        let id = s.tabs[i].id;
        let options = FileDialogOptions { title: t::save_as_title().into(), file_name: Some(format!("{}.pdf", s.tabs[i].title)), ..Default::default() }.filter("PDF", &["pdf"]);
        crate::files::ask_save(tx, options, move |s: &mut App, target, tx| {
            if let Some(i) = s.tabs.iter().position(|t| t.id == id) {
                if save(s, i, Some(crate::files::path_of(&target))) {
                    s.edit.closing = Some(closing);
                    settle(s, Some(false), tx);
                } else {
                    s.edit.closing = Some(closing);
                }
            }
        });
        return;
    }
    if keep {
        if !save(s, i, None) {
            // The question stays, with why the save failed under it; or, the file changed, goes
            // on from the changed file's question (closing_dialog waits behind it).
            s.edit.closing = Some(closing);
            s.recovery.failed = None;
            return;
        }
    } else {
        s.tabs[i].edit.discarded = true;
        if let Some(ed) = s.tabs[i].edit.editor.as_mut() {
            ed.saved = ed.doc.state_mark();
            crate::recovery::discard(s, i);
        }
    }
    go_on(s, closing, tx);
}

/// Closing or quitting goes on after the tab it asked about is saved or let go: the next edited
/// tab is asked about, or the tab, the window or the app closes.
pub fn go_on(s: &mut App, closing: Closing, tx: &mut Tx) {
    match closing {
        Closing::Tab(id) => s.close_tab_id(id),
        // The window asks about each edited tab in turn.
        Closing::Window => match s.tabs.iter().position(|t| t.edit.dirty()) {
            Some(next) => {
                s.activate(next);
                s.edit.closing = Some(Closing::Window);
            }
            None => tx.close_window(),
        },
        Closing::Quit => match s.tabs.iter().position(|t| t.edit.dirty()) {
            Some(next) => {
                s.activate(next);
                s.edit.closing = Some(Closing::Quit);
            }
            // In the browser, Update now's reload is the quit (updater/web.rs).
            #[cfg(target_arch = "wasm32")]
            None if s.updates.restarting => crate::updater::view::reload(s),
            // Quitting now doesn't ask again.
            None => tx.quit(),
        },
    }
}

/// The tab the question is about.
fn asked(s: &App, closing: Closing) -> Option<usize> {
    match closing {
        Closing::Tab(id) => s.tabs.iter().position(|t| t.id == id),
        Closing::Window | Closing::Quit => s.tabs.iter().position(|t| t.edit.dirty()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn editor() -> TabEdit {
        let doc = edit::open(Arc::new(Bytes::Owned(edit::blank_pdf(200.0, 300.0))), None, None).unwrap();
        let base = doc.engine_document(0).unwrap();
        let (keys, ckeys) = (doc.page_keys(), doc.content_keys());
        TabEdit { editor: Some(Editor { doc, base, saved: 0, rebased: false, saved_file: None, keys, ckeys, groups: Vec::new() }), ..Default::default() }
    }

    /// Save As over a file another tab shows: that tab closes when it's clean (one file, one tab;
    /// two tabs were left on one file), and the save is refused while it has unsaved changes.
    #[test]
    fn save_as_over_a_file_another_tab_shows() {
        let dir = std::env::temp_dir().join(format!("reader-save-as-open-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let (p, b) = (dir.join("p.pdf"), dir.join("b.pdf"));
        std::fs::write(&p, edit::blank_pdf(200.0, 300.0)).unwrap();
        std::fs::write(&b, edit::blank_pdf(300.0, 200.0)).unwrap();
        let p = std::fs::canonicalize(&p).unwrap();
        let mut s = crate::app::init_headless();
        s.tabs.clear();
        s.open_path(p.clone());
        s.open_path(b.clone());
        let at = |s: &App, path: &Path| s.tabs.iter().position(|t| t.path == path);
        let bi = at(&s, &std::fs::canonicalize(&b).unwrap()).unwrap();
        assert!(save(&mut s, bi, Some(p.clone())));
        assert_eq!(s.tabs.len(), 1, "the tab that showed the file replaced closed");
        assert_eq!(s.tabs[0].path, p);

        // An edited tab on the file: not saved over.
        s.open_path(b.clone());
        s.activate(at(&s, &p).unwrap());
        super::editor(&mut s).unwrap().doc.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
        let before = std::fs::read(&p).unwrap();
        let bi = at(&s, &std::fs::canonicalize(&b).unwrap()).unwrap();
        assert!(!save(&mut s, bi, Some(p.clone())));
        assert_eq!(std::fs::read(&p).unwrap(), before, "the edited tab's file stays as it was");
        assert_eq!(s.tabs.len(), 2);
        assert!(s.tabs[at(&s, &p).unwrap()].edit.dirty());
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn turn(te: &mut TabEdit) {
        te.editor.as_mut().unwrap().doc.apply(Op::Rotate { pages: vec![0], degrees: 90, absolute: false }).unwrap();
    }

    fn undo(te: &mut TabEdit) {
        te.editor.as_mut().unwrap().doc.undo().unwrap();
    }

    fn redo(te: &mut TabEdit) {
        te.editor.as_mut().unwrap().doc.redo().unwrap();
    }

    fn saved(te: &mut TabEdit) {
        te.editor.as_mut().unwrap().mark_saved(false, None);
    }

    /// A save is a point in the history, not a new stack: undo goes back before it and the tab
    /// is dirty; redo comes back to exactly it and the tab is clean; and an edit made from
    /// before it is another state the save's mark never names again.
    #[test]
    fn a_save_is_a_clean_point_in_the_same_history() {
        let mut te = editor();
        assert!(!te.dirty());
        turn(&mut te);
        assert!(te.dirty());
        saved(&mut te);
        assert!(!te.dirty());
        undo(&mut te);
        assert!(te.dirty(), "undoing the saved edit is a change");
        redo(&mut te);
        assert!(!te.dirty(), "redoing it is the saved state again");
        undo(&mut te);
        turn(&mut te);
        assert!(te.dirty());
        assert!(!te.editor.as_ref().unwrap().doc.can_redo(), "a new edit ends what could be redone");
        undo(&mut te);
        assert!(te.dirty(), "the state before the save is not the save, however the history grew");
        saved(&mut te);
        assert!(!te.dirty());
    }

    /// Undo after a save reaches back before it: an edit made after the save is undone, and the
    /// next press takes back the one saved.
    #[test]
    fn undo_after_a_save_reaches_back_before_it() {
        let mut te = editor();
        turn(&mut te);
        saved(&mut te);
        turn(&mut te);
        assert!(te.dirty());
        undo(&mut te);
        assert!(!te.dirty(), "the edit after the save is gone: clean again");
        undo(&mut te);
        assert!(te.dirty(), "the edit the save wrote is taken back too");
        assert!(!te.editor.as_ref().unwrap().doc.can_undo());
    }
}
