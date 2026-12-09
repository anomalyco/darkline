//! Editing through the C interface: one edit session per document over reader-ops' operations,
//! the desktop's own (`EditDoc`, `Op`, the recovery journal, undo and redo, the save policy), so
//! both apps edit as the desktop does.
//!
//! - A session (`reader_edit_begin`) opens the document's file again for editing, and journals its
//!   unsaved operations in the app's folder after each change (the desktop's journal format), so a
//!   crash loses none: the next session on the same file offers them (`reader_edit_recoverable`).
//! - Every change (an operation, undo, redo, recovery, a save) gives a `ReaderEditState` and what it
//!   redrew: `reader_edit_dirty` (page rectangles, or whole pages) and, when pages moved or changed
//!   size, `reader_edit_page_map`. The document as edited is a new document handle
//!   (`reader_edit_document`): keep showing the old one's tiles, render the dirty ones from the
//!   new, and swap each as it lands, so nothing flickers.
//! - Annotations: highlight, underline and strike-through from a selection; ink (pressure for a
//!   pencil or stylus), notes, rectangles, arrows and text boxes; listed, hit-tested, moved,
//!   resized, restyled and deleted. Page space throughout, as everywhere in this interface.
//! - Saves: in place (an incremental update where the file allows it, else rewritten; checked
//!   before anything is replaced; encrypted files stay encrypted) to the path the document was
//!   opened from or a descriptor open for writing on it, or to a new file.
//!
//! Further edits (form filling, signing, page operations, scanned pages) are further
//! `reader_edit_*` calls of the same shape: a change, its state and what it redrew.

use crate::*;
use reader_ops::Bytes;
use reader_ops::edit::annots::{self, Markup, PageAnnot, Shape};
use reader_ops::edit::journal::{self, Extra, Identity, Journal};
use reader_ops::edit::{self as ops, EditDoc, Op, Pick, SaveOptions};
use reader_ops::pdf::Ref;
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use zeroize::Zeroizing;

mod content;
mod forms;
mod js;
mod paragraph;
mod stamps;
mod text_box;
pub use content::*;
pub use forms::*;
pub use js::*;
pub use paragraph::*;
pub use stamps::*;
pub use text_box::*;

/// Annotation kinds (`ReaderAnnot::kind`, and what reader_edit_mark_selection and
/// reader_edit_add_shape make). OTHER: one this interface doesn't edit (a link, a form widget, a
/// stamp): it can be deleted, not changed.
pub const READER_MARKUP_OTHER: u32 = 0;
pub const READER_MARKUP_HIGHLIGHT: u32 = 1;
pub const READER_MARKUP_UNDERLINE: u32 = 2;
pub const READER_MARKUP_STRIKE: u32 = 3;
pub const READER_MARKUP_NOTE: u32 = 4;
pub const READER_MARKUP_INK: u32 = 5;
pub const READER_MARKUP_SQUARE: u32 = 6;
pub const READER_MARKUP_ARROW: u32 = 7;
pub const READER_MARKUP_TEXT_BOX: u32 = 8;
/// A signature placed here (reader_edit_add_signature_*): moved, resized and deleted, not
/// restyled.
pub const READER_MARKUP_SIGNATURE: u32 = 9;
/// A stamp placed here (reader_edit_place_stamp): moved, resized, turned and deleted; its text
/// is its words, for a screen reader.
pub const READER_MARKUP_STAMP: u32 = 10;
/// A 3D annotation (`/Subtype /3D`): listed by `reader_page_media`; never editable. Appended so
/// the existing kinds' numbers don't move.
pub const READER_MARKUP_3D: u32 = 11;

/// What can be done to an annotation (`ReaderAnnot::abilities`): move it, resize it (its
/// rectangle stretched to another), restyle it (colour, opacity, width, a note's or text box's
/// text). Text marks belong to their text: restyled only. Any annotation can be deleted.
pub const READER_ANNOT_MOVABLE: u32 = 1;
pub const READER_ANNOT_RESIZABLE: u32 = 2;
pub const READER_ANNOT_RESTYLABLE: u32 = 4;
/// Turned to any angle about its centre (reader_edit_turn_stamp).
pub const READER_ANNOT_TURNABLE: u32 = 8;

/// An edit session. Opaque; its calls are serialised (one at a time, from any thread), each may
/// block (it writes the journal): off the main thread.
pub struct ReaderEdit {
    session: Mutex<Session>,
}

/// A session's state after a change.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderEditState {
    /// Changes with every change.
    pub revision: u64,
    pub page_count: u32,
    /// 1 when the last change added, removed, moved or resized pages: lay out again, carrying
    /// pages over by reader_edit_page_map.
    pub pages_moved: u32,
    pub can_undo: u32,
    pub can_redo: u32,
    /// 1 while there are edits not saved.
    pub unsaved: u32,
    /// 1 when the unsaved edits are journaled (not for an encrypted document, whose edits would
    /// lie in the clear; nor without a journal folder).
    pub journaled: u32,
}

/// What a change redrew: a rectangle of page `page` (page space), or the whole page (`whole` 1).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderDirty {
    pub page: u32,
    pub whole: u32,
    pub rect: ReaderRect,
}

/// How a markup looks: RGB 0..1, opacity 0..1 (highlights are usually translucent), and width:
/// the line's in points for ink, rectangles and arrows, the text's size for a text box (text
/// marks take theirs from the text).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderMarkupStyle {
    pub color: [f32; 3],
    pub opacity: f32,
    pub width: f32,
}

/// A point of an ink stroke: page space, and the pen's pressure 0..1 (1 for full width, as for a
/// finger or a mouse); the stroke's width there is the style's times it.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderInkPoint {
    pub x: f32,
    pub y: f32,
    pub pressure: f32,
}

/// An annotation on a page: its id (for the calls that change it; stable through undo and redo),
/// READER_MARKUP_* kind, READER_ANNOT_* abilities, rectangle (page space), style, and text (a
/// note's or text box's: `text_len` bytes at `text_offset` of the strings).
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderAnnot {
    pub id: u64,
    pub kind: u32,
    pub abilities: u32,
    pub rect: ReaderRect,
    pub style: ReaderMarkupStyle,
    pub text_offset: u32,
    pub text_len: u32,
}

/// A page's annotations. Opaque.
pub struct ReaderAnnots {
    items: Vec<ReaderAnnot>,
    strings: Vec<u8>,
}

/// How a save went: `incremental` 1 when an update was appended (the file's bytes before it
/// untouched), 0 when the file was written whole; its size in bytes.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderSaveReport {
    pub incremental: u32,
    pub bytes: u64,
    /// 1 when page text was replaced and the file appended to (a signed file, to keep its
    /// signatures): the replaced text is still in it, which the app should say.
    pub kept_text: u32,
}

/// Reduce File Size's levels (reader_edit_reduce): the lossless rewrite (every page looks the
/// same); also images finer than 150 dpi scaled down and saved as JPEG at quality 75; finer than
/// 72 dpi, at quality 60.
pub const READER_REDUCE_LOSSLESS: u32 = 0;
pub const READER_REDUCE_BALANCED: u32 = 1;
pub const READER_REDUCE_SMALLEST: u32 = 2;

/// A reduced copy (reader_edit_reduce): the file's size now (the file the session last read:
/// opened or saved; unsaved edits aren't in it) and the copy's, in bytes; `smaller` 1 when the
/// copy is smaller (0: nothing worth saving); how many images were replaced.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderReduceReport {
    pub before: u64,
    pub after: u64,
    pub smaller: u32,
    pub images: u32,
}

/// A copy reduced to fit a size (reader_edit_reduce_to_target): the sizes and `smaller`/`images`
/// as ReaderReduceReport's; `target_bytes` the size asked for; `met` 1 when the copy is no larger
/// (0: it's the smallest readable copy, still too large); the resolution and JPEG quality images
/// were saved at, 0 and 0 when the copy is the lossless rewrite.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderReduceTargetReport {
    pub before: u64,
    pub after: u64,
    pub target_bytes: u64,
    pub smaller: u32,
    pub images: u32,
    pub met: u32,
    pub dpi: f32,
    pub quality: u32,
}

/// Where the session's document lives, to read it again after a save.
enum Home {
    Path(PathBuf),
    File(std::fs::File),
}

/// One step to undo: operations applied together, what they redrew, whether pages moved.
struct Step {
    ops: usize,
    dirty: Vec<ReaderDirty>,
    /// It turned pages (their sizes change): lay out again, as for pages moved.
    resized: bool,
}

