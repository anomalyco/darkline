//! Keeps the active tab's visible pages fed: asks the core renderer for previews and sharp
//! tiles in priority order, and turns finished bitmaps into Rune `Pixels` for the view. In a
//! split (split.rs) the other pane's pages are fed too, after the focused pane's.

use crate::app::App;
use crate::tab::{View, VisKey};
use crate::layout::Layout;
use reader_core::{Document, PageRenderer, Rect, TILE, Tile, TileJob, TileKey, TileKind};
use std::ops::Range;
use rune::{Color, Pixels};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use rune::time::Instant;
use std::time::Duration;

/// The last camera while opening a file, changing layouts or moving beyond the prefetched pages.
/// The renderer works on the destination; the old pixels stay lent until it has
/// something to draw. Further wheel events replace the destination, not the deadline.
pub struct Handoff {
    pub from: Option<u64>,
    pub scroll: [f32; 2],
    /// Only rearranging the pages replaces the layout. Move the old one here, never copy its page arrays.
    pub layout: Option<Box<Layout>>,
    pages: Range<usize>,
    doc: u64,
    since: Instant,
}

impl Handoff {
    pub fn remaining(&self) -> Option<Duration> {
        Duration::from_millis(150).checked_sub(self.since.elapsed())
    }
}

pub fn hold(s: &mut App, scroll: [f32; 2], layout: Option<Layout>) {
    if s.handoff.is_some() || crate::split::shown(s) {
        return;
    }
    let tab = s.tab();
    // A camera can move before the first paint (restoring a position, following
    // a destination). There are no previous pages to retain in that case.
    if tab.is_some_and(|t| t.first_paint.is_none()) {
        return;
    }
    let pages = tab.map_or(0..0, |t| t.view.vis.first..t.view.vis.last);
    s.handoff = Some(Handoff {
        from: tab.map(|t| t.id),
        scroll,
        layout: layout.map(Box::new),
        pages,
        doc: tab.and_then(|t| t.doc.as_ref()).map_or(0, Document::id),
        since: Instant::now(),
    });
}

/// A bitmap the view shows, and where it sits on its page (pixels at its own scale).
pub struct Shown {
    /// The pixels, or none for a tile of one colour (`solid`), drawn as a filled rectangle.
    pub px: Option<Pixels>,
    pub solid: Color,
    /// From another zoom's display list; replaced when the exact tile lands.
    pub provisional: bool,
    pub x: u32,
    pub y: u32,
    pub w: u32,
    pub h: u32,
    /// The tile taken out of the renderer's cache for these pixels (its `data` moved into
    /// `px`), to give them back when the view lets go (`give_back`); none for a copy.
    pub lent: Option<Arc<Tile>>,
}

/// Decodes a solid tile's sRGB RGBA8 bytes (`Tile::solid`) into Rune's linear sRGB `Color`,
/// matching the sRGB-to-linear decode Rune performs when sampling adjacent `Pixels` tiles.
pub fn solid_color(solid: Option<[u8; 4]>) -> Color {
    solid.map_or(Color::WHITE, |[r, g, b, a]| Color {
        r: rune::color::srgb_decode(r as f32 / 255.0),
        g: rune::color::srgb_decode(g as f32 / 255.0),
        b: rune::color::srgb_decode(b as f32 / 255.0),
        a: a as f32 / 255.0,
    })
}

/// Preview scale for a page: about 640 pixels on its long side, whatever the zoom, so one
/// preview serves every zoom and a long scroll stays cheap.
pub fn preview_scale(w: f32, h: f32) -> f32 {
    (640.0 / w.max(h).max(1.0)).clamp(0.2, 1.5)
}

/// The tiles of `page_rect` (view points) that intersect `view` at render scale `rs`.
fn tiles_in(doc: (u64, u64), page: usize, page_rect: Rect, view: Rect, zoom: f32, rs: f32, out: &mut Vec<TileKey>) {
    let (doc, layers) = doc;
    let r = page_rect.intersect(&view);
    if r.is_empty() {
        return;
    }
    let k = rs / zoom; // pixels per view point
    let fw = (page_rect.width() * k).ceil();
    let fh = (page_rect.height() * k).ceil();
    let t = TILE as f32;
    let c0 = (((r.x0 - page_rect.x0) * k) / t).floor().max(0.0) as u32;
    let c1 = (((r.x1 - page_rect.x0) * k).min(fw) / t).ceil() as u32;
    let r0 = (((r.y0 - page_rect.y0) * k) / t).floor().max(0.0) as u32;
    let r1 = (((r.y1 - page_rect.y0) * k).min(fh) / t).ceil() as u32;
    for row in r0..r1 {
        for col in c0..c1 {
            out.push(TileKey::tile(doc, page, rs, col, row).with_layers(layers));
        }
    }
}

/// The work a view needs, in priority order, and what it shows.
pub struct Plan {
    pub jobs: Vec<TileJob>,
    pub show: HashSet<TileKey>,
    /// Sharp tiles on screen.
    pub tiles: Vec<TileKey>,
    pub vis: Range<usize>,
}

/// Plan the renders for a view of `doc` laid out as `l`, scrolled to `scroll`.
pub fn plan(doc: &Document, l: &Layout, scroll: [f32; 2], viewport: [f32; 2], scale: f32) -> Plan {
    plan_with(doc, l, scroll, viewport, scale, &|_| false)
}

