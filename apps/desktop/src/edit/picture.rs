//! Adding images: a PNG or JPEG dropped on a page lands where it's dropped; Edit ▸ Add Image…
//! puts one in the middle of the page in view. Either way it's placed at the size its file
//! records (at most half the page), drawn into the page's content as an image (see
//! `reader_ops::edit::picture`), and picked (a click picks it again), so it can be dragged
//! into place, resized by its corners with its shape kept, or removed with ⌫. Each step is one
//! edit, undone like the others; saving is an incremental update.
//!
//! The Edit text tool picks the images the page itself draws the same way, under any annotation (see
//! `reader_ops::edit::page_images`); one clipped with other drawing is picked to be removed, with
//! a pill saying why it can't move.

use reader_i18n::t;
use super::markup::Tool;
use super::sign::{beyond, corner_at, dragged, frame, moved};
use crate::app::App;
use reader_ops::edit::Op;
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

#[derive(Clone)]
struct Grab {
    page: usize,
    what: Pick,
    from: [f64; 2],
    start: [f64; 4],
    rect: [f64; 4],
    corner: Option<usize>,
    /// Where it can go (page space).
    room: [f64; 4],
    /// The pointer has gone a drag's distance: it's a drag, not a click.
    going: bool,
}

/// Each page's images, for the document shown (keyed by its id: an edit shows a new one).
type Cache<T> = RefCell<HashMap<(u64, usize), Rc<Vec<T>>>>;

#[derive(Default)]
pub struct State {
    /// The picked image and its page.
    pub picked: Option<(usize, Pick)>,
    grab: Option<Grab>,
    /// Where files being dragged over a page are: the page and the point (page space).
    drop_at: Option<(usize, [f64; 2])>,
    /// The page images are being dragged over, ringed in the accent.
    drop_over: Option<usize>,
    cache: Cache<Placed>,
    drawn: Cache<PageImage>,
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

fn inside(r: &[f64; 4], pt: [f64; 2]) -> bool {
    pt[0] >= r[0] && pt[0] <= r[2] && pt[1] >= r[1] && pt[1] <= r[3]
}

/// The picked image drawn by the page, if that's what's picked.
fn picked_drawn(s: &App, page: usize) -> Option<PageImage> {
    let Some((p, Pick::Drawn(i))) = &s.edit.pi.picked else { return None };
    (*p == page).then(|| drawn(s, page).get(*i).cloned()).flatten()
}

/// Why the picked image can't be moved, for the pill over the pages.
pub fn pill(s: &App) -> Option<String> {
    let (page, _) = s.edit.pi.picked.as_ref()?;
    picked_drawn(s, *page)?.fixed
}

/// Put the image in file `path` on page `page`, centred on `at` (page space), and pick it.
fn insert(s: &mut App, page: usize, at: [f64; 2], path: &Path) {
    let name = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    let bytes = match crate::files::read(path) {
        Ok(b) => b,
        Err(e) => {
            s.edit.error = Some(t::cant_read(name, e));
            return;
        }
    };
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
        s.edit.pi.picked = Some((page, Pick::Added(id)));
    }
}

/// Edit ▸ Add Image…: the middle of the page in view.
pub fn add_dialog(s: &mut App, tx: &mut Tx) {
    if !s.tab().is_some_and(|t| t.doc.is_some()) {
        return;
    }
    let options = FileDialogOptions { title: t::add_image_title().into(), ..Default::default() }.filter(t::images_filter(), &KINDS);
    crate::files::ask_open(tx, options, |s: &mut App, paths, _tx| {
        let viewport = s.viewport;
        let Some(tab) = s.tab_mut() else { return };
        let page = tab.view.current_page(viewport);
        let Some(size) = tab.view.layout.sizes.get(page).copied() else { return };
        // The middle of what shows of the page, else of the page.
        let l = &tab.view.layout;
        let top = (tab.view.scroll[1] - l.tops[page]) / l.zoom;
        let mid_y = (top + viewport[1] / l.zoom / 2.0).clamp(0.0, size.h);
        for (n, p) in paths.iter().enumerate() {
            insert(s, page, [size.w as f64 / 2.0 + 18.0 * n as f64, mid_y as f64 + 18.0 * n as f64], p);
            crate::files::release(p);
        }
    });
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
        .on_drop_move(move |s: &mut App, p: PointerEvent, _tx: &mut Tx| s.edit.pi.drop_at = Some((i, [(p.x / z) as f64, (p.y / z) as f64])))
        .on_drop_files(move |s: &mut App, files: &[PathBuf], _tx: &mut Tx| {
            s.edit.pi.drop_over = None;
            let at = s.edit.pi.drop_at.take().filter(|d| d.0 == i).map(|d| d.1);
            let Some(size) = s.tab().and_then(|t| t.view.layout.sizes.get(i).copied()) else { return };
            let at = at.unwrap_or([size.w as f64 / 2.0, size.h as f64 / 2.0]);
            for (n, f) in files.iter().enumerate() {
                insert(s, i, [at[0] + 18.0 * n as f64, at[1] + 18.0 * n as f64], f);
            }
        });
    // Pinned over the page, since the tiles paint over the page's own border.
    if s.edit.pi.drop_over == Some(i) {
        e = e.child(el().key("image-drop-ring").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).border(2.0, k.c.border_focus));
    }
    let rect = match (&s.edit.pi.grab, &s.edit.pi.picked) {
        (Some(g), _) if g.page == i => Some(g.rect),
        (Some(_), _) => None,
        (None, Some((p, Pick::Added(id)))) if *p == i => placed(s, i).iter().find(|p| &p.id == id).map(|p| p.rect),
        (None, Some((p, Pick::Drawn(_)))) if *p == i => match picked_drawn(s, i) {
            // One that stays put: its outline, no handles.
            Some(im) if im.fixed.is_some() => {
                let [x0, y0, x1, y1] = im.rect.map(|v| v as f32 * z);
                return e.child(el().key("sign-frame").absolute(x0 - 1.5, y0 - 1.5).size(x1 - x0 + 3.0, y1 - y0 + 3.0).radius(2.0).border(1.5, k.c.border_focus));
            }
            im => im.map(|im| im.rect),
        },
        _ => None,
    };
    match rect {
        Some(r) => frame(e, r, z, k),
        None => e,
    }
}

/// An image grabbed to move or (by a corner of the picked one) resize: one added here, with no
/// tool armed; with Edit text, under any annotation, one the page draws. False leaves the press
/// to markup.
pub fn on_drag(s: &mut App, page: usize, pt: [f64; 2], d: &rune::Drag) -> bool {
    use rune::Phase;
    match d.phase {
        Phase::Down => {
            let tool = s.edit.mk.tool;
            if !matches!(tool, Tool::Select | Tool::Text) {
                return false;
            }
            let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
            let list = placed(s, page);
            let picked = match &s.edit.pi.picked {
                Some((p, Pick::Added(id))) if *p == page => list.iter().find(|a| &a.id == id),
                _ => None,
            };
            let corner = picked.and_then(|p| corner_at(&p.rect, pt, z).map(|c| (p.clone(), Some(c))));
            let body = || list.iter().rev().find(|p| pt[0] >= p.rect[0] && pt[0] <= p.rect[2] && pt[1] >= p.rect[1] && pt[1] <= p.rect[3]).map(|p| (p.clone(), None));
            let room = s.tab().and_then(|t| t.view.layout.sizes.get(page).copied()).map_or([0.0; 4], |p| [0.0, 0.0, p.w as f64, p.h as f64]);
            if let Some((p, corner)) = corner.or_else(body).filter(|_| tool == Tool::Select) {
                s.edit.mk.picked = None;
                s.edit.pi.picked = Some((page, Pick::Added(p.id.clone())));
                s.edit.pi.grab = Some(Grab { page, what: Pick::Added(p.id), from: pt, start: p.rect, rect: p.rect, corner, room, going: false });
                return true;
            }
            // Annotations are over the page's drawing; the page's own images are the Edit text
            // tool's (it changes the page itself), so a press on a scan selects its text.
            if tool != Tool::Text || super::markup::hit(s, page, pt).is_some() {
                s.edit.pi.picked = None;
                return false;
            }
            let list = drawn(s, page);
            let corner = picked_drawn(s, page).filter(|p| p.fixed.is_none()).and_then(|p| corner_at(&p.rect, pt, z).map(|c| (p, Some(c))));
            let body = || list.iter().rev().find(|p| p.added.is_none() && inside(&p.rect, pt)).map(|p| (p.clone(), None));
            let Some((p, corner)) = corner.or_else(body) else {
                s.edit.pi.picked = None;
                return false;
            };
            s.edit.mk.picked = None;
            s.edit.pi.picked = Some((page, Pick::Drawn(p.index)));
            // One that can't move is picked to be removed; the pill says why.
            if p.fixed.is_none() {
                s.edit.pi.grab = Some(Grab { page, what: Pick::Drawn(p.index), from: pt, start: p.rect, rect: p.rect, corner, room: p.room, going: false });
            }
            true
        }
        Phase::Move => {
            let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
            let Some(g) = s.edit.pi.grab.as_mut() else { return false };
            g.going |= beyond(g.from, pt, z);
            if g.going {
                g.rect = dragged(g.start, g.corner, g.from, pt, g.room);
            }
            true
        }
        Phase::Up => {
            let z = s.tab().map_or(1.0, |t| t.view.layout.zoom);
            let Some(g) = s.edit.pi.grab.take() else { return s.edit.pi.picked.as_ref().is_some_and(|p| matches!(p.1, Pick::Drawn(_))) };
            if g.going && moved(g.rect, g.start, z) {
                if s.trace {
                    eprintln!("trace: image moved on page {} to {:?}", g.page + 1, g.rect.map(|v| v.round()));
                }
                let op = match g.what {
                    Pick::Added(id) => Op::MoveImage { page: g.page, id, rect: g.rect },
                    Pick::Drawn(index) => Op::MovePageImage { page: g.page, index, rect: g.rect },
                };
                super::apply(s, op);
            }
            true
        }
    }
}

/// ⌫ on the picked image.
pub fn delete(s: &mut App) -> bool {
    let Some((page, what)) = s.edit.pi.picked.take() else { return false };
    if s.trace {
        eprintln!("trace: image removed from page {}: {what:?}", page + 1);
    }
    super::apply(
        s,
        match what {
            Pick::Added(id) => Op::RemoveImage { page, id },
            Pick::Drawn(index) => Op::RemovePageImage { page, index },
        },
    );
    true
}

/// Esc: nothing picked.
pub fn reset(s: &mut App) -> bool {
    s.edit.pi.grab = None;
    s.edit.pi.picked.take().is_some()
}
