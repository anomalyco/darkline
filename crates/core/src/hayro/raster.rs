//! CPU rasterisation: whole pages directly, tiles from per-page display lists.

use super::HayroBackend;
use super::render::canvas::{Canvas, Tracked};
use super::render::record::{DisplayList, Recorder};
use super::render::{Guard, RenderCache, RenderSettings, SequentialMode, StopRender, can_stream, render_into};
use crate::error::{Error, ErrorKind, Result};
use crate::geom::Transform;
use crate::render::{Bitmap, CancelToken, RenderRequest};
use hayro_interpret::hayro_syntax::Pdf;
use hayro_interpret::util::TransformExt;
use kurbo::{Affine, Rect};
use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, Weak};
use vello_cpu::color::AlphaColor;
use vello_cpu::{PixmapMut, RasterizerSettings, RenderContext, Resources, TargetInit};

type Cache<'a> = RenderCache<'a>;

self_cell::self_cell!(
    /// A document and the render cache (fonts, glyph outlines) that borrows from it.
    struct Cached {
        owner: Arc<Pdf>,
        #[not_covariant]
        dependent: Cache,
    }
);

struct Slot {
    id: u64,
    /// Dead once the document is closed (`HayroBackend::alive`). Not the `Pdf`'s own count:
    /// every thread's slot holds the `Pdf`, so it never fell to one while others had slots.
    alive: Weak<()>,
    renders: u32,
    cached: Cached,
}

/// Renders before a cache is dropped and rebuilt, bounding its glyph caches.
const RENDERS_PER_CACHE: u32 = 400;
/// Documents a thread keeps caches for.
const SLOTS: usize = 3;
/// Drawing budget per scene, in the guard's units (retained geometry, glyphs and
/// weighted samples). Bound each scene, including a retry tile: a 400 KB flate
/// bomb otherwise took 3 GB and 10 s.
pub(crate) const DRAW_BUDGET: u64 = 8_000_000;
/// Drawing calls per render (paths, glyph runs, images).
pub(crate) const MAX_CALLS: u64 = 500_000;

/// Run an interpretation that may stop early (see `Guard`). A stop, or a panic going on to
/// `Document::render`, leaves the thread's render cache in an unknown state, so it is dropped.
pub(super) fn guarded(b: &HayroBackend, f: impl FnOnce()) -> bool {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(()) => true,
        Err(payload) => {
            CACHES.with(|c| c.slots().retain(|s| s.id != b.id));
            if !payload.is::<StopRender>() {
                std::panic::resume_unwind(payload);
            }
            false
        }
    }
}

/// Pages a render cache keeps decoded (`page`).
const RECENT_PAGES: usize = 2;

/// Page `i` to interpret: a detached copy, as text extraction uses, since the shared page keeps
/// its decoded content stream for good (a grid flung through 17,000 pages held them all). The
/// cache keeps the last few, so one page's renders on a thread (its preview, its display list,
/// direct tiles) decode it once; the cache itself goes every `RENDERS_PER_CACHE` renders. A page
/// decoded anew starts a generation of fonts: the cache keeps those of the pages it drew last,
/// not of every page (500 distinct Type 3 fonts a page held 590 MB a thread after 16 pages).
fn page<'a>(pdf: &'a Pdf, cache: &RenderCache<'a>, i: usize) -> Option<std::rc::Rc<hayro_interpret::hayro_syntax::page::Page<'a>>> {
    let mut recent = cache.pages.borrow_mut();
    if let Some(k) = recent.iter().position(|(p, _)| *p == i) {
        let hit = recent.remove(k);
        let page = hit.1.clone();
        recent.push(hit);
        return Some(page);
    }
    let page = std::rc::Rc::new(pdf.pages().get(i)?.detached());
    cache.interpreter_cache.age_fonts();
    if recent.len() >= RECENT_PAGES {
        recent.remove(0);
    }
    recent.push((i, page.clone()));
    Some(page)
}

/// Largest display list kept for one page at one scale.
const LIST_MAX_BYTES: usize = 192 << 20;

/// A thread's render caches, behind a lock so `trim_caches` can drop an idle thread's from another.
struct ThreadCaches {
    slots: Mutex<Vec<Slot>>,
    /// The `TRIMS` these were last trimmed at: a thread rendering through a trim drops its own as
    /// its next render starts.
    trimmed: AtomicU64,
}

// SAFETY: a render cache holds `Rc`s (fonts, glyph and outline caches, pages), which is why it's
// not `Send`: their counts aren't atomic. Every clone of them is made and dropped inside one
// `with_cache` call (whose callbacks return nothing of the cache: their result can't name its
// lifetime, and they all return `()`), and every use, drop included, is under `slots`'s lock, so
// no two threads ever touch one cache's counts at once, which is all `Rc` needs. Nothing in one
// is tied to the thread that made it.
#[allow(unsafe_code)]
unsafe impl Send for ThreadCaches {}
#[allow(unsafe_code)]
unsafe impl Sync for ThreadCaches {}

impl ThreadCaches {
    fn slots(&self) -> std::sync::MutexGuard<'_, Vec<Slot>> {
        // A render that panicked has had its slot dropped (`guarded`); the rest are sound.
        self.slots.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// The slots unless their thread is rendering now. Poisoned as `slots` is, sound: a render
    /// that stopped (`StopRender`, a cancel or the drawing budget) unwinds out of `with_cache`
    /// holding the lock, and every trim then skipped that thread for good, with what it cached.
    fn try_slots(&self) -> Option<std::sync::MutexGuard<'_, Vec<Slot>>> {
        match self.slots.try_lock() {
            Ok(g) => Some(g),
            Err(std::sync::TryLockError::Poisoned(e)) => Some(e.into_inner()),
            Err(std::sync::TryLockError::WouldBlock) => None,
        }
    }
}

/// Trims so far (`trim_caches`).
static TRIMS: AtomicU64 = AtomicU64::new(0);

/// Every thread's render caches, for `trim_caches` (a thread's go when it ends).
fn threads() -> &'static Mutex<Vec<Weak<ThreadCaches>>> {
    static THREADS: Mutex<Vec<Weak<ThreadCaches>>> = Mutex::new(Vec::new());
    &THREADS
}

thread_local! {
    static CACHES: Arc<ThreadCaches> = {
        let c = Arc::new(ThreadCaches { slots: Mutex::new(Vec::new()), trimmed: AtomicU64::new(TRIMS.load(Ordering::Relaxed)) });
        let mut all = threads().lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|t| t.strong_count() > 0);
        all.push(Arc::downgrade(&c));
        c
    };
}

/// Drop this thread's render caches of documents that have been closed: each holds the whole
/// parsed document (page tree, decoded content streams, fonts, glyph bitmaps). And the open
/// ones' pages decoded last (`page`, ~20 MB of content streams on a map, on every thread): tiles
/// replay display lists, so a page is decoded again only for a new one. Their fonts with them,
/// as they're built again from the font programs kept: every idle worker held the fonts of the
/// pages it drew last, 386 MB across the list recorders after a pass over 500 distinct Type 3
/// fonts a page. Threads that render call it when they go idle; a closed document is otherwise
/// kept until the thread renders again.
pub fn trim_thread_caches() {
    super::render::trim_replayed_glyphs();
    #[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
    let _ = SPARE_CTX.try_with(|c| {
        if let Ok(mut slot) = c.try_lock() {
            drop(slot.take());
        }
    });
    let _ = CACHES.try_with(|c| {
        if let Some(mut slots) = c.try_slots() {
            slots.retain(|s| s.alive.strong_count() > 0);
            for s in slots.iter() {
                s.cached.with_dependent(|_, cache| {
                    cache.pages.borrow_mut().clear();
                    cache.interpreter_cache.clear_fonts();
                    *cache.decoded_images.borrow_mut() = Default::default();
                    *cache.outline_cache.borrow_mut() = Default::default();
                });
            }
        }
    });
}

/// Threshold of freed cache/list bytes on document close that triggers returning allocator
/// pages to the OS, avoiding per-close overhead on small documents while keeping long-lived
/// multi-document workers from retaining tens of megabytes of freed arena memory.
const RELEASE_ON_CLOSE_BYTES: usize = 16 << 20;

/// Drop every thread's render cache of document `id`, whose backend is going: each holds the whole
/// parsed document (and its file's mapping) and what its pages decoded. A thread rendering now
/// drops it as its next render starts or when it goes idle. Threads trimmed only for themselves,
/// so the tile workers, woken by the closed tab while the tab still held the document, slept on
/// with it until the next render, and the recent files' thumbnailer never let go: 1.2 GB of a
/// closed tab's caches stayed.
pub(super) fn forget_caches(id: u64) {
    let mut freed = 0usize;
    let threads: Vec<Arc<ThreadCaches>> = threads().lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    for t in threads {
        if let Some(mut slots) = t.try_slots() {
            slots.retain(|s| {
                if s.id == id {
                    s.cached.with_dependent(|_, cache| {
                        freed = freed.saturating_add(cache.decoded_images.borrow().bytes());
                        freed = freed.saturating_add(cache.outline_cache.borrow().bytes);
                        freed = freed.saturating_add(cache.glyph_cache.borrow().bytes());
                    });
                    false
                } else {
                    true
                }
            });
        }
    }
    if freed >= RELEASE_ON_CLOSE_BYTES {
        crate::text_index::release_memory();
    }
}

/// Clear parsed fonts, decoded images, glyph/outline caches and recent detached pages of one
/// idle slot, keeping its parsed document, font programs and object cache warm.
fn trim_slot_caches(cache: &RenderCache<'_>) {
    cache.pages.borrow_mut().clear();
    cache.interpreter_cache.clear_fonts();
    *cache.decoded_images.borrow_mut() = Default::default();
    *cache.outline_cache.borrow_mut() = Default::default();
    *cache.glyph_cache.borrow_mut() = Default::default();
    *cache.glyph_areas.borrow_mut() = Default::default();
}

/// Clear idle threads' large render caches (pages, fonts, decoded images, outlines and glyph
/// bitmaps), drop every cache of documents not in `keep_docs`, and let go of pooled render
/// contexts and replayed glyphs. Display lists are left for the caller's own trim.
pub fn trim_idle_render_caches(keep_docs: &[&crate::Document]) {
    let keep_ids: Vec<u64> = keep_docs.iter().filter_map(|d| d.cache_id()).collect();
    let threads: Vec<Arc<ThreadCaches>> = threads().lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    for t in threads {
        // A thread rendering now holds its lock; it catches up when it next goes idle.
        if let Some(mut slots) = t.try_slots() {
            slots.retain(|s| s.alive.strong_count() > 0 && keep_ids.contains(&s.id));
            for s in slots.iter() {
                s.cached.with_dependent(|_, cache| trim_slot_caches(cache));
            }
        }
    }
    #[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
    trim_all_spare_contexts();
    super::render::trim_all_replayed_glyphs();
}

/// Let go of what rendering keeps between renders, for memory pressure (the mobile apps' trim),
/// on every thread, not only this one: glyphs drawn for lists replayed at other scales, closed
/// documents' caches, pooled multi-threaded render contexts, idle slots' pages, fonts, image,
/// outline and glyph caches, and display lists past the quarter of their budget used last. With
/// `all`, every display list and every thread's render caches too (parsed fonts, glyph and image
/// caches, the pages each drew last): an idle thread's go now, a busy one's as its next render
/// starts. All are made again as pages are drawn. Then the freed memory goes back to the system.
pub fn trim_caches(all: bool) {
    if all {
        TRIMS.fetch_add(1, Ordering::Relaxed);
    }
    let trims = TRIMS.load(Ordering::Relaxed);
    let threads: Vec<Arc<ThreadCaches>> = threads().lock().unwrap_or_else(|e| e.into_inner()).iter().filter_map(Weak::upgrade).collect();
    for t in threads {
        // A thread rendering now holds its lock; it catches up as its next render starts.
        if let Some(mut slots) = t.try_slots() {
            if all {
                slots.clear();
                t.trimmed.store(trims, Ordering::Relaxed);
            } else {
                slots.retain(|s| s.alive.strong_count() > 0);
                for s in slots.iter() {
                    s.cached.with_dependent(|_, cache| trim_slot_caches(cache));
                }
            }
        }
    }
    #[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
    trim_all_spare_contexts();
    super::render::trim_all_replayed_glyphs();
    if all {
        super::pdf3d::trim_scenes();
        super::pdf3d::trim_posters(true);
    }
    evict(None, if all { 0 } else { LIST_BUDGET.load(Ordering::Relaxed) / 4 });
    crate::text_index::release_memory();
}

pub(super) fn with_cache<R>(b: &HayroBackend, f: impl for<'q> FnOnce(&'q Pdf, &RenderCache<'q>) -> R) -> R {
    CACHES.with(|c| {
        let mut slots = c.slots();
        // Trimmed while this thread was busy: start afresh.
        let trims = TRIMS.load(Ordering::Relaxed);
        if c.trimmed.swap(trims, Ordering::Relaxed) != trims {
            slots.clear();
        }
        // Forget closed documents and stale caches.
        slots.retain(|s| s.alive.strong_count() > 0 && s.renders < RENDERS_PER_CACHE);
        let i = match slots.iter().position(|s| s.id == b.id) {
            Some(i) => i,
            None => {
                if slots.len() >= SLOTS {
                    slots.remove(0);
                }
                slots.push(Slot { id: b.id, alive: Arc::downgrade(&b.alive), renders: 0, cached: Cached::new(b.pdf.clone(), |_| RenderCache::new()) });
                slots.len() - 1
            }
        };
        let slot = &mut slots[i];
        slot.renders += 1;
        slot.cached.with_dependent(|pdf, cache| f(pdf, cache))
    })
}

// ---- Display list cache: shared by all documents, bounded in bytes. ----

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
struct ListKey {
    theme: crate::PageTheme,
    doc: u64,
    page: usize,
    scale: u64,
    annotations: bool,
    no_zoom: bool,
    /// Glyphs as outlines (lists for other rasterisers, `crate::display`).
    vector: bool,
    /// The layer state's fingerprint: a list recorded with one set of layers on is never drawn
    /// with another (`0` for a document without any).
    layers: u64,
}

type ListCell = Arc<OnceLock<Option<Arc<DisplayList>>>>;

struct ListEntry {
    cell: ListCell,
    tick: u64,
    bytes: usize,
    /// Given up for its size or drawing budget (not for a feature lists don't have): its tiles
    /// interpret the whole page, each as costly as a recording, so few run at once.
    heavy: bool,
}

#[derive(Default)]
struct Lists {
    map: HashMap<ListKey, ListEntry>,
    bytes: usize,
    tick: u64,
}