/// `plan`, leaving out the sharp tiles of pages `gpu` draws.
pub fn plan_with(doc: &Document, l: &Layout, scroll: [f32; 2], viewport: [f32; 2], scale: f32, gpu: &dyn Fn(usize) -> bool) -> Plan {
    let (vw, vh) = (viewport[0], viewport[1]);
    let zoom = l.zoom;
    let rs = zoom * scale;
    let half_tile = TILE as f32 / scale * 0.5;
    let view = Rect::from_xywh(scroll[0], scroll[1], vw, vh);
    let shown_view = view.inflate(half_tile, half_tile);
    let vis = l.range(view.y0, view.y1);
    let near = l.range(view.y0 - vh, view.y1 + vh);
    let id = doc.id();
    let layers = doc.layer_generation();

    let mut jobs: Vec<TileJob> = Vec::new();
    let mut show: HashSet<TileKey> = HashSet::new();
    let job = |k: TileKey| TileJob { doc: doc.clone(), key: k };
    let preview = |i: usize| preview_key(l, id, i, layers);
    // 1. Previews of what's on screen: fast, and the fallback everything else draws over.
    for i in vis.clone() {
        let k = preview(i);
        jobs.push(job(k));
        show.insert(k);
    }
    // 2. Sharp tiles on screen, from the middle out. The grid has none: its previews are
    // made at its own small scale, sharp as they are.
    let grid = l.arrange.grid();
    let mut tiles = Vec::new();
    for i in vis.clone().filter(|i| !grid && !gpu(*i)) {
        tiles_in((id, layers), i, l.page_rect(i), shown_view, zoom, rs, &mut tiles);
    }
    let centre = view.center();
    let tile_centre = |k: &TileKey| {
        let (TileKind::Tile { col, row }, r) = (k.kind, l.page_rect(k.page as usize)) else { return 0.0 };
        let px = TILE as f32 * scale.recip();
        let (x, y) = (r.x0 + (col as f32 + 0.5) * px, r.y0 + (row as f32 + 0.5) * px);
        (x - centre.x).powi(2) + (y - centre.y).powi(2)
    };
    tiles.sort_by(|a, b| tile_centre(a).total_cmp(&tile_centre(b)));
    for k in &tiles {
        jobs.push(job(*k));
        show.insert(*k);
    }
    // 3. Previews a screen above and below, then sharp tiles half a screen ahead.
    for i in near.clone() {
        if !vis.contains(&i) {
            let k = preview(i);
            jobs.push(job(k));
            show.insert(k);
        }
    }
    let mut ahead = Vec::new();
    let ahead_view = Rect::new(view.x0, view.y0 - vh * 0.5, view.x1, view.y1 + vh * 0.5);
    for i in l.range(ahead_view.y0, ahead_view.y1).filter(|i| !grid && !gpu(*i)) {
        tiles_in((id, layers), i, l.page_rect(i), ahead_view, zoom, rs, &mut ahead);
    }
    jobs.extend(ahead.into_iter().filter(|k| !show.contains(k)).map(job));
    Plan { jobs, show, tiles, vis }
}

/// Whether page `page` of the active tab is drawn from its document as it is now, not from pixels
/// kept from before an edit: its GPU scene rebuilt, or its CPU tiles on screen and none of them
/// provisional. (A line just edited stays drawn over the page until then.)
pub fn page_current(s: &App, page: usize) -> bool {
    let Some(doc) = s.tab().and_then(|t| t.doc.clone()) else { return true };
    let id = doc.id();
    if let Some(ready) = s.gpu.as_ref().and_then(|g| g.current(&doc, page)) {
        return ready;
    }
    let generation = doc.layer_generation();
    let mut any = false;
    for (_, sh) in s.tiles.iter().filter(|(k, _)| k.doc == id && k.page as usize == page && k.layers == generation && matches!(k.kind, TileKind::Tile { .. })) {
        if sh.provisional {
            return false;
        }
        any = true;
    }
    any
}

/// The other pane of a split: what it wants, planned before the focused pane's and fed after it.
struct Other {
    doc: Document,
    id: u64,
    rs: f32,
    /// Its scenes: the pages on screen, then the ones beside them.
    scenes: Vec<usize>,
    plan: Plan,
    /// Its view in content points, its pages' rectangles there, and their previews.
    view: Rect,
    rects: HashMap<usize, Rect>,
    previews: Vec<TileKey>,
    moving: Range<usize>,
    grid: bool,
}

fn other(s: &App, scale: f32) -> Option<Other> {
    if !crate::split::two(s) {
        return None;
    }
    let (tab, v) = crate::split::other_view(s)?;
    let doc = tab.doc.clone()?;
    let (l, [vw, vh]) = (&v.layout, v.viewport);
    if vw <= 0.0 || l.is_empty() {
        return None;
    }
    let (id, grid) = (doc.id(), l.arrange.grid());
    let on = l.range(v.scroll[1], v.scroll[1] + vh);
    let near = l.range(v.scroll[1] - vh, v.scroll[1] + vh * 2.0);
    let scenes = if grid { Vec::new() } else { on.clone().chain(near.clone().filter(|i| !on.contains(i))).collect() };
    let plan = match &s.gpu {
        Some(g) if !grid => plan_with(&doc, l, v.scroll, v.viewport, scale, &|i| g.draws(id, i)),
        _ => plan(&doc, l, v.scroll, v.viewport, scale),
    };
    let rects = near.map(|i| (i, l.page_rect(i))).collect();
    let previews = plan.vis.clone().map(|i| preview_key(l, id, i, doc.layer_generation())).collect();
    let moving = v.with_flips(plan.vis.clone());
    Some(Other { doc, id, moving, rs: l.zoom * scale, scenes, plan, view: Rect::from_xywh(v.scroll[0], v.scroll[1], vw, vh), rects, previews, grid })
}

