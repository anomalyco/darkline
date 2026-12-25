//! Tiles as the views ask for them. A tile scrolled away from and back to while it was drawn
//! never came: its render was told to cancel, and the second `want` skipped it as in flight.
//! And a tile's pixels are the page's: an image enlarged without interpolation took the source
//! column beside the right one along a page-wide row, where a tile's shorter row didn't (a
//! one-pixel seam at a tile's edge on a slide's banner at 250%).

use reader_core::{Backend, Bitmap, CancelToken, DocInfo, Document, Error, OutlineItem, PageContent, PageRenderer, PixelRect, Rasterizer, RenderRequest, Result, Size, TileJob, TileKey, Transform};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex};
use std::time::Duration;

#[derive(Default)]
struct Renders {
    started: AtomicUsize,
    drawing: AtomicUsize,
    most_at_once: AtomicUsize,
}

/// A page whose first render, once started, waits for the test to let it go; a render told to
/// cancel meanwhile then ends as the engine's do.
struct Held {
    renders: Arc<Renders>,
    started: Mutex<Sender<()>>,
    go: Mutex<Receiver<()>>,
}

impl Backend for Held {
    fn name(&self) -> &'static str {
        "test"
    }
    fn page_count(&self) -> usize {
        1
    }
    fn page_size(&self, _page: usize) -> Result<Size> {
        Ok(Size { w: 64.0, h: 64.0 })
    }
    fn info(&self) -> DocInfo {
        DocInfo::default()
    }
    fn outline(&self) -> Vec<OutlineItem> {
        Vec::new()
    }
    fn content(&self, _page: usize) -> Result<PageContent> {
        Ok(PageContent::default())
    }
    fn rasterizer(&self) -> &dyn Rasterizer {
        self
    }
}

impl Rasterizer for Held {
    fn render(&self, req: &RenderRequest, cancel: &CancelToken) -> Result<Bitmap> {
        let r = &self.renders;
        let now = r.drawing.fetch_add(1, Ordering::SeqCst) + 1;
        r.most_at_once.fetch_max(now, Ordering::SeqCst);
        if r.started.fetch_add(1, Ordering::SeqCst) == 0 {
            self.started.lock().unwrap().send(()).unwrap();
            self.go.lock().unwrap().recv().unwrap();
        }
        r.drawing.fetch_sub(1, Ordering::SeqCst);
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        Ok(Bitmap { width: 64, height: 64, data: vec![255; 64 * 64 * 4], page_to_pixel: Transform::scale(req.scale), truncated: false, provisional: false })
    }
}

#[test]
fn a_tile_scrolled_away_from_and_back_to_while_drawn_comes() {
    let (started, on_start) = channel();
    let (go, wait) = channel();
    let renders = Arc::new(Renders::default());
    let doc = Document::from_backend(Box::new(Held { renders: renders.clone(), started: Mutex::new(started), go: Mutex::new(wait) }));
    // Two workers: one is free to take the tile again while the first still draws it.
    let renderer = PageRenderer::new(2, 64 << 20);
    let key = TileKey::tile(doc.id(), 0, 1.0, 0, 0);
    let wanted = || vec![TileJob { doc: doc.clone(), key }];
    renderer.want(wanted());
    on_start.recv_timeout(Duration::from_secs(10)).expect("the tile wasn't drawn");
    // Scrolled away (its render is told to cancel) and back, before that render noticed.
    renderer.want(Vec::new());
    renderer.want(wanted());
    go.send(()).unwrap();
    assert!(renderer.wait_idle(Duration::from_secs(10)), "still busy");
    assert!(renderer.get(&key).is_some(), "the tile never came");
    assert_eq!(renders.started.load(Ordering::SeqCst), 2, "drawn again once, after the cancelled render");
    assert_eq!(renders.most_at_once.load(Ordering::SeqCst), 1, "drawn twice at once");
}

