//! Sign and Stamp share a single impression under the pointer until the press places it.

use super::{sign, stamping};
use crate::app::App;
use reader_core::{PageTheme, Point, Size};
use reader_ops::edit::stamps::Look;
use rune::{Cursor, CursorImage, El, Live, Pixels, Tx, el};
use std::sync::mpsc::{self, Receiver, Sender};

const OPACITY: f32 = 0.6;

#[cfg(target_arch = "wasm32")]
mod web;

// A tab-scoped hover survives a pinch even while the preview is hidden.
#[derive(Default)]
pub(crate) struct State {
    pub(super) pressed: bool,
    #[cfg(target_arch = "wasm32")]
    pub(crate) window_layer: std::cell::Cell<bool>,
    pointer: Option<(u64, Point)>,
    covered: Option<(u64, Point)>,
    preview: Option<Preview>,
}

impl State {
    // A keyboard shortcut can switch tools without another pointer move.
    pub(super) fn reset_tool(&mut self) {
        *self = Self { pointer: self.pointer, ..Self::default() };
    }

    pub fn invalidate(&mut self) {
        self.preview = None;
    }
}

struct Preview {
    theme: PageTheme,
    fonts: bool,
    fields: Option<(usize, usize)>,
    page: Option<usize>,
    stamp: Option<Look>,
    // A failed thumbnail shouldn't retry on every move. The press can still place it.
    image: Option<(Pixels, [f32; 2])>,
    detail: Detail,
    rect: Live<[f32; 4]>,
    cursor_scale: Option<([f32; 2], f32)>,
    cursor: Option<PlacementCursor>,
    centered: bool,
    over_hint: bool,
    #[cfg(target_arch = "wasm32")]
    web: web::Overlay,
}

pub(super) fn stamp_size(s: &App, look: &Look) -> Option<[f32; 2]> {
    let p = s.edit.placement.preview.as_ref()?;
    (p.fonts == reader_ops::edit::text::bundled_ready() && p.stamp.as_ref() == Some(look)).then_some(p.image.as_ref()?.1)
}

pub fn active(s: &App) -> bool {
    !s.snapshot.on && !s.edit.cr.on && (sign::placing(s) || stamping::placing(s))
}

pub fn show_hint(s: &App) -> bool {
    s.edit.placement.preview.as_ref().is_none_or(|p| !p.over_hint)
}

pub fn cursor(s: &App) -> Option<Cursor> {
    if !active(s) { return None; }
    #[cfg(feature = "fs")]
    if sign::placing_details(&s.edit.sg) { return Some(Cursor::Crosshair); }
    let cursor = s.edit.placement.preview.as_ref().filter(|p| p.centered).and_then(|p| p.cursor.as_ref());
    Some(cursor.map_or(Cursor::Default, |c| Cursor::Image(c.image)))
}

// Keep the first frame and cursor resampling cheap even at 1600% zoom.
fn preview_height([w, h]: [f32; 2]) -> u32 {
    let side = if cfg!(target_arch = "wasm32") { 512.0 } else { 1024.0 };
    // The renderer rejects scales above 64×. Cap after rounding so tiny artwork stays within it.
    (side * h / w.max(h)).round().min(64.0 * h).max(1.0) as u32
}

type Render = (u32, Sender<Option<Pixels>>);

// Only large overlays need a worker. Keep it for this placement so rapid zooms
// have at most one render running and one waiting, even across the cursor cutoff.
#[derive(Default)]
struct Detail {
    jobs: Option<crate::background::Lane<Render>>,
    pending: Option<Receiver<Option<Pixels>>>,
    pixels: Option<Pixels>,
}

