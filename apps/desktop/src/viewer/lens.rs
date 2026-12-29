//! CPU fallback for the reading lens page shader: the four formulas in
//! `plugins/examples/reading-lens/lens.wgsl` applied to the CPU tile path. Static
//! filters are cached by `Pixels::signature()`; dynamic modes follow the pointer and
//! keep only the current cursor's filtered tiles. The tiles themselves are never
//! modified, and every cache is released when the lens is disabled.

use crate::app::App;
use crate::layout::Rotation;
use reader_core::{Point, TileKey};
use reader_rune_view::render::{LensSolid, LensTile, PageLens as RenderPageLens};
use rune::{Color, Pixels};
use std::sync::atomic::{AtomicU8, Ordering};
use std::sync::{Mutex, MutexGuard, OnceLock};

const MAX_CACHE_BYTES: usize = 32 << 20;
const MAX_CACHE_ENTRIES: usize = 64;

/// Internal tags for the pointer-independent halves of the dynamic modes: a tile wholly
/// outside the focus band only gets the fixed dim, and one wholly inside the loupe only
/// gets the fixed blue map.
const TAG_FOCUS_DIM: u8 = 12;
const TAG_LOUPE_BLUE: u8 = 14;

static ACTIVE: AtomicU8 = AtomicU8::new(0);
static STATE: OnceLock<Mutex<State>> = OnceLock::new();

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum CacheKey {
    Pixels {
        sig: (u64, u64),
        tag: u8,
    },
    DynamicPixels {
        sig: (u64, u64),
        tag: u8,
        pane: Option<usize>,
        cursor: (u32, u32),
        scale: u32,
        rotation: Rotation,
    },
    DynamicSolid {
        key: TileKey,
        color: [u8; 4],
        tag: u8,
        x: u32,
        y: u32,
        w: u32,
        h: u32,
        pane: Option<usize>,
        cursor: (u32, u32),
        scale: u32,
        rotation: Rotation,
    },
}

struct CacheEntry {
    key: CacheKey,
    px: Pixels,
    bytes: usize,
    dynamic: bool,
}

#[derive(Default)]
struct Cache {
    entries: Vec<CacheEntry>,
    bytes: usize,
}

impl Cache {
    fn get(&self, key: &CacheKey) -> Option<Pixels> {
        self.entries.iter().find(|e| e.key == *key).map(|e| e.px.clone())
    }

    fn insert(&mut self, key: CacheKey, px: Pixels, bytes: usize, dynamic: bool) {
        if let Some(i) = self.entries.iter().position(|e| e.key == key) {
            let old = self.entries.remove(i);
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
        self.bytes = self.bytes.saturating_add(bytes);
        self.entries.push(CacheEntry {
            key,
            px,
            bytes,
            dynamic,
        });
        while self.entries.len() > MAX_CACHE_ENTRIES || self.bytes > MAX_CACHE_BYTES {
            let old = self.entries.remove(0);
            self.bytes = self.bytes.saturating_sub(old.bytes);
        }
    }

    fn clear(&mut self) {
        self.entries.clear();
        self.bytes = 0;
    }

    fn clear_dynamic(&mut self) {
        let mut bytes = 0;
        self.entries.retain(|e| {
            if e.dynamic {
                false
            } else {
                bytes += e.bytes;
                true
            }
        });
        self.bytes = bytes;
    }
}

#[derive(Default)]
struct State {
    cache: Cache,
    /// Latest pointer in pane points: the only pane, or split side 0 / 1.
    pointers: [Option<[f32; 2]>; 3],
}

fn state() -> MutexGuard<'static, State> {
    STATE
        .get_or_init(|| Mutex::new(State::default()))
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}

fn slot(side: Option<usize>) -> usize {
    match side {
        Some(0) => 1,
        Some(1) => 2,
        _ => 0,
    }
}

/// Keep the active lens in step with the plugins: clear all cached pixels and cursor
/// state on disable, and drop pointer-bound tiles when the mode changes.
pub(super) fn sync(s: &App) {
    let mode = crate::plugins::lens(s)
        .filter(|(package, _)| reader_plugins::page_lens(package))
        .map_or(0, |(_, lens)| lens);
    let old = ACTIVE.load(Ordering::Relaxed);
    if old == mode {
        return;
    }
    let mut st = state();
    if mode == 0 {
        st.cache.clear();
        st.pointers = [None; 3];
    } else {
        st.cache.clear_dynamic();
        if old == 0 {
            st.pointers = [None; 3];
        }
    }
    ACTIVE.store(mode, Ordering::Relaxed);
}

