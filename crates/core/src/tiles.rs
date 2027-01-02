//! Background page rendering: a pool of worker threads, a priority queue the caller replaces
//! as the view moves (so stale work is dropped), and an LRU tile cache with a hard byte budget.
//!
//! A page is drawn as a low-resolution **preview** (the whole page, cheap, cached for many
//! pages) under sharp **tiles** (`TILE`-pixel squares at the display's exact scale). A UI
//! shows previews while moving and asks for tiles once the zoom settles.

use crate::document::Document;
use crate::geom::PixelRect;
use crate::render::{Bitmap, CancelToken, PageTheme, RenderRequest};
use std::cmp::Reverse;
use std::collections::{HashMap, HashSet, VecDeque};
use std::sync::{Arc, Condvar, Mutex};

/// Tile side in device pixels.
pub const TILE: u32 = 512;

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum TileKind {
    Preview,
    Tile { col: u16, row: u16 },
}

/// Identifies one rendered bitmap. `scale_q` is the scale in 1/256ths, so nearby zooms share
/// nothing and exact zooms are reproducible.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TileKey {
    pub doc: u64,
    pub page: u32,
    pub scale_q: u32,
    pub kind: TileKind,
    pub theme: PageTheme,
    /// The document's layer generation the tile was drawn for (`0`: unversioned, or no layers).
    pub layers: u64,
}

impl TileKey {
    /// Render scales in 1/256 steps, the layout's zoom snapped to the same grid, so a tile is drawn
    /// one device pixel per pixel (tiles drawn 0.01% too large had every one resampled).
    pub fn quantize(scale: f32) -> u32 {
        (scale * 256.0).round().max(1.0) as u32
    }
    pub fn scale(&self) -> f32 {
        self.scale_q as f32 / 256.0
    }
    pub fn tile(doc: u64, page: usize, scale: f32, col: u32, row: u32) -> Self {
        Self { doc, theme: PageTheme::Original, page: page as u32, scale_q: Self::quantize(scale), kind: TileKind::Tile { col: col as u16, row: row as u16 }, layers: 0 }
    }
    pub fn preview(doc: u64, page: usize, scale: f32) -> Self {
        Self { doc, theme: PageTheme::Original, page: page as u32, scale_q: Self::quantize(scale), kind: TileKind::Preview, layers: 0 }
    }
    /// The key of a tile drawn for layer generation `generation` ([`Document::layer_generation`]).
    pub fn with_layers(mut self, generation: u64) -> Self {
        self.layers = generation;
        self
    }
    pub fn with_theme(mut self, theme: PageTheme) -> Self {
        self.theme = theme;
        self
    }
    fn request(&self) -> RenderRequest {
        let mut req = RenderRequest::page(self.page as usize, self.scale());
        req.theme = self.theme;
        req.provisional_ok = true;
        // The viewer draws notes itself, as markers of one size at any zoom.
        req.no_zoom = false;
        match self.kind {
            TileKind::Preview => req,
            TileKind::Tile { col, row } => req.region(PixelRect::new(col as u32 * TILE, row as u32 * TILE, TILE, TILE)),
        }
    }
}

/// A rendered bitmap and where it sits on its page, in pixels at its scale.
#[derive(Debug)]
pub struct Tile {
    pub key: TileKey,
    pub bitmap: Bitmap,
    pub x: u32,
    pub y: u32,
    /// Milliseconds the render took.
    pub ms: f32,
    /// Every pixel is this colour (RGBA): `bitmap.data` is then empty, and the tile can be shown
    /// as a filled rectangle (half the tiles of a text page are blank paper).
    pub solid: Option<[u8; 4]>,
}

/// The one colour of a bitmap whose pixels are all the same.
fn solid_colour(data: &[u8]) -> Option<[u8; 4]> {
    let first: [u8; 4] = data.get(..4)?.try_into().ok()?;
    let word = u32::from_ne_bytes(first);
    // Branch-free over blocks of 64 pixels so it vectorises: a blank 512 px tile in 9 µs, not 32.
    data.as_chunks::<4>().0.chunks(64).all(|b| b.iter().fold(0, |d, p| d | (u32::from_ne_bytes(*p) ^ word)) == 0).then_some(first)
}

impl Tile {
    /// A placeholder from another scale's display list; the exact tile follows.
    pub fn provisional(&self) -> bool {
        self.bitmap.provisional
    }
}

#[derive(Clone)]
pub struct TileJob {
    pub doc: Document,
    pub key: TileKey,
}