/// Whether tile or preview `k` of the page at `r` meets `view` (content points).
fn meets(k: &TileKey, r: Rect, view: &Rect, scale: f32) -> bool {
    match k.kind {
        TileKind::Tile { col, row } => {
            let px = TILE as f32 / scale;
            let x0 = r.x0 + col as f32 * px;
            let y0 = r.y0 + row as f32 * px;
            Rect::new(x0, y0, x0 + px, y0 + px).intersects(view)
        }
        TileKind::Preview => r.intersects(view),
    }
}

/// Make pixels of what's landed among `show` and `wanted` now, at most `budget` of them (the
/// rest set `more`). True when something new shows.
fn show_landed(tiles: &mut HashMap<TileKey, Shown>, renderer: &PageRenderer, show: &HashSet<TileKey>, wanted: &dyn Fn(&TileKey) -> bool, budget: &mut usize, more: &mut bool, trace: bool) -> bool {
    let mut changed = false;
    let pad = std::env::var_os("PAD_TILES").is_some();
    for k in show {
        let stale = tiles.get(k).is_some_and(|sh| sh.provisional);
        if !wanted(k) || !(stale || !tiles.contains_key(k)) {
            continue;
        }
        let Some(t) = renderer.get(k) else { continue };
        if stale && t.provisional() {
            continue;
        }
        if *budget == 0 {
            *more = true;
            continue;
        }
        *budget -= 1;
        let pad = pad && matches!(k.kind, TileKind::Tile { .. });
        // An exact tile moves out of the renderer's cache into the view, no copy (`give_back`
        // returns it); a placeholder stays cached for the exact one to replace, and is copied.
        let (t, moved) = if t.provisional() || pad {
            (t, None)
        } else {
            drop(t);
            let Some(mut own) = renderer.take(k) else { continue };
            let data = std::mem::take(&mut own.bitmap.data);
            (Arc::new(own), Some(data))
        };
        let lent = moved.is_some().then(|| t.clone());
        let solid = solid_color(t.solid);
        if t.solid.is_some() {
            tiles.insert(*k, Shown { px: None, solid, provisional: t.provisional(), x: t.x, y: t.y, w: t.bitmap.width, h: t.bitmap.height, lent });
            changed = true;
            continue;
        }
        let px = Pixels::new();
        if pad {
            let (w, h) = (t.bitmap.width as usize, t.bitmap.height as usize);
            let mut buf = vec![255u8; TILE as usize * TILE as usize * 4];
            for y in 0..h {
                buf[y * TILE as usize * 4..y * TILE as usize * 4 + w * 4].copy_from_slice(&t.bitmap.data[y * w * 4..(y + 1) * w * 4]);
            }
            px.set(TILE, TILE, buf);
            tiles.insert(*k, Shown { px: Some(px), solid, provisional: t.provisional(), x: t.x, y: t.y, w: TILE, h: TILE, lent: None });
            continue;
        }
        px.set(t.bitmap.width, t.bitmap.height, moved.unwrap_or_else(|| t.bitmap.data.clone()));
        if trace {
            eprintln!("trace: {:>7.1} ms show {:?} at {},{} {}x{} ({:.1} ms){}", crate::app::process_ms(), k, t.x, t.y, t.bitmap.width, t.bitmap.height, t.ms, if t.provisional() { " provisional" } else { "" });
        }
        tiles.insert(*k, Shown { px: Some(px), solid, provisional: t.provisional(), x: t.x, y: t.y, w: t.bitmap.width, h: t.bitmap.height, lent });
        changed = true;
    }
    changed
}

/// Lets go of every shown tile (a relayout, another tab or pane), giving back what can be.
pub fn let_go(s: &mut App) {
    s.handoff = None;
    for (k, sh) in std::mem::take(&mut s.tiles) {
        give_back(s, k, sh);
    }
}

/// A tile the view let go of: the pixels `show_landed` took go back to the renderer's cache, no
/// copy, so scrolling back (or to its tab) shows them without a render. Not a placeholder, a
/// closed document's, a zoom no view of its document is at (the renderer let go of those:
/// `forget_other_scales`), nor a page the GPU draws now.
fn give_back(s: &App, k: TileKey, sh: Shown) {
    let Some(lent) = sh.lent.filter(|_| !sh.provisional) else { return };
    let mut views = s.tabs.iter().filter(|t| t.doc.as_ref().is_some_and(|d| d.id() == k.doc)).flat_map(|t| std::iter::once(&t.view).chain(t.second.as_ref())).peekable();
    if views.peek().is_none() {
        return;
    }
    if let TileKind::Tile { .. } = k.kind
        && (!views.any(|v| TileKey::quantize(v.layout.zoom * s.scale) == k.scale_q) || s.gpu.as_ref().is_some_and(|g| g.draws(k.doc, k.page as usize)))
    {
        return;
    }
    // Empty when Rune still reads the buffer this moment: the tile renders again if it's wanted.
    let data = sh.px.map_or_else(Vec::new, |px| px.replace(0, 0, Vec::new()));
    s.renderer.put(k, &lent, data);
}