impl Detail {
    fn request(&mut self, sg: &sign::State, stamp: Option<&Look>, theme: PageTheme, height: u32) {
        if self.jobs.is_none() {
            let stamp = stamp.cloned();
            let sig = if stamp.is_none() { sign::artwork(sg).cloned() } else { None };
            self.jobs = crate::background::Lane::latest("placement", move |(height, out): Render| {
                let pixels = match &stamp {
                    Some(look) => stamping::preview(look, theme, |_| height).map(|(px, _)| px),
                    None => sig.as_ref().and_then(|sig| sign::preview(sig, theme, height)),
                };
                if out.send(pixels).is_ok() {
                    crate::boot::wake();
                }
                true
            }).ok();
        }
        if let Some(jobs) = &self.jobs {
            // Replacing the receiver discards any result for a previous zoom.
            let (tx, rx) = mpsc::channel();
            self.pending = Some(rx);
            jobs.send((height, tx));
        }
    }

    fn ready(&mut self) -> bool {
        let Some(Ok(pixels)) = self.pending.as_ref().map(Receiver::try_recv) else { return false };
        self.pending = None;
        self.pixels = pixels;
        true
    }
}

fn detail_height([w, h]: [f32; 2], height: f32) -> u32 {
    // Rune accepts 8192 px per side. Bound a single RGBA overlay to 32 MiB
    // even for a nearly square stamp on a high-density display.
    let limit = (8192.0 / w.max(h)).min((8_388_608.0 / (w * h)).sqrt()).min(64.0);
    height.ceil().min(h * limit) as u32
}

#[cfg(target_arch = "wasm32")]
use web::cursor_size;

#[cfg(not(target_arch = "wasm32"))]
fn cursor_size(points: [f32; 2], scale: f32) -> Option<(u32, u32, f32)> {
    // Rune builds NSCursor images at 2x even on a 1x screen.
    let scale = if cfg!(target_os = "macos") { 2.0 } else { scale };
    let [width, height] = points.map(|v| (v * scale).round());
    // Enlarging Rune's 256 px cursor bitmap blurs thin strokes.
    (width.min(height) >= 2.0 && width.max(height) <= 256.0).then_some((width as u32, height as u32, scale))
}

struct PlacementCursor {
    image: CursorImage,
    // The browser must show the same filtered strokes and alpha when the cursor
    // reaches a page edge and the canvas takes over.
    #[cfg(target_arch = "wasm32")]
    pixels: Pixels,
}

fn placement_cursor(px: &Pixels, points: [f32; 2], scale: f32) -> Option<PlacementCursor> {
    use pic_scale::{ImageStore, ImageStoreMut, ResamplingFunction, Scaler};

    let (cw, ch, density) = cursor_size(points, scale)?;
    px.with_rgba(|w, h, bytes| {
        let src = ImageStore::from_slice(bytes, w as usize, h as usize).ok()?;
        let mut rgba = vec![0; (cw * ch * 4) as usize];
        let mut dst = ImageStoreMut::from_slice(&mut rgba, cw as usize, ch as usize).ok()?;
        // Negative filter weights can push translucent strokes past their ink colour.
        let filter = if cfg!(target_arch = "wasm32") { ResamplingFunction::Gaussian } else { ResamplingFunction::Lanczos3 };
        let plan = Scaler::new(filter).plan_rgba_resampling(src.size(), dst.size(), true).ok()?;
        plan.resample(&src, &mut dst).ok()?;
        for a in rgba.iter_mut().skip(3).step_by(4) {
            *a = (*a as f32 * OPACITY).round() as u8;
        }
        let image = CursorImage::rgba(cw, ch, &rgba, [cw / 2, ch / 2], density)?;
        Some(PlacementCursor {
            image,
            #[cfg(target_arch = "wasm32")]
            pixels: Pixels::from_rgba(cw, ch, rgba),
        })
    })?
}

/// The very same page-space box for the preview and the edit, including near a page edge.
pub(super) fn bounds(size: Size, pt: [f64; 2], [w, h]: [f64; 2]) -> [f64; 4] {
    let x = (pt[0] - w / 2.0).clamp(0.0, (size.w as f64 - w).max(0.0));
    let y = (pt[1] - h / 2.0).clamp(0.0, (size.h as f64 - h).max(0.0));
    [x, y, x + w, y + h]
}

pub fn hover(s: &mut App, pointer: Option<Point>, tx: &mut Tx) {
    s.edit.placement.pointer = s.tab().map(|t| t.id).zip(pointer);
    if pointer.is_some() {
        s.edit.placement.covered = None;
    }
    // Keep any commit the viewer already requested for links or scroll bars.
    if poll(s, tx) {
        tx.live_only = false;
    }
}