pub(super) fn active() -> u8 {
    ACTIVE.load(Ordering::Relaxed)
}

/// The pointer moved over a pane. Dynamic lenses rebuild with the new cursor; static
/// lenses and a disabled lens do no work. Returns whether the view must rebuild.
pub(super) fn pointer(side: Option<usize>, x: f32, y: f32) -> bool {
    let mode = ACTIVE.load(Ordering::Relaxed);
    if !matches!(mode, 2 | 4) || !x.is_finite() || !y.is_finite() {
        return false;
    }
    let mut st = state();
    let at = slot(side);
    if st.pointers[at] == Some([x, y]) {
        return false;
    }
    st.pointers[at] = Some([x, y]);
    st.cache.clear_dynamic();
    true
}

pub(super) struct Lens {
    pub(super) side: Option<usize>,
}

impl RenderPageLens for Lens {
    fn pixels(&self, px: &Pixels, tile: &LensTile<'_>) -> Option<Pixels> {
        let mode = active();
        if mode == 0 {
            return None;
        }
        let (w, h) = px.size();
        if w == 0 || h == 0 {
            return None;
        }
        let mut st = state();
        let ptr = pointer_screen(&st, self.side, tile);
        let geom = geom(tile, ptr)?;
        let (math, dynamic) = classify(mode, tile, &geom)?;
        let key = if dynamic {
            let (pane, cursor, scale, rotation) = dynamic_key(self.side, tile, &geom);
            CacheKey::DynamicPixels {
                sig: px.signature(),
                tag: math,
                pane,
                cursor,
                scale,
                rotation,
            }
        } else {
            CacheKey::Pixels {
                sig: px.signature(),
                tag: math,
            }
        };
        if let Some(cached) = st.cache.get(&key) {
            return Some(cached);
        }
        let rgba = px.with_rgba(|_, _, data| data.to_vec())?;
        let len = rgba.len();
        if len != (w as usize) * (h as usize) * 4 {
            return None;
        }
        let mut out = vec![0u8; len];
        transform(math, &geom, tile, &rgba, &mut out, w as usize, h as usize);
        let out_px = Pixels::from_rgba(w, h, out);
        st.cache.insert(key, out_px.clone(), len, dynamic);
        Some(out_px)
    }

    fn solid(&self, color: Color, tile: &LensTile<'_>) -> Option<LensSolid> {
        let mode = active();
        if mode == 0 {
            return None;
        }
        let rgba = color_to_rgba(color);
        let mut st = state();
        let ptr = pointer_screen(&st, self.side, tile);
        let geom = geom(tile, ptr)?;
        let (math, dynamic) = classify(mode, tile, &geom)?;
        if !matches!(math, 2 | 4) {
            let c = [rgba[0] as f32 / 255.0, rgba[1] as f32 / 255.0, rgba[2] as f32 / 255.0];
            let rgb = shade(math, c, 0.0, 0.0);
            return Some(LensSolid::Fill(rgba_to_color([
                to_byte(rgb[0]),
                to_byte(rgb[1]),
                to_byte(rgb[2]),
                rgba[3],
            ])));
        }
        let (pane, cursor, scale, rotation) = dynamic_key(self.side, tile, &geom);
        let key = CacheKey::DynamicSolid {
            key: *tile.key,
            color: rgba,
            tag: math,
            x: tile.shown.x,
            y: tile.shown.y,
            w: tile.shown.w,
            h: tile.shown.h,
            pane,
            cursor,
            scale,
            rotation,
        };
        if let Some(cached) = st.cache.get(&key) {
            return Some(LensSolid::Pixels(cached));
        }
        let (w, h) = (tile.shown.w, tile.shown.h);
        if w == 0 || h == 0 {
            return None;
        }
        let len = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        if len > MAX_CACHE_BYTES {
            return None;
        }
        let mut src = vec![0u8; len];
        for chunk in src.as_chunks_mut::<4>().0 {
            chunk.copy_from_slice(&rgba);
        }
        let mut out = vec![0u8; len];
        transform(math, &geom, tile, &src, &mut out, w as usize, h as usize);
        let px = Pixels::from_rgba(w, h, out);
        st.cache.insert(key, px.clone(), len, dynamic);
        Some(LensSolid::Pixels(px))
    }
}

/// Pointer in source pixels of this tile, its scale in target pixels per source pixel.
struct Geom {
    ptr_x: f32,
    ptr_y: f32,
    unit: f32,
}