pub(crate) struct Session {
    /// The document as saved (what previews are drawn over).
    base: Document,
    home: Home,
    /// Kept for reading the file again after a save; wiped with the session.
    password: Option<Zeroizing<String>>,
    doc: EditDoc,
    steps: Vec<Step>,
    undone: Vec<Step>,
    /// The journal folder and the document's name in it.
    journal: Option<(PathBuf, String)>,
    /// The last journal write worked (or there was nothing to write).
    journal_ok: bool,
    /// A journal of a session that ended without saving, for this file as it is.
    found: Option<Journal>,
    rev: u64,
    dirty: Vec<ReaderDirty>,
    map: Vec<i32>,
    moved: bool,
    picks: Vec<Pick>,
    preview: Option<(u64, Document)>,
    /// The document's measures its pages' blocks are told by (reading mode's), once worked out.
    pass: Option<Arc<reader_export::Pass>>,
    /// What the last paragraph's edit offered: closing up the space it left on its page, while the
    /// session's revision is still the one it made.
    close_up: Option<(usize, u64, reader_ops::edit::text::CloseUp)>,
    /// The annotation the last change added first (its page and id), for `reader_edit_last_added`.
    added: Option<(usize, u64)>,
    /// The document's form fields (`fields`), with the revision and history length they were read at.
    fields: std::cell::RefCell<Option<((u64, usize), Fields)>>,
    /// The session's document scripts (`reader_js_begin`), built on first use. A VM belongs to the
    /// thread that runs it; a session's calls are serialised by its mutex, so only one thread
    /// enters it at a time.
    js: Option<reader_js::JsSession>,
    /// Whether `reader_js_begin` gave the session its scripts.
    js_enabled: bool,
    /// The document's state (`EditDoc::state_mark`) that is the file as it is: as opened or saved,
    /// or what its open scripts made of it (the desktop's `settle_clean`). Unsaved is any other.
    clean: u64,
}

/// A document's form fields, shared by the calls that read them (`Session::fields`).
pub(crate) type Fields = std::sync::Arc<Vec<reader_ops::edit::forms::FormField>>;

/// Slack around a redrawn rectangle, for antialiasing.
const PAD: f32 = 2.0;

fn dirty(page: usize, r: [f64; 4]) -> ReaderDirty {
    ReaderDirty { page: page as u32, whole: 0, rect: ReaderRect { x0: r[0] as f32 - PAD, y0: r[1] as f32 - PAD, x1: r[2] as f32 + PAD, y1: r[3] as f32 + PAD } }
}

fn whole(page: usize) -> ReaderDirty {
    ReaderDirty { page: page as u32, whole: 1, rect: ReaderRect::default() }
}

/// An annotation's id: its object (source, number, generation) in 64 bits.
fn id_of(r: Ref) -> u64 {
    ((r.src as u64) << 48) | ((r.num as u64) << 16) | r.gn as u64
}

/// Whether annotation `a` is a signature placed here: a stamp named by `annots::stamp`.
fn our_signature(d: &EditDoc, a: &PageAnnot) -> bool {
    a.subtype == "Stamp"
        && reader_ops::edit::stamps::placed(d, a.annot).is_none()
        && d.get_dict(a.annot).and_then(|x| x.get(b"NM").cloned()).is_some_and(|n| matches!(n, reader_ops::pdf::Obj::Str(s) if s.starts_with(b"reader-")))
}

fn kind_of(m: &Option<Markup>) -> (u32, u32) {
    const ALL: u32 = READER_ANNOT_MOVABLE | READER_ANNOT_RESIZABLE | READER_ANNOT_RESTYLABLE;
    match m.as_ref().map(|m| &m.shape) {
        Some(Shape::Highlight(_)) => (READER_MARKUP_HIGHLIGHT, READER_ANNOT_RESTYLABLE),
        Some(Shape::Underline(_)) => (READER_MARKUP_UNDERLINE, READER_ANNOT_RESTYLABLE),
        Some(Shape::StrikeOut(_) | Shape::Squiggly(_)) => (READER_MARKUP_STRIKE, READER_ANNOT_RESTYLABLE),
        Some(Shape::Note(_)) => (READER_MARKUP_NOTE, READER_ANNOT_MOVABLE | READER_ANNOT_RESTYLABLE),
        Some(Shape::Ink(_) | Shape::PressureInk(_)) => (READER_MARKUP_INK, ALL),
        Some(Shape::Square(_) | Shape::Circle(_) | Shape::Polygon(_) | Shape::PolyLine(_) | Shape::Caret(_)) => (READER_MARKUP_SQUARE, ALL),
        Some(Shape::Arrow(..) | Shape::Line { .. }) => (READER_MARKUP_ARROW, ALL),
        Some(Shape::FreeText { .. }) => (READER_MARKUP_TEXT_BOX, ALL),
        None => (READER_MARKUP_OTHER, 0),
    }
}

/// A caller's style as a markup's colour, opacity and width (a width that isn't one: 1).
fn styled(style: *const ReaderMarkupStyle) -> Result<ReaderMarkupStyle, Fail> {
    // SAFETY: the caller's record, read once.
    let s = unsafe { style.as_ref() }.copied().ok_or_else(|| bad("no style"))?;
    let ok = |v: f32| v.is_finite();
    if !(s.color.iter().all(|c| ok(*c)) && ok(s.opacity) && ok(s.width)) {
        return Err(bad("the style isn't numbers"));
    }
    Ok(ReaderMarkupStyle { color: s.color.map(|c| c.clamp(0.0, 1.0)), opacity: s.opacity.clamp(0.0, 1.0), width: if s.width > 0.0 { s.width.min(200.0) } else { 1.0 } })
}

fn markup(shape: Shape, s: &ReaderMarkupStyle, contents: Option<String>) -> Markup {
    Markup { shape, color: s.color.map(f64::from), opacity: s.opacity as f64, width: s.width as f64, contents, ..Markup::default() }
}

fn finite(v: &[f32]) -> Result<(), Fail> {
    if v.iter().all(|x| x.is_finite()) { Ok(()) } else { Err(bad("a point isn't a number")) }
}

/// The file name of a document's journal: the desktop's (`journal::file_name`) for its key as an
/// absolute path, so a URI names the same file wherever the app runs from.
fn journal_file(dir: &Path, key: &str) -> PathBuf {
    let key = if key.starts_with('/') { key.to_string() } else { format!("/{key}") };
    dir.join(journal::file_name(Path::new(&key)))
}

fn open_edit(home: &Home, password: Option<&str>) -> Result<EditDoc, Fail> {
    let (bytes, path) = match home {
        Home::Path(p) => (Bytes::open(p)?, Some(p.as_path())),
        // Its private copy (`private`), never the descriptor's file mapped: a save rewrites that.
        Home::File(f) => (
            match private(f, "the document")? {
                Private::Bytes(v) => Bytes::Owned(v),
                Private::File(c) => Bytes::from_file(c, "the document")?,
            },
            None,
        ),
    };
    ops::open(Arc::new(bytes), password, path).map_err(|e| open_error(e, password))
}

fn open_base(home: &Home, password: Option<&str>) -> Result<Document, Fail> {
    match home {
        Home::Path(p) => Document::open_with_password(p, password),
        Home::File(f) => private_document(private(f, "the document")?, "the document", password),
    }
    .map_err(|e| open_error(e, password))
}

pub(crate) fn dup(fd: c_int) -> Result<std::fs::File, Fail> {
    #[cfg(unix)]
    {
        use std::os::fd::BorrowedFd;
        if fd < 0 {
            return Err(bad("no file descriptor"));
        }
        // SAFETY: the caller's open descriptor, borrowed for this call (duplicated here).
        let own = unsafe { BorrowedFd::borrow_raw(fd) }.try_clone_to_owned().map_err(|e| Fail(ReaderStatus::Io, format!("file descriptor {fd}: {e}")))?;
        Ok(std::fs::File::from(own))
    }
    #[cfg(not(unix))]
    {
        let _ = fd;
        Err(Fail(ReaderStatus::Unsupported, "no file descriptors here".into()))
    }
}

impl Session {
    fn password(&self) -> Option<&str> {
        self.password.as_deref().map(String::as_str)
    }

    /// Page `page`'s size as shown (its rotation applied), in points.
    pub(crate) fn page_size(&self, page: usize) -> Result<[f64; 2], Fail> {
        let (w, h) = reader_ops::edit::PageGeom::of(&self.doc, self.doc.page(page)?).size();
        Ok([w, h])
    }

    pub(crate) fn page(&self, page: u32) -> Result<usize, Fail> {
        let n = self.doc.page_count();
        if page as usize >= n {
            return Err(Fail(ReaderStatus::PageOutOfRange, format!("page {page} is out of range (the document has {n} pages)")));
        }
        Ok(page as usize)
    }

    fn annot(&self, page: usize, id: u64) -> Result<PageAnnot, Fail> {
        annots::list(&self.doc, page)?.into_iter().find(|a| id_of(a.annot) == id).ok_or_else(|| bad(&format!("no annotation {id} on page {page}")))
    }

