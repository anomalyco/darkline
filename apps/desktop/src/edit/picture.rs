//! Adding images: a PNG or JPEG dropped on a page lands where it's dropped; Edit ▸ Add Image…
//! puts one in the middle of the page in view. Either way it's placed at the size its file
//! records (at most half the page), drawn into the page's content as an image (see
//! `reader_ops::edit::picture`), and picked (a click picks it again), so it can be dragged
//! into place, resized by its corners with its shape kept (or by a side), or removed with ⌫. Each
//! step is one edit, undone like the others; saving is an incremental update.
//!
//! Copy and paste carry an image between documents: ⌘C on a picked image copies it as Copy image
//! does (`reading::images::copy_page_image`), and ⌘V with no field focused (Rune's root paste), Edit ▸
//! Paste or a page's Paste puts the clipboard's image on the page in view, or where pressed, the
//! same way as a dropped one. The image copied last is kept here too, for where the system's
//! clipboard refused it or can't be read (a headless run, a browser without the permission).
//!
//! The Edit tool (`elements`) picks the images the page itself draws, and those added here, the
//! same way (see `reader_ops::edit::page_images`); one clipped with other drawing is picked to be
//! removed, with a pill saying why it can't move.
//!
//! With no tool armed a press goes to an annotation or a link over the page's drawing first (both
//! are above its content, an added image included), so a link over an image is still followed; only
//! a press on the image itself, or on a handle of the picked one, is the image's.

use reader_i18n::t;
use super::markup::Tool;
use super::elements;
use super::sign::{beyond, dragged, frame, grip_on, grips, moved, resized};
use crate::app::App;
use crate::tab::Tab;
use reader_core::Point;
use reader_ops::edit::{LiftTarget, Op};
use reader_ops::edit::page_images::{self, PageImage};
use reader_ops::edit::picture::{self as engine, ImageData, Placed};
use rune::{El, FileDialogOptions, PointerEvent, Tx, el};
use rune_kit::Kit;
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::rc::Rc;
use std::sync::Arc;

pub(crate) const KINDS: [&str; 3] = ["png", "jpg", "jpeg"];

/// A picked image: one added here (its id) or one the page's own content draws (its index).
#[derive(Clone, Debug, PartialEq)]
pub enum Pick {
    Added(String),
    Drawn(usize),
}

impl Pick {
    /// The edit putting it to fill `rect` of page `page`.
    pub(super) fn moved(&self, page: usize, rect: [f64; 4]) -> Op {
        match self.clone() {
            Pick::Added(id) => Op::MoveImage { page, id, rect },
            Pick::Drawn(index) => Op::MovePageImage { page, index, rect },
        }
    }

    pub(super) fn lift(&self) -> LiftTarget {
        match self.clone() {
            Pick::Added(id) => LiftTarget::Added(id),
            Pick::Drawn(index) => LiftTarget::Image(index),
        }
    }
}

/// An image under a point of the page.
pub(super) struct Under {
    pub pick: Pick,
    /// It's the page's ground, as a scan's picture is: nearly all of it.
    pub ground: bool,
}

/// How much of the page an image covers to be its ground.
const GROUND: f64 = 0.9;

/// The picked image as it is: where, where it can go, and how it changes.
pub(super) struct Rest {
    pub page: usize,
    pub pick: Pick,
    pub rect: [f64; 4],
    pub room: [f64; 4],
    pub movable: bool,
    /// Its sides are the page's (turned by quarters at most): it scales along one of them.
    pub square: bool,
    pub ground: bool,
}

/// Image `pick` of page `page` as the page draws it.
fn drawing(s: &App, page: usize, pick: &Pick) -> Option<PageImage> {
    match pick {
        Pick::Drawn(i) => drawn(s, page).get(*i).cloned(),
        Pick::Added(id) => drawn(s, page).iter().find(|p| p.added.as_ref() == Some(id)).cloned(),
    }
}

fn is_ground(s: &App, page: usize, r: &[f64; 4]) -> bool {
    let Some(p) = s.tab().and_then(|t| t.view.layout.sizes.get(page)).map(|p| [p.w as f64, p.h as f64]) else { return false };
    let side = |i: usize| (r[i + 2].min(p[i]) - r[i].max(0.0)).max(0.0);
    side(0) * side(1) >= GROUND * p[0] * p[1]
}