fn pointer_screen(st: &State, side: Option<usize>, tile: &LensTile<'_>) -> [f32; 2] {
    if let Some(p) = st.pointers[slot(side)] {
        return p;
    }
    let v = tile.view;
    if v.viewport[0] > 0.0 && v.viewport[1] > 0.0 && v.viewport[0].is_finite() && v.viewport[1].is_finite() {
        return [v.viewport[0] * 0.5, v.viewport[1] * 0.5];
    }
    let pinch = if v.pinch.is_finite() && v.pinch > 0.0 {
        v.pinch
    } else {
        1.0
    };
    let offset = v.offset.get();
    if tile.page < v.layout.sizes.len() {
        let r = v.layout.page_rect(tile.page);
        let cx = offset[0] + pinch * (r.x0 + r.width() * 0.5);
        let cy = offset[1] + pinch * (r.y0 - v.origin_y + r.height() * 0.5);
        if cx.is_finite() && cy.is_finite() {
            return [cx, cy];
        }
    }
    [0.0, 0.0]
}

fn geom(tile: &LensTile<'_>, pointer: [f32; 2]) -> Option<Geom> {
    let v = tile.view;
    let zoom = v.layout.zoom;
    let pinch = if v.pinch.is_finite() && v.pinch > 0.0 {
        v.pinch
    } else {
        1.0
    };
    let dpr = if tile.dpr.is_finite() && tile.dpr > 0.0 {
        tile.dpr
    } else {
        1.0
    };
    let scale = tile.key.scale();
    if zoom <= 0.0 || !zoom.is_finite() || scale <= 0.0 || !scale.is_finite() || tile.page >= v.layout.sizes.len() {
        return None;
    }
    let offset = v.offset.get();
    let r = v.layout.page_rect(tile.page);
    let origin_x = offset[0] + pinch * r.x0;
    let origin_y = offset[1] + pinch * (r.y0 - v.origin_y);
    let local_x = (pointer[0] - origin_x) / pinch;
    let local_y = (pointer[1] - origin_y) / pinch;
    let raw_size = v.layout.sizes.get(tile.page).copied().unwrap_or_default();
    let p = v.layout.rotation.to_page(Point::new(local_x / zoom, local_y / zoom), raw_size);
    Some(Geom {
        ptr_x: p.x * scale,
        ptr_y: p.y * scale,
        unit: zoom * pinch * dpr / scale,
    })
}

fn dynamic_key(side: Option<usize>, tile: &LensTile<'_>, g: &Geom) -> (Option<usize>, (u32, u32), u32, Rotation) {
    let cursor_x = (tile.shown.x as f32 - g.ptr_x) * g.unit;
    let cursor_y = (tile.shown.y as f32 - g.ptr_y) * g.unit;
    (side, (cursor_x.to_bits(), cursor_y.to_bits()), g.unit.to_bits(), tile.view.layout.rotation)
}

/// The transform for a tile, or None when the lens leaves every pixel of it unchanged.
fn classify(mode: u8, tile: &LensTile<'_>, g: &Geom) -> Option<(u8, bool)> {
    match mode {
        1 => Some((1, false)),
        2 => {
            let (pos, len, ptr) = if tile.view.layout.rotation.swaps_axes() {
                (tile.shown.x as f32, tile.shown.w as f32, g.ptr_x)
            } else {
                (tile.shown.y as f32, tile.shown.h as f32, g.ptr_y)
            };
            let top = (pos + 0.5 - ptr) * g.unit;
            let bottom = (pos + len - 0.5 - ptr) * g.unit;
            let min_abs = if top <= 0.0 && bottom >= 0.0 || bottom <= 0.0 && top >= 0.0 {
                0.0
            } else {
                top.abs().min(bottom.abs())
            };
            let max_abs = top.abs().max(bottom.abs());
            if max_abs <= 23.0 {
                None
            } else if min_abs >= 26.0 {
                Some((TAG_FOCUS_DIM, false))
            } else {
                Some((2, true))
            }
        }
        3 => Some((3, false)),
        4 => {
            if tile.shown.w == 0 || tile.shown.h == 0 {
                return None;
            }
            let x0 = tile.shown.x as f32 + 0.5;
            let y0 = tile.shown.y as f32 + 0.5;
            let x1 = x0 + (tile.shown.w - 1) as f32;
            let y1 = y0 + (tile.shown.h - 1) as f32;
            let cx = g.ptr_x.clamp(x0, x1);
            let cy = g.ptr_y.clamp(y0, y1);
            let near = ((cx - g.ptr_x).powi(2) + (cy - g.ptr_y).powi(2)).sqrt() * g.unit;
            if near >= 118.0 {
                return None;
            }
            let far = [(x0, y0), (x1, y0), (x0, y1), (x1, y1)]
                .into_iter()
                .map(|(x, y)| ((x - g.ptr_x).powi(2) + (y - g.ptr_y).powi(2)).sqrt())
                .fold(0.0_f32, f32::max)
                * g.unit;
            if far <= 114.0 {
                Some((TAG_LOUPE_BLUE, false))
            } else {
                Some((4, true))
            }
        }
        _ => None,
    }
}