/// What a tile draws from.
enum Source {
    /// The page's list at the tile's scale.
    Exact(Arc<DisplayList>),
    /// A list at another scale, while the exact one records.
    Nearest(Arc<DisplayList>, f64),
    /// A list recorded at a smaller scale that draws this one exactly (`DisplayList::serves`).
    Scaled(Arc<DisplayList>, f64),
    /// No list (the page can't be recorded): draw directly. `heavy`: it was too big to record.
    None { heavy: bool },
}

static LIST_BUDGET: AtomicUsize = AtomicUsize::new(320 << 20);

fn lists() -> &'static Mutex<Lists> {
    static LISTS: OnceLock<Mutex<Lists>> = OnceLock::new();
    LISTS.get_or_init(Default::default)
}

/// Bytes of display lists kept across all documents (default 320 MB).
pub fn set_display_list_budget(bytes: usize) {
    let prev = LIST_BUDGET.swap(bytes, Ordering::Relaxed);
    let mut l = lists().lock().unwrap();
    if bytes > prev {
        // Drop entries refused for size under the smaller budget so they can be retried.
        l.map.retain(|_, e| !(e.heavy && e.cell.get().is_some_and(Option::is_none)));
    }
    evict_locked(&mut l, None, bytes);
}

/// Bytes of display lists kept across all documents (default 320 MB).
pub fn display_list_budget() -> usize {
    LIST_BUDGET.load(Ordering::Relaxed)
}

/// Bytes of display lists held now, and how many.
pub fn display_list_usage() -> (usize, usize) {
    let l = lists().lock().unwrap();
    (l.bytes, l.map.len())
}

/// Drop the least recently used display lists not on `keep` pages until they hold
/// `target_bytes` bytes or fewer, and return the bytes freed. The budget itself is untouched,
/// so the next page drawn still has its full share.
pub fn trim_display_lists_keeping(keep: &[(&crate::Document, std::ops::Range<usize>)], target_bytes: usize) -> usize {
    let keep_ids: Vec<(u64, std::ops::Range<usize>)> = keep.iter().filter_map(|(d, r)| d.cache_id().map(|id| (id, r.clone()))).collect();
    let kept = |k: &ListKey| keep_ids.iter().any(|(d, r)| *d == k.doc && r.contains(&k.page));
    let mut removed = Vec::new();
    let mut freed = 0usize;
    {
        let mut l = lists().lock().unwrap();
        while l.bytes > target_bytes {
            let victim = l
                .map
                .iter()
                .filter(|(k, e)| e.bytes > 0 && !kept(k))
                .min_by_key(|(_, e)| e.tick)
                .map(|(k, _)| *k);
            let Some(k) = victim else { break };
            if let Some(e) = l.map.remove(&k) {
                l.bytes -= e.bytes;
                freed = freed.saturating_add(e.bytes);
                removed.push(e);
            }
        }
        if target_bytes == 0 {
            let keys: Vec<ListKey> = l.map.keys().filter(|k| !kept(k)).copied().collect();
            for k in keys {
                if let Some(e) = l.map.remove(&k) {
                    l.bytes -= e.bytes;
                    freed = freed.saturating_add(e.bytes);
                    removed.push(e);
                }
            }
        }
    }
    // Recorded lists own command buffers: drop them outside the cache lock.
    drop(removed);
    freed
}

/// Drop the least recently used lists (not `keep`) until they hold `budget` bytes or fewer.
fn evict(keep: Option<ListKey>, budget: usize) {
    let mut l = lists().lock().unwrap();
    evict_locked(&mut l, keep, budget);
}

fn evict_locked(l: &mut Lists, keep: Option<ListKey>, budget: usize) {
    while l.bytes > budget {
        let Some(k) = l.map.iter().filter(|(k, _)| Some(**k) != keep).min_by_key(|(_, e)| e.tick).map(|(k, _)| *k) else { break };
        if let Some(e) = l.map.remove(&k) {
            l.bytes -= e.bytes;
        }
    }
}

/// Forget a document's lists (it was closed).
pub(crate) fn forget_lists(doc: u64) {
    let mut freed = 0usize;
    {
        let mut l = lists().lock().unwrap();
        let keys: Vec<ListKey> = l.map.keys().filter(|k| k.doc == doc).copied().collect();
        for k in keys {
            if let Some(e) = l.map.remove(&k) {
                l.bytes -= e.bytes;
                freed = freed.saturating_add(e.bytes);
            }
        }
    }
    if freed >= RELEASE_ON_CLOSE_BYTES {
        crate::text_index::release_memory();
    }
}

/// Forget the lists of `pages` of `doc` with glyphs as outlines (`vector`, a GPU scene's) or
/// as bitmaps (CPU tiles').
pub(crate) fn forget_page_lists(doc: u64, pages: std::ops::Range<usize>, vector: bool) {
    let mut l = lists().lock().unwrap();
    let keys: Vec<ListKey> = l.map.keys().filter(|k| k.doc == doc && k.vector == vector && pages.contains(&k.page)).copied().collect();
    for k in keys {
        if let Some(e) = l.map.remove(&k) {
            l.bytes -= e.bytes;
        }
    }
}

fn display_list(b: &HayroBackend, req: &RenderRequest, settings: &hayro_interpret::InterpreterSettings) -> Source {
    list_source(b, req, settings, false)
}

/// A page's list for another rasteriser (`crate::display`), from the same cache. Exact
/// scale only: the caller decides what to draw meanwhile.
pub(crate) fn page_list(b: &HayroBackend, page: usize, scale: f32, opts: crate::display::ListOptions, layers: Arc<hayro_interpret::OcgVisibility>) -> Option<Arc<DisplayList>> {
    let mut settings = b.settings.clone();
    settings.ocg_visibility = Some(layers);
    if !opts.annotations {
        settings.render_content.remove(hayro_interpret::RenderContent::ANNOTATIONS);
    }
    if !opts.no_zoom {
        settings.render_content.remove(hayro_interpret::RenderContent::NO_ZOOM);
    }
    let mut req = RenderRequest::page(page, scale);
    req.theme = opts.theme;
    req.annotations = opts.annotations;
    req.no_zoom = opts.no_zoom;
    req.provisional_ok = false;
    match list_source(b, &req, &settings, opts.vector_glyphs) {
        Source::Exact(l) => Some(l),
        _ => None,
    }
}

/// The list recorded at the largest scale below `scale` that draws the page at `scale` exactly
/// (`DisplayList::serves`), marked used.
fn serving(l: &mut Lists, key: ListKey, scale: f64) -> Option<(f64, Arc<DisplayList>)> {
    let (k, from, list) = l
        .map
        .iter()
        .filter(|(k, _)| **k == ListKey { scale: k.scale, ..key })
        .filter_map(|(k, e)| Some((*k, f64::from_bits(k.scale), e.cell.get()?.clone()?)))
        .filter(|(_, from, list)| list.serves(*from, scale))
        .max_by(|a, b| a.1.total_cmp(&b.1))?;
    l.tick += 1;
    let tick = l.tick;
    if let Some(e) = l.map.get_mut(&k) {
        e.tick = tick;
    }
    Some((from, list))
}

fn list_source(b: &HayroBackend, req: &RenderRequest, settings: &hayro_interpret::InterpreterSettings, vector: bool) -> Source {
    if LIST_BUDGET.load(Ordering::Relaxed) == 0 {
        return Source::None { heavy: false };
    }
    let _tag = crate::memtag::scope(crate::memtag::Tag::Record);
    let layers = settings.ocg_visibility.as_ref().map_or(0, |v| v.fingerprint());
    let key = ListKey { theme: req.theme, doc: b.id, page: req.page, scale: req.scale_f64().to_bits(), annotations: req.annotations, no_zoom: req.no_zoom, vector, layers };
    let cell = {
        let mut l = lists().lock().unwrap();
        // Zoomed in on a page whose list doesn't depend on its scale: that list, no new one.
        if !vector
            && !l.map.get(&key).is_some_and(|e| e.cell.get().is_some())
            && let Some((from, list)) = serving(&mut l, key, req.scale_f64())
        {
            if l.map.get(&key).is_some_and(|e| Arc::strong_count(&e.cell) == 1) {
                l.map.remove(&key);
            }
            return Source::Scaled(list, from);
        }
        l.tick += 1;
        let tick = l.tick;
        let e = l.map.entry(key).or_insert_with(|| ListEntry { cell: Arc::new(OnceLock::new()), tick, bytes: 0, heavy: false });
        e.tick = tick;
        let cell = e.cell.clone();
        if cell.get().is_none() && req.provisional_ok {
            // Not recorded at this scale yet: draw from the nearest recorded scale meanwhile
            // (the caller asks again for the exact tile, which records).
            let nearest = l
                .map
                .iter()
                .filter(|(k, _)| k.scale != key.scale && **k == ListKey { scale: k.scale, ..key })
                .filter_map(|(k, e)| e.cell.get().and_then(|v| v.clone()).map(|list| (f64::from_bits(k.scale), list)))
                .min_by(|a, b| (a.0 / req.scale_f64()).ln().abs().total_cmp(&(b.0 / req.scale_f64()).ln().abs()));
            if let Some((scale, list)) = nearest {
                return Source::Nearest(list, scale);
            }
        }
        cell
    };
    let (mut built, mut heavy) = (false, false);
    // One worker records; others asking for the same page and scale wait for it.
    let list = cell
        .get_or_init(|| {
            built = true;
            crate::memtag::watch();
            let (l, too_big) = record(b, req, settings, vector);
            heavy = too_big;
            // Before the cell is set: the workers waiting on it read this as soon as they wake.
            if too_big && let Some(e) = lists().lock().unwrap().map.get_mut(&key) {
                e.heavy = true;
            }
            heavy_note("record", b, req);
            l.map(Arc::new)
        })
        .clone();
    if built {
        let bytes = list.as_ref().map_or(0, |l| l.bytes);
        let mut l = lists().lock().unwrap();
        let budget = LIST_BUDGET.load(Ordering::Relaxed);
        if l.map.get(&key).is_some_and(|e| Arc::ptr_eq(&e.cell, &cell)) {
            if bytes > budget {
                l.map.remove(&key);
            } else if let Some(e) = l.map.get_mut(&key) {
                e.bytes = bytes;
                l.bytes += bytes;
            }
        }
        evict_locked(&mut l, (bytes <= budget).then_some(key), budget);
    } else if list.is_none() {
        heavy = lists().lock().unwrap().map.get(&key).is_some_and(|e| e.heavy);
    }
    match list {
        Some(l) => Source::Exact(l),
        None => Source::None { heavy },
    }
}

fn page_transform(page: &hayro_interpret::hayro_syntax::page::Page<'_>, scale: f64) -> Affine {
    Affine::scale(scale) * page.initial_transform(true).to_kurbo()
}

/// The page's list at `req.scale`, or none; and whether it was given up for being too big (its
/// size or drawing budget) rather than for a feature lists don't have.
fn record(b: &HayroBackend, req: &RenderRequest, settings: &hayro_interpret::InterpreterSettings, vector: bool) -> (Option<DisplayList>, bool) {
    let Ok(size) = crate::backend::Backend::page_size(b, req.page) else { return (None, false) };
    let (w, h) = req.page_pixels(size);
    if !RenderRequest::fits(w, h) {
        return (None, false);
    }
    if b.pdf.pages().get(req.page).is_none() {
        return (None, false);
    }
    let max_bytes = LIST_MAX_BYTES.min(LIST_BUDGET.load(Ordering::Relaxed));
    if max_bytes == 0 {
        return (None, false);
    }
    let mut rec = Recorder::new(w as u16, h as u16, max_bytes);
    let guard = Guard::new(None, DRAW_BUDGET, MAX_CALLS);
    let done = guarded(b, || {
        with_cache(b, |pdf, cache| {
            let Some(page) = page(pdf, cache, req.page) else { return };
            let render_settings = RenderSettings { theme: req.theme, glyph_caching: !vector, ..RenderSettings::default() };
            // Catch `AbortRecord` inside `with_cache` so giving up a recording keeps the
            // thread's already-decoded page stream warm for the immediate direct render.
            let res = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
                render_into(&page, cache, settings, &render_settings, &mut rec, page_transform(&page, req.scale_f64()), guard.clone(), SequentialMode::Auto);
            }));
            if let Err(payload) = res
                && !payload.is::<super::render::record::AbortRecord>()
            {
                std::panic::resume_unwind(payload);
            }
        })
    });
    let too_big = !done || rec.truncated;
    if !done {
        return (None, too_big);
    }
    (rec.finish(), too_big)
}

/// Tiles of heavy pages (`ListEntry::heavy`) drawing at once. Each interprets the whole page, as
/// costly as the recording that was given up (the USGS map at 9x: over 1 GB each); eight workers
/// at once took the zoomed map to 10-14 GB.
const HEAVY_AT_ONCE: usize = 2;
static HEAVY: (Mutex<usize>, std::sync::Condvar) = (Mutex::new(0), std::sync::Condvar::new());

struct HeavySlot;

impl Drop for HeavySlot {
    fn drop(&mut self) {
        *HEAVY.0.lock().unwrap() -= 1;
        HEAVY.1.notify_one();
    }
}

/// A slot for a heavy tile, or `None` once `cancel` fires while it waits.
fn heavy_slot(cancel: &CancelToken) -> Option<HeavySlot> {
    let mut n = HEAVY.0.lock().unwrap();
    while *n >= HEAVY_AT_ONCE {
        if cancel.is_cancelled() {
            return None;
        }
        n = HEAVY.1.wait_timeout(n, std::time::Duration::from_millis(20)).unwrap().0;
    }
    *n += 1;
    Some(HeavySlot)
}

/// With the counting allocator: a record or render that took over 50 MB, and where.
fn heavy_note(what: &str, b: &HayroBackend, req: &RenderRequest) {
    let high = crate::memtag::watched_high();
    if crate::memtag::installed() && high > 50 << 20 {
        eprintln!("heavy: {what} doc {} page {} at {:.2}: {:.0} MB net", b.id, req.page + 1, req.scale_f64(), high as f64 / 1048576.0);
    }
}

// ---- Rendering ----

fn raster_settings(threads: u16) -> vello_cpu::RenderSettings {
    vello_cpu::RenderSettings { num_threads: threads, ..vello_cpu::RenderSettings::default() }
}

/// Paths (in pixels) filled in one colour over a background by the rasteriser the CPU tiles use,
/// so shapes drawn beside a page (a line being edited) look as the page's own would: `w` x `h`
/// RGBA8 pixels.
pub fn fill_paths(paths: &[kurbo::BezPath], color: [u8; 4], background: [u8; 4], w: u16, h: u16) -> Vec<u8> {
    let mut ctx = RenderContext::new_with(w, h, raster_settings(0));
    let [r, g, b, a] = color;
    ctx.set_paint(AlphaColor::from_rgba8(r, g, b, a));
    for p in paths {
        ctx.fill_path(p);
    }
    finish(ctx, w, h, background, None)
}

