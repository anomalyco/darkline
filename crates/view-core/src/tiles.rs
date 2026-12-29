use crate::layout::{Layout, Rotation};
use reader_core::{Document, PageTheme, Point, Rect, Size, TILE, TileJob, TileKind, TileKey};
use std::collections::HashSet;
use std::ops::Range;

/// Preview scale for a page: about 640 pixels on its long side, whatever the zoom, so one
/// preview serves every zoom and a long scroll stays cheap.
pub fn preview_scale(w: f32, h: f32) -> f32 {
    (640.0 / w.max(h).max(1.0)).clamp(0.2, 1.5)
}

/// The tile column and row ranges of `page_rect` that intersect `view` at render scale `rs`.
/// Tiles are always in core page space, so the visible rect is mapped back through `rotation`.
fn tile_bounds(page_rect: Rect, view: Rect, zoom: f32, rs: f32, raw_size: Size, rotation: Rotation) -> Option<(u32, u32, u32, u32)> {
    let r = page_rect.intersect(&view);
    if r.is_empty() {
        return None;
    }
    let disp = Rect::new(
        (r.x0 - page_rect.x0) / zoom,
        (r.y0 - page_rect.y0) / zoom,
        (r.x1 - page_rect.x0) / zoom,
        (r.y1 - page_rect.y0) / zoom,
    );
    let core = rotation.rect_to_page(disp, raw_size);
    let t = TILE as f32;
    let fw = (raw_size.w * rs).ceil();
    let fh = (raw_size.h * rs).ceil();
    let c0 = (((core.x0 * rs) / t).floor().max(0.0)) as u32;
    let c1 = (((core.x1 * rs).min(fw) / t).ceil()) as u32;
    let r0 = (((core.y0 * rs) / t).floor().max(0.0)) as u32;
    let r1 = (((core.y1 * rs).min(fh) / t).ceil()) as u32;
    Some((c0, c1, r0, r1))
}

