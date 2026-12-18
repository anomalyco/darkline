//! GPU page drawing (cargo feature `gpu`; on unless `READER_GPU=0`).
//!
//! The GPU pipelines build on a worker from the first frame, through a pipeline cache saved in the
//! cache folder (milliseconds when it's valid); building them during AppKit's launch instead put
//! the window on screen ~10 ms later. A window's first view is drawn as the CPU path draws it:
//! boot renders its CPU tiles, nothing waits, and its scenes are recorded once it is sharp. The
//! first page drawn on the GPU in the first frame (with the pipelines built during launch) put
//! the window on screen 10-20 ms later on every document and a scan's sharp page 100 ms later;
//! recording a map's scene beside its CPU tiles made both them and the window later, and its
//! tiles still came first. Once the pipelines are in, the GPU draws the scenes it has over the
//! tiles, and the window settles on the GPU when every page on screen has one (tiles never give
//! way to a preview), dropping what only the CPU drew for them. Headless,
//! the first frame waits up to `FIRST_WAIT` for the pipelines (a snapshot until they are built)
//! and draws on the GPU; when they aren't ready (first run, an update, an evicted OS shader cache)
//! CPU tiles draw until they are.
//!
//! Pages with a display list are encoded once (`reader-render-gpu`) on background threads and
//! drawn by the GPU inside Rune's frame, at whatever size they are shown: a pinch redraws them
//! sharp every frame instead of scaling tiles. Pages the core can't record (soft masks,
//! pattern stencils) keep the CPU tiles, as does everything when the GPU path fails.

pub use imp::*;

#[cfg(feature = "gpu")]
mod gate;

#[cfg(feature = "gpu")]
mod imp {
    use super::gate;
    use crate::app::App;
    use crate::brand;
    use reader_core::display::ListOptions;
    use reader_core::{CancelToken, Document, PixelRect, RenderRequest, TileKey};
    use reader_render_gpu::{Clip, Gpu, PageScene, Placement, Presenter, Renderer, target_texture, wgpu};
    use rune::{El, Waker};
    use std::collections::{HashMap, HashSet};
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::{Arc, Condvar, Mutex};
    use reader_core::display::vello_cpu::kurbo::Affine;
    use reader_core::display::vello_cpu::peniko::Color;

    /// Effect slot tags: `MARK | page`.
    const MARK: u32 = 0x7000_0000;
    /// Scenes record at most at this scale: vectors stay sharp past it, images stop gaining
    /// detail (and a page past 65 k pixels can't be recorded).
    const MAX_SCALE: f32 = 8.0;
    /// Scenes kept, most recently wanted first.
    const KEEP: usize = 24;
    const WORKERS: usize = 2;

    /// The GPU path failed (no adapter, shaders that don't build): pages fall back to tiles.
    static FAILED: AtomicBool = AtomicBool::new(false);

    pub fn enabled() -> bool {
        std::env::var(brand::env_var("GPU")).map_or(true, |v| v != "0")
    }

    /// The saved pipeline cache.
    fn cache_file() -> Option<std::path::PathBuf> {
        Some(crate::app::app_dirs()?.cache().join("gpu-pipelines.bin"))
    }

    /// The saved cache's first bytes: what it is and which build wrote it.
    const MAGIC: &[u8; 8] = b"DRGPUPC1";

    /// The build a cache belongs to: another version or architecture starts afresh.
    fn build_id() -> String {
        format!("{} {}", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH)
    }

    /// The saved pipeline cache's bytes, for the device (`create_pipeline_cache` is unsafe:
    /// drivers don't promise to parse damaged data safely). Only a file this build wrote, intact:
    /// `MAGIC`, the build's id (length-prefixed), the BLAKE3 hash of both and the data, the data.
    /// Anything else is ignored, and the pipelines compiled afresh.
    fn load_cache(file: &std::path::Path) -> Option<Vec<u8>> {
        let b = std::fs::read(file).ok()?;
        let rest = b.strip_prefix(MAGIC.as_slice())?;
        let (len, rest) = rest.split_first_chunk::<2>()?;
        let (id, rest) = rest.split_at_checked(u16::from_le_bytes(*len) as usize)?;
        let (sum, data) = rest.split_first_chunk::<32>()?;
        if id != build_id().as_bytes() {
            return None;
        }
        let mut h = blake3::Hasher::new();
        h.update(&b[..MAGIC.len() + 2 + id.len()]);
        h.update(data);
        (h.finalize() == blake3::Hash::from(*sum)).then(|| data.to_vec())
    }

    /// Save a pipeline cache's bytes for the next run, as `load_cache` reads them: in a folder of
    /// this user's own, a new 0600 file renamed into place (reader_core::private).
    fn save_cache(file: &std::path::Path, data: &[u8]) {
        let id = build_id();
        let mut out = Vec::with_capacity(MAGIC.len() + 2 + id.len() + 32 + data.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&(id.len() as u16).to_le_bytes());
        out.extend_from_slice(id.as_bytes());
        let mut h = blake3::Hasher::new();
        h.update(&out);
        h.update(data);
        out.extend_from_slice(h.finalize().as_bytes());
        out.extend_from_slice(data);
        if let Some(dir) = file.parent()
            && reader_core::private::dir(dir).is_ok()
        {
            let _ = reader_core::private::write(file, &out);
        }
    }

    /// A GPU found slower than CPU tiles (`gate.rs`), by adapter, backend and driver: once that
    /// has happened on two launches, later ones don't build its renderer (pipelines and buffers,
    /// ~130 MB on an Intel UHD 620) for a while. A new driver or another GPU is tried again;
    /// `READER_GPU=1` tries it anyway.
    fn slow_file() -> Option<std::path::PathBuf> {
        Some(crate::app::app_dirs()?.cache().join("gpu-slow.txt"))
    }