/// [`fill_paths`] with each path in its own colour (a paragraph's words in theirs), in order.
pub fn fill_paths_each(paths: &[(kurbo::BezPath, [u8; 4])], background: [u8; 4], w: u16, h: u16) -> Vec<u8> {
    let mut ctx = RenderContext::new_with(w, h, raster_settings(0));
    for (p, [r, g, b, a]) in paths {
        ctx.set_paint(AlphaColor::from_rgba8(*r, *g, *b, *a));
        ctx.fill_path(p);
    }
    finish(ctx, w, h, background, None)
}

/// The caller's pixels a render draws straight into (`Document::render_into`): premultiplied
/// RGBA8, rows `.1` pixels apart, holding at least the region's rows.
pub(crate) type Dest<'a> = Option<(&'a mut [u8], u32)>;

// A single spare buffer on the browser thread. Most text pages alternate solid
// paper and content tiles. Vello clears every pixel, including untouched paper,
// so the next full tile can skip both allocation and zero-fill.
#[cfg(target_arch = "wasm32")]
thread_local! {
    static SPARE: std::cell::Cell<Vec<u8>> = const { std::cell::Cell::new(Vec::new()) };
}

#[cfg(target_arch = "wasm32")]
pub(crate) fn recycle(data: Vec<u8>) {
    let bytes = (crate::TILE * crate::TILE * 4) as usize;
    if data.len() == bytes && data.capacity() == bytes {
        SPARE.set(data);
    }
}

// A single reusable multi-threaded `RenderContext` per rendering thread so
// sequential page flips reuse the worker pool and scratch buffers instead of
// spawning and tearing down OS threads on every page. Always reset (dropping
// `encoded_paints`, bucketed `Arc` masks, and any `Arc<Pixmap>`s) before
// returning to the slot. Dropped immediately by `trim_thread_caches()`, and
// for every idle thread by `trim_caches(true)` (a thread busy inside a render
// drops its own on its next eligible render or exit).
#[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
const SPARE_CTX_MAX_PIXELS: usize = 4096 * 4096;

#[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
type SpareSlot = Mutex<Option<(u16, u64, RenderContext)>>;

#[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
fn spare_contexts() -> &'static Mutex<Vec<Weak<SpareSlot>>> {
    static ALL: Mutex<Vec<Weak<SpareSlot>>> = Mutex::new(Vec::new());
    &ALL
}

#[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
thread_local! {
    static SPARE_CTX: Arc<SpareSlot> = {
        let slot = Arc::new(Mutex::new(None));
        let mut all = spare_contexts().lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|s| s.strong_count() > 0);
        all.push(Arc::downgrade(&slot));
        slot
    };
}

#[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
fn trim_all_spare_contexts() {
    let slots: Vec<Arc<SpareSlot>> = spare_contexts()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .iter()
        .filter_map(Weak::upgrade)
        .collect();
    for slot in slots {
        if let Ok(mut guard) = slot.try_lock() {
            drop(guard.take());
        }
    }
}

fn take_render_context(w: u16, h: u16, threads: u16) -> RenderContext {
    #[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
    if threads > 0 && usize::from(w) * usize::from(h) <= SPARE_CTX_MAX_PIXELS {
        let trims = TRIMS.load(Ordering::Relaxed);
        let taken = SPARE_CTX.with(|c| c.lock().unwrap_or_else(|e| e.into_inner()).take());
        if let Some((t, seen_trims, mut ctx)) = taken
            && t == threads
            && seen_trims == trims
        {
            ctx.reset_and_resize(w, h);
            return ctx;
        }
    }
    RenderContext::new_with(w, h, raster_settings(threads))
}

fn put_render_context(mut ctx: RenderContext, w: u16, h: u16, threads: u16) {
    #[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
    if threads > 0 && usize::from(w) * usize::from(h) <= SPARE_CTX_MAX_PIXELS {
        ctx.reset();
        let entry = Some((threads, TRIMS.load(Ordering::Relaxed), ctx));
        SPARE_CTX.with(|c| *c.lock().unwrap_or_else(|e| e.into_inner()) = entry);
        return;
    }
    let _ = (&mut ctx, w, h, threads);
}

/// Minimum output bitmap size (bytes) to allocate and pre-fill on a background
/// thread while the page is being interpreted (e.g. high-DPI zooms, ~32-64 MB).
/// Overlapping page faults and background clearing with interpretation also
/// avoids heavy kernel VM-object lock contention when 8 rasterizer workers
/// fault a fresh anonymous mapping simultaneously.
#[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
const PREFILL_MIN_BYTES: usize = 8 * 1024 * 1024;

#[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
struct Prefill {
    handle: std::thread::JoinHandle<Option<Vec<u8>>>,
}

#[cfg(not(all(feature = "threads", not(target_arch = "wasm32"))))]
struct Prefill;


#[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
fn fill_rgba_cancellable(buf: &mut [u8], paper: [u8; 4], cancel: &CancelToken) -> bool {
    const CHUNK: usize = 4 * 1024 * 1024;
    let uniform = paper[0] == paper[1] && paper[1] == paper[2] && paper[2] == paper[3];
    for part in buf.chunks_mut(CHUNK) {
        if cancel.is_cancelled() {
            return false;
        }
        if uniform {
            part.fill(paper[0]);
        } else {
            for px in part.as_chunks_mut::<4>().0 {
                *px = paper;
            }
        }
    }
    true
}

fn start_prefill(w: u16, h: u16, paper: [u8; 4], threads: u16, has_dest: bool, cancel: &CancelToken) -> Option<Prefill> {
    #[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
    {
        if has_dest || threads < 2 || paper[3] != 255 {
            return None;
        }
        let len = usize::from(w).checked_mul(usize::from(h))?.checked_mul(4)?;
        if len < PREFILL_MIN_BYTES {
            return None;
        }
        let cancel = cancel.clone();
        let workers = if len >= 24 * 1024 * 1024 && threads >= 4 { 2usize } else { 1usize };
        let handle = std::thread::Builder::new()
            .name("reader-prefill".into())
            .spawn(move || {
                if cancel.is_cancelled() {
                    return None;
                }
                let mut data = {
                    let _tag = crate::memtag::scope(crate::memtag::Tag::Pixels);
                    vec![0u8; len]
                };
                let ok = if workers == 1 {
                    fill_rgba_cancellable(&mut data, paper, &cancel)
                } else {
                    let mid = (len / 2) & !3;
                    let (left, right) = data.split_at_mut(mid);
                    std::thread::scope(|s| {
                        let c2 = &cancel;
                        let h = s.spawn(move || fill_rgba_cancellable(right, paper, c2));
                        let ok_l = fill_rgba_cancellable(left, paper, &cancel);
                        let ok_r = h.join().unwrap_or(false);
                        ok_l && ok_r
                    })
                };
                ok.then_some(data)
            })
            .ok()?;
        Some(Prefill { handle })
    }
    #[cfg(not(all(feature = "threads", not(target_arch = "wasm32"))))]
    {
        let _ = (w, h, paper, threads, has_dest, cancel);
        None
    }
}

impl Prefill {
    fn take(self) -> Option<Vec<u8>> {
        #[cfg(all(feature = "threads", not(target_arch = "wasm32")))]
        {
            self.handle.join().ok().flatten()
        }
        #[cfg(not(all(feature = "threads", not(target_arch = "wasm32"))))]
        {
            None
        }
    }
}

/// Rasterise `ctx` over `background`: into the caller's pixels (`dest`; nothing is returned), or
/// a new bitmap's, straight alpha.
fn finish(ctx: RenderContext, w: u16, h: u16, background: [u8; 4], dest: Dest<'_>) -> Vec<u8> {
    finish_with(ctx, w, h, background, dest, None, 0)
}

fn finish_with(
    mut ctx: RenderContext,
    w: u16,
    h: u16,
    background: [u8; 4],
    dest: Dest<'_>,
    prefill: Option<Prefill>,
    reuse_threads: u16,
) -> Vec<u8> {
    ctx.flush();
    let [r, g, b, a] = background;
    let mut settings = RasterizerSettings { target_init: TargetInit::Clear(AlphaColor::from_rgba8(r, g, b, a)), ..Default::default() };
    if let Some((px, stride)) = dest {
        if let Some(p) = prefill {
            let _ = p.take();
        }
        // Checked by `render`: a stride of at least `w` and room for `h` such rows. The columns
        // past `w` are padding vello clears with the background.
        let n = stride as usize * h as usize * 4;
        if let Some(target) = PixmapMut::new(stride as u16, h, &mut px[..n]) {
            ctx.render_with(target, &mut Resources::default(), settings);
        }
        if reuse_threads > 0 {
            put_render_context(ctx, w, h, reuse_threads);
        }
        return Vec::new();
    }
    #[cfg(target_arch = "wasm32")]
    if a == 255 && w as u32 == crate::TILE && h as u32 == crate::TILE {
        let mut data = SPARE.take();
        if let Some(target) = PixmapMut::new(w, h, &mut data) {
            ctx.render_with(target, &mut Resources::default(), settings);
            return data;
        }
    }
    let len = usize::from(w)
        .checked_mul(usize::from(h))
        .and_then(|n| n.checked_mul(4))
        .expect("pixmap byte size overflow");
    let mut data = match prefill.and_then(Prefill::take) {
        Some(buf) if buf.len() == len => {
            settings.target_precleared = true;
            buf
        }
        _ => {
            // `vec![0u8; n]` uses `alloc_zeroed` (calloc), so large pages stay
            // backed by OS zero pages until rasterizer workers write them in
            // parallel instead of faulting the whole buffer on the calling thread.
            let _tag = crate::memtag::scope(crate::memtag::Tag::Pixels);
            vec![0u8; len]
        }
    };
    if let Some(target) = PixmapMut::new(w, h, &mut data) {
        ctx.render_with(target, &mut Resources::default(), settings);
    }
    if reuse_threads > 0 {
        put_render_context(ctx, w, h, reuse_threads);
    }
    // Over an opaque background premultiplied equals straight alpha; otherwise unpremultiply.
    if a < 255 {
        for px in data.as_chunks_mut::<4>().0 {
            let a = px[3] as u32;
            if a > 0 && a < 255 {
                for c in &mut px[..3] {
                    *c = ((*c as u32 * 255 + a / 2) / a).min(255) as u8;
                }
            }
        }
    }
    data
}

pub(crate) fn render(b: &HayroBackend, req: &RenderRequest, cancel: &CancelToken, mut dest: Dest<'_>, layer_override: Option<Arc<hayro_interpret::OcgVisibility>>) -> Result<Bitmap> {
    let visibility = layer_override.unwrap_or_else(|| b.current_visibility());
    let mut bitmap = render_once(b, req, cancel, dest.as_mut().map(|(px, stride)| (&mut **px, *stride)), visibility.clone(), None)?;
    if !bitmap.truncated || (bitmap.width <= crate::TILE && bitmap.height <= crate::TILE) {
        return Ok(bitmap);
    }

    // A full page or print band can exhaust a scene on coverage or masks
    // that fit easily in the viewer's tiles. Drop that scene first, then
    // replace its pixels one tile at a time. Never subdivide a failed tile:
    // content that exhausts even one tile stops the retry immediately.
    let region = req.resolved_region(crate::backend::Backend::page_size(b, req.page)?);
    let _slot = heavy_slot(cancel).ok_or_else(Error::cancelled)?;
    let retry = Guard::new(Some(cancel.clone()), DRAW_BUDGET, MAX_CALLS);
    let mut scratch = Vec::new();
    for y in (0..region.h).step_by(crate::TILE as usize) {
        for x in (0..region.w).step_by(crate::TILE as usize) {
            let w = (region.w - x).min(crate::TILE);
            let h = (region.h - y).min(crate::TILE);
            let tile = crate::PixelRect::new(region.x + x, region.y + y, w, h);
            // No new worker pool or page recording per tile.
            let part = RenderRequest { region: Some(tile), display_list: false, threads: 0, ..req.clone() };
            // Caller-owned pixels are premultiplied, Bitmap::data is straight.
            let target = dest.as_ref().map(|_| {
                scratch.resize((w * h * 4) as usize, 0);
                (scratch.as_mut_slice(), w)
            });
            retry.next_tile();
            let drawn = render_once(b, &part, cancel, target, visibility.clone(), Some(&retry))?;
            if drawn.truncated {
                return Ok(bitmap);
            }
            let (src, dst, stride) = match &mut dest {
                Some((px, stride)) => (&scratch, &mut **px, *stride),
                None => (&drawn.data, bitmap.data.as_mut_slice(), region.w),
            };
            for (i, row) in src.chunks_exact(w as usize * 4).enumerate() {
                let at = ((y as usize + i) * stride as usize + x as usize) * 4;
                dst[at..at + row.len()].copy_from_slice(row);
            }
        }
    }
    bitmap.truncated = false;
    Ok(bitmap)
}

