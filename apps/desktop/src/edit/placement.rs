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
    !s.snapshot.on
        && !s.edit.cr.on
        && !super::measure::active(s)
        && !super::tool_palette::placing(s)
        && (sign::placing(s) || stamping::placing(s))
}

pub fn show_hint(s: &App) -> bool {
    s.edit.placement.preview.as_ref().is_none_or(|p| !p.over_hint)
}

pub fn cursor(s: &App) -> Option<Cursor> {
    if !active(s) { return None; }
    // A preview that couldn't be drawn (such as signer details with a missing glyph) leaves
    // nothing under the pointer: show the placement crosshair over the page instead of an arrow.
    if let Some(p) = &s.edit.placement.preview && p.page.is_some() && p.image.is_none() {
        return Some(Cursor::Crosshair);
    }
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
            let details = if stamp.is_none() { sign::details(sg).cloned() } else { None };
            self.jobs = crate::background::Lane::latest("placement", move |(height, out): Render| {
                let pixels = match &stamp {
                    Some(look) => stamping::preview(look, theme, |_| height).map(|(px, _)| px),
                    None => sign::preview(sig.as_ref(), details.as_ref(), theme, |_| height).map(|(px, _)| px),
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

/// `window_pts` is in unzoomed window points (view points × `text_scale`) and `display` is
/// `App::display_scale()`, because Rune scales OS cursors by the window's scale factor rather
/// than `cx.zoom(text_scale)`.
#[cfg(not(target_arch = "wasm32"))]
fn cursor_size(window_pts: [f32; 2], display: f32) -> Option<(u32, u32, f32)> {
    // Rune builds NSCursor images at 2x even on a 1x screen.
    let density = if cfg!(target_os = "macos") { 2.0 } else { display };
    let [width, height] = window_pts.map(|v| (v * density).round());
    // Enlarging Rune's 256 px cursor bitmap blurs thin strokes.
    (width.min(height) >= 2.0 && width.max(height) <= 256.0).then_some((width as u32, height as u32, density))
}

struct PlacementCursor {
    image: CursorImage,
    // The browser must show the same filtered strokes and alpha when the cursor
    // reaches a page edge and the canvas takes over.
    #[cfg(target_arch = "wasm32")]
    pixels: Pixels,
}

fn placement_cursor(px: &Pixels, window_pts: [f32; 2], display: f32) -> Option<PlacementCursor> {
    use pic_scale::{ImageStore, ImageStoreMut, ResamplingFunction, Scaler};

    let (cw, ch, density) = cursor_size(window_pts, display)?;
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
    let tab = s.tab().filter(|t| t.id == id && !t.start && t.error.is_none() && t.doc.is_some())?;
    let v = &tab.view;
    let l = &v.layout;
    if l.is_empty() || !l.zoom.is_finite() || l.zoom <= 0.0 || l.arrange.grid() || v.pinch != 1.0 || v.bar_hover.is_some() {
        return None;
    }
    let world = Point::new(p.x + v.scroll[0], p.y + v.scroll[1]);
    let (page, pt) = l.to_page(world);
    let size = l.sizes.get(page).copied()?;
    l.page_rect(page).contains(world).then_some((v.page_theme, page, size, p, pt, l.zoom))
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
    let fonts = (fields.is_some() || sign::details(&s.edit.sg).is_some()) && reader_ops::edit::text::bundled_ready();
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
                sign::preview(sign::artwork(&s.edit.sg), sign::details(&s.edit.sg), theme, preview_height)
            };
            s.edit.placement.preview = Some(Preview {
                theme, fonts, fields, page: None, stamp, image, rect: Live::new([0.0; 4]), cursor: None, centered: false,
                cursor_scale: None, over_hint: false, detail: Detail::default(),
                #[cfg(target_arch = "wasm32")]
                web: web::Overlay::default(),
            });
        }
    }
    let text_scale = crate::app::sanitize_text_scale(s.text_scale);
    let display = s.display_scale();
    let display = if display.is_finite() { display } else { 1.0 };
    #[cfg(target_arch = "wasm32")]
    let view = web::view(s, text_scale);
    #[cfg(target_arch = "wasm32")]
    let rotated = s.tab().is_some_and(|t| !t.view.layout.rotation.is_zero());
    let Some(p) = &mut s.edit.placement.preview else { return false };
    let mut changed = p.page.replace(page) != Some(page);
    let Some((px, natural)) = &p.image else { return changed };
    let dims = match &p.stamp {
        Some(look) => stamping::dimensions(look, *natural, size),
        None => sign::dimensions(*natural, size, sign::details(&s.edit.sg)),
    };

    let extent = dims.map(|v| v as f32 * z);
    // OS cursors and DOM CSS pixels live outside Rune's `cx.zoom(text_scale)`.
    let window_pts = extent.map(|v| v * text_scale);
    let mut refresh = false;
    if p.cursor_scale != Some((window_pts, display)) {
        p.cursor_scale = Some((window_pts, display));
        let cursor = placement_cursor(px, window_pts, display);
        refresh = cfg!(target_arch = "wasm32") && (p.cursor.is_some() || cursor.is_some());
        p.cursor = cursor;
        let height = detail_height(*natural, window_pts[1] * display);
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
        if rotated {
            // The DOM canvas cannot turn with the page; draw the preview in Rune instead.
            p.web.set_hidden(true);
        } else if !fits {
            // Match the cursor's whole CSS pixels. Fractional dimensions or a
            // subpixel translation would filter the edge strokes a second time.
            let css_pos = position.map(|v| v * text_scale);
            let (size, pos, source) = match &p.cursor {
                Some(c) => (window_pts.map(f32::round), css_pos.map(|v| (v * display).round() / display), (&c.pixels, 1.0)),
                None => (window_pts, css_pos, (p.detail.pixels.as_ref().unwrap_or(px), OPACITY)),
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
        p.web.set_hidden(!active(s) || p.centered || shown || s.edit.placement.window_layer.get()
            || s.tab().is_some_and(|t| !t.view.layout.rotation.is_zero())
            || (s.tab().and_then(|t| t.doc.as_ref()).is_some_and(|doc| doc.has_media_on_page(page)) && crate::media::enabled()));
    }
}

pub(super) fn overlay(s: &App, page: usize) -> Option<El> {
    let p = s.edit.placement.preview.as_ref().filter(|p| p.page == Some(page) && !p.centered && active(s))?;
    #[cfg(target_arch = "wasm32")]
    if p.web.visible() && s.tab().is_none_or(|t| t.view.layout.rotation.is_zero()) {
        return None;
    }
    let (px, _) = p.image.as_ref()?;
    let px = p.detail.pixels.as_ref().unwrap_or(px);
    Some(el().key("placement-preview").absolute(0.0, 0.0).live_rect(&p.rect).pixels(px).opacity(OPACITY))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::edit::markup::{self, Tool};
    use crate::edit::stamping::Which;
    use crate::tab::Tab;
    use reader_core::Document;
    use reader_ops::edit::annots;
    use reader_ops::edit::sign::{Ink, Signature};
    use reader_ops::edit::stamps::Standard;
    use rune::{Key, KeyEvent, Mods};
    use std::sync::Arc;

    fn rotated_pdf(rotations: &[i32]) -> Vec<u8> {
        let mut out = b"%PDF-1.7\n".to_vec();
        let kids: Vec<String> = (0..rotations.len()).map(|i| format!("{} 0 R", i + 3)).collect();
        let mut objs = vec![
            "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
            format!("<< /Type /Pages /Kids [{}] /Count {} >>", kids.join(" "), rotations.len()),
        ];
        for &rot in rotations {
            objs.push(format!("<< /Type /Page /Parent 2 0 R /MediaBox [0 0 400 600] /Rotate {rot} >>"));
        }
        let mut offs = Vec::new();
        for (i, o) in objs.iter().enumerate() {
            offs.push(out.len());
            out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
        }
        let xref = out.len();
        out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f \n", objs.len() + 1).as_bytes());
        for off in offs {
            out.extend_from_slice(format!("{off:010} 00000 n \n").as_bytes());
        }
        out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{xref}\n%%EOF\n", objs.len() + 1).as_bytes());
        out
    }

    fn sample_sig() -> Signature {
        Signature {
            ink: Ink::Strokes { strokes: vec![vec![[4.0, 28.0], [60.0, 6.0], [116.0, 26.0]]], width: 2.5 },
            size: [120.0, 36.0],
            color: [0.1, 0.1, 0.1],
        }
    }

    fn app_with_pdf(bytes: Vec<u8>, viewport: [f32; 2], zoom: f32, scale: f32) -> App {
        let doc = Document::from_bytes(bytes, None).expect("open pdf");
        let sizes = Arc::new(doc.page_sizes_quick(&[]).0);
        let mut s = crate::app::init_headless();
        s.sidebar = false;
        (s.viewport, s.canvas, s.scale) = (viewport, viewport, scale);
        let mut tab = Tab::new(1, "placement.pdf".into());
        tab.doc = Some(doc);
        tab.view.layout = crate::layout::Layout::new(sizes, zoom, viewport, scale);
        (tab.view.placed, tab.view.viewport) = (true, viewport);
        tab.view.apply_scroll(viewport, scale);
        s.tabs = vec![tab];
        s.active = 0;
        s
    }

    fn pane_view(s: &App, _: &mut rune::Cx<App>) -> El {
        let k = crate::chrome::kit(false);
        rune_kit::root(rune::col().w_full().h_full().child(crate::viewer::pane(s, k, false, None)), Vec::new())
    }

    fn runtime(s: App, viewport: [f32; 2], scale: f32) -> rune::Runtime<App> {
        let mut rt = rune::Runtime::new(s, pane_view, (viewport[0], viewport[1]), rune::Env::new(false, scale));
        rt.on_key = Some(crate::keymap::after);
        rt.hooks.on_key_capture = Some(crate::keymap::dispatch);
        rt.frame(0.0);
        rt
    }

    fn assert_rect_close(got: [f64; 4], want: [f64; 4], tol: f64, label: &str) {
        for i in 0..4 {
            assert!((got[i] - want[i]).abs() <= tol, "{label}: axis {i}: got {got:?}, want {want:?}");
        }
    }

    #[test]
    fn preview_matches_placed_bounds_on_normal_and_rotated_pages() {
        let viewport = [1400.0, 1400.0];
        let cases = [
            (0, 0.5, 1.0, false, true),
            (0, 1.0, 1.0, false, false),
            (0, 2.0, 2.0, true, false),
            (90, 1.0, 2.0, false, true),
            (90, 2.0, 1.0, true, true),
            (180, 1.0, 1.0, true, true),
            (270, 2.0, 2.0, false, true),
        ];
        for (rot, zoom, scale, is_stamp, edge) in cases {
            let page_size = if rot % 180 == 0 { Size { w: 400.0, h: 600.0 } } else { Size { w: 600.0, h: 400.0 } };
            let page_pt = if edge { [8.0, page_size.h - 6.0] } else { [page_size.w * 0.5, page_size.h * 0.5] };
            let mut s = app_with_pdf(rotated_pdf(&[rot]), viewport, zoom, scale);
            if is_stamp {
                s.edit.sp.placing = Some(Which::Standard(Standard::Approved));
            } else {
                sign::arm_for_test(&mut s, sample_sig());
            }
            let mut rt = runtime(s, viewport, scale);
            let (vx, vy) = {
                let v = &rt.state.tab().unwrap().view;
                let w = v.layout.to_view(0, Point::new(page_pt[0], page_pt[1]));
                (w.x - v.scroll[0], w.y - v.scroll[1])
            };
            rt.pointer_move(vx, vy);
            rt.frame(1.0 / 60.0);

            let label = format!("rot={rot} zoom={zoom} scale={scale} stamp={is_stamp} edge={edge}");
            let shown_overlay = overlay(&rt.state, 0).is_some();
            let preview_rect = if shown_overlay {
                assert_eq!(cursor(&rt.state), Some(Cursor::Default), "{label}");
                let [rx, ry, rw, rh] = rt.state.edit.placement.preview.as_ref().unwrap().rect.get();
                let z = zoom as f64;
                Some([rx as f64 / z, ry as f64 / z, (rx + rw) as f64 / z, (ry + rh) as f64 / z])
            } else {
                assert!(!edge, "{label}: edge preview must clamp as an overlay");
                assert!(matches!(cursor(&rt.state), Some(Cursor::Image(_))), "{label}");
                None
            };

            // Moving an overlay at the same zoom stays live-only (no view rebuild).
            if edge {
                let mut tx = Tx { live_only: true, ..Tx::default() };
                hover(&mut rt.state, Some(Point::new(vx + 1.0, vy)), &mut tx);
                assert!(tx.live_only, "{label}: overlay move should stay live-only");
                hover(&mut rt.state, Some(Point::new(vx, vy)), &mut tx);
            }

            rt.pointer_down(vx, vy);
            rt.pointer_up(vx, vy);
            rt.frame(1.0 / 60.0);
            assert!(!active(&rt.state) && overlay(&rt.state, 0).is_none(), "{label}");
            let doc = &rt.state.tab().unwrap().edit.editor.as_ref().unwrap().doc;
            let placed: Vec<_> = annots::list(doc, 0).unwrap().into_iter().filter(|a| a.subtype == "Stamp").collect();
            assert_eq!(placed.len(), 1, "{label}");
            if let Some(got) = preview_rect {
                assert_rect_close(got, placed[0].rect, 1e-3, &label);
            }
        }
    }

    #[test]
    fn cursor_uses_window_points_and_display_scale_under_text_scale() {
        // At 150% text scale on a 1x display, Rune zooms the UI so `s.scale == 1.5` while
        // `display_scale() == 1.0`. A 120×36 pt signature at zoom 1/1.5 stays 120×36 window pt.
        let (text_scale, display) = (1.5_f32, 1.0_f32);
        let zoom = 1.0 / text_scale;
        let mut s = app_with_pdf(rotated_pdf(&[0]), [800.0, 800.0], zoom, display * text_scale);
        s.text_scale = text_scale;
        s.observed_text_scale.set(text_scale);
        sign::arm_for_test(&mut s, sample_sig());
        let at = {
            let v = &s.tab().unwrap().view;
            let w = v.layout.to_view(0, Point::new(200.0, 300.0));
            Point::new(w.x - v.scroll[0], w.y - v.scroll[1])
        };
        let mut tx = Tx::default();
        hover(&mut s, Some(at), &mut tx);
        assert!(matches!(cursor(&s), Some(Cursor::Image(_))));
        let (window_pts, stored_display) = s.edit.placement.preview.as_ref().unwrap().cursor_scale.unwrap();
        assert!((stored_display - display).abs() < 1e-4);
        assert!((window_pts[0] - 120.0).abs() < 1e-3 && (window_pts[1] - 36.0).abs() < 1e-3, "got {window_pts:?}");
        let (cw, ch, density) = cursor_size(window_pts, stored_display).unwrap();
        let want_density = if cfg!(target_os = "macos") { 2.0 } else { display };
        assert!((density - want_density).abs() < 1e-4);
        assert_eq!((cw, ch), ((120.0 * want_density).round() as u32, (36.0 * want_density).round() as u32));
    }

    #[test]
    fn preview_clears_on_leave_gutter_esc_tool_switch_and_measure() {
        let viewport = [1000.0, 800.0];
        let mut s = app_with_pdf(rotated_pdf(&[0]), viewport, 2.0, 1.0);
        sign::arm_for_test(&mut s, sample_sig());
        let mut rt = runtime(s, viewport, 1.0);
        let (on_page, in_gutter) = {
            let v = &rt.state.tab().unwrap().view;
            let r = v.layout.page_rect(0);
            assert!(r.x0 > 10.0, "expected left gutter");
            ((r.x0 + 10.0 - v.scroll[0], r.y0 + 10.0 - v.scroll[1]), (2.0, r.y0 + 10.0 - v.scroll[1]))
        };

        // Hover on page shows overlay; moving into gutter hides it; pressing in gutter does not place.
        rt.pointer_move(on_page.0, on_page.1);
        rt.frame(1.0 / 60.0);
        assert!(overlay(&rt.state, 0).is_some());

        rt.pointer_move(in_gutter.0, in_gutter.1);
        rt.frame(1.0 / 60.0);
        assert!(overlay(&rt.state, 0).is_none());
        assert_eq!(cursor(&rt.state), Some(Cursor::Default));

        rt.pointer_down(in_gutter.0, in_gutter.1);
        rt.pointer_move(on_page.0, on_page.1);
        rt.pointer_up(on_page.0, on_page.1);
        rt.frame(1.0 / 60.0);
        assert!(active(&rt.state), "gutter press must keep placement armed");
        assert!(rt.state.tab().unwrap().edit.editor.is_none(), "gutter press must not place");

        // Pointer leave clears the visible preview.
        let mut tx = Tx::default();
        hover(&mut rt.state, Some(Point::new(on_page.0, on_page.1)), &mut tx);
        assert!(overlay(&rt.state, 0).is_some());
        hover(&mut rt.state, None, &mut tx);
        assert!(overlay(&rt.state, 0).is_none());
        assert_eq!(cursor(&rt.state), Some(Cursor::Default));

        // Esc cancels placement and drops the preview immediately.
        hover(&mut rt.state, Some(Point::new(on_page.0, on_page.1)), &mut tx);
        assert!(overlay(&rt.state, 0).is_some());
        rt.key(KeyEvent { key: Key::Escape, mods: Mods::default() });
        rt.frame(1.0 / 60.0);
        assert!(!active(&rt.state));
        assert!(rt.state.edit.placement.preview.is_none());
        assert!(overlay(&rt.state, 0).is_none());

        // Tool switch clears placement and preview.
        rt.update(|s, tx| {
            s.edit.sp.placing = Some(Which::Standard(Standard::Approved));
            hover(s, Some(Point::new(on_page.0, on_page.1)), tx);
            assert!(overlay(s, 0).is_some());
            markup::set_tool(s, Tool::Ink);
        });
        assert!(!active(&rt.state));
        assert!(rt.state.edit.placement.preview.is_none());

        // Measure takes precedence over placement; starting Sign closes Measure.
        rt.update(|s, tx| {
            s.edit.sp.placing = Some(Which::Standard(Standard::Approved));
            s.edit.ms.on = true;
            assert!(!active(s));
            hover(s, Some(Point::new(on_page.0, on_page.1)), tx);
            assert!(overlay(s, 0).is_none());
            sign::arm_for_test(s, sample_sig());
            assert!(!s.edit.ms.on);
            assert!(active(s));
        });
    }

    #[cfg(feature = "fs")]
    #[test]
    fn failed_details_preview_shows_placement_crosshair() {
        let viewport = [1000.0, 800.0];
        let mut s = app_with_pdf(rotated_pdf(&[0]), viewport, 1.0, 1.0);
        let details = reader_ops::edit::certificate::SignerDetails::for_preview(String::new(), "", "");
        sign::arm_details_for_test(&mut s, details);
        let at = {
            let v = &s.tab().unwrap().view;
            let w = v.layout.to_view(0, Point::new(200.0, 300.0));
            Point::new(w.x - v.scroll[0], w.y - v.scroll[1])
        };
        let mut tx = Tx::default();
        hover(&mut s, Some(at), &mut tx);
        let preview = s.edit.placement.preview.as_ref().expect("preview state");
        assert_eq!(preview.page, Some(0));
        assert!(preview.image.is_none(), "an empty signer name must not draw a preview");
        assert_eq!(cursor(&s), Some(Cursor::Crosshair));
    }

    #[test]
    fn empty_and_non_document_tabs_do_not_panic() {
        let mut tx = Tx::default();
        // No tabs at all.
        let mut s = crate::app::init_headless();
        s.tabs.clear();
        (s.viewport, s.canvas, s.scale) = ([800.0, 600.0], [800.0, 600.0], 1.0);
        s.edit.sp.placing = Some(Which::Standard(Standard::Approved));
        hover(&mut s, Some(Point::new(200.0, 200.0)), &mut tx);
        assert!(s.edit.placement.preview.is_none());
        assert!(overlay(&s, 0).is_none());
        assert_eq!(cursor(&s), Some(Cursor::Default));

        // Start tab.
        s.new_start_tab(None);
        hover(&mut s, Some(Point::new(200.0, 200.0)), &mut tx);
        assert!(s.edit.placement.preview.is_none());

        // Loading tab (doc is None, empty layout).
        s.tabs = vec![Tab::new(2, "loading.pdf".into())];
        s.active = 0;
        hover(&mut s, Some(Point::new(200.0, 200.0)), &mut tx);
        assert!(s.edit.placement.preview.is_none());

        // Error tab with a non-empty layout left behind, and zero-zoom tab.
        let mut s = app_with_pdf(rotated_pdf(&[0]), [800.0, 600.0], 1.0, 1.0);
        s.edit.sp.placing = Some(Which::Standard(Standard::Approved));
        s.tab_mut().unwrap().error = Some("broken".into());
        hover(&mut s, Some(Point::new(400.0, 300.0)), &mut tx);
        assert!(s.edit.placement.preview.is_none());

        s.tab_mut().unwrap().error = None;
        s.tab_mut().unwrap().view.layout.zoom = 0.0;
        hover(&mut s, Some(Point::new(400.0, 300.0)), &mut tx);
        assert!(s.edit.placement.preview.is_none());
    }
}