    /// The document's form fields as they are now: read once a change and kept (the pages were walked
    /// for every page listed, and three times for a field set).
    pub(crate) fn fields(&self) -> Fields {
        let key = (self.rev, self.doc.history().len());
        let mut kept = self.fields.borrow_mut();
        if let Some((k, f)) = kept.as_ref()
            && *k == key
        {
            return f.clone();
        }
        let f = std::sync::Arc::new(reader_ops::edit::forms::fields(&self.doc));
        *kept = Some((key, f.clone()));
        f
    }

    /// What applying `op` will redraw: the areas of the annotations it adds, changes or removes; the
    /// page or pages whose content it changes; every page only when the document's pages change
    /// (their set, or images any page may show); nothing for its outline or metadata.
    fn damage(&self, op: &Op) -> Vec<ReaderDirty> {
        let old = |page: usize, annot: Ref| annots::list(&self.doc, page).ok().and_then(|l| l.into_iter().find(|a| a.annot == annot)).map(|a| dirty(page, a.rect));
        let pages = |mut p: Vec<usize>| {
            p.sort_unstable();
            p.dedup();
            p.into_iter().map(whole).collect::<Vec<_>>()
        };
        let every = || (0..self.doc.page_count()).map(whole).collect::<Vec<_>>();
        match op {
            Op::AddMarkup { page, markup, .. } => vec![dirty(*page, annots::bounds(markup))],
            Op::EditMarkup { page, annot, markup, .. } => old(*page, *annot).into_iter().chain([dirty(*page, annots::bounds(markup))]).collect(),
            Op::DeleteAnnots { items } | Op::DeleteLinks { items } => items.iter().filter_map(|&(p, a)| old(p, a)).collect(),
            Op::AddLink { page, spec } => vec![dirty(*page, spec.rect)],
            Op::AddSound { spec } => if spec.hidden { Vec::new() } else { vec![dirty(spec.page, spec.rect)] },
            Op::AddScreenMedia { spec } => if spec.hidden { Vec::new() } else { vec![dirty(spec.page, spec.rect)] },
            Op::EditLink { page, annot, spec } => old(*page, *annot).into_iter().chain([dirty(*page, spec.rect)]).collect(),
            Op::AddSignature { page, rect, .. } => vec![dirty(*page, *rect)],
            Op::SetAnnotRect { page, annot, rect, .. } => old(*page, *annot).into_iter().chain([dirty(*page, *rect)]).collect(),
            Op::Stamp { items, .. } => pages(items.iter().map(|(p, _)| *p).collect()),
            // The fields' widgets, wherever they are.
            Op::SetFields { values } => {
                let all = self.fields();
                values.iter().filter_map(|(f, _)| all.iter().find(|x| x.field == *f)).flat_map(|f| f.widgets.iter().filter_map(|w| w.page.map(|p| dirty(p, w.rect)))).collect()
            }
            Op::UpdateForm { changes, .. } => {
                let all = self.fields();
                changes.iter().filter_map(|c| all.iter().find(|x| x.field == c.field)).flat_map(|f| f.widgets.iter().filter_map(|w| w.page.map(|p| dirty(p, w.rect)))).collect()
            }
            // Scripts aren't drawn.
            Op::StripScripts
            | Op::SetDocScript { .. }
            | Op::SetPageScript { .. }
            | Op::SetFieldScript { .. }
            | Op::SetCalculationOrder { .. } => Vec::new(),
            // Authored fields: their boxes (a radio group's on its buttons' pages).
            Op::AddFields { specs } => specs
                .iter()
                .flat_map(|s| match &s.kind {
                    reader_ops::edit::form_author::FieldKindSpec::Radio { options, .. } => options.iter().map(|o| dirty(o.page, o.rect)).collect::<Vec<_>>(),
                    _ => vec![dirty(s.page, s.rect)],
                })
                .collect(),
            Op::EditField { name, .. } => {
                let all = self.fields();
                all.iter().filter(|f| &f.name == name).flat_map(|f| f.widgets.iter().filter_map(|w| w.page.map(|p| dirty(p, w.rect)))).collect()
            }
            Op::DeleteFields { names } => {
                let all = self.fields();
                all.iter().filter(|f| names.contains(&f.name)).flat_map(|f| f.widgets.iter().filter_map(|w| w.page.map(|p| dirty(p, w.rect)))).collect()
            }
            // Flattening writes the pages' content and takes their widgets away.
            Op::FlattenForm { pages: p } => p.clone().map_or_else(every, pages),
            Op::AddFieldWidget { page, rect, .. } => vec![dirty(*page, *rect)],
            Op::AddImage { page, rect, .. } => vec![dirty(*page, *rect)],
            // A stamp's opacity is redrawn where it is; placed or turned, its page (turning moves its bounds).
            Op::StampOpacity { page, annot, .. } => old(*page, *annot).map_or_else(|| vec![whole(*page)], |d| vec![d]),
            Op::AddStamp { page, .. } | Op::TurnStamp { page, .. } => vec![whole(*page)],
            Op::MoveImage { page, .. }
            | Op::RemoveImage { page, .. }
            | Op::MovePageImage { page, .. }
            | Op::RemovePageImage { page, .. }
            | Op::ReplacePageImage { page, .. }
            | Op::PlacePdfPage { page, .. }
            | Op::PlaceSvg { page, .. }
            | Op::EditText { page, .. }
            | Op::EditBlock { page, .. }
            | Op::CloseUp { page, .. }
            | Op::AddTextLayer { page, .. }
            | Op::Draw { page, .. }
            | Op::AddText { page, .. } => vec![whole(*page)],
            // New pages move every page after them.
            Op::InsertBlank { .. } => every(),
            Op::Rotate { pages: p, .. }
            | Op::Uncrop { pages: p }
            | Op::Resize { pages: p, .. }
            | Op::SetPageTransition { pages: p, .. }
            | Op::SetPageDuration { pages: p, .. } => pages(p.clone()),
            Op::Crop { boxes } => pages(boxes.iter().map(|(p, _)| *p).collect()),
            // Areas alone are their pages'; an image redacted is redrawn wherever it shows, and terms
            // and hidden text are looked for on every page.
            Op::Redact { areas, images, terms, remove_hidden, .. } if images.is_empty() && terms.is_empty() && !remove_hidden => pages(areas.iter().map(|(p, _)| *p).collect()),
            Op::Redact { .. } | Op::SetPages { .. } | Op::InsertImages { .. } | Op::InsertScans { .. } | Op::ReplaceImages(_) => every(),
            // A layer's visibility changes every page that draws it, and an attachment's removal
            // whichever page held its icon.
            Op::AddLayer { .. } | Op::EditLayer { .. } | Op::DeleteLayer { .. } | Op::SetLayerOrder { .. } | Op::RemoveAttachment { .. } => every(),
            Op::AssignContentLayer { page, .. } => vec![whole(*page)],
            Op::AddAttachment { spec } => spec.page.map(whole).into_iter().collect(),
            Op::SetTabOrder { .. } | Op::SetMetadata { .. } | Op::SetOutline { .. } | Op::SetDests { .. } | Op::DeleteDests { .. } | Op::SetPageLabels { .. } | Op::SetOpenAction { .. } | Op::SetViewerSettings { .. } => Vec::new(),
        }
    }

    /// Pages to insert from a document made in memory (a blank page): a source of the session's
    /// document, journaled with it. Returns its index, for a `Pick`.
    pub(crate) fn add_source(&mut self, bytes: Vec<u8>) -> Result<usize, Fail> {
        let index = u16::try_from(self.doc.source_count()).map_err(|_| bad("too many inserted documents"))?;
        let src = ops::source(std::sync::Arc::new(Bytes::Owned(bytes)), None, None, index)?;
        Ok(self.doc.add_source(std::sync::Arc::new(src)))
    }

    /// Every page of another PDF to insert (a file the caller read whole): a source of the session's
    /// document, journaled as its bytes, so a recovery doesn't need the file again (on a phone,
    /// another app's). Returns its index, for a `Pick`, and how many pages it has. One that wants a
    /// password says whether it was missing or wrong.
    pub(crate) fn add_file(&mut self, bytes: Vec<u8>, password: Option<&str>) -> Result<(usize, usize), Fail> {
        let index = u16::try_from(self.doc.source_count()).map_err(|_| bad("too many inserted documents"))?;
        let src = ops::source(std::sync::Arc::new(Bytes::Owned(bytes)), password, None, index).map_err(|e| open_error(e, password))?;
        let pages = src.page_refs().len();
        if pages == 0 {
            return Err(bad("the file has no pages"));
        }
        Ok((self.doc.add_source(std::sync::Arc::new(src)), pages))
    }