fn render_once(b: &HayroBackend, req: &RenderRequest, cancel: &CancelToken, mut dest: Dest<'_>, visibility: Arc<hayro_interpret::OcgVisibility>, retry: Option<&Guard>) -> Result<Bitmap> {
    if cancel.is_cancelled() {
        return Err(Error::cancelled());
    }
    let size = crate::backend::Backend::page_size(b, req.page)?;
    let region = req.resolved_region(size);
    let paper = if req.background == [255; 4] { req.theme.paper() } else { req.background };
    if region.w == 0 || region.h == 0 || !RenderRequest::fits(region.w, region.h) {
        return Err(Error::new(ErrorKind::InvalidArgument, format!("region {}x{} is empty or too large; lower the scale", region.w, region.h)));
    }
    if let Some((px, stride)) = &dest
        && (*stride < region.w || *stride > u16::MAX as u32 || px.len() < *stride as usize * region.h as usize * 4)
    {
        return Err(Error::new(ErrorKind::InvalidArgument, format!("{} bytes at a stride of {stride} pixels can't hold {}x{}", px.len(), region.w, region.h)));
    }
    let layer_key = visibility.fingerprint();
    let mut settings = b.settings.clone();
    settings.ocg_visibility = Some(visibility);
    if !req.annotations {
        settings.render_content.remove(hayro_interpret::RenderContent::ANNOTATIONS);
    }
    if !req.no_zoom {
        settings.render_content.remove(hayro_interpret::RenderContent::NO_ZOOM);
    }
    settings.hidden_annotations.extend(&req.hidden_annots);
    let (w, h) = (region.w as u16, region.h as u16);
    let (fw, fh) = req.page_pixels(size);
    // Callers fitting a full page via `floor(size * scale)` or `round` can be 1 px short of
    // `page_pixels` (which uses `ceil`); treat that as a whole-page render so it does not
    // record a throwaway display list.
    let whole = region.x == 0
        && region.y == 0
        && region.w.saturating_add(1) >= fw
        && region.h.saturating_add(1) >= fh;
    let page_to_pixel = Transform::scale(req.scale_f64() as f32).then(&Transform::translate(-(region.x as f32), -(region.y as f32)));
    let mut heavy_tile = false;

    // A tile: replay the page's display list, built once per page and scale (or from a smaller
    // scale's that draws this one exactly; or, while one records, the nearest scale's as a sharp
    // placeholder). A whole page uses a list only if one is there already.
    let reuse = whole && req.display_list && {
        let mut l = lists().lock().unwrap();
        let key = ListKey { theme: req.theme, doc: b.id, page: req.page, scale: req.scale_f64().to_bits(), annotations: req.annotations, no_zoom: req.no_zoom, vector: false, layers: layer_key };
        l.map.get(&key).is_some_and(|e| e.cell.get().is_some_and(Option::is_some)) || serving(&mut l, key, req.scale_f64()).is_some()
    };
    if (!whole || reuse) && req.display_list && req.hidden_annots.is_empty() {
        let (list, ratio, provisional) = match display_list(b, req, &settings) {
            Source::Exact(l) => (Some(l), None, false),
            Source::Scaled(l, s) => (Some(l), Some(req.scale_f64() / s), false),
            Source::Nearest(l, s) => (Some(l), Some(req.scale_f64() / s), true),
            Source::None { heavy } => {
                heavy_tile = heavy;
                (None, None, false)
            }
        };
        if let Some(list) = list {
            if cancel.is_cancelled() {
                return Err(Error::cancelled());
            }
            let mut ctx = RenderContext::new_with(w, h, raster_settings(req.threads));
            let tile = Rect::new(region.x as f64, region.y as f64, (region.x + region.w) as f64, (region.y + region.h) as f64);
            list.replay_scaled(&mut ctx as &mut dyn Canvas, b.id, tile, ratio.unwrap_or(1.0));
            // Rasterising is the rest of the work: not for a tile no longer wanted.
            if cancel.is_cancelled() {
                return Err(Error::cancelled());
            }
            let mut data = finish(ctx, w, h, paper, dest.take());
            super::pdf3d::composite_posters(b, req, region, &mut data, page_to_pixel, cancel)?;
            return Ok(Bitmap { width: region.w, height: region.h, data, page_to_pixel, truncated: false, provisional });
        }
    }

    // A whole page (or a page that can't be recorded): interpret and draw directly.
    if b.pdf.pages().get(req.page).is_none() {
        return Err(Error::page(req.page, b.pdf.pages().len()));
    }
    crate::memtag::watch();
    // A tile of a page too big to record costs as much as recording it: a few at once.
    let _slot = if heavy_tile {
        match heavy_slot(cancel) {
            Some(s) => Some(s),
            None => return Err(Error::cancelled()),
        }
    } else {
        None
    };
    let guard = retry.cloned().unwrap_or_else(|| Guard::new(Some(cancel.clone()), DRAW_BUDGET, MAX_CALLS));
    let render_settings = RenderSettings { theme: req.theme, paper, seq_threads: req.threads, ..RenderSettings::default() };
    // Large file-backed pages usually stream through the sequential pass, which runs its
    // own workers. Try it on a single-threaded context first so vello's thread pool is never
    // spawned for a page it draws; only a page it declines builds the threaded context.
    let sequential_first = req.threads > 0
        && b.pdf.pages().get(req.page).is_some_and(|p| can_stream(p, w, h, DRAW_BUDGET, &settings, &render_settings));
    let mut ctx_threads = if sequential_first { 0 } else { req.threads };
    let mut ctx = take_render_context(w, h, ctx_threads);
    let mut sequential_outcome = None;
    if sequential_first {
        {
            let mut tracked = Tracked::new(&mut ctx);
            let finished = guarded(b, || {
                with_cache(b, |pdf, cache| {
                    let Some(page) = page(pdf, cache, req.page) else { return };
                    let transform = Affine::translate((-(region.x as f64), -(region.y as f64))) * page_transform(&page, req.scale_f64());
                    sequential_outcome = Some(render_into(&page, cache, &settings, &render_settings, &mut tracked, transform, guard.clone(), SequentialMode::Only));
                });
            });
            if !finished {
                tracked.close_all();
            }
        }
        if sequential_outcome == Some(false) {
            // Sequential declined the page and left no drawing behind: drop the
            // single-threaded context and render it normally with worker threads.
            ctx_threads = req.threads;
            ctx = take_render_context(w, h, ctx_threads);
        }
    }
    let normal = !sequential_first || sequential_outcome == Some(false);
    let prefill = if normal { start_prefill(w, h, paper, req.threads, dest.is_some(), cancel) } else { None };
    if normal {
        let mode = if req.threads > 0 { SequentialMode::Skip } else { SequentialMode::Auto };
        let mut tracked = Tracked::new(&mut ctx);
        let color_workers = if cfg!(feature = "threads") { usize::from(req.threads.max(1)) } else { 1 };
        let finished = guarded(b, || {
            hayro_interpret::hayro_syntax::with_decode_workers(color_workers, || {
                hayro_interpret::color::with_color_workers(color_workers, || {
                    with_cache(b, |pdf, cache| {
                        let Some(page) = page(pdf, cache, req.page) else { return };
                        let transform = Affine::translate((-(region.x as f64), -(region.y as f64))) * page_transform(&page, req.scale_f64());
                        render_into(&page, cache, &settings, &render_settings, &mut tracked, transform, guard.clone(), mode);
                    })
                })
            })
        });
        if !finished {
            tracked.close_all();
        }
    }
    heavy_note("render", b, req);
    // Also a cancel that came after the last drawing call: rasterising can take longer than
    // interpreting did.
    if guard.cancelled.get() || cancel.is_cancelled() {
        if let Some(p) = prefill {
            let _ = p.take();
        }
        return Err(Error::cancelled());
    }
    // Drop the context after an unusually heavy page so its internal recorder
    // and bucketer capacities do not stay pinned in the thread-local slot.
    let reuse_threads = if guard.exceeded.get() || guard.calls.get() > 50_000 || guard.used().0 > 500_000 { 0 } else { ctx_threads };
    let mut data = finish_with(ctx, w, h, paper, dest.take(), prefill, reuse_threads);
    if cancel.is_cancelled() {
        return Err(Error::cancelled());
    }
    super::pdf3d::composite_posters(b, req, region, &mut data, page_to_pixel, cancel)?;
    Ok(Bitmap { width: region.w, height: region.h, data, page_to_pixel, truncated: guard.exceeded.get(), provisional: false })
}
// ---- Exact coverage of dense fills ----

/// Subscanlines per pixel row where [`ExactFill`] samples a union, each with exact horizontal
/// coverage. Only pixels with overlapping parts take it (elsewhere coverage is analytic).
/// Sixteen subscanlines balance vertical quadrature accuracy on near-horizontal overlapping
/// edges against sweep cost (exact union MAE drops from ~0.99 at 2 to ~0.37 at 16, vs ~0.29 at 32
/// for half the runtime of 32), while keeping `u16::MAX * 16 < 2^31`.
const SUBSCANLINES: u32 = 16;
/// Fraction bits of the crossing positions [`ExactFill`] sorts (1/1024 px).
const CROSSING_FRACTION: u32 = 10;

/// Bit 31 of [`Edge::end`]: its winding, set going up. The low 31 bits hold the end subscanline
/// (at most `u16::MAX * SUBSCANLINES`).
const EDGE_UP: u32 = 1 << 31;

/// An edge as the subscanlines it crosses, from `first` to before `end` (its low 31 bits): at `x`
/// on the first, `step` further on each next; the top bit of `end` its winding (1 up, 0 down).
#[derive(Clone, Copy)]
struct Edge {
    x: f64,
    step: f64,
    first: u32,
    end: u32,
}

const _: () = assert!(size_of::<Edge>() == 24);

impl Edge {
    const ZERO: Self = Self { x: 0.0, step: 0.0, first: 0, end: 0 };

    /// The subscanline the edge ends before, without its winding bit.
    fn end_line(self) -> u32 {
        self.end & !EDGE_UP
    }
}

/// Ceiling of a non-negative `f32` as an integer, without a library call where the target has no
/// rounding instruction (x86-64's baseline).
#[inline]
fn ceil_usize(v: f32) -> usize {
    let i = v as usize;
    i + usize::from(v > i as f32)
}

/// An edge inside the target from `y0` down to `y1` for analytic coverage, at `x0` on top, `dxdy`
/// across a unit down; `dir` its winding.
#[derive(Clone, Copy)]
struct Segment {
    x0: f32,
    y0: f32,
    y1: f32,
    dxdy: f32,
    dir: f32,
}

impl Segment {
    const ZERO: Self = Self { x0: 0.0, y0: 0.0, y1: 0.0, dxdy: 0.0, dir: 0.0 };
}

/// The pieces of the edge from `(tx, ty)` down to `(bx, by)` inside a `width` x `height` target, for
/// analytic coverage: what's left of it counts as on its left side, what's right of it is dropped
/// (it covers nothing in it). Clipped in double precision, so a line far off the page leaves
/// coordinates single precision holds.
fn clip_segment((tx, ty, bx, by): (f64, f64, f64, f64), dir: f32, width: f64, height: f64, mut emit: impl FnMut(Segment)) {
    let dxdy = (bx - tx) / (by - ty);
    let x = |y: f64| tx + (y - ty) * dxdy;
    let (y0, y1) = (ty.max(0.0), by.min(height));
    if y1 <= y0 {
        return;
    }
    let mut cuts = [y0, y0, y0, y1];
    for (i, side) in [0.0, width].into_iter().enumerate() {
        let y = ty + (side - tx) / dxdy;
        if dxdy != 0.0 && y > y0 && y < y1 {
            cuts[i + 1] = y;
        }
    }
    cuts[1..3].sort_by(f64::total_cmp);
    for p in cuts.windows(2) {
        let (ya, yb) = (p[0], p[1]);
        if yb <= ya {
            continue;
        }
        let mid = x(0.5 * (ya + yb));
        if mid > width {
            continue;
        }
        let (xa, xb) = if mid < 0.0 { (0.0, 0.0) } else { (x(ya).clamp(0.0, width), x(yb).clamp(0.0, width)) };
        let (ya, yb) = (ya as f32, yb as f32);
        if yb > ya {
            emit(Segment { x0: xa as f32, y0: ya, y1: yb, dxdy: ((xb - xa) / f64::from(yb - ya)) as f32, dir });
        }
    }
}

/// A fill whose coverage is the area where its winding number is nonzero (or odd) in each pixel.
/// Analytic accumulation, the rasteriser's way, adds the parts' signed areas in a pixel and
/// clamps the sum: exact while they don't overlap there, too dark (up to the number of parts)
/// where they do, and too light where parts winding opposite ways sit side by side. Here a sweep
/// along [`SUBSCANLINES`] subscanlines a row, with exact horizontal extent, finds those pixels and
/// gives them the union's coverage; the others keep the analytic one, so edges antialias as
/// finely as before. Because each subscanline measures exact horizontal union intervals,
/// overlapping subpaths are neither double-counted nor cancelled against adjacent opposite-wound
/// regions; [`SUBSCANLINES`] controls vertical quadrature error on near-horizontal overlaps.
pub(crate) struct ExactFill {
    /// Sorted by `first`; those starting on subscanline `k` are `starts[k]..starts[k + 1]`.
    edges: Vec<Edge>,
    starts: Vec<u32>,
    /// Sorted by first row; those starting in row `r` are `segment_rows[r]..segment_rows[r + 1]`.
    segments: Vec<Segment>,
    segment_rows: Vec<u32>,
    width: u16,
    even_odd: bool,
    /// Bits of a sort key: the crossing's fixed-point position, then its direction.
    bits: u32,
    /// Subscanline crossings in all, for sizing the work.
    pub(crate) crossings: u64,
}

/// A band of rows of an [`ExactFill`] with the peak active edges and carried segments it needs.
pub(crate) struct ExactBand {
    pub(crate) rows: std::ops::Range<usize>,
    pub(crate) max_active: usize,
    pub(crate) max_carry: usize,
}

/// An edge crossing subscanlines `first..end` (low 31 bits of `end`; top bit is winding, set
/// going up). Evaluated directly from `x0 + (k - first) * step` in `f64` so crossing positions
/// are identical regardless of how rows are partitioned across worker bands (no stepping drift).
struct Active {
    x0: f64,
    step: f64,
    first: u32,
    end: u32,
}

/// Buffers one worker thread reuses across every band it processes.
struct ExactScratch {
    active: Vec<Active>,
    carry: Vec<u32>,
    sorter: RadixSort,
    part: Vec<f32>,
    run: Vec<f32>,
    kinds: Vec<u128>,
    area: Vec<f32>,
    unions: Vec<u32>,
    cover: Vec<f32>,
}

impl ExactScratch {
    fn new(bits: u32, w: usize) -> Self {
        Self {
            active: Vec::new(),
            carry: Vec::new(),
            sorter: RadixSort::with_capacity(bits, 0),
            part: vec![0.0; w + 2],
            run: vec![0.0; w + 2],
            kinds: vec![0; w + 2],
            area: vec![0.0; w + 2],
            unions: vec![0; w + 1],
            cover: vec![0.0; w],
        }
    }

    /// Clear the per-band state and reserve room for the band's peaks without reallocating when
    /// an earlier band already grew the buffers enough.
    fn prepare(&mut self, max_active: usize, max_carry: usize) {
        self.active.clear();
        if self.active.capacity() < max_active {
            self.active.reserve_exact(max_active - self.active.len());
        }
        self.carry.clear();
        if self.carry.capacity() < max_carry {
            self.carry.reserve_exact(max_carry - self.carry.len());
        }
        self.sorter.reserve_exact(max_active);
    }
}