// Closing the palette sends no pointer move. Let Rune hit-test the old
// point before restoring the preview, in case the pointer moved over it.
pub(crate) fn resume(s: &App) -> Option<El> {
    let (id, p) = s.edit.placement.covered?;
    if s.palette.open || s.tab()?.id != id { return None; }
    Some(el().key("placement-resume").absolute(p.x - 0.5, p.y - 0.5).size(1.0, 1.0)
        .on_hover(|s: &mut App| {
            if let Some(at) = s.edit.placement.covered.take() {
                s.edit.placement.pointer = Some(at);
            }
        }))
}

/// Recheck even a stationary pointer when the pages scroll or zoom underneath it.
fn target(s: &App) -> Option<(PageTheme, usize, Size, Point, Point, f32)> {
    let (id, p) = s.edit.placement.pointer?;
    let tab = s.tab().filter(|t| t.id == id)?;
    let v = &tab.view;
    let l = &v.layout;
    if l.is_empty() || l.arrange.grid() || v.pinch != 1.0 || v.bar_hover.is_some() {
        return None;
    }
    let world = Point::new(p.x + v.scroll[0], p.y + v.scroll[1]);
    let (page, pt) = l.to_page(world);
    l.page_rect(page).contains(world).then(|| (v.page_theme, page, l.sizes[page], p, pt, l.zoom))
}