/// The document's layer state changed (a link's or outline entry's `SetOCGState`, a script,
/// or the layers panel): the layers' links, search hits and everyone's read-ahead text are the
/// old state's, and the view asks for pictures of the new one. What's on screen stays until
/// those land: GPU scenes record anew while the old ones draw, and a page's old preview and
/// tiles stay under the new ones (DESIGN.md: never a flash of placeholders).
pub fn layers_changed(s: &mut App, doc: u64) {
    // The Layers panel shows the new state on the next frame.
    crate::layers::changed(s, doc);
    let active = s.active;
    let mut restart = None;
    for (i, tab) in s.tabs.iter_mut().enumerate() {
        if tab.doc.as_ref().is_none_or(|d| d.id() != doc) {
            continue;
        }
        // A page's links were read with the old state.
        tab.view.nav.clear_links();
        if let Some(v) = &mut tab.second {
            v.nav.clear_links();
        }
        // Hits were found in text read with the old state: the active tab's search runs again
        // from where the reader is, and another tab's when it comes forward (`App::activate`).
        if !tab.search.query.trim().is_empty() {
            tab.search.resolved.clear();
            tab.search.asked.clear();
            tab.search.current = None;
            tab.search.stale = true;
            if i == active {
                restart = Some(tab.search.query.clone());
            }
        }
    }
    // A page's text is read again for the state now, the next time it's wanted.
    s.prefetched.retain(|(d, _)| *d != doc);
    if let Some(q) = restart {
        s.start_search(q);
    }
    if let Some(g) = &s.gpu {
        g.invalidate_doc_layers(doc);
    }
    sync(s);
    s.mark_dirty();
}