fn transform(mode: u8, g: &Geom, tile: &LensTile<'_>, src: &[u8], out: &mut [u8], w: usize, h: usize) {
    let stride = w * 4;
    let needs_pos = matches!(mode, 2 | 4);
    for y in 0..h {
        let sy = tile.shown.y as f32 + y as f32 + 0.5;
        for x in 0..w {
            let i = y * stride + x * 4;
            if i + 4 > src.len() || i + 4 > out.len() {
                return;
            }
            let c = [
                src[i] as f32 / 255.0,
                src[i + 1] as f32 / 255.0,
                src[i + 2] as f32 / 255.0,
            ];
            let (dx, dy) = if needs_pos {
                let sx = tile.shown.x as f32 + x as f32 + 0.5;
                let (dx, dy) = ((sx - g.ptr_x) * g.unit, (sy - g.ptr_y) * g.unit);
                if mode == 2 && tile.view.layout.rotation.swaps_axes() { (dy, dx) } else { (dx, dy) }
            } else {
                (0.0, 0.0)
            };
            let rgb = shade(mode, c, dx, dy);
            out[i] = to_byte(rgb[0]);
            out[i + 1] = to_byte(rgb[1]);
            out[i + 2] = to_byte(rgb[2]);
            out[i + 3] = src[i + 3];
        }
    }
}

fn smoothstep(e0: f32, e1: f32, x: f32) -> f32 {
    let t = ((x - e0) / (e1 - e0)).clamp(0.0, 1.0);
    t * t * (3.0 - 2.0 * t)
}

fn mix(a: [f32; 3], b: [f32; 3], t: f32) -> [f32; 3] {
    [
        a[0] + (b[0] - a[0]) * t,
        a[1] + (b[1] - a[1]) * t,
        a[2] + (b[2] - a[2]) * t,
    ]
}

fn coverage(c: [f32; 3]) -> f32 {
    1.0 - (c[0] * 0.2126 + c[1] * 0.7152 + c[2] * 0.0722)
}

fn shade(mode: u8, c: [f32; 3], dx: f32, dy: f32) -> [f32; 3] {
    let cov = coverage(c);
    let out = match mode {
        1 => {
            let shift = c[0] * 0.55 - c[1] * 0.49 - c[2] * 0.06;
            [c[0], c[1] + 0.35 * shift, c[2] + 0.7 * shift]
        }
        2 | TAG_FOCUS_DIM => {
            let s = if mode == TAG_FOCUS_DIM {
                1.0
            } else {
                smoothstep(23.0, 26.0, dy.abs())
            };
            mix(c, [c[0] * 0.63, c[1] * 0.68, c[2] * 0.72], s)
        }
        3 => {
            let heat = mix([0.05, 0.51, 0.68], [0.88, 0.19, 0.05], smoothstep(0.15, 0.88, cov));
            mix(c, heat, smoothstep(0.01, 0.16, cov))
        }
        4 | TAG_LOUPE_BLUE => {
            let blue = mix([0.04, 0.19, 0.36], [0.76, 0.96, 1.0], cov);
            if mode == TAG_LOUPE_BLUE {
                blue
            } else {
                let d = (dx * dx + dy * dy).sqrt();
                let ring = mix(blue, [0.09, 0.62, 0.74], smoothstep(114.0, 115.0, d));
                mix(ring, c, smoothstep(117.0, 118.0, d))
            }
        }
        _ => c,
    };
    [out[0].clamp(0.0, 1.0), out[1].clamp(0.0, 1.0), out[2].clamp(0.0, 1.0)]
}

fn to_byte(v: f32) -> u8 {
    (v.clamp(0.0, 1.0) * 255.0).round() as u8
}

fn color_to_rgba(c: Color) -> [u8; 4] {
    let enc = |v: f32| to_byte(rune::color::srgb_encode(v.clamp(0.0, 1.0)));
    [enc(c.r), enc(c.g), enc(c.b), to_byte(c.a)]
}

fn rgba_to_color(c: [u8; 4]) -> Color {
    let dec = |v: u8| rune::color::srgb_decode(v as f32 / 255.0);
    Color {
        r: dec(c[0]),
        g: dec(c[1]),
        b: dec(c[2]),
        a: c[3] as f32 / 255.0,
    }
}