/// The images under `pt` of page `page`, the topmost first: those added here, then the page's own.
pub(super) fn under(s: &App, page: usize, pt: [f64; 2]) -> Vec<Under> {
    let added = placed(s, page);
    let own = drawn(s, page);
    let added = added.iter().rev().filter(|p| inside(&p.rect, pt)).map(|p| Under { pick: Pick::Added(p.id.clone()), ground: false });
    added.chain(own.iter().rev().filter(|p| p.added.is_none() && inside(&p.rect, pt)).map(|p| Under { pick: Pick::Drawn(p.index), ground: is_ground(s, page, &p.rect) })).collect()
}

/// Where image `pick` of page `page` is.
pub(super) fn rect(s: &App, page: usize, pick: &Pick) -> Option<[f64; 4]> {
    match pick {
        Pick::Added(id) => placed(s, page).iter().find(|p| &p.id == id).map(|p| p.rect),
        Pick::Drawn(i) => drawn(s, page).get(*i).map(|p| p.rect),
    }
}

/// The picked image, when what's picked is on the page still.
pub(super) fn at_rest(s: &App) -> Option<Rest> {
    let (page, pick) = current(s)?.clone();
    let rect = rect(s, page, &pick)?;
    let own = drawing(s, page, &pick);
    let whole = s.tab()?.view.layout.sizes.get(page).map(|p| [0.0, 0.0, p.w as f64, p.h as f64])?;
    Some(Rest {
        page,
        rect,
        // One added here goes anywhere on the page; one of the page's stays in its clip.
        room: own.as_ref().filter(|p| p.added.is_none()).map_or(whole, |p| p.room),
        movable: own.as_ref().is_none_or(|p| p.fixed.is_none()),
        square: own.as_ref().is_none_or(|p| p.axis_aligned),
        ground: own.is_some_and(|p| p.added.is_none()) && is_ground(s, page, &rect),
        pick,
    })
}

/// The arrow keys move the picked image.
pub(super) fn movable(s: &App) -> bool {
    at_rest(s).is_some_and(|p| p.movable)
}

/// The handle of the picked image under `pt` of page `page`.
pub(super) fn grip_at(s: &App, page: usize, pt: [f64; 2]) -> Option<usize> {
    let p = at_rest(s).filter(|p| p.page == page && p.movable)?;
    grip_on(&p.rect, pt, s.tab()?.view.layout.zoom, p.square)
}
#[derive(Clone)]
struct Grab {
    page: usize,
    what: Pick,
    from: [f64; 2],
    start: [f64; 4],
    rect: [f64; 4],
    /// The handle it's held by (`sign::grips`), or its body.
    grip: Option<usize>,
    /// Where it can go (page space).
    room: [f64; 4],
    /// The pointer has gone a drag's distance: it's a drag, not a click.
    going: bool,
}

/// Each page's images, for the document shown (keyed by its id: an edit shows a new one).
type Cache<T> = RefCell<HashMap<(u64, usize), Rc<Vec<T>>>>;

#[derive(Default)]
pub struct State {
    /// The picked image and its page, and the tab it was picked on (read through [`current`]:
    /// another tab shows nothing picked, however it came to the front).
    pub picked: Option<(usize, Pick)>,
    tab: Option<u64>,
    grab: Option<Grab>,
    /// Where files being dragged over a page are: the page and the point (page space).
    drop_at: Option<(usize, [f64; 2])>,
    /// The page images are being dragged over, ringed in the accent.
    drop_over: Option<usize>,
    cache: Cache<Placed>,
    drawn: Cache<PageImage>,
    /// The image copied last (PNG), and whether the system's clipboard refused it.
    pub clip: Option<(Arc<Vec<u8>>, bool)>,
}