    /// The document's file name without its extension, opened from a path; else empty.
    pub(crate) fn file_stem(&self) -> String {
        match &self.home {
            Home::Path(p) => p.file_stem().map(|f| f.to_string_lossy().into_owned()).unwrap_or_default(),
            Home::File(_) => String::new(),
        }
    }

    /// Apply operations as one step.
    pub(crate) fn apply(&mut self, ops: Vec<Op>) -> Result<(), Fail> {
        self.applied(ops).map(|_| ())
    }

    /// Apply an operation to the live document without pushing an undo step or clearing redo
    /// (document script timer ticks).
    pub(crate) fn apply_unrecorded(&mut self, op: Op) -> Result<(), Fail> {
        let damage = self.damage(&op);
        self.doc.apply_unrecorded(op)?;
        self.added = None;
        self.changed(damage, false);
        Ok(())
    }

    /// [`Session::apply`], with what each operation produced.
    pub(crate) fn applied(&mut self, ops: Vec<Op>) -> Result<Vec<reader_ops::edit::OpResult>, Fail> {
        // The first annotation added: the page's ids before, to tell it from them after.
        let ids = |s: &Self, page: usize| annots::list(&s.doc, page).map(|l| l.iter().map(|a| id_of(a.annot)).collect::<Vec<_>>()).unwrap_or_default();
        let adds = ops.iter().find_map(|o| match o {
            Op::AddMarkup { page, .. } | Op::AddStamp { page, .. } | Op::AddSignature { page, .. } => Some(*page),
            _ => None,
        });
        let before = adds.map(|p| ids(self, p));
        let mut damage = Vec::new();
        let mut results = Vec::new();
        for (i, op) in ops.iter().enumerate() {
            damage.extend(self.damage(op));
            match self.doc.apply(op.clone()) {
                Ok(r) => results.push(r),
                Err(e) => {
                    if i > 0 {
                        let _ = self.doc.undo_many(i);
                    }
                    return Err(e.into());
                }
            }
        }
        self.added = adds.zip(before).and_then(|(p, before)| ids(self, p).into_iter().find(|id| !before.contains(id)).map(|id| (p, id)));
        let resized = ops.iter().any(|o| matches!(o, Op::Rotate { .. }));
        self.steps.push(Step { ops: ops.len(), dirty: damage.clone(), resized });
        self.undone.clear();
        self.changed(damage, resized);
        Ok(results)
    }

    /// The operations the session's document took since its history was `before` long (applied to
    /// it directly, as a replace's are), as one undo step.
    pub(crate) fn adopt(&mut self, before: usize) {
        let ops = self.doc.history()[before..].to_vec();
        if ops.is_empty() {
            return;
        }
        let damage: Vec<ReaderDirty> = ops.iter().flat_map(|o| self.damage(o)).collect();
        self.added = None;
        self.steps.push(Step { ops: ops.len(), dirty: damage.clone(), resized: false });
        self.undone.clear();
        self.changed(damage, false);
    }

    /// After a change: what moved, the journal, the revision.
    fn changed(&mut self, damage: Vec<ReaderDirty>, resized: bool) {
        let picks = self.doc.picks();
        self.map = page_map(&self.picks, &picks);
        self.moved = resized || picks != self.picks;
        self.dirty = if self.moved { (0..picks.len()).map(whole).collect() } else { damage };
        self.picks = picks;
        self.rev += 1;
        self.write_journal();
    }

    /// Write the unsaved operations to the journal (none: remove it), when there is one and the
    /// document allows it (`journal::allowed`: not an encrypted one's, in the clear).
    fn write_journal(&mut self) {
        let Some((dir, key)) = &self.journal else { return };
        if !journal::allowed(&self.doc) {
            return;
        }
        let file = journal_file(dir, key);
        let unsaved = self.unsaved();
        let history = self.doc.history();
        self.journal_ok = if !unsaved {
            !matches!(std::fs::remove_file(&file), Err(e) if e.kind() != std::io::ErrorKind::NotFound)
        } else {
            let written = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_secs());
            // Inserted pages' documents, made in memory (add_source), go with the operations.
            let sources = (1..self.doc.source_count()).map(|i| Extra::Bytes(self.doc.source(i).data().to_vec())).collect();
            let j = Journal { file: Identity::from_bytes(Path::new(key), self.doc.source(0).data(), 0), sources, ops: history.to_vec(), written, pid: std::process::id(), path: None, appended: None, disk: None };
            let mut b = std::fs::DirBuilder::new();
            b.recursive(true);
            #[cfg(unix)]
            std::os::unix::fs::DirBuilderExt::mode(&mut b, 0o700);
            b.create(dir).is_ok() && reader_ops::pdf::durable::write(&file, &j.encode()).is_ok()
        };
    }

    fn remove_journal(&mut self) {
        if let Some((dir, key)) = &self.journal {
            let _ = std::fs::remove_file(journal_file(dir, key));
        }
        self.found = None;
    }

    /// Whether the document differs from its file (see `clean`).
    pub(crate) fn unsaved(&self) -> bool {
        self.doc.state_mark() != self.clean
    }

    /// The document as it is now is its clean point: what its open scripts made of it as it opened
    /// isn't a change to save or journal. The operations stay in its history (an undo step), and a
    /// journal of later edits still replays them onto the file.
    pub(crate) fn settle_clean(&mut self) {
        self.clean = self.doc.state_mark();
        self.write_journal();
    }

    pub(crate) fn state(&self) -> ReaderEditState {
        let unsaved = self.unsaved();
        let journaled = unsaved && self.journal.is_some() && self.journal_ok && journal::allowed(&self.doc);
        ReaderEditState {
            revision: self.rev,
            page_count: self.doc.page_count() as u32,
            pages_moved: self.moved as u32,
            can_undo: !self.steps.is_empty() as u32,
            can_redo: !self.undone.is_empty() as u32,
            unsaved: unsaved as u32,
            journaled: journaled as u32,
        }
    }

    fn preview(&mut self) -> Result<Document, Fail> {
        if let Some((rev, d)) = &self.preview
            && *rev == self.rev
        {
            return Ok(d.clone());
        }
        let d = if self.doc.history().is_empty() { self.base.clone() } else { self.base.with_overlay(self.doc.overlay()?)? };
        self.preview = Some((self.rev, d.clone()));
        Ok(d)
    }

    /// Go on from the file just saved, at `home`: its document the base, no history, no journal.
    fn rebase(&mut self, home: Home, key: Option<String>) -> Result<(), Fail> {
        self.remove_journal();
        let base = open_base(&home, self.password())?;
        let doc = open_edit(&home, self.password())?;
        let n = doc.page_count();
        (self.base, self.doc, self.home) = (base, doc, home);
        if let (Some(k), Some((_, old))) = (key, &mut self.journal) {
            *old = k;
        }
        self.steps.clear();
        self.undone.clear();
        self.clean = self.doc.state_mark();
        self.picks = self.doc.picks();
        self.map = (0..n as i32).collect();
        self.moved = false;
        self.dirty.clear();
        self.rev += 1;
        self.journal_ok = true;
        Ok(())
    }

    /// The save options the desktop uses: an encrypted file stays encrypted (`crypt::kept`).
    fn options(&self, new_file: bool) -> reader_ops::Result<SaveOptions> {
        Ok(SaveOptions { new_file, encrypt: reader_ops::pdf::crypt::kept(self.doc.source(0))?, ..Default::default() })
    }
}

fn report_out(r: &reader_ops::edit::SaveReport, texts: bool, report: *mut ReaderSaveReport) {
    // SAFETY: the caller's record (may be null).
    if let Some(o) = unsafe { report.as_mut() } {
        let incremental = r.mode == "incremental";
        *o = ReaderSaveReport { incremental: incremental as u32, bytes: r.bytes, kept_text: (incremental && texts) as u32 };
    }
}

/// Whether document `d`'s edits replaced page text.
fn texts(d: &EditDoc) -> bool {
    d.history().iter().any(|o| matches!(o, Op::EditText { .. } | Op::EditBlock { .. } | Op::CloseUp { .. }))
}

/// Run a call on a session, and give its state after.
pub(crate) unsafe fn session<T>(edit: *const ReaderEdit, state: *mut ReaderEditState, f: impl FnOnce(&mut Session) -> Result<T, Fail>) -> Result<T, Fail> {
    // SAFETY: a session from reader_edit_begin, not yet ended.
    let e = unsafe { edit.as_ref() }.ok_or_else(|| bad("no edit session"))?;
    let mut s = e.session.lock().unwrap_or_else(|p| p.into_inner());
    let r = f(&mut s);
    if let Some(o) = unsafe { state.as_mut() } {
        *o = s.state();
    }
    r
}

unsafe fn text(t: *const c_char) -> Result<Option<String>, Fail> {
    Ok(unsafe { text_arg(t, "the text") }?.map(str::to_string))
}