/// A 960 x 4 pt page filled by a 1280 x 1 gray image without interpolation, its columns
/// alternately black and white, drawn 959.99992 pt wide (a slide's banner: just under 1.875
/// device pixels a column at 250%).
fn banner() -> Vec<u8> {
    let columns: Vec<u8> = (0..1280u32).map(|i| if i.is_multiple_of(2) { 0 } else { 255 }).collect();
    let content = "q 959.99992 0 0 4 0 0 cm /Im Do Q";
    let mut objs: Vec<Vec<u8>> = vec![
        b"<< /Type /Catalog /Pages 2 0 R >>".to_vec(),
        b"<< /Type /Pages /Kids [3 0 R] /Count 1 >>".to_vec(),
        b"<< /Type /Page /Parent 2 0 R /MediaBox [0 0 960 4] /Resources << /XObject << /Im 5 0 R >> >> /Contents 4 0 R >>".to_vec(),
        format!("<< /Length {} >>\nstream\n{content}\nendstream", content.len()).into_bytes(),
    ];
    let mut image = format!("<< /Type /XObject /Subtype /Image /Width 1280 /Height 1 /ColorSpace /DeviceGray /BitsPerComponent 8 /Length {} >>\nstream\n", columns.len()).into_bytes();
    image.extend_from_slice(&columns);
    image.extend_from_slice(b"\nendstream");
    objs.push(image);
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n", i + 1).as_bytes());
        out.extend_from_slice(o);
        out.extend_from_slice(b"\nendobj\n");
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    out
}

#[test]
fn an_enlarged_images_columns_are_the_same_in_a_tile_and_the_page() {
    let doc = Document::from_bytes(banner(), None).unwrap();
    let req = RenderRequest::page(0, 2.5);
    let page = doc.render(&req, &CancelToken::new()).unwrap();
    let (w, h) = (page.width, page.height);
    assert_eq!(w, 2400);
    let cancel = CancelToken::new();
    for x0 in (0..w).step_by(512) {
        let tile = doc.render(&req.region(PixelRect::new(x0, 0, 512.min(w - x0), h)), &cancel).unwrap();
        for y in 0..h {
            for x in 0..tile.width {
                let (a, b) = (page.data[((y * w + x0 + x) * 4) as usize], tile.data[((y * tile.width + x) * 4) as usize]);
                assert_eq!(a, b, "column {} row {y}: {a} on the page, {b} in the tile", x0 + x);
            }
        }
    }
    // Each pixel shows the source column under its centre (959.99992 pt is 2399.9998 pixels).
    let scale = 959.99992 * 2.5 / 1280.0;
    for x in 0..w {
        let column = ((x as f64 + 0.5) / scale).floor() as u32;
        let want = if column.is_multiple_of(2) { 0 } else { 255 };
        assert_eq!(page.data[(x * 4) as usize], want, "column {x} shows source column {column}");
    }
}

/// A fast multi-page backend whose every render produces a non-solid 64x64 RGBA bitmap (16 KiB),
/// so bitmaps count against `PageRenderer`'s byte budget without solid-colour collapsing.
struct Striped {
    pages: usize,
    renders: Arc<AtomicUsize>,
}

impl Backend for Striped {
    fn name(&self) -> &'static str {
        "striped"
    }
    fn page_count(&self) -> usize {
        self.pages
    }
    fn page_size(&self, _page: usize) -> Result<Size> {
        Ok(Size { w: 1000.0, h: 250.0 })
    }
    fn info(&self) -> DocInfo {
        DocInfo::default()
    }
    fn outline(&self) -> Vec<OutlineItem> {
        Vec::new()
    }
    fn content(&self, _page: usize) -> Result<PageContent> {
        Ok(PageContent::default())
    }
    fn rasterizer(&self) -> &dyn Rasterizer {
        self
    }
}

impl Rasterizer for Striped {
    fn render(&self, req: &RenderRequest, cancel: &CancelToken) -> Result<Bitmap> {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        self.renders.fetch_add(1, Ordering::SeqCst);
        let (w, h) = (64u32, 64u32);
        let mut data = vec![0x20u8; (w * h * 4) as usize];
        // Vary pixel 0 so solid_colour() never collapses the bitmap to 0 bytes.
        data[0] = 0xE0;
        Ok(Bitmap { width: w, height: h, data, page_to_pixel: Transform::scale(req.scale), truncated: false, provisional: false })
    }
}