/// Page `page`'s images from `cache`, read with `read` when the document shown is new.
fn cached<T>(s: &App, page: usize, cache: &Cache<T>, read: impl Fn(&reader_ops::edit::EditDoc) -> Vec<T>) -> Rc<Vec<T>> {
    let Some(tab) = s.tab() else { return Rc::default() };
    let (Some(doc), Some(ed)) = (tab.doc.as_ref(), tab.edit.editor.as_ref()) else { return Rc::default() };
    let key = (doc.id(), page);
    let mut cache = cache.borrow_mut();
    if let Some(p) = cache.get(&key) {
        return p.clone();
    }
    cache.retain(|k, _| k.0 == key.0);
    // Keep the per-document page cache bounded while scrolling a long document.
    if cache.len() >= 32 {
        cache.clear();
    }
    let p = Rc::new(read(&ed.doc));
    cache.insert(key, p.clone());
    p
}

fn placed(s: &App, page: usize) -> Rc<Vec<Placed>> {
    cached(s, page, &s.edit.pi.cache, |d| engine::placed(d, page).unwrap_or_default())
}

/// The images the page's own content draws (those added here included, marked).
fn drawn(s: &App, page: usize) -> Rc<Vec<PageImage>> {
    cached(s, page, &s.edit.pi.drawn, |d| page_images::list(d, page).unwrap_or_default())
}

impl State {
    pub(crate) fn forget_doc(&self, doc_id: u64) {
        self.cache.borrow_mut().retain(|k, _| k.0 != doc_id);
        self.drawn.borrow_mut().retain(|k, _| k.0 != doc_id);
    }

    pub(crate) fn clear_caches(&self) {
        self.cache.borrow_mut().clear();
        self.drawn.borrow_mut().clear();
    }

    pub(crate) fn is_busy(&self) -> bool {
        self.picked.is_some() || self.grab.is_some() || self.drop_at.is_some()
    }
}

fn inside(r: &[f64; 4], pt: [f64; 2]) -> bool {
    pt[0] >= r[0] && pt[0] <= r[2] && pt[1] >= r[1] && pt[1] <= r[3]
}

/// The picked image and its page, when it was picked on the tab shown.
pub fn current(s: &App) -> Option<&(usize, Pick)> {
    s.edit.pi.picked.as_ref().filter(|_| s.edit.pi.tab.is_some() && s.tab().map(|t| t.id) == s.edit.pi.tab)
}

/// Pick `what` on page `page` of the tab shown.
pub(crate) fn pick(s: &mut App, page: usize, what: Pick) {
    s.edit.pi.tab = s.tab().map(|t| t.id);
    s.edit.pi.picked = Some((page, what));
}

/// The picked image drawn by the page, if that's what's picked.
fn picked_drawn(s: &App, page: usize) -> Option<PageImage> {
    let Some((p, Pick::Drawn(i))) = current(s) else { return None };
    (*p == page).then(|| drawn(s, page).get(*i).cloned()).flatten()
}

/// Why the picked image can't be moved, for the pill over the pages.
pub fn pill(s: &App) -> Option<String> {
    let (page, _) = current(s)?;
    picked_drawn(s, *page)?.fixed
}

/// Put the image in file `path` on page `page`, centred on `at` (page space), and pick it.
fn insert(s: &mut App, page: usize, at: [f64; 2], path: &Path) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    match crate::files::read(path) {
        Ok(b) => insert_bytes(s, page, at, name, b),
        Err(e) => s.edit.error = Some(t::cant_read(name, e)),
    }
}

/// Put image `bytes` (PNG or JPEG) named `name` on page `page`, centred on `at`, and pick it.
fn insert_bytes(s: &mut App, page: usize, at: [f64; 2], name: String, bytes: Vec<u8>) {
    let natural = match engine::natural_size(&name, &bytes) {
        Ok(n) => n,
        Err(e) => {
            s.edit.error = Some(t::cant_add(name, e));
            return;
        }
    };
    let Some(size) = s.tab().and_then(|t| t.view.layout.sizes.get(page).copied()) else { return };
    let (pw, ph) = (size.w as f64, size.h as f64);
    let k = (pw * 0.5 / natural[0]).min(ph * 0.5 / natural[1]).min(1.0);
    let (w, h) = (natural[0] * k, natural[1] * k);
    let x = (at[0] - w / 2.0).clamp(0.0, (pw - w).max(0.0));
    let y = (at[1] - h / 2.0).clamp(0.0, (ph - h).max(0.0));
    let id = reader_ops::edit::annots::stamp().0;
    let image = ImageData { name: name.clone(), bytes: Arc::new(bytes) };
    if super::apply(s, Op::AddImage { page, rect: [x, y, x + w, y + h], image, id: id.clone(), opts: Default::default() }).is_some() {
        if s.trace {
            eprintln!("trace: image {name} added to page {} at {:?}", page + 1, [x, y, x + w, y + h].map(|v| v.round()));
        }
        // Picked, to be dragged into place.
        super::markup::set_tool(s, Tool::Select);
        pick(s, page, Pick::Added(id));
    }
}