#[derive(Clone, Copy, Debug, Default, PartialEq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize))]
pub struct CacheStats {
    pub bytes: usize,
    pub budget: usize,
    pub entries: usize,
    pub rendered: u64,
    pub evicted: u64,
    pub queued: usize,
    pub in_flight: usize,
}

struct Entry {
    tile: Arc<Tile>,
    tick: u64,
}

struct State {
    #[cfg(not(feature = "threads"))]
    last_preview: Option<(u64, PageTheme)>,
    queue: VecDeque<TileJob>,
    /// Wanted jobs skipped while higher-priority wanted entries already fill `budget`;
    /// moved back to `queue` as soon as `take`, `forget*`, or `set_budget` frees room.
    deferred: Vec<TileJob>,
    in_flight: HashMap<TileKey, CancelToken>,
    cache: HashMap<TileKey, Entry>,
    /// Keys from the latest `want`, mapped to priority rank (0 = highest priority).
    wanted: HashMap<TileKey, usize>,
    /// Documents referenced by `wanted`, kept so bystander-evicted wanted keys can move to
    /// `deferred` and resume as soon as room opens up.
    docs: HashMap<u64, Document>,
    /// Wanted keys whose rendered bitmap did not fit behind higher-priority wanted entries
    /// in `budget`, mapped to their last rendered `byte_len`.
    overflow: HashMap<TileKey, usize>,
    failed: HashSet<TileKey>,
    /// Number of `notify` callbacks currently executing outside the state lock; counted in
    /// `busy()` so `wait_idle()` never returns before a landed tile's notification runs.
    notifying: usize,
    bytes: usize,
    budget: usize,
    tick: u64,
    rendered: u64,
    evicted: u64,
    shutdown: bool,
}

impl State {
    /// The first queued job whose tile isn't being drawn (`only`: that job, if it's first),
    /// taken off the queue and marked in flight. A tile asked for again while its cancelled
    /// render still runs waits in the queue until that render ends: two renders of one tile
    /// would share its in-flight entry, and the cancelled one would drop the other's.
    fn start(&mut self, only: Option<TileKey>) -> Option<(TileJob, CancelToken)> {
        let at = match only {
            Some(k) => (self.queue.front()?.key == k && !self.in_flight.contains_key(&k)).then_some(0)?,
            None => self.queue.iter().position(|j| !self.in_flight.contains_key(&j.key))?,
        };
        let job = self.queue.remove(at)?;
        let cancel = CancelToken::new();
        self.in_flight.insert(job.key, cancel.clone());
        Some((job, cancel))
    }

    /// Whether a queued job can start now (see `start`).
    #[cfg(feature = "threads")]
    fn startable(&self) -> bool {
        self.queue.iter().any(|j| !self.in_flight.contains_key(&j.key))
    }

    /// Bytes committed to higher-priority wanted entries (`r < rank`): both those currently
    /// cached and previously overflowed ones already queued or rendering again.
    fn higher_wanted_bytes(&self, rank: usize) -> usize {
        let mut total = 0usize;
        for (k, e) in &self.cache {
            if self.wanted.get(k).is_some_and(|&r| r < rank) {
                total = total.saturating_add(e.tile.bitmap.byte_len());
            }
        }
        for (k, &len) in &self.overflow {
            if self.cache.contains_key(k) {
                continue;
            }
            if !self.wanted.get(k).is_some_and(|&r| r < rank) {
                continue;
            }
            let active = self.in_flight.get(k).is_some_and(|c| !c.is_cancelled()) || self.queue.iter().any(|q| q.key == *k);
            if active {
                total = total.saturating_add(len);
            }
        }
        total
    }

    fn evict(&mut self, keep_single_wanted: bool) {
        while self.bytes > self.budget {
            // Evict unwanted entries before wanted ones so stale off-screen previews cannot
            // crowd out the view's active tiles into a redraw loop. Among unwanted entries,
            // sharp tiles still go before previews to preserve scroll-back fallbacks. Only when
            // wanted entries alone exceed the budget do we drop the lowest-priority ones first.
            // Zero-byte solid tiles free no budget and are left in place.
            let mut non_empty = 0usize;
            let mut victim = None;
            for (k, e) in &self.cache {
                if e.tile.bitmap.byte_len() == 0 {
                    continue;
                }
                non_empty += 1;
                let score = match self.wanted.get(k).copied() {
                    None => (false, matches!(k.kind, TileKind::Preview), Reverse(0), e.tick),
                    Some(rank) => (true, false, Reverse(rank), e.tick),
                };
                if victim.is_none_or(|(_, best)| score < best) {
                    victim = Some((*k, score));
                }
            }
            let Some((k, _)) = victim else { break };
            // Keep a single wanted tile that just landed so a caller can still consume it even
            // when its bitmap alone exceeds a tiny budget.
            if keep_single_wanted && non_empty == 1 && self.wanted.contains_key(&k) {
                break;
            }
            if let Some(e) = self.cache.remove(&k) {
                let len = e.tile.bitmap.byte_len();
                self.bytes -= len;
                self.evicted += 1;
                if self.wanted.contains_key(&k) {
                    self.overflow.insert(k, len);
                    if let Some(doc) = self.docs.get(&k.doc)
                        && !self.deferred.iter().any(|j| j.key == k)
                    {
                        self.deferred.push(TileJob { doc: doc.clone(), key: k });
                    }
                }
                #[cfg(target_arch = "wasm32")]
                if let Ok(tile) = Arc::try_unwrap(e.tile) {
                    crate::hayro::raster::recycle(tile.bitmap.data);
                }
            }
        }
    }