/// Bring requests and shown pixels in line with the active tab's camera (and, split, the
/// other pane's). Returns true when what the view shows changed.
pub fn sync(s: &mut App) -> bool {
    crate::launch::mark("app.sync.first");
    let (vw, vh) = (s.viewport[0], s.viewport[1]);
    let scale = s.scale;
    // Sidebar thumbnails, after the view's own work.
    let mut thumbs = Vec::new();
    if let Some(doc) = s.tab().and_then(|t| t.doc.clone()) {
        crate::edit::pages::jobs(s, &doc, &mut thumbs);
    }
    let other = other(s, scale);
    let blocks = s.snapshot_blocks();
    let Some(tab) = s.tabs.get_mut(s.active) else { return false };
    let Some(doc) = tab.doc.clone() else { return false };
    if vw <= 0.0 || tab.view.layout.is_empty() {
        return false;
    }
    let id = doc.id();
    let generation = doc.layer_generation();
    let rs = tab.view.layout.zoom * scale;
    // Stepping through search hits (holding cmd-G): the next hit pages the way the jumps go, and
    // the pages beside them a jump can show, so each jump finds its page ready.
    let near = tab.view.layout.range(tab.view.scroll[1] - vh, tab.view.scroll[1] + vh * 2.0);
    let hits = tab.search.ahead(3);
    for &h in &hits {
        // Their hit rectangles on the search worker, so a jump doesn't resolve them here.
        tab.search.want(h);
    }
    let mut prefetch: Vec<usize> = Vec::new();
    for i in hits.iter().copied().chain(hits.iter().flat_map(|&h| [h.wrapping_sub(1), h + 1])) {
        if i < tab.view.layout.len() && !near.contains(&i) && !prefetch.contains(&i) {
            prefetch.push(i);
        }
    }
    // Where a jump most often goes, so its page's preview is ready when it does: the first and
    // last pages (Home, End), Back and Forward, and the link under the pointer. Last in the queue.
    let n_pages = tab.view.layout.len();
    let mut likely: Vec<usize> = vec![0, n_pages - 1];
    for spot in tab.view.nav.history.ends() {
        likely.extend([spot.page, spot.page + 1]);
    }
    if let Some(reader_core::LinkTarget::Page { page, .. }) = tab.view.nav.over_link {
        likely.extend([page, page + 1]);
    }
    let mut seen = HashSet::new();
    likely.retain(|&i| i < n_pages && !near.contains(&i) && !prefetch.contains(&i) && seen.insert(i));
    let grid = tab.view.layout.arrange.grid();
    let Plan { mut jobs, show, tiles, vis } = match &s.gpu {
        // The grid draws small bitmaps, not a scene per page.
        Some(g) if !grid => {
            // Scenes for what's on screen, then the pages next to it, then the hit pages ahead. A
            // window's first view is drawn by its CPU tiles alone: recording a map's scene beside
            // them made both them and the window later (src/gpu.rs).
            let l = &tab.view.layout;
            let on = l.range(tab.view.scroll[1], tab.view.scroll[1] + vh);
            if s.headless || s.sharp.is_some() || g.on_gpu() {
                g.want(&doc, on.clone().chain(near.clone().filter(|i| !on.contains(i))).chain(prefetch.iter().copied()), rs);
                if let Some(o) = &other {
                    g.want_more(&o.doc, o.scenes.iter().copied(), o.rs);
                }
            }
            if blocks {
                // A snapshot plans once: know which pages the GPU can't draw (no display list)
                // before planning, so they get CPU tiles.
                g.wait_idle(std::time::Duration::from_secs(20));
                g.take_landed();
            }
            plan_with(&doc, l, tab.view.scroll, [vw, vh], scale, &|i| g.draws(id, i))
        }
        _ => plan(&doc, &tab.view.layout, tab.view.scroll, [vw, vh], scale),
    };
    // The grid's previews are small and many: the renderer keeps what it plans (the pages on
    // screen and a screen either side) twice over, not 256 MB of pages flung past.
    let budget = if grid {
        let bytes = |k: &TileKey| {
            let (sz, f) = (tab.view.layout.sizes[k.page as usize], k.scale());
            (sz.w * f).ceil() as usize * (sz.h * f).ceil() as usize * 4
        };
        (show.iter().map(bytes).sum::<usize>() * 2).max(16 << 20)
    } else {
        crate::app::RENDER_BUDGET
    };
    if budget.abs_diff(s.render_budget) > budget / 8 {
        s.renderer.set_budget(budget);
        s.render_budget = budget;
    }
    // Previews of the hit pages ahead right after the on-screen ones (`plan` puts those first).
    let n = vis.len().min(jobs.len());
    jobs.splice(n..n, prefetch.iter().map(|&i| TileJob { doc: doc.clone(), key: preview_key(&tab.view.layout, id, i, doc.layer_generation()) }));
    // The other pane's on-screen previews after these, the rest of its work after the view's.
    if let Some(o) = &other {
        let m = o.plan.vis.len().min(o.plan.jobs.len());
        jobs.splice(n..n, o.plan.jobs[..m].iter().cloned());
        jobs.extend(o.plan.jobs[m..].iter().cloned());
    }
    jobs.extend(likely.iter().map(|&i| TileJob { doc: doc.clone(), key: preview_key(&tab.view.layout, id, i, doc.layer_generation()) }));
    jobs.extend(thumbs);
    // What the view holds, taken from the renderer's cache, isn't rendered again.
    jobs.retain(|j| !s.tiles.get(&j.key).is_some_and(|sh| sh.lent.is_some()));
    s.renderer.want(jobs);
    if blocks {
        // A snapshot shows finished pages: wait for this view's work.
        s.renderer.wait_idle(std::time::Duration::from_secs(20));
    }

    // Pixels for what has landed and is on screen now: tiles inside the view, and a page's
    // preview only while some of its on-screen tiles are missing. Bitmaps already made for the
    // margin are kept; new ones wait until they scroll in (a scroll that reaches them syncs in
    // the same frame). Each made bitmap is copied and uploaded, so the first frame stays light.
    let view = Rect::from_xywh(tab.view.scroll[0], tab.view.scroll[1], vw, vh);
    let on_screen = |k: &TileKey| -> bool {
        let r = tab.view.layout.page_rect(k.page as usize);
        match k.kind {
            TileKind::Tile { col, row } => {
                let px = TILE as f32 / scale;
                let x0 = r.x0 + col as f32 * px;
                let y0 = r.y0 + row as f32 * px;
                Rect::new(x0, y0, x0 + px, y0 + px).intersects(&view)
            }
            TileKind::Preview => r.intersects(&view),
        }
    };
    let mut missing_tiles: HashSet<u32> = tiles.iter().filter(|k| on_screen(k) && s.renderer.get(k).is_none() && !s.tiles.contains_key(k)).map(|k| k.page).collect();
    // Pages without CPU tiles that would otherwise show white: moving to a new layout (one
    // fading in shows no GPU scene until it's opaque), or drawn by the GPU without a scene yet.
    // Their previews show, as the CPU path's do, until the sharp content is there.
    missing_tiles.extend(vis.clone().filter(|&i| tab.view.flip(i).is_some() || s.gpu.as_ref().is_some_and(|g| g.draws(id, i) && !g.has(id, i))).map(|i| i as u32));
    // A fast scroll through the grid brings hundreds of small previews on screen a second: at
    // most this many become pixels a frame, the rest the next (`landed` asks again). The
    // window's first frame takes none: it's up in a few ms, where the first page's tiles take
    // ~35 ms more to upload on an integrated GPU; they show the frame after.
    let first = rune::is_headless() || crate::launch::first_frame();
    let (mut budget, mut more) = (if !first { 0 } else if grid { 12 } else { usize::MAX }, false);
    // A page still showing another zoom's tiles keeps them until its new ones have all landed
    // exact, up to 150 ms (DESIGN.md: keep the current view while the next gets ready), then they
    // go up together. One by one, some first as provisional resamples over the sharp old ones,
    // they re-sharpened the page patch by patch for ~70 ms: the flicker toggling the sidebar
    // (the page's scale changes with the room it has) or zooming.
    let q = TileKey::quantize(rs);
    let since = match s.zoom_since {
        Some((d, z, at)) if d == id && z == q => at,
        _ => {
            let now = Instant::now();
            s.zoom_since = Some((id, q, now));
            now
        }
    };
    let held: HashSet<u32> = if grid || since.elapsed() >= Duration::from_millis(150) {
        HashSet::new()
    } else {
        vis.clone()
            .map(|i| i as u32)
            .filter(|&p| {
                let old = s.tiles.keys().any(|k| k.doc == id && k.page == p && matches!(k.kind, TileKind::Tile { .. }) && k.scale_q != q);
                old && !tiles.iter().filter(|k| k.page == p && on_screen(k)).all(|k| s.tiles.contains_key(k) || s.renderer.get(k).is_some_and(|t| !t.provisional()))
            })
            .collect()
    };
    let wanted = |k: &TileKey| {
        on_screen(k)
            && match k.kind {
                TileKind::Preview => grid || missing_tiles.contains(&k.page),
                TileKind::Tile { .. } => !held.contains(&k.page),
            }
    };
    let mut changed = show_landed(&mut s.tiles, &s.renderer, &show, &wanted, &mut budget, &mut more, s.trace);
    // The other pane's, the same way, and what it keeps (as below).
    let mut keep_other: HashSet<TileKey> = HashSet::new();
    if let Some(o) = &other {
        let on = |k: &TileKey| k.doc == o.id && o.rects.get(&(k.page as usize)).is_some_and(|r| meets(k, *r, &o.view, scale));
        let missing: HashSet<u32> = o.plan.tiles.iter().filter(|k| on(k) && s.renderer.get(k).is_none() && !s.tiles.contains_key(k)).map(|k| k.page).collect();
        let wanted = |k: &TileKey| {
            on(k)
                && match k.kind {
                    TileKind::Preview => o.grid || missing.contains(&k.page),
                    TileKind::Tile { .. } => true,
                }
        };
        changed |= show_landed(&mut s.tiles, &s.renderer, &o.plan.show, &wanted, &mut budget, &mut more, s.trace);
        let q = TileKey::quantize(o.rs);
        let previewed: HashSet<u32> = o.previews.iter().filter(|k| s.tiles.contains_key(k)).map(|k| k.page).collect();
        let incomplete: HashSet<u32> = o.plan.tiles.iter().filter(|k| !s.tiles.contains_key(k)).map(|k| k.page).collect();
        let vis = &o.plan.vis;
        keep_other = s
            .tiles
            .keys()
            .filter(|k| {
                o.plan.show.contains(k)
                    || (k.doc == o.id && k.kind == TileKind::Preview && o.moving.contains(&(k.page as usize)) && !previewed.contains(&k.page))
                    || (k.doc == o.id && matches!(k.kind, TileKind::Tile { .. }) && k.scale_q != q && vis.contains(&(k.page as usize)) && incomplete.contains(&k.page))
            })
            .copied()
            .collect();
    }
    if more {
        s.landed.store(true, std::sync::atomic::Ordering::Release);
        if let Some(w) = &s.waker {
            w();
        }
    }
    // Only on-screen tiles are uploaded, so only they can cover the first page, or make the view
    // sharp (those just past its edge wait until they scroll in).
    let tiles_up = |page: usize| {
        let mut visible = tiles.iter().filter(|k| k.page as usize == page && on_screen(k)).peekable();
        visible.peek().is_some() && visible.all(|k| s.tiles.contains_key(k))
    };
    let sharp_now = tiles.iter().any(&on_screen) && tiles.iter().filter(|k| on_screen(k)).all(|k| s.tiles.contains_key(k));
    // Old-zoom tiles stay under the new ones until a page's new tiles have all landed.
    let current_q = TileKey::quantize(rs);
    // Sharp at a new zoom: the renderer lets go of the other zooms' tiles (2-2.5x the GPU
    // path's memory after zooming a text page, until the 256 MB budget pushed them out). The
    // other pane's zoom of the same document stays.
    if sharp_now && s.sharp_scale != Some((id, current_q)) {
        s.sharp_scale = Some((id, current_q));
        let other_q = other.as_ref().filter(|o| o.id == id).map(|o| TileKey::quantize(o.rs));
        s.renderer.forget_other_scales(id, &[Some(current_q), other_q].into_iter().flatten().collect::<Vec<_>>());
    }
    let incomplete: HashSet<u32> =
        tiles.iter().filter(|k| !s.tiles.contains_key(k)).map(|k| k.page).collect();
    // A page whose preview for this layout hasn't landed keeps the one it had (stretched), so
    // changing layouts doesn't flash white.
    let previewed: HashSet<u32> = vis.clone().filter(|&i| s.tiles.contains_key(&preview_key(&tab.view.layout, id, i, doc.layer_generation()))).map(|i| i as u32).collect();
    // The view draws outgoing pages on their old previews until they slide offscreen.
    // Retain those pixels without asking for any renders outside the destination.
    let moving = tab.view.with_flips(vis.clone());
    // A grid or GPU page has no sharp CPU tiles. An empty iterator must not
    // count as coverage: wait for its preview or scene.
    let covered = |i: usize| previewed.contains(&(i as u32)) || (!grid && (tiles_up(i) || s.gpu.as_ref().is_some_and(|g| g.has(id, i))));
    let first_paint = tab.first_paint.is_none() && !vis.is_empty() && covered(vis.start);
    if s.handoff.is_some() && vis.clone().all(|i| covered(i) || s.renderer.failed(&preview_key(&tab.view.layout, id, i, generation))) {
        s.handoff = None;
        changed = true;
    }
    let gone: Vec<(TileKey, Shown)> = s
        .tiles
        .extract_if(|k, _| {
            !(show.contains(k)
                || keep_other.contains(k)
                || s.handoff.as_ref().is_some_and(|h| h.doc == k.doc && h.pages.contains(&(k.page as usize)))
                || (k.doc == id && k.kind == TileKind::Preview && moving.contains(&(k.page as usize)) && !previewed.contains(&k.page))
                || (k.doc == id
                    && matches!(k.kind, TileKind::Tile { .. })
                    && k.scale_q != current_q
                    && vis.contains(&(k.page as usize))
                    && incomplete.contains(&k.page))
                // The layers changed: the old generation's tiles stay under the new ones, page
                // by page, until every tile that page needs now has landed (never a flash of
                // placeholders while a layer toggles).
                || (k.doc == id
                    && matches!(k.kind, TileKind::Tile { .. })
                    && k.layers != generation
                    && vis.contains(&(k.page as usize))
                    && incomplete.contains(&k.page)))
        })
        .collect();
    changed |= !gone.is_empty();
    for (k, sh) in gone {
        give_back(s, k, sh);
    }

    // Text for what's on screen, so a click selects at once; OCR for scans. Both wait for the
    // first page to be on screen, and are for reading: not for the grid's hundreds of pages.
    if crate::launch::page_shown() && !grid {
        for i in vis.clone() {
            if s.prefetched.insert((id, i)) {
                let _ = s.prefetch.send((doc.clone(), i));
            }
        }
        crate::ocr::visible(s, &doc, vis.clone());
    }
    let Some(tab) = s.tabs.get_mut(s.active) else { return changed };
    // Search hit rectangles for what's on screen.
    for i in vis.clone() {
        tab.search.want(i);
    }
    if first_paint && s.handoff.is_none() {
        crate::launch::page_committed();
        let ms = tab.opened_at.elapsed().as_secs_f32() * 1000.0;
        tab.first_paint = Some(ms);
        // Reading the first page may have needed repairs opening didn't.
        crate::repair::check(tab);
        if s.trace {
            eprintln!("trace: first page visible {ms:.1} ms after open ({}), process age {:.1} ms", tab.title, crate::app::process_ms());
        }
        crate::frames::mark("first page");
    }
    // Every on-screen tile at this scale shown, after an open or a zoom.
    let want = (id, current_q);
    if s.sharp_since.is_none_or(|(k, _)| k != want) {
        s.sharp_since = Some((want, rune::time::now()));
        if s.trace {
            eprintln!("trace: {:>7.1} ms scale changed to {:.0}%", crate::app::process_ms(), tab.view.layout.zoom * 100.0);
        }
    }
    if s.sharp != Some(want) && sharp_now {
        s.sharp = Some(want);
        if s.trace {
            let ms = s.sharp_since.map_or(0.0, |(_, t)| t.elapsed().as_secs_f64() * 1000.0);
            eprintln!("trace: {:>7.1} ms view sharp at {:.0}%, {} tiles, {ms:.1} ms after the scale changed", crate::app::process_ms(), tab.view.layout.zoom * 100.0, tiles.len());
        }
        crate::frames::mark("view sharp");
    }

    // A search jump's page: when it first shows (a preview or better) and when it's sharp.
    if let Some((p, at, shown)) = s.jump {
        let mine: Vec<&TileKey> = tiles.iter().filter(|k| k.page as usize == p).collect();
        let on_gpu = s.gpu.as_ref().is_some_and(|g| g.draws(id, p));
        let sharp = if on_gpu { s.gpu.as_ref().is_some_and(|g| g.has(id, p)) } else { !mine.is_empty() && mine.iter().all(|k| s.tiles.contains_key(k)) };
        let visible = sharp || s.tiles.contains_key(&preview_key(&tab.view.layout, id, p, doc.layer_generation())) || mine.iter().any(|k| s.tiles.contains_key(k));
        let ms = at.elapsed().as_secs_f64() * 1000.0;
        if visible && !shown {
            s.jump = Some((p, at, true));
            if s.trace {
                eprintln!("trace: {:>7.1} ms hit page {} shown {ms:.1} ms after the jump", crate::app::process_ms(), p + 1);
            }
        }
        if sharp {
            s.jump = None;
            if s.trace {
                eprintln!("trace: {:>7.1} ms hit page {} sharp {ms:.1} ms after the jump", crate::app::process_ms(), p + 1);
            }
        }
    }

    // Progress through long documents, every hundred pages.
    static AT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(usize::MAX);
    if s.trace && AT.swap(vis.start / 100, std::sync::atomic::Ordering::Relaxed) != vis.start / 100 {
        eprintln!("trace: {:>7.1} ms at page {}", crate::app::process_ms(), vis.start + 1);
    }

    let key = vis_key(&tab.view, [vw, vh], scale);
    let mut page_changed = false;
    if tab.view.pinch == 1.0 && key != tab.view.vis || tab.view.origin_y != tab.view.layout.tops[vis.start.min(tab.view.layout.len() - 1)] {
        page_changed = key.current != tab.view.vis.current;
        tab.view.vis = key;
        tab.view.origin_y = tab.view.layout.tops[vis.start.min(tab.view.layout.len() - 1)];
        tab.view.apply_scroll([vw, vh], scale);
        changed = true;
    }
    if page_changed {
        s.goto_open = false;
    }
    changed |= crate::edit::pages::sync(s, &doc);
    if let Some(o) = other {
        changed |= settle_other(s, &o, scale);
    }
    changed
}