/// Edit ▸ Add Image…: the middle of the page in view.
pub fn add_dialog(s: &mut App, tx: &mut Tx) {
    if !s.tab().is_some_and(|t| t.doc.is_some()) {
        return;
    }
    let options = FileDialogOptions { title: t::add_image_title().into(), ..Default::default() }.filter(t::images_filter(), &KINDS);
    crate::files::ask_open(tx, options, |s: &mut App, paths, _tx| {
        let Some((page, [x, y])) = middle(s) else { return };
        for (n, p) in paths.iter().enumerate() {
            insert(s, page, [x + 18.0 * n as f64, y + 18.0 * n as f64], p);
            crate::files::release(p);
        }
    });
}

/// The page in view and the middle of what shows of it (page space).
fn middle(s: &App) -> Option<(usize, [f64; 2])> {
    let tab = s.tab()?;
    let l = &tab.view.layout;
    let page = tab.view.current_page(s.viewport);
    let size = l.sizes.get(page).copied()?;
    let center = Point::new(tab.view.scroll[0] + s.viewport[0] * 0.5, tab.view.scroll[1] + s.viewport[1] * 0.5);
    let (at_page, pt) = l.to_page(center);
    let pt = if at_page == page { pt } else { l.to_page_on(page, center) };
    Some((page, [pt.x.clamp(0.0, size.w) as f64, pt.y.clamp(0.0, size.h) as f64]))
}

/// The picked image, on pages shown with no text selected (⌘C copies the selection then).
pub fn picked_image(s: &App) -> bool {
    current(s).is_some() && !crate::export::has_selection(s) && !s.tab().is_some_and(|t| t.reading.shows())
}

/// ⌘C on the picked image: Copy image's, of the image the page draws there.
pub fn copy(s: &mut App, tx: &mut Tx) {
    let Some((page, what)) = current(s).cloned() else { return };
    let rect = match what {
        Pick::Added(id) => placed(s, page).iter().find(|p| p.id == id).map(|p| p.rect),
        Pick::Drawn(_) => picked_drawn(s, page).map(|p| p.rect),
    };
    let Some(r) = rect.map(|r| r.map(|v| v as f32)) else { return };
    // The one drawn nearest the picked box of those it overlaps (a clip may hide its middle),
    // the topmost of equals, as the press picks.
    let Some(hits) = crate::reading::images::hits(s, page) else { return };
    let over = |h: &&reader_ops::inspect::PageImageHit| {
        let b = h.visible_bbox;
        b[0] <= r[2] && b[2] >= r[0] && b[1] <= r[3] && b[3] >= r[1]
    };
    let off = |h: &&reader_ops::inspect::PageImageHit| h.visible_bbox.iter().zip(r).map(|(a, b)| (a - b).abs()).sum::<f32>();
    if let Some(hit) = hits.iter().rev().filter(over).min_by(|a, b| off(a).total_cmp(&off(b))) {
        crate::reading::images::copy_page_image(s, hit, tx);
    }
}

/// Keep `png`, just copied, for a paste the system's clipboard can't serve; `refused` marks it
/// when that clipboard turned the write down.
pub(crate) fn remember(s: &mut App, png: Arc<Vec<u8>>) {
    s.edit.pi.clip = Some((png, false));
}

pub fn refused(s: &mut App, png: &Arc<Vec<u8>>) {
    if let Some(c) = s.edit.pi.clip.as_mut().filter(|c| Arc::ptr_eq(&c.0, png)) {
        c.1 = true;
    }
}