    fn now_secs() -> u64 {
        rune::time::system_now().duration_since(rune::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }

    fn remembered(p: &std::path::Path) -> Option<gate::Memory> {
        std::fs::read_to_string(p).ok().and_then(|s| gate::Memory::parse(&s))
    }

    fn remember(p: &std::path::Path, m: &gate::Memory) {
        // As the pipeline cache: a folder of this user's own, a new 0600 file.
        if p.parent().is_some_and(|d| reader_core::private::dir(d).is_ok()) {
            let _ = reader_core::private::write(p, m.write().as_bytes());
        }
    }

    /// Whether this launch skips the GPU on adapter `id` (`gate::Memory::at_launch`), counting it.
    fn skip_at_launch(id: &str) -> bool {
        let Some(p) = slow_file().filter(|_| gate::ENABLED) else { return false };
        let (skip, write) = gate::Memory::at_launch(remembered(&p).as_ref(), id, now_secs());
        if let Some(m) = write {
            remember(&p, &m);
        }
        skip
    }

    fn adapter_id(f: &rune::Frame<'_, App>) -> Option<String> {
        let i = f.adapter()?.get_info();
        Some(format!("{} {:?} {} {}", i.name, i.backend, i.driver, i.driver_info).trim().to_string())
    }

    /// How long a headless run's first frame waits for the pipelines (from a valid cache they take
    /// 5-8 ms).
    const FIRST_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

    /// The scale a page's scene records at for render scale `rs`.
    pub fn scene_scale(rs: f32) -> f32 {
        TileKey::quantize(rs.min(MAX_SCALE)) as f32 / 256.0
    }

    /// Whether pages draw on the GPU yet.
    const UNDECIDED: u8 = 0;
    const CPU_FOR_NOW: u8 = 1;
    const READY: u8 = 2;
    /// A window's renderer is in: the GPU draws the scenes it has over CPU tiles, which go on
    /// being made, until every page on screen has one (`Compositor::render`).
    const RACING: u8 = 3;

    #[derive(Clone, Default)]
    struct Entry {
        scene: Option<Arc<PageScene>>,
        /// The scale asked for last (built or not).
        wanted: f32,
        /// The document's layer generation `scene` was recorded for. A change makes every scene
        /// the old state's, drawn until the new ones land.
        layers: u64,
        /// The page has no list: the CPU draws it.
        cpu_only: bool,
        tick: u64,
        /// The page changed (an edit, or a layer change) since `scene` was built: it's still
        /// drawn, so the page never goes blank, until the rebuilt scene replaces it.
        stale: bool,
    }

    struct Job {
        doc: Document,
        page: usize,
        scale: f32,
        /// The layer generation the scene records, kept with it when it lands.
        layers: u64,
    }

    #[derive(Default)]
    struct State {
        map: HashMap<(u64, usize), Entry>,
        queue: Vec<Job>,
        /// Being built now: (doc, page, scale).
        building: HashSet<(u64, usize, u32)>,
        tick: u64,
        waker: Option<Waker>,
        /// Documents the GPU failed on (a frame that didn't finish, a render error): CPU tiles.
        failed: HashSet<u64>,
    }

    /// Page scenes for the GPU, built on background threads.
    pub struct Scenes {
        shared: Arc<(Mutex<State>, Condvar)>,
        landed: Arc<AtomicBool>,
        trace: bool,
        /// Headless, `UNDECIDED` until the first frame (no CPU tiles yet, previews only), then
        /// `READY`, or `CPU_FOR_NOW` while the pipelines still compile. A window starts at
        /// `CPU_FOR_NOW`, then `RACING` once the pipelines are in, then `READY`.
        ready: std::sync::atomic::AtomicU8,
        /// The builders run (from the first scene wanted, not before: none when the GPU path is off).
        started: AtomicBool,
    }

    impl Scenes {
        /// `None` unless the GPU path is switched on.
        pub fn new(trace: bool) -> Option<Self> {
            if !enabled() {
                return None;
            }
            let shared: Arc<(Mutex<State>, Condvar)> = Default::default();
            let landed = Arc::new(AtomicBool::new(false));
            let ready = if rune::is_headless() { UNDECIDED } else { CPU_FOR_NOW };
            Some(Self { shared, landed, trace, ready: std::sync::atomic::AtomicU8::new(ready), started: AtomicBool::new(false) })
        }

        fn start(&self) {
            if self.started.swap(true, Ordering::AcqRel) {
                return;
            }
            for n in 0..WORKERS {
                let (shared, landed, trace) = (self.shared.clone(), self.landed.clone(), self.trace);
                std::thread::Builder::new()
                    .name(format!("gpu-scenes-{n}"))
                    .spawn(move || worker(shared, landed, trace))
                    .expect("spawn gpu scene worker");
            }
        }

        /// Drop every scene and queued build, and wake the builders to let go of their render
        /// caches.
        fn clear(&self) {
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap();
            if st.map.is_empty() && st.queue.is_empty() {
                return;
            }
            st.map.clear();
            st.queue.clear();
            drop(st);
            cv.notify_all();
        }

        /// Pages draw on the GPU (a window has settled on it).
        pub fn on_gpu(&self) -> bool {
            self.ready.load(Ordering::Acquire) == READY
        }

        /// Every page of `pages` has its scene (or is one the CPU draws).
        fn has_all(&self, doc: u64, pages: std::ops::Range<usize>) -> bool {
            let st = self.shared.0.lock().unwrap();
            st.failed.contains(&doc) || pages.into_iter().all(|p| st.map.get(&(doc, p)).is_some_and(|e| e.cpu_only || e.scene.is_some()))
        }

        fn set_ready(&self, state: u8) {
            self.ready.store(state, Ordering::Release);
            self.landed.store(true, Ordering::Release);
            if let Some(w) = self.shared.0.lock().unwrap().waker.clone() {
                w();
            }
        }

        pub fn set_waker(&self, w: Waker) {
            self.shared.0.lock().unwrap().waker = Some(w);
        }

        /// The app's waker, saying something landed first: the poll it wakes draws a frame (a
        /// due wake alone draws only when the poll changed something).
        pub fn landed_waker(&self) -> Option<Waker> {
            let w = self.shared.0.lock().unwrap().waker.clone()?;
            let landed = self.landed.clone();
            Some(std::sync::Arc::new(move || {
                landed.store(true, Ordering::Release);
                w();
            }))
        }

        /// A scene landed since the last call.
        pub fn take_landed(&self) -> bool {
            self.landed.swap(false, Ordering::AcqRel)
        }

        /// Ask for `pages` of `doc` at render scale `scale`, in priority order; replaces what
        /// was queued. Pages keep their current scene until the new one lands.
        pub fn want(&self, doc: &Document, pages: impl IntoIterator<Item = usize>, scale: f32) {
            self.want_in(doc, pages, scale, true);
        }

        /// `want`, after what's queued: the other pane of a split. Pages the last `want` asked
        /// for stay at its scale.
        pub fn want_more(&self, doc: &Document, pages: impl IntoIterator<Item = usize>, scale: f32) {
            self.want_in(doc, pages, scale, false);
        }

        fn want_in(&self, doc: &Document, pages: impl IntoIterator<Item = usize>, scale: f32, fresh: bool) {
            // The GPU path is off for the session (it failed, was slower than CPU tiles here, or
            // was before): nothing to build, and what was built goes.
            if FAILED.load(Ordering::Relaxed) {
                self.clear();
                return;
            }
            self.start();
            let scale = scene_scale(scale);
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap();
            if fresh {
                st.tick += 1;
            }
            let tick = st.tick;
            let (id, layers) = (doc.id(), doc.layer_generation());
            // Never plan or enqueue more than KEEP scenes in one tick: evicting st.map down to
            // KEEP right after would leave queued jobs for pages already dropped from the cache.
            let mut planned = if fresh { 0 } else { st.map.values().filter(|e| e.tick == tick).count() };
            let mut queue = Vec::new();
            for page in pages {
                if planned >= KEEP {
                    break;
                }
                let building = st.building.contains(&(id, page, scale.to_bits()));
                let e = st.map.entry((id, page)).or_default();
                // A page the focused pane wants too keeps its scale: both panes draw that scene,
                // rather than each pane's want rebuilding it at its own.
                if e.tick == tick {
                    continue;
                }
                e.tick = tick;
                planned += 1;
                if e.cpu_only
                    || building
                    || (!e.stale && e.layers == layers && e.wanted == scale && e.scene.as_ref().is_some_and(|s| s.scale() == scale))
                {
                    continue;
                }
                e.wanted = scale;
                queue.push(Job { doc: doc.clone(), page, scale, layers });
            }
            if fresh {
                st.queue = queue;
            } else {
                st.queue.extend(queue);
            }
            // Forget the least recently wanted pages past the limit.
            if st.map.len() > KEEP {
                let mut ticks: Vec<((u64, usize), u64)> = st.map.iter().map(|(k, e)| (*k, e.tick)).collect();
                ticks.sort_by_key(|(_, t)| std::cmp::Reverse(*t));
                for (k, _) in ticks.into_iter().skip(KEEP) {
                    st.map.remove(&k);
                }
            }
            if self.trace && !st.queue.is_empty() {
                eprintln!("trace: gpu: want {} page scene(s) at {scale}", st.queue.len());
            }
            cv.notify_all();
        }

        /// The page's scene, when the GPU draws it. Before the first frame decides (`UNDECIDED`)
        /// pages already get their slot, so that frame can draw them once its pipelines are in.
        /// The tab's document changed (an edit, or the file reopened after a save): pages `pairs`
        /// (old page, new page) kept their content, so their scenes move to the new document and
        /// aren't built again; pages `redrawn` changed in place and keep drawing their old scene
        /// until the rebuilt one lands, swapped in one frame. The old document keeps its scenes
        /// (an undo comes back to it), until the least recently wanted go past `KEEP`.
        pub fn replace_doc(&self, old: u64, new: u64, pairs: &[(usize, usize)], redrawn: &HashSet<usize>) {
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap();
            let olds: HashMap<usize, Entry> = st.map.iter().filter(|((d, _), _)| *d == old).map(|((_, p), e)| (*p, e.clone())).collect();
            for &(p, j) in pairs {
                if let Some(e) = olds.get(&p) {
                    st.map.insert((new, j), e.clone());
                }
            }
            for &j in redrawn {
                match olds.get(&j) {
                    // A page the CPU draws (no display list) stays the CPU's: its old tiles stay up
                    // until the new ones land, as with the GPU off.
                    Some(e) if e.cpu_only => {
                        st.map.entry((new, j)).or_insert(Entry { scene: None, ..e.clone() });
                    }
                    Some(e) if e.scene.is_some() => {
                        st.map.entry((new, j)).or_insert(Entry { stale: true, ..e.clone() });
                    }
                    _ => {}
                }
            }
            st.queue.retain(|j| j.doc.id() != old);
            if st.failed.remove(&old) {
                st.failed.insert(new);
            }
            drop(st);
            cv.notify_all();
        }

        /// Drop a closed document's scenes and queued builds, and wake the builders to let go of
        /// its render caches.
        pub fn forget(&self, doc: u64) {
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap();
            st.map.retain(|(d, _), _| *d != doc);
            st.queue.retain(|j| j.doc.id() != doc);
            drop(st);
            cv.notify_all();
        }

        /// The document's layers changed: its scenes are the old state's, still drawn (so the
        /// page never goes blank) until the scenes recorded for the new state land. `want` asks
        /// for those on the next sync; queued builds of the old state go.
        pub fn invalidate_doc_layers(&self, doc: u64) {
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap();
            for ((d, _), e) in st.map.iter_mut() {
                if *d == doc && e.scene.is_some() {
                    e.stale = true;
                }
            }
            st.queue.retain(|j| j.doc.id() != doc);
            drop(st);
            cv.notify_all();
        }

        pub fn get(&self, doc: u64, page: usize) -> Option<Arc<PageScene>> {
            if FAILED.load(Ordering::Relaxed) || self.ready.load(Ordering::Acquire) == CPU_FOR_NOW {
                return None;
            }
            let st = self.shared.0.lock().unwrap();
            if st.failed.contains(&doc) {
                return None;
            }
            st.map.get(&(doc, page)).and_then(|e| e.scene.clone())
        }

        /// Whether the GPU draws this page (or will once its scene lands): the CPU skips its
        /// sharp tiles.
        pub fn draws(&self, doc: u64, page: usize) -> bool {
            if FAILED.load(Ordering::Relaxed) || matches!(self.ready.load(Ordering::Acquire), CPU_FOR_NOW | RACING) {
                return false;
            }
            let st = self.shared.0.lock().unwrap();
            !st.failed.contains(&doc) && !st.map.get(&(doc, page)).is_some_and(|e| e.cpu_only)
        }

        /// The GPU failed drawing `docs`: they draw with CPU tiles from now on.
        pub fn fail(&self, docs: &[u64], why: &str) {
            let waker = {
                let mut st = self.shared.0.lock().unwrap();
                st.failed.extend(docs.iter().copied());
                st.waker.clone()
            };
            tracing::warn!("GPU pages failed ({why}); drawing {} document(s) with the CPU", docs.len());
            self.landed.store(true, Ordering::Release);
            if let Some(w) = waker {
                w();
            }
        }

        /// The GPU was too slow drawing `pages`: they draw with CPU tiles from now on (their
        /// documents' other pages stay on the GPU).
        pub fn fail_pages(&self, pages: &[(u64, usize)], why: &str) {
            let waker = {
                let mut st = self.shared.0.lock().unwrap();
                for &p in pages {
                    let e = st.map.entry(p).or_default();
                    (e.cpu_only, e.scene) = (true, None);
                }
                st.waker.clone()
            };
            tracing::warn!("GPU pages failed ({why}); drawing {} page(s) with the CPU", pages.len());
            self.landed.store(true, Ordering::Release);
            if let Some(w) = waker {
                w();
            }
        }

        pub fn has(&self, doc: u64, page: usize) -> bool {
            self.get(doc, page).is_some()
        }

        /// Whether the GPU draws this page from the document as it is now: false while it's still
        /// the scene from before an edit or a layer change (or none yet), until the rebuilt one
        /// lands; none when the CPU draws it.
        pub fn current(&self, doc: &Document, page: usize) -> Option<bool> {
            if FAILED.load(Ordering::Relaxed) || self.ready.load(Ordering::Acquire) == CPU_FOR_NOW {
                return None;
            }
            let st = self.shared.0.lock().unwrap();
            if st.failed.contains(&doc.id()) {
                return None;
            }
            match st.map.get(&(doc.id(), page)) {
                Some(e) if e.cpu_only => None,
                Some(e) => Some(!e.stale && e.scene.is_some() && e.layers == doc.layer_generation()),
                None => Some(false),
            }
        }

        /// Nothing queued or building.
        pub fn idle(&self) -> bool {
            let st = self.shared.0.lock().unwrap();
            st.queue.is_empty() && st.building.is_empty() && !self.landed.load(Ordering::Acquire)
        }

        /// Block until nothing is queued or building (headless snapshots), at most `timeout`.
        pub fn wait_idle(&self, timeout: std::time::Duration) {
            let t = rune::time::now();
            while t.elapsed() < timeout {
                let st = self.shared.0.lock().unwrap();
                if st.queue.is_empty() && st.building.is_empty() {
                    return;
                }
                drop(st);
                std::thread::sleep(std::time::Duration::from_millis(2));
            }
        }
    }

    fn worker(shared: Arc<(Mutex<State>, Condvar)>, landed: Arc<AtomicBool>, trace: bool) {
        reader_core::memtag::set(reader_core::memtag::Tag::Scene);
        let (lock, cv) = &*shared;
        loop {
            let job = {
                let mut st = lock.lock().unwrap();
                loop {
                    if !st.queue.is_empty() {
                        let job = st.queue.remove(0);
                        st.building.insert((job.doc.id(), job.page, job.scale.to_bits()));
                        break job;
                    }
                    // Idle: let go of closed documents' render caches (`forget` wakes us).
                    drop(st);
                    reader_core::trim_thread_caches();
                    st = lock.lock().unwrap();
                    if !st.queue.is_empty() {
                        continue;
                    }
                    st = cv.wait(st).unwrap();
                }
            };
            let id = job.doc.id();
            let key = (id, job.page, job.scale.to_bits());
            let t = rune::time::now();
            let size = job.doc.page_size(job.page).map(|s| (s.w, s.h)).unwrap_or((1.0, 1.0));
            // Notes are the viewer's markers (`edit::notes`), as on the CPU tiles.
            let list = job.doc.display_list(job.page, job.scale, ListOptions { no_zoom: false, ..ListOptions::default() });
            let scene = list.as_ref().map(|l| Arc::new(PageScene::from_list(l, job.page, size)));
            // The scene holds what it draws (its images shared with the list): the list itself
            // would only be read again to encode this page at this scale, which doesn't happen.
            drop(list);
            job.doc.forget_lists(job.page..job.page + 1, true);
            if trace {
                eprintln!(
                    "trace: gpu: page {} scene at {} in {:.1} ms{}",
                    job.page + 1,
                    job.scale,
                    t.elapsed().as_secs_f64() * 1e3,
                    if scene.is_none() { " (no display list: CPU tiles)" } else { "" }
                );
            }
            let waker = {
                let mut st = lock.lock().unwrap();
                st.building.remove(&key);
                if let Some(e) = st.map.get_mut(&(id, job.page)) && job.layers >= e.layers {
                    match scene {
                        Some(s) => e.scene = Some(s),
                        // A changed page the GPU can't draw any more: CPU tiles, not its old scene.
                        None if e.stale => (e.cpu_only, e.scene) = (true, None),
                        None => e.cpu_only = true,
                    }
                    e.stale = job.layers != job.doc.layer_generation();
                    e.layers = job.layers;
                }
                st.waker.clone()
            };
            landed.store(true, Ordering::Release);
            if let Some(w) = waker {
                w();
            }
        }
    }

    /// The slot a page's GPU drawing goes in; size it like the page.
    pub fn effect(doc: u64, page: usize) -> El {
        rune::effect(MARK | page as u32).effect_data([doc as f32, page as f32, 0.0, 0.0])
    }

    struct Engine {
        gpu: Gpu,
        renderer: Renderer,
        presenter: Presenter,
        target: Option<(wgpu::Texture, wgpu::TextureView)>,
        /// What the target shows: scene and device rect per page.
        drawn: Vec<(usize, [f32; 4])>,
        /// The last render hasn't reported whether it fit.
        unchecked: bool,
        /// Frames the GPU failed (`Engine::failed`).
        stalls: u32,
        /// The work buffers hold the last render's: let go of them once a frame draws nothing new.
        busy: bool,
    }

    /// A CPU reference for a slow GPU render (`gate.rs`): the GPU's time, the share of the CPUs
    /// busy around it, and the reference's time with the share others used, once it's done.
    type Check = (std::time::Duration, f64, std::sync::mpsc::Receiver<Option<(std::time::Duration, f64)>>);

    /// Render on the CPU what the GPU just drew, as tiles would: each page's part of the view at
    /// its scale, with the tile workers' thread count, through the document's own caches (the
    /// lists it records are dropped after, as when pages settle on the GPU).
    /// How far every page moved since the target was drawn (`drawn`, scene and device rect per
    /// page), when the same pages at the same sizes all moved by it and each one's part inside the
    /// target (`w` x `h`) now was inside it then: the target already holds what shows. Rects
    /// are snapped to whole pixels, so a moving page's size and edges wander by one.
    fn moved_only(drawn: &[(usize, [f32; 4])], now: &[(usize, [f32; 4])], (w, h): (u32, u32)) -> Option<[f32; 2]> {
        let (first_then, first_now) = (drawn.first()?.1, now.first()?.1);
        let d = [first_now[0] - first_then[0], first_now[1] - first_then[1]];
        if drawn.len() != now.len() {
            return None;
        }
        let inside = |r: [f32; 4]| [r[0].max(0.0), r[1].max(0.0), (r[0] + r[2]).min(w as f32), (r[1] + r[3]).min(h as f32)];
        for ((p, a), (q, b)) in drawn.iter().zip(now) {
            if p != q || (a[2] - b[2]).abs() > 1.0 || (a[3] - b[3]).abs() > 1.0 || (b[0] - a[0] - d[0]).abs() > 1.0 || (b[1] - a[1] - d[1]).abs() > 1.0 {
                return None;
            }
            let (then, shown) = (inside(*a), inside(*b));
            if shown[2] <= shown[0] || shown[3] <= shown[1] {
                continue;
            }
            // What shows now, where it was drawn: within what the target holds.
            if shown[0] - d[0] < then[0] - 1.0 || shown[1] - d[1] < then[1] - 1.0 || shown[2] - d[0] > then[2] + 1.0 || shown[3] - d[1] > then[3] + 1.0 {
                return None;
            }
        }
        Some(d)
    }

    fn reference(app: &App, sites: &[(u32, [f32; 4], Arc<PageScene>, u64)], w: u32, h: u32) -> std::sync::mpsc::Receiver<Option<(std::time::Duration, f64)>> {
        let jobs: Vec<(Document, usize, f32, PixelRect)> = sites
            .iter()
            .filter_map(|(_, r, s, doc)| {
                let d = app.tabs.iter().filter_map(|t| t.doc.as_ref()).find(|d| d.id() == *doc)?.clone();
                let page = s.page();
                let scale = r[2] / d.page_size(page).ok()?.w;
                let (x0, y0, x1, y1) = (r[0].max(0.0), r[1].max(0.0), (r[0] + r[2]).min(w as f32), (r[1] + r[3]).min(h as f32));
                (x1 > x0 && y1 > y0).then(|| (d, page, scale, PixelRect::new((x0 - r[0]) as u32, (y0 - r[1]) as u32, (x1 - x0).ceil() as u32, (y1 - y0).ceil() as u32)))
            })
            .collect();
        // As `PageRenderer::new(0, _)` picks its workers.
        let threads = std::thread::available_parallelism().map(|n| n.get().saturating_sub(2)).unwrap_or(4).clamp(2, 8) as u16;
        let waker = app.waker.clone();
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().name("gpu-reference".into()).spawn(move || {
            let c0 = gate::Clock::now();
            let t = rune::time::now();
            let ok = !jobs.is_empty()
                && jobs.iter().all(|(d, page, scale, region)| {
                    let mut req = RenderRequest::page(*page, *scale).region(*region);
                    req.threads = threads;
                    req.no_zoom = false;
                    d.render(&req, &CancelToken::new()).is_ok()
                });
            let took = t.elapsed();
            let others = c0.and_then(|c| Some(gate::Clock::now()?.since(&c).1));
            for (d, page, ..) in &jobs {
                d.forget_lists(*page..*page + 1, false);
            }
            let _ = tx.send(others.filter(|_| ok).map(|o| (took, o)));
            if let Some(w) = waker {
                w();
            }
        });
        rx
    }

    impl Engine {
        /// The GPU failed drawing `sites` (a frame that didn't finish in time, a page too big
        /// for it): the first time, those pages draw with CPU tiles (one heavy map on an
        /// integrated GPU); after that, their documents (a GPU that hangs or is lost).
        fn failed(&mut self, scenes: Option<&Scenes>, sites: &[(u32, [f32; 4], Arc<PageScene>, u64)], why: &str) {
            self.stalls += 1;
            let Some(scenes) = scenes else { return };
            if self.stalls == 1 {
                let pages: Vec<(u64, usize)> = sites.iter().map(|s| (s.3, s.2.page())).collect();
                scenes.fail_pages(&pages, why);
            } else {
                let docs: Vec<u64> = sites.iter().map(|s| s.3).collect();
                scenes.fail(&docs, why);
            }
        }
    }

    /// Draws the GPU pages into Rune's frame at their effect slots.
    #[derive(Default)]
    pub struct Compositor {
        key: Option<rune::compose::DeviceKey>,
        eng: Option<Engine>,
        trace: bool,
        /// Devices lost so far; after the second the GPU path is off.
        losses: u32,
        /// The renderer building on a worker.
        pending: Option<Compiling>,
        /// A window's renderer is in: pages settle on the GPU once those on screen have scenes.
        settle: bool,
        /// Whether the GPU is slower than CPU tiles here (`gate.rs`): the session's slow stretches,
        /// the CPUs' time read at most every half second, the reference being rendered, and how
        /// many have been.
        gate: gate::Gate,
        clock: Option<(rune::time::Instant, gate::Clock)>,
        check: Option<Check>,
        references: usize,
        /// Frame intervals, moving GPU frames against tile frames (`gate::Frames`), and a slow
        /// verdict from them waiting for the frame that switches.
        frames: gate::Frames,
        slow: bool,
        /// The last frame painted pages. The window's compositor (`crate::compositor`) reports
        /// whether anything of its own drew at all: an idle window is Rune's default frame.
        drew: bool,
    }

    /// The renderer and presenter a background thread is compiling.
    type Compiling = std::sync::mpsc::Receiver<reader_core::Result<(Renderer, Presenter)>>;

    /// The pipeline builds' threads, for `settle`.
    static BUILDS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());