const ENTRY_BYTES: usize = 64 * 64 * 4;

fn drive_wake_loop(renderer: &PageRenderer, jobs: &[TileJob], max_wakes: usize) -> usize {
    let (tx, rx) = channel();
    renderer.set_notify(move || {
        let _ = tx.send(());
    });
    renderer.want(jobs.to_vec());
    let mut wakes = 0;
    loop {
        assert!(renderer.wait_idle(Duration::from_secs(5)), "renderer never went idle");
        let mut got = false;
        while rx.try_recv().is_ok() {
            got = true;
        }
        if !got {
            break;
        }
        wakes += 1;
        if wakes > max_wakes {
            return wakes;
        }
        // Mirror apps/desktop/src/app.rs: a landed tile wakes the UI, which re-syncs want(jobs).
        renderer.want(jobs.to_vec());
    }
    wakes
}

#[test]
fn stale_previews_do_not_evict_wanted_tiles_in_a_loop() {
    let renders = Arc::new(AtomicUsize::new(0));
    let doc = Document::from_backend(Box::new(Striped { pages: 40, renders: renders.clone() }));
    let renderer = PageRenderer::new(1, 20 * ENTRY_BYTES);

    // Fill 18 of 20 slots with off-screen previews (simulating scrolling through many pages).
    let stale: Vec<TileJob> = (0..18).map(|p| TileJob { doc: doc.clone(), key: TileKey::preview(doc.id(), p, 0.5) }).collect();
    renderer.want(stale);
    assert!(renderer.wait_idle(Duration::from_secs(5)));
    assert_eq!(renderer.stats().entries, 18);

    // Stop on page 30 and want 6 sharp tiles (easily fits in the 20-slot budget, but exceeds
    // the 2 free slots left behind the 18 stale previews).
    let before = renders.load(Ordering::SeqCst);
    let wanted: Vec<TileJob> = (0..6).map(|col| TileJob { doc: doc.clone(), key: TileKey::tile(doc.id(), 30, 1.0, col, 0) }).collect();
    let wakes = drive_wake_loop(&renderer, &wanted, 25);
    assert!(wakes <= 6, "wanted tiles thrashed in an eviction loop ({wakes} wakes, {} renders)", renders.load(Ordering::SeqCst) - before);
    assert_eq!(renders.load(Ordering::SeqCst) - before, 6, "each wanted tile should render exactly once");
    for j in &wanted {
        assert!(renderer.has(&j.key), "wanted tile {:?} was evicted", j.key);
    }
    assert!(renderer.stats().bytes <= renderer.stats().budget);
}

#[test]
fn unwanted_tiles_still_evict_before_unwanted_previews() {
    let renders = Arc::new(AtomicUsize::new(0));
    let doc = Document::from_backend(Box::new(Striped { pages: 20, renders }));
    let renderer = PageRenderer::new(1, 8 * ENTRY_BYTES);

    // Cache 4 previews (older ticks) and 4 sharp tiles (newer ticks).
    let previews: Vec<TileJob> = (0..4).map(|p| TileJob { doc: doc.clone(), key: TileKey::preview(doc.id(), p, 0.5) }).collect();
    renderer.want(previews.clone());
    assert!(renderer.wait_idle(Duration::from_secs(5)));

    let old_tiles: Vec<TileJob> = (0..4).map(|p| TileJob { doc: doc.clone(), key: TileKey::tile(doc.id(), p, 1.0, 0, 0) }).collect();
    renderer.want(old_tiles.clone());
    assert!(renderer.wait_idle(Duration::from_secs(5)));

    // Now move to page 10 and request 4 wanted tiles: the 4 unwanted sharp tiles must be evicted
    // before the 4 older unwanted previews, keeping scroll-back previews cached.
    let current: Vec<TileJob> = (0..4).map(|col| TileJob { doc: doc.clone(), key: TileKey::tile(doc.id(), 10, 1.0, col, 0) }).collect();
    renderer.want(current.clone());
    assert!(renderer.wait_idle(Duration::from_secs(5)));

    for j in &current {
        assert!(renderer.has(&j.key), "wanted tile {:?} missing", j.key);
    }
    for j in &previews {
        assert!(renderer.has(&j.key), "unwanted preview {:?} should survive over unwanted sharp tiles", j.key);
    }
    for j in &old_tiles {
        assert!(!renderer.has(&j.key), "unwanted sharp tile {:?} should evict before unwanted previews", j.key);
    }
}