/// Begin editing `document` (opened from a path or a file descriptor; READER_STATUS_UNSUPPORTED
/// for one opened from bytes): its file is read again for the edits, with the password as
/// reader_open_path takes it (kept by the session, wiped when it ends, to read the file again
/// after a save). `journal_dir` (UTF-8, may be null: no journal) is a folder of the app's own for
/// recovery journals; `key` (may be null: the path it was opened from) names the document across
/// launches there, as its URI does on Android. Free the session with reader_edit_end; the
/// document handle may be closed before it.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_begin(document: *const ReaderDocument, password: *const u8, password_len: usize, journal_dir: *const c_char, key: *const c_char, edit: *mut *mut ReaderEdit) -> ReaderStatus {
    call(|| {
        // SAFETY: a document from reader_open_*, not yet closed.
        let rd = unsafe { document.as_ref() }.ok_or_else(|| bad("no document"))?;
        let home = match &rd.origin {
            Origin::Path(p) => Home::Path(p.clone()),
            Origin::File(f) => Home::File(f.try_clone().map_err(|e| Fail(ReaderStatus::Io, e.to_string()))?),
            Origin::Memory => return Err(Fail(ReaderStatus::Unsupported, "a document opened from bytes has no file to edit: open it from a path or a file descriptor".into())),
        };
        let pw = unsafe { password_arg(password, password_len) }?.map(|p| Zeroizing::new(p.to_string()));
        // The file the document shows, as read for it: not read again.
        let doc = match rd.doc.engine_file() {
            Some(pdf) => ops::open_engine(pdf, pw.as_deref().map(String::as_str), match &home {
                Home::Path(p) => Some(p.as_path()),
                Home::File(_) => None,
            })
            .map_err(|e| open_error(e, pw.as_deref().map(String::as_str)))?,
            None => open_edit(&home, pw.as_deref().map(String::as_str))?,
        };
        let key = unsafe { text(key) }?.or_else(|| match &home {
            Home::Path(p) => Some(p.display().to_string()),
            Home::File(_) => None,
        });
        let journal = unsafe { text(journal_dir) }?.zip(key).map(|(d, k)| (PathBuf::from(d), k));
        // A journal of a session that ended unsaved, for this very file.
        let found = journal.as_ref().and_then(|(dir, key)| Journal::read(&journal_file(dir, key)).ok()).filter(|j| {
            let now = Identity::from_bytes(Path::new(""), doc.source(0).data(), 0);
            j.sources.iter().all(|s| matches!(s, Extra::Bytes(_))) && !j.ops.is_empty() && j.file.size == now.size && j.file.hash == now.hash
        });
        let picks = doc.picks();
        let n = doc.page_count();
        let s = Session { base: rd.doc.clone(), home, password: pw, doc, steps: Vec::new(), undone: Vec::new(), journal, journal_ok: true, found, rev: 0, dirty: Vec::new(), map: (0..n as i32).collect(), moved: false, picks, preview: None, pass: None, close_up: None, added: None, fields: Default::default(), js: None, js_enabled: false, clean: 0 };
        unsafe { out(edit, Box::into_raw(Box::new(ReaderEdit { session: Mutex::new(s) }))) }
    })
}

/// End a session (null does nothing). Unsaved edits stay journaled for the next session on the
/// file to offer; reader_edit_discard first to drop them.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_end(edit: *mut ReaderEdit) {
    if !edit.is_null() {
        // SAFETY: from reader_edit_begin, ended once.
        let _ = catch_unwind(AssertUnwindSafe(|| drop(unsafe { Box::from_raw(edit) })));
    }
}

/// How many edits a journal holds for the document as it is now, from a session that ended
/// without saving them (a crash, a kill): offer to restore them (reader_edit_recover) or drop
/// them (reader_edit_discard). 0 when none, or when the file changed since.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_recoverable(edit: *const ReaderEdit) -> u32 {
    let mut n = 0;
    let _ = call(|| unsafe {
        session(edit, std::ptr::null_mut(), |s| {
            n = s.found.as_ref().map_or(0, |j| j.ops.len() as u32);
            Ok(())
        })
    });
    n
}

/// Apply the journaled edits (reader_edit_recoverable), each a step to undo. One that no longer
/// applies stops it there, with its error; those before it stay. The state's pages_moved,
/// reader_edit_page_map and reader_edit_dirty then tell of the whole restore (where each page was
/// in the document before it), not only its last step: lay out again from them before any edit.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_recover(edit: *mut ReaderEdit, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        session(edit, state, |s| {
            // Inserted pages' documents come back at the indices the operations name: only into the
            // document as opened (the offer stays until then).
            if s.found.as_ref().is_some_and(|j| !j.sources.is_empty()) && s.doc.source_count() != 1 {
                return Err(Fail(ReaderStatus::Unsupported, "edits with inserted pages are recovered before any other edit".into()));
            }
            let Some(j) = s.found.take() else { return Ok(()) };
            for x in j.sources {
                let Extra::Bytes(b) = x else { return Err(bad("a journal naming another file")) };
                s.add_source(b)?;
            }
            // Each step reports only its own areas and page moves: what all of them redrew, and
            // where each page came from across all of them (those before one that no longer
            // applies included), is what the caller draws and lays out again.
            let before = s.picks.clone();
            let (mut damage, mut moved) = (Vec::new(), false);
            let mut done = Ok(());
            for op in j.ops {
                if let Err(e) = s.apply(vec![op]) {
                    done = Err(e);
                    break;
                }
                damage.extend_from_slice(&s.dirty);
                moved |= s.moved;
            }
            s.map = page_map(&before, &s.picks);
            s.moved = moved || s.picks != before;
            s.dirty = if s.moved { (0..s.picks.len()).map(whole).collect() } else { damage };
            done
        })
    })
}

/// Drop every unsaved edit, and the journal (recovered or not).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_discard(edit: *mut ReaderEdit, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        session(edit, state, |s| {
            let n = s.doc.history().len();
            if n > 0 {
                s.doc.undo_many(n)?;
            }
            let resized = s.steps.iter().any(|st| st.resized);
            let damage: Vec<ReaderDirty> = s.steps.drain(..).flat_map(|st| st.dirty).collect();
            s.undone.clear();
            s.clean = s.doc.state_mark();
            s.remove_journal();
            s.changed(damage, resized);
            Ok(())
        })
    })
}

/// The session's state now.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_state(edit: *const ReaderEdit, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| {
        if state.is_null() {
            return Err(bad("no state to fill"));
        }
        unsafe { session(edit, state, |_| Ok(())) }
    })
}

/// The document as edited now: a new handle (close it), to render and read as any other. Text,
/// search and selections work on it; it can't begin a session of its own.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_document(edit: *const ReaderEdit, document: *mut *mut ReaderDocument) -> ReaderStatus {
    call(|| unsafe {
        let d = session(edit, std::ptr::null_mut(), |s| s.preview())?;
        memory::opened(&d);
        out(document, Box::into_raw(Box::new(ReaderDocument::new(d, Origin::Memory))))
    })
}

/// What the last change redrew: up to `capacity` records copied into `out` (may be null to ask
/// how many); returns how many there are. A copy, made under the session's lock, so another
/// thread's change can't free what's being read.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_dirty(edit: *const ReaderEdit, out: *mut ReaderDirty, capacity: usize) -> usize {
    let mut n = 0;
    let _ = call(|| unsafe {
        session(edit, std::ptr::null_mut(), |s| {
            n = s.dirty.len();
            copy_out(&s.dirty, out, capacity);
            Ok(())
        })
    });
    n
}

/// For each page now, the page it was before the last change (-1: new): up to `capacity` copied
/// into `out` (may be null); returns how many pages. What to carry over when pages moved
/// (ReaderEditState::pages_moved).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_page_map(edit: *const ReaderEdit, out: *mut i32, capacity: usize) -> usize {
    let mut n = 0;
    let _ = call(|| unsafe {
        session(edit, std::ptr::null_mut(), |s| {
            n = s.map.len();
            copy_out(&s.map, out, capacity);
            Ok(())
        })
    });
    n
}

/// For each page of `now`, its index in `before` (-1: new), as reader_edit_page_map gives it.
fn page_map(before: &[Pick], now: &[Pick]) -> Vec<i32> {
    now.iter().map(|p| before.iter().position(|o| o.source == p.source && o.page == p.page).map_or(-1, |i| i as i32)).collect()
}

/// Copy as many of `items` as fit into the caller's `out` (`capacity` of them; null: none).
pub(crate) unsafe fn copy_out<T: Copy>(items: &[T], out: *mut T, capacity: usize) {
    if !out.is_null() {
        let k = items.len().min(capacity);
        // SAFETY: room for `capacity` items at `out`, the caller's.
        unsafe { std::ptr::copy_nonoverlapping(items.as_ptr(), out, k) };
    }
}

