//! Optional GPU page drawing (cargo feature `gpu`; enabled unless `READER_GPU=0`), plus the
//! generic [`Overlays`] and [`PdfCompositor`] hooks shared by [`crate::PdfView`] and host apps.
//!
//! When `feature = "gpu"` is off (for example on `wasm32`) or when a host does not attach a GPU
//! compositor, pages render automatically via CPU tiles with no GPU overhead.

use reader_core::PageTheme;
use rune::render::EffectSite;
use rune::wgpu;
use std::ops::Range;
use std::path::PathBuf;

/// What a part of the frame besides GPU pages paints (for example 3D viewports in a host app).
pub trait Overlays<S> {
    /// A bounded page filter selected by the host, never a callback into a script.
    #[cfg(feature = "gpu")]
    fn page_lens(&self, _state: &S) -> u8 { 0 }

    /// Do offscreen work into `f.encoder` before Rune's own pass opens, and report whether any
    /// slot paints. Returning `None` lets the caller draw Rune's default frame.
    fn prepare(&mut self, f: &mut rune::Frame<'_, S>) -> Option<Overlay>;

    /// Paint slot `site` inside Rune's pass. Returns `true` when it painted.
    fn draw(&mut self, device: &wgpu::Device, queue: &wgpu::Queue, pass: &mut wgpu::RenderPass<'_>, site: &EffectSite<'_>) -> bool;
}

/// What [`Overlays::prepare`] found in the frame.
#[derive(Clone, Copy, Debug)]
pub struct Overlay {
    /// Some slot paints: the frame needs Rune's pass even when the pages draw nothing.
    pub draws: bool,
    /// A slot's picture is new or changed: the frame is not the last one.
    #[cfg_attr(not(feature = "gpu"), allow(dead_code))]
    pub fresh: bool,
}

/// Empty overlay handler for hosts that only composite PDF pages.
#[derive(Default)]
pub struct NoOverlays;

impl<S> Overlays<S> for NoOverlays {
    fn prepare(&mut self, _f: &mut rune::Frame<'_, S>) -> Option<Overlay> {
        None
    }

    fn draw(&mut self, _device: &wgpu::Device, _queue: &wgpu::Queue, _pass: &mut wgpu::RenderPass<'_>, _site: &EffectSite<'_>) -> bool {
        false
    }
}

/// Rune's default frame with overlays in it, for frames where GPU pages draw nothing.
pub fn draw_ui<S>(f: &mut rune::Frame<'_, S>, overlays: &mut dyn Overlays<S>) {
    let Some(overlay) = overlays.prepare(f) else {
        f.draw_ui();
        return;
    };
    if !overlay.draws {
        f.draw_ui();
        return;
    }
    let clear = f.rt.clear_color();
    f.prepare_ui();
    let (device, queue) = (f.device, f.queue);
    f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
        overlays.draw(device, queue, pass, site);
    });
}

/// How the GPU compositor handles initial pipeline compilation latency.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum GpuHeadlessMode {
    /// Interactive window: never blocks on shaders; CPU tiles draw first until pipelines land.
    #[default]
    Window,
    /// Headless benchmark: waits briefly (`FIRST_WAIT`) for cached pipelines, else CPU tiles.
    Bench,
    /// Headless snapshot: waits for shaders to compile so the single captured frame uses the GPU.
    Snapshot,
}

/// Configuration for [`PageCompositor`].
#[derive(Clone, Debug, Default)]
pub struct GpuConfig {
    /// Optional directory where verified GPU pipeline caches and slow-adapter verdicts are stored.
    /// When `None`, pipelines compile in memory with no disk I/O.
    pub cache_dir: Option<PathBuf>,
    /// Print GPU render and timing diagnostics to stderr.
    pub trace: bool,
}

/// Host application state exposed to [`PageCompositor`].
pub trait GpuHost {
    fn gpu_scenes(&self) -> Option<&Scenes>;
    fn gpu_waker(&self) -> Option<rune::Waker>;
    fn gpu_has_documents(&self) -> bool;
    fn gpu_document(&self, doc_id: u64) -> Option<reader_core::Document>;

    /// Visible pages of the primary view, used to transition from CPU tiles to GPU once every
    /// visible page has its scene ready.
    fn gpu_settle_target(&self) -> Option<(reader_core::Document, Range<usize>)> {
        None
    }

    /// Page colours of the primary view, including while its new scenes are pending.
    fn gpu_page_theme(&self) -> PageTheme {
        PageTheme::Original
    }

    /// Called once visible pages settle onto the GPU so the host can release CPU tiles/lists.
    fn gpu_on_settled(&self, _doc: &reader_core::Document, _pages: Range<usize>) {}

    fn gpu_headless_mode(&self) -> GpuHeadlessMode {
        GpuHeadlessMode::Window
    }

    /// Document id of the active/focused pane, for sharpness reporting in split views.
    fn gpu_active_doc(&self) -> Option<u64> {
        None
    }

    /// Active `(zoom, display_scale)` for sharpness reporting.
    fn gpu_active_zoom_scale(&self) -> Option<(f32, f32)> {
        None
    }

    /// Called when every visible GPU page of the active pane matches the active zoom's scene scale.
    fn gpu_on_sharp(&mut self, _doc_id: u64, _scale_q: u32, _zoom: f32, _pages: usize) {}
}

/// Internal adapter so [`PageCompositor`] works both with `S: GpuHost` and with
/// [`PdfCompositor<S, F>`] (which only provides `Fn(&S) -> &PdfView`).
#[cfg(feature = "gpu")]
pub(crate) trait GpuHostAccess<S> {
    fn scenes<'a>(&self, s: &'a S) -> Option<&'a Scenes>;
    fn waker(&self, s: &S) -> Option<rune::Waker>;
    fn has_documents(&self, s: &S) -> bool;
    fn document(&self, s: &S, doc_id: u64) -> Option<reader_core::Document>;
    fn settle_target(&self, s: &S) -> Option<(reader_core::Document, Range<usize>)>;
    fn page_theme(&self, s: &S) -> PageTheme;
    fn on_settled(&self, s: &S, doc: &reader_core::Document, pages: Range<usize>);
    fn headless_mode(&self, s: &S) -> GpuHeadlessMode;
    fn active_doc(&self, s: &S) -> Option<u64>;
    fn active_zoom_scale(&self, s: &S) -> Option<(f32, f32)>;
    fn on_sharp(&self, s: &mut S, doc_id: u64, scale_q: u32, zoom: f32, pages: usize);
}

#[cfg(feature = "gpu")]
struct DirectHost;

#[cfg(feature = "gpu")]
impl<S: GpuHost> GpuHostAccess<S> for DirectHost {
    fn scenes<'a>(&self, s: &'a S) -> Option<&'a Scenes> { s.gpu_scenes() }
    fn waker(&self, s: &S) -> Option<rune::Waker> { s.gpu_waker() }
    fn has_documents(&self, s: &S) -> bool { s.gpu_has_documents() }
    fn document(&self, s: &S, doc_id: u64) -> Option<reader_core::Document> { s.gpu_document(doc_id) }
    fn settle_target(&self, s: &S) -> Option<(reader_core::Document, Range<usize>)> { s.gpu_settle_target() }
    fn page_theme(&self, s: &S) -> PageTheme { s.gpu_page_theme() }
    fn on_settled(&self, s: &S, doc: &reader_core::Document, pages: Range<usize>) { s.gpu_on_settled(doc, pages); }
    fn headless_mode(&self, s: &S) -> GpuHeadlessMode { s.gpu_headless_mode() }
    fn active_doc(&self, s: &S) -> Option<u64> { s.gpu_active_doc() }
    fn active_zoom_scale(&self, s: &S) -> Option<(f32, f32)> { s.gpu_active_zoom_scale() }
    fn on_sharp(&self, s: &mut S, doc_id: u64, scale_q: u32, zoom: f32, pages: usize) { s.gpu_on_sharp(doc_id, scale_q, zoom, pages); }
}

#[cfg(feature = "gpu")]
struct PdfViewHost<'a, F>(&'a F);

#[cfg(feature = "gpu")]
impl<S, F: Fn(&S) -> &crate::PdfView> GpuHostAccess<S> for PdfViewHost<'_, F> {
    fn scenes<'a>(&self, s: &'a S) -> Option<&'a Scenes> { (self.0)(s).gpu_scenes() }
    fn waker(&self, s: &S) -> Option<rune::Waker> { (self.0)(s).waker() }
    fn has_documents(&self, s: &S) -> bool { (self.0)(s).document().is_some() }
    fn document(&self, s: &S, doc_id: u64) -> Option<reader_core::Document> { (self.0)(s).document().filter(|d| d.id() == doc_id).cloned() }
    fn settle_target(&self, s: &S) -> Option<(reader_core::Document, Range<usize>)> { (self.0)(s).gpu_settle_target() }
    fn page_theme(&self, s: &S) -> PageTheme { (self.0)(s).page_theme() }
    fn on_settled(&self, s: &S, doc: &reader_core::Document, pages: Range<usize>) { (self.0)(s).gpu_on_settled(doc, pages); }
    fn headless_mode(&self, _s: &S) -> GpuHeadlessMode { GpuHeadlessMode::Window }
    fn active_doc(&self, s: &S) -> Option<u64> { (self.0)(s).document().map(reader_core::Document::id) }
    fn active_zoom_scale(&self, s: &S) -> Option<(f32, f32)> { let p = (self.0)(s); Some((p.zoom(), p.display_scale())) }
    fn on_sharp(&self, _s: &mut S, _doc_id: u64, _scale_q: u32, _zoom: f32, _pages: usize) {}
}

pub use imp::*;

impl Scenes {
    pub fn want(&self, doc: &reader_core::Document, pages: impl IntoIterator<Item = usize>, scale: f32) {
        self.want_themed(doc, pages, scale, PageTheme::Original);
    }

    pub fn want_more(&self, doc: &reader_core::Document, pages: impl IntoIterator<Item = usize>, scale: f32) {
        self.want_more_themed(doc, pages, scale, PageTheme::Original);
    }

    pub fn draws(&self, doc: u64, page: usize) -> bool {
        self.draws_themed(doc, page, PageTheme::Original)
    }

    pub fn has(&self, doc: u64, page: usize) -> bool {
        self.has_themed(doc, page, PageTheme::Original)
    }

    pub fn current(&self, doc: &reader_core::Document, page: usize) -> Option<bool> {
        self.current_themed(doc, page, PageTheme::Original)
    }
}

pub fn effect(doc: u64, page: usize) -> rune::El {
    effect_themed(doc, page, PageTheme::Original)
}

#[cfg(feature = "gpu")]
mod gate;