/// The longest a jump waits for the previews of pages it brings on screen with nothing to show.
const JUMP_WAIT: std::time::Duration = std::time::Duration::from_millis(50);

/// After a jump (End, Go to Page, a link, Back, a search hit...): `sync`, then, while a page now
/// on screen has nothing to show (no tiles, no preview, no GPU scene), wait here for its preview,
/// asked for first, up to `JUMP_WAIT`. The old view stays on screen meanwhile, so the jump lands
/// with every page drawn instead of white ones for a few frames.
pub fn jumped(s: &mut App) {
    sync(s);
    // Without threads nothing draws while this waits.
    if s.headless || cfg!(not(feature = "threads")) {
        return;
    }
    let t = rune::time::now();
    let mut bare = bare_previews(s);
    if bare.is_empty() {
        return;
    }
    // Until each has its preview (or a GPU scene, or tiles: `bare_previews` drops it).
    while !bare.iter().all(|k| s.renderer.has(k)) && t.elapsed() < JUMP_WAIT {
        std::thread::sleep(std::time::Duration::from_millis(1));
        bare = bare_previews(s);
    }
    if s.trace {
        eprintln!("trace: {:>7.1} ms jump waited {:.1} ms for {} page(s)", crate::app::process_ms(), t.elapsed().as_secs_f64() * 1e3, bare.len());
    }
    sync(s);
}