/// Paste is offered: a document shown as pages, not presented (an edit would end it).
pub fn pastes(s: &App) -> bool {
    s.tab().is_some_and(|t| t.doc.is_some() && !t.reading.shows()) && !crate::present::is_active(s)
}

/// A paste can put an image on the page in view: [`pastes`], with nothing modal over it.
fn can_paste(s: &App, tx: &Tx) -> bool {
    pastes(s) && !crate::keymap::document_blocked(s, tx)
}

/// Edit ▸ Paste (⌘V off the browser): the clipboard read on purpose, which answers even when
/// it holds nothing readable, so the image kept here pastes then too.
pub fn paste_command(s: &mut App, tx: &mut Tx) {
    paste_at(s, None, tx);
}

/// The clipboard read for a paste on the tab shown (`at`: where its page was pressed).
pub fn paste_at(s: &App, at: Option<(usize, [f64; 2])>, tx: &mut Tx) {
    let tab = s.tab().map(|t| t.id);
    tx.read_clipboard(move |s: &mut App, content, tx| {
        // Another tab came to the front meanwhile: the page and point were this one's.
        if s.tab().map(|t| t.id) == tab {
            paste(s, at, content, tx);
        }
    });
}

/// Rune's root paste, with no field focused (the browser's ⌘V, the system's Edit ▸ Paste on
/// macOS): the image in the middle of the page in view.
pub fn on_paste(s: &mut App, content: &rune::ClipboardContent, tx: &mut Tx) {
    paste(s, None, content, tx);
}

/// What the clipboard holds as an image, on the page: the system's image or image file first (a
/// screenshot, a picture copied in another app since), else the one copied here when the system's
/// clipboard gave nothing or refused it.
fn paste(s: &mut App, at: Option<(usize, [f64; 2])>, content: &rune::ClipboardContent, tx: &mut Tx) {
    if !can_paste(s, tx) {
        return;
    }
    let Some((page, at)) = at.or_else(|| middle(s)) else { return };
    if let Some(img) = content.image() {
        return insert_bytes(s, page, at, "clipboard.png".into(), img.png().to_vec());
    }
    let image = |p: &&PathBuf| p.extension().is_some_and(|x| KINDS.contains(&x.to_string_lossy().to_lowercase().as_str()));
    if let Some(p) = content.files().iter().find(image) {
        return insert(s, page, at, p);
    }
    if let Some((png, _)) = s.edit.pi.clip.clone().filter(|c| c.1 || content.is_empty()) {
        insert_bytes(s, page, at, "clipboard.png".into(), png.to_vec());
    }
}

/// Puts dropped images `files` on page `i`, where the drag was over it.
fn drop_on(s: &mut App, i: usize, files: &[PathBuf]) {
    s.edit.pi.drop_over = None;
    let at = s.edit.pi.drop_at.take().filter(|d| d.0 == i).map(|d| d.1);
    let Some(size) = s.tab().and_then(|t| t.view.layout.sizes.get(i).copied()) else { return };
    let at = at.unwrap_or([size.w as f64 / 2.0, size.h as f64 / 2.0]);
    for (n, f) in files.iter().enumerate() {
        insert(s, i, [at[0] + 18.0 * n as f64, at[1] + 18.0 * n as f64], f);
    }
}

