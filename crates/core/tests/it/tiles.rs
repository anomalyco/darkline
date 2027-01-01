//! Tiles as the views ask for them. A tile scrolled away from and back to while it was drawn
//! never came: its render was told to cancel, and the second `want` skipped it as in flight.
//! And a tile's pixels are the page's: an image enlarged without interpolation took the source
//! column beside the right one along a page-wide row, where a tile's shorter row didn't (a
//! one-pixel seam at a tile's edge on a slide's banner at 250%).

use reader_core::display::vello_cpu::kurbo::{Affine, BezPath, Rect, Stroke};
use reader_core::display::vello_cpu::peniko::{BlendMode, Fill};
use reader_core::display::vello_cpu::{PaintType, Tint};
use reader_core::display::{ListOptions, Sink};
use reader_core::{Backend, Bitmap, CancelToken, DocInfo, Document, Error, OutlineItem, PageContent, PageRenderer, PageTheme, PixelRect, Rasterizer, RenderRequest, Result, Size, TileJob, TileKey, Transform};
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
        let tile = doc.render(&req.clone().region(PixelRect::new(x0, 0, 512.min(w - x0), h)), &cancel).unwrap();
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

fn pdf(objs: &[Vec<u8>]) -> Vec<u8> {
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

fn obj(s: &str) -> Vec<u8> {
    s.as_bytes().to_vec()
}

fn stream(dict: &str, data: &[u8]) -> Vec<u8> {
    let mut v = format!("<< {dict} /Length {} >>\nstream\n", data.len()).into_bytes();
    v.extend_from_slice(data);
    v.extend_from_slice(b"\nendstream");
    v
}

fn fields(out: &mut Vec<u8>, values: &[u32], widths: &[usize]) {
    for (v, w) in values.iter().zip(widths) {
        out.extend_from_slice(&v.to_be_bytes()[4 - w..]);
    }
}

/// A TrueType font of three glyphs whose glyph 2 is a square (CID 2 under Identity-H).
fn square_font() -> Vec<u8> {
    let mut tables: Vec<(&[u8; 4], Vec<u8>)> = Vec::new();
    let mut head = Vec::new();
    fields(&mut head, &[0x10000, 0x10000, 0, 0x5F0F_3CF5, 0, 1000, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 2, 1, 0], &[4, 4, 4, 4, 2, 2, 4, 4, 4, 4, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    tables.push((b"head", head));
    let mut hhea = Vec::new();
    fields(&mut hhea, &[0x10000, 880, 0xFF88, 0, 1000, 0, 0, 0, 1, 0, 0, 0, 0, 0, 0, 0, 3], &[4, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2, 2]);
    tables.push((b"hhea", hhea));
    let mut maxp = Vec::new();
    fields(&mut maxp, &[0x10000, 3], &[4, 2]);
    maxp.resize(32, 0);
    tables.push((b"maxp", maxp));
    tables.push((b"hmtx", (0..3).flat_map(|_| [0x03, 0xE8, 0, 0]).collect()));
    let mut glyf = Vec::new();
    fields(&mut glyf, &[1, 100, 0, 600, 700, 3, 0, 0x0101_0101, 100, 500, 0, 0xFE0C, 0, 0, 700, 0], &[2, 2, 2, 2, 2, 2, 2, 4, 2, 2, 2, 2, 2, 2, 2, 2]);
    let mut loca = Vec::new();
    fields(&mut loca, &[0, 0, 0, glyf.len() as u32], &[4, 4, 4, 4]);
    tables.push((b"loca", loca));
    tables.push((b"glyf", glyf));
    let mut cmap = Vec::new();
    fields(&mut cmap, &[0, 1, 3, 10, 12, 12, 0, 28, 0, 1, 'A' as u32, 'A' as u32, 2], &[2, 2, 2, 2, 4, 2, 2, 4, 4, 4, 4, 4, 4]);
    tables.push((b"cmap", cmap));
    tables.sort_by_key(|t| *t.0);
    let mut out = Vec::new();
    fields(&mut out, &[0x10000, tables.len() as u32, 0, 0, 0], &[4, 2, 2, 2, 2]);
    let mut offset = 12 + 16 * tables.len();
    for (tag, data) in &tables {
        out.extend_from_slice(*tag);
        fields(&mut out, &[0, offset as u32, data.len() as u32], &[4, 4, 4]);
        offset += data.len().next_multiple_of(4);
    }
    for (_, data) in &tables {
        out.extend_from_slice(data);
        out.resize(out.len().next_multiple_of(4), 0);
    }
    out
}

/// A 200 x 200 page with font F1 (objects 4-7), contents object 8, and `extra` objects from 9.
fn page_with_font(resources: &str, content: &str, extra: Vec<Vec<u8>>) -> Vec<u8> {
    let font = square_font();
    let mut objs = vec![
        obj("<< /Type /Catalog /Pages 2 0 R >>"),
        obj("<< /Type /Pages /Kids [3 0 R] /Count 1 >>"),
        obj(&format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 200 200] /Resources << /Font << /F1 4 0 R >> {resources} >> /Contents 8 0 R >>")),
        obj("<< /Type /Font /Subtype /Type0 /BaseFont /Square /Encoding /Identity-H /DescendantFonts [5 0 R] >>"),
        obj("<< /Type /Font /Subtype /CIDFontType2 /BaseFont /Square /CIDSystemInfo << /Registry (Adobe) /Ordering (Identity) /Supplement 0 >> /FontDescriptor 6 0 R >>"),
        obj("<< /Type /FontDescriptor /FontName /Square /Flags 32 /FontBBox [0 0 1000 1000] /ItalicAngle 0 /Ascent 880 /Descent -120 /CapHeight 700 /StemV 80 /FontFile2 7 0 R >>"),
        stream(&format!("/Length1 {}", font.len()), &font),
        stream("", content.as_bytes()),
    ];
    objs.extend(extra);
    pdf(&objs)
}

fn gray_image() -> Vec<u8> {
    let data: Vec<u8> = (0usize..64).map(|i| if (i + i / 8).is_multiple_of(2) { 0 } else { 255 }).collect();
    stream("/Type /XObject /Subtype /Image /Width 8 /Height 8 /ColorSpace /DeviceGray /BitsPerComponent 8", &data)
}

#[derive(Default)]
struct Trace {
    log: Vec<&'static str>,
    solid_paints: usize,
    non_solid_paints: usize,
    black_paints: usize,
    pushes: usize,
    pops: usize,
    fills: usize,
    strokes: usize,
    resets: usize,
    stroke_widths: Vec<f64>,
}

impl Sink for Trace {
    fn set_transform(&mut self, _: Affine) {
        self.log.push("transform");
    }
    fn set_fill_rule(&mut self, _: Fill) {
        self.log.push("fill_rule");
    }
    fn set_paint(&mut self, p: &PaintType) {
        match p {
            PaintType::Solid(c) => {
                self.solid_paints += 1;
                let [r, g, b, a] = c.components;
                if r == 0.0 && g == 0.0 && b == 0.0 && a == 1.0 {
                    self.black_paints += 1;
                }
                self.log.push("paint:solid");
            }
            PaintType::Gradient(_) => {
                self.non_solid_paints += 1;
                self.log.push("paint:gradient");
            }
            PaintType::Image(_) => {
                self.non_solid_paints += 1;
                self.log.push("paint:image");
            }
        }
    }
    fn set_paint_transform(&mut self, _: Affine) {
        self.log.push("paint_transform");
    }
    fn set_stroke(&mut self, s: &Stroke) {
        self.stroke_widths.push(s.width);
        self.log.push("stroke");
    }
    fn set_blend_mode(&mut self, _: BlendMode) {
        self.log.push("blend");
    }
    fn set_tint(&mut self, _: Option<Tint>) {
        self.log.push("tint");
    }
    fn set_aliasing_threshold(&mut self, _: Option<u8>) {
        self.log.push("aliasing");
    }
    fn reset_state(&mut self) {
        self.resets += 1;
        self.log.push("reset");
    }
    fn fill_path(&mut self, _: &BezPath) {
        self.fills += 1;
        self.log.push("fill_path");
    }
    fn stroke_path(&mut self, _: &BezPath) {
        self.strokes += 1;
        self.log.push("stroke_path");
    }
    fn fill_rect(&mut self, _: &Rect) {
        self.fills += 1;
        self.log.push("fill_rect");
    }
    fn push_clip_path(&mut self, _: &BezPath) {
        self.pushes += 1;
        self.log.push("push_clip_path");
    }
    fn push_clip_rect(&mut self, _: &Rect) {
        self.pushes += 1;
        self.log.push("push_clip_rect");
    }
    fn pop_clip(&mut self) {
        self.pops += 1;
        self.log.push("pop_clip");
    }
    fn push_layer(&mut self, _: Option<&BezPath>, _: Option<BlendMode>, _: Option<f32>) {
        self.pushes += 1;
        self.log.push("push_layer");
    }
    fn pop_layer(&mut self) {
        self.pops += 1;
        self.log.push("pop_layer");
    }
}

fn record_page(bytes: Vec<u8>, theme: PageTheme) -> (Document, reader_core::display::PageList) {
    let _caches = crate::limits::shared_caches();
    let doc = Document::from_bytes(bytes, None).unwrap();
    let list = doc
        .display_list(0, 1.0, ListOptions { theme, vector_glyphs: false, ..Default::default() })
        .expect("display list must record");
    (doc, list)
}

/// Chunk-boundary groups: an off-tile clipped group spanning the 512-item boundary, and a second
/// clipped group with an off-tile middle chunk and an on-tile draw. Off-tile at PDF (150,150)
/// (device y 30..50), on-tile at PDF (10,10) (device y 170..190).
fn chunked_groups_pdf() -> Vec<u8> {
    let mut content = String::from("0 0 1 rg\n");
    for _ in 0..440 {
        content.push_str("150 150 20 20 re f\n");
    }
    content.push_str("q 1 1 198 198 re W n\n");
    for _ in 0..120 {
        content.push_str("150 150 20 20 re f\n");
    }
    content.push_str("Q\n");
    content.push_str("q 1 1 198 198 re W n\n");
    for _ in 0..560 {
        content.push_str("150 150 20 20 re f\n");
    }
    content.push_str("10 10 20 20 re f\nQ\n");
    page_with_font("", &content, Vec::new())
}

#[test]
fn chunk_boundary_groups_keep_skipped_and_executed_nesting_balanced() {
    let (_doc, list) = record_page(chunked_groups_pdf(), PageTheme::Original);
    let mut on = Trace::default();
    list.replay(&mut on, Some(Rect::new(0.0, 160.0, 50.0, 200.0)));
    assert_eq!(on.fills, 1, "only the on-tile fill executes: {:?}", on.log);
    assert_eq!((on.pushes, on.pops, on.strokes), (1, 1, 0), "{:?}", on.log);
    let push = on.log.iter().position(|&e| e.starts_with("push")).expect("push");
    let fill = on.log.iter().position(|&e| e == "fill_rect" || e == "fill_path").expect("fill");
    let pop = on.log.iter().position(|&e| e.starts_with("pop")).expect("pop");
    assert!(push < fill && fill < pop, "{:?}", on.log);

    let mut off = Trace::default();
    list.replay(&mut off, Some(Rect::new(0.0, 0.0, 5.0, 200.0)));
    assert_eq!((off.pushes, off.pops, off.fills, off.strokes), (0, 0, 0, 0), "{:?}", off.log);
}

/// An outer clip covering the page with an empty clip inside it and 700 off-tile fills at PDF
/// (10,10) (device x 10..30, y 170..190).
fn empty_group_pdf() -> Vec<u8> {
    let mut content = String::from("q 1 1 198 198 re W n\nq 10 10 20 20 re W n Q\n");
    for _ in 0..700 {
        content.push_str("10 10 20 20 re f\n");
    }
    content.push_str("Q\n");
    page_with_font("", &content, Vec::new())
}

#[test]
fn empty_clip_groups_do_not_widen_chunk_bounds_or_emit_a_push() {
    let (_doc, list) = record_page(empty_group_pdf(), PageTheme::Original);
    let mut off = Trace::default();
    list.replay(&mut off, Some(Rect::new(100.0, 180.0, 150.0, 200.0)));
    assert_eq!((off.pushes, off.pops, off.fills), (0, 0, 0), "a chunk poisoned to +infinity ran: {:?}", off.log);

    let mut all = Trace::default();
    list.replay(&mut all, None);
    assert_eq!(all.fills, 700, "{:?}", all.log);
    assert_eq!((all.pushes, all.pops), (1, 1), "only the outer clip pushes: {:?}", all.log);
}

fn image_and_text_pdf() -> Vec<u8> {
    let content = "q 20 0 0 20 10 10 cm /Im Do Q\nBT /F1 40 Tf 20 100 Td <0002000200020002> Tj ET";
    page_with_font("/XObject << /Im 9 0 R >>", content, vec![gray_image()])
}

fn shading_and_text_pdf() -> Vec<u8> {
    let content = "q 20 60 160 80 re W n /Sh1 sh Q\nBT /F1 40 Tf 20 100 Td <0002000200020002> Tj ET";
    let shading = obj("<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [20 100 180 100] /Extend [true true] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >>");
    page_with_font("/Shading << /Sh1 9 0 R >>", content, vec![shading])
}

#[test]
fn glyphs_after_an_image_or_shading_do_not_re_emit_its_paint() {
    for (name, bytes) in [("image", image_and_text_pdf()), ("shading", shading_and_text_pdf())] {
        let (_doc, list) = record_page(bytes, PageTheme::Original);
        let mut trace = Trace::default();
        list.replay(&mut trace, None);
        assert!(trace.non_solid_paints >= 1, "{name}: image/shading paint never emitted: {:?}", trace.log);
        assert!(trace.solid_paints >= 4, "{name}: glyph paths never painted: {:?}", trace.log);
        let first_glyph = trace.log.iter().position(|&e| e == "paint:solid").expect("glyph paint");
        assert!(
            !trace.log[first_glyph..].iter().any(|&e| e == "paint:image" || e == "paint:gradient"),
            "{name}: stale image/shading paint re-emitted after glyphs: {:?}",
            trace.log
        );
    }
}

#[test]
fn night_theme_default_paint_is_not_replaced_with_black_by_glyph_replay() {
    for size in [24, 40] {
        let content = format!("BT /F1 {size} Tf 20 100 Td <0002000200020002> Tj ET");
        let (_doc, list) = record_page(page_with_font("", &content, Vec::new()), PageTheme::Night);
        let mut trace = Trace::default();
        list.replay(&mut trace, None);
        assert_eq!(trace.black_paints, 0, "size {size}: black synthesized for a default-painted glyph: {:?}", trace.log);
        assert!(trace.fills >= 4, "size {size}: glyphs drew nothing: {:?}", trace.log);
    }
}

#[test]
fn strokes_after_skipped_chunks_resolve_their_state_in_sink_replay() {
    let mut content = String::from("q 8 0 0 8 150 150 cm /Im Do Q\n");
    for _ in 0..300 {
        content.push_str("1 w 150 150 10 10 re S\n");
    }
    content.push_str("q 2 0 0 2 10 10 cm 4 w 0 0 1 1 re S Q\n");
    let (_doc, list) = record_page(page_with_font("/XObject << /Im 9 0 R >>", &content, vec![gray_image()]), PageTheme::Original);
    let mut trace = Trace::default();
    list.replay(&mut trace, Some(Rect::new(0.0, 175.0, 25.0, 200.0)));
    assert_eq!(trace.strokes, 1, "{:?}", trace.log);
    assert_eq!(trace.stroke_widths.len(), 1, "{:?}", trace.log);
    assert!((trace.stroke_widths[0] - 4.0).abs() < 1e-6, "stroke width {}: {:?}", trace.stroke_widths[0], trace.log);
    assert_eq!((trace.fills, trace.pushes, trace.pops), (0, 0, 0), "{:?}", trace.log);
    assert_eq!(trace.resets, 1, "{:?}", trace.log);
}

fn multi_chunk_page_pdf() -> Vec<u8> {
    let mut content = String::new();
    for i in 0usize..260 {
        let x = (i % 10) as f64 * 18.0 + 4.0;
        let y = (i / 10) as f64 * 7.0 + 4.0;
        let c = if i.is_multiple_of(2) { "0.8 0.1 0.1" } else { "0.1 0.2 0.8" };
        content.push_str(&format!("{c} rg {x} {y} 14 9 re f\n"));
    }
    for i in 0..360 {
        let x = (i % 11) as f64 * 16.0 + 5.0;
        let y = (i / 11) as f64 * 5.0 + 10.0;
        let w = 1.0 + (i % 4) as f64;
        content.push_str(&format!("0.1 0.4 0.2 rg {w} w {x} {y} 10 6 re S\n"));
    }
    content.push_str("q 24 0 0 24 20 20 cm /Im Do Q\n");
    content.push_str("BT /F1 24 Tf 10 170 Td <0002000200020002> Tj ET\n");
    content.push_str("BT /F1 40 Tf 60 120 Td <0002000200020002> Tj ET\n");
    content.push_str("q 10 10 180 180 re W n\nq 20 20 10 10 re W n Q\n");
    for i in 0..80 {
        let x = (i % 8) as f64 * 20.0 + 15.0;
        let y = (i / 8) as f64 * 3.0 + 15.0;
        content.push_str(&format!("0.6 0.3 0.1 rg {x} {y} 12 8 re f\n"));
    }
    content.push_str("BT /F1 16 Tf 25 60 Td <0002000200020002> Tj ET\nQ\n");
    content.push_str("q /Half gs /G Do Q\n");
    content.push_str("q 20 140 160 20 re W n /Sh1 sh Q\n");
    let form = stream(
        "/Type /XObject /Subtype /Form /BBox [0 0 200 200] /Group << /S /Transparency /CS /DeviceRGB >> /Resources << /Font << /F1 4 0 R >> >>",
        b"0.2 0.4 0.8 rg 20 20 60 60 re f\nBT /F1 24 Tf 30 100 Td <0002000200020002> Tj ET",
    );
    let shading = obj("<< /ShadingType 2 /ColorSpace /DeviceRGB /Coords [20 150 180 150] /Extend [true true] /Function << /FunctionType 2 /Domain [0 1] /C0 [1 0 0] /C1 [0 0 1] /N 1 >> >>");
    page_with_font(
        "/XObject << /Im 9 0 R /G 10 0 R >> /Shading << /Sh1 11 0 R >> /ExtGState << /Half << /ca 0.5 >> >>",
        &content,
        vec![gray_image(), form, shading],
    )
}

#[test]
fn tiled_and_full_page_replay_match_across_chunks_clips_strokes_and_glyphs() {
    let _caches = crate::limits::shared_caches();
    let doc = Document::from_bytes(multi_chunk_page_pdf(), None).unwrap();
    for theme in [PageTheme::Original, PageTheme::Night] {
        let list = doc
            .display_list(0, 1.0, ListOptions { theme, vector_glyphs: false, ..Default::default() })
            .expect("display list must record");
        assert!(list.ops() > 1024, "only {} ops, need multiple chunks", list.ops());
        let mut req = RenderRequest::page(0, 1.0);
        req.theme = theme;
        let page = doc.render(&req, &CancelToken::new()).unwrap();
        let cancel = CancelToken::new();
        for y in [0u32, 100] {
            for x in [0u32, 100] {
                let tile = doc.render(&req.clone().region(PixelRect::new(x, y, 100, 100)), &cancel).unwrap();
                for row in 0..100u32 {
                    let src = (((y + row) * page.width + x) * 4) as usize;
                    let dst = (row * 100 * 4) as usize;
                    assert_eq!(&page.data[src..src + 400], &tile.data[dst..dst + 400], "{theme:?} tile ({x},{y}) row {row}");
                }
            }
        }
    }
}