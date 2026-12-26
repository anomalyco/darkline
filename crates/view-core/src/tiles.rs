use crate::layout::Layout;
use reader_core::{Document, PageTheme, Rect, TILE, TileJob, TileKind, TileKey};
use std::collections::HashSet;
use std::ops::Range;

/// Preview scale for a page: about 640 pixels on its long side, whatever the zoom, so one
/// preview serves every zoom and a long scroll stays cheap.
pub fn preview_scale(w: f32, h: f32) -> f32 {
    (640.0 / w.max(h).max(1.0)).clamp(0.2, 1.5)
}

/// The tile column and row ranges of `page_rect` that intersect `view` at render scale `rs`.
fn tile_bounds(page_rect: Rect, view: Rect, zoom: f32, rs: f32) -> Option<(u32, u32, u32, u32)> {
    let r = page_rect.intersect(&view);
    if r.is_empty() {
        return None;
    }
    let k = rs / zoom; // pixels per view point
    let fw = (page_rect.width() * k).ceil();
    let fh = (page_rect.height() * k).ceil();
    let t = TILE as f32;
    let c0 = (((r.x0 - page_rect.x0) * k) / t).floor().max(0.0) as u32;
    let c1 = (((r.x1 - page_rect.x0) * k).min(fw) / t).ceil() as u32;
    let r0 = (((r.y0 - page_rect.y0) * k) / t).floor().max(0.0) as u32;
    let r1 = (((r.y1 - page_rect.y0) * k).min(fh) / t).ceil() as u32;
    Some((c0, c1, r0, r1))
}

/// The tiles of `page_rect` (view points) that intersect `view` at render scale `rs`.
fn tiles_in(doc: (u64, u64, PageTheme), page: usize, page_rect: Rect, view: Rect, zoom: f32, rs: f32, out: &mut Vec<TileKey>) {
    let (doc, layers, theme) = doc;
    let Some((c0, c1, r0, r1)) = tile_bounds(page_rect, view, zoom, rs) else { return };
    if c0 >= c1 || r0 >= r1 {
        return;
    }
    out.reserve((r1 - r0) as usize * (c1 - c0) as usize);
    for row in r0..r1 {
        for col in c0..c1 {
            out.push(TileKey::tile(doc, page, rs, col, row).with_layers(layers).with_theme(theme));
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
    plan_themed(doc, l, scroll, viewport, scale, PageTheme::Original, gpu)
}

/// Plan previews, visible tiles and read-ahead in the same page colours.
pub fn plan_themed(doc: &Document, l: &Layout, scroll: [f32; 2], viewport: [f32; 2], scale: f32, theme: PageTheme, gpu: &dyn Fn(usize) -> bool) -> Plan {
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

    // Sharp tiles on screen, from the middle out. The grid has none: its previews are
    // made at its own small scale, sharp as they are. Enumerated first so jobs and show can be
    // sized once.
    let grid = l.arrange.grid();
    let mut tiles = Vec::new();
    for i in vis.clone().filter(|i| !grid && !gpu(*i)) {
        tiles_in((id, layers, theme), i, l.page_rect(i), shown_view, zoom, rs, &mut tiles);
    }
    let centre = view.center();
    let px = TILE as f32 * scale.recip();
    let tile_centre = |k: &TileKey| {
        let (TileKind::Tile { col, row }, r) = (k.kind, l.page_rect(k.page as usize)) else { return 0.0 };
        let (x, y) = (r.x0 + (col as f32 + 0.5) * px, r.y0 + (row as f32 + 0.5) * px);
        (x - centre.x).powi(2) + (y - centre.y).powi(2)
    };
    tiles.sort_by(|a, b| tile_centre(a).total_cmp(&tile_centre(b)));
    let cap = vis.len() + tiles.len() + near.len();
    let mut jobs: Vec<TileJob> = Vec::with_capacity(cap);
    let mut show: HashSet<TileKey> = HashSet::with_capacity(cap);
    let job = |k: TileKey| TileJob { doc: doc.clone(), key: k };
    let preview = |i: usize| preview_key(l, id, i, layers).with_theme(theme);
    // 1. Previews of what's on screen: fast, and the fallback everything else draws over.
    for i in vis.clone() {
        let k = preview(i);
        jobs.push(job(k));
        show.insert(k);
    }
    // 2. Sharp tiles on screen, from the middle out.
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
    let ahead_view = Rect::new(view.x0, view.y0 - vh * 0.5, view.x1, view.y1 + vh * 0.5);
    for i in l.range(ahead_view.y0, ahead_view.y1).filter(|i| !grid && !gpu(*i)) {
        let Some((c0, c1, r0, r1)) = tile_bounds(l.page_rect(i), ahead_view, zoom, rs) else { continue };
        for row in r0..r1 {
            for col in c0..c1 {
                let k = TileKey::tile(id, i, rs, col, row).with_layers(layers).with_theme(theme);
                if !show.contains(&k) {
                    jobs.push(job(k));
                }
            }
        }
    }
    Plan { jobs, show, tiles, vis }
}

/// A page's preview: about 640 pixels long whatever the zoom, or in the grid one at the grid's
/// own scale (a thumbnail, so hundreds of pages on screen stay small).
pub fn preview_key(l: &Layout, id: u64, i: usize, layers: u64) -> TileKey {
    let sz = l.sizes.get(i).copied().unwrap_or_default();
    let s = if l.arrange.grid() { l.zoom * l.scale } else { preview_scale(sz.w, sz.h) };
    TileKey::preview(id, i, s).with_layers(layers)
}


/// Whether tile or preview `k` of the page at `r` meets `view` (content points).
pub fn meets(k: &TileKey, r: Rect, view: &Rect, scale: f32) -> bool {
    match k.kind {
        TileKind::Tile { col, row } => {
            let px = TILE as f32 / scale.max(0.1);
            let x0 = r.x0 + col as f32 * px;
            let y0 = r.y0 + row as f32 * px;
            Rect::new(x0, y0, x0 + px, y0 + px).intersects(view)
        }
        TileKind::Preview => r.intersects(view),
    }
}

/// Decodes a solid tile's sRGB RGBA8 bytes (`Tile::solid`) into Rune's linear sRGB `Color`,
/// matching the sRGB-to-linear decode Rune performs when sampling adjacent `Pixels` tiles.
pub fn solid_color(solid: Option<[u8; 4]>) -> rune::Color {
    solid.map_or(rune::Color::WHITE, |[r, g, b, a]| rune::Color {
        r: rune::color::srgb_decode(r as f32 / 255.0),
        g: rune::color::srgb_decode(g as f32 / 255.0),
        b: rune::color::srgb_decode(b as f32 / 255.0),
        a: a as f32 / 255.0,
    })
}