/// Page `i` takes dropped images (at zoom `z`), and draws the picked one's frame.
pub fn page(s: &App, i: usize, z: f32, k: &Kit, mut e: El) -> El {
    e = e
        .accepts_extensions(&KINDS)
        .on_drop_hover(move |s: &mut App, over: bool, tx: &mut Tx| {
            tx.instant();
            if over {
                s.edit.pi.drop_over = Some(i);
            } else if s.edit.pi.drop_over == Some(i) {
                s.edit.pi.drop_over = None;
            }
        })
        .on_drop_move(move |s: &mut App, p: PointerEvent, _tx: &mut Tx| s.edit.pi.drop_at = Some((i, [(p.x / z) as f64, (p.y / z) as f64])));
    #[cfg(feature = "fs")]
    {
        e = e.on_drop_files(move |s: &mut App, files: &[PathBuf], _tx: &mut Tx| drop_on(s, i, files));
    }
    // A browser's drop hands over files to read, not paths: they're placed once they're read, on
    // the tab they were dropped on.
    #[cfg(not(feature = "fs"))]
    {
        e = e.on_drop_file_handles(move |s: &mut App, files: &[rune::FileHandle], _tx: &mut Tx| {
            s.edit.pi.drop_over = None;
            let (at, tab) = (s.edit.pi.drop_at.take(), s.tab().map(|t| t.id));
            crate::files::read_dropped(files, move |s: &mut App, paths: Vec<PathBuf>, _tx: &mut Tx| {
                if s.tab().map(|t| t.id) == tab {
                    s.edit.pi.drop_at = at;
                    drop_on(s, i, &paths);
                }
                paths.iter().for_each(|p| crate::files::release(p));
            });
        });
    }
    // Pinned over the page, since the tiles paint over the page's own border.
    if s.edit.pi.drop_over == Some(i) {
        e = e.child(el().key("image-drop-ring").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).border(2.0, k.c.border_focus));
    }
    let ink = elements::accent(s);
    let Some(p) = at_rest(s).filter(|p| p.page == i) else { return e };
    let by = elements::nudged(s, i);
    let r = moving(s, i).map_or([p.rect[0] + by[0], p.rect[1] + by[1], p.rect[2] + by[0], p.rect[3] + by[1]], |m| m.1);
    // A line of the paper's own round it, so the frame shows over a dark picture beside it.
    let theme = s.tab().map(|t| t.view.page_theme).unwrap_or_default();
    let paper = crate::tiles::solid_color(Some(theme.paper()));
    e = e.child(elements::boxed(r, z, 2.5).key("image-halo").radius(3.0).border(1.0, paper));
    // One that stays put: its outline, no handles.
    if !p.movable {
        return e.child(elements::boxed(r, z, 1.5).key("sign-frame").radius(2.0).border(1.5, ink));
    }
    frame(e, r, z, ink, &grips(&r, z, p.square), theme)
}

/// A press's target: the image it takes, and the corner of the picked one it resizes (none: the
/// image itself is picked).
type Target = (Placed, Option<usize>);

/// What a press with no tool armed at page point `pt` on `page` takes, in PDF stacking order: a
/// handle of the picked image (over anything), else nothing when an annotation or a link is over
/// the page's drawing — links and markup annotations are above the page's content, added images
/// included, so a link there is followed rather than the image under it picked — else the image
/// under the press. The Edit tool's presses are `elements`'.
fn target(tab: &mut Tab, tool: Tool, page: usize, pt: [f64; 2], images: &[Placed], picked: Option<&Placed>, zoom: f32) -> Option<Target> {
    if tool != Tool::Select {
        return None;
    }
    if let Some(p) = picked
        && let Some(c) = grip_on(&p.rect, pt, zoom, true)
    {
        return Some((p.clone(), Some(c)));
    }
    if super::markup::hit_in(tab, page, pt).is_some() || tab.link_at_point(page, pt).is_some() {
        return None;
    }
    images.iter().rev().find(|p| inside(&p.rect, pt)).cloned().map(|p| (p, None))
}

/// The pointer with no tool armed: an image added here grabbed to move or (by a handle of the
/// picked one) resize. False leaves the press to markup (an annotation, a link) or the viewer.
pub fn on_drag(s: &mut App, page: usize, pt: [f64; 2], d: &rune::Drag, shift: bool) -> bool {
    use rune::Phase;
    if d.phase != Phase::Down {
        return drag(s, page, pt, d, shift);
    }
    if s.edit.mk.tool != Tool::Select {
        return false;
    }
    elements::settle(s);
    s.edit.el.error = None;
    let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
    let list = placed(s, page);
    let picked = match current(s) {
        Some((p, Pick::Added(id))) if *p == page => list.iter().find(|a| &a.id == id),
        _ => None,
    };
    let Some((p, grip)) = s.tab_mut().and_then(|tab| target(tab, Tool::Select, page, pt, &list, picked, z)) else {
        s.edit.pi.picked = None;
        return false;
    };
    s.edit.mk.picked = None;
    pick(s, page, Pick::Added(p.id));
    grab(s, page, pt, grip);
    true
}

/// The picked image of page `page` taken hold of at `pt`, by handle `grip` or its body. One that
/// can't move is only picked, to be removed; the pill says why.
pub(super) fn grab(s: &mut App, page: usize, pt: [f64; 2], grip: Option<usize>) {
    let Some(p) = at_rest(s).filter(|p| p.page == page) else { return };
    if !p.movable {
        return;
    }
    elements::ask_lift(s, page, p.pick.lift(), p.rect);
    s.edit.pi.grab = Some(Grab { page, what: p.pick, from: pt, start: p.rect, rect: p.rect, grip, room: p.room, going: false });
}

/// The rest of a press on an image: it goes with the pointer 1:1 (along one axis with Shift), or
/// its handle does (a corner keeps its shape, but with Shift), and is put there on release.
pub(super) fn drag(s: &mut App, page: usize, pt: [f64; 2], d: &rune::Drag, shift: bool) -> bool {
    let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
    let Some(g) = s.edit.pi.grab.as_mut().filter(|g| g.page == page) else { return false };
    if d.phase == rune::Phase::Move {
        g.going |= beyond(g.from, pt, z);
        if g.going {
            g.rect = match g.grip {
                Some(n) => resized(g.start, n, [pt[0] - g.from[0], pt[1] - g.from[1]], g.room, shift),
                None => dragged(g.start, None, g.from, elements::along(g.from, pt, shift), g.room),
            };
        }
        return true;
    }
    let Some(g) = s.edit.pi.grab.take() else { return false };
    // A drag given up (Esc, the window left) puts it back.
    if !d.cancelled() && g.going && moved(g.rect, g.start, z) {
        place(s, g.page, g.what, g.start, g.rect, g.grip.is_some());
    }
    true
}

/// Image `what` of page `page`, at `from`, put to fill `to`: one edit, drawn there until the page
/// is.
pub(super) fn place(s: &mut App, page: usize, what: Pick, from: [f64; 4], to: [f64; 4], sized: bool) {
    if s.trace {
        eprintln!("trace: image moved on page {} to {:?}", page + 1, to.map(|v| v.round()));
    }
    let before = elements::before(s, page, &what.lift());
    if super::apply(s, what.moved(page, to)).is_some() {
        elements::linger_picture(s, page, before, from, Some(to));
    } else {
        elements::fail(s, page, from, if sized { t::edit_couldnt_resize_image } else { t::edit_couldnt_move_image });
    }
}

/// ⌫ on the picked image.
pub fn delete(s: &mut App) -> bool {
    elements::settle(s);
    let Some((page, what)) = current(s).cloned() else { return false };
    let at = rect(s, page, &what);
    let before = elements::before(s, page, &what.lift());
    if s.trace {
        eprintln!("trace: image removed from page {}: {what:?}", page + 1);
    }
    s.edit.pi.picked = None;
    let op = match what.clone() {
        Pick::Added(id) => Op::RemoveImage { page, id },
        Pick::Drawn(index) => Op::RemovePageImage { page, index },
    };
    if super::apply(s, op).is_some() {
        if let Some(r) = at {
            elements::linger_picture(s, page, before, r, None);
        }
    } else if let Some(r) = at {
        pick(s, page, what);
        elements::fail(s, page, r, t::edit_couldnt_delete);
    }
    true
}

/// An image is held, being moved or resized.
pub(crate) fn grabbing(s: &App) -> bool {
    s.edit.pi.grab.is_some()
}

pub(super) fn grabbed_page(s: &App) -> Option<usize> {
    s.edit.pi.grab.as_ref().map(|g| g.page)
}

/// The image being dragged, by which handle (none: by its body).
pub(super) fn held(s: &App) -> Option<Option<usize>> {
    s.edit.pi.grab.as_ref().filter(|g| g.going).map(|g| g.grip)
}

/// The image being dragged on page `page`: where it was, and where it is.
pub(super) fn moving(s: &App, page: usize) -> Option<([f64; 4], [f64; 4])> {
    s.edit.pi.grab.as_ref().filter(|g| g.going && g.page == page).map(|g| (g.start, g.rect))
}

/// Esc: nothing picked.
pub fn reset(s: &mut App) -> bool {
    s.edit.pi.grab = None;
    s.edit.pi.picked.take().is_some_and(|_| s.edit.pi.tab.take() == s.tab().map(|t| t.id))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Layout;
    use reader_core::Document;
    use reader_ops::Bytes;
    use std::path::PathBuf;
    use std::sync::Arc;

    /// A two-page PDF whose first page has a link annotation to the second. In page space (y
    /// down from the top of its 612×792 page) the link is [70, 70, 220, 182].
    fn linked_pdf() -> Vec<u8> {
        let objs = [
            "<</Type/Catalog/Pages 2 0 R>>".to_string(),
            "<</Type/Pages/Kids[3 0 R 4 0 R]/Count 2>>".to_string(),
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Resources<<>>/Annots[5 0 R]>>".to_string(),
            "<</Type/Page/Parent 2 0 R/MediaBox[0 0 612 792]/Resources<<>>>>".to_string(),
            "<</Type/Annot/Subtype/Link/Rect[70 610 220 722]/Border[0 0 0]/A<</S/GoTo/D[4 0 R/XYZ 0 792 null]>>>>".to_string(),
        ];
        let mut out = b"%PDF-1.7\n".to_vec();
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let x = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
        for o in offs {
            out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<</Size {}/Root 1 0 R>>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    /// A 1×1 PNG: AddImage reads its format and size from it.
    fn png() -> Vec<u8> {
        let mut out = Vec::new();
        {
            let mut e = png::Encoder::new(&mut out, 1, 1);
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Eight);
            e.write_header().unwrap().write_image_data(&[0, 0, 0, 0]).unwrap();
        }
        out
    }

    /// A tab showing `doc` at zoom 1.
    fn shown(doc: Document) -> Tab {
        let mut tab = Tab::new(1, PathBuf::from("linked.pdf"));
        tab.view.layout = Layout::new(Arc::new(doc.page_sizes()), 1.0, [800.0, 600.0], 1.0);
        tab.doc = Some(doc);
        tab
    }

    /// A link over an added image takes the press (it's followed), while the image away from the
    /// link is picked, and its corner still resizes it once picked (G17).
    #[test]
    fn a_link_over_an_added_image_is_followed_not_picked() {
        let bytes = linked_pdf();
        let base = Document::from_bytes(bytes.clone(), None).unwrap();
        let mut doc = reader_ops::edit::open(Arc::new(Bytes::Owned(bytes)), None, None).unwrap();
        let image = ImageData { name: "dot.png".into(), bytes: Arc::new(png()) };
        doc.apply(Op::AddImage { page: 0, rect: [80.0, 80.0, 300.0, 300.0], image, id: "image-1".into(), opts: Default::default() }).unwrap();
        let images = engine::placed(&doc, 0).unwrap();
        assert_eq!(images.len(), 1, "the image is on the page");
        let mut tab = shown(base.with_overlay(doc.overlay().unwrap()).unwrap());
        assert_eq!(tab.doc.as_ref().unwrap().links(0).len(), 1, "the link is on the page");
        assert!(tab.link_at_point(0, [145.0, 126.0]).is_some(), "the point is on the link");
        // The link is over the image, its top-left corner included: it takes the press, so a
        // click follows it (`nav::follow`) instead of picking the image.
        assert!(target(&mut tab, Tool::Select, 0, [145.0, 126.0], &images, None, 1.0).is_none());
        // Off the link, the image is picked as ever.
        let (p, corner) = target(&mut tab, Tool::Select, 0, [280.0, 280.0], &images, None, 1.0).expect("the image away from the link is picked");
        assert_eq!((p.id.as_str(), corner), ("image-1", None));
        // Picked, its corner resizes it, even with the link under it.
        let (p, corner) = target(&mut tab, Tool::Select, 0, [80.0, 80.0], &images, images.first(), 1.0).expect("the picked image's corner is a resize");
        assert_eq!((p.id.as_str(), corner), ("image-1", Some(0)));
    }
}