    /// Re-queues deferred wanted jobs that now fit in `budget` behind higher-priority wanted
    /// entries currently cached, queued, or in flight.
    fn requeue_deferred(&mut self) -> bool {
        if self.deferred.is_empty() || self.budget == 0 {
            return false;
        }
        let mut deferred = std::mem::take(&mut self.deferred);
        deferred.sort_by_key(|j| self.wanted.get(&j.key).copied().unwrap_or(usize::MAX));
        let mut woke = false;
        for j in deferred {
            let Some(&rank) = self.wanted.get(&j.key) else { continue };
            if self.failed.contains(&j.key)
                || self.cache.get(&j.key).is_some_and(|e| !e.tile.provisional())
                || self.in_flight.get(&j.key).is_some_and(|c| !c.is_cancelled())
                || self.queue.iter().any(|q| q.key == j.key)
            {
                continue;
            }
            let need = self.overflow.get(&j.key).copied().unwrap_or(1);
            let base = self.higher_wanted_bytes(rank);
            if base == 0 || base.saturating_add(need) <= self.budget {
                self.queue.push_back(j);
                woke = true;
            } else {
                self.deferred.push(j);
            }
        }
        woke
    }
}

type Notify = Arc<dyn Fn() + Send + Sync>;

/// Runs a piece of work soon, after the current call returns: how tiles get drawn without the
/// `threads` feature. The app passes its UI framework's task queue, so a tile at a time is drawn
/// between frames.
#[cfg(not(feature = "threads"))]
pub type Spawn = Arc<dyn Fn(Box<dyn FnOnce() + Send>) + Send + Sync>;

struct Shared {
    state: Mutex<State>,
    work: Condvar,
    notify: Mutex<Option<Notify>>,
    #[cfg(not(feature = "threads"))]
    spawn: Mutex<Option<Spawn>>,
    /// A step is queued with the spawner (one at a time).
    #[cfg(not(feature = "threads"))]
    stepping: std::sync::atomic::AtomicBool,
}

/// Renders tiles on background threads into a bounded cache.
pub struct PageRenderer {
    shared: Arc<Shared>,
    #[cfg(feature = "threads")]
    threads: Vec<std::thread::JoinHandle<()>>,
}

impl PageRenderer {
    /// `threads` workers (0 picks from the core count), `budget` bytes of cached pixels.
    pub fn new(threads: usize, budget: usize) -> Self {
        #[cfg(feature = "threads")]
        let threads = if threads == 0 {
            std::thread::available_parallelism().map(|n| n.get().saturating_sub(2)).unwrap_or(4).clamp(2, 8)
        } else {
            threads
        };
        let shared = Arc::new(Shared {
            state: Mutex::new(State {
                #[cfg(not(feature = "threads"))]
                last_preview: None,
                queue: VecDeque::new(),
                deferred: Vec::new(),
                in_flight: HashMap::new(),
                cache: HashMap::new(),
                wanted: HashMap::new(),
                docs: HashMap::new(),
                overflow: HashMap::new(),
                failed: HashSet::new(),
                notifying: 0,
                bytes: 0,
                budget,
                tick: 0,
                rendered: 0,
                evicted: 0,
                shutdown: false,
            }),
            work: Condvar::new(),
            notify: Mutex::new(None),
            #[cfg(not(feature = "threads"))]
            spawn: Mutex::new(None),
            #[cfg(not(feature = "threads"))]
            stepping: std::sync::atomic::AtomicBool::new(false),
        });
        #[cfg(not(feature = "threads"))]
        {
            let _ = threads;
            Self { shared }
        }
        #[cfg(feature = "threads")]
        let threads = (0..threads)
            .map(|i| {
                let shared = shared.clone();
                std::thread::Builder::new().name(format!("page-render-{i}")).spawn(move || worker(shared)).expect("spawn render worker")
            })
            .collect();
        #[cfg(feature = "threads")]
        Self { shared, threads }
    }

