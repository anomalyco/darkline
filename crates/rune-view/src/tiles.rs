//! Rune `Pixels` tile upload and viewport visibility-key helpers layered on top of
//! [`reader_view_core::tiles`].

use crate::view::{View, VisKey};
use reader_core::{Document, PageRenderer, PageTheme, RenderRequest, TILE, Tile, TileJob, TileKey, TileKind};
use reader_view_core::layout::Layout;
pub use reader_view_core::tiles::{Plan, meets, meets_in, meets_page, plan, plan_with, preview_key, preview_scale, solid_color};
use rune::{Color, Pixels};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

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
    /// `px`), to give them back when the view lets go; none for a copy.
    pub lent: Option<Arc<Tile>>,
}

/// A short PDF can fit in the browser's tile budget even at a high zoom.
/// Plan the viewport first, then keep the rest at exact scale: reversing
/// direction now moves only the live offset, not a row of 1 MiB textures.
pub fn resident(l: &Layout, scale: f32) -> bool {
    if !cfg!(target_arch = "wasm32") || l.arrange.grid() || l.is_empty() || l.len() > 2 {
        return false;
    }
    let rs = l.zoom * scale;
    let mut tiles = 0u64;
    for &size in l.sizes.iter() {
        let (w, h) = RenderRequest::full_pixels(size, rs);
        tiles += u64::from(w.div_ceil(TILE)) * u64::from(h.div_ceil(TILE));
    }
    tiles <= 72
}

pub fn plan_themed(doc: &Document, l: &Layout, scroll: [f32; 2], viewport: [f32; 2], scale: f32, theme: PageTheme, gpu: &dyn Fn(usize) -> bool) -> Plan {
    let mut p = reader_view_core::tiles::plan_themed(doc, l, scroll, viewport, scale, theme, gpu);
    if resident(l, scale) {
        let rs = l.zoom * scale;
        let generation = doc.layer_generation();
        // Read-ahead jobs already in the queue also stay on loan to the view.
        p.show.extend(p.jobs.iter().map(|job| job.key));
        for (i, &size) in l.sizes.iter().enumerate().filter(|(i, _)| !gpu(*i)) {
            let (w, h) = RenderRequest::full_pixels(size, rs);
            for row in 0..h.div_ceil(TILE) {
                for col in 0..w.div_ceil(TILE) {
                    let key = TileKey::tile(doc.id(), i, rs, col, row).with_layers(generation).with_theme(theme);
                    if p.show.insert(key) {
                        p.jobs.push(TileJob { doc: doc.clone(), key });
                    }
                }
            }
        }
    }
    p
}

/// What, if it changes while scrolling, needs the view rebuilt: the visible pages, the
/// current page, and which half-tile cell the view's corner is in.
pub fn vis_key(v: &View, viewport: [f32; 2], scale: f32) -> VisKey {
    let l = &v.layout;
    let vis = l.range(v.scroll[1], v.scroll[1] + viewport[1]);
    let cell = TILE as f32 / scale.max(0.1) * 0.5;
    VisKey {
        first: vis.start,
        last: vis.end,
        current: v.current_page(viewport),
        cell: if l.arrange.grid() || resident(l, scale) { (0, 0) } else { ((v.scroll[0] / cell).floor() as i32, (v.scroll[1] / cell).floor() as i32) },
        rotation: l.rotation,
    }
}

/// Optional trace hook invoked when a tile is uploaded in [`show_landed`].
pub type TraceTileFn<'a> = &'a dyn Fn(&TileKey, &Tile);

/// Make pixels of what's landed among `show` and `wanted` now, at most `budget` of them (the
/// rest set `more`). True when something new shows.
#[allow(clippy::too_many_arguments)]
pub fn show_landed(
    tiles: &mut HashMap<TileKey, Shown>,
    renderer: &PageRenderer,
    show: &HashSet<TileKey>,
    wanted: &dyn Fn(&TileKey) -> bool,
    budget: &mut usize,
    more: &mut bool,
    trace_log: Option<TraceTileFn<'_>>,
) -> bool {
    let mut changed = false;
    let pad = std::env::var_os("PAD_TILES").is_some();
    for k in show {
        let shown = tiles.get(k);
        if shown.is_some_and(|sh| !sh.provisional) || !wanted(k) {
            continue;
        }
        let Some(t) = renderer.get(k) else { continue };
        if shown.is_some() && t.provisional() {
            continue;
        }
        if *budget == 0 {
            *more = true;
            continue;
        }
        *budget -= 1;
        let pad = pad && matches!(k.kind, TileKind::Tile { .. });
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
        if pad {
            let (w, h) = (t.bitmap.width as usize, t.bitmap.height as usize);
            let mut buf = k.theme.paper().repeat(TILE as usize * TILE as usize);
            for y in 0..h {
                buf[y * TILE as usize * 4..y * TILE as usize * 4 + w * 4].copy_from_slice(&t.bitmap.data[y * w * 4..(y + 1) * w * 4]);
            }
            let px = Pixels::from_rgba(TILE, TILE, buf);
            tiles.insert(*k, Shown { px: Some(px), solid, provisional: t.provisional(), x: t.x, y: t.y, w: TILE, h: TILE, lent: None });
            continue;
        }
        let px = Pixels::from_rgba(t.bitmap.width, t.bitmap.height, moved.unwrap_or_else(|| t.bitmap.data.clone()));
        if let Some(log) = trace_log {
            log(k, &t);
        }
        tiles.insert(*k, Shown { px: Some(px), solid, provisional: t.provisional(), x: t.x, y: t.y, w: t.bitmap.width, h: t.bitmap.height, lent });
        changed = true;
    }
    changed
}