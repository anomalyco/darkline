//! Shared Rune element builders for PDF pages and overlay scrollbars, used directly by both
//! [`crate::PdfView`] and host applications such as the desktop reader.

use crate::theme::PdfViewTheme;
use crate::tiles::{Shown, preview_key, solid_color};
use crate::view::{BAR_W, BAR_W_HOT, Search, View};
use reader_core::{Document, PageRenderer, Rect, TileKey, TileKind};
use rune::{Color, El, Pixels, Spring, el};
use std::collections::HashMap;

/// Place an element at an absolute rectangle inside its parent.
pub fn place(e: El, r: Rect) -> El {
    e.absolute(r.x0, r.y0).size(r.width(), r.height())
}

/// Scale a PDF page-space rectangle to view points at `zoom`.
pub fn scale_rect(r: &Rect, z: f32) -> Rect {
    Rect::new(r.x0 * z, r.y0 * z, r.x1 * z, r.y1 * z)
}

/// Draw a [`Shown`] tile or preview as pixels or a solid fill.
pub fn show(e: El, s: &Shown) -> El {
    match &s.px {
        Some(px) => e.pixels(px),
        None => e.fill(s.solid),
    }
}

/// One bitmap tile placed on its page at the current zoom.
pub fn bitmap(key: &TileKey, s: &Shown, zoom: f32) -> El {
    bitmap_lensed(key, s, zoom, None)
}

fn bitmap_lensed(key: &TileKey, s: &Shown, zoom: f32, lens: Option<LensDraw<'_>>) -> El {
    let k = zoom / key.scale();
    // Layer generation is part of the key so new tiles paint over old ones during layer toggles.
    let name = match key.kind {
        TileKind::Tile { col, row } => format!("t{}-{col}-{row}-{}", key.scale_q, key.layers),
        TileKind::Preview => "preview".into(),
    };
    let e = el().key(name).absolute(s.x as f32 * k, s.y as f32 * k).size(s.w as f32 * k, s.h as f32 * k);
    show_lensed(e, key, s, lens)
}

/// A CPU page filter (the desktop host's fallback for a page lens when the GPU scene is absent).
pub trait PageLens {
    /// Filter one bitmap tile or preview, or return None to draw it unchanged.
    fn pixels(&self, px: &Pixels, tile: &LensTile<'_>) -> Option<Pixels>;
    /// Filter a solid tile: a fill colour, or pixels where the filter varies across the tile.
    fn solid(&self, color: Color, tile: &LensTile<'_>) -> Option<LensSolid>;
}

/// The filtered form of a solid tile.
pub enum LensSolid {
    Fill(Color),
    Pixels(Pixels),
}

/// Context for one tile or preview the CPU page filter sees.
pub struct LensTile<'a> {
    pub page: usize,
    pub key: &'a TileKey,
    pub shown: &'a Shown,
    pub view: &'a View,
    pub dpr: f32,
}

#[derive(Clone, Copy)]
struct LensDraw<'a> {
    lens: &'a dyn PageLens,
    page: usize,
    view: &'a View,
    dpr: f32,
}

fn show_lensed(e: El, key: &TileKey, s: &Shown, lens: Option<LensDraw<'_>>) -> El {
    // Rasterized page previews and tiles are purely visual; page semantics live in the a11y overlay.
    let e = e.a11y_hidden();
    if let Some(draw) = lens {
        let tile = LensTile {
            page: draw.page,
            key,
            shown: s,
            view: draw.view,
            dpr: draw.dpr,
        };
        match &s.px {
            Some(px) => {
                if let Some(px) = draw.lens.pixels(px, &tile) {
                    return e.pixels(&px);
                }
                return e.pixels(px);
            }
            None => {
                if let Some(out) = draw.lens.solid(s.solid, &tile) {
                    return match out {
                        LensSolid::Fill(color) => e.fill(color),
                        LensSolid::Pixels(px) => e.pixels(&px),
                    };
                }
            }
        }
    }
    show(e, s)
}

/// Apply [`PdfViewTheme`] paper border and drop shadow to a page element.
pub fn apply_theme_elevation(mut e: El, theme: &PdfViewTheme) -> El {
    if let Some(border) = theme.page_border {
        e = e.border(1.0, border);
    }
    if let Some(shadow) = theme.page_shadow {
        e = e.shadow(shadow.y, shadow.blur, shadow.color);
    }
    e
}

