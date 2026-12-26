//! Keep the document canvas still while a large impression follows the pointer.

use super::{App, Pixels};
use crate::split;
use reader_core::Rect;
use wasm_bindgen::{Clamped, JsCast};
use web_sys::{CanvasRenderingContext2d, CssStyleDeclaration, HtmlCanvasElement, HtmlElement, ImageData};

pub(super) fn cursor_size([width, height]: [f32; 2], scale: f32) -> Option<(u32, u32, f32)> {
    // The 128 px browser limit applies to the CSS size. Rune's image-set can
    // supply twice as many pixels without changing the impression's footprint.
    if width.max(height) > 128.0 || width.min(height) < 2.0 {
        return None;
    }
    let mouse = web_sys::window()?.match_media("(hover: hover) and (pointer: fine)").ok()??;
    if !mouse.matches() || !web_sys::css::supports_with_value("cursor", "image-set(url(blob:cursor) 2x) 0 0, auto").ok()? {
        return None;
    }
    let density = if scale > 1.0 { 2.0 } else { 1.0 };
    Some((width.round() as u32 * density as u32, height.round() as u32 * density as u32, density))
}

// The placement hint is 24 pt tall and inset by 12 pt.
pub(super) const HINT_ROW: f32 = 36.0;

pub(super) struct View {
    viewport: [f32; 4],
    // Only the edge shared with the other pane can cover the divider.
    clear: Rect,
}

/// Converts the focused pane's Rune view-point frame into CSS pixels by `text_scale`.
pub(super) fn view(s: &App, text_scale: f32) -> View {
    let [mut x, mut y] = s.canvas_at;
    let [w, h] = s.viewport;
    let pane = s.split.as_ref().filter(|_| split::two(s)).map(|sp| {
        let mirrored = !sp.stacked && crate::i18n::direction() == rune::Direction::Rtl;
        (sp.stacked, sp.focus ^ usize::from(mirrored))
    });
    if let Some((_, 1)) = pane {
        // The right or bottom pane ends at the canvas's bottom right.
        x += s.canvas[0] - w;
        y += s.canvas[1] - h;
    } else if split::shown(s) {
        y += split::HEADER;
    }
    let half = split::BUTTON * 0.5;
    let mut clear = Rect::new(f32::MIN, f32::MIN, f32::MAX, f32::MAX);
    match pane {
        Some((false, 0)) => clear.x1 = (w - half) * text_scale,
        Some((false, 1)) => clear.x0 = half * text_scale,
        Some((true, 0)) => clear.y1 = (h - half) * text_scale,
        _ => {} // The bottom pane's header already clears the divider.
    }
    View { viewport: [x * text_scale, y * text_scale, w * text_scale, h * text_scale], clear }
}

#[derive(Default)]
pub(super) struct Overlay {
    layer: Option<(HtmlElement, CssStyleDeclaration)>,
    near_divider: bool,
    position: Option<[f32; 2]>,
    viewport: [f32; 4],
    size: [f32; 2],
}

impl Overlay {
    pub(super) fn set_hidden(&self, hidden: bool) {
        let hidden = hidden || self.near_divider;
        if let Some((clip, _)) = &self.layer && clip.hidden() != hidden {
            clip.set_hidden(hidden);
        }
    }

    pub(super) fn visible(&self) -> bool {
        self.layer.as_ref().is_some_and(|(clip, _)| !clip.hidden())
    }

    pub(super) fn update(&mut self, view: View, size: [f32; 2], position: [f32; 2], source: (&Pixels, f32)) -> bool {
        // Keep the canvas while the system cursor takes over between page edges.
        if self.position.is_none() {
            self.layer = mount(source);
        }
        let View { viewport, clear } = view;
        let [x, y, w, h] = viewport;
        if let Some((clip, style)) = &self.layer
            && (self.position.is_none() || self.viewport != viewport || self.size != size)
        {
            clip.style().set_css_text(&format!(
                "position:fixed;pointer-events:none;overflow:hidden;z-index:1;left:{x}px;top:{y}px;width:{w}px;height:{h}px"
            ));
            let _ = style.set_property("width", &format!("{}px", size[0]));
            let _ = style.set_property("height", &format!("{}px", size[1]));
        }
        (self.viewport, self.size) = (viewport, size);
        let [x, y] = position;
        if self.position.replace(position) != Some(position) && let Some((_, style)) = &self.layer {
            let _ = style.set_property("transform", &format!("translate3d({x}px,{y}px,0)"));
        }
        // Let Rune draw beneath the divider when the impression touches it.
        let near = x <= clear.x0 || y <= clear.y0 || x + size[0] >= clear.x1 || y + size[1] >= clear.y1;
        std::mem::replace(&mut self.near_divider, near) != near
    }
}

impl Drop for Overlay {
    fn drop(&mut self) {
        if let Some((clip, _)) = &self.layer {
            clip.remove();
        }
    }
}

fn mount((px, opacity): (&Pixels, f32)) -> Option<(HtmlElement, CssStyleDeclaration)> {
    let doc = web_sys::window()?.document()?;
    let clip = doc.create_element("div").ok()?.dyn_into::<HtmlElement>().ok()?;
    clip.set_attribute("aria-hidden", "true").ok()?;
    let canvas = doc.create_element("canvas").ok()?.dyn_into::<HtmlCanvasElement>().ok()?;
    px.with_rgba(|w, h, rgba| {
        canvas.set_width(w);
        canvas.set_height(h);
        let ctx = canvas.get_context("2d").ok()??.dyn_into::<CanvasRenderingContext2d>().ok()?;
        let image = ImageData::new_with_u8_clamped_array_and_sh(Clamped(rgba), w, h).ok()?;
        ctx.put_image_data(&image, 0.0, 0.0).ok()
    })??;
    let style = canvas.style();
    style.set_css_text(&format!("position:absolute;left:0;top:0;opacity:{opacity};will-change:transform"));
    clip.append_child(&canvas).ok()?;
    doc.body()?.append_child(&clip).ok()?;
    Some((clip, style))
}