#[test]
fn put_after_want_does_not_evict_wanted_tiles() {
    let renders = Arc::new(AtomicUsize::new(0));
    let doc = Document::from_backend(Box::new(Striped { pages: 10, renders }));
    let renderer = PageRenderer::new(1, 4 * ENTRY_BYTES);

    // Render an off-screen preview and take it out (simulating a shown tile before scrolling away).
    let offscreen = TileKey::preview(doc.id(), 0, 0.5);
    renderer.want(vec![TileJob { doc: doc.clone(), key: offscreen }]);
    assert!(renderer.wait_idle(Duration::from_secs(5)));
    let mut lent = renderer.take(&offscreen).expect("take preview");
    let data = std::mem::take(&mut lent.bitmap.data);

    // Fill the entire 4-slot budget with currently wanted tiles.
    let wanted: Vec<TileJob> = (0..4).map(|col| TileJob { doc: doc.clone(), key: TileKey::tile(doc.id(), 5, 1.0, col, 0) }).collect();
    renderer.want(wanted.clone());
    assert!(renderer.wait_idle(Duration::from_secs(5)));

    // Returning the scrolled-off preview after want() (as tiles::sync's give_back does) must not
    // evict any currently wanted tile.
    renderer.put(offscreen, &lent, data);
    for j in &wanted {
        assert!(renderer.has(&j.key), "wanted tile {:?} was evicted by off-screen put()", j.key);
    }
    assert!(renderer.stats().bytes <= renderer.stats().budget);
}

#[test]
fn split_view_and_duplicate_jobs_converge_without_thrash() {
    let renders = Arc::new(AtomicUsize::new(0));
    let doc_a = Document::from_backend(Box::new(Striped { pages: 30, renders: renders.clone() }));
    let doc_b = Document::from_backend(Box::new(Striped { pages: 30, renders: renders.clone() }));
    let renderer = PageRenderer::new(2, 12 * ENTRY_BYTES);

    // Fill cache with stale previews from doc_a.
    let stale: Vec<TileJob> = (0..12).map(|p| TileJob { doc: doc_a.clone(), key: TileKey::preview(doc_a.id(), p, 0.5) }).collect();
    renderer.want(stale);
    assert!(renderer.wait_idle(Duration::from_secs(5)));

    // Combined split-view want() with both docs plus a duplicated key.
    let shared = TileKey::tile(doc_a.id(), 20, 1.0, 0, 0);
    let jobs = vec![
        TileJob { doc: doc_a.clone(), key: shared },
        TileJob { doc: doc_a.clone(), key: TileKey::tile(doc_a.id(), 20, 1.0, 1, 0) },
        TileJob { doc: doc_b.clone(), key: TileKey::tile(doc_b.id(), 5, 1.0, 0, 0) },
        TileJob { doc: doc_b.clone(), key: TileKey::tile(doc_b.id(), 5, 1.0, 1, 0) },
        TileJob { doc: doc_a.clone(), key: shared },
    ];
    let before = renders.load(Ordering::SeqCst);
    let wakes = drive_wake_loop(&renderer, &jobs, 20);
    assert!(wakes <= 4, "split-view jobs thrashed ({wakes} wakes)");
    assert_eq!(renders.load(Ordering::SeqCst) - before, 4, "each unique wanted tile renders once");
    for j in &jobs {
        assert!(renderer.has(&j.key), "split-view tile {:?} missing", j.key);
    }
}