/// Undo the last step (a selection marked over several pages is one).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_undo(edit: *mut ReaderEdit, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        session(edit, state, |s| {
            let Some(step) = s.steps.pop() else { return Ok(()) };
            let r = if step.ops > 1 { s.doc.undo_many(step.ops) } else { s.doc.undo() };
            if let Err(e) = r {
                s.steps.push(step);
                return Err(e.into());
            }
            let (damage, resized) = (step.dirty.clone(), step.resized);
            s.undone.push(step);
            s.added = None;
            s.changed(damage, resized);
            Ok(())
        })
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_redo(edit: *mut ReaderEdit, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        session(edit, state, |s| {
            let Some(step) = s.undone.pop() else { return Ok(()) };
            for _ in 0..step.ops {
                s.doc.redo()?;
            }
            let (damage, resized) = (step.dirty.clone(), step.resized);
            s.steps.push(step);
            s.added = None;
            s.changed(damage, resized);
            Ok(())
        })
    })
}

/// Mark `selection`'s text (READER_MARKUP_HIGHLIGHT, UNDERLINE or STRIKE): one annotation per
/// page it covers, a rectangle per line, one step to undo. The selection may be of the session's
/// document or of the one it began from (same pages).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_mark_selection(edit: *mut ReaderEdit, selection: *const ReaderSelection, kind: u32, style: *const ReaderMarkupStyle, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let st = styled(style)?;
        let shape: fn(Vec<[f64; 4]>) -> Shape = match kind {
            READER_MARKUP_HIGHLIGHT => Shape::Highlight,
            READER_MARKUP_UNDERLINE => Shape::Underline,
            READER_MARKUP_STRIKE => Shape::StrikeOut,
            _ => return Err(bad("a selection is marked by a highlight, an underline or a strike-through")),
        };
        // SAFETY: a selection from reader_selection_new, not yet freed.
        let sel = selection.as_ref().ok_or_else(|| bad("no selection"))?;
        let (sdoc, range) = (sel.doc.clone(), *sel.sel.lock().unwrap_or_else(|e| e.into_inner()));
        let Some(range) = range.filter(|r| !r.is_empty()) else { return Err(bad("nothing is selected")) };
        session(edit, state, |s| {
            let (a, b) = range.range();
            let mut ops = Vec::new();
            for p in a.page..=b.page.min(s.doc.page_count().saturating_sub(1)) {
                let tp = sdoc.text_page(p)?;
                let Some(r) = range.page_range(p, tp.chars.len()) else { continue };
                let rects: Vec<[f64; 4]> = tp.range_rects(r).iter().map(|r| [r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64]).collect();
                if rects.is_empty() {
                    continue;
                }
                let (id, date) = annots::stamp();
                ops.push(Op::AddMarkup { page: p, markup: markup(shape(rects), &st, None), id, date });
            }
            if ops.is_empty() {
                return Err(bad("the selection covers no text"));
            }
            s.apply(ops)
        })
    })
}

/// Add ink to page `page`: `strokes` strokes, stroke i the next `stroke_lengths[i]` of `points`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_add_ink(edit: *mut ReaderEdit, page: u32, points: *const ReaderInkPoint, stroke_lengths: *const u32, strokes: usize, style: *const ReaderMarkupStyle, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let st = styled(style)?;
        if strokes == 0 || strokes > 1 << 16 || stroke_lengths.is_null() || points.is_null() {
            return Err(bad("no strokes"));
        }
        // SAFETY: `strokes` lengths at `stroke_lengths`, the caller's.
        let lens = std::slice::from_raw_parts(stroke_lengths, strokes);
        let total = lens.iter().try_fold(0usize, |a, &n| a.checked_add(n as usize)).filter(|&t| t > 0 && t <= 1 << 22).ok_or_else(|| bad("the strokes' lengths are out of range"))?;
        // SAFETY: as many points as the lengths add up to, the caller's.
        let pts = std::slice::from_raw_parts(points, total);
        finite(&pts.iter().flat_map(|p| [p.x, p.y, p.pressure]).collect::<Vec<_>>())?;
        let mut at = 0;
        let mut strokes_out: Vec<Vec<[f64; 3]>> = Vec::new();
        for &n in lens {
            strokes_out.push(pts[at..at + n as usize].iter().map(|p| [p.x as f64, p.y as f64, p.pressure.clamp(0.0, 1.0) as f64]).collect());
            at += n as usize;
        }
        // Full pressure everywhere (a finger, a mouse) is plain ink, as other readers draw it.
        let shape = if strokes_out.iter().flatten().all(|p| p[2] >= 0.999) {
            Shape::Ink(strokes_out.iter().map(|s| s.iter().map(|p| [p[0], p[1]]).collect()).collect())
        } else {
            Shape::PressureInk(strokes_out)
        };
        session(edit, state, |s| {
            let page = s.page(page)?;
            let (id, date) = annots::stamp();
            s.apply(vec![Op::AddMarkup { page, markup: markup(shape, &st, None), id, date }])
        })
    })
}

/// Add a note to page `page`, its icon's top-left at `x, y`, saying `text` (UTF-8, may be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_add_note(edit: *mut ReaderEdit, page: u32, x: f32, y: f32, text: *const c_char, style: *const ReaderMarkupStyle, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let st = styled(style)?;
        finite(&[x, y])?;
        let t = self::text(text)?;
        session(edit, state, |s| {
            let page = s.page(page)?;
            let (id, date) = annots::stamp();
            s.apply(vec![Op::AddMarkup { page, markup: markup(Shape::Note([x as f64, y as f64]), &st, t), id, date }])
        })
    })
}

/// Add a shape to page `page`: READER_MARKUP_SQUARE, the rectangle `x0, y0`-`x1, y1`; or
/// READER_MARKUP_ARROW, from its tail `x0, y0` to its head `x1, y1`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_add_shape(edit: *mut ReaderEdit, page: u32, kind: u32, x0: f32, y0: f32, x1: f32, y1: f32, style: *const ReaderMarkupStyle, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let st = styled(style)?;
        finite(&[x0, y0, x1, y1])?;
        let (a, b) = ([x0 as f64, y0 as f64], [x1 as f64, y1 as f64]);
        let shape = match kind {
            READER_MARKUP_SQUARE => Shape::Square([a[0].min(b[0]), a[1].min(b[1]), a[0].max(b[0]), a[1].max(b[1])]),
            READER_MARKUP_ARROW => Shape::Arrow(a, b),
            _ => return Err(bad("a shape is a rectangle or an arrow")),
        };
        session(edit, state, |s| {
            let page = s.page(page)?;
            let (id, date) = annots::stamp();
            s.apply(vec![Op::AddMarkup { page, markup: markup(shape, &st, None), id, date }])
        })
    })
}

/// Add a text box to page `page`: `text` (UTF-8) set in `rect`, wrapped at its width, at the
/// style's width as its size. Its text is set in Helvetica, and letters Helvetica lacks (Japanese,
/// Greek, Arabic) in an embedded subset of a font of the device's that has them
/// (READER_STATUS_UNSUPPORTED when no font has one).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_add_text_box(edit: *mut ReaderEdit, page: u32, rect: ReaderRect, text: *const c_char, style: *const ReaderMarkupStyle, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let st = styled(style)?;
        finite(&[rect.x0, rect.y0, rect.x1, rect.y1])?;
        let t = self::text(text)?.filter(|t| !t.is_empty()).ok_or_else(|| bad("a text box needs its text"))?;
        let r = [rect.x0.min(rect.x1) as f64, rect.y0.min(rect.y1) as f64, rect.x0.max(rect.x1) as f64, rect.y0.max(rect.y1) as f64];
        session(edit, state, |s| {
            let page = s.page(page)?;
            let (id, date) = annots::stamp();
            s.apply(vec![Op::AddMarkup { page, markup: markup(Shape::FreeText { rect: r, size: st.width as f64, align: None, border_color: None, fill_color: None, font: None }, &st, Some(t)), id, date }])
        })
    })
}