/// The tiles of `page_rect` (view points) that intersect `view` at render scale `rs`.
fn tiles_in(doc: (u64, u64, PageTheme), page: usize, l: &Layout, view: Rect, rs: f32, out: &mut Vec<TileKey>) {
    let (doc, layers, theme) = doc;
    let raw_size = l.sizes.get(page).copied().unwrap_or_default();
    let Some((c0, c1, r0, r1)) = tile_bounds(l.page_rect(page), view, l.zoom, rs, raw_size, l.rotation) else { return };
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
        tiles_in((id, layers, theme), i, l, shown_view, rs, &mut tiles);
    }
    let centre = view.center();
    let tile_centre = |k: &TileKey| {
        let TileKind::Tile { col, row } = k.kind else { return 0.0 };
        let core = Point::new(
            (col as f32 + 0.5) * TILE as f32 / rs,
            (row as f32 + 0.5) * TILE as f32 / rs,
        );
        let v = l.to_view(k.page as usize, core);
        (v.x - centre.x).powi(2) + (v.y - centre.y).powi(2)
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
        let raw_size = l.sizes.get(i).copied().unwrap_or_default();
        let Some((c0, c1, r0, r1)) = tile_bounds(l.page_rect(i), ahead_view, zoom, rs, raw_size, l.rotation) else { continue };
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

/// Whether tile or preview `k` of a page at `page_rect` meets `view` (content points) at
/// `zoom` and `rotation`.
pub fn meets_page(k: &TileKey, page_rect: Rect, raw_size: Size, zoom: f32, rotation: Rotation, view: &Rect, scale: f32) -> bool {
    if rotation.is_zero() {
        return meets(k, page_rect, view, scale);
    }
    match k.kind {
        TileKind::Preview => page_rect.intersects(view),
        TileKind::Tile { col, row } => {
            if !zoom.is_finite() || zoom <= 0.0 {
                return false;
            }
            let rs = zoom * scale.max(0.1);
            let t = TILE as f32;
            let core = Rect::new(
                col as f32 * t / rs,
                row as f32 * t / rs,
                (col as f32 + 1.0) * t / rs,
                (row as f32 + 1.0) * t / rs,
            );
            let disp = rotation.rect_to_display(core, raw_size);
            let z = zoom;
            let x = Rect::new(
                page_rect.x0 + disp.x0 * z,
                page_rect.y0 + disp.y0 * z,
                page_rect.x0 + disp.x1 * z,
                page_rect.y0 + disp.y1 * z,
            );
            x.intersects(view)
        }
    }
}

/// Whether tile or preview `k` meets `view` (content points) in `l`'s rotation.
pub fn meets_in(k: &TileKey, l: &Layout, view: &Rect, scale: f32) -> bool {
    let page = k.page as usize;
    if page >= l.len() {
        return false;
    }
    let raw_size = l.sizes.get(page).copied().unwrap_or_default();
    meets_page(k, l.page_rect(page), raw_size, l.zoom, l.rotation, view, scale)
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::layout::Arrange;
    use std::sync::Arc;

    fn single_page(raw: Size, rotation: Rotation) -> Layout {
        Layout::arranged_rotated(Arc::new(vec![raw]), 1.0, [1200.0, 1200.0], 1.0, Arrange::default(), rotation)
    }

    #[test]
    fn tile_bounds_corners_follow_core_space_at_every_rotation() {
        let raw = Size::new(612.0, 792.0);
        let cases = [
            (Rotation::Cw0, 0u32, 0u32),
            (Rotation::Cw90, 0, 1),
            (Rotation::Cw180, 1, 1),
            (Rotation::Cw270, 1, 0),
        ];
        for (rotation, col, row) in cases {
            let l = single_page(raw, rotation);
            let pr = l.page_rect(0);
            let full = tile_bounds(pr, pr, l.zoom, l.zoom, raw, rotation).unwrap();
            assert_eq!(full, (0, 2, 0, 2), "{rotation:?}");

            let view = Rect::from_xywh(pr.x0 + 10.0, pr.y0 + 10.0, 80.0, 80.0);
            let bounds = tile_bounds(pr, view, l.zoom, l.zoom, raw, rotation).unwrap();
            assert_eq!(bounds, (col, col + 1, row, row + 1), "{rotation:?}");
            let k = TileKey::tile(7, 0, l.zoom, col, row);
            assert!(meets_in(&k, &l, &view, 1.0), "{rotation:?}");
            let opposite = TileKey::tile(7, 0, l.zoom, 1 - col, 1 - row);
            assert!(!meets_in(&opposite, &l, &view, 1.0), "{rotation:?}");

            let core = l.rotation.to_page(Point::new(40.0, 40.0), raw);
            let v = l.to_view(0, core);
            assert!(view.contains(v), "{rotation:?} {v:?} in {view:?}");
        }
    }

    #[test]
    fn meets_in_matches_meets_when_unrotated() {
        let raw = Size::new(612.0, 792.0);
        let l = Layout::arranged_rotated(Arc::new(vec![raw]), 1.5, [1200.0, 1200.0], 2.0, Arrange::default(), Rotation::Cw0);
        let pr = l.page_rect(0);
        let views = [
            Rect::from_xywh(pr.x0 - 20.0, pr.y0 - 20.0, 100.0, 100.0),
            Rect::from_xywh(pr.x0 + 300.0, pr.y0 + 400.0, 200.0, 150.0),
            Rect::from_xywh(pr.x1, pr.y1, 50.0, 50.0),
            Rect::from_xywh(pr.x0 + 100.0, pr.y0 + 900.0, 80.0, 80.0),
        ];
        for col in 0..3 {
            for row in 0..3 {
                let k = TileKey::tile(3, 0, l.zoom * 2.0, col, row);
                for view in &views {
                    assert_eq!(meets_in(&k, &l, view, 2.0), meets(&k, pr, view, 2.0), "tile {col},{row} {view:?}");
                }
            }
        }
        let preview = TileKey::preview(3, 0, 0.5);
        for view in &views {
            assert_eq!(meets_in(&preview, &l, view, 2.0), meets(&preview, pr, view, 2.0));
        }
    }
}