    /// How long `settle` waits for a build before leaving without exit handlers.
    const SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

    /// Before the process exits, wait for pipeline builds still running: a thread inside the GPU
    /// driver while the exit handlers tear the driver down crashes the process (NVIDIA's Vulkan
    /// driver: a segfault or a heap abort, on a first run that compiles the shaders and saves the
    /// cache). The wait ends with `join`, since the thread's own exit still touches the heap the
    /// driver frees. A build that hasn't ended after `SETTLE` is left by leaving without exit
    /// handlers.
    pub fn settle() {
        let builds = std::mem::take(&mut *BUILDS.lock().unwrap_or_else(|e| e.into_inner()));
        #[cfg(not(target_arch = "wasm32"))]
        let builds = {
            let mut all = builds;
            all.extend(reader_plugins::retire_gpu_workers());
            all
        };
        let t = rune::time::now();
        let n = builds.len();
        for b in builds {
            while !b.is_finished() && t.elapsed() < SETTLE {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if !b.is_finished() {
                tracing::warn!("GPU pipelines still building after {SETTLE:?} at exit: leaving without exit handlers");
                reader_log::flush();
                use std::io::Write;
                let _ = std::io::stdout().flush();
                #[cfg(unix)]
                // SAFETY: _exit takes no pointers and ends the process at once; the log is flushed.
                unsafe {
                    libc::_exit(0)
                };
            }
            let _ = b.join();
        }
        if n > 0 && std::env::var_os(brand::env_var("TRACE")).is_some() {
            eprintln!("trace: {:>7.1} ms gpu: {n} pipeline builds settled before exit in {:.1} ms", crate::app::process_ms(), t.elapsed().as_secs_f64() * 1e3);
        }
    }

    pub fn compositor(trace: bool) -> Compositor {
        Compositor { trace, ..Default::default() }
    }

    /// Build the renderer on a worker through Rune's device handle and the saved pipeline cache;
    /// save the cache again when it didn't hold the pipelines. `wake` asks for the frame that
    /// switches pages to them.
    fn build(handle: rune::compose::GpuHandle, trace: bool, wake: Option<Waker>) -> Compiling {
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("gpu-pipelines".into())
            .spawn(move || {
                let file = cache_file();
                let bytes = file.as_deref().and_then(load_cache);
                let t = rune::time::now();
                let Some((built, cache)) = handle.with(|device, _| {
                    let cache = reader_render_gpu::pipeline_cache(device, bytes.as_deref());
                    // Rune can report a shader rejection through the device while returning a
                    // placeholder pipeline. Never replace sharp CPU tiles with its blank output.
                    let errors = device.error_gen();
                    let built = Renderer::with_cache(device, cache.clone()).and_then(|r| {
                        let presenter = Presenter::new(device);
                        if device.error_gen() != errors {
                            return Err(reader_core::Error::new(reader_core::ErrorKind::Render, "GPU page pipeline rejected"));
                        }
                        Ok((r, presenter))
                    });
                    (built, cache)
                }) else {
                    return;
                };
                let ms = t.elapsed().as_secs_f64() * 1e3;
                let ok = built.is_ok();
                if trace {
                    eprintln!("trace: {:>7.1} ms gpu: pipelines built in {ms:.0} ms ({} cache)", crate::app::process_ms(), if bytes.is_some() { "saved" } else { "no" });
                }
                let built = built.map(|(mut renderer, presenter)| {
                    warm_up(&handle, &mut renderer, trace);
                    (renderer, presenter)
                });
                let _ = tx.send(built);
                if let Some(w) = wake {
                    w();
                }
                // A cache that didn't hold them (none, stale, foreign): save what was compiled.
                if ok
                    && (bytes.is_none() || ms > 50.0)
                    && let (Some(cache), Some(file)) = (cache, file)
                    && let Some(data) = cache.get_data()
                {
                    save_cache(&file, &data);
                }
            })
            .expect("spawn gpu pipelines");
        BUILDS.lock().unwrap_or_else(|e| e.into_inner()).push(thread);
        rx
    }

    /// One complete render into a scratch target, on the worker: what the first render costs once
    /// (its CPU side took 82-123 ms on a UHD 620, later ones 28-44; 0.36-1.25 s with the CPUs
    /// busy) is paid here while the window shows CPU tiles, not in its first GPU frame.
    fn warm_up(handle: &rune::compose::GpuHandle, renderer: &mut Renderer, trace: bool) {
        let t = rune::time::now();
        let done = handle.with(|device, queue| {
            let gpu = Gpu { device: device.clone(), queue: queue.clone(), adapter: String::new() };
            let target = reader_render_gpu::target_texture(device, 256, 256);
            let view = target.create_view(&Default::default());
            renderer.render_complete(&gpu, &view, 256, 256, Color::TRANSPARENT, &[])
        });
        if trace {
            eprintln!("trace: {:>7.1} ms gpu: warmed up in {:.0} ms ({})", crate::app::process_ms(), t.elapsed().as_secs_f64() * 1e3, match done {
                Some(Ok(())) => "ok".to_string(),
                Some(Err(e)) => e.to_string(),
                None => "device lost".to_string(),
            });
        }
    }

    impl Compositor {
        fn install(&mut self, gpu: Gpu, built: reader_core::Result<(Renderer, Presenter)>, scenes: Option<&Scenes>) {
            match built {
                Ok((renderer, presenter)) => {
                    tracing::info!("pages drawn on the GPU: {}", gpu.adapter);
                    self.eng = Some(Engine { gpu, renderer, presenter, target: None, drawn: Vec::new(), unchecked: false, stalls: 0, busy: false });
                    if let Some(s) = scenes {
                        if s.ready.load(Ordering::Acquire) != READY && !rune::is_headless() {
                            self.settle = true;
                            s.set_ready(RACING);
                        } else {
                            s.set_ready(READY);
                        }
                    }
                }
                Err(e) => {
                    tracing::warn!("GPU page renderer unavailable, using the CPU: {e}");
                    FAILED.store(true, Ordering::Relaxed);
                    if let Some(s) = scenes {
                        s.landed.store(true, Ordering::Release);
                    }
                }
            }
        }
    }

    impl Compositor {
        /// One frame: the GPU pages where the engine is on, and whatever the rest of the frame
        /// paints (3D viewports, `crate::compositor`), in the same pass.
        pub fn render_frame(&mut self, f: &mut rune::Frame<'_, App>, overlays: &mut dyn crate::compositor::Overlays) {
            self.drew = false;
            let now = rune::time::now();
            if let Some((v, gpu, tiles)) = self.frames.begin(now).filter(|_| gate::ENABLED) {
                if self.trace {
                    eprintln!("trace: {:>7.1} ms gpu: moving frames {:.1} ms on the GPU, {:.1} ms on tiles: {v:?}", crate::app::process_ms(), gpu.as_secs_f64() * 1e3, tiles.as_secs_f64() * 1e3);
                }
                self.slow |= gate::ENABLED && self.gate.record(&v, now);
            }
            let gpu = || Gpu { device: f.device.clone(), queue: f.queue.clone(), adapter: f.adapter().map(|a| a.get_info().name).unwrap_or_default() };
            // No renderer until a document is open: an empty window draws no pages (~5 MB).
            if self.key != Some(f.device_key()) && !FAILED.load(Ordering::Relaxed) && f.rt.state.tabs.iter().any(|t| t.doc.is_some()) {
                self.key = Some(f.device_key());
                self.eng = None;
                if std::env::var_os(brand::env_var("GPU")).is_none()
                    && let Some(id) = adapter_id(f)
                    && skip_at_launch(&id)
                {
                    if self.trace {
                        eprintln!("trace: {:>7.1} ms gpu: slower than CPU tiles on this GPU before; CPU tiles", crate::app::process_ms());
                    }
                    FAILED.store(true, Ordering::Relaxed);
                    crate::compositor::draw_ui(f, overlays);
                    return;
                }
                let trace = self.trace;
                let start = |f: &rune::Frame<'_, App>| {
                    if trace {
                        eprintln!("trace: {:>7.1} ms gpu: pipeline build starts in the frame", crate::app::process_ms());
                    }
                    let wake = f.rt.state.gpu.as_ref().and_then(|s| s.landed_waker()).or_else(|| f.rt.state.waker.clone());
                    f.gpu_handle().map(|h| build(h, trace, wake))
                };
                let mut rx = start(f);
                // A window doesn't wait: its first pages come from whichever path has them first
                // (`Scenes::ready`). Headless, a valid cache builds them in milliseconds: draw this
                // frame on the GPU. A snapshot takes this one frame and planned it for GPU pages,
                // so it waits for the build (a first launch compiles the shaders: blank pages
                // otherwise).
                let (window, snapshot) = (!f.rt.state.headless, f.rt.state.headless && !f.rt.state.bench);
                let wait = match (window, snapshot) {
                    (true, _) => std::time::Duration::ZERO,
                    (false, false) => FIRST_WAIT,
                    (false, true) => std::time::Duration::from_secs(30),
                };
                let mut first = rx.as_ref().map(|rx| rx.recv_timeout(wait));
                if matches!(first, Some(Err(std::sync::mpsc::RecvTimeoutError::Disconnected))) {
                    rx = start(f);
                    first = rx.as_ref().map(|rx| rx.recv_timeout(wait));
                }
                match (rx, first) {
                    (Some(rx), Some(first)) => {
                        match first {
                            Ok(built) => self.install(gpu(), built, f.rt.state.gpu.as_ref()),
                            Err(_) => {
                                if self.trace && !window {
                                    eprintln!("trace: {:>7.1} ms gpu: pipelines not ready; CPU tiles until they are", crate::app::process_ms());
                                }
                                if let Some(s) = &f.rt.state.gpu
                                    && !window
                                {
                                    s.set_ready(CPU_FOR_NOW);
                                }
                                self.pending = Some(rx);
                            }
                        }
                    }
                    _ => self.install(gpu(), Err(reader_core::Error::new(reader_core::ErrorKind::Unsupported, "no GPU handle")), f.rt.state.gpu.as_ref()),
                }
                f.restore_device_callbacks();
            }
            if let Some(rx) = &self.pending
                && let Ok(built) = rx.try_recv()
            {
                if self.trace {
                    eprintln!("trace: {:>7.1} ms gpu: pipelines in", crate::app::process_ms());
                }
                self.pending = None;
                self.install(gpu(), built, f.rt.state.gpu.as_ref());
            }
            // A window settles on the GPU once each page on screen has its scene, so its CPU tiles
            // never give way to a preview; the grid draws no scenes.
            if self.settle
                && let Some(s) = &f.rt.state.gpu
            {
                let app = &f.rt.state;
                let on = app.tab().filter(|t| !t.view.layout.arrange.grid()).and_then(|t| {
                    let y = t.view.scroll[1];
                    t.doc.as_ref().map(|d| (d.id(), t.view.layout.range(y, y + app.viewport[1])))
                });
                if on.as_ref().is_none_or(|(doc, pages)| s.has_all(*doc, pages.clone())) {
                    if self.trace {
                        eprintln!("trace: {:>7.1} ms gpu: pages on screen have their scenes; the GPU draws them", crate::app::process_ms());
                    }
                    self.settle = false;
                    s.set_ready(READY);
                    // What only the CPU drew for them: their sharp tiles and the lists recorded
                    // for those (a scan's page holds its image in each, ~30 MB).
                    if let (Some((id, pages)), Some(doc)) = (on, app.tab().and_then(|t| t.doc.as_ref())) {
                        app.renderer.forget_tiles(id, pages.clone());
                        doc.forget_lists(pages, false);
                    }
                }
            }
            let Some(eng) = self.eng.as_mut() else {
                crate::compositor::draw_ui(f, overlays);
                return;
            };
            // The page slots in this frame, with their scenes.
            let mut sites: Vec<(u32, [f32; 4], Arc<PageScene>, u64)> = Vec::new();
            if let Some(scenes) = &f.rt.state.gpu {
                for (i, inst) in f.rt.instances.iter().enumerate() {
                    if inst.params[1] != rune::render::KIND_EFFECT {
                        continue;
                    }
                    let mark = inst.border[0] as u32 | ((inst.border[1] as u32) << 16);
                    if mark & 0xFFFF_0000 != MARK {
                        continue;
                    }
                    if let Some(scene) = scenes.get(inst.uv[0] as u64, inst.uv[1] as usize) {
                        sites.push((i as u32, inst.rect, scene, inst.uv[0] as u64));
                    }
                }
            }
            if sites.is_empty() {
                crate::compositor::draw_ui(f, overlays);
                return;
            }
            let (w, h) = (f.size.0.max(1), f.size.1.max(1));
            if eng.target.as_ref().is_none_or(|(t, _)| t.width() != w || t.height() != h) {
                let t = target_texture(&eng.gpu.device, w, h);
                let v = t.create_view(&Default::default());
                eng.target = Some((t, v));
                eng.drawn.clear();
            }
            // Watchdog: a frame the GPU hasn't finished in time goes to the CPU.
            if eng.unchecked && eng.renderer.stalled() {
                eng.failed(f.rt.state.gpu.as_ref(), &sites, "a frame didn't finish in time");
                eng.unchecked = false;
                eng.drawn.clear();
                crate::compositor::draw_ui(f, overlays);
                return;
            }
            // A render that ran out of GPU memory draws again with more.
            let mut again = false;
            if eng.unchecked
                && let Some(ok) = eng.renderer.last_frame_ok(&eng.gpu, false) {
                    eng.unchecked = false;
                    again = !ok;
                }
            let drawn: Vec<(usize, [f32; 4])> = sites.iter().map(|(_, r, s, _)| (Arc::as_ptr(s) as usize, *r)).collect();
            let view = &eng.target.as_ref().unwrap().1;
            if self.clock.is_none_or(|(at, _)| at.elapsed() > std::time::Duration::from_millis(500)) {
                self.clock = gate::Clock::now().map(|c| (rune::time::now(), c));
            }
            // GPU pages on this frame: not a tile frame, a moving one if they're redrawn moved.
            self.frames.set(gate::Kind::Other);
            // Every page moved by one offset with nothing new of it in view (a trackpad's pull past
            // the ends moves them away from the edge they reached): the target shows them as
            // they are, moved, instead of drawing the scenes again.
            let shift = if again || drawn == eng.drawn { None } else { moved_only(&eng.drawn, &drawn, (w, h)) };
            let rendered = drawn != eng.drawn && shift.is_none() || again;
            if rendered {
                let t = rune::time::now();
                let placements: Vec<Placement<'_>> = sites
                    .iter()
                    .map(|(_, r, s, _)| Placement { scene: s, transform: Affine::translate((r[0] as f64, r[1] as f64)) * Affine::scale(r[2] as f64 / s.size().0 as f64) })
                    .collect();
                // New pages wait for the GPU so a frame that ran out of room is never shown;
                // moving ones (scroll, pinch) don't, and redraw if it happens.
                let new_scene = drawn.iter().any(|(p, _)| !eng.drawn.iter().any(|(q, _)| q == p));
                let res = if new_scene {
                    eng.renderer.render_complete(&eng.gpu, view, w, h, Color::TRANSPARENT, &placements).map(|_| false)
                } else {
                    eng.renderer.render(&eng.gpu, view, w, h, Color::TRANSPARENT, &placements).map(|_| true)
                };
                match res {
                    Ok(unchecked) => {
                        eng.unchecked = unchecked;
                        // The view is sharp once every page shown has its scene at this zoom (the
                        // same "view sharp" mark CPU tiles give, for comparing the two).
                        let app = &mut f.rt.state;
                        if let Some(zoom) = app.tab().map(|t| t.view.layout.zoom) {
                            let rs = zoom * app.scale;
                            let key = (sites[0].3, TileKey::quantize(rs));
                            if app.sharp != Some(key) && sites.iter().all(|s| s.2.scale() == scene_scale(rs)) {
                                app.sharp = Some(key);
                                if self.trace {
                                    let ms = app.sharp_since.map_or(0.0, |(_, t)| t.elapsed().as_secs_f64() * 1000.0);
                                    eprintln!("trace: {:>7.1} ms view sharp at {:.0}% (GPU), {} page(s), {ms:.1} ms after the scale changed", crate::app::process_ms(), zoom * 100.0, sites.len());
                                }
                                crate::frames::mark("view sharp");
                            }
                        }
                    }
                    Err(e) => {
                        eng.failed(f.rt.state.gpu.as_ref(), &sites, &e.to_string());
                        eng.unchecked = false;
                        eng.drawn.clear();
                        crate::compositor::draw_ui(f, overlays);
                        return;
                    }
                }
                if self.trace {
                    eprintln!("trace: {:>7.1} ms gpu: {} page(s) at {}x{} in {:.1} ms{}", crate::app::process_ms(), sites.len(), w, h, t.elapsed().as_secs_f64() * 1e3, if new_scene { " (waited)" } else { "" });
                }
                eng.drawn = drawn;
                eng.busy = true;
                self.frames.set(if new_scene { gate::Kind::Other } else { gate::Kind::Moving });
                // A slow new view on quiet CPUs: the CPU draws the same, to compare.
                let took = t.elapsed();
                if gate::ENABLED && took > gate::WORTH_CHECKING {
                    let busy = self.clock.and_then(|(_, c)| Some(gate::Clock::now()?.since(&c).0)).unwrap_or(1.0);
                    if gate::stalled(took, busy) {
                        if self.trace {
                            eprintln!("trace: {:>7.1} ms gpu: a frame held the window {:.1} ms with the CPUs {:.0}% busy: slower", crate::app::process_ms(), took.as_secs_f64() * 1e3, busy * 100.0);
                        }
                        self.slow |= self.gate.record(&gate::Verdict::Slower, rune::time::now());
                    } else if !new_scene {
                    } else if self.check.is_none() && self.references < gate::REFERENCES && gate::candidate(took, busy) {
                        self.references += 1;
                        self.check = Some((took, busy, reference(&f.rt.state, &sites, w, h)));
                    } else if self.trace {
                        eprintln!("trace: {:>7.1} ms gpu: a new view in {:.1} ms with the CPUs {:.0}% busy: not counted", crate::app::process_ms(), took.as_secs_f64() * 1e3, busy * 100.0);
                    }
                }
            } else if eng.busy && !eng.unchecked && shift.is_none() {
                // The target keeps the view; the work buffers (up to 300 MB on a map) wait unused
                // until it changes. The next render allocates them again at the sizes learned. Not
                // while the pages move (`shift`): their next render is a frame or two away.
                eng.renderer.free_work();
                eng.busy = false;
            }
            let mut too_slow = std::mem::take(&mut self.slow);
            if let Some((took, busy, rx)) = &self.check
                && let Ok(cpu) = rx.try_recv()
            {
                let v = match cpu {
                    Some((cpu, others)) => {
                        let v = gate::judge(*took, *busy, cpu, others);
                        if self.trace {
                            eprintln!(
                                "trace: {:>7.1} ms gpu: a new view in {:.1} ms (CPUs {:.0}% busy), the CPU {:.1} ms (others {:.0}%): {v:?}",
                                crate::app::process_ms(),
                                took.as_secs_f64() * 1e3,
                                busy * 100.0,
                                cpu.as_secs_f64() * 1e3,
                                others * 100.0
                            );
                        }
                        v
                    }
                    None => gate::Verdict::Unsure("no CPU reference"),
                };
                too_slow = self.gate.record(&v, rune::time::now());
                self.check = None;
            }
            // Slower than CPU tiles here: every page goes to them for the session, and the
            // renderer's buffers back to the driver.
            if too_slow {
                tracing::info!("the GPU draws pages slower than the CPU here ({}): CPU tiles from now on", eng.gpu.adapter);
                if self.trace {
                    eprintln!("trace: {:>7.1} ms gpu: slower than CPU tiles; pages go to them", crate::app::process_ms());
                }
                FAILED.store(true, Ordering::Relaxed);
                self.eng = None;
                if let (Some(id), Some(p)) = (adapter_id(f), slow_file()) {
                    remember(&p, &gate::Memory::tripped(remembered(&p).as_ref(), &id, now_secs()));
                }
                if let Some(s) = &f.rt.state.gpu {
                    s.landed.store(true, Ordering::Release);
                }
                if let Some(w) = &f.rt.state.waker {
                    w();
                }
                crate::compositor::draw_ui(f, overlays);
                return;
            }
            // Each page cut to its slot's rounded clip (the panel's corners, `chrome::frame`);
            // Rune scissors the slot to its rectangular clips, and leaves the corners to us.
            let rects: Vec<([f32; 4], Clip)> = sites
                .iter()
                .map(|(i, r, _, _)| {
                    let inst = &f.rt.instances[*i as usize];
                    let clip = Clip { rect: inst.clip, radii: rune::render::unpack_clip_radii(inst.fade[3]) };
                    ([r[0], r[1], r[0] + r[2], r[1] + r[3]], clip)
                })
                .collect();
            // A moved view samples the target where its pages were drawn (whole pixels: within half
            // a pixel while it moves, exact once it's back where it was drawn).
            let origin = shift.map_or([0.0, 0.0], |d| [-d[0], -d[1]]);
            eng.presenter.prepare(&eng.gpu.device, &eng.gpu.queue, view, &rects, (w, h), origin, !f.srgb_blend());
            let index: HashMap<u32, usize> = sites.iter().enumerate().map(|(n, (i, _, _, _))| (*i, n)).collect();
            // The rest of the frame (a 3D viewport) renders into this frame's encoder before
            // Rune's pass opens: a second pass cannot nest inside it.
            let extra = overlays.prepare(f);
            let clear = f.rt.clear_color();
            f.prepare_ui();
            // The pages show what they showed last frame (the target wasn't drawn again, nor moved):
            // Rune redraws only what else changed, the agent's grid say, not the whole window. A 3D
            // viewport drawn anew this frame is a change too.
            if !rendered && shift.is_none() && extra.is_none_or(|e| !e.fresh) {
                f.effects_unchanged();
            }
            let device = &eng.gpu.device;
            let presenter = &mut eng.presenter;
            self.drew = true;
            f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
                if let Some(&n) = index.get(&site.index) {
                    // Inside an isolated layer the pass has another origin; pages aren't drawn in
                    // one, but a 3D viewport is (it subtracts the origin itself).
                    if !site.in_layer {
                        presenter.draw(device, pass, site.format, n);
                    }
                    return;
                }
                overlays.draw(device, &eng.gpu.queue, pass, site);
            });
        }

        pub fn drew(&self) -> bool {
            self.drew
        }

        pub fn release_gpu(&mut self) {
            // The device was lost (Rune makes a new one). Draw on the new one; a second loss
            // turns the GPU path off for the session.
            self.eng = None;
            self.key = None;
            self.losses += 1;
            tracing::warn!("GPU device lost ({} time(s) this session)", self.losses);
            if self.losses >= 2 {
                tracing::warn!("GPU device lost again: drawing pages with the CPU");
                FAILED.store(true, Ordering::Relaxed);
            }
        }

        pub fn animating(&self) -> bool {
            // Keep frames coming while a frame's report or the work buffers' release is due. Not
            // for a window's background compile: its end wakes the window (`landed_waker`), which
            // otherwise drew every frame of it at the display's rate with nothing changing (12-16 s
            // each launch on a UHD 620, where D3D12 keeps no pipeline cache).
            (self.pending.is_some() && rune::is_headless()) || self.eng.as_ref().is_some_and(|e| e.unchecked || e.busy)
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{load_cache, save_cache};

        fn dir(name: &str) -> std::path::PathBuf {
            let d = std::env::temp_dir().join(format!("reader-gpu-cache-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            d
        }

        /// M-2 (security audit): what's handed to the driver (`create_pipeline_cache` is
        /// unsafe: drivers don't promise to parse damaged data safely) is only ever what this
        /// build saved, intact.
        fn a_damaged_or_foreign_pipeline_cache_is_never_used() {
            let d = dir("foreign");
            std::fs::create_dir_all(&d).unwrap();
            let file = d.join("gpu-pipelines.bin");
            std::fs::write(&file, b"not a pipeline cache this build wrote").unwrap();
            assert_eq!(load_cache(&file), None, "a foreign file would go to the driver");
            save_cache(&file, b"pipelines");
            assert_eq!(load_cache(&file).as_deref(), Some(b"pipelines".as_slice()));
            let mut b = std::fs::read(&file).unwrap();
            let last = b.len() - 1;
            b[last] ^= 1;
            std::fs::write(&file, &b).unwrap();
            assert_eq!(load_cache(&file), None, "a damaged file would go to the driver");
            let _ = std::fs::remove_dir_all(&d);
        }

        /// M-2: the cache's folder and file are this user's only, and its temporary file is
        /// never reached through a planted symlink.
        #[cfg(unix)]
        fn the_pipeline_cache_is_this_users_only() {
            use std::os::unix::fs::PermissionsExt;
            let d = dir("private");
            let file = d.join("cache").join("gpu-pipelines.bin");
            save_cache(&file, b"pipelines");
            let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode(&file), 0o600, "the cache file");
            assert_eq!(mode(file.parent().unwrap()), 0o700, "the cache folder");
            let victim = d.join("victim");
            std::fs::write(&victim, b"the victim's file").unwrap();
            std::os::unix::fs::symlink(&victim, file.with_extension("tmp")).unwrap();
            save_cache(&file, b"pipelines again");
            assert!(std::fs::read(&victim).unwrap() == b"the victim's file", "wrote through a planted symlink");
            let _ = std::fs::remove_dir_all(&d);
        }

        /// M-2 (security audit): a damaged or foreign pipeline cache never reaches the driver; on
        /// Unix, the cache is this user's only.
        #[test]
        fn the_pipeline_cache_is_checked_and_private() {
            #[allow(unused_mut)]
            let mut cases: Vec<(&str, fn())> = vec![("a_damaged_or_foreign_pipeline_cache_is_never_used", a_damaged_or_foreign_pipeline_cache_is_never_used)];
            #[cfg(unix)]
            cases.push(("the_pipeline_cache_is_this_users_only", the_pipeline_cache_is_this_users_only));
            for (name, case) in cases {
                eprintln!("case: {name}");
                case();
            }
        }
    }
}