/// Borrowed inputs for rendering one page element.
pub struct PageLayer<'a> {
    pub doc: Option<&'a Document>,
    pub view: &'a View,
    pub page: usize,
    pub scale: f32,
    pub tiles: &'a HashMap<TileKey, Shown>,
    pub renderer: &'a PageRenderer,
    pub gpu: Option<&'a crate::gpu::Scenes>,
    pub search: &'a Search,
    pub theme: &'a PdfViewTheme,
}

// An accent picked for white paper can be nearly black. Lift it on dark paper
// and cap opacity so the light text still reads through the highlight.
fn night_highlight(c: Color, paper: Color) -> Color {
    let ink = if c.luminance() < 0.25 { c.mix(Color::WHITE, 0.25) } else { c };
    rune::theme::for_blend(ink.alpha(c.a.min(0.35)), paper)
}

/// Render page `ctx.page` with paper background, layout flip animation, preview/failed fallback,
/// sorted CPU tiles, optional GPU effect slot, search hit highlights, and text selection.
///
/// Host apps can customize the page container's elevation (`decorate_root`) and inject page-local
/// overlays before (`before_highlights`) and after (`after_highlights`) search/selection highlights
/// without duplicating page rendering logic.
pub fn page_el(
    ctx: &PageLayer<'_>,
    decorate_root: impl FnOnce(El) -> El,
    before_highlights: impl FnOnce(El) -> El,
    after_highlights: impl FnOnce(El) -> El,
) -> El {
    page_el_with_lens(ctx, None, decorate_root, before_highlights, after_highlights)
}

/// Like [`page_el`], with an optional CPU filter for pages whose GPU scene is not ready.
pub fn page_el_with_lens(
    ctx: &PageLayer<'_>,
    lens: Option<&dyn PageLens>,
    decorate_root: impl FnOnce(El) -> El,
    before_highlights: impl FnOnce(El) -> El,
    after_highlights: impl FnOnce(El) -> El,
) -> El {
    let v = ctx.view;
    let draw_lens = lens.map(|lens| LensDraw { lens, page: ctx.page, view: v, dpr: ctx.scale });
    let l = &v.layout;
    let i = ctx.page;
    let r = l.page_rect(i);
    let z = l.zoom;
    let grid = l.arrange.grid();
    let dark_page = v.page_theme.is_dark();
    let paper = if !v.page_theme.is_original() { solid_color(Some(v.page_theme.paper())) } else { ctx.theme.paper_bg };
    let mut e = decorate_root(el().key(format!("page-{i}")).absolute(r.x0, r.y0 - v.origin_y).size(r.width(), r.height()).fill(paper).motion(Spring::NONE));
    if let Some(border) = ctx.theme.page_border {
        e = e.border(1.0, border);
    }
    // Moving to a new layout: from where it was drawn, on the render thread.
    if let Some(f) = v.flip(i) {
        e = e.origin(0.0, 0.0).live_offset(f.offset.smooth(f.spring)).live_scale(f.scale.smooth(f.spring)).live_opacity(f.opacity.smooth(f.spring));
    }
    let Some(doc) = ctx.doc else { return e };
    let id = doc.id();
    let generation = doc.layer_generation();
    let pk = preview_key(l, id, i, generation).with_theme(v.page_theme);
    let preview = ctx.tiles.get(&pk).map(|s| (&pk, s)).or_else(|| {
        ctx.tiles
            .iter()
            .filter(|(k, _)| k.doc == id && k.theme == v.page_theme && k.page as usize == i && k.kind == TileKind::Preview)
            .max_by_key(|(k, _)| (k.layers, k.scale_q))
    });
    if let Some((k, s)) = preview {
        let el = el().absolute(0.0, 0.0).size(r.width(), r.height());
        e = e.child(show_lensed(el, k, s, draw_lens));
    } else if ctx.renderer.failed(&pk) {
        let mut msg = rune::text(ctx.theme.page_failed_label.clone()).color(if dark_page { Color::srgb(0xbcbcc2) } else { ctx.theme.muted_text });
        if let Some(font) = ctx.theme.ui_font {
            msg = msg.font(font);
        }
        e = e.child(el().key("failed").absolute(0.0, 0.0).size(r.width(), r.height()).center().child(msg));
    }
    // A page leaving the view goes on its preview: no tiles or GPU scene for its way off.
    if v.flip(i).is_some_and(|f| f.leaving) {
        return e;
    }
    let current_q = TileKey::quantize(z * ctx.scale);
    let mut tiles: Vec<(&TileKey, &Shown)> = if grid {
        Vec::new()
    } else {
        ctx.tiles.iter().filter(|(k, _)| k.doc == id && k.theme == v.page_theme && k.page as usize == i && matches!(k.kind, TileKind::Tile { .. })).collect()
    };
    tiles.sort_by_key(|(k, _)| {
        (k.layers == generation, k.scale_q == current_q, match k.kind {
            TileKind::Tile { col, row } => (row, col),
            TileKind::Preview => (0, 0),
        })
    });
    for (k, s) in tiles {
        e = e.child(bitmap_lensed(k, s, z, draw_lens));
    }
    // The GPU draws the page here once its scene is ready (over the preview); not in the grid.
    if !grid
        && let Some(g) = ctx.gpu
        && g.has_themed(id, i, v.page_theme)
    {
        e = e.child(crate::gpu::effect_themed(id, i, v.page_theme).key("gpu").absolute(0.0, 0.0).size(r.width(), r.height()));
    }
    e = before_highlights(e);
    // Search hits, then text selection.
    for (n, h) in ctx.search.hits_on(i).iter().enumerate() {
        let current = ctx.search.current == Some((i, n));
        let color = if current { ctx.theme.search_current } else { ctx.theme.search_hit };
        let color = if dark_page { night_highlight(color, paper) } else { color };
        for rect in &h.rects {
            let mark = place(el(), scale_rect(rect, z).inflate(1.0, 1.0)).fill(color).radius(2.0);
            e = e.child(if dark_page && current { mark.border(1.0, color.alpha(0.85)) } else { mark });
        }
    }
    if let Some(sel) = &v.selection
        && let Ok(tp) = doc.text_page(i)
        && let Some(range) = sel.page_range(i, tp.chars.len())
    {
        let color = if dark_page { night_highlight(ctx.theme.selection, paper) } else { ctx.theme.selection };
        for rect in tp.range_rects(range) {
            e = e.child(place(el(), scale_rect(&rect, z)).fill(color));
        }
    }
    after_highlights(e)
}