#[test]
fn tight_budget_wanted_set_converges_and_resumes_after_take() {
    let renders = Arc::new(AtomicUsize::new(0));
    let doc = Document::from_backend(Box::new(Striped { pages: 10, renders: renders.clone() }));
    // Budget holds 4 entries, while the view asks for 8 entries in priority order.
    let renderer = PageRenderer::new(1, 4 * ENTRY_BYTES);
    let jobs: Vec<TileJob> = (0..8).map(|col| TileJob { doc: doc.clone(), key: TileKey::tile(doc.id(), 0, 1.0, col, 0) }).collect();

    let wakes = drive_wake_loop(&renderer, &jobs, 20);
    assert!(wakes <= 8, "tight-budget wanted set looped ({wakes} wakes)");
    // Highest-priority 4 jobs stay cached.
    for j in &jobs[..4] {
        assert!(renderer.has(&j.key), "high-priority tile {:?} should stay cached", j.key);
    }
    assert!(renderer.stats().bytes <= renderer.stats().budget);

    // Repeating want(jobs) while nothing changed must trigger 0 additional renders.
    let settled = renders.load(Ordering::SeqCst);
    for _ in 0..5 {
        renderer.want(jobs.clone());
        assert!(renderer.wait_idle(Duration::from_secs(5)));
    }
    assert_eq!(renders.load(Ordering::SeqCst), settled, "repeat want() re-rendered overflowed jobs");

    // Taking the first 2 tiles out of cache (as show_landed does for visible tiles) frees room so
    // the next 2 deferred jobs automatically resume and land.
    assert!(renderer.take(&jobs[0].key).is_some());
    assert!(renderer.take(&jobs[1].key).is_some());
    assert!(renderer.wait_idle(Duration::from_secs(5)));
    assert!(renderer.has(&jobs[4].key), "deferred tile 4 should render once take() frees room");
    assert!(renderer.has(&jobs[5].key), "deferred tile 5 should render once take() frees room");
}
#[test]
fn shrinking_budget_and_forget_tiles_do_not_requeue_stale_deferred_jobs() {
    let renders = Arc::new(AtomicUsize::new(0));
    let doc = Document::from_backend(Box::new(Striped { pages: 4, renders: renders.clone() }));
    let renderer = PageRenderer::new(1, 2 * ENTRY_BYTES);
    let jobs: Vec<TileJob> = (0..6).map(|col| TileJob { doc: doc.clone(), key: TileKey::tile(doc.id(), 0, 1.0, col, 0) }).collect();
    renderer.want(jobs.clone());
    assert!(renderer.wait_idle(Duration::from_secs(5)));

    // Taking both cached tiles must respect budget (queueing only 2 deferred tiles, not all 4).
    let before_take = renders.load(Ordering::SeqCst);
    assert!(renderer.take(&jobs[0].key).is_some());
    assert!(renderer.take(&jobs[1].key).is_some());
    assert!(renderer.wait_idle(Duration::from_secs(5)));
    assert_eq!(renders.load(Ordering::SeqCst) - before_take, 2, "take() should only wake as many deferred tiles as fit in budget");
    assert!(renderer.has(&jobs[2].key) && renderer.has(&jobs[3].key));

    // Shrinking budget to 0 must not wake deferred jobs.
    let before_shrink = renders.load(Ordering::SeqCst);
    renderer.set_budget(0);
    assert!(renderer.wait_idle(Duration::from_secs(5)));
    assert_eq!(renders.load(Ordering::SeqCst), before_shrink, "shrinking budget must not render deferred jobs");
    assert_eq!(renderer.stats().bytes, 0);

    // Growing budget resumes previously evicted wanted jobs (including bystander-evicted ones)
    // without an intervening want().
    renderer.set_budget(2 * ENTRY_BYTES);
    assert!(renderer.wait_idle(Duration::from_secs(5)));
    assert!(renderer.has(&jobs[2].key) && renderer.has(&jobs[3].key), "growing budget should resume bystander-evicted wanted tiles");

    // Forgetting page 0 tiles must drop page 0's deferred jobs rather than re-queueing them.
    let before_forget = renders.load(Ordering::SeqCst);
    renderer.forget_tiles(doc.id(), 0..1);
    assert!(renderer.wait_idle(Duration::from_secs(5)));
    assert_eq!(renders.load(Ordering::SeqCst), before_forget, "forget_tiles must not re-render forgotten deferred tiles");
}