/// Hand each clipped segment and each crossing edge of `lines` to `segment` and `edge`, in line
/// order: [`ExactFill::new`] runs it twice, counting in the first pass and scattering in the second.
fn each_piece<const GEOMETRY: bool>(
    lines: &[vello_common::flatten::Line],
    width: f64,
    height: u16,
    last: u32,
    mut segment: impl FnMut(Segment),
    mut edge: impl FnMut(Edge),
) {
    let s = f64::from(SUBSCANLINES);
    let clip_height = f64::from(height);
    for l in lines {
        let (top, bottom, up) = if l.p0.y < l.p1.y { (l.p0, l.p1, EDGE_UP) } else { (l.p1, l.p0, 0) };
        let finite = top.x.is_finite() && top.y.is_finite() && bottom.x.is_finite() && bottom.y.is_finite();
        if !finite || top.y >= bottom.y || bottom.y <= 0.0 || top.y >= f32::from(height) {
            continue;
        }
        let (tx, ty, bx, by) = (f64::from(top.x), f64::from(top.y), f64::from(bottom.x), f64::from(bottom.y));
        let dir = if up == EDGE_UP { 1.0 } else { -1.0 };
        let inside = tx > 0.0 && tx < width && bx > 0.0 && bx < width && ty >= 0.0 && by <= clip_height;
        if !GEOMETRY && inside {
            // Strictly inside (0, width) and [0, height]: no x-clip cuts, so Pass 1 and Pass 2
            // always emit the same single segment and starting row (`ty as f32`); any f64
            // rounding cut near an endpoint collapses on the `f32` cast (`yb > ya`).
            let (ya, yb) = (ty as f32, by as f32);
            if yb > ya {
                segment(Segment { y0: ya, ..Segment::ZERO });
            }
        } else {
            clip_segment((tx, ty, bx, by), dir, width, clip_height, &mut segment);
        }
        // Subscanline k samples y = (k + 0.5) / SUBSCANLINES: those in [top, bottom).
        let first = (ty * s - 0.5).ceil().clamp(0.0, f64::from(last)) as u32;
        let end = (by * s - 0.5).ceil().clamp(0.0, f64::from(last)) as u32;
        if first >= end {
            continue;
        }
        let end = end | up;
        if GEOMETRY {
            let slope = (bx - tx) / (by - ty);
            edge(Edge { x: tx + ((f64::from(first) + 0.5) / s - ty) * slope, step: slope / s, first, end });
        } else {
            edge(Edge { first, end, ..Edge::ZERO });
        }
    }
}

impl ExactFill {
    /// Whether a fill of `lines` (device pixels) touching `bounds` has two or more edges a pixel
    /// there, as parts overlapping in many pixels need. With fewer, overlaps are few and the
    /// sweep isn't worth its time.
    pub(crate) fn overlaps_in_pixels(lines: &[vello_common::flatten::Line], bounds: Rect) -> bool {
        let length: f64 = lines.iter().map(|l| f64::from((l.p1.x - l.p0.x).abs() + (l.p1.y - l.p0.y).abs())).sum();
        let area = bounds.area();
        area > 0.0 && length >= 2.0 * area
    }

    /// The pixels `lines` touch inside a `width` x `height` target, whole pixels out.
    pub(crate) fn bounds(lines: &[vello_common::flatten::Line], width: u16, height: u16) -> Rect {
        let (mut x0, mut y0, mut x1, mut y1) = (f32::INFINITY, f32::INFINITY, f32::NEG_INFINITY, f32::NEG_INFINITY);
        for l in lines {
            x0 = x0.min(l.p0.x).min(l.p1.x);
            y0 = y0.min(l.p0.y).min(l.p1.y);
            x1 = x1.max(l.p0.x).max(l.p1.x);
            y1 = y1.max(l.p0.y).max(l.p1.y);
        }
        let r = Rect::new(f64::from(x0).floor(), f64::from(y0).floor(), f64::from(x1).ceil(), f64::from(y1).ceil());
        let r = r.intersect(Rect::new(0.0, 0.0, f64::from(width), f64::from(height)));
        if r.is_finite() { r } else { Rect::ZERO }
    }

    pub(crate) fn new(lines: &[vello_common::flatten::Line], even_odd: bool, width: u16, height: u16) -> Self {
        let last = u32::from(height) * SUBSCANLINES;
        let rows = usize::from(height);
        let mut starts = vec![0u32; last as usize + 1];
        let mut segment_rows = vec![0u32; rows + 1];
        let mut crossings = 0u64;
        // Pass 1: count edges per first subscanline and segments per starting row.
        each_piece::<false>(
            lines,
            f64::from(width),
            height,
            last,
            |g| {
                let r = (g.y0.max(0.0) as usize).min(rows.saturating_sub(1));
                segment_rows[r + 1] += 1;
            },
            |e| {
                starts[e.first as usize + 1] += 1;
                crossings += u64::from(e.end_line() - e.first);
            },
        );
        for k in 0..last as usize {
            starts[k + 1] += starts[k];
        }
        for r in 0..rows {
            segment_rows[r + 1] += segment_rows[r];
        }
        // Exact sizes, allocated once; pass 2 scatters in line order into each bucket.
        let mut edges = vec![Edge::ZERO; starts[last as usize] as usize];
        let mut segments = vec![Segment::ZERO; segment_rows[rows] as usize];
        let mut edge_at = starts.clone();
        let mut seg_at = segment_rows.clone();
        each_piece::<true>(
            lines,
            f64::from(width),
            height,
            last,
            |g| {
                let r = (g.y0.max(0.0) as usize).min(rows.saturating_sub(1));
                let at = seg_at[r] as usize;
                segments[at] = g;
                seg_at[r] += 1;
            },
            |e| {
                let at = edge_at[e.first as usize] as usize;
                edges[at] = e;
                edge_at[e.first as usize] += 1;
            },
        );
        let bits = 33 - ((u32::from(width) + 1) << CROSSING_FRACTION).leading_zeros();
        Self { edges, starts, segments, segment_rows, width, even_odd, bits, crossings }
    }

    /// Row bands splitting the fill into `n` bands of about equal work (crossings and segments),
    /// each with the peak active edges and carried segments it needs.
    pub(crate) fn bands(&self, n: usize) -> Vec<ExactBand> {
        let rows = self.segment_rows.len() - 1;
        if rows == 0 {
            return Vec::new();
        }
        let sub_rows = rows * SUBSCANLINES as usize;
        let mut work = vec![0i64; rows + 1];
        let mut sub_diff = vec![0i64; sub_rows + 1];
        for e in &self.edges {
            work[(e.first / SUBSCANLINES) as usize] += 1;
            work[(e.end_line().div_ceil(SUBSCANLINES) as usize).min(rows)] -= 1;
            sub_diff[e.first as usize] += 1;
            sub_diff[e.end_line() as usize] -= 1;
        }
        let mut carry_diff = vec![0i64; rows + 1];
        for g in &self.segments {
            let r0 = (g.y0.max(0.0) as usize).min(rows - 1);
            let y1_ceil = ceil_usize(g.y1.max(0.0)).min(rows);
            work[r0] += 1;
            work[y1_ceil] -= 1;
            let drop_row = y1_ceil.saturating_sub(1);
            if drop_row > r0 {
                carry_diff[r0] += 1;
                carry_diff[drop_row] -= 1;
            }
        }
        let mut sub_active = Vec::with_capacity(sub_rows);
        let mut active: i64 = 0;
        for &d in &sub_diff[..sub_rows] {
            active += d;
            sub_active.push(active.max(0) as usize);
        }
        let mut row_carry = Vec::with_capacity(rows);
        let mut carried = 0i64;
        for &d in &carry_diff[..rows] {
            carried += d;
            row_carry.push(carried.max(0) as usize);
        }
        // Active edges and segments a row, plus a little for the row itself.
        let mut active_work = 0i64;
        let per_row: Vec<u64> = work[..rows]
            .iter()
            .map(|d| {
                active_work += d;
                active_work.max(0) as u64 + 16
            })
            .collect();
        let total: u64 = per_row.iter().sum();
        let mut ranges = Vec::with_capacity(n);
        let (mut start, mut sum) = (0, 0);
        for (r, w) in per_row.iter().enumerate() {
            sum += w;
            if sum * n as u64 >= total * (ranges.len() as u64 + 1) && r + 1 < rows {
                ranges.push(start..r + 1);
                start = r + 1;
            }
        }
        ranges.push(start..rows);
        ranges
            .into_iter()
            .map(|range| {
                let sub = range.start * SUBSCANLINES as usize..range.end * SUBSCANLINES as usize;
                let max_active = sub_active[sub].iter().copied().max().unwrap_or(0);
                let init_carry = if range.start == 0 { 0 } else { row_carry[range.start - 1] };
                let max_carry = row_carry[range.start..range.end].iter().copied().fold(init_carry, usize::max);
                ExactBand { rows: range, max_active, max_carry }
            })
            .collect()
    }

    /// Coverage of the rows of `band`, reusing `scratch`, each handed to `row` (its index and a
    /// coverage a pixel, 0 to 1), until `cancel` fires.
    fn rows_with(&self, band: &ExactBand, scratch: &mut ExactScratch, cancel: Option<&CancelToken>, mut row: impl FnMut(usize, &[f32])) {
        let rows = band.rows.clone();
        if rows.is_empty() || self.width == 0 {
            return;
        }
        scratch.prepare(band.max_active, band.max_carry);
        let ExactScratch { active, carry, sorter, part, run, kinds, area, unions, cover } = scratch;
        let w = usize::from(self.width);
        let weight = 1.0 / SUBSCANLINES as f32;
        let scale = f64::from(1u32 << CROSSING_FRACTION);
        let right = f64::from(self.width);
        let top = rows.start as u32 * SUBSCANLINES;
        // Edges begun above the first row that cross it, moved down to it.
        let edge0 = self.starts[top as usize] as usize;
        for e in &self.edges[..edge0] {
            if e.end_line() > top {
                active.push(Active { x0: e.x, step: e.step, first: e.first, end: e.end });
            }
        }
        for (idx, g) in self.segments[..self.segment_rows[rows.start] as usize].iter().enumerate() {
            if g.y1 > rows.start as f32 {
                carry.push(idx as u32);
            }
        }
        // A row's union coverage: partial pixels in `part`, whole runs as steps in `run`. And as
        // steps too, the stretches over each pixel winding twice or more, positive and negative,
        // counted in 42-bit fields of one `kinds` (more than any row can have crossings).
        const FIELD: u32 = 42;
        let (high, pos, neg, field) = (1u128, 1u128 << FIELD, 1u128 << (2 * FIELD), (1u128 << FIELD) - 1);
        for r in rows {
            if cancel.is_some_and(|c| c.is_cancelled()) {
                return;
            }
            let (s0, s1) = (self.segment_rows[r] as usize, self.segment_rows[r + 1] as usize);
            let (k0, k1) = (r * SUBSCANLINES as usize, (r + 1) * SUBSCANLINES as usize);
            if carry.is_empty() && s0 == s1 && active.is_empty() && self.starts[k0] == self.starts[k1] {
                continue;
            }
            for k in r as u32 * SUBSCANLINES..(r as u32 + 1) * SUBSCANLINES {
                let new = &self.edges[self.starts[k as usize] as usize..self.starts[k as usize + 1] as usize];
                active.extend(new.iter().map(|e| Active { x0: e.x, step: e.step, first: e.first, end: e.end }));
                if active.is_empty() {
                    continue;
                }
                let keys = sorter.keys();
                active.retain(|e| {
                    let x = e.x0 + f64::from(k - e.first) * e.step;
                    keys.push(((x.clamp(0.0, right) * scale) as u32) << 1 | e.end >> 31);
                    e.end & !EDGE_UP > k + 1
                });
                // Each stretch between neighbouring crossings, and the last to the right edge (the
                // edges past it are culled), counts where its winding fills: without a branch on
                // that, as likely as not in a dense fill.
                let mask = if self.even_odd { 1 } else { -1 };
                let (mut winding, mut from) = (0i32, 0f32);
                let keys = sorter.sort();
                // One stretch past the last crossing, to the right edge: the crossing there was
                // culled (key 0 adds nothing: it's at the left edge, after the others).
                for (i, &key) in keys.iter().chain([&0]).enumerate() {
                    let last = i == keys.len();
                    let x = if last { right as f32 } else { (key >> 1) as f32 / scale as f32 };
                    let filled = if winding & mask != 0 { weight } else { 0.0 };
                    let (ia, ib) = (from as usize, (x as usize).min(w));
                    if ia == ib {
                        part[ia] += (x - from) * filled;
                    } else {
                        part[ia] += (ia as f32 + 1.0 - from) * filled;
                        run[ia + 1] += filled;
                        run[ib] -= filled;
                        part[ib] += (x - ib as f32) * filled;
                    }
                    // Through pixel `ib` only if the stretch enters it.
                    let end = ib + usize::from(x > ib as f32);
                    let kind = if x > from {
                        (if winding.abs() >= 2 { high } else { 0 }) | if winding > 0 { pos } else if winding < 0 { neg } else { 0 }
                    } else {
                        0
                    };
                    kinds[ia] = kinds[ia].wrapping_add(kind);
                    kinds[end] = kinds[end].wrapping_sub(kind);
                    winding += (key & 1) as i32 * 2 - 1;
                    from = x;
                }
            }
            // Pixels with overlapping parts take the union's coverage; `unions[x]` counts those
            // before pixel `x`.
            let (mut level, mut over) = (0f32, 0u128);
            unions[0] = 0;
            let mut need_analytic = false;
            for x in 0..w {
                level += run[x];
                over = over.wrapping_add(kinds[x]);
                let union = over & field != 0 || ((over >> FIELD) & field != 0 && over >> (2 * FIELD) != 0);
                let c = if union { level + part[x] } else { -1.0 };
                need_analytic |= c < 0.0;
                cover[x] = c;
                unions[x + 1] = unions[x] + u32::from(union);
            }
            // The others the analytic coverage. An edge crossing only union pixels in this row
            // just carries its winding on to the right.
            let (y, below) = (r as f32, r as f32 + 1.0);
            if need_analytic {
                let segments = self.segments.as_slice();
                let mut write = 0;
                for read in 0..carry.len() {
                    let idx = carry[read];
                    if let Some(g) = segments.get(idx as usize) {
                        accumulate(area, unions, g, y, right as f32);
                        if g.y1 > below {
                            carry[write] = idx;
                            write += 1;
                        }
                    }
                }
                carry.truncate(write);
                for (offset, g) in self.segments[s0..s1].iter().enumerate() {
                    accumulate(area, unions, g, y, right as f32);
                    if g.y1 > below {
                        carry.push((s0 + offset) as u32);
                    }
                }
                let mut sum = 0f32;
                for x in 0..w {
                    sum += area[x];
                    if cover[x] < 0.0 {
                        cover[x] = if self.even_odd { (sum - 2.0 * (sum * 0.5).round()).abs() } else { sum.abs() };
                    }
                    cover[x] = cover[x].clamp(0.0, 1.0);
                }
                area.fill(0.0);
            } else {
                let segments = self.segments.as_slice();
                let mut write = 0;
                for read in 0..carry.len() {
                    let idx = carry[read];
                    if let Some(g) = segments.get(idx as usize)
                        && g.y1 > below
                    {
                        carry[write] = idx;
                        write += 1;
                    }
                }
                carry.truncate(write);
                for (offset, g) in self.segments[s0..s1].iter().enumerate() {
                    if g.y1 > below {
                        carry.push((s0 + offset) as u32);
                    }
                }
                for c in cover.iter_mut() {
                    *c = c.clamp(0.0, 1.0);
                }
            }
            part.fill(0.0);
            run.fill(0.0);
            kinds.fill(0);
            row(r, cover);
        }
    }
}

/// Add the part of `g` in the row from `y` to `y + 1` to its analytic coverage `area`: each
/// pixel's signed area right of the edge, the rest carried to the next (a running sum gives a
/// pixel's coverage. `g` is inside the target (`clip_segment`); clamping only absorbs rounding.
#[inline]
fn accumulate(area: &mut [f32], unions: &[u32], g: &Segment, y: f32, right: f32) {
    let (ya, yb) = (g.y0.max(y), g.y1.min(y + 1.0));
    if yb <= ya {
        return;
    }
    let xa = (g.x0 + (ya - g.y0) * g.dxdy).clamp(0.0, right);
    let xb = (g.x0 + (yb - g.y0) * g.dxdy).clamp(0.0, right);
    chord(area, unions, xa, xb, (yb - ya) * g.dir);
}

/// Add a chord from `xa` to `xb` (both in the target), winding `d` across the row, to `area`.
/// Where every pixel it crosses takes the union's coverage (`unions` counts those before each
/// pixel), only what it carries.
#[inline]
fn chord(area: &mut [f32], unions: &[u32], xa: f32, xb: f32, d: f32) {
    let (x0, x1) = if xa < xb { (xa, xb) } else { (xb, xa) };
    // Both are at least 0: truncation floors them, without a library call where the target
    // has no rounding instruction (x86-64's baseline).
    let x0i = x0 as usize;
    let x0floor = x0i as f32;
    let x1i = x1 as usize + usize::from(x1 > (x1 as usize) as f32);
    let x1ceil = x1i as f32;
    let last = (x1i.max(x0i + 1)).min(unions.len() - 1);
    if unions[last] - unions[x0i.min(last)] == (last - x0i.min(last)) as u32 {
        area[x0i] += d;
        return;
    }
    if x1i <= x0i + 1 {
        let xmf = 0.5 * (xa + xb) - x0floor;
        area[x0i] += d - d * xmf;
        area[x0i + 1] += d * xmf;
    } else {
        let s = (x1 - x0).recip();
        let x0f = x0 - x0floor;
        let a0 = 0.5 * s * (1.0 - x0f) * (1.0 - x0f);
        let x1f = x1 - x1ceil + 1.0;
        let am = 0.5 * s * x1f * x1f;
        area[x0i] += d * a0;
        if x1i == x0i + 2 {
            area[x0i + 1] += d * (1.0 - a0 - am);
        } else {
            let a1 = s * (1.5 - x0f);
            area[x0i + 1] += d * (a1 - a0);
            for a in &mut area[x0i + 2..x1i - 1] {
                *a += d * s;
            }
            let a2 = a1 + (x1i - x0i - 3) as f32 * s;
            area[x1i - 1] += d * (1.0 - a2 - am);
        }
        area[x1i] += d * am;
    }
}

/// Sorts keys of a fixed number of bits (least significant digit first), keeping its buffers.
struct RadixSort {
    keys: Vec<u32>,
    spare: Vec<u32>,
    counts: Vec<u32>,
    digit: u32,
    passes: u32,
}

impl RadixSort {
    fn with_capacity(bits: u32, cap: usize) -> Self {
        // Two passes where keys allow (up to 13 bits, a 32 KB count table), else 11-bit ones.
        let passes = if bits <= 26 { 2 } else { bits.div_ceil(11) };
        let digit = bits.div_ceil(passes);
        Self {
            keys: Vec::with_capacity(cap),
            spare: if cap >= 256 { Vec::with_capacity(cap) } else { Vec::new() },
            counts: vec![0; (passes << digit) as usize],
            digit,
            passes,
        }
    }

    /// Ensure the key buffers can hold `cap` entries without reallocating.
    fn reserve_exact(&mut self, cap: usize) {
        if self.keys.capacity() < cap {
            self.keys.reserve_exact(cap - self.keys.len());
        }
        if cap >= 256 && self.spare.capacity() < cap {
            self.spare.reserve_exact(cap - self.spare.len());
        }
    }

    /// The (emptied) keys to sort next.
    fn keys(&mut self) -> &mut Vec<u32> {
        self.keys.clear();
        &mut self.keys
    }

    fn sort(&mut self) -> &[u32] {
        let n = self.keys.len();
        if n < 256 {
            self.keys.sort_unstable();
            return &self.keys;
        }
        let size = 1usize << self.digit;
        let mask = (1u32 << self.digit) - 1;
        self.counts.fill(0);
        for &k in &self.keys {
            for p in 0..self.passes {
                self.counts[p as usize * size + ((k >> (p * self.digit)) & mask) as usize] += 1;
            }
        }
        self.spare.resize(n, 0);
        for p in 0..self.passes {
            let counts = &mut self.counts[p as usize * size..(p as usize + 1) * size];
            if counts.iter().any(|&c| c as usize == n) {
                continue;
            }
            let mut sum = 0;
            for c in counts.iter_mut() {
                (*c, sum) = (sum, sum + *c);
            }
            let shift = p * self.digit;
            for &k in &self.keys {
                let d = ((k >> shift) & mask) as usize;
                self.spare[counts[d] as usize] = k;
                counts[d] += 1;
            }
            std::mem::swap(&mut self.keys, &mut self.spare);
        }
        &self.keys
    }
}
/// Composite `fill`'s coverage into `pixels` (rows of the fill's width) with `paint`, a row at a
/// time, on up to `workers` threads taking bands of rows of about equal work in turn.
pub(crate) fn paint_exact<P: Send>(fill: &ExactFill, pixels: &mut [P], workers: usize, cancel: Option<&CancelToken>, paint: impl Fn(&mut [P], &[f32]) + Sync) {
    let w = usize::from(fill.width);
    if pixels.len() < w || w == 0 {
        return;
    }
    // Single-threaded under a few million crossings: a thread costs more than it saves.
    let workers = if fill.crossings < 1 << 22 { 1 } else { workers.max(1) };
    // Twice as many bands as threads, for threads slowed by other work; each band seeds its
    // edges with a pass over those begun above it, so not many more.
    let mut parts = Vec::new();
    let mut rest = pixels;
    for mut band in fill.bands(workers * 2) {
        let n = (band.rows.len() * w).min(rest.len());
        let (part, tail) = std::mem::take(&mut rest).split_at_mut(n);
        rest = tail;
        band.rows.end = band.rows.start + part.len() / w;
        if !band.rows.is_empty() {
            parts.push((band, part));
        }
    }
    // Largest peaks first, so each worker's later bands reuse the buffers its first band grew.
    parts.sort_unstable_by(|(a, _), (b, _)| b.max_active.cmp(&a.max_active).then_with(|| b.max_carry.cmp(&a.max_carry)));
    let parts = std::sync::Mutex::new(parts.into_iter());
    let work = || {
        let mut scratch = ExactScratch::new(fill.bits, w);
        loop {
            let Some((band, part)) = parts.lock().unwrap_or_else(|e| e.into_inner()).next() else { return };
            fill.rows_with(&band, &mut scratch, cancel, |r, cover| paint(&mut part[(r - band.rows.start) * w..(r - band.rows.start + 1) * w], cover));
        }
    };
    if workers == 1 {
        work();
        return;
    }
    crate::par::scope(|scope| {
        for _ in 0..workers {
            scope.spawn(work);
        }
    });
}

/// Threads a render's rasteriser may use (`num_threads`; none on a recorder's).
pub(crate) fn exact_workers(settings: &vello_cpu::RenderSettings) -> usize {
    #[cfg(feature = "threads")]
    {
        usize::from(settings.num_threads.max(1)).min(std::thread::available_parallelism().map_or(1, usize::from))
    }
    #[cfg(not(feature = "threads"))]
    {
        let _ = settings;
        1
    }
}

/// Subscanlines a pixel row of a [`NestedClip`], sampled at their centres.
const CLIP_ROWS: usize = 8;
/// Horizontal fixed-point units a pixel in a [`NestedClip`]: a pixel holds `CLIP_ROWS * CLIP_UNIT`
/// = 256 units, so a channel's colour times units sums to 255 * 256 at most, in 16 bits.
const CLIP_UNIT: i32 = 32;
/// How far a flattened clip path may stray inside its curves, in device pixels. Chords sit
/// inside a curve, so deeply nested curved clips accumulate inward shrinkage at every edge;
/// 1/512 px keeps chord error below half an 8-bit coverage step across stacked clips.
const CLIP_TOLERANCE: f64 = 1.0 / 512.0;
/// Rows a band of a [`NestedClip`]: bands are what threads share out, and each costs a little
/// a step (`CLIP_BAND_ROWS * CLIP_ROWS <= u8::MAX`).
const CLIP_BAND_ROWS: usize = 16;

/// A step of a [`NestedClip`]: intersect the region with a path (device space) or a rectangle,
/// or fill all of it with an opaque colour.
pub(crate) enum ClipStep {
    Path(Arc<hayro_interpret::ClipPath>),
    Rect(Rect),
    Cover([u8; 4]),
}

impl ClipStep {
    /// Path elements, for sizing the work.
    pub(crate) fn elements(&self) -> usize {
        match self {
            Self::Path(p) => p.path.elements().len(),
            Self::Rect(_) => 4,
            Self::Cover(_) => 1,
        }
    }
}

/// A clip region intersected path after path, and opaque fills of all of it, composited by area.
/// Intersecting antialiased masks multiplies their coverage where edges share a pixel, and
/// painting each fill over the last mixes them by coverage there: right for one edge, but a
/// stack of nearly the same shapes, each filled, darkens and blends its edges by the product of
/// all of them. Here the region is spans on [`CLIP_ROWS`] subscanlines a row, exact to 1/32 px
/// across, so an intersection is exact; a fill only colours the region, and each part of a pixel
/// takes the colour the region had when the part left it (or at the end). A fill of the region
/// costs nothing until then, where painting it costs its area.
pub(crate) struct NestedClip {
    left: usize,
    width: usize,
    bands: Vec<ClipBand>,
    /// Flattened paths of the steps applied next: see [`NestedClip::apply`].
    groups: Vec<ClipLines>,
}

/// A line of a clip path, from the box's left, top down: at `x` on subscanline `first` of its
/// band, `step` further on each next, before `end` (units, [`CLIP_FRACTION`] bits of them, a
/// half added for rounding); `up` its winding (1 drawn upwards).
#[derive(Clone, Copy)]
struct ClipLine {
    x: i32,
    step: i32,
    first: u8,
    end: u8,
    up: u8,
}

/// Fraction bits of a unit in a [`ClipLine`]'s position: stepped in integers, a line drifts by
/// at most its subscanlines in a band over 2^8 of a unit.
const CLIP_FRACTION: u32 = 7;

/// One thread's flattened paths: the lines of its steps by band, step after step, and each
/// step's [`Shape`].
#[derive(Default)]
struct ClipLines {
    lines: Vec<Vec<ClipLine>>,
    starts: Vec<Vec<u32>>,
    shapes: Vec<Shape>,
}

/// What a flattened path is: any outline, or a convex polygon, which crosses each subscanline
/// it spans once on each side; its lines drawn upwards are then on its left or on its right.
#[derive(Clone, Copy, PartialEq)]
enum Shape {
    Any,
    Convex { up_left: bool },
}

/// Whether consecutive lines of a closed polygon all turn one way and it reverses its vertical
/// direction only twice: then it's convex, wound once. Its signed area gives the way round.
#[derive(Default)]
struct Convexity {
    first: Option<kurbo::Vec2>,
    last: Option<kurbo::Vec2>,
    turns: (bool, bool),
    /// Vertical directions: the first and last met, and changes between them.
    first_down: Option<bool>,
    down: Option<bool>,
    reversals: u32,
    area: f64,
    subpaths: u32,
}

impl Convexity {
    fn line(&mut self, a: kurbo::Point, b: kurbo::Point) {
        let d = b - a;
        if d.x == 0.0 && d.y == 0.0 {
            return;
        }
        self.area += a.x * b.y - b.x * a.y;
        if let Some(last) = self.last {
            self.turn(last, d);
        } else {
            self.first = Some(d);
        }
        self.last = Some(d);
        if d.y != 0.0 {
            let down = d.y > 0.0;
            if self.down.is_some_and(|was| was != down) {
                self.reversals += 1;
            }
            self.first_down.get_or_insert(down);
            self.down = Some(down);
        }
    }

    fn turn(&mut self, a: kurbo::Vec2, b: kurbo::Vec2) {
        // Flattening leaves nearly straight neighbours whose cross product is rounding: below
        // a billionth of their lengths' product.
        // Lengths past f64's range count any turn.
        let cross = a.cross(b);
        let noise = 1e-18 * a.hypot2() * b.hypot2();
        let turns = if noise.is_finite() { cross * cross > noise } else { cross != 0.0 };
        self.turns.0 |= turns && cross > 0.0;
        self.turns.1 |= turns && cross < 0.0;
    }

    fn shape(mut self) -> Shape {
        if let (Some(first), Some(last)) = (self.first, self.last) {
            self.turn(last, first);
        }
        if let (Some(first), Some(last)) = (self.first_down, self.down)
            && first != last
        {
            self.reversals += 1;
        }
        if self.subpaths == 1 && !(self.turns.0 && self.turns.1) && self.reversals == 2 && self.area.is_finite() && self.area != 0.0 {
            // In y-down space a positive area goes clockwise: up the left side.
            Shape::Convex { up_left: self.area > 0.0 }
        } else {
            Shape::Any
        }
    }
}

/// A subscanline's span when its `[0]` isn't `MANY`; with `MANY`, `[1]` indexes its spans.
const MANY: i32 = i32::MIN;
/// Crossings beyond this many units either side are as good as infinitely far: twice the
/// widest target's.
const FAR: i64 = 1 << 23;
// A [`ClipLine`]'s position and step fit its 32 bits, its subscanlines its bytes.
const _: () = assert!((FAR << CLIP_FRACTION) + (1 << CLIP_FRACTION) <= i32::MAX as i64 && CLIP_BAND_ROWS * CLIP_ROWS <= u8::MAX as usize);

struct ClipBand {
    top: usize,
    rows: usize,
    /// A span of the region on each subscanline, empty where its start isn't before its end.
    spans: Vec<[i32; 2]>,
    many: Vec<Vec<[i32; 2]>>,
    free: Vec<i32>,
    /// Subscanlines that may have spans.
    live: std::ops::Range<usize>,
    /// Colour and units each pixel took: `rows` rows of the box's width, packed by [`pack`].
    cover: Vec<u64>,
    pending: Option<u64>,
    // Scratch: a path's crossings a subscanline, the leftmost and rightmost; all of them where
    // there are more than two; spans.
    hits: Vec<[i32; 3]>,
    crossings: Vec<(u32, i32)>,
    inside: Vec<[i32; 2]>,
    kept: Vec<[i32; 2]>,
}

impl NestedClip {
    /// Bytes it holds a pixel of its bounds.
    pub(crate) const BYTES_PER_PIXEL: usize = 8 + CLIP_ROWS * 8 / CLIP_BAND_ROWS;