    /// Without the `threads` feature: where tiles get drawn, a tile per piece of work (see
    /// [`Spawn`]). Until it's set, tiles are drawn when they're wanted, on the calling thread.
    #[cfg(not(feature = "threads"))]
    pub fn set_spawner(&self, f: impl Fn(Box<dyn FnOnce() + Send>) + Send + Sync + 'static) {
        *self.shared.spawn.lock().unwrap() = Some(Arc::new(f));
    }

    /// With the `threads` feature (turned on by another crate that wants it) tiles are drawn on
    /// the renderer's own threads: nothing to set.
    #[cfg(feature = "threads")]
    pub fn set_spawner(&self, _f: impl Fn(Box<dyn FnOnce() + Send>) + Send + Sync + 'static) {}

    /// Called from a worker thread whenever a tile lands (wake the UI here).
    pub fn set_notify(&self, f: impl Fn() + Send + Sync + 'static) {
        *self.shared.notify.lock().unwrap() = Some(Arc::new(f));
    }

    /// The tile couldn't be drawn (an error, or a panic in the engine): it isn't asked for again.
    pub fn failed(&self, key: &TileKey) -> bool {
        self.shared.state.lock().unwrap().failed.contains(key)
    }

    /// A cached tile, marked as recently used.
    pub fn get(&self, key: &TileKey) -> Option<Arc<Tile>> {
        let mut s = self.shared.state.lock().unwrap();
        s.tick += 1;
        let tick = s.tick;
        s.cache.get_mut(key).map(|e| {
            e.tick = tick;
            e.tile.clone()
        })
    }

    pub fn has(&self, key: &TileKey) -> bool {
        self.shared.state.lock().unwrap().cache.contains_key(key)
    }

    /// Takes a cached tile out of the cache for a view that shows it: its pixels move to the
    /// view instead of being copied, and `put` gives them back when the view lets go. (Copied
    /// only when someone holds the tile from `get` right now.)
    fn wake(&self) {
        self.shared.work.notify_all();
        #[cfg(not(feature = "threads"))]
        kick(&self.shared);
    }

    pub fn take(&self, key: &TileKey) -> Option<Tile> {
        let (tile, woke) = {
            let mut s = self.shared.state.lock().unwrap();
            let e = s.cache.remove(key)?;
            s.bytes -= e.tile.bitmap.byte_len();
            let woke = s.requeue_deferred();
            (e.tile, woke)
        };
        if woke {
            self.wake();
        }
        Some(Arc::try_unwrap(tile).unwrap_or_else(|t| Tile { key: t.key, bitmap: t.bitmap.clone(), x: t.x, y: t.y, ms: t.ms, solid: t.solid }))
    }

    /// Gives back a tile `take` lent a view: `lent` with its pixels `data`, under `key` (the
    /// view's: an edit may have renumbered its document since). Dropped when the cache has the
    /// tile again (rendered meanwhile), or its pixels didn't come back whole.
    pub fn put(&self, key: TileKey, lent: &Tile, data: Vec<u8>) {
        if lent.solid.is_none() && data.len() != lent.bitmap.width as usize * lent.bitmap.height as usize * 4 {
            return;
        }
        let mut s = self.shared.state.lock().unwrap();
        if s.cache.contains_key(&key) {
            return;
        }
        s.tick += 1;
        s.bytes += data.len();
        let tick = s.tick;
        let tile = Tile { key, bitmap: Bitmap { data, ..lent.bitmap.clone() }, x: lent.x, y: lent.y, ms: lent.ms, solid: lent.solid };
        s.cache.insert(key, Entry { tile: Arc::new(tile), tick });
        s.evict(false);
        if s.cache.contains_key(&key) {
            s.overflow.remove(&key);
        }
    }

    /// Replace the queue with `jobs` (highest priority first). Jobs already cached or in
    /// flight are skipped; in-flight jobs no longer wanted are told to cancel. A job whose
    /// render was told to cancel (scrolled away and back before it noticed) is queued again: that
    /// render ends without pixels. Cached entries for these jobs are kept out of eviction.
    pub fn want(&self, jobs: Vec<TileJob>) {
        let mut guard = self.shared.state.lock().unwrap();
        let s = &mut *guard;
        // With no workers a queued preview lands several browser frames after the paper
        // changes. On a switch, draw just the leading visible preview in the same turn.
        #[cfg(not(feature = "threads"))]
        let switching = jobs.first().filter(|j| j.key.kind == TileKind::Preview).and_then(|j| {
            let (doc, theme) = s.last_preview.replace((j.key.doc, j.key.theme))?;
            (doc == j.key.doc && theme != j.key.theme).then_some(j.key)
        });
        s.wanted.clear();
        s.docs.clear();
        s.deferred.clear();
        s.tick += 1;
        let tick = s.tick;
        let mut queue = std::mem::take(&mut s.queue);
        queue.clear();
        let mut redo = Vec::new();
        let mut higher_bytes = 0usize;
        for j in jobs {
            let rank = s.wanted.len();
            if s.wanted.contains_key(&j.key) {
                continue;
            }
            s.wanted.insert(j.key, rank);
            s.docs.entry(j.key.doc).or_insert_with(|| j.doc.clone());
            let cached = s.cache.get_mut(&j.key).map(|e| {
                e.tick = tick;
                (e.tile.bitmap.byte_len(), !e.tile.provisional())
            });
            if let Some((len, exact)) = cached {
                higher_bytes = higher_bytes.saturating_add(len);
                let drawing = s.in_flight.get(&j.key).is_some_and(|c| !c.is_cancelled());
                if exact || drawing || s.failed.contains(&j.key) {
                    continue;
                }
                // Provisional tiles are asked for again, after every tile without pixels: the exact
                // one records the page, and the workers asking for it wait on that.
                redo.push(j);
                continue;
            }
            let drawing = s.in_flight.get(&j.key).is_some_and(|c| !c.is_cancelled());
            if drawing {
                if let Some(&need) = s.overflow.get(&j.key) {
                    higher_bytes = higher_bytes.saturating_add(need);
                }
                continue;
            }
            if s.failed.contains(&j.key) {
                continue;
            }
            if let Some(&need) = s.overflow.get(&j.key) {
                if higher_bytes > 0 && higher_bytes.saturating_add(need) > s.budget {
                    s.deferred.push(j);
                    continue;
                }
                higher_bytes = higher_bytes.saturating_add(need);
            }
            queue.push_back(j);
        }
        if !s.in_flight.is_empty() {
            for (k, c) in &s.in_flight {
                if !s.wanted.contains_key(k) {
                    c.cancel();
                }
            }
        }
        s.overflow.retain(|k, _| s.wanted.contains_key(k));
        queue.extend(redo);
        s.queue = queue;
        #[cfg(not(feature = "threads"))]
        let preview = s.queue.front().filter(|j| switching == Some(j.key)).map(|j| (j.doc.clone(), j.key));
        if s.queue.is_empty() {
            return;
        }
        drop(guard);
        #[cfg(not(feature = "threads"))]
        if let Some((doc, key)) = preview
            && let Ok(size) = doc.page_size(key.page as usize)
            && size.w.max(size.h) * key.scale() <= 1024.0
            && let Some((job, cancel)) = next_job(&self.shared, Some(key))
        {
            draw(&self.shared, job, cancel);
        }
        self.shared.work.notify_all();
        #[cfg(not(feature = "threads"))]
        kick(&self.shared);
    }

    /// Drop everything cached or queued for a document (its tab closed).
    pub fn forget(&self, doc: u64) {
        let woke = {
            let mut s = self.shared.state.lock().unwrap();
            s.queue.retain(|j| j.key.doc != doc);
            s.deferred.retain(|j| j.key.doc != doc);
            s.wanted.retain(|k, _| k.doc != doc);
            s.docs.remove(&doc);
            s.overflow.retain(|k, _| k.doc != doc);
            s.failed.retain(|k| k.doc != doc);
            let keys: Vec<TileKey> = s.cache.keys().filter(|k| k.doc == doc).copied().collect();
            for k in keys {
                if let Some(e) = s.cache.remove(&k) {
                    s.bytes -= e.tile.bitmap.byte_len();
                }
            }
            s.requeue_deferred()
        };
        // Idle workers wake to drop their render caches of the closed document.
        self.shared.work.notify_all();
        #[cfg(not(feature = "threads"))]
        if woke {
            kick(&self.shared);
        }
        #[cfg(feature = "threads")]
        let _ = woke;
    }

    /// Drop the sharp tiles cached for `pages` of `doc` (another renderer draws them now);
    /// previews stay.
    pub fn forget_tiles(&self, doc: u64, pages: std::ops::Range<usize>) {
        let woke = {
            let mut s = self.shared.state.lock().unwrap();
            let matches = |k: &TileKey| k.doc == doc && pages.contains(&(k.page as usize)) && matches!(k.kind, TileKind::Tile { .. });
            s.deferred.retain(|j| !matches(&j.key));
            s.wanted.retain(|k, _| !matches(k));
            s.overflow.retain(|k, _| !matches(k));
            let keys: Vec<TileKey> = s.cache.keys().filter(|k| matches(k)).copied().collect();
            for k in keys {
                if let Some(e) = s.cache.remove(&k) {
                    s.bytes -= e.tile.bitmap.byte_len();
                }
            }
            s.requeue_deferred()
        };
        if woke {
            self.wake();
        }
    }

    /// Drop the sharp tiles cached for `doc` at scales other than `keep` (quantized): the view
    /// is sharp at a new zoom, and the old zoom's tiles would only hold memory until the budget
    /// pushed them out. Previews stay.
    pub fn forget_other_scales(&self, doc: u64, keep: &[u32]) {
        let woke = {
            let mut s = self.shared.state.lock().unwrap();
            let matches = |k: &TileKey| k.doc == doc && matches!(k.kind, TileKind::Tile { .. }) && !keep.contains(&k.scale_q);
            s.deferred.retain(|j| !matches(&j.key));
            s.wanted.retain(|k, _| !matches(k));
            s.overflow.retain(|k, _| !matches(k));
            let keys: Vec<TileKey> = s.cache.keys().filter(|k| matches(k)).copied().collect();
            for k in keys {
                if let Some(e) = s.cache.remove(&k) {
                    s.bytes -= e.tile.bitmap.byte_len();
                }
            }
            s.requeue_deferred()
        };
        if woke {
            self.wake();
        }
    }

    /// Drop cached custom-colour tiles for `doc` other than `keep` while the custom colour
    /// editor is scrubbed, so stale colour variants do not crowd the cache.
    pub fn forget_other_custom_themes(&self, doc: u64, keep: PageTheme) {
        let woke = {
            let mut s = self.shared.state.lock().unwrap();
            let matches = |k: &TileKey| k.doc == doc && k.theme.is_custom() && k.theme != keep;
            s.deferred.retain(|j| !matches(&j.key));
            s.wanted.retain(|k, _| !matches(k));
            s.overflow.retain(|k, _| !matches(k));
            let keys: Vec<TileKey> = s.cache.keys().filter(|k| matches(k)).copied().collect();
            for k in keys {
                if let Some(e) = s.cache.remove(&k) {
                    s.bytes -= e.tile.bitmap.byte_len();
                }
            }
            s.requeue_deferred()
        };
        if woke {
            self.wake();
        }
    }

    /// Drop cached tiles that are not wanted by the view and not on `keep` pages until the
    /// cache holds `target_bytes` bytes or fewer, and return the bytes freed. The active
    /// budget, `wanted` and `keep` entries are left untouched, so visible pages stay resident
    /// and the next passive sync redraws nothing.
    pub fn trim_to(&self, target_bytes: usize, keep: &[(u64, std::ops::Range<usize>)]) -> usize {
        let mut removed = Vec::new();
        let mut freed = 0usize;
        {
            let mut s = self.shared.state.lock().unwrap();
            while s.bytes > target_bytes {
                let wanted = &s.wanted;
                let victim = s
                    .cache
                    .iter()
                    .filter(|(k, e)| {
                        e.tile.bitmap.byte_len() > 0
                            && !wanted.contains_key(*k)
                            && !keep.iter().any(|(d, r)| *d == k.doc && r.contains(&(k.page as usize)))
                    })
                    .min_by_key(|(k, e)| (matches!(k.kind, TileKind::Preview), e.tick))
                    .map(|(k, _)| *k);
                let Some(k) = victim else { break };
                if let Some(e) = s.cache.remove(&k) {
                    let len = e.tile.bitmap.byte_len();
                    s.bytes -= len;
                    s.evicted += 1;
                    freed = freed.saturating_add(len);
                    removed.push(e.tile);
                }
            }
        }
        // Pixels are dropped outside the state lock (and recycled on the browser build).
        for tile in removed {
            #[cfg(target_arch = "wasm32")]
            if let Ok(tile) = Arc::try_unwrap(tile) {
                crate::hayro::raster::recycle(tile.bitmap.data);
            }
            #[cfg(not(target_arch = "wasm32"))]
            drop(tile);
        }
        freed
    }

    /// Document `old` gives way to `new` (an edit's preview): what was rendered for its pages
    /// `(old_page, new_page)` is kept under the new document, the rest is dropped. Work queued
    /// for `old` is dropped (the view asks again). A tile's `key` stays the one it was
    /// rendered for.
    pub fn replace_doc(&self, old: u64, new: u64, pages: &[(usize, usize)]) {
        let woke = {
            let mut s = self.shared.state.lock().unwrap();
            s.queue.retain(|j| j.key.doc != old);
            s.deferred.retain(|j| j.key.doc != old);
            s.wanted.retain(|k, _| k.doc != old);
            s.docs.remove(&old);
            s.overflow.retain(|k, _| k.doc != old);
            // Index the small resident set, not every page of a long document. A page
            // may map to several destinations (duplicate) or move within the same id.
            let mut resident: HashMap<u32, Vec<(TileKey, Entry)>> = HashMap::new();
            let mut removed = 0;
            for (k, e) in s.cache.extract_if(|k, _| k.doc == old) {
                removed += e.tile.bitmap.byte_len();
                resident.entry(k.page).or_default().push((k, e));
            }
            s.bytes -= removed;
            for &(from, to) in pages {
                let Some(entries) = resident.get(&(from as u32)) else { continue };
                for &(key, ref e) in entries {
                    let k = TileKey { doc: new, page: to as u32, ..key };
                    s.bytes += e.tile.bitmap.byte_len();
                    if let Some(replaced) = s.cache.insert(k, Entry { tile: e.tile.clone(), tick: e.tick }) {
                        s.bytes -= replaced.tile.bitmap.byte_len();
                    }
                }
            }
            s.evict(false);
            s.failed.retain(|k| k.doc != old);
            s.requeue_deferred()
        };
        if woke {
            self.wake();
        }
    }

    pub fn set_budget(&self, bytes: usize) {
        let woke = {
            let mut s = self.shared.state.lock().unwrap();
            let grew = bytes > s.budget;
            s.budget = bytes;
            s.evict(false);
            if grew { s.requeue_deferred() } else { false }
        };
        if woke {
            self.wake();
        }
    }

    pub fn stats(&self) -> CacheStats {
        let s = self.shared.state.lock().unwrap();
        CacheStats {
            bytes: s.bytes,
            budget: s.budget,
            entries: s.cache.len(),
            rendered: s.rendered,
            evicted: s.evicted,
            queued: s.queue.len(),
            in_flight: s.in_flight.len(),
        }
    }

    /// Block until the queue drains or `timeout` passes (headless snapshots, tests, CLI).
    pub fn wait_idle(&self, timeout: std::time::Duration) -> bool {
        let t0 = crate::par::Instant::now();
        // No workers: the queue is drawn here.
        #[cfg(not(feature = "threads"))]
        while let Some((job, cancel)) = next_job(&self.shared, None) {
            draw(&self.shared, job, cancel);
        }
        while self.busy() {
            if t0.elapsed() > timeout {
                return false;
            }
            std::thread::sleep(std::time::Duration::from_millis(2));
        }
        true
    }

    /// True while there is queued, running, or notifying work.
    pub fn busy(&self) -> bool {
        let s = self.shared.state.lock().unwrap();
        !s.queue.is_empty() || !s.in_flight.is_empty() || s.notifying > 0
    }
}

impl Drop for PageRenderer {
    fn drop(&mut self) {
        self.shared.state.lock().unwrap().shutdown = true;
        self.shared.work.notify_all();
        #[cfg(feature = "threads")]
        for t in self.threads.drain(..) {
            let _ = t.join();
        }
    }
}

#[cfg(feature = "threads")]
fn worker(shared: Arc<Shared>) {
    crate::memtag::set(crate::memtag::Tag::Render);
    loop {
        let (job, cancel) = {
            let mut s = shared.state.lock().unwrap();
            loop {
                if s.shutdown {
                    return;
                }
                if let Some(started) = s.start(None) {
                    break started;
                }
                // Idle: let go of closed documents' render caches (`forget` wakes us for it).
                drop(s);
                crate::hayro::raster::trim_thread_caches();
                s = shared.state.lock().unwrap();
                if s.shutdown || s.startable() {
                    continue;
                }
                s = shared.work.wait(s).unwrap();
            }
        };
        draw(&shared, job, cancel);
    }
}

/// Whether a job's layers moved since it was asked for: a toggle makes its pixels wrong.
fn stale(job: &TileJob) -> bool {
    job.doc.has_ocgs() && job.key.layers != job.doc.layer_generation()
}

/// Draws one job into the cache and tells the UI when it lands.
fn draw(shared: &Shared, job: TileJob, cancel: CancelToken) {
    if stale(&job) {
        shared.state.lock().unwrap().in_flight.remove(&job.key);
        return;
    }
    let t0 = crate::par::Instant::now();
    let mut req = job.key.request();
    // A tile that already has a placeholder waits for the exact one.
    req.provisional_ok = !shared.state.lock().unwrap().cache.contains_key(&job.key);
    let result = job.doc.render(&req, &cancel).map(|mut bitmap| {
        let solid = solid_colour(&bitmap.data);
        if solid.is_some() {
            #[cfg(target_arch = "wasm32")]
            crate::hayro::raster::recycle(std::mem::take(&mut bitmap.data));
            #[cfg(not(target_arch = "wasm32"))]
            { bitmap.data = Vec::new(); }
        }
        (bitmap, solid)
    });
    let ms = t0.elapsed().as_secs_f32() * 1000.0;
    let landed = {
        let mut s = shared.state.lock().unwrap();
        s.in_flight.remove(&job.key);
        // A toggle while the page was drawn: its pixels are the old state's, so drop them (the
        // view asks again with the new generation).
        if stale(&job) {
            return;
        }
        match result {
            Ok((bitmap, solid)) => {
                let provisional = bitmap.provisional;
                // A cancelled render that finished anyway: the tile asked for again is here.
                if !provisional && cancel.is_cancelled() {
                    s.queue.retain(|j| j.key != job.key);
                }
                let (x, y) = match job.key.kind {
                    TileKind::Preview => (0, 0),
                    TileKind::Tile { col, row } => (col as u32 * TILE, row as u32 * TILE),
                };
                s.tick += 1;
                s.rendered += 1;
                s.bytes += bitmap.byte_len();
                let tick = s.tick;
                if let Some(old) = s.cache.insert(job.key, Entry { tile: Arc::new(Tile { key: job.key, bitmap, x, y, ms, solid }), tick }) {
                    s.bytes -= old.tile.bitmap.byte_len();
                }
                s.evict(true);
                let kept = s.cache.contains_key(&job.key);
                if kept {
                    s.overflow.remove(&job.key);
                    // A placeholder: the exact tile goes to the back of the queue, after the
                    // other placeholders.
                    if provisional && s.wanted.contains_key(&job.key) && !s.queue.iter().any(|j| j.key == job.key) {
                        s.queue.push_back(job.clone());
                        shared.work.notify_one();
                    }
                    s.notifying += 1;
                }
                kept
            }
            Err(e) if e.kind == crate::error::ErrorKind::Cancelled => false,
            Err(_) => {
                s.failed.insert(job.key);
                s.queue.retain(|j| j.key != job.key);
                s.deferred.retain(|j| j.key != job.key);
                false
            }
        }
    };
    if landed {
        struct Done<'a>(&'a Shared);
        impl Drop for Done<'_> {
            fn drop(&mut self) {
                self.0.state.lock().unwrap().notifying -= 1;
            }
        }
        let _done = Done(shared);
        if let Some(n) = shared.notify.lock().unwrap().clone() {
            n();
        }
    }
}