/// Page `page`'s annotations as edited now, bottom to top (free them with reader_annots_free).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_annots(edit: *const ReaderEdit, page: u32, annots: *mut *mut ReaderAnnots) -> ReaderStatus {
    call(|| unsafe {
        let (list, sigs) = session(edit, std::ptr::null_mut(), |s| {
            let page = s.page(page)?;
            // Media annotations (Screen, RichMedia, Movie, Sound, 3D) are not markup: they never
            // reach the apps' annotation list, so READER_MARKUP_OTHER never describes one.
            let list: Vec<_> = annots::list(&s.doc, page)?.into_iter().filter(|a| !reader_core::media::is_media_subtype(&a.subtype)).collect();
            let sigs: Vec<Ref> = list.iter().filter(|a| our_signature(&s.doc, a)).map(|a| a.annot).collect();
            // Stamps placed here, with their words.
            let stamps: Vec<(Ref, String)> = list
                .iter()
                .filter(|a| reader_ops::edit::stamps::placed(&s.doc, a.annot).is_some())
                .map(|a| (a.annot, reader_ops::edit::stamps::words_of(&s.doc, a.annot)))
                .collect();
            Ok((list, (sigs, stamps)))
        })?;
        let (sigs, stamps) = sigs;
        let mut strings = Vec::new();
        let items = list
            .iter()
            .map(|a| {
                let stamp = stamps.iter().find(|(r, _)| *r == a.annot);
                let (kind, abilities) = if stamp.is_some() {
                    (READER_MARKUP_STAMP, READER_ANNOT_MOVABLE | READER_ANNOT_RESIZABLE | READER_ANNOT_TURNABLE)
                } else if sigs.contains(&a.annot) {
                    (READER_MARKUP_SIGNATURE, READER_ANNOT_MOVABLE | READER_ANNOT_RESIZABLE)
                } else {
                    kind_of(&a.markup)
                };
                let r = a.rect;
                let mut item = ReaderAnnot { id: id_of(a.annot), kind, abilities, rect: ReaderRect { x0: r[0] as f32, y0: r[1] as f32, x1: r[2] as f32, y1: r[3] as f32 }, ..Default::default() };
                if let Some((_, words)) = stamp {
                    (item.text_offset, item.text_len) = (strings.len() as u32, words.len() as u32);
                    strings.extend_from_slice(words.as_bytes());
                }
                if let Some(m) = &a.markup {
                    let width = if let Shape::FreeText { size, .. } = m.shape { size } else { m.width };
                    item.style = ReaderMarkupStyle { color: m.color.map(|c| c as f32), opacity: m.opacity as f32, width: width as f32 };
                    if let Some(t) = &m.contents {
                        (item.text_offset, item.text_len) = (strings.len() as u32, t.len() as u32);
                        strings.extend_from_slice(t.as_bytes());
                    }
                }
                item
            })
            .collect();
        out(annots, Box::into_raw(Box::new(ReaderAnnots { items, strings })))
    })
}


#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_annots_items(annots: *const ReaderAnnots, count: *mut usize) -> *const ReaderAnnot {
    get(std::ptr::null(), || unsafe { annots.as_ref() }.map_or(std::ptr::null(), |a| unsafe { slice_out(&a.items, count) }))
}

/// The bytes the annotations' texts are offsets into.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_annots_strings(annots: *const ReaderAnnots, len: *mut usize) -> *const u8 {
    get(std::ptr::null(), || unsafe { annots.as_ref() }.map_or(std::ptr::null(), |a| unsafe { slice_out(&a.strings, len) }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_annots_free(annots: *mut ReaderAnnots) {
    if !annots.is_null() {
        // SAFETY: from reader_edit_annots, freed once.
        drop(unsafe { Box::from_raw(annots) });
    }
}

/// The topmost annotation under `x, y` of page `page` (a text mark by its lines, the rest by
/// their rectangles, a little slack around: the desktop's pick), its id in `id`: 0 when there's
/// none.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_hit(edit: *const ReaderEdit, page: u32, x: f32, y: f32, id: *mut u64) -> ReaderStatus {
    call(|| unsafe {
        finite(&[x, y])?;
        let found = session(edit, std::ptr::null_mut(), |s| {
            let page = s.page(page)?;
            Ok(annots::pick(&s.doc, page, [x as f64, y as f64]).map_or(0, id_of))
        })?;
        out(id, found)
    })
}

/// The session's id (as `reader_edit_annots` gives it) for the annotation at place `index` of
/// page `page`'s `/Annots`: what `reader_document_annots` found on the document the session
/// shows.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_annot_id(edit: *const ReaderEdit, page: u32, index: u32, id: *mut u64) -> ReaderStatus {
    call(|| unsafe {
        let found = session(edit, std::ptr::null_mut(), |s| {
            let page = s.page(page)?;
            annots::at(&s.doc, page, index as usize).map(id_of).ok_or_else(|| bad(&format!("no annotation at {index} on page {page}")))
        })?;
        out(id, found)
    })
}

/// Move annotation `id` of page `page` so its rectangle is `rect`: moved when it's the same size
/// (READER_ANNOT_MOVABLE), stretched to it when not (READER_ANNOT_RESIZABLE).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_move_annot(edit: *mut ReaderEdit, page: u32, id: u64, rect: ReaderRect, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        finite(&[rect.x0, rect.y0, rect.x1, rect.y1])?;
        session(edit, state, |s| {
            let page = s.page(page)?;
            let a = s.annot(page, id)?;
            let to = [rect.x0 as f64, rect.y0 as f64, rect.x1 as f64, rect.y1 as f64];
            if our_signature(&s.doc, &a) || reader_ops::edit::stamps::placed(&s.doc, a.annot).is_some() {
                // A signature or a stamp placed here is its rectangle: readers fit its appearance to it.
                return s.apply(vec![Op::SetAnnotRect { page, annot: a.annot, rect: to, date: annots::stamp().1 }]);
            }
            let m = a.markup.clone().ok_or_else(|| Fail(ReaderStatus::Unsupported, "this annotation can't be moved here".into()))?;
            let from = a.rect;
            let same = ((to[2] - to[0]) - (from[2] - from[0])).abs() < 0.5 && ((to[3] - to[1]) - (from[3] - from[1])).abs() < 0.5;
            let shape = if same { m.shape.shifted([to[0] - from[0], to[1] - from[1]]) } else { m.shape.fitted(from, to) };
            let shape = shape.ok_or_else(|| Fail(ReaderStatus::Unsupported, if same { "a text mark belongs to its text" } else { "this annotation can't be resized" }.into()))?;
            s.apply(vec![Op::EditMarkup { page, annot: a.annot, markup: Markup { shape, ..m }, date: annots::stamp().1 }])
        })
    })
}

/// The annotation the last change added (the first, when it added several: a selection marked
/// over pages): its page, its place in that page's `/Annots` (as `reader_document_annots` lists
/// it on `reader_edit_document`) and its id. False when the last change added none.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_last_added(edit: *const ReaderEdit, page: *mut u32, index: *mut u32, id: *mut u64) -> bool {
    let found = unsafe {
        session(edit, std::ptr::null_mut(), |s| {
            let (p, a) = s.added.ok_or_else(|| bad("nothing was added"))?;
            let r = annots::list(&s.doc, p)?.into_iter().map(|x| x.annot).find(|r| id_of(*r) == a).ok_or_else(|| bad("it's gone"))?;
            let at = annots::place(&s.doc, p, r).ok_or_else(|| bad("it's gone"))?;
            Ok((p as u32, at as u32, a))
        })
    };
    let Ok((p, at, a)) = found else { return false };
    // SAFETY: each, when not null, the caller's to write.
    unsafe {
        for (o, v) in [(page, p), (index, at)] {
            if let Some(o) = o.as_mut() {
                *o = v;
            }
        }
        if let Some(o) = id.as_mut() {
            *o = a;
        }
    }
    true
}

/// Restyle annotation `id` of page `page` (READER_ANNOT_RESTYLABLE): its colour, opacity and
/// width, and its `text` (UTF-8; null keeps it): a note's or a text box's words, a highlight's,
/// underline's or strike-through's comment.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_restyle_annot(edit: *mut ReaderEdit, page: u32, id: u64, style: *const ReaderMarkupStyle, text: *const c_char, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let st = styled(style)?;
        let t = self::text(text)?;
        session(edit, state, |s| {
            let page = s.page(page)?;
            let a = s.annot(page, id)?;
            let m = a.markup.clone().ok_or_else(|| Fail(ReaderStatus::Unsupported, "this annotation can't be restyled here".into()))?;
            // A note's or a text box's words, a text mark's comment.
            let texty = matches!(m.shape, Shape::Note(_) | Shape::FreeText { .. } | Shape::Highlight(_) | Shape::Underline(_) | Shape::StrikeOut(_) | Shape::Squiggly(_));
            let keeps_width = matches!(m.shape, Shape::Highlight(_) | Shape::Underline(_) | Shape::StrikeOut(_) | Shape::Squiggly(_) | Shape::FreeText { .. });
            let shape = match m.shape {
                Shape::FreeText { rect, align, border_color, fill_color, font, .. } => Shape::FreeText { rect, size: st.width as f64, align, border_color, fill_color, font: font.clone() },
                other => other,
            };
            let contents = if texty { t.or(m.contents) } else { m.contents };
            let mut new = markup(shape, &st, contents);
            if keeps_width {
                new.width = m.width;
            }
            // The style carries no fill: a filled rectangle keeps its own.
            new.fill_color = m.fill_color;
            s.apply(vec![Op::EditMarkup { page, annot: a.annot, markup: new, date: annots::stamp().1 }])
        })
    })
}