/// The OS moves the signature or stamp while it fits around the pointer. At page edges
/// the preview stops at the paper.
pub fn poll(s: &mut App, tx: &Tx) -> bool {
    let state = &s.edit.placement;
    let placing = active(s);
    if state.preview.is_none() && state.covered.is_none() && (!placing || state.pointer.is_none()) { return false; }
    if !placing || s.tab().is_some_and(|t| t.reading.shows()) || (!s.palette.open && crate::keymap::covers_page(s, tx)) {
        s.edit.placement.covered = None;
        if placing { s.edit.placement.pointer = None; }
        return s.edit.placement.preview.take().is_some_and(|p| p.page.is_some());
    }
    if s.palette.open && state.pointer.is_some() {
        s.edit.placement.covered = s.edit.placement.pointer.take();
    }
    let Some((theme, page, size, at, pt, z)) = target(s) else {
        // Keep the artwork and cursor across gutters, pinches and trips to the toolbar.
        let Some(p) = &mut s.edit.placement.preview else { return false };
        if p.page.take().is_none() { return false; }
        (p.centered, p.over_hint) = (false, false);
        #[cfg(target_arch = "wasm32")]
        p.web.set_hidden(true);
        return true;
    };
    let fields = stamping::placing(s).then(|| {
        let pages = s.tab().and_then(|t| t.doc.as_ref()).map_or(0, |d| d.page_count());
        (page, pages)
    });
    let fonts = fields.is_some() && reader_ops::edit::text::bundled_ready();
    if s.edit.placement.preview.as_ref().is_none_or(|p| p.theme != theme || p.fonts != fonts || p.fields != fields) {
        let stamp = s.edit.sp.placing.clone().and_then(|which| stamping::look_for(s, &which, page));
        // A page change only needs new artwork if it changes the filled-in stamp.
        if let Some(p) = &mut s.edit.placement.preview
            && p.theme == theme && p.fonts == fonts && p.stamp == stamp
        {
            p.fields = fields;
        } else {
            let image = if fields.is_some() {
                stamp.as_ref().and_then(|look| stamping::preview(look, theme, preview_height))
            } else {
                sign::artwork(&s.edit.sg).and_then(|sig| {
                    let px = sign::preview(sig, theme, preview_height(sig.size))?;
                    Some((px, sig.size))
                })
            };
            s.edit.placement.preview = Some(Preview {
                theme, fonts, fields, page: None, stamp, image, rect: Live::new([0.0; 4]), cursor: None, centered: false,
                cursor_scale: None, over_hint: false, detail: Detail::default(),
                #[cfg(target_arch = "wasm32")]
                web: web::Overlay::default(),
            });
        }
    }
    #[cfg(target_arch = "wasm32")]
    let view = web::view(s);
    let Some(p) = &mut s.edit.placement.preview else { return false };
    let mut changed = p.page.replace(page) != Some(page);
    let Some((px, natural)) = &p.image else { return changed };
    let dims = match &p.stamp {
        Some(look) => stamping::dimensions(look, *natural, size),
        None => sign::dimensions(*natural, size),
    };

    let extent = dims.map(|v| v as f32 * z);
    let mut refresh = false;
    if p.cursor_scale != Some((extent, s.scale)) {
        p.cursor_scale = Some((extent, s.scale));
        let cursor = placement_cursor(px, extent, s.scale);
        refresh = cfg!(target_arch = "wasm32") && (p.cursor.is_some() || cursor.is_some());
        p.cursor = cursor;
        let height = detail_height(*natural, extent[1] * s.scale);
        if height > px.size().1 {
            p.detail.request(&s.edit.sg, p.stamp.as_ref(), theme, height);
        } else {
            p.detail.pending = None;
            refresh |= p.detail.pixels.take().is_some();
        }
        changed = true;
    }
    if refresh || p.detail.ready() {
        #[cfg(target_arch = "wasm32")]
        { p.web = web::Overlay::default(); }
        changed = true;
    }
    let [x, y, ..] = bounds(size, [pt.x as f64, pt.y as f64], dims);
    let fits = p.cursor.is_some() && x == pt.x as f64 - dims[0] / 2.0 && y == pt.y as f64 - dims[1] / 2.0;
    // Chromium can discard a cursor that overlaps browser chrome.
    let fits = fits && (!cfg!(target_arch = "wasm32") || {
        let [w, h] = extent.map(|v| (v / 2.0).ceil());
        at.x >= w && at.x + w <= s.viewport[0] && at.y >= h && at.y + h <= s.viewport[1]
    });
    changed |= std::mem::replace(&mut p.centered, fits) != fits;
    #[cfg(target_arch = "wasm32")]
    {
        let position = [at.x - pt.x * z + x as f32 * z, at.y - pt.y * z + y as f32 * z];
        if !fits {
            // Match the cursor's whole CSS pixels. Fractional dimensions or a
            // subpixel translation would filter the edge strokes a second time.
            let (size, pos, source) = match &p.cursor {
                Some(c) => (extent.map(f32::round), position.map(|v| (v * s.scale).round() / s.scale), (&c.pixels, 1.0)),
                None => (extent, position, (p.detail.pixels.as_ref().unwrap_or(px), OPACITY)),
            };
            changed |= p.web.update(view, size, pos, source);
        }
        let over_hint = !fits && position[1] + extent[1] >= s.viewport[1] - web::HINT_ROW;
        changed |= std::mem::replace(&mut p.over_hint, over_hint) != over_hint;
    }
    if !fits {
        p.rect.snap([x as f32 * z, y as f32 * z, extent[0], extent[1]]);
    }
    changed
}

// The DOM canvas sits above Rune. Keep interactive banners and panels above the
// preview instead.
#[cfg(target_arch = "wasm32")]
pub(crate) fn controls(s: &App, shown: bool) {
    if let Some(p) = &s.edit.placement.preview && let Some(page) = p.page {
        p.web.set_hidden(p.centered || shown || s.edit.placement.window_layer.get()
            || (s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|doc| doc.has_media_on_page(page)) && crate::media::enabled()));
    }
}

pub(super) fn overlay(s: &App, page: usize) -> Option<El> {
    let p = s.edit.placement.preview.as_ref().filter(|p| p.page == Some(page) && !p.centered && active(s))?;
    #[cfg(target_arch = "wasm32")]
    if p.web.visible() {
        return None;
    }
    let (px, _) = p.image.as_ref()?;
    let px = p.detail.pixels.as_ref().unwrap_or(px);
    Some(el().key("placement-preview").absolute(0.0, 0.0).live_rect(&p.rect).pixels(px).opacity(OPACITY))
}