/// The next job, marked in flight.
#[cfg(not(feature = "threads"))]
fn next_job(shared: &Shared, only: Option<TileKey>) -> Option<(TileJob, CancelToken)> {
    shared.state.lock().unwrap().start(only)
}

/// Queues a step with the spawner unless one is queued; with no spawner, draws the queue now.
#[cfg(not(feature = "threads"))]
fn kick(shared: &Arc<Shared>) {
    use std::sync::atomic::Ordering;
    let spawn = shared.spawn.lock().unwrap().clone();
    let Some(spawn) = spawn else {
        while let Some((job, cancel)) = next_job(shared, None) {
            draw(shared, job, cancel);
        }
        return;
    };
    if !shared.stepping.swap(true, Ordering::AcqRel) {
        let shared = shared.clone();
        spawn(Box::new(move || step(shared)));
    }
}

/// One tile, then the next step queued while there's more: frames and input get their turn
/// between tiles.
#[cfg(not(feature = "threads"))]
fn step(shared: Arc<Shared>) {
    use std::sync::atomic::Ordering;
    shared.stepping.store(false, Ordering::Release);
    if shared.state.lock().unwrap().shutdown {
        return;
    }
    match next_job(&shared, None) {
        Some((job, cancel)) => {
            draw(&shared, job, cancel);
            if shared.state.lock().unwrap().queue.is_empty() {
                crate::hayro::raster::trim_thread_caches();
            } else {
                kick(&shared);
            }
        }
        // Idle: let go of closed documents' render caches.
        None => crate::hayro::raster::trim_thread_caches(),
    }
}