#[cfg(feature = "gpu")]
mod imp {
    use super::{DirectHost, GpuConfig, GpuHeadlessMode, GpuHost, GpuHostAccess, Overlays, draw_ui, gate};
    use reader_core::display::ListOptions;
    use crate::layout::Rotation;
    use reader_core::display::vello_cpu::kurbo::{Affine, Rect};
    use reader_core::display::vello_cpu::peniko::Color;
    use reader_core::{CancelToken, Document, PageTheme, PixelRect, RenderRequest, Size, TileKey};
    use reader_render_gpu::{Clip, Gpu, PageScene, Placement, Presenter, Renderer, target_texture, wgpu};
    use rune::{El, Waker};
    use std::collections::{HashMap, HashSet};
    use std::path::{Path, PathBuf};
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Condvar, Mutex, OnceLock};

    /// Effect slot tag prefix: `MARK | page`.
    pub const MARK: u32 = 0x7000_0000;
    /// Scenes record at most at this scale: vectors stay sharp past it, images stop gaining
    /// detail (and a page past 65 k pixels can't be recorded).
    const MAX_SCALE: f32 = 8.0;
    /// Scenes kept, most recently wanted first.
    const KEEP: usize = 24;
    /// Soft byte cap for resident page scenes; visible scenes are never evicted by it.
    pub const DEFAULT_SCENE_BUDGET: usize = if cfg!(windows) { 64 << 20 } else { 128 << 20 };
    const WORKERS: usize = 2;

    /// The GPU path failed (no adapter, shaders that don't build): pages fall back to tiles.
    static FAILED: AtomicBool = AtomicBool::new(false);
    // A target can outlive a closed document. Heap addresses are recyclable, so every newly
    // installed scene gets a process-wide identity; copied cache entries keep that identity.
    static NEXT_SCENE_ID: AtomicUsize = AtomicUsize::new(1);

    fn trace_ms() -> f64 {
        static START: OnceLock<rune::time::Instant> = OnceLock::new();
        START.get_or_init(rune::time::now).elapsed().as_secs_f64() * 1e3
    }

    pub fn enabled() -> bool {
        std::env::var("READER_GPU").map_or(true, |v| v != "0")
    }

    /// The saved cache's first bytes: what it is and which build/adapter wrote it.
    /// Bumped from `DRGPUPC1` so caches written before end-to-end self-testing are rebuilt cleanly.
    const MAGIC: &[u8; 8] = b"DRGPUPC2";

    /// The build and adapter a cache belongs to: another version, architecture, GPU, backend,
    /// or driver starts afresh.
    fn build_id(adapter: &str) -> String {
        if adapter.is_empty() {
            format!("{} {}", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH)
        } else {
            format!("{} {} {adapter}", env!("CARGO_PKG_VERSION"), std::env::consts::ARCH)
        }
    }

    /// The saved pipeline cache's bytes, for the device (`create_pipeline_cache` is unsafe:
    /// drivers don't promise to parse damaged data safely). Only a file this build wrote, intact:
    /// `MAGIC`, the build's id (length-prefixed), the BLAKE3 hash of both and the data, the data.
    /// Anything else is ignored, and the pipelines compiled afresh.
    pub fn load_cache(file: &Path) -> Option<Vec<u8>> {
        load_cache_for(file, "")
    }

    fn load_cache_for(file: &Path, adapter: &str) -> Option<Vec<u8>> {
        let b = std::fs::read(file).ok()?;
        let rest = b.strip_prefix(MAGIC.as_slice())?;
        let (len, rest) = rest.split_first_chunk::<2>()?;
        let (id, rest) = rest.split_at_checked(u16::from_le_bytes(*len) as usize)?;
        let (sum, data) = rest.split_first_chunk::<32>()?;
        if id != build_id(adapter).as_bytes() {
            return None;
        }
        let mut h = blake3::Hasher::new();
        h.update(&b[..MAGIC.len() + 2 + id.len()]);
        h.update(data);
        (h.finalize() == blake3::Hash::from(*sum)).then(|| data.to_vec())
    }

    /// Save a pipeline cache's bytes for the next run, as [`load_cache`] reads them: in a folder
    /// of this user's own, a new 0600 file renamed into place (`reader_core::private`).
    pub fn save_cache(file: &Path, data: &[u8]) {
        save_cache_for(file, "", data);
    }

    fn save_cache_for(file: &Path, adapter: &str, data: &[u8]) {
        let id = build_id(adapter);
        let Ok(id_len) = u16::try_from(id.len()) else { return };
        let mut out = Vec::with_capacity(MAGIC.len() + 2 + id.len() + 32 + data.len());
        out.extend_from_slice(MAGIC);
        out.extend_from_slice(&id_len.to_le_bytes());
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

    fn now_secs() -> u64 {
        rune::time::system_now().duration_since(rune::time::UNIX_EPOCH).map_or(0, |d| d.as_secs())
    }

    fn remembered(p: &Path) -> Option<gate::Memory> {
        std::fs::read_to_string(p).ok().and_then(|s| gate::Memory::parse(&s))
    }

    fn remember(p: &Path, m: &gate::Memory) {
        if p.parent().is_some_and(|d| reader_core::private::dir(d).is_ok()) {
            let _ = reader_core::private::write(p, m.write().as_bytes());
        }
    }

    fn skip_at_launch(slow_file: Option<&Path>, id: &str) -> bool {
        let Some(p) = slow_file.filter(|_| gate::ENABLED) else { return false };
        let (skip, write) = gate::Memory::at_launch(remembered(p).as_ref(), id, now_secs());
        if let Some(m) = write {
            remember(p, &m);
        }
        skip
    }

    fn adapter_id<S>(f: &rune::Frame<'_, S>) -> Option<String> {
        let i = f.adapter()?.get_info();
        Some(format!("{} {:?} {} {}", i.name, i.backend, i.driver, i.driver_info).trim().to_string())
    }

    fn adapter_desc<S>(f: &rune::Frame<'_, S>) -> String {
        let Some(a) = f.adapter() else { return String::from("unknown GPU") };
        let i = a.get_info();
        let drv = format!("{} {}", i.driver.trim(), i.driver_info.trim());
        let drv = drv.trim();
        if drv.is_empty() {
            format!("{} ({:?})", i.name, i.backend)
        } else {
            format!("{} ({:?}, driver {drv})", i.name, i.backend)
        }
    }

    const FIRST_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

    /// The scale a page's scene records at for render scale `rs`.
    pub fn scene_scale(rs: f32) -> f32 {
        TileKey::quantize(rs.min(MAX_SCALE)) as f32 / 256.0
    }

    const UNDECIDED: u8 = 0;
    const CPU_FOR_NOW: u8 = 1;
    const READY: u8 = 2;
    const RACING: u8 = 3;

    #[derive(Clone, Default)]
    struct Entry {
        scene: Option<Arc<PageScene>>,
        scene_id: usize,
        wanted: f32,
        layers: u64,
        cpu_only: bool,
        tick: u64,
        stale: bool,
        rank: usize,
        pinned: bool,
        overflow: Option<(u32, u64, usize)>,
    }

    // Layers and scale may reuse an older picture while recording. A change of paper
    // cannot: two views can be reading the same page in different colours at once.
    #[derive(Clone, Copy, PartialEq, Eq, Hash)]
    struct SceneKey {
        doc: u64,
        page: usize,
        theme: PageTheme,
    }

    struct Job {
        doc: Document,
        key: SceneKey,
        scale: f32,
        layers: u64,
        pinned: bool,
    }

    struct State {
        map: HashMap<SceneKey, Entry>,
        queue: Vec<Job>,
        building: HashSet<(SceneKey, u32)>,
        tick: u64,
        waker: Option<Waker>,
        failed: HashSet<(u64, PageTheme)>,
        budget: usize,
        closed: bool,
    }

    impl Default for State {
        fn default() -> Self {
            Self {
                map: HashMap::new(),
                queue: Vec::new(),
                building: HashSet::new(),
                tick: 0,
                waker: None,
                failed: HashSet::new(),
                budget: DEFAULT_SCENE_BUDGET,
                closed: false,
            }
        }
    }

    impl State {
        fn entry_bytes(e: &Entry) -> usize {
            e.scene.as_ref().map_or(0, |s| s.bytes())
        }

        fn scene_bytes(&self) -> usize {
            self.map.values().map(Self::entry_bytes).sum()
        }

        fn current_tick_bytes(&self) -> usize {
            self.map.values().filter(|e| e.tick == self.tick).map(Self::entry_bytes).sum()
        }

        /// Trim to `KEEP` and `budget`. Visible/pinned entries of the current tick are never
        /// evicted by the byte cap; old ticks go first, then current-tick prefetch by reverse
        /// rank. Removed entries are returned so callers can drop their scenes outside the lock.
        fn prune(&mut self) -> Vec<Entry> {
            let mut dropped = Vec::new();
            let tick = self.tick;
            if self.map.len() > KEEP {
                let mut order: Vec<SceneKey> = self.map.keys().copied().collect();
                order.sort_by(|a, b| {
                    let ea = &self.map[a];
                    let eb = &self.map[b];
                    let ka = (ea.tick == tick && ea.pinned, ea.tick == tick, ea.tick, std::cmp::Reverse(ea.rank), a.doc, a.page, a.theme.to_bits());
                    let kb = (eb.tick == tick && eb.pinned, eb.tick == tick, eb.tick, std::cmp::Reverse(eb.rank), b.doc, b.page, b.theme.to_bits());
                    kb.cmp(&ka)
                });
                for k in order.into_iter().skip(KEEP) {
                    if let Some(e) = self.map.remove(&k) {
                        dropped.push(e);
                    }
                }
            }
            loop {
                if self.scene_bytes() <= self.budget {
                    break;
                }
                let victim = self
                    .map
                    .iter()
                    .filter(|(_, e)| !(e.tick == tick && e.pinned) && e.scene.as_ref().is_some_and(|s| s.bytes() > 0))
                    .min_by_key(|(k, e)| (e.tick == tick, e.tick, std::cmp::Reverse(e.rank), k.doc, k.page, k.theme.to_bits()))
                    .map(|(k, _)| *k);
                let Some(k) = victim else { break };
                if self.map.get(&k).is_some_and(|e| e.tick == tick && !e.pinned) {
                    let e = self.map.get_mut(&k).expect("victim present");
                    let bytes = Self::entry_bytes(e);
                    let scale_bits = e.scene.as_ref().map_or(e.wanted.to_bits(), |s| s.scale().to_bits());
                    let layers = e.layers;
                    let scene = e.scene.take();
                    e.overflow = Some((scale_bits, layers, bytes));
                    dropped.push(Entry { scene, ..Default::default() });
                } else if let Some(e) = self.map.remove(&k) {
                    dropped.push(e);
                }
            }
            if !dropped.is_empty() {
                let present: HashSet<SceneKey> = self.map.keys().copied().collect();
                self.queue.retain(|j| present.contains(&j.key));
            }
            dropped
        }

        /// Remember a failed `(doc, theme)`. Custom themes are unbounded in number while colours
        /// are being edited, so keep at most `FAILED_CUSTOM_CAP` per document.
        fn add_failed(&mut self, doc: u64, theme: PageTheme) {
            if theme.is_custom() {
                let custom = self.failed.iter().filter(|(d, t)| *d == doc && t.is_custom()).count();
                if custom >= FAILED_CUSTOM_CAP {
                    self.failed.retain(|(d, t)| !(*d == doc && t.is_custom()));
                }
            }
            self.failed.insert((doc, theme));
        }
    }

    const FAILED_CUSTOM_CAP: usize = 8;

    /// Page scenes for the GPU, built on background threads.
    ///
    /// Starts in `CPU_FOR_NOW` in interactive windows (and in embedded widgets without a GPU
    /// compositor), so pages render seamlessly via CPU tiles until a [`PageCompositor`] attaches
    /// and compiles pipelines.
    pub struct Scenes {
        shared: Arc<(Mutex<State>, Condvar)>,
        landed: Arc<AtomicBool>,
        trace: bool,
        ready: std::sync::atomic::AtomicU8,
        started: AtomicBool,
    }

    impl Scenes {
        /// `None` unless the GPU path is switched on.
        pub fn new(trace: bool) -> Option<Self> {
            Self::new_with_headless(trace, rune::is_headless())
        }

        /// Explicit headless control: embedded widgets that may not have a GPU compositor pass
        /// `headless_gpu = false` so they fall back to CPU tiles cleanly when headless.
        pub fn new_with_headless(trace: bool, headless_gpu: bool) -> Option<Self> {
            if !enabled() {
                return None;
            }
            let shared: Arc<(Mutex<State>, Condvar)> = Default::default();
            let landed = Arc::new(AtomicBool::new(false));
            let ready = if headless_gpu { UNDECIDED } else { CPU_FOR_NOW };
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

        fn clear(&self) {
            let (lock, cv) = &*self.shared;
            let dropped = {
                let mut st = lock.lock().unwrap();
                if st.map.is_empty() && st.queue.is_empty() {
                    return;
                }
                let dropped: Vec<Entry> = st.map.drain().map(|(_, e)| e).collect();
                st.queue.clear();
                dropped
            };
            drop(dropped);
            cv.notify_all();
        }

        /// Pages draw on the GPU (a window has settled on it).
        pub fn on_gpu(&self) -> bool {
            self.ready.load(Ordering::Acquire) == READY
        }

        /// The compositor has installed pipelines (either racing with CPU tiles or settled).
        pub fn active(&self) -> bool {
            matches!(self.ready.load(Ordering::Acquire), RACING | READY | UNDECIDED)
        }

        fn has_all(&self, doc: u64, mut pages: std::ops::Range<usize>, theme: PageTheme, expected_scale: Option<f32>) -> bool {
            let st = self.shared.0.lock().unwrap();
            st.failed.contains(&(doc, theme))
                || pages.all(|page| {
                    st.map.get(&SceneKey { doc, page, theme }).is_some_and(|e| {
                        e.cpu_only || (!e.stale && e.scene.as_ref().is_some_and(|s| expected_scale.is_none_or(|want| s.scale() == want)))
                    })
                })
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

        pub fn landed_waker(&self) -> Option<Waker> {
            let w = self.shared.0.lock().unwrap().waker.clone()?;
            let landed = self.landed.clone();
            Some(std::sync::Arc::new(move || {
                landed.store(true, Ordering::Release);
                w();
            }))
        }

        pub fn take_landed(&self) -> bool {
            let landed = self.landed.swap(false, Ordering::AcqRel);
            // Device loss is reported without the host state. Replan each active view
            // once on its next poll, even if its CPU tiles were already discarded.
            if FAILED.load(Ordering::Relaxed) && self.active() {
                self.ready.store(CPU_FOR_NOW, Ordering::Release);
                return true;
            }
            landed
        }

        pub fn want_themed(&self, doc: &Document, pages: impl IntoIterator<Item = usize>, scale: f32, theme: PageTheme) {
            self.want_in(doc, pages, scale, theme, true);
        }

        pub fn want_more_themed(&self, doc: &Document, pages: impl IntoIterator<Item = usize>, scale: f32, theme: PageTheme) {
            self.want_in(doc, pages, scale, theme, false);
        }

        /// Plan several `(doc, pages, scale, theme)` batches in priority order under a single
        /// lock and tick, pruning `st.map` after every batch has stamped its entries so a
        /// stationary split pane's visible scenes are never evicted by the focused pane's
        /// scroll.
        pub fn want_batches(&self, batches: &[(&Document, &[usize], f32, PageTheme)]) {
            self.want_batches_visible(batches.len(), batches);
        }

        /// Like [`Self::want_batches`], but only the first `visible_batches` batches are on-screen.
        /// They stay pinned against the byte budget; later batches are prefetch and are evicted
        /// first (oldest ticks first, then reverse rank) once the budget is exceeded.
        pub fn want_batches_visible(&self, visible_batches: usize, batches: &[(&Document, &[usize], f32, PageTheme)]) {
            if FAILED.load(Ordering::Relaxed) {
                self.clear();
                return;
            }
            self.start();
            let (lock, cv) = &*self.shared;
            let dropped = {
                let mut st = lock.lock().unwrap();
                st.tick += 1;
                let tick = st.tick;
                let mut planned = 0usize;
                let mut rank = 0usize;
                let mut queue = Vec::new();
                for (bi, &(doc, pages, raw_scale, theme)) in batches.iter().enumerate() {
                    if planned >= KEEP {
                        break;
                    }
                    let pinned = bi < visible_batches;
                    let scale = scene_scale(raw_scale);
                    let (id, layers) = (doc.id(), doc.layer_generation());
                    if st.failed.contains(&(id, theme)) {
                        continue;
                    }
                    for &page in pages {
                        if planned >= KEEP {
                            break;
                        }
                        let key = SceneKey { doc: id, page, theme };
                        let building = st.building.contains(&(key, scale.to_bits()));
                        let push = {
                            let e = st.map.entry(key).or_default();
                            if e.tick == tick {
                                continue;
                            }
                            let page_rank = rank;
                            rank += 1;
                            e.tick = tick;
                            e.pinned = pinned;
                            e.rank = page_rank;
                            planned += 1;
                            if pinned {
                                e.overflow = None;
                            }
                            if e.cpu_only {
                                continue;
                            }
                            e.wanted = scale;
                            !(building || (!e.stale && e.layers == layers && e.scene.as_ref().is_some_and(|s| s.scale() == scale)))
                        };
                        if push {
                            let current = st.current_tick_bytes();
                            let known = if pinned {
                                0
                            } else {
                                st.map
                                    .get(&key)
                                    .and_then(|e| e.overflow)
                                    .filter(|&(sb, ly, _)| sb == scale.to_bits() && ly == layers)
                                    .map_or(0, |(_, _, b)| b)
                            };
                            if pinned || (current < st.budget && (known == 0 || current.saturating_add(known) <= st.budget)) {
                                queue.push(Job { doc: doc.clone(), key, scale, layers, pinned });
                            }
                        }
                    }
                }
                st.queue = queue;
                let dropped = st.prune();
                if self.trace && !st.queue.is_empty() {
                    eprintln!("trace: gpu: want {} page scene(s)", st.queue.len());
                }
                dropped
            };
            drop(dropped);
            cv.notify_all();
        }

        fn want_in(&self, doc: &Document, pages: impl IntoIterator<Item = usize>, scale: f32, theme: PageTheme, fresh: bool) {
            if FAILED.load(Ordering::Relaxed) {
                self.clear();
                return;
            }
            self.start();
            let scale = scene_scale(scale);
            let (lock, cv) = &*self.shared;
            let dropped = {
                let mut st = lock.lock().unwrap();
                if fresh {
                    st.tick += 1;
                }
                let tick = st.tick;
                let (id, layers) = (doc.id(), doc.layer_generation());
                if st.failed.contains(&(id, theme)) {
                    if fresh {
                        st.queue.clear();
                    }
                    return;
                }
                let mut planned = if fresh { 0 } else { st.map.values().filter(|e| e.tick == tick).count() };
                let mut rank = if fresh {
                    0
                } else {
                    st.map.values().filter(|e| e.tick == tick).map(|e| e.rank + 1).max().unwrap_or(0)
                };
                let mut queue = Vec::new();
                for page in pages {
                    if planned >= KEEP {
                        break;
                    }
                    let key = SceneKey { doc: id, page, theme };
                    let building = st.building.contains(&(key, scale.to_bits()));
                    {
                        let e = st.map.entry(key).or_default();
                        if e.tick == tick {
                            continue;
                        }
                        e.tick = tick;
                        e.pinned = true;
                        e.overflow = None;
                        e.rank = rank;
                        rank += 1;
                        planned += 1;
                        if e.cpu_only {
                            continue;
                        }
                        e.wanted = scale;
                        if building || (!e.stale && e.layers == layers && e.scene.as_ref().is_some_and(|s| s.scale() == scale)) {
                            continue;
                        }
                    }
                    queue.push(Job { doc: doc.clone(), key, scale, layers, pinned: true });
                }
                if fresh {
                    st.queue = queue;
                } else {
                    st.queue.extend(queue);
                }
                let dropped = st.prune();
                if self.trace && !st.queue.is_empty() {
                    eprintln!("trace: gpu: want {} page scene(s) at {scale}", st.queue.len());
                }
                dropped
            };
            drop(dropped);
            cv.notify_all();
        }

        pub fn replace_doc(&self, old: u64, new: u64, pairs: &[(usize, usize)], redrawn: &HashSet<usize>) {
            let (lock, cv) = &*self.shared;
            let (olds, pruned) = {
                let mut st = lock.lock().unwrap();
                let olds: HashMap<_, Entry> = st
                    .map
                    .extract_if(|k, _| k.doc == old)
                    .map(|(k, e)| ((k.page, k.theme), e))
                    .collect();
                let mut themes: HashSet<PageTheme> = olds.keys().map(|&(_, theme)| theme).collect();
                themes.extend(st.failed.iter().filter(|(d, _)| *d == old).map(|&(_, theme)| theme));
                for theme in themes {
                    for &(p, page) in pairs {
                        if let Some(e) = olds.get(&(p, theme)) {
                            st.map.insert(SceneKey { doc: new, page, theme }, Entry { overflow: None, ..e.clone() });
                        }
                    }
                    for &page in redrawn {
                        let key = SceneKey { doc: new, page, theme };
                        match olds.get(&(page, theme)) {
                            Some(e) if e.cpu_only => {
                                st.map.entry(key).or_insert(Entry { scene: None, overflow: None, ..e.clone() });
                            }
                            Some(e) if e.scene.is_some() => {
                                st.map.entry(key).or_insert(Entry { stale: true, overflow: None, ..e.clone() });
                            }
                            _ => {}
                        }
                    }
                    if st.failed.remove(&(old, theme)) {
                        st.add_failed(new, theme);
                    }
                }
                st.queue.retain(|j| j.doc.id() != old);
                let pruned = st.prune();
                (olds, pruned)
            };
            drop(olds);
            drop(pruned);
            cv.notify_all();
        }

        pub fn forget(&self, doc: u64) {
            let (lock, cv) = &*self.shared;
            let dropped = {
                let mut st = lock.lock().unwrap();
                let dropped: Vec<Entry> = st.map.extract_if(|k, _| k.doc == doc).map(|(_, e)| e).collect();
                st.failed.retain(|(d, _)| *d != doc);
                st.queue.retain(|j| j.doc.id() != doc);
                dropped
            };
            drop(dropped);
            cv.notify_all();
        }

        pub fn set_budget(&self, bytes: usize) {
            let dropped = {
                let mut st = self.shared.0.lock().unwrap();
                if bytes > st.budget {
                    for e in st.map.values_mut() {
                        e.overflow = None;
                    }
                }
                st.budget = bytes;
                st.prune()
            };
            drop(dropped);
        }

        pub fn budget(&self) -> usize {
            self.shared.0.lock().unwrap().budget
        }

        pub fn usage(&self) -> (usize, usize) {
            let st = self.shared.0.lock().unwrap();
            (st.scene_bytes(), st.map.values().filter(|e| e.scene.is_some()).count())
        }

        /// Drop scenes and queued jobs outside `keep` (matching document, page range and theme),
        /// except zero-byte `cpu_only` marks for kept documents. Returns the scene bytes freed.
        pub fn trim_keeping(&self, keep: &[(u64, std::ops::Range<usize>, PageTheme)]) -> usize {
            let kept = |k: &SceneKey| keep.iter().any(|(doc, pages, theme)| *doc == k.doc && *theme == k.theme && pages.contains(&k.page));
            let doc_kept = |doc: u64| keep.iter().any(|(d, _, _)| *d == doc);
            let (freed, dropped) = {
                let mut st = self.shared.0.lock().unwrap();
                st.queue.retain(|j| kept(&j.key));
                let mut freed = 0usize;
                let dropped: Vec<Entry> = st
                    .map
                    .extract_if(|k, e| !kept(k) && (!e.cpu_only || !doc_kept(k.doc)))
                    .map(|(_, e)| {
                        freed += State::entry_bytes(&e);
                        e
                    })
                    .collect();
                (freed, dropped)
            };
            drop(dropped);
            freed
        }

        pub fn invalidate_doc_layers(&self, doc: u64) {
            let (lock, cv) = &*self.shared;
            let mut st = lock.lock().unwrap();
            for (k, e) in st.map.iter_mut() {
                if k.doc == doc {
                    e.overflow = None;
                    if e.scene.is_some() {
                        e.stale = true;
                    }
                }
            }
            st.queue.retain(|j| j.doc.id() != doc);
            drop(st);
            cv.notify_all();
        }

        pub fn get(&self, doc: u64, page: usize) -> Option<Arc<PageScene>> {
            self.get_themed(doc, page, PageTheme::Original)
        }

        pub fn get_themed(&self, doc: u64, page: usize, theme: PageTheme) -> Option<Arc<PageScene>> {
            self.get_themed_with_id(doc, page, theme).map(|(scene, _)| scene)
        }

        fn get_themed_with_id(&self, doc: u64, page: usize, theme: PageTheme) -> Option<(Arc<PageScene>, usize)> {
            if FAILED.load(Ordering::Relaxed) || self.ready.load(Ordering::Acquire) == CPU_FOR_NOW {
                return None;
            }
            let st = self.shared.0.lock().unwrap();
            if st.failed.contains(&(doc, theme)) {
                return None;
            }
            st.map
                .get(&SceneKey { doc, page, theme })
                .filter(|e| !e.cpu_only)
                .and_then(|e| e.scene.clone().map(|scene| (scene, e.scene_id)))
        }

        pub fn draws_themed(&self, doc: u64, page: usize, theme: PageTheme) -> bool {
            if FAILED.load(Ordering::Relaxed) || matches!(self.ready.load(Ordering::Acquire), CPU_FOR_NOW | RACING) {
                return false;
            }
            let st = self.shared.0.lock().unwrap();
            !st.failed.contains(&(doc, theme)) && !st.map.get(&SceneKey { doc, page, theme }).is_some_and(|e| e.cpu_only)
        }

        pub fn fail(&self, docs: &[u64], why: &str) {
            self.fail_docs(docs.iter().map(|&doc| (doc, PageTheme::Original)), why);
        }

        fn fail_docs(&self, docs: impl ExactSizeIterator<Item = (u64, PageTheme)>, why: &str) {
            let count = docs.len();
            let waker = {
                let mut st = self.shared.0.lock().unwrap();
                for (doc, theme) in docs {
                    st.add_failed(doc, theme);
                }
                st.waker.clone()
            };
            tracing::warn!("GPU pages failed ({why}); drawing {count} document(s) with the CPU");
            self.landed.store(true, Ordering::Release);
            if let Some(w) = waker {
                w();
            }
        }

        pub fn fail_pages(&self, pages: &[(u64, usize)], why: &str) {
            self.fail_keys(pages.iter().map(|&(doc, page)| SceneKey { doc, page, theme: PageTheme::Original }), why);
        }

        fn fail_keys(&self, pages: impl ExactSizeIterator<Item = SceneKey>, why: &str) {
            let count = pages.len();
            let waker = {
                let mut st = self.shared.0.lock().unwrap();
                for p in pages {
                    let e = st.map.entry(p).or_default();
                    (e.cpu_only, e.scene, e.overflow) = (true, None, None);
                }
                st.waker.clone()
            };
            tracing::warn!("GPU pages failed ({why}); drawing {count} page(s) with the CPU");
            self.landed.store(true, Ordering::Release);
            if let Some(w) = waker {
                w();
            }
        }

        pub fn has_themed(&self, doc: u64, page: usize, theme: PageTheme) -> bool {
            self.get_themed(doc, page, theme).is_some()
        }

        pub fn current_themed(&self, doc: &Document, page: usize, theme: PageTheme) -> Option<bool> {
            if FAILED.load(Ordering::Relaxed) || self.ready.load(Ordering::Acquire) == CPU_FOR_NOW {
                return None;
            }
            let st = self.shared.0.lock().unwrap();
            if st.failed.contains(&(doc.id(), theme)) {
                return None;
            }
            match st.map.get(&SceneKey { doc: doc.id(), page, theme }) {
                Some(e) if e.cpu_only => None,
                Some(e) => Some(!e.stale && e.layers == doc.layer_generation() && e.scene.as_ref().is_some_and(|s| s.scale() == e.wanted)),
                None => Some(false),
            }
        }

        pub fn idle(&self) -> bool {
            let st = self.shared.0.lock().unwrap();
            st.queue.is_empty() && st.building.is_empty() && !self.landed.load(Ordering::Acquire)
        }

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

    impl Drop for Scenes {
        fn drop(&mut self) {
            let (lock, cv) = &*self.shared;
            let dropped = {
                let mut st = lock.lock().unwrap();
                st.closed = true;
                let dropped: Vec<Entry> = st.map.drain().map(|(_, e)| e).collect();
                st.queue.clear();
                st.building.clear();
                st.failed.clear();
                st.waker = None;
                dropped
            };
            cv.notify_all();
            drop(dropped);
        }
    }

    fn worker(shared: Arc<(Mutex<State>, Condvar)>, landed: Arc<AtomicBool>, trace: bool) {
        reader_core::memtag::set(reader_core::memtag::Tag::Scene);
        let (lock, cv) = &*shared;
        loop {
            let job = {
                let mut st = lock.lock().unwrap();
                loop {
                    if st.closed {
                        return;
                    }
                    let current = st.current_tick_bytes();
                    let idx = st.queue.iter().position(|j| {
                        if j.pinned {
                            return true;
                        }
                        if current >= st.budget {
                            return false;
                        }
                        let known = st
                            .map
                            .get(&j.key)
                            .and_then(|e| e.overflow)
                            .filter(|&(sb, ly, _)| sb == j.scale.to_bits() && ly == j.layers)
                            .map_or(0, |(_, _, b)| b);
                        known == 0 || current.saturating_add(known) <= st.budget
                    });
                    if let Some(idx) = idx {
                        let job = st.queue.remove(idx);
                        st.building.insert((job.key, job.scale.to_bits()));
                        break job;
                    }
                    if !st.queue.is_empty() {
                        st.queue.clear();
                    }
                    drop(st);
                    reader_core::trim_thread_caches();
                    st = lock.lock().unwrap();
                    if !st.queue.is_empty() || st.closed {
                        continue;
                    }
                    st = cv.wait(st).unwrap();
                }
            };
            let key = (job.key, job.scale.to_bits());
            let t = rune::time::now();
            let size = job.doc.page_size(job.key.page).map(|s| (s.w, s.h)).unwrap_or((1.0, 1.0));
            let list = job.doc.display_list(job.key.page, job.scale, ListOptions { theme: job.key.theme, no_zoom: false, ..ListOptions::default() });
            let scene = list.as_ref().map(|l| Arc::new(PageScene::from_list(l, job.key.page, size)));
            drop(list);
            job.doc.forget_lists(job.key.page..job.key.page + 1, true);
            if trace {
                eprintln!(
                    "trace: gpu: page {} scene at {} in {:.1} ms{}",
                    job.key.page + 1,
                    job.scale,
                    t.elapsed().as_secs_f64() * 1e3,
                    if scene.is_none() { " (no display list: CPU tiles)" } else { "" }
                );
            }
            let (waker, dropped, notify) = {
                let mut st = lock.lock().unwrap();
                if st.closed {
                    return;
                }
                st.building.remove(&key);
                let mut updated = false;
                if let Some(e) = st.map.get_mut(&job.key)
                    && job.layers >= e.layers
                    && job.scale == e.wanted
                {
                    match scene {
                        Some(s) => {
                            e.scene_id = NEXT_SCENE_ID.try_update(Ordering::Relaxed, Ordering::Relaxed, |id| id.checked_add(1)).expect("scene identities exhausted");
                            e.scene = Some(s);
                            e.cpu_only = false;
                            e.overflow = None;
                        }
                        None => (e.cpu_only, e.scene, e.overflow) = (true, None, None),
                    }
                    e.stale = job.layers != job.doc.layer_generation();
                    e.layers = job.layers;
                    updated = true;
                }
                let dropped = st.prune();
                let notify = updated && st.map.get(&job.key).is_some_and(|e| e.cpu_only || e.scene.is_some());
                let waker = if notify { st.waker.clone() } else { None };
                (waker, dropped, notify)
            };
            drop(dropped);
            if notify {
                landed.store(true, Ordering::Release);
                if let Some(w) = waker {
                    w();
                }
            }
        }
    }

    /// The effect slot a page's GPU drawing goes in; size it to the page.
    pub fn effect_themed(doc: u64, page: usize, theme: PageTheme) -> El {
        effect_themed_rotated(doc, page, theme, Rotation::Cw0)
    }

    /// The effect slot a page's GPU drawing goes in, turned clockwise by `rotation`.
    pub fn effect_themed_rotated(doc: u64, page: usize, theme: PageTheme, rotation: Rotation) -> El {
        let bits = theme.to_bits();
        // PageTheme::to_bits uses only bits 0..56, so the top two bits carry the quarter-turn
        // view rotation (0..3) alongside it in the slot's bit-exact payload.
        debug_assert_eq!(bits >> 62, 0);
        let bits = bits | ((u64::from(rotation.quarter_turns())) << 62);
        rune::effect(MARK | page as u32).effect_data([
            doc as f32,
            page as f32,
            f32::from_bits(bits as u32),
            f32::from_bits((bits >> 32) as u32),
        ])
    }

    /// The exact (no trig) page-space-to-slot transform for a scene of `scene_size` points
    /// placed in a slot `rect = [x, y, w, h]`, turned clockwise by `rotation`.
    pub(crate) fn placement_transform(rect: [f32; 4], scene_size: (f32, f32), rotation: Rotation) -> Affine {
        let (sw, sh) = (scene_size.0 as f64, scene_size.1 as f64);
        let disp_w = if rotation.swaps_axes() { sh } else { sw };
        let k = rect[2] as f64 / disp_w;
        let turn = match rotation {
            Rotation::Cw0 => Affine::IDENTITY,
            Rotation::Cw90 => Affine::new([0.0, 1.0, -1.0, 0.0, sh, 0.0]),
            Rotation::Cw180 => Affine::new([-1.0, 0.0, 0.0, -1.0, sw, sh]),
            Rotation::Cw270 => Affine::new([0.0, -1.0, 1.0, 0.0, 0.0, sw]),
        };
        Affine::translate((rect[0] as f64, rect[1] as f64)) * Affine::scale(k) * turn
    }

    struct Site {
        index: u32,
        rect: [f32; 4],
        clip: [f32; 4],
        scene: Arc<PageScene>,
        scene_id: usize,
        key: SceneKey,
        rotation: Rotation,
    }
    // The trailing bool records whether the site was actually visible in `eng.target`
    // (non-empty clipped intersection), so
    // a heavy scene scrolling in from clipped-out still runs `render_complete` + `presize`.
    // The rotation is part of the identity so a turn always invalidates `eng.drawn` and never
    // takes `moved_only`'s pan shift path (even for a 180 turn on a rectangular page or a 90
    // turn on a square one, where rect and clip are unchanged).
    type Drawn = ((usize, PageTheme, Rotation), [f32; 4], [f32; 4], bool);

    /// Consecutive async overflow retries (`again`) before demoting the page to CPU tiles.
    const MAX_RETRIES: u32 = 12;

    #[derive(Clone, Copy, Debug, PartialEq, Eq)]
    enum Retry {
        Ok,
        Again,
        GiveUp,
    }

    /// Per-engine frame-activity flags driving `PageCompositor::animating` and overflow retries.
    #[derive(Default)]
    struct Activity {
        unchecked: bool,
        busy: bool,
        retries: u32,
        stalls: u32,
    }

    impl Activity {
        fn animating(&self) -> bool {
            self.unchecked || self.busy
        }

        /// No GPU page sites are on screen (e.g. page-grid view uses CPU bitmaps). Clears
        /// `busy`/`unchecked`/`retries` so `animating()` drops to `false` instead of spinning.
        /// Returns `(free_work, clear_drawn)`.
        fn on_empty(&mut self, report: Option<bool>) -> (bool, bool) {
            let was_unchecked = self.unchecked;
            // `free_pooled_buffers` only drops already-submitted `wgpu::Buffer` handles (never
            // calling `destroy`), so the backend keeps in-flight buffers alive until completion;
            // releasing unconditionally avoids stranding up to 1 GiB while parked in grid view.
            let free_work = self.busy;
            // If the last frame's report hadn't arrived or reported overflow, don't reuse its
            // target pixels (or its pending overflow report) when returning to page view.
            let clear_drawn = was_unchecked && report != Some(true);
            self.busy = false;
            self.unchecked = false;
            self.retries = 0;
            (free_work, clear_drawn)
        }

        /// Fold a completed async `last_frame_ok` report into the retry state.
        fn on_report(&mut self, ok: bool) -> Retry {
            self.unchecked = false;
            if ok {
                self.retries = 0;
                Retry::Ok
            } else if self.retries >= MAX_RETRIES {
                Retry::GiveUp
            } else {
                self.retries += 1;
                Retry::Again
            }
        }

        /// A frame stalled, errored, or exhausted retries. Returns `true` on the first failure
        /// (demote only the failing pages; subsequent failures demote the whole document).
        fn on_failed(&mut self) -> bool {
            self.stalls += 1;
            self.unchecked = false;
            self.busy = false;
            self.retries = 0;
            self.stalls == 1
        }
    }

    struct Engine {
        gpu: Gpu,
        renderer: Renderer,
        presenter: Presenter,
        target: Option<(wgpu::Texture, wgpu::TextureView)>,
        /// What the target shows: `((scene_id, theme), device_rect, clip_rect, visible)` per slot.
        /// Including `clip_rect` ensures sub-rect widget moves or resizes re-render cleanly.
        drawn: Vec<Drawn>,
        activity: Activity,
    }

    type Check = (std::time::Duration, f64, std::sync::mpsc::Receiver<Option<(std::time::Duration, f64)>>);

    /// Rounded device-pixel bounds shared by `Placement::visible` and `Presenter`, or `None` when
    /// degenerate, inverted, non-finite, or completely outside the target.
    fn clipped_bounds(r: [f32; 4], c: [f32; 4], (w, h): (u32, u32)) -> Option<[f32; 4]> {
        if !r.iter().all(|v| v.is_finite()) || !c.iter().all(|v| v.is_finite()) || !(r[2] > 0.0 && r[3] > 0.0 && c[2] > c[0] && c[3] > c[1]) {
            return None;
        }
        let b = [
            r[0].max(c[0].round()).max(0.0),
            r[1].max(c[1].round()).max(0.0),
            (r[0] + r[2]).min(c[2].round()).min(w as f32),
            (r[1] + r[3]).min(c[3].round()).min(h as f32),
        ];
        (b[2] > b[0] && b[3] > b[1]).then_some(b)
    }

    fn moved_only(drawn: &[Drawn], now: &[Drawn], (w, h): (u32, u32)) -> Option<[f32; 2]> {
        const CLIP_EPS: f32 = 1e-3;
        const SHIFT_EPS: f32 = 0.05;
        if drawn.len() != now.len() {
            return None;
        }
        let (first_then, first_now) = (drawn.first()?.1, now.first()?.1);
        let d = [first_now[0] - first_then[0], first_now[1] - first_then[1]];
        if !(d[0].is_finite() && d[1].is_finite()) {
            return None;
        }
        for ((p, a, ca, _), (q, b, cb, _)) in drawn.iter().zip(now) {
            if p != q
                || !a.iter().all(|v| v.is_finite())
                || !b.iter().all(|v| v.is_finite())
                || (a[2] - b[2]).abs() > 0.5
                || (a[3] - b[3]).abs() > 0.5
                || (b[0] - a[0] - d[0]).abs() > SHIFT_EPS
                || (b[1] - a[1] - d[1]).abs() > SHIFT_EPS
                || (0..4).any(|i| !ca[i].is_finite() || !cb[i].is_finite() || (ca[i] - cb[i]).abs() > CLIP_EPS)
            {
                return None;
            }
            // Both Renderer and Presenter use the same rounded clip partition (`c.round()`).
            let Some(shown) = clipped_bounds(*b, *cb, (w, h)) else {
                continue;
            };
            let then = clipped_bounds(*a, *ca, (w, h))?;
            // Presenter samples `floor(pos.xy - d)`. Reject any shift that would step outside what
            // Renderer painted for this site, so a pan can never expose unrendered pixels or read
            // across a split divider into the neighbouring pane.
            if shown[0] - d[0] < then[0] - CLIP_EPS
                || shown[1] - d[1] < then[1] - CLIP_EPS
                || shown[2] - d[0] > then[2] + CLIP_EPS
                || shown[3] - d[1] > then[3] + CLIP_EPS
            {
                return None;
            }
        }
        Some(d)
    }

    fn reference<S, H: GpuHostAccess<S>>(host: &S, access: &H, sites: &[Site], w: u32, h: u32) -> std::sync::mpsc::Receiver<Option<(std::time::Duration, f64)>> {
        let jobs: Vec<(Document, SceneKey, f32, PixelRect)> = sites
            .iter()
            .filter_map(|s| {
                let d = access.document(host, s.key.doc)?;
                let (r, c) = (s.rect, s.clip);
                let [x0, y0, x1, y1] = clipped_bounds(r, c, (w, h))?;
                let size = d.page_size(s.key.page).ok()?;
                let display_w = if s.rotation.swaps_axes() { size.h } else { size.w };
                let scale = r[2] / display_w;
                if !scale.is_finite() || scale <= 0.0 {
                    return None;
                }
                let display = reader_core::Rect::new(x0 - r[0], y0 - r[1], x1 - r[0], y1 - r[1]);
                let core = s.rotation.rect_to_page(display, Size::new(size.w * scale, size.h * scale));
                let x = core.x0.max(0.0) as u32;
                let y = core.y0.max(0.0) as u32;
                let w = ((core.x1 - core.x0).ceil() as u32).max(1);
                let h = ((core.y1 - core.y0).ceil() as u32).max(1);
                Some((d, s.key, scale, PixelRect::new(x, y, w, h)))
            })
            .collect();
        let threads = std::thread::available_parallelism().map(|n| n.get().saturating_sub(2)).unwrap_or(4).clamp(2, 8) as u16;
        let waker = access.waker(host);
        let (tx, rx) = std::sync::mpsc::channel();
        let _ = std::thread::Builder::new().name("gpu-reference".into()).spawn(move || {
            let c0 = gate::Clock::now();
            let t = rune::time::now();
            let ok = !jobs.is_empty()
                && jobs.iter().all(|(d, key, scale, region)| {
                    let mut req = RenderRequest::page(key.page, *scale).region(*region);
                    req.theme = key.theme;
                    req.threads = threads;
                    req.no_zoom = false;
                    d.render(&req, &CancelToken::new()).is_ok()
                });
            let took = t.elapsed();
            let others = c0.and_then(|c| Some(gate::Clock::now()?.since(&c).1));
            for (d, key, ..) in &jobs {
                d.forget_lists(key.page..key.page + 1, false);
            }
            let _ = tx.send(others.filter(|_| ok).map(|o| (took, o)));
            if let Some(w) = waker {
                w();
            }
        });
        rx
    }

    impl Engine {
        fn failed(&mut self, scenes: Option<&Scenes>, sites: &[Site], why: &str) {
            let first = self.activity.on_failed();
            self.drawn.clear();
            self.renderer.discard_pending();
            let Some(scenes) = scenes else { return };
            if first {
                scenes.fail_keys(sites.iter().map(|s| s.key), why);
            } else {
                scenes.fail_docs(sites.iter().map(|s| (s.key.doc, s.key.theme)), why);
            }
        }
    }

    /// Draws GPU PDF pages into Rune's frame at their effect slots, clipped strictly to each
    /// widget's allocated Rune rect and rounded clip.
    #[derive(Default)]
    pub struct PageCompositor {
        config: GpuConfig,
        key: Option<rune::compose::DeviceKey>,
        eng: Option<Engine>,
        pending: Option<(wgpu::Device, Compiling)>,
        settle: bool,
        gate: gate::Gate,
        clock: Option<(rune::time::Instant, gate::Clock)>,
        check: Option<Check>,
        references: usize,
        frames: gate::Frames,
        slow: bool,
        drew: bool,
    }

    type Compiling = std::sync::mpsc::Receiver<reader_core::Result<(Renderer, Presenter)>>;

    static BUILDS: Mutex<Vec<std::thread::JoinHandle<()>>> = Mutex::new(Vec::new());
    const SETTLE: std::time::Duration = std::time::Duration::from_secs(10);

    /// Wait for any in-flight GPU pipeline builds before process exit so driver exit handlers
    /// never tear down state while a build thread is inside the driver.
    pub fn settle() {
        settle_with(Vec::new());
    }

    /// Retire extra host pipelines under the same driver-shutdown deadline.
    pub fn settle_with(mut builds: Vec<std::thread::JoinHandle<()>>) {
        builds.append(&mut *BUILDS.lock().unwrap_or_else(|e| e.into_inner()));
        let t = rune::time::now();
        let n = builds.len();
        for b in builds {
            while !b.is_finished() && t.elapsed() < SETTLE {
                std::thread::sleep(std::time::Duration::from_millis(5));
            }
            if !b.is_finished() {
                tracing::warn!("GPU pipelines still building after {SETTLE:?} at exit: leaving without exit handlers");
                use std::io::Write;
                let _ = std::io::stdout().flush();
                #[cfg(unix)]
                // SAFETY: _exit takes no pointers and ends the process at once.
                unsafe {
                    libc::_exit(0)
                };
            }
            let _ = b.join();
        }
        if n > 0 && std::env::var_os("READER_TRACE").is_some() {
            eprintln!("trace: {:>7.1} ms gpu: {n} pipeline builds settled before exit in {:.1} ms", trace_ms(), t.elapsed().as_secs_f64() * 1e3);
        }
    }

    type BuildAttempt = (reader_core::Result<(Renderer, Presenter)>, Option<wgpu::PipelineCache>, f64);

    fn compile_and_verify(
        handle: &rune::compose::GpuHandle,
        cache_bytes: Option<&[u8]>,
        adapter_label: &str,
        surface_format: wgpu::TextureFormat,
        trace: bool,
    ) -> Option<BuildAttempt> {
        let t_build = rune::time::now();
        handle.with(|device, queue| {
            let cache = reader_render_gpu::pipeline_cache(device, cache_bytes);
            let errors = device.error_gen();
            let built = Renderer::with_cache(device, cache.clone()).and_then(|r| {
                let presenter = Presenter::new(device);
                if device.error_gen() != errors {
                    return Err(reader_core::Error::new(reader_core::ErrorKind::Render, "GPU page pipeline rejected"));
                }
                Ok((r, presenter))
            });
            let build_ms = t_build.elapsed().as_secs_f64() * 1e3;
            if trace {
                eprintln!(
                    "trace: {:>7.1} ms gpu: pipelines built on {adapter_label} in {build_ms:.0} ms ({} cache)",
                    trace_ms(),
                    if cache_bytes.is_some() { "saved" } else { "no" }
                );
            }
            let built = built.and_then(|(mut renderer, mut presenter)| {
                let t_test = rune::time::now();
                let gpu = Gpu { device: device.clone(), queue: queue.clone(), adapter: adapter_label.to_string() };
                let res = renderer.self_test(&gpu, &mut presenter, surface_format);
                if trace {
                    eprintln!(
                        "trace: {:>7.1} ms gpu: self-test on {adapter_label} ({surface_format:?}) in {:.1} ms ({})",
                        trace_ms(),
                        t_test.elapsed().as_secs_f64() * 1e3,
                        match &res {
                            Ok(()) => "ok".to_string(),
                            Err(e) => e.to_string(),
                        }
                    );
                }
                res?;
                Ok((renderer, presenter))
            });
            (built, cache, build_ms)
        })
    }

    fn build(
        handle: rune::compose::GpuHandle,
        cache_file: Option<PathBuf>,
        adapter_key: String,
        adapter_label: String,
        surface_format: wgpu::TextureFormat,
        trace: bool,
        wake: Option<Waker>,
    ) -> Compiling {
        let (tx, rx) = std::sync::mpsc::channel();
        let thread = std::thread::Builder::new()
            .name("gpu-pipelines".into())
            .spawn(move || {
                let bytes = cache_file.as_deref().and_then(|f| load_cache_for(f, &adapter_key));
                let first = compile_and_verify(&handle, bytes.as_deref(), &adapter_label, surface_format, trace);
                let Some((mut built, mut cache, mut ms)) = first else {
                    let _ = tx.send(Err(reader_core::Error::new(
                        reader_core::ErrorKind::Render,
                        format!("GPU device lost while building pipelines on {adapter_label}"),
                    )));
                    if let Some(w) = wake {
                        w();
                    }
                    return;
                };
                // If a saved pipeline cache failed self-test, delete it and retry once without
                // cache. Do not re-save a cache if the cached build had failed on this driver.
                let mut cache_poisoned = false;
                if bytes.is_some()
                    && let Err(ref cached_err) = built
                {
                    cache_poisoned = true;
                    tracing::warn!("GPU page self-test failed on {adapter_label} with saved pipeline cache ({cached_err}); clearing cache and retrying without cache");
                    if let Some(file) = &cache_file {
                        let _ = std::fs::remove_file(file);
                    }
                    match compile_and_verify(&handle, None, &adapter_label, surface_format, trace) {
                        Some((retry_built, retry_cache, retry_ms)) => {
                            built = retry_built;
                            cache = retry_cache;
                            ms = retry_ms;
                        }
                        None => {
                            built = Err(reader_core::Error::new(
                                reader_core::ErrorKind::Render,
                                format!("GPU device lost during no-cache retry on {adapter_label}"),
                            ));
                            cache = None;
                        }
                    }
                }
                let ok = built.is_ok();
                let _ = tx.send(built);
                if let Some(w) = wake {
                    w();
                }
                // Only persist the pipeline cache after the full render + present self-test passed.
                if ok
                    && !cache_poisoned
                    && (bytes.is_none() || ms > 50.0)
                    && let (Some(cache), Some(file)) = (cache, cache_file)
                    && !handle.is_lost()
                    && let Some(data) = cache.get_data()
                {
                    save_cache_for(&file, &adapter_key, &data);
                }
            })
            .expect("spawn gpu pipelines");
        BUILDS.lock().unwrap_or_else(|e| e.into_inner()).push(thread);
        rx
    }

    impl PageCompositor {
        pub fn new(config: GpuConfig) -> Self {
            Self { config, ..Default::default() }
        }

        fn cache_file(&self) -> Option<PathBuf> {
            self.config.cache_dir.as_ref().map(|d| d.join("gpu-pipelines.bin"))
        }

        fn slow_file(&self) -> Option<PathBuf> {
            self.config.cache_dir.as_ref().map(|d| d.join("gpu-slow.txt"))
        }

        fn install(&mut self, gpu: Gpu, built: reader_core::Result<(Renderer, Presenter)>, scenes: Option<&Scenes>, wake: Option<Waker>) {
            match built {
                Ok((renderer, presenter)) => {
                    tracing::info!("pages drawn on the GPU: {}", gpu.adapter);
                    self.eng = Some(Engine { gpu, renderer, presenter, target: None, drawn: Vec::new(), activity: Activity::default() });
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
                    tracing::warn!("GPU page renderer unavailable on {}, using the CPU: {e}", gpu.adapter);
                    self.settle = false;
                    FAILED.store(true, Ordering::Relaxed);
                    if let Some(s) = scenes {
                        s.set_ready(CPU_FOR_NOW);
                    } else if let Some(w) = wake {
                        w();
                    }
                }
            }
        }

        /// Render one frame: GPU pages where available, plus host `overlays` in the same pass.
        pub fn render_frame<S: GpuHost>(&mut self, f: &mut rune::Frame<'_, S>, overlays: &mut dyn Overlays<S>) {
            self.render_frame_access(f, overlays, &DirectHost);
        }

        pub(crate) fn render_frame_access<S, H: GpuHostAccess<S>>(&mut self, f: &mut rune::Frame<'_, S>, overlays: &mut dyn Overlays<S>, host: &H) {
            self.drew = false;
            let trace = self.config.trace;
            let now = rune::time::now();
            if gate::ENABLED && let Some((v, gpu, tiles)) = self.frames.begin(now) {
                if trace {
                    eprintln!("trace: {:>7.1} ms gpu: moving frames {:.1} ms on the GPU, {:.1} ms on tiles: {v:?}", trace_ms(), gpu.as_secs_f64() * 1e3, tiles.as_secs_f64() * 1e3);
                }
                self.slow |= self.gate.record(&v, now);
            }
            let gpu = || Gpu { device: f.device.clone(), queue: f.queue.clone(), adapter: adapter_desc(f) };
            if self.key != Some(f.device_key()) && !FAILED.load(Ordering::Relaxed) && host.has_documents(&f.rt.state) {
                self.key = Some(f.device_key());
                self.eng = None;
                self.pending = None;
                self.settle = false;
                let slow_path = self.slow_file();
                let id_opt = adapter_id(f);
                let label = adapter_desc(f);
                if std::env::var_os("READER_GPU").is_none()
                    && let Some(id) = id_opt.as_deref()
                    && skip_at_launch(slow_path.as_deref(), id)
                {
                    if trace {
                        eprintln!("trace: {:>7.1} ms gpu: slower than CPU tiles on {label} before; CPU tiles", trace_ms());
                    }
                    FAILED.store(true, Ordering::Relaxed);
                    if let Some(s) = host.scenes(&f.rt.state) {
                        s.set_ready(CPU_FOR_NOW);
                    }
                    draw_ui(f, overlays);
                    return;
                }
                let cache_path = self.cache_file();
                let adapter_key = id_opt.unwrap_or_default();
                let surface_format = f.format;
                let start = |f: &rune::Frame<'_, S>| {
                    if trace {
                        eprintln!("trace: {:>7.1} ms gpu: pipeline build starts on {label} ({surface_format:?})", trace_ms());
                    }
                    let wake = host.scenes(&f.rt.state).and_then(|s| s.landed_waker()).or_else(|| host.waker(&f.rt.state));
                    f.gpu_handle().map(|h| build(h, cache_path.clone(), adapter_key.clone(), label.clone(), surface_format, trace, wake))
                };
                let mut rx = start(f);
                let mode = host.headless_mode(&f.rt.state);
                let wait = match mode {
                    GpuHeadlessMode::Window => std::time::Duration::ZERO,
                    GpuHeadlessMode::Bench => FIRST_WAIT,
                    GpuHeadlessMode::Snapshot => std::time::Duration::from_secs(30),
                };
                let mut first = rx.as_ref().map(|rx| rx.recv_timeout(wait));
                if matches!(first, Some(Err(std::sync::mpsc::RecvTimeoutError::Disconnected))) {
                    rx = start(f);
                    first = rx.as_ref().map(|rx| rx.recv_timeout(wait));
                }
                match (rx, first) {
                    (Some(rx), Some(first)) => match first {
                        Ok(built) => self.install(gpu(), built, host.scenes(&f.rt.state), host.waker(&f.rt.state)),
                        Err(_) => {
                            if trace && mode != GpuHeadlessMode::Window {
                                eprintln!("trace: {:>7.1} ms gpu: pipelines not ready; CPU tiles until they are", trace_ms());
                            }
                            if let Some(s) = host.scenes(&f.rt.state)
                                && (mode != GpuHeadlessMode::Window || s.on_gpu())
                            {
                                s.set_ready(CPU_FOR_NOW);
                            }
                            self.pending = Some((f.device.clone(), rx));
                        }
                    },
                    _ => self.install(
                        gpu(),
                        Err(reader_core::Error::new(reader_core::ErrorKind::Unsupported, "no GPU handle")),
                        host.scenes(&f.rt.state),
                        host.waker(&f.rt.state),
                    ),
                }
                f.restore_device_callbacks();
            }
            if let Some((_, rx)) = &self.pending {
                match rx.try_recv() {
                    Ok(built) => {
                        if trace {
                            eprintln!("trace: {:>7.1} ms gpu: pipelines in", trace_ms());
                        }
                        self.pending = None;
                        self.install(gpu(), built, host.scenes(&f.rt.state), host.waker(&f.rt.state));
                    }
                    Err(std::sync::mpsc::TryRecvError::Disconnected) => {
                        self.pending = None;
                        self.install(
                            gpu(),
                            Err(reader_core::Error::new(reader_core::ErrorKind::Render, "GPU pipeline build thread exited unexpectedly")),
                            host.scenes(&f.rt.state),
                            host.waker(&f.rt.state),
                        );
                    }
                    Err(std::sync::mpsc::TryRecvError::Empty) => {}
                }
            }
            if self.settle
                && self.eng.is_some()
                && !FAILED.load(Ordering::Relaxed)
                && let Some(s) = host.scenes(&f.rt.state)
            {
                let target = host.settle_target(&f.rt.state);
                let expected_scale = host.active_zoom_scale(&f.rt.state).map(|(zoom, scale)| scene_scale(zoom * scale));
                if target.as_ref().is_none_or(|(doc, pages)| s.has_all(doc.id(), pages.clone(), host.page_theme(&f.rt.state), expected_scale)) {
                    if trace {
                        eprintln!("trace: {:>7.1} ms gpu: pages on screen have their scenes; the GPU draws them", trace_ms());
                    }
                    self.settle = false;
                    s.set_ready(READY);
                    if let Some((doc, pages)) = target {
                        host.on_settled(&f.rt.state, &doc, pages);
                    }
                }
            }
            let Some(eng) = self.eng.as_mut() else {
                draw_ui(f, overlays);
                return;
            };
            let mut sites: Vec<Site> = Vec::new();
            if let Some(scenes) = host.scenes(&f.rt.state) {
                for (i, inst) in f.rt.instances.iter().enumerate() {
                    if inst.params[1] != rune::render::KIND_EFFECT {
                        continue;
                    }
                    let mark = inst.border[0] as u32 | ((inst.border[1] as u32) << 16);
                    if mark & 0xFFFF_0000 != MARK {
                        continue;
                    }
                    let raw = u64::from(inst.uv[2].to_bits()) | (u64::from(inst.uv[3].to_bits()) << 32);
                    let rotation = Rotation::from_quarter_turns((raw >> 62) as u8);
                    let theme = PageTheme::from_bits(raw & !(3u64 << 62));
                    let key = SceneKey { doc: inst.uv[0] as u64, page: inst.uv[1] as usize, theme };
                    if let Some((scene, scene_id)) = scenes.get_themed_with_id(key.doc, key.page, key.theme) {
                        sites.push(Site { index: i as u32, rect: inst.rect, clip: inst.clip, scene, scene_id, key, rotation });
                    }
                }
            }
            if sites.is_empty() {
                let report = eng.activity.unchecked.then(|| eng.renderer.last_frame_ok(&eng.gpu, false)).flatten();
                let (free_work, clear_drawn) = eng.activity.on_empty(report);
                if free_work {
                    eng.renderer.free_work();
                }
                if clear_drawn {
                    eng.drawn.clear();
                    eng.renderer.discard_pending();
                }
                draw_ui(f, overlays);
                return;
            }
            let (w, h) = (f.size.0.max(1), f.size.1.max(1));
            if eng.target.as_ref().is_none_or(|(t, _)| t.width() != w || t.height() != h) {
                let t = target_texture(&eng.gpu.device, w, h);
                let v = t.create_view(&Default::default());
                eng.target = Some((t, v));
                eng.drawn.clear();
            }
            if eng.activity.unchecked && eng.renderer.stalled() {
                eng.failed(host.scenes(&f.rt.state), &sites, "a frame didn't finish in time");
                draw_ui(f, overlays);
                return;
            }
            let drawn: Vec<Drawn> = sites
                .iter()
                .map(|s| ((s.scene_id, s.key.theme, s.rotation), s.rect, s.clip, clipped_bounds(s.rect, s.clip, (w, h)).is_some()))
                .collect();
            let new_scene = drawn.iter().any(|(p, _, _, vis)| *vis && !eng.drawn.iter().any(|(q, _, _, was_vis)| *was_vis && q == p));
            let mut again = false;
            if new_scene {
                // Don't blame a newly visible scene for the previous frame's async overflow or
                // pending readback; `render_complete` draws and checks the new scene directly.
                if eng.activity.unchecked {
                    eng.renderer.discard_pending();
                    eng.activity.unchecked = false;
                }
                eng.activity.retries = 0;
            } else if eng.activity.unchecked
                && let Some(ok) = eng.renderer.last_frame_ok(&eng.gpu, false)
            {
                match eng.activity.on_report(ok) {
                    Retry::Ok => {}
                    Retry::Again => again = true,
                    Retry::GiveUp => {
                        eng.failed(host.scenes(&f.rt.state), &sites, "a frame kept running out of GPU work buffers");
                        draw_ui(f, overlays);
                        return;
                    }
                }
            }
            let view = &eng.target.as_ref().unwrap().1;
            if gate::ENABLED && self.clock.is_none_or(|(at, _)| at.elapsed() > std::time::Duration::from_millis(500)) {
                self.clock = gate::Clock::now().map(|c| (rune::time::now(), c));
            }
            self.frames.set(gate::Kind::Other);
            let shift = if again || drawn == eng.drawn { None } else { moved_only(&eng.drawn, &drawn, (w, h)) };
            let rendered = drawn != eng.drawn && shift.is_none() || again;
            if rendered {
                let t = rune::time::now();
                let placements: Vec<Placement<'_>> = sites
                    .iter()
                    .map(|s| Placement {
                        scene: &s.scene,
                        transform: placement_transform(s.rect, s.scene.size(), s.rotation),
                        clip: Some(Rect::new(s.clip[0] as f64, s.clip[1] as f64, s.clip[2] as f64, s.clip[3] as f64)),
                    })
                    .collect();
                let res = if new_scene {
                    eng.renderer.render_complete(&eng.gpu, view, w, h, Color::TRANSPARENT, &placements).map(|_| false)
                } else {
                    eng.renderer.render(&eng.gpu, view, w, h, Color::TRANSPARENT, &placements).map(|_| true)
                };
                match res {
                    Ok(unchecked) => {
                        eng.activity.unchecked = unchecked;
                        if !again || new_scene {
                            eng.activity.retries = 0;
                        }
                        if let Some((zoom, scale)) = host.active_zoom_scale(&f.rt.state) {
                            let rs = zoom * scale;
                            let scale_q = TileKey::quantize(rs);
                            let theme = host.page_theme(&f.rt.state);
                            let doc = host.active_doc(&f.rt.state).unwrap_or(sites[0].key.doc);
                            let mut active = 0usize;
                            let mut sharp = true;
                            for s in &sites {
                                if s.key.doc == doc && s.key.theme == theme {
                                    active += 1;
                                    sharp &= s.scene.scale() == scene_scale(rs);
                                }
                            }
                            if active > 0 && sharp {
                                host.on_sharp(&mut f.rt.state, doc, scale_q, zoom, active);
                            }
                        }
                    }
                    Err(e) => {
                        eng.failed(host.scenes(&f.rt.state), &sites, &e.to_string());
                        draw_ui(f, overlays);
                        return;
                    }
                }
                if trace {
                    eprintln!("trace: {:>7.1} ms gpu: {} page(s) at {}x{} in {:.1} ms{}", trace_ms(), sites.len(), w, h, t.elapsed().as_secs_f64() * 1e3, if new_scene { " (waited)" } else { "" });
                }
                eng.drawn = drawn;
                eng.activity.busy = true;
                self.frames.set(if new_scene { gate::Kind::Other } else { gate::Kind::Moving });
                let took = t.elapsed();
                if gate::ENABLED && took > gate::WORTH_CHECKING {
                    let busy = self.clock.and_then(|(_, c)| Some(gate::Clock::now()?.since(&c).0)).unwrap_or(1.0);
                    if gate::stalled(took, busy) {
                        if trace {
                            eprintln!("trace: {:>7.1} ms gpu: a frame held the window {:.1} ms with the CPUs {:.0}% busy: slower", trace_ms(), took.as_secs_f64() * 1e3, busy * 100.0);
                        }
                        self.slow |= self.gate.record(&gate::Verdict::Slower, rune::time::now());
                    } else if !new_scene {
                    } else if self.check.is_none() && self.references < gate::REFERENCES && gate::candidate(took, busy) {
                        self.references += 1;
                        self.check = Some((took, busy, reference(&f.rt.state, host, &sites, w, h)));
                    } else if trace {
                        eprintln!("trace: {:>7.1} ms gpu: a new view in {:.1} ms with the CPUs {:.0}% busy: not counted", trace_ms(), took.as_secs_f64() * 1e3, busy * 100.0);
                    }
                }
            } else if eng.activity.busy && !eng.activity.unchecked && shift.is_none() {
                eng.renderer.free_work();
                eng.activity.busy = false;
            }
            let mut too_slow = std::mem::take(&mut self.slow);
            if let Some((took, busy, rx)) = &self.check
                && let Ok(cpu) = rx.try_recv()
            {
                let v = match cpu {
                    Some((cpu, others)) => {
                        let v = gate::judge(*took, *busy, cpu, others);
                        if trace {
                            eprintln!(
                                "trace: {:>7.1} ms gpu: a new view in {:.1} ms (CPUs {:.0}% busy), the CPU {:.1} ms (others {:.0}%): {v:?}",
                                trace_ms(),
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
            if too_slow {
                tracing::info!("the GPU draws pages slower than the CPU here ({}): CPU tiles from now on", eng.gpu.adapter);
                if trace {
                    eprintln!("trace: {:>7.1} ms gpu: slower than CPU tiles; pages go to them", trace_ms());
                }
                FAILED.store(true, Ordering::Relaxed);
                self.eng = None;
                if let (Some(id), Some(p)) = (adapter_id(f), self.slow_file()) {
                    remember(&p, &gate::Memory::tripped(remembered(&p).as_ref(), &id, now_secs()));
                }
                if let Some(s) = host.scenes(&f.rt.state) {
                    s.landed.store(true, Ordering::Release);
                }
                if let Some(w) = host.waker(&f.rt.state) {
                    w();
                }
                draw_ui(f, overlays);
                return;
            }
            let rects: Vec<([f32; 4], Clip)> = sites
                .iter()
                .map(|s| {
                    let inst = &f.rt.instances[s.index as usize];
                    // Continuous (squircle) clip radii are packed as negative f32 values; take abs
                    // so finite continuous radii are preserved while non-finite values zero out.
                    let radii = rune::render::unpack_clip_radii(inst.fade[3]).map(|v| if v.is_finite() { v.abs() } else { 0.0 });
                    // Match Placement::visible's rounded integer clip partition (and reject
                    // non-finite/empty rects or clips) so Presenter never samples across a
                    // fractional clip edge or draws stale texels from a degenerate rect.
                    let Some(quad) = clipped_bounds(s.rect, s.clip, (w, h)) else {
                        return ([0.0; 4], Clip { rect: [0.0; 4], radii: [0.0; 4] });
                    };
                    (quad, Clip { rect: s.clip.map(f32::round), radii })
                })
                .collect();
            let origin = shift.map_or([0.0, 0.0], |d| [-d[0], -d[1]]);
            let mode = overlays.page_lens(&f.rt.state);
            let lens = if (1..=4).contains(&mode) {
                // Rune tracks the cursor in window points. Page sites and the fragment
                // position are device pixels, including at fractional display scales.
                let scale = host.active_zoom_scale(&f.rt.state).map_or(1., |(_, scale)| scale).max(0.1);
                let (x, y) = f.rt.pointer.pos().unwrap_or((w as f32 * 0.5 / scale, h as f32 * 0.5 / scale));
                [mode as f32, x, y, scale]
            } else { [0.; 4] };
            let lens_changed = eng.presenter.set_lens(lens, sites.iter().map(|site| site.scene.photo_regions(site.rect)));
            let prep_errors = eng.gpu.device.error_gen();
            eng.presenter.prepare(&eng.gpu.device, &eng.gpu.queue, view, &rects, (w, h), origin, !f.srgb_blend());
            let mut present_error = eng.gpu.device.error_gen() != prep_errors;
            let index: HashMap<u32, usize> = sites.iter().enumerate().map(|(n, s)| (s.index, n)).collect();
            let extra = overlays.prepare(f);
            let clear = f.rt.clear_color();
            f.prepare_ui();
            if !lens_changed && !rendered && shift.is_none() && extra.is_none_or(|e| !e.fresh) {
                f.effects_unchanged();
            }
            {
                let Engine { gpu, presenter, target, .. } = eng;
                let view = &target.as_ref().unwrap().1;
                let device = &gpu.device;
                let queue = &gpu.queue;
                self.drew = true;
                f.ui.draw_with(f.encoder, f.target, clear, &mut |pass, site| {
                    if let Some(&n) = index.get(&site.index) {
                        if present_error {
                            return;
                        }
                        let errors = device.error_gen();
                        if site.in_layer {
                            let (quad, clip) = rects[n];
                            if quad[2] > quad[0] && quad[3] > quad[1] {
                                let (ox, oy) = (site.origin[0], site.origin[1]);
                                let layer_rect = [quad[0] - ox, quad[1] - oy, quad[2] - ox, quad[3] - oy];
                                let layer_clip = Clip {
                                    rect: [clip.rect[0] - ox, clip.rect[1] - oy, clip.rect[2] - ox, clip.rect[3] - oy],
                                    radii: clip.radii,
                                };
                                presenter.draw_isolated(
                                    device,
                                    pass,
                                    view,
                                    site.format,
                                    layer_rect,
                                    layer_clip,
                                    (site.size[0].max(1), site.size[1].max(1)),
                                    [origin[0] + ox, origin[1] + oy],
                                    [ox, oy],
                                    !site.srgb_blend,
                                    n,
                                );
                            }
                        } else {
                            presenter.draw(device, pass, site.format, n);
                        }
                        if device.error_gen() != errors {
                            present_error = true;
                        }
                        return;
                    }
                    overlays.draw(device, queue, pass, site);
                });
            }
            if present_error {
                let adapter = eng.gpu.adapter.clone();
                tracing::warn!("GPU page presenter failed on {adapter}; drawing pages with the CPU");
                if trace {
                    eprintln!("trace: {:>7.1} ms gpu: presenter error on {adapter}; CPU tiles", trace_ms());
                }
                FAILED.store(true, Ordering::Relaxed);
                self.eng = None;
                self.settle = false;
                self.drew = false;
                if let Some(s) = host.scenes(&f.rt.state) {
                    s.set_ready(CPU_FOR_NOW);
                } else if let Some(w) = host.waker(&f.rt.state) {
                    w();
                }
            }
        }

        pub fn drew(&self) -> bool {
            self.drew
        }

        pub fn release_gpu(&mut self) {
            // Rune also releases healthy devices on minimize. Only a real loss should
            // retire GPU pages: retrying the same scene can trigger another timeout.
            let lost = self.eng.as_ref().is_some_and(|e| e.gpu.device.is_lost())
                || self.pending.as_ref().is_some_and(|(device, _)| device.is_lost());
            self.eng = None;
            self.pending = None;
            self.key = None;
            self.settle = false;
            self.drew = false;
            if lost {
                tracing::warn!("GPU device lost: drawing pages with the CPU");
                FAILED.store(true, Ordering::Relaxed);
            }
        }

        pub fn animating(&self) -> bool {
            (self.pending.is_some() && rune::is_headless()) || self.eng.as_ref().is_some_and(|e| e.activity.animating())
        }

        pub fn trim_caches(&mut self, trim: rune::CacheTrim) -> bool {
            let Some(eng) = self.eng.as_mut() else { return false };
            match trim {
                rune::CacheTrim::Active => {
                    if !eng.activity.busy && !eng.activity.unchecked {
                        eng.renderer.trim_caches(false)
                    } else {
                        false
                    }
                }
                rune::CacheTrim::Rest { all } | rune::CacheTrim::MemoryWarning { all } => {
                    let mut freed = false;
                    if all {
                        if eng.target.take().is_some() {
                            eng.presenter.clear_bind();
                            freed = true;
                        }
                        if !eng.drawn.is_empty() {
                            eng.drawn.clear();
                            freed = true;
                        }
                        eng.renderer.discard_pending();
                        eng.activity.busy = false;
                        eng.activity.unchecked = false;
                        freed |= eng.renderer.trim_caches(true);
                    } else {
                        // Keep target and drawn marks: a UI-only redraw blits the existing
                        // target without re-rendering. Drop the atlas only when no async
                        // frame can still be reading it.
                        freed |= eng.renderer.trim_caches(!eng.activity.unchecked);
                    }
                    if freed {
                        eng.activity.busy = false;
                    }
                    freed
                }
                _ => false,
            }
        }
    }

    #[cfg(test)]
    mod tests {
        use super::{load_cache, save_cache};

        fn dir(name: &str) -> std::path::PathBuf {
            let d = std::env::temp_dir().join(format!("reader-rune-view-gpu-cache-{name}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&d);
            d
        }

        fn pdf_doc(pages: usize) -> super::Document {
            let kids: Vec<String> = (0..pages).map(|i| format!("{} 0 R", 3 + i)).collect();
            let mut s = String::from("%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
            s.push_str(&format!("2 0 obj << /Type /Pages /Kids [{}] /Count {pages} >> endobj\n", kids.join(" ")));
            for i in 0..pages {
                s.push_str(&format!("{} 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >> endobj\n", 3 + i));
            }
            s.push_str(&format!("trailer << /Root 1 0 R /Size {} >>\n%%EOF\n", 3 + pages));
            super::Document::from_bytes(s.into_bytes(), None).unwrap()
        }

        fn bitmap_scene(page: usize, bytes: usize) -> std::sync::Arc<super::PageScene> {
            use reader_core::{Bitmap, Transform};
            let pixels = (bytes / 4).max(1) as u32;
            let data = vec![0u8; bytes.max(4)];
            let bmp = Bitmap { width: pixels, height: 1, data, page_to_pixel: Transform::scale(1.0), truncated: false, provisional: false };
            std::sync::Arc::new(super::PageScene::from_bitmap(page, 1.0, (pixels as f32, 1.0), bmp))
        }

        fn scene_entry(page: usize, bytes: usize, tick: u64, pinned: bool, rank: usize, layers: u64) -> super::Entry {
            super::Entry {
                scene: Some(bitmap_scene(page, bytes)),
                scene_id: page + 1,
                wanted: super::scene_scale(1.0),
                layers,
                cpu_only: false,
                tick,
                stale: false,
                rank,
                pinned,
                overflow: None,
            }
        }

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

        #[test]
        fn a_closed_documents_drawn_identity_is_not_reused() {
            use super::{Document, PageTheme, Scenes};
            use std::sync::{Arc, mpsc};
            use std::time::Duration;

            fn pdf(color: &str) -> Vec<u8> {
                let content = format!("{color} rg 0 0 200 200 re f\n");
                let objects = [
                    "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                    "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << >> /Contents 4 0 R >>".to_string(),
                    format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
                ];
                let mut bytes = String::from("%PDF-1.4\n");
                let mut offsets = Vec::new();
                for (i, object) in objects.iter().enumerate() {
                    offsets.push(bytes.len());
                    bytes.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
                }
                let xref = bytes.len();
                bytes.push_str("xref\n0 5\n0000000000 65535 f \n");
                for offset in offsets {
                    bytes.push_str(&format!("{offset:010} 00000 n \n"));
                }
                bytes.push_str(&format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"));
                bytes.into_bytes()
            }

            let scenes = Scenes::new_with_headless(false, true).expect("GPU scenes enabled");
            let (tx, rx) = mpsc::channel();
            scenes.set_waker(Arc::new(move || { let _ = tx.send(()); }));
            let files = [pdf("1 0 0"), pdf("0 0 1")];
            let mut drawn = None;
            for n in 0..64 {
                let doc = Document::from_bytes(files[n % 2].clone(), None).unwrap();
                scenes.want(&doc, [0], 1.0);
                let (scene, id) = loop {
                    if let Some(scene) = scenes.get_themed_with_id(doc.id(), 0, PageTheme::Original) {
                        break scene;
                    }
                    rx.recv_timeout(Duration::from_secs(5)).expect("page scene worker");
                };
                if let Some(previous) = drawn {
                    assert_ne!(id, previous, "a new document would reuse the previous target's pixels on open {n}");
                }
                drawn = Some(id);
                drop(scene);
                scenes.forget(doc.id());
            }
        }

        #[test]
        fn empty_sites_and_failures_clear_animating_and_retries_are_bounded() {
            use super::{Activity, MAX_RETRIES, Retry};

            // Settled busy frame leaving page view (e.g. into grid view): frees work, keeps drawn.
            let mut a = Activity { busy: true, unchecked: false, retries: 2, stalls: 0 };
            assert!(a.animating());
            assert_eq!(a.on_empty(None), (true, false));
            assert!(!a.animating());
            assert_eq!(a.retries, 0);

            // In-flight frame still pending when sites vanish: stops animating, drops pooled
            // buffer handles so they aren't stranded in grid view, and invalidates drawn pixels.
            let mut a = Activity { busy: true, unchecked: true, retries: 1, stalls: 0 };
            assert_eq!(a.on_empty(None), (true, true));
            assert!(!a.animating());

            // In-flight frame that finished cleanly vs overflowed.
            let mut a = Activity { busy: true, unchecked: true, retries: 0, stalls: 0 };
            assert_eq!(a.on_empty(Some(true)), (true, false));
            assert!(!a.animating());
            let mut a = Activity { busy: true, unchecked: true, retries: 0, stalls: 0 };
            assert_eq!(a.on_empty(Some(false)), (true, true));
            assert!(!a.animating());

            // Failure clears both busy and unchecked and escalates after the first stall.
            let mut a = Activity { busy: true, unchecked: true, retries: 3, stalls: 0 };
            assert!(a.on_failed());
            assert!(!a.animating());
            assert_eq!(a.retries, 0);
            a.busy = true;
            assert!(!a.on_failed());
            assert!(!a.animating());

            // Overflow retries stop at MAX_RETRIES instead of looping forever.
            let mut a = Activity::default();
            for _ in 0..MAX_RETRIES {
                a.unchecked = true;
                assert_eq!(a.on_report(false), Retry::Again);
            }
            a.unchecked = true;
            assert_eq!(a.on_report(false), Retry::GiveUp);
            a.unchecked = true;
            assert_eq!(a.on_report(true), Retry::Ok);
            assert_eq!(a.retries, 0);
        }

        #[test]
        fn failed_documents_are_skipped_by_want_and_want_batches() {
            use super::{Document, PageTheme, SceneKey, Scenes};

            let bytes = b"%PDF-1.4\n1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] >> endobj\ntrailer << /Root 1 0 R /Size 4 >>\n%%EOF\n".to_vec();
            let bad = Document::from_bytes(bytes.clone(), None).unwrap();
            let good = Document::from_bytes(bytes, None).unwrap();
            let scenes = Scenes::new_with_headless(false, true).expect("GPU scenes enabled");
            scenes.fail(&[bad.id()], "test failure");

            scenes.want_themed(&bad, [0], 1.0, PageTheme::Original);
            scenes.want_more_themed(&bad, [0], 1.0, PageTheme::Original);
            {
                let st = scenes.shared.0.lock().unwrap();
                assert!(!st.map.contains_key(&SceneKey { doc: bad.id(), page: 0, theme: PageTheme::Original }));
                assert!(st.queue.iter().all(|j| j.key.doc != bad.id()));
            }

            let pages = [0usize];
            scenes.want_batches(&[(&bad, &pages, 1.0, PageTheme::Original), (&good, &pages, 1.0, PageTheme::Original)]);
            {
                let st = scenes.shared.0.lock().unwrap();
                assert!(!st.map.contains_key(&SceneKey { doc: bad.id(), page: 0, theme: PageTheme::Original }));
                assert!(st.map.contains_key(&SceneKey { doc: good.id(), page: 0, theme: PageTheme::Original }));
                assert!(st.queue.iter().all(|j| j.key.doc != bad.id()));
            }

            // A different, unfailed theme on the same document is still planned.
            scenes.want_themed(&bad, [0], 1.0, PageTheme::Night);
            {
                let st = scenes.shared.0.lock().unwrap();
                assert!(st.map.contains_key(&SceneKey { doc: bad.id(), page: 0, theme: PageTheme::Night }));
            }
        }

        #[test]
        fn moved_only_guards_split_panes_and_clipped_edges() {
            use super::{Drawn, PageTheme, Rotation, clipped_bounds, moved_only};
            let k0 = (1usize, PageTheme::Original, Rotation::Cw0);
            let k1 = (2usize, PageTheme::Original, Rotation::Cw0);
            let left_clip = [8.0, 120.0, 589.0, 852.0];
            let right_clip = [590.0, 120.0, 1172.0, 852.0];
            let target = (1180, 860);
            let entry = |k, r, c| -> Drawn { (k, r, c, clipped_bounds(r, c, target).is_some()) };

            // 1. Zoomed split panes panned in sync by even 1 px or sub-pixel must re-render,
            // never shift across a clip edge into the divider or neighbouring pane.
            let zoomed_then = vec![
                entry(k0, [-200.0, -300.0, 1200.0, 1600.0], left_clip),
                entry(k1, [380.0, -300.0, 1200.0, 1600.0], right_clip),
            ];
            for d in [[1.0, 0.0], [-1.0, 0.0], [0.0, 1.0], [1.0, 1.0], [0.25, 0.0]] {
                let moved: Vec<Drawn> = zoomed_then
                    .iter()
                    .map(|&(k, r, c, _)| entry(k, [r[0] + d[0], r[1] + d[1], r[2], r[3]], c))
                    .collect();
                assert_eq!(moved_only(&zoomed_then, &moved, target), None, "clipped zoomed pan {d:?} must re-render");
            }

            // 2. Unsynced split scroll: only one pane moves -> must re-render.
            let unclipped_then = vec![
                entry(k0, [100.0, 200.0, 300.0, 400.0], left_clip),
                entry(k1, [700.0, 200.0, 300.0, 400.0], right_clip),
            ];
            let only_right_moved = vec![
                unclipped_then[0],
                entry(k1, [700.0, 201.0, 300.0, 400.0], right_clip),
            ];
            assert_eq!(moved_only(&unclipped_then, &only_right_moved, target), None);

            // 3. Synced split scroll with both pages inside their clips -> shift fast path works,
            // including pure vertical scroll when horizontally clipped at a fractional DPI edge.
            let both_moved = vec![
                entry(k0, [100.0, 185.0, 300.0, 400.0], left_clip),
                entry(k1, [700.0, 185.0, 300.0, 400.0], right_clip),
            ];
            assert_eq!(moved_only(&unclipped_then, &both_moved, target), Some([0.0, -15.0]));
            let frac_clip = [10.75, 120.0, 589.25, 852.0];
            let hclip_then = vec![entry(k0, [-50.0, 200.0, 800.0, 400.0], frac_clip)];
            let hclip_vscroll = vec![entry(k0, [-50.0, 185.0, 800.0, 400.0], frac_clip)];
            assert_eq!(moved_only(&hclip_then, &hclip_vscroll, target), Some([0.0, -15.0]));

            // 4. Split divider drag (clip changes even by 1 px) -> must re-render.
            let expanded = vec![
                entry(k0, [100.0, 200.0, 300.0, 400.0], [8.0, 120.0, 590.0, 852.0]),
                entry(k1, [700.0, 200.0, 300.0, 400.0], [591.0, 120.0, 1172.0, 852.0]),
            ];
            assert_eq!(moved_only(&unclipped_then, &expanded, target), None);

            // 5. Previously clipped-out site becoming visible -> must re-render.
            let hidden_then = vec![entry(k0, [600.0, 200.0, 300.0, 400.0], left_clip)];
            let visible_now = vec![entry(k0, [580.0, 200.0, 300.0, 400.0], left_clip)];
            assert_eq!(moved_only(&hidden_then, &visible_now, target), None);

            // 6. Rotation change with identical rect and clip -> must re-render (180 on a
            // rectangular page, 90 on a square page).
            let same = [entry(k0, [100.0, 200.0, 300.0, 400.0], left_clip)];
            for rotation in [Rotation::Cw90, Rotation::Cw180, Rotation::Cw270] {
                let turned = [entry((1usize, PageTheme::Original, rotation), [100.0, 200.0, 300.0, 400.0], left_clip)];
                assert_eq!(moved_only(&same, &turned, target), None, "{rotation:?} must invalidate");
            }
        }

        #[test]
        fn pipeline_cache_rejects_mismatched_adapter_id() {
            use super::{load_cache_for, save_cache_for};
            let d = dir("adapter");
            std::fs::create_dir_all(&d).unwrap();
            let file = d.join("gpu-pipelines.bin");
            save_cache_for(&file, "Intel Iris Xe Dx12 31.0.101.5333", b"cached-pso");
            assert_eq!(load_cache_for(&file, "Intel Iris Xe Dx12 31.0.101.5333").as_deref(), Some(b"cached-pso".as_slice()));
            assert_eq!(load_cache_for(&file, "Intel Iris Xe Dx12 32.0.101.6000"), None, "driver update must invalidate cache");
            assert_eq!(load_cache_for(&file, "NVIDIA RTX 5090 Vulkan"), None, "different adapter must invalidate cache");
            let _ = std::fs::remove_dir_all(&d);
        }

        #[test]
        fn scene_lifecycle_respects_cpu_only_and_scale() {
            use super::{Document, PageTheme, SceneKey, Scenes, scene_scale};
            use std::sync::{Arc, mpsc};
            use std::time::Duration;

            let content = "0 0 0 rg 10 10 80 80 re f\n";
            let objects = [
                "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                "<< /Type /Page /Parent 2 0 R /MediaBox [0 0 100 100] /Resources << >> /Contents 4 0 R >>".to_string(),
                format!("<< /Length {} >>\nstream\n{content}endstream", content.len()),
            ];
            let mut bytes = String::from("%PDF-1.4\n");
            let mut offsets = Vec::new();
            for (i, object) in objects.iter().enumerate() {
                offsets.push(bytes.len());
                bytes.push_str(&format!("{} 0 obj\n{object}\nendobj\n", i + 1));
            }
            let xref = bytes.len();
            bytes.push_str("xref\n0 5\n0000000000 65535 f \n");
            for offset in offsets {
                bytes.push_str(&format!("{offset:010} 00000 n \n"));
            }
            bytes.push_str(&format!("trailer\n<< /Size 5 /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n"));
            let doc = Document::from_bytes(bytes.into_bytes(), None).unwrap();

            let scenes = Scenes::new_with_headless(false, true).expect("GPU scenes enabled");
            let (tx, rx) = mpsc::channel();
            scenes.set_waker(Arc::new(move || { let _ = tx.send(()); }));

            // Build scene at scale 1.0 and verify has_all checks expected scale.
            scenes.want(&doc, [0], 1.0);
            loop {
                if scenes.has_themed(doc.id(), 0, PageTheme::Original) {
                    break;
                }
                rx.recv_timeout(Duration::from_secs(5)).expect("scene worker");
            }
            assert!(scenes.has_all(doc.id(), 0..1, PageTheme::Original, Some(scene_scale(1.0))));
            assert!(!scenes.has_all(doc.id(), 0..1, PageTheme::Original, Some(scene_scale(2.0))), "has_all must require matching scale");
            assert_eq!(scenes.current_themed(&doc, 0, PageTheme::Original), Some(true));

            // Simulate cpu_only flag on an entry that still has a stale scene: get/has must ignore it.
            {
                let mut st = scenes.shared.0.lock().unwrap();
                let e = st.map.get_mut(&SceneKey { doc: doc.id(), page: 0, theme: PageTheme::Original }).unwrap();
                e.cpu_only = true;
            }
            assert!(!scenes.has_themed(doc.id(), 0, PageTheme::Original), "cpu_only entry must never report has_themed");
            assert!(scenes.get_themed_with_id(doc.id(), 0, PageTheme::Original).is_none(), "cpu_only entry must not return stale scene");
            assert!(!scenes.draws_themed(doc.id(), 0, PageTheme::Original));
            assert_eq!(scenes.current_themed(&doc, 0, PageTheme::Original), None);

            // Simulate a stale entry and verify has_all rejects it until rebuilt.
            {
                let mut st = scenes.shared.0.lock().unwrap();
                let e = st.map.get_mut(&SceneKey { doc: doc.id(), page: 0, theme: PageTheme::Original }).unwrap();
                e.cpu_only = false;
                e.stale = true;
            }
            assert!(!scenes.has_all(doc.id(), 0..1, PageTheme::Original, Some(scene_scale(1.0))), "stale entry must not satisfy has_all");

            // Scale reversal while S1 is still in `building`: want(S1) must update `e.wanted` back
            // to S1 so the in-flight S1 worker is not discarded when it finishes.
            let key = SceneKey { doc: doc.id(), page: 0, theme: PageTheme::Original };
            let s1 = scene_scale(1.0);
            let s2 = scene_scale(2.0);
            {
                let mut st = scenes.shared.0.lock().unwrap();
                st.building.insert((key, s1.to_bits()));
                let e = st.map.get_mut(&key).unwrap();
                e.wanted = s2;
                e.stale = false;
            }
            scenes.want(&doc, [0], 1.0);
            {
                let mut st = scenes.shared.0.lock().unwrap();
                let e = st.map.get(&key).unwrap();
                assert_eq!(e.wanted, s1, "scale reversal back to in-flight S1 must update e.wanted");
                st.building.remove(&(key, s1.to_bits()));
            }
        }

        #[test]
        fn scene_budget_prunes_old_ticks_then_prefetch_and_keeps_pinned() {
            use super::{DEFAULT_SCENE_BUDGET, PageTheme, SceneKey, Scenes};

            let doc = pdf_doc(3);
            let id = doc.id();
            let layers = doc.layer_generation();
            let scenes = Scenes::new_with_headless(false, true).expect("GPU scenes enabled");
            assert_eq!(scenes.budget(), DEFAULT_SCENE_BUDGET);
            let old_key = SceneKey { doc: id + 1000, page: 0, theme: PageTheme::Original };
            let visible_key = SceneKey { doc: id, page: 0, theme: PageTheme::Original };
            let near_a = SceneKey { doc: id, page: 1, theme: PageTheme::Original };
            let near_b = SceneKey { doc: id, page: 2, theme: PageTheme::Original };
            {
                let mut st = scenes.shared.0.lock().unwrap();
                st.tick = 5;
                st.budget = 1 << 30;
                st.map.insert(old_key, scene_entry(0, 4096, 2, false, 0, 0));
                st.map.insert(visible_key, scene_entry(0, 8192, 1, false, 0, layers));
                st.map.insert(near_a, scene_entry(1, 2048, 1, false, 0, layers));
                st.map.insert(near_b, scene_entry(2, 1024, 1, false, 0, layers));
            }
            let visible_pages = [0usize];
            let near_pages = [1usize, 2usize];
            scenes.want_batches_visible(1, &[(&doc, &visible_pages, 1.0, PageTheme::Original), (&doc, &near_pages, 1.0, PageTheme::Original)]);
            {
                let st = scenes.shared.0.lock().unwrap();
                assert_eq!((st.map[&visible_key].tick, st.map[&visible_key].pinned, st.map[&visible_key].rank), (st.tick, true, 0));
                assert_eq!((st.map[&near_a].pinned, st.map[&near_a].rank), (false, 1));
                assert_eq!((st.map[&near_b].pinned, st.map[&near_b].rank), (false, 2));
                assert!(st.queue.is_empty(), "matching scenes must not queue jobs");
            }
            // Total 15360. Cap 11264 drops the oldest off-screen entry (4096) only.
            scenes.set_budget(11264);
            assert_eq!(scenes.usage(), (11264, 3));
            {
                let st = scenes.shared.0.lock().unwrap();
                assert!(!st.map.contains_key(&old_key), "oldest off-screen scene must go first");
                assert!(st.map.contains_key(&visible_key) && st.map.contains_key(&near_a) && st.map.contains_key(&near_b));
            }
            // Cap 10000 evicts prefetch scenes in reverse rank order (near_b 1024, then near_a
            // 2048), keeping zero-byte overflow marks so they are not immediately requeued.
            scenes.set_budget(10000);
            assert_eq!(scenes.usage(), (8192, 1));
            {
                let st = scenes.shared.0.lock().unwrap();
                assert!(st.map.get(&near_a).is_some_and(|e| e.scene.is_none() && e.overflow.is_some()));
                assert!(st.map.get(&near_b).is_some_and(|e| e.scene.is_none() && e.overflow.is_some()));
                assert!(st.map.contains_key(&visible_key));
            }
            // Pinned visible scenes are never evicted, even alone above the budget.
            scenes.set_budget(1024);
            assert_eq!(scenes.usage(), (8192, 1));
            assert!(scenes.shared.0.lock().unwrap().map.contains_key(&visible_key));
            assert_eq!(scenes.budget(), 1024);
        }

        #[test]
        fn scene_cache_replace_trim_and_drop_release_entries() {
            use super::{Job, PageTheme, SceneKey, Scenes};
            use std::collections::HashSet;
            use std::sync::Arc;

            let old_doc = pdf_doc(1);
            let new_doc = pdf_doc(1);
            let old = old_doc.id();
            let new = new_doc.id();
            let layers = new_doc.layer_generation();
            let scenes = Scenes::new_with_headless(false, true).expect("GPU scenes enabled");
            let old_key = SceneKey { doc: old, page: 0, theme: PageTheme::Original };
            let moved_key = SceneKey { doc: new, page: 0, theme: PageTheme::Original };
            let extra_key = SceneKey { doc: new, page: 1, theme: PageTheme::Original };
            let cpu_key = SceneKey { doc: new, page: 2, theme: PageTheme::Original };
            let foreign_key = SceneKey { doc: new + 1000, page: 0, theme: PageTheme::Original };
            {
                let mut st = scenes.shared.0.lock().unwrap();
                st.map.insert(old_key, scene_entry(0, 4096, 1, false, 0, old_doc.layer_generation()));
                st.queue.push(Job { doc: old_doc.clone(), key: old_key, scale: 1.0, layers: old_doc.layer_generation(), pinned: true });
            }
            scenes.replace_doc(old, new, &[(0, 0)], &HashSet::new());
            assert_eq!(scenes.usage(), (4096, 1));
            {
                let st = scenes.shared.0.lock().unwrap();
                assert!(!st.map.contains_key(&old_key), "replaced document entries must be removed");
                assert!(st.map.contains_key(&moved_key));
                assert!(st.queue.is_empty(), "queued jobs for the replaced document must be dropped");
            }
            {
                let mut st = scenes.shared.0.lock().unwrap();
                st.map.insert(extra_key, scene_entry(1, 1024, 1, false, 0, layers));
                st.map.insert(foreign_key, scene_entry(0, 2048, 1, false, 0, layers));
                let cpu = super::Entry { cpu_only: true, ..Default::default() };
                st.map.insert(cpu_key, cpu);
            }
            let keep = [(new, 0..1, PageTheme::Original)];
            let freed = scenes.trim_keeping(&keep);
            assert_eq!(freed, 3072);
            assert_eq!(scenes.usage(), (4096, 1));
            {
                let st = scenes.shared.0.lock().unwrap();
                assert!(st.map.contains_key(&moved_key));
                assert!(st.map.contains_key(&cpu_key), "zero-byte cpu-only mark for a kept document stays");
                assert!(!st.map.contains_key(&extra_key) && !st.map.contains_key(&foreign_key));
            }

            let shared = scenes.shared.clone();
            let key = *shared.0.lock().unwrap().map.keys().next().unwrap();
            {
                let mut st = shared.0.lock().unwrap();
                st.failed.insert((new, PageTheme::Original));
                st.queue.push(Job { doc: old_doc.clone(), key, scale: 1.0, layers, pinned: true });
                st.waker = Some(Arc::new(|| {}));
            }
            drop(scenes);
            let st = shared.0.lock().unwrap();
            assert!(st.closed);
            assert!(st.map.is_empty() && st.queue.is_empty() && st.failed.is_empty());
            assert!(st.waker.is_none());
        }

        #[test]
        fn overflowing_prefetch_is_deferred_and_not_requeued() {
            use super::{PageTheme, SceneKey, Scenes, scene_scale};
            use std::sync::atomic::Ordering;

            let doc = pdf_doc(2);
            let id = doc.id();
            let layers = doc.layer_generation();
            let pinned_key = SceneKey { doc: id, page: 0, theme: PageTheme::Original };
            let prefetch_key = SceneKey { doc: id, page: 1, theme: PageTheme::Original };
            let scale = scene_scale(1.0);
            let visible = [0usize];
            let prefetch = [1usize];
            let both = [0usize, 1usize];

            let scenes = Scenes::new_with_headless(false, true).expect("GPU scenes enabled");
            scenes.started.store(true, Ordering::Release);
            {
                let mut st = scenes.shared.0.lock().unwrap();
                st.tick = 5;
                st.budget = 10000;
                st.map.insert(pinned_key, scene_entry(0, 4096, 5, true, 0, layers));
                assert_eq!(st.current_tick_bytes(), 4096);
                assert!(st.current_tick_bytes() < st.budget, "pinned scene fits before prefetch lands");
                st.map.insert(prefetch_key, scene_entry(1, 8192, 5, false, 1, layers));
                let dropped = st.prune();
                drop(dropped);
                let prefetch_entry = st.map.get(&prefetch_key).expect("overflow mark stays in map");
                assert!(prefetch_entry.scene.is_none(), "overflowing prefetch scene must be dropped");
                assert_eq!(prefetch_entry.overflow, Some((scale.to_bits(), layers, 8192)));
                assert!(st.map[&pinned_key].scene.is_some(), "pinned scene must survive");
                assert_eq!(st.current_tick_bytes(), 4096);
            }
            scenes.want_batches_visible(
                1,
                &[(&doc, &visible, 1.0, PageTheme::Original), (&doc, &prefetch, 1.0, PageTheme::Original)],
            );
            {
                let st = scenes.shared.0.lock().unwrap();
                assert!(
                    st.queue.iter().all(|j| j.key != prefetch_key),
                    "overflowing prefetch must not be requeued while budget is unchanged"
                );
                assert!(st.map.get(&prefetch_key).is_some_and(|e| e.scene.is_none() && e.overflow.is_some()));
                assert!(st.map[&pinned_key].scene.is_some());
            }
            scenes.want_batches_visible(1, &[(&doc, &both, 1.0, PageTheme::Original)]);
            {
                let st = scenes.shared.0.lock().unwrap();
                assert!(
                    st.queue.iter().any(|j| j.key == prefetch_key && j.pinned),
                    "pinning must queue the deferred prefetch"
                );
                assert_eq!(st.map.get(&prefetch_key).and_then(|e| e.overflow), None, "pinning clears overflow mark");
            }

            let scenes = Scenes::new_with_headless(false, true).expect("GPU scenes enabled");
            scenes.started.store(true, Ordering::Release);
            {
                let mut st = scenes.shared.0.lock().unwrap();
                st.tick = 5;
                st.budget = 10000;
                st.map.insert(pinned_key, scene_entry(0, 4096, 5, true, 0, layers));
                st.map.insert(prefetch_key, scene_entry(1, 8192, 5, false, 1, layers));
                let dropped = st.prune();
                drop(dropped);
            }
            scenes.set_budget(20000);
            {
                let st = scenes.shared.0.lock().unwrap();
                assert_eq!(st.map.get(&prefetch_key).and_then(|e| e.overflow), None, "growing budget clears overflow marks");
            }
            scenes.want_batches_visible(
                1,
                &[(&doc, &visible, 1.0, PageTheme::Original), (&doc, &prefetch, 1.0, PageTheme::Original)],
            );
            {
                let st = scenes.shared.0.lock().unwrap();
                assert!(
                    st.queue.iter().any(|j| j.key == prefetch_key && !j.pinned),
                    "growing the budget must allow the deferred prefetch"
                );
            }
        }

        fn effect_slot_data(el: &rune::El) -> [f32; 4] {
            let slot = el.vis.cold.get().and_then(|c| c.effect.as_ref()).expect("effect slot");
            slot.data
        }

        #[test]
        fn placement_transform_matches_rotation_to_display_at_corners_and_interior() {
            use super::{Rotation, placement_transform};
            use reader_core::display::vello_cpu::kurbo::Point as KPoint;
            use reader_core::{Point, Size};
            let scene_size = (612.0_f32, 792.0_f32);
            let raw = Size::new(scene_size.0, scene_size.1);
            for rotation in Rotation::ALL {
                let disp = rotation.size(raw);
                let rect = [10.0, 20.0, disp.w * 0.75, disp.h * 0.75];
                let aff = placement_transform(rect, scene_size, rotation);
                let points = [
                    (0.0_f32, 0.0_f32),
                    (scene_size.0, 0.0),
                    (0.0, scene_size.1),
                    (scene_size.0, scene_size.1),
                    (123.5, 456.25),
                    (300.0, 400.0),
                ];
                for (x, y) in points {
                    let d = rotation.to_display(Point::new(x, y), raw);
                    let want = (f64::from(rect[0]) + f64::from(d.x) * 0.75, f64::from(rect[1]) + f64::from(d.y) * 0.75);
                    let got = aff * KPoint::new(f64::from(x), f64::from(y));
                    assert!(
                        (got.x - want.0).abs() < 1e-4 && (got.y - want.1).abs() < 1e-4,
                        "{rotation:?} ({x},{y}): got {got:?}, want {want:?}"
                    );
                }
            }
            // A quarter turn is exact affine coefficients, never trig-rounded.
            let c = placement_transform([10.0, 20.0, 396.0, 306.0], (612.0, 792.0), Rotation::Cw90).as_coeffs();
            assert_eq!(c, [0.0, 0.5, -0.5, 0.0, 406.0, 20.0]);
            let c = placement_transform([10.0, 20.0, 306.0, 396.0], (612.0, 792.0), Rotation::Cw180).as_coeffs();
            assert_eq!(c, [-0.5, 0.0, 0.0, -0.5, 10.0 + 306.0, 20.0 + 396.0]);
        }

        #[test]
        fn effect_themed_rotated_packs_theme_and_rotation_bits() {
            use super::{PageTheme, Rotation, effect_themed, effect_themed_rotated};
            let themes = [
                PageTheme::Original,
                PageTheme::Sepia,
                PageTheme::Sage,
                PageTheme::Night,
                PageTheme::NightInverted,
                PageTheme::custom([0x12, 0x34, 0x56], [0xab, 0xcd, 0xef], true),
                PageTheme::custom([0xfe, 0xdc, 0xba], [0x01, 0x23, 0x45], false),
                PageTheme::custom([0x00, 0x11, 0x22], [0xf2, 0xe3, 0xd4], false),
            ];
            for theme in themes {
                let base = effect_slot_data(&effect_themed(7, 3, theme));
                let zero = effect_slot_data(&effect_themed_rotated(7, 3, theme, Rotation::Cw0));
                assert_eq!(base, zero, "Cw0 delegates to effect_themed for {theme:?}");
                for rotation in Rotation::ALL {
                    let data = effect_slot_data(&effect_themed_rotated(7, 3, theme, rotation));
                    assert_eq!(data[0].to_bits(), 7.0_f32.to_bits());
                    assert_eq!(data[1].to_bits(), 3.0_f32.to_bits());
                    let raw = u64::from(data[2].to_bits()) | (u64::from(data[3].to_bits()) << 32);
                    let decoded_rotation = Rotation::from_quarter_turns((raw >> 62) as u8);
                    let decoded_theme = PageTheme::from_bits(raw & !(3u64 << 62));
                    assert_eq!(decoded_rotation, rotation, "rotation round trip for {theme:?}");
                    assert_eq!(decoded_theme, theme, "theme round trip for {theme:?} at {rotation:?}");
                }
            }
        }

        /// Opt-in via `READER_TEST_GPU=1`: rendering an unrotated page with `placement_transform(..., Cw90)`
        /// matches rendering the same asymmetric page with a permanent `/Rotate 90`.
        #[test]
        fn rotated_gpu_placement_matches_a_permanently_rotated_page() {
            if std::env::var_os("READER_TEST_GPU").is_none() {
                return;
            }
            use super::{Gpu, PageScene, Placement, Renderer, Rotation, placement_transform, target_texture, wgpu};
            use reader_core::display::vello_cpu::peniko::Color;
            use reader_core::Document;

            fn asymmetric_pdf(rotate: u16) -> Document {
                let content = "1 0 0 rg 4 4 20 8 re f\n0 0 1 rg 40 16 16 12 re f\n";
                let objs = [
                    "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
                    "<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_string(),
                    format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 64 32] /Rotate {rotate} /Contents 4 0 R >>"),
                    format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()),
                ];
                let mut out = String::from("%PDF-1.7\n");
                let mut at = Vec::new();
                for (i, o) in objs.iter().enumerate() {
                    at.push(out.len());
                    out += &format!("{} 0 obj\n{o}\nendobj\n", i + 1);
                }
                let x = out.len();
                out += &format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1);
                for o in at {
                    out += &format!("{o:010} 00000 n \n");
                }
                out += &format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1);
                Document::from_bytes(out.into_bytes(), None).unwrap()
            }

            fn readback(gpu: &Gpu, texture: &wgpu::Texture, width: u32, height: u32) -> Vec<u8> {
                let row = (width * 4).div_ceil(256) * 256;
                let buf = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                    label: None,
                    size: u64::from(row * height),
                    usage: wgpu::BufferUsages::COPY_DST | wgpu::BufferUsages::MAP_READ,
                    mapped_at_creation: false,
                });
                let mut enc = gpu.device.create_command_encoder(&Default::default());
                enc.copy_texture_to_buffer(
                    texture.as_image_copy(),
                    wgpu::TexelCopyBufferInfo {
                        buffer: &buf,
                        layout: wgpu::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(row), rows_per_image: None },
                    },
                    texture.size(),
                );
                gpu.queue.submit([enc.finish()]);
                let slice = buf.slice(..);
                slice.map_async(wgpu::MapMode::Read, |r| r.unwrap());
                gpu.device.poll(wgpu::PollType::wait_indefinitely()).unwrap();
                let mapped = slice.get_mapped_range().unwrap();
                mapped.chunks(row as usize).flat_map(|r| &r[..(width * 4) as usize]).copied().collect()
            }

            rune::gpu::register_wgsl_compiler();
            let instance = wgpu::Instance::new(wgpu::InstanceDescriptor::new_without_display_handle());
            let adapter = rune::task::block_on(instance.request_adapter(&Default::default())).unwrap();
            let (device, queue) = rune::task::block_on(adapter.request_device(&Default::default())).unwrap();
            let gpu = Gpu { device, queue, adapter: adapter.get_info().name };
            let mut renderer = Renderer::new(&gpu.device).unwrap();

            let doc0 = asymmetric_pdf(0);
            let doc90 = asymmetric_pdf(90);
            let s0 = doc0.page_size(0).unwrap();
            let s90 = doc90.page_size(0).unwrap();
            assert_eq!((s0.w, s0.h), (64.0, 32.0));
            assert_eq!((s90.w, s90.h), (32.0, 64.0));
            let scene0 = PageScene::build(&doc0, 0, 1.0).unwrap();
            let scene90 = PageScene::build(&doc90, 0, 1.0).unwrap();
            assert_eq!(scene0.size(), (64.0, 32.0));
            assert_eq!(scene90.size(), (32.0, 64.0));

            let (w, h) = (32u32, 64u32);
            let target = target_texture(&gpu.device, w, h);
            let view = target.create_view(&Default::default());
            let render = |renderer: &mut Renderer, scene: &PageScene, transform| {
                renderer
                    .render_complete(
                        &gpu,
                        &view,
                        w,
                        h,
                        Color::TRANSPARENT,
                        &[Placement { scene, transform, clip: None }],
                    )
                    .unwrap();
                readback(&gpu, &target, w, h)
            };
            let rotated = render(
                &mut renderer,
                &scene0,
                placement_transform([0.0, 0.0, 32.0, 64.0], scene0.size(), Rotation::Cw90),
            );
            let permanent = render(
                &mut renderer,
                &scene90,
                placement_transform([0.0, 0.0, 32.0, 64.0], scene90.size(), Rotation::Cw0),
            );

            let px = |data: &[u8], x: u32, y: u32| -> [u8; 4] {
                let i = 4 * ((y * w + x) as usize);
                [data[i], data[i + 1], data[i + 2], data[i + 3]]
            };
            // The art is asymmetric: red near the bottom-left, blue near the top-right after turning.
            let has_red = (0..h).any(|y| (0..w).any(|x| {
                let p = px(&rotated, x, y);
                p[0] > 200 && p[1] < 60 && p[2] < 60
            }));
            let has_blue = (0..h).any(|y| (0..w).any(|x| {
                let p = px(&rotated, x, y);
                p[2] > 200 && p[0] < 60 && p[1] < 60
            }));
            assert!(has_red && has_blue, "rotated render must contain both asymmetric marks");

            let mut worst = 0u8;
            let mut mismatches = 0usize;
            for y in 0..h {
                for x in 0..w {
                    let (a, b) = (px(&rotated, x, y), px(&permanent, x, y));
                    for ch in 0..4 {
                        let d = a[ch].abs_diff(b[ch]);
                        worst = worst.max(d);
                        if d > 2 {
                            mismatches += 1;
                        }
                    }
                }
            }
            assert_eq!(mismatches, 0, "rotated GPU placement differs from permanent /Rotate 90 (worst channel delta {worst})");
        }
    }
}

#[cfg(not(feature = "gpu"))]
mod imp {
    use super::{GpuConfig, GpuHost, Overlays, draw_ui};
    use crate::layout::Rotation;
    use reader_core::{Document, PageTheme};
    use rune::{El, Waker};

    pub const MARK: u32 = 0x7000_0000;

    pub fn enabled() -> bool {
        false
    }

    pub fn scene_scale(rs: f32) -> f32 {
        rs
    }

    pub const DEFAULT_SCENE_BUDGET: usize = if cfg!(windows) { 64 << 20 } else { 128 << 20 };

    pub struct Scenes;

    impl Scenes {
        pub fn new(_trace: bool) -> Option<Self> {
            None
        }
        pub fn new_with_headless(_trace: bool, _headless_gpu: bool) -> Option<Self> {
            None
        }
        pub fn set_waker(&self, _w: Waker) {}
        pub fn take_landed(&self) -> bool {
            false
        }
        pub fn want_themed(&self, _doc: &Document, _pages: impl IntoIterator<Item = usize>, _scale: f32, _theme: PageTheme) {}
        pub fn want_more_themed(&self, _doc: &Document, _pages: impl IntoIterator<Item = usize>, _scale: f32, _theme: PageTheme) {}
        pub fn want_batches(&self, _batches: &[(&Document, &[usize], f32, PageTheme)]) {}
        pub fn want_batches_visible(&self, _visible_batches: usize, _batches: &[(&Document, &[usize], f32, PageTheme)]) {}
        pub fn set_budget(&self, _bytes: usize) {}
        pub fn budget(&self) -> usize {
            DEFAULT_SCENE_BUDGET
        }
        pub fn usage(&self) -> (usize, usize) {
            (0, 0)
        }
        pub fn trim_keeping(&self, _keep: &[(u64, std::ops::Range<usize>, PageTheme)]) -> usize {
            0
        }
        pub fn forget(&self, _doc: u64) {}
        pub fn invalidate_doc_layers(&self, _doc: u64) {}
        pub fn replace_doc(&self, _old: u64, _new: u64, _pairs: &[(usize, usize)], _redrawn: &std::collections::HashSet<usize>) {}
        pub fn draws_themed(&self, _doc: u64, _page: usize, _theme: PageTheme) -> bool {
            false
        }
        pub fn has_themed(&self, _doc: u64, _page: usize, _theme: PageTheme) -> bool {
            false
        }
        pub fn active(&self) -> bool {
            false
        }
        pub fn current_themed(&self, _doc: &Document, _page: usize, _theme: PageTheme) -> Option<bool> {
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

    #[derive(Default)]
    pub struct PageCompositor;

    impl PageCompositor {
        pub fn new(_config: GpuConfig) -> Self {
            Self
        }
        pub fn render_frame<S: GpuHost>(&mut self, f: &mut rune::Frame<'_, S>, overlays: &mut dyn Overlays<S>) {
            draw_ui(f, overlays);
        }
        pub fn drew(&self) -> bool {
            false
        }
        pub fn release_gpu(&mut self) {}
        pub fn animating(&self) -> bool {
            false
        }
        pub fn trim_caches(&mut self, _trim: rune::CacheTrim) -> bool {
            false
        }
    }

    pub fn settle() {}

    pub fn effect_themed(_doc: u64, _page: usize, _theme: PageTheme) -> El {
        rune::el()
    }

    pub fn effect_themed_rotated(_doc: u64, _page: usize, _theme: PageTheme, _rotation: Rotation) -> El {
        rune::el()
    }
}

/// Ready-to-attach `rune::Compositor<S>` for any Rune host app embedding a [`crate::PdfView`].
///
/// Attach with `rune::App::new(spec).compositor(PdfCompositor::new(|s: &MyApp| &s.pdf))`.
/// When the `gpu` feature is disabled or unavailable at runtime, this transparently delegates to
/// Rune's standard CPU-tile UI pass.
pub struct PdfCompositor<S, F> {
    get: F,
    pages: Option<PageCompositor>,
    _marker: std::marker::PhantomData<fn(&S)>,
}

impl<S, F> PdfCompositor<S, F>
where
    F: Fn(&S) -> &crate::PdfView + 'static,
{
    pub fn new(get: F) -> Self {
        Self::with_config(get, GpuConfig::default())
    }

    pub fn with_config(get: F, config: GpuConfig) -> Self {
        let pages = enabled().then(|| PageCompositor::new(config));
        Self { get, pages, _marker: std::marker::PhantomData }
    }
}

impl<S: 'static, F: Fn(&S) -> &crate::PdfView + 'static> rune::Compositor<S> for PdfCompositor<S, F> {
    fn supports_cpu(&self) -> bool {
        true
    }

    fn render(&mut self, f: &mut rune::Frame<'_, S>) {
        let Some(pages) = self.pages.as_mut() else {
            f.draw_ui();
            return;
        };
        pages.render_for_view(f, &self.get);
    }

    fn release_gpu(&mut self) {
        if let Some(pages) = self.pages.as_mut() {
            pages.release_gpu();
        }
    }

    fn draws_own(&self) -> bool {
        self.pages.as_ref().is_some_and(|p| p.drew())
    }

    fn animating(&self) -> bool {
        self.pages.as_ref().is_some_and(|p| p.animating())
    }

    fn trim_caches(&mut self, trim: rune::CacheTrim) -> bool {
        let Some(pages) = self.pages.as_mut() else { return false };
        pages.trim_caches(trim)
    }

    fn partial_frames(&self) -> bool {
        true
    }
}

impl PageCompositor {
    /// Render GPU pages for a host state `S` that exposes a [`crate::PdfView`] via `get`, without
    /// requiring `S` to implement [`GpuHost`].
    pub fn render_for_view<S, F>(&mut self, f: &mut rune::Frame<'_, S>, get: &F)
    where
        F: Fn(&S) -> &crate::PdfView,
    {
        #[cfg(not(feature = "gpu"))]
        {
            let _ = get;
            f.draw_ui();
        }
        #[cfg(feature = "gpu")]
        {
            let mut none = NoOverlays;
            self.render_frame_access(f, &mut none, &PdfViewHost(get));
        }
    }
}