    /// A region of all of `bounds` (`x0, y0, x1, y1`, device pixels inside the target), nothing
    /// filled yet.
    pub(crate) fn new((x0, y0, x1, y1): (usize, usize, usize, usize)) -> Self {
        let width = x1 - x0;
        let full = width as i32 * CLIP_UNIT;
        let bands = (y0..y1)
            .step_by(CLIP_BAND_ROWS)
            .map(|top| {
                let rows = CLIP_BAND_ROWS.min(y1 - top);
                ClipBand {
                    top,
                    rows,
                    spans: vec![[0, full]; rows * CLIP_ROWS],
                    many: Vec::new(),
                    free: Vec::new(),
                    live: 0..rows * CLIP_ROWS,
                    cover: vec![0; rows * width],
                    pending: None,
                    hits: Vec::new(),
                    crossings: Vec::new(),
                    inside: Vec::new(),
                    kept: Vec::new(),
                }
            })
            .collect();
        Self { left: x0, width, bands, groups: Vec::new() }
    }

    /// Apply `steps` in order, on up to `workers` threads: first each flattens a share of the
    /// paths into the bands their lines cross, then each takes bands in turn through all the
    /// steps. Returns the subscanline crossings, for the work done.
    fn apply(&mut self, steps: &[ClipStep], workers: usize, cancel: Option<&CancelToken>) -> u64 {
        if steps.is_empty() || self.bands.is_empty() {
            return 0;
        }
        let elements: usize = steps.iter().map(ClipStep::elements).sum();
        // A thread costs more than a few hundred paths save.
        let workers = if elements < 4096 { 1 } else { workers.max(1) };
        let per = steps.len().div_ceil(workers);
        if self.groups.len() < workers {
            self.groups.resize_with(workers, ClipLines::default);
        }
        let n = self.bands.len();
        let top = self.bands[0].top as f64;
        let bottom = top + (n * CLIP_BAND_ROWS) as f64;
        let (left, right) = (self.left as f64, (self.left + self.width) as f64);
        let flatten = |steps: &[ClipStep], out: &mut ClipLines| {
            out.lines.resize_with(n, Vec::new);
            out.starts.resize_with(n, Vec::new);
            for (l, s) in out.lines.iter_mut().zip(&mut out.starts) {
                l.clear();
                s.clear();
                s.push(0);
            }
            out.shapes.clear();
            let s = CLIP_ROWS as f64;
            let subscanlines = (n * CLIP_BAND_ROWS * CLIP_ROWS) as f64;
            let fixed = f64::from(CLIP_UNIT) * f64::from(1u32 << CLIP_FRACTION);
            let far = (FAR << CLIP_FRACTION) as f64;
            let per = CLIP_BAND_ROWS * CLIP_ROWS;
            // Truncation floors what's at least 0, without the library call x86-64's baseline
            // makes of `ceil`.
            let ceil = |v: f64| {
                let v = v.clamp(0.0, subscanlines);
                v as usize + usize::from(v > (v as usize) as f64)
            };
            // A part of a line from `a` down to `b`, inside the box across (or a pixel either side).
            let piece = |out: &mut ClipLines, a: kurbo::Point, b: kurbo::Point, up: u8| {
                // Subscanline k (from the box's top) samples y = top + (k + 0.5) / CLIP_ROWS: the
                // line crosses those in [a.y, b.y).
                let (first, end) = (ceil((a.y - top) * s - 0.5), ceil((b.y - top) * s - 0.5));
                if first >= end {
                    return;
                }
                let slope = (b.x - a.x) / (b.y - a.y);
                let x = (a.x - left + ((first as f64 + 0.5) / s + top - a.y) * slope) * fixed;
                let step = (slope * fixed / s).clamp(-far, far);
                let half = 1i64 << (CLIP_FRACTION - 1);
                for band in first / per..=(end - 1) / per {
                    let from = first.max(band * per);
                    out.lines[band].push(ClipLine {
                        x: ((x + (from - first) as f64 * step).clamp(-far, far) as i64 + half) as i32,
                        step: step as i32,
                        first: (from - band * per) as u8,
                        end: (end.min((band + 1) * per) - band * per) as u8,
                        up,
                    });
                }
            };
            // What's left or right of the box crosses as a line at a pixel beside it, so every
            // position stepped along stays near it.
            let (beside_left, beside_right) = (left - 1.0, right + 1.0);
            let add = |out: &mut ClipLines, a: kurbo::Point, b: kurbo::Point| {
                let (a, b, up) = if a.y < b.y { (a, b, 0u8) } else { (b, a, 1) };
                // Level, or not a number.
                let descends = a.y < b.y;
                if !descends {
                    return;
                }
                let near = |x: f64| x >= beside_left && x <= beside_right;
                if near(a.x) && near(b.x) {
                    piece(out, a, b, up);
                    return;
                }
                let slope = (b.x - a.x) / (b.y - a.y);
                let x = |y: f64| a.x + (y - a.y) * slope;
                let mut cuts = [a.y, a.y, a.y, b.y];
                for (i, side) in [beside_left, beside_right].into_iter().enumerate() {
                    let y = a.y + (side - a.x) / slope;
                    if slope != 0.0 && y > a.y && y < b.y {
                        cuts[i + 1] = y;
                    }
                }
                cuts[1..3].sort_by(f64::total_cmp);
                for p in cuts.windows(2) {
                    let (ya, yb) = (p[0], p[1]);
                    if yb <= ya {
                        continue;
                    }
                    let mid = x(0.5 * (ya + yb));
                    let (xa, xb) = if mid < beside_left {
                        (beside_left, beside_left)
                    } else if mid > beside_right {
                        (beside_right, beside_right)
                    } else {
                        (x(ya).clamp(beside_left, beside_right), x(yb).clamp(beside_left, beside_right))
                    };
                    piece(out, kurbo::Point::new(xa, ya), kurbo::Point::new(xb, yb), up);
                }
            };
            for step in steps {
                if cancel.is_some_and(|c| c.is_cancelled()) {
                    return;
                }
                let mut shape = Shape::Any;
                match step {
                    ClipStep::Path(clip) => {
                        let path = &clip.path;
                        // A path with a coordinate that isn't a number clips everything, as it
                        // fills nothing (a rectangle too, below).
                        let finite = path.elements().iter().all(|el| match *el {
                            kurbo::PathEl::MoveTo(p) | kurbo::PathEl::LineTo(p) => p.is_finite(),
                            kurbo::PathEl::QuadTo(p1, p2) => p1.is_finite() && p2.is_finite(),
                            kurbo::PathEl::CurveTo(p1, p2, p3) => p1.is_finite() && p2.is_finite() && p3.is_finite(),
                            kurbo::PathEl::ClosePath => true,
                        });
                        if !finite {
                            add(out, kurbo::Point::new(-1.0, top), kurbo::Point::new(-1.0, bottom));
                            add(out, kurbo::Point::new(-1.0, bottom), kurbo::Point::new(-1.0, top));
                        } else {
                            let mut convexity = Convexity::default();
                            flatten_closed(path, (left, top, right, bottom), |a, b| {
                                convexity.line(a, b);
                                add(out, a, b);
                            });
                            convexity.subpaths = path.elements().iter().filter(|el| matches!(el, kurbo::PathEl::MoveTo(_))).count() as u32;
                            shape = convexity.shape();
                        }
                    }
                    ClipStep::Rect(r) if !r.is_finite() => {
                        add(out, kurbo::Point::new(-1.0, top), kurbo::Point::new(-1.0, bottom));
                        add(out, kurbo::Point::new(-1.0, bottom), kurbo::Point::new(-1.0, top));
                    }
                    ClipStep::Rect(r) => {
                        let r = r.abs();
                        add(out, kurbo::Point::new(r.x0, r.y1), kurbo::Point::new(r.x0, r.y0));
                        add(out, kurbo::Point::new(r.x1, r.y0), kurbo::Point::new(r.x1, r.y1));
                        if r.x0 < r.x1 && r.y0 < r.y1 {
                            shape = Shape::Convex { up_left: true };
                        }
                    }
                    ClipStep::Cover(_) => {}
                }
                out.shapes.push(shape);
                for (l, s) in out.lines.iter().zip(&mut out.starts) {
                    s.push(l.len() as u32);
                }
            }
        };
        if workers == 1 {
            flatten(steps, &mut self.groups[0]);
        } else {
            let flatten = &flatten;
            crate::par::scope(|scope| {
                for (part, out) in steps.chunks(per).zip(self.groups.iter_mut()) {
                    scope.spawn(move || flatten(part, out));
                }
            });
        }
        let groups = &self.groups;
        let crossings = AtomicU64::new(0);
        let bands = Mutex::new(self.bands.iter_mut().enumerate());
        let work = || {
            loop {
                let Some((i, band)) = bands.lock().unwrap_or_else(|e| e.into_inner()).next() else { return };
                let mut count = 0;
                for (part, group) in steps.chunks(per).zip(groups) {
                    if cancel.is_some_and(|c| c.is_cancelled()) {
                        return;
                    }
                    let (lines, starts) = (&group.lines[i], &group.starts[i]);
                    for (j, step) in part.iter().enumerate() {
                        let lines = &lines[starts[j] as usize..starts[j + 1] as usize];
                        match (step, group.shapes[j]) {
                            (ClipStep::Cover(c), _) => band.pending = Some(pack(*c)),
                            (_, Shape::Convex { up_left }) if band.many.len() == band.free.len() => count += band.clip_convex(lines, up_left),
                            (ClipStep::Path(p), _) => count += band.clip(lines, p.fill == hayro_interpret::FillRule::EvenOdd),
                            (ClipStep::Rect(_), _) => count += band.clip(lines, false),
                        }
                    }
                }
                crossings.fetch_add(count, Ordering::Relaxed);
            }
        };
        if workers == 1 {
            work();
        } else {
            crate::par::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(work);
                }
            });
        }
        crossings.into_inner()
    }

    /// Composite into `pixels` (rows of `stride` opaque pixels): the region's remaining parts
    /// take its colour, and each pixel mixes what it had with the colours its parts took, by area.
    fn finish(self, pixels: &mut [[u8; 4]], stride: usize, workers: usize) {
        let (left, width) = (self.left, self.width);
        if width == 0 {
            return;
        }
        let mut parts = Vec::with_capacity(self.bands.len());
        let mut rest = pixels;
        let mut at = 0;
        for band in self.bands {
            let (_, tail) = std::mem::take(&mut rest).split_at_mut(band.top * stride - at);
            let (part, tail) = tail.split_at_mut(band.rows * stride);
            at = (band.top + band.rows) * stride;
            rest = tail;
            parts.push((band, part));
        }
        let workers = if parts.len() * width * CLIP_BAND_ROWS < 1 << 18 { 1 } else { workers.max(1) };
        let parts = Mutex::new(parts.into_iter());
        let work = || {
            loop {
                let Some((mut band, part)) = parts.lock().unwrap_or_else(|e| e.into_inner()).next() else { return };
                if let Some(c) = band.pending {
                    for k in band.live.clone() {
                        let row = k / CLIP_ROWS;
                        let cover = &mut band.cover[row * width..(row + 1) * width];
                        match band.spans[k] {
                            [MANY, i] => {
                                for &[a, b] in &band.many[i as usize] {
                                    add_cover(cover, a, b, c);
                                }
                            }
                            [a, b] if a < b => add_cover(cover, a, b, c),
                            _ => {}
                        }
                    }
                }
                for (row, cover) in band.cover.chunks_exact(width).enumerate() {
                    let line = &mut part[row * stride + left..row * stride + left + width];
                    for (dst, &packed) in line.iter_mut().zip(cover) {
                        let n = (packed >> 48) as u32;
                        if n == 0 {
                            continue;
                        }
                        let keep = 256 - n;
                        let lanes = [packed as u16, (packed >> 16) as u16, (packed >> 32) as u16].map(u32::from);
                        for (d, s) in dst.iter_mut().zip([lanes[0], lanes[1], lanes[2], 255 * n]) {
                            *d = ((u32::from(*d) * keep + s + 128) >> 8) as u8;
                        }
                    }
                }
            }
        };
        if workers == 1 {
            work();
        } else {
            crate::par::scope(|scope| {
                for _ in 0..workers {
                    scope.spawn(work);
                }
            });
        }
    }
}

/// A [`NestedClip`] taking its steps a batch at a time. With threads, once a batch is worth
/// it, it applies them on a thread of its own, the next batch queuing while the caller goes on
/// reading the content that makes more: drawing 100,000 nested circles a page took about as
/// long as reading them, one after the other.
pub(crate) struct ClipRun {
    clip: Option<NestedClip>,
    #[cfg(feature = "threads")]
    thread: Option<ClipThread>,
    crossings: u64,
    workers: usize,
    cancel: Option<CancelToken>,
}

/// Where a [`ClipRun`]'s batches go, and what its thread returns: the region and its crossings.
#[cfg(feature = "threads")]
type ClipThread = (std::sync::mpsc::SyncSender<Vec<ClipStep>>, std::thread::JoinHandle<Option<(NestedClip, u64)>>);

impl ClipRun {
    /// Path elements a batch worth a thread. Smaller batches start sooner and hold fewer
    /// lines at once (100,000 nested circles: 28 MB over the page's 181 at this, 52 at twice it).
    pub(crate) const BATCH: usize = 1 << 13;

    /// A run over `bounds` (as [`NestedClip::new`]) on up to `workers` threads.
    pub(crate) fn new(bounds: (usize, usize, usize, usize), workers: usize, cancel: Option<CancelToken>) -> Self {
        Self {
            clip: Some(NestedClip::new(bounds)),
            #[cfg(feature = "threads")]
            thread: None,
            crossings: 0,
            workers,
            cancel,
        }
    }

    /// Apply `steps` after those before.
    pub(crate) fn apply(&mut self, steps: Vec<ClipStep>) {
        #[cfg(feature = "threads")]
        if self.workers > 1 && (self.thread.is_some() || steps.iter().map(ClipStep::elements).sum::<usize>() >= Self::BATCH) {
            if self.thread.is_none()
                && let Some(clip) = self.clip.take()
            {
                // The region goes to the thread once it runs: without one, it stays here.
                let (give, take) = std::sync::mpsc::sync_channel::<NestedClip>(1);
                let (tx, rx) = std::sync::mpsc::sync_channel::<Vec<ClipStep>>(1);
                let (workers, cancel) = (self.workers, self.cancel.clone());
                let spawned = std::thread::Builder::new().spawn(move || {
                    let mut clip = take.recv().ok()?;
                    let mut crossings = 0;
                    for steps in rx {
                        crossings += clip.apply(&steps, workers, cancel.as_ref());
                    }
                    Some((clip, crossings))
                });
                match spawned {
                    Ok(handle) => {
                        let _ = give.send(clip);
                        self.thread = Some((tx, handle));
                    }
                    Err(_) => self.clip = Some(clip),
                }
            }
            // A send fails only when the thread has ended, by panicking: `finish` passes that on.
            if let Some((tx, _)) = &self.thread {
                let _ = tx.send(steps);
                return;
            }
        }
        if let Some(clip) = &mut self.clip {
            self.crossings += clip.apply(&steps, self.workers, self.cancel.as_ref());
        }
    }