#[cfg(not(feature = "gpu"))]
mod imp {
    use reader_core::Document;
    use rune::{El, Waker};

    pub fn enabled() -> bool {
        false
    }

    pub struct Scenes;

    impl Scenes {
        pub fn new(_trace: bool) -> Option<Self> {
            None
        }
        pub fn set_waker(&self, _w: Waker) {}
        pub fn take_landed(&self) -> bool {
            false
        }
        pub fn want(&self, _doc: &Document, _pages: impl IntoIterator<Item = usize>, _scale: f32) {}
        pub fn want_more(&self, _doc: &Document, _pages: impl IntoIterator<Item = usize>, _scale: f32) {}
        pub fn forget(&self, _doc: u64) {}
        pub fn invalidate_doc_layers(&self, _doc: u64) {}
        pub fn replace_doc(&self, _old: u64, _new: u64, _pairs: &[(usize, usize)], _redrawn: &std::collections::HashSet<usize>) {}
        pub fn draws(&self, _doc: u64, _page: usize) -> bool {
            false
        }
        pub fn has(&self, _doc: u64, _page: usize) -> bool {
            false
        }
        pub fn current(&self, _doc: &Document, _page: usize) -> Option<bool> {
            None
        }
        pub fn wait_idle(&self, _timeout: std::time::Duration) {}
        pub fn idle(&self) -> bool {
            true
        }
        pub fn on_gpu(&self) -> bool {
            false
        }
    }

    pub fn settle() {}

    pub fn effect(_doc: u64, _page: usize) -> El {
        rune::el()
    }
}