/// The previews of the active view's pages on screen that show nothing at all.
fn bare_previews(s: &App) -> Vec<TileKey> {
    let Some(tab) = s.tab() else { return Vec::new() };
    let Some(doc) = tab.doc.as_ref() else { return Vec::new() };
    let id = doc.id();
    let l = &tab.view.layout;
    let vis = l.range(tab.view.scroll[1], tab.view.scroll[1] + s.viewport[1]);
    vis.filter(|&i| {
        !s.gpu.as_ref().is_some_and(|g| g.has(id, i)) && !s.tiles.keys().any(|k| k.doc == id && k.page as usize == i)
    })
    .map(|i| preview_key(l, id, i, doc.layer_generation()))
    .collect()
}

/// The other pane after its pages are fed: their text read ahead, and its view rebuilt when
/// the pages in it changed.
fn settle_other(s: &mut App, o: &Other, scale: f32) -> bool {
    if crate::launch::page_shown() && !o.grid {
        for i in o.plan.vis.clone() {
            if s.prefetched.insert((o.id, i)) {
                let _ = s.prefetch.send((o.doc.clone(), i));
            }
        }
    }
    let Some(v) = crate::split::other_view_mut(s) else { return false };
    let (vp, n) = (v.viewport, v.layout.len());
    let key = vis_key(v, vp, scale);
    let top = v.layout.tops[o.plan.vis.start.min(n - 1)];
    if v.pinch == 1.0 && key != v.vis || v.origin_y != top {
        v.vis = key;
        v.origin_y = top;
        v.apply_scroll(vp, scale);
        return true;
    }
    false
}

/// A page's preview: about 640 pixels long whatever the zoom, or in the grid one at the grid's
/// own scale (a thumbnail, so hundreds of pages on screen stay small).
pub fn preview_key(l: &Layout, id: u64, i: usize, layers: u64) -> TileKey {
    let sz = l.sizes[i];
    let s = if l.arrange.grid() { l.zoom * l.scale } else { preview_scale(sz.w, sz.h) };
    TileKey::preview(id, i, s).with_layers(layers)
}

/// What, if it changes while scrolling, needs the view rebuilt: the visible pages, the
/// current page, and which half-tile cell the view's corner is in.
pub fn vis_key(v: &View, viewport: [f32; 2], scale: f32) -> VisKey {
    let l = &v.layout;
    let vis = l.range(v.scroll[1], v.scroll[1] + viewport[1]);
    let cell = TILE as f32 / scale * 0.5;
    VisKey {
        first: vis.start,
        last: vis.end,
        current: v.current_page(viewport),
        // The grid has no tiles: only its rows rebuild the view.
        cell: if l.arrange.grid() { (0, 0) } else { ((v.scroll[0] / cell).floor() as i32, (v.scroll[1] / cell).floor() as i32) },
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tinted_page_pdf() -> Vec<u8> {
        // One 600x600 pt page filled with warm cream (244, 242, 230) and a black square in the
        // top-left corner, so at scale 2.0 (1200x1200 px) tile (0, 0) holds pixels while tile
        // (1, 1) is solid cream.
        let stream = b"0.95686 0.94902 0.90196 rg 0 0 600 600 re f 0 0 0 rg 10 550 40 40 re f";
        let mut pdf = b"%PDF-1.4\n".to_vec();
        let mut offsets = vec![0usize];
        let mut push_obj = |body: &[u8]| {
            offsets.push(pdf.len());
            pdf.extend_from_slice(body);
        };
        push_obj(b"1 0 obj << /Type /Catalog /Pages 2 0 R >> endobj\n");
        push_obj(b"2 0 obj << /Type /Pages /Kids [3 0 R] /Count 1 >> endobj\n");
        push_obj(b"3 0 obj << /Type /Page /Parent 2 0 R /MediaBox [0 0 600 600] /Contents 4 0 R >> endobj\n");
        let obj4 = format!("4 0 obj << /Length {} >> stream\n", stream.len());
        let mut o4 = obj4.into_bytes();
        o4.extend_from_slice(stream);
        o4.extend_from_slice(b"\nendstream endobj\n");
        push_obj(&o4);
        let xref = pdf.len();
        pdf.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", offsets.len()).as_bytes());
        for off in &offsets[1..] {
            pdf.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        pdf.extend_from_slice(format!("trailer << /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", offsets.len()).as_bytes());
        pdf
    }

    /// Solid-colour tiles on a tinted page must encode back to the same sRGB bytes as adjacent
    /// bitmap tiles instead of double-applying sRGB gamma and showing up as pale rectangles.
    #[test]
    fn solid_tiles_match_adjacent_pixel_tiles_in_srgb() {
        let doc = Document::from_bytes(tinted_page_pdf(), None).expect("open tinted pdf");
        let renderer = PageRenderer::new(1, 16 << 20);
        let scale = 2.0;
        let pixel_key = TileKey::tile(doc.id(), 0, scale, 0, 0);
        let solid_key = TileKey::tile(doc.id(), 0, scale, 1, 1);
        renderer.want(vec![
            TileJob { doc: doc.clone(), key: pixel_key },
            TileJob { doc: doc.clone(), key: solid_key },
        ]);
        assert!(renderer.wait_idle(Duration::from_secs(5)));

        let mut shown = HashMap::new();
        let show: HashSet<TileKey> = [pixel_key, solid_key].into_iter().collect();
        let mut budget = usize::MAX;
        let mut more = false;
        assert!(show_landed(&mut shown, &renderer, &show, &|_| true, &mut budget, &mut more, false));

        let px_tile = shown.remove(&pixel_key).expect("pixel tile");
        let px = px_tile.px.expect("corner tile with ink is a bitmap");
        let data = px.replace(0, 0, Vec::new());
        // Bottom-right pixel of tile (0, 0) is untouched background cream.
        let bg = &data[data.len() - 4..];

        let solid_tile = shown.remove(&solid_key).expect("solid tile");
        assert!(solid_tile.px.is_none(), "uniform cream tile should use solid fill");
        let encoded = [
            (rune::color::srgb_encode(solid_tile.solid.r) * 255.0).round() as u8,
            (rune::color::srgb_encode(solid_tile.solid.g) * 255.0).round() as u8,
            (rune::color::srgb_encode(solid_tile.solid.b) * 255.0).round() as u8,
            (solid_tile.solid.a * 255.0).round() as u8,
        ];
        assert_eq!(encoded, bg, "solid tile colour must match adjacent bitmap tile's sRGB paper");
    }
}