    /// Composite into `pixels` as [`NestedClip::finish`]. Returns the subscanline crossings,
    /// for the work done.
    pub(crate) fn finish(mut self, pixels: &mut [[u8; 4]], stride: usize) -> u64 {
        #[cfg(feature = "threads")]
        if let Some((tx, handle)) = self.thread.take() {
            drop(tx);
            match handle.join() {
                Ok(Some((clip, crossings))) => {
                    self.clip = Some(clip);
                    self.crossings += crossings;
                }
                Ok(None) => {}
                Err(e) => std::panic::resume_unwind(e),
            }
        }
        if let Some(clip) = self.clip.take() {
            clip.finish(pixels, stride, self.workers);
        }
        self.crossings
    }
}

/// Hand `path`'s closed outline (every subpath closed) to `line`, a line at a time, curves
/// within [`CLIP_TOLERANCE`]: cut into equal parameter steps, as many as Wang's bound on their
/// second derivative needs. A curve wholly beside `bounds` (`x0, y0, x1, y1`) affects the
/// crossings there only by where it starts and ends: a line between those stands in for it. One
/// reaching far past them is halved until its parts are near or beside them, so a control point
/// at 1e40 costs a few hundred halvings rather than 1e20 steps.
fn flatten_closed(path: &kurbo::BezPath, bounds: (f64, f64, f64, f64), mut line: impl FnMut(kurbo::Point, kurbo::Point)) {
    use kurbo::{PathEl, Point};
    let (mut start, mut last) = (Point::ZERO, Point::ZERO);
    for el in path.elements() {
        match *el {
            PathEl::MoveTo(p) => {
                line(last, start);
                (start, last) = (p, p);
            }
            PathEl::LineTo(p) => {
                line(last, p);
                last = p;
            }
            PathEl::QuadTo(p1, p2) => {
                // The same curve as a cubic.
                let (c1, c2) = (last + (p1 - last) * (2.0 / 3.0), p2 + (p1 - p2) * (2.0 / 3.0));
                flatten_cubic([last, c1, c2, p2], bounds, 0, &mut line);
                last = p2;
            }
            PathEl::CurveTo(p1, p2, p3) => {
                flatten_cubic([last, p1, p2, p3], bounds, 0, &mut line);
                last = p3;
            }
            PathEl::ClosePath => {
                line(last, start);
                last = start;
            }
        }
    }
    line(last, start);
}

/// [`flatten_closed`]'s cubic `p`, halved `depth` times so far.
fn flatten_cubic(p: [kurbo::Point; 4], (x0, y0, x1, y1): (f64, f64, f64, f64), depth: u32, line: &mut impl FnMut(kurbo::Point, kurbo::Point)) {
    if p.iter().all(|q| q.x < x0) || p.iter().all(|q| q.x > x1) || p.iter().all(|q| q.y < y0) || p.iter().all(|q| q.y > y1) {
        line(p[0], p[3]);
        return;
    }
    let reach = p.iter().fold(0.0f64, |r, q| r.max((q.x - x0).abs()).max((q.x - x1).abs()).max((q.y - y0).abs()).max((q.y - y1).abs()));
    let size = (x1 - x0).max(y1 - y0).max(1.0);
    let near = reach <= 4.0 * size;
    if !near {
        // Halving shrinks a part by about half, so f64's exponent range bounds the depth; past
        // that (or beyond finite numbers) the curve is a line.
        if depth >= 2200 || !reach.is_finite() {
            line(p[0], p[3]);
            return;
        }
        let half = |a: kurbo::Point, b: kurbo::Point| kurbo::Point::new(0.5 * a.x + 0.5 * b.x, 0.5 * a.y + 0.5 * b.y);
        let (a, b, c) = (half(p[0], p[1]), half(p[1], p[2]), half(p[2], p[3]));
        let (d, e) = (half(a, b), half(b, c));
        let m = half(d, e);
        flatten_cubic([p[0], a, d, m], (x0, y0, x1, y1), depth + 1, line);
        flatten_cubic([m, e, c, p[3]], (x0, y0, x1, y1), depth + 1, line);
        return;
    }
    let (c0, c1, c2, c3) = (p[0].to_vec2(), p[1].to_vec2(), p[2].to_vec2(), p[3].to_vec2());
    let m = (c0 - 2.0 * c1 + c2).hypot().max((c1 - 2.0 * c2 + c3).hypot());
    let n = (0.75 * m / CLIP_TOLERANCE).sqrt().ceil().max(1.0);
    // Forward differences of the polynomial a t^3 + b t^2 + c t + p0 at steps of 1/n.
    let h = 1.0 / n;
    let (a3, b2, c1) = (c3 - c0 + 3.0 * (c1 - c2), 3.0 * (c0 - 2.0 * c1 + c2), 3.0 * (c1 - c0));
    let (h2, h3) = (h * h, h * h * h);
    let mut d1 = a3 * h3 + b2 * h2 + c1 * h;
    let mut d2 = a3 * (6.0 * h3) + b2 * (2.0 * h2);
    let d3 = a3 * (6.0 * h3);
    let (mut a, mut q) = (p[0], c0);
    for _ in 1..n as usize {
        q += d1;
        d1 += d2;
        d2 += d3;
        line(a, q.to_point());
        a = q.to_point();
    }
    line(a, p[3]);
}

/// A colour's channels and a unit, in 16-bit lanes: a pixel's sums of colour times units, and
/// its units, as one number. No lane carries into the next, as none passes 255 * 256.
fn pack(c: [u8; 4]) -> u64 {
    u64::from(c[0]) | u64::from(c[1]) << 16 | u64::from(c[2]) << 32 | 1 << 48
}

/// Add units `a..b` of a subscanline in colour `c` (packed) to its row's pixels.
#[inline]
fn add_cover(row: &mut [u64], a: i32, b: i32, c: u64) {
    let (a, b, unit) = (a as usize, b as usize, CLIP_UNIT as usize);
    let (pa, pb) = (a / unit, (b - 1) / unit);
    if pa == pb {
        row[pa] += c * (b - a) as u64;
        return;
    }
    row[pa] += c * ((pa + 1) * unit - a) as u64;
    for p in &mut row[pa + 1..pb] {
        *p += c * unit as u64;
    }
    row[pb] += c * (b - pb * unit) as u64;
}

impl ClipBand {
    /// Intersect with the convex polygon of `lines` (as [`ClipBand::clip`]), whose lines drawn
    /// upwards are on its left or not: each moves the region's span on its side on each
    /// subscanline it crosses, and what's above and below the polygon leaves. The region has
    /// one span a subscanline here.
    fn clip_convex(&mut self, lines: &[ClipLine], up_left: bool) -> u64 {
        let (lo, hi) = (self.live.start, self.live.end);
        if lo >= hi {
            return 0;
        }
        let width = self.cover.len() / self.rows;
        let pending = self.pending;
        let (mut top, mut bottom) = (hi, lo);
        let mut crossings = 0;
        // Its left side first, then its right, so each sees the other's result.
        for left in [true, false] {
            for l in lines {
                if (l.up == 1) != (up_left == left) {
                    continue;
                }
                let (first, end) = (usize::from(l.first).max(lo), usize::from(l.end).min(hi));
                if first >= end {
                    continue;
                }
                top = top.min(first);
                bottom = bottom.max(end);
                crossings += (end - first) as u64;
                let step = i64::from(l.step);
                let mut x = i64::from(l.x) + (first - usize::from(l.first)) as i64 * step;
                for k in first..end {
                    let at = (x >> CLIP_FRACTION).clamp(-FAR, FAR) as i32;
                    x += step;
                    let [a, b] = self.spans[k];
                    let (from, to) = if left {
                        let to = at.max(a).min(b);
                        self.spans[k][0] = to;
                        (a, to)
                    } else {
                        let from = at.max(a).min(b);
                        self.spans[k][1] = from;
                        (from, b)
                    };
                    if from < to
                        && let Some(c) = pending
                    {
                        let row = k / CLIP_ROWS;
                        add_cover(&mut self.cover[row * width..(row + 1) * width], from, to, c);
                    }
                }
            }
        }
        // Above and below it the region ends.
        for k in (lo..top.min(hi)).chain(bottom.max(top).max(lo)..hi) {
            let [a, b] = self.spans[k];
            if a < b
                && let Some(c) = pending
            {
                let row = k / CLIP_ROWS;
                add_cover(&mut self.cover[row * width..(row + 1) * width], a, b, c);
            }
            self.spans[k] = [0, 0];
        }
        let (mut lo, mut hi) = (lo, hi);
        while lo < hi && self.spans[lo][0] >= self.spans[lo][1] {
            lo += 1;
        }
        while lo < hi && self.spans[hi - 1][0] >= self.spans[hi - 1][1] {
            hi -= 1;
        }
        self.live = lo..hi;
        crossings
    }

    /// Intersect with the closed path of `lines` (this band's), filled even-odd or not. Returns
    /// its crossings.
    fn clip(&mut self, lines: &[ClipLine], even_odd: bool) -> u64 {
        let (lo, hi) = (self.live.start, self.live.end);
        if lo >= hi {
            return 0;
        }
        let crossing = |x: i64| (x >> CLIP_FRACTION).clamp(-FAR, FAR) as i32;
        self.hits.clear();
        self.hits.resize(hi - lo, [0, i32::MAX, i32::MIN]);
        let mut crossings = 0;
        for l in lines {
            let (first, end) = (usize::from(l.first).max(lo), usize::from(l.end).min(hi));
            if first >= end {
                continue;
            }
            crossings += (end - first) as u64;
            let step = i64::from(l.step);
            let mut x = i64::from(l.x) + (first - usize::from(l.first)) as i64 * step;
            for hit in &mut self.hits[first - lo..end - lo] {
                let at = crossing(x);
                hit[0] += 1;
                hit[1] = hit[1].min(at);
                hit[2] = hit[2].max(at);
                x += step;
            }
        }
        // Where a subscanline has more than two crossings, all of them in order: a second pass.
        self.crossings.clear();
        if self.hits.iter().any(|h| h[0] != 0 && h[0] != 2) {
            for l in lines {
                let (first, end) = (usize::from(l.first).max(lo), usize::from(l.end).min(hi));
                let step = i64::from(l.step);
                let mut x = i64::from(l.x) + first.saturating_sub(usize::from(l.first)) as i64 * step;
                for k in first..end {
                    if !matches!(self.hits[k - lo][0], 0 | 2) {
                        self.crossings.push(((k - lo) as u32, crossing(x) << 1 | i32::from(l.up ^ 1)));
                    }
                    x += step;
                }
            }
            self.crossings.sort_unstable();
        }
        let width = self.cover.len() / self.rows;
        let (mut first, mut last) = (usize::MAX, 0);
        let mut next = 0;
        for k in lo..hi {
            let span = self.spans[k];
            let row = k / CLIP_ROWS;
            let cover = &mut self.cover[row * width..(row + 1) * width];
            let [count, x0, x1] = self.hits[k - lo];
            // One span, and the two crossings of a simple closed outline.
            if span[0] != MANY && count <= 2 {
                let (a, b) = if count == 2 { (span[0].max(x0), span[1].min(x1)) } else { (0, 0) };
                if a < b {
                    if let Some(c) = self.pending {
                        if span[0] < a {
                            add_cover(cover, span[0], a, c);
                        }
                        if b < span[1] {
                            add_cover(cover, b, span[1], c);
                        }
                    }
                    self.spans[k] = [a, b];
                    first = first.min(k);
                    last = k + 1;
                } else {
                    if let Some(c) = self.pending
                        && span[0] < span[1]
                    {
                        add_cover(cover, span[0], span[1], c);
                    }
                    self.spans[k] = [0, 0];
                }
                continue;
            }
            // Any other: the path's spans by its fill rule, and their overlap with ours.
            self.inside.clear();
            match count {
                0 => {}
                2 => self.inside.push([x0, x1]),
                _ => {
                    while next < self.crossings.len() && (self.crossings[next].0 as usize) < k - lo {
                        next += 1;
                    }
                    let mut winding = 0i32;
                    while next < self.crossings.len() && self.crossings[next].0 as usize == k - lo {
                        let key = self.crossings[next].1;
                        next += 1;
                        let x = key >> 1;
                        let was = if even_odd { winding & 1 != 0 } else { winding != 0 };
                        winding += if key & 1 == 1 { 1 } else { -1 };
                        let is = if even_odd { winding & 1 != 0 } else { winding != 0 };
                        if !was && is {
                            self.inside.push([x, x]);
                        } else if was
                            && !is
                            && let Some(open) = self.inside.last_mut()
                        {
                            open[1] = x;
                        }
                    }
                    self.inside.retain(|s| s[0] < s[1]);
                }
            }
            let current: &[[i32; 2]] = match span {
                [MANY, i] => &self.many[i as usize],
                [a, b] if a < b => std::slice::from_ref(&self.spans[k]),
                _ => &[],
            };
            self.kept.clear();
            let mut j = 0;
            for &[a, b] in current {
                let mut from = a;
                while j < self.inside.len() && self.inside[j][1] <= a {
                    j += 1;
                }
                let mut i = j;
                while i < self.inside.len() && self.inside[i][0] < b {
                    let (ka, kb) = (self.inside[i][0].max(a), self.inside[i][1].min(b));
                    if let Some(c) = self.pending
                        && from < ka
                    {
                        add_cover(cover, from, ka, c);
                    }
                    self.kept.push([ka, kb]);
                    from = kb;
                    i += 1;
                }
                if let Some(c) = self.pending
                    && from < b
                {
                    add_cover(cover, from, b, c);
                }
            }
            let slot = if let [MANY, i] = span {
                self.many[i as usize].clear();
                Some(i)
            } else {
                None
            };
            self.spans[k] = match (self.kept.len(), slot) {
                (0, _) => [0, 0],
                (1, _) => self.kept[0],
                (_, Some(i)) => {
                    self.many[i as usize].extend_from_slice(&self.kept);
                    [MANY, i]
                }
                (_, None) => {
                    let i = self.free.pop().unwrap_or_else(|| {
                        self.many.push(Vec::new());
                        self.many.len() as i32 - 1
                    });
                    self.many[i as usize].extend_from_slice(&self.kept);
                    [MANY, i]
                }
            };
            if let Some(i) = slot
                && self.spans[k][0] != MANY
            {
                self.free.push(i);
            }
            if !self.kept.is_empty() {
                first = first.min(k);
                last = k + 1;
            }
        }
        self.live = if first < last { first..last } else { 0..0 };
        crossings
    }
}