/// Delete `count` annotations (`ids`) of page `page`, one step to undo.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_delete_annots(edit: *mut ReaderEdit, page: u32, ids: *const u64, count: usize, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        if ids.is_null() || count == 0 || count > 1 << 16 {
            return Err(bad("no annotations to delete"));
        }
        // SAFETY: `count` ids at `ids`, the caller's.
        let ids = std::slice::from_raw_parts(ids, count).to_vec();
        session(edit, state, |s| {
            let page = s.page(page)?;
            let items = ids.iter().map(|&id| s.annot(page, id).map(|a| (page, a.annot))).collect::<Result<Vec<_>, _>>()?;
            s.apply(vec![Op::DeleteAnnots { items }])
        })
    })
}

/// Save the edits into the document's own file. `fd` -1: the path it was opened from, written
/// beside it, checked and renamed over it, so a crash leaves the old file or the new one: what iOS
/// passes for a file in place (its security-scoped URL's path, inside its access). Else `fd`, a
/// descriptor open for reading and writing on that file (Android's ParcelFileDescriptor in "rw"
/// mode, from the storage access framework), written in place: an incremental update appended
/// after the bytes as they were (taken off again if it doesn't read back), else the whole file
/// rewritten from a copy checked in memory; that isn't atomic, so the journal stays until the
/// descriptor is synced. The policy is the desktop's: appended where the file allows it, written
/// whole when it was damaged, signed files appended, an encrypted file stays encrypted with the
/// password it opened with. Then the session goes on from the saved file: no undo past it, the
/// journal gone.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_save(edit: *mut ReaderEdit, fd: c_int, report: *mut ReaderSaveReport, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        session(edit, state, |s| {
            let o = s.options(false)?;
            let (r, home) = if fd == -1 {
                let Home::Path(p) = &s.home else { return Err(bad("it was opened from a file descriptor: save into one (open it read-write)")) };
                (s.doc.save(p, true, &o)?, Home::Path(p.clone()))
            } else {
                let f = dup(fd)?;
                (s.doc.save_into(&f, true, &o)?, Home::File(f))
            };
            report_out(&r, texts(&s.doc), report);
            s.rebase(home, None)
        })
    })
}

/// The document's file was renamed or moved to `path` (UTF-8): the same file, so what's open reads
/// on as it was; saves (reader_edit_save with `fd` -1, a copy's too) go by `path` from now on. For
/// a session on a document opened from a path: iOS renames a file in place, then says so here.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_moved(edit: *mut ReaderEdit, path: *const c_char) -> ReaderStatus {
    call(|| unsafe {
        let path = text_arg(path, "the path")?.map(PathBuf::from).ok_or_else(|| bad("no path"))?;
        session(edit, std::ptr::null_mut(), |s| {
            if !matches!(s.home, Home::Path(_)) {
                return Err(bad("it was opened from a file descriptor: it has no path"));
            }
            if !path.is_file() {
                return Err(Fail(ReaderStatus::Io, format!("{}: no such file", path.display())));
            }
            s.doc.moved(&path);
            s.home = Home::Path(path);
            Ok(())
        })
    })
}

/// Reduce File Size: a smaller copy of the document as edited (its unsaved edits with it) at
/// `level` (READER_REDUCE_*), written whole to `path` (UTF-8), or with `path` null to `fd` (open
/// for writing, emptied first). Kept encrypted as the document is, then opened again and checked
/// to have every page (READER_STATUS_INVALID_PDF, nothing at `path`, when it doesn't). The sizes
/// in `report` (may be null), and whether it's smaller: when not, offer no save. The session's
/// document doesn't change, and the session isn't held while it works (seconds for a big book of
/// scans): run it off the main thread, edits and saves go on meanwhile. `cancel` (may be null)
/// stops it between batches of pages and before the write (READER_STATUS_CANCELLED, nothing at
/// `path`): when another level is picked, or the sheet closes. The write itself runs to its end.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_reduce(edit: *const ReaderEdit, level: u32, path: *const c_char, fd: c_int, cancel: *const ReaderCancel, report: *mut ReaderReduceReport) -> ReaderStatus {
    use reader_ops::edit::compress::{self, Failed, Level};
    call(|| unsafe {
        // The apps' three levels; the CLI's own isn't theirs.
        let level = *Level::ALL.get(level as usize).ok_or_else(|| bad("no such level"))?;
        let path = text_arg(path, "the path")?.map(PathBuf::from);
        let cancel = crate::token(cancel);
        let doc = session(edit, std::ptr::null_mut(), |s| Ok(s.doc.clone()))?;
        let failed = |f: Failed| match f {
            Failed::Write(e) => Fail::from(e),
            Failed::Cancelled => Fail(ReaderStatus::Cancelled, f.to_string()),
            f => Fail(ReaderStatus::InvalidPdf, f.to_string()),
        };
        let r = match path {
            Some(p) => compress::reduce(&doc, level, &p, &cancel).map_err(failed)?,
            None => {
                let (bytes, r) = compress::reduce_to_bytes(&doc, level, &cancel).map_err(failed)?;
                crate::scan::write_fd(fd, &bytes)?;
                r
            }
        };
        if let Some(o) = report.as_mut() {
            *o = ReaderReduceReport { before: r.before, after: r.after, smaller: r.smaller() as u32, images: r.images as u32 };
        }
        Ok(())
    })
}

/// Reduce File Size to fit a size: the finest copy of the document as edited no larger than
/// `max_bytes` (an upload limit; aimed 1% under it): the lossless rewrite when it fits, else
/// images scaled down and saved as JPEG as little as fits, but never coarser than 72 dpi at quality
/// 60, the smallest still readable; that one, `met` 0, when nothing fits. Written and checked as
/// reader_edit_reduce's copy, to `path` or `fd` likewise, with `cancel` likewise (and between the
/// copies it tries, at most six, each beside `path`: nothing at or beside `path` when it stops or
/// fails). `max_bytes` 0 is READER_STATUS_INVALID_ARGUMENT. The sizes, whether it fits and the
/// resolution and quality chosen in `report` (may be null).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_reduce_to_target(edit: *const ReaderEdit, max_bytes: u64, path: *const c_char, fd: c_int, cancel: *const ReaderCancel, report: *mut ReaderReduceTargetReport) -> ReaderStatus {
    use reader_ops::edit::compress::{self, Failed};
    call(|| unsafe {
        if max_bytes == 0 {
            return Err(bad("no size to fit: max_bytes is 0"));
        }
        let path = text_arg(path, "the path")?.map(PathBuf::from);
        let cancel = crate::token(cancel);
        let doc = session(edit, std::ptr::null_mut(), |s| Ok(s.doc.clone()))?;
        let failed = |f: Failed| match f {
            Failed::Write(e) => Fail::from(e),
            Failed::Cancelled => Fail(ReaderStatus::Cancelled, f.to_string()),
            f => Fail(ReaderStatus::InvalidPdf, f.to_string()),
        };
        let t = match path {
            Some(p) => compress::reduce_to_target(&doc, max_bytes, &p, &cancel).map_err(failed)?,
            None => {
                let (bytes, t) = compress::reduce_to_target_bytes(&doc, max_bytes, &cancel).map_err(failed)?;
                crate::scan::write_fd(fd, &bytes)?;
                t
            }
        };
        if let Some(o) = report.as_mut() {
            let (dpi, quality) = t.rung.map_or((0.0, 0), |(d, q)| (d, q as u32));
            let r = t.reduced;
            *o = ReaderReduceTargetReport { before: r.before, after: r.after, target_bytes: t.target_bytes, smaller: r.smaller() as u32, images: r.images as u32, met: t.met as u32, dpi, quality };
        }
        Ok(())
    })
}

/// Save the document as edited to a new file: `path` (UTF-8), or with `path` null `fd` (a
/// descriptor open for reading and writing, emptied first), written whole and compact (appended
/// to a copy for a signed file, which keeps its signatures). Then the session goes on from that
/// file, named `key` for its journal (may be null: `path`); the old file's journal goes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_save_as(edit: *mut ReaderEdit, path: *const c_char, fd: c_int, key: *const c_char, report: *mut ReaderSaveReport, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let path = text_arg(path, "the path")?.map(PathBuf::from);
        let key = self::text(key)?;
        session(edit, state, |s| {
            let o = s.options(true)?;
            let (r, home, key) = match path {
                Some(p) => {
                    let r = s.doc.save(&p, false, &o)?;
                    let k = key.unwrap_or_else(|| p.display().to_string());
                    (r, Home::Path(p), Some(k))
                }
                None => {
                    let f = dup(fd)?;
                    (s.doc.save_into(&f, false, &o)?, Home::File(f), key)
                }
            };
            report_out(&r, texts(&s.doc), report);
            s.rebase(home, key)
        })
    })
}