/// Overlay scroll bars for `v`, driven by `v.bars` and `v.bars_shown` live values.
pub fn scroll_bars_el(v: &View, theme: &PdfViewTheme) -> El {
    let always = !rune::system_scroll_bars().is_overlay(rune::system_scroller_overlay());
    let thumb = |i: usize| {
        let a = 1 - i;
        let hot = v.bar_hover == Some(a) || v.bar_press.is_some_and(|(p, _)| p == a);
        let (w, fill) = if hot { (BAR_W_HOT, theme.scrollbar_hot) } else { (BAR_W, theme.scrollbar) };
        let e = el().key(if i == 0 { "bar-y" } else { "bar-x" }).absolute(0.0, 0.0).live_rect(&v.bars[i]).radius(w * 0.5).fill(fill).border(1.0, theme.scrollbar_border);
        if always { e } else { e.live_opacity(v.bars_shown.smooth(Spring::new(0.2, 0.0))) }
    };
    el().key("bars").pin(Some(0.0), Some(0.0), Some(0.0), Some(0.0)).child(thumb(0)).child(thumb(1))
}

/// Optional grid page number and focus/search rings for standalone grid mode.
pub fn grid_marks_el(v: &View, search: &Search, i: usize, r: Rect, theme: &PdfViewTheme, e: El) -> El {
    let current = v.vis.current == i;
    let hit = search.current.is_some_and(|(p, _)| p == i);
    let mut txt = rune::text((i + 1).to_string()).color(if current { theme.primary_text } else { theme.muted_text });
    if let Some(font) = theme.ui_font {
        txt = txt.font(font);
    }
    let label = rune::row().absolute(-6.0, r.height() + 3.0).w(r.width() + 12.0).justify_center().child(txt);
    let mut e = e.child(label);
    if hit || current {
        e = e.child(el().absolute(-4.0, -4.0).size(r.width() + 8.0, r.height() + 8.0).radius(4.0).border(2.0, if hit { theme.accent } else { theme.focus_ring }));
    }
    e
}

/// Default empty-state surface colour for a viewport with or without a document.
pub fn viewport_bg(has_doc: bool, theme: &PdfViewTheme) -> Color {
    if has_doc { theme.canvas_bg } else { theme.empty_bg }
}