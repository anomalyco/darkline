#![forbid(unsafe_code)]
//! The EPUB format plugin: native reflowable and fixed-layout EPUB through `reader-format-epub`.

use crate::a11y::{
    self, PageSemantics, SemanticNode, SemanticRole as CoreSemanticRole, SemanticSource, MAX_DEPTH, MAX_NODES_PER_PAGE,
};
use crate::backend::{Backend, DocInfo, FontInfo, PageContent, Rasterizer, RawGlyph};
use crate::display::{ListOptions, PageList, PageListBuilder};
use crate::error::{Error, ErrorKind, Result};
use crate::format::{
    DocLocation, DocSource, FormatCapabilities, FormatId, FormatMeta, FormatPlugin, NotePreview, OpenOptions, PaginationMode,
    PaginationState, ReflowAlign, ReflowFont, ReflowOptions, SharedBytes,
};
use crate::geom::{Quad, Rect, Size};
use crate::outline::{LinkTarget, OutlineItem, PageLink};
use crate::render::{Bitmap, CancelToken, PageTheme, RenderRequest};
use crate::text::TextSource;
use reader_format_epub::{
    ChapterLayout, DrawCmd, EpubBook, EpubLayout, FillRule as EpubFillRule, FontFace, FontProvider, GenericFamily,
    Gradient as EpubGradient, LayoutAlign, LayoutFont, LayoutOptions, LineCap as EpubLineCap, LineJoin as EpubLineJoin,
    Paint as EpubPaint, PageLayout, PageProgression, PaginationMode as EpubPaginationMode,
    PaginationState as EpubPaginationState, SemanticRole as EpubSemanticRole, StrokeStyle as EpubStrokeStyle,
};
use std::collections::HashSet;
use std::sync::{Arc, Mutex, OnceLock};
use vello_cpu::color::{AlphaColor, DynamicColor, Srgb};
use vello_cpu::kurbo::{Affine, Cap, Join, Stroke};
use vello_cpu::peniko::{self, ColorStop, Fill};
use vello_cpu::PaintType;

const LIST_MAX_BYTES: usize = 64 << 20;
const LIST_CACHE_LEN: usize = 4;

static META: FormatMeta = FormatMeta {
    id: FormatId::Epub,
    settings_id: "epub",
    display_name: "EPUB",
    extensions: &["epub"],
    mime_types: &["application/epub+zip"],
    ut_types: &["org.idpf.epub-container"],
    capabilities: FormatCapabilities::REFLOWABLE
        .union(FormatCapabilities::FIXED_PAGE)
        .union(FormatCapabilities::TEXT)
        .union(FormatCapabilities::OUTLINE)
        .union(FormatCapabilities::LINKS)
        .union(FormatCapabilities::DISPLAY_LIST)
        .union(FormatCapabilities::CONVERT_TO_PDF),
};

const EPUB_TEXT_CAPS: FormatCapabilities = FormatCapabilities::TEXT
    .union(FormatCapabilities::OUTLINE)
    .union(FormatCapabilities::LINKS)
    .union(FormatCapabilities::DISPLAY_LIST)
    .union(FormatCapabilities::CONVERT_TO_PDF);

/// The plugin for the EPUB format.
pub struct EpubFormatPlugin;

impl EpubFormatPlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Default for EpubFormatPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl FormatPlugin for EpubFormatPlugin {
    fn meta(&self) -> &'static FormatMeta {
        &META
    }

    fn probe(&self, bytes: &[u8], ext: Option<&str>) -> u8 {
        reader_format_epub::probe(bytes, ext)
    }

    fn open(&self, source: DocSource, opts: &OpenOptions) -> Result<Box<dyn Backend>> {
        let token = opts.cancel.clone();
        let is_cancelled = move || token.as_ref().is_some_and(CancelToken::is_cancelled);
        if is_cancelled() {
            return Err(Error::cancelled());
        }
        let cancel_fn: reader_format_epub::CancelFn<'_> = &is_cancelled;
        let data = source.shared();
        let book = EpubBook::open(data.clone(), reader_format_epub::Limits::for_target(), Arc::new(CoreFontProvider), Some(cancel_fn))
            .map_err(map_error)?;
        let layout_opts = layout_options(opts);
        let layout = book.layout(&layout_opts, Some(cancel_fn)).map_err(map_error)?;
        let reflow_opts = reflow_options_from_layout(&layout_opts);
        Ok(Box::new(EpubBackend::new(data, layout, reflow_opts)))
    }
}

fn map_error(err: reader_format_epub::Error) -> Error {
    use reader_format_epub::Error as E;
    match err {
        E::DrmProtected(scheme) => Error::drm_protected(format!("EPUB is protected by DRM ({scheme})")),
        E::Cancelled => Error::cancelled(),
        e @ (E::Invalid(_) | E::Limit(_)) => Error::invalid_document(FormatId::Epub, e),
        e @ E::Unsupported(_) => Error::new(ErrorKind::Unsupported, e.to_string()),
    }
}

fn layout_from_reflow(r: &ReflowOptions) -> LayoutOptions {
    LayoutOptions {
        page_width_pt: r.page_width_pt,
        page_height_pt: r.page_height_pt,
        font: match &r.font {
            ReflowFont::Publisher => LayoutFont::Publisher,
            ReflowFont::Serif => LayoutFont::Serif,
            ReflowFont::Sans => LayoutFont::Sans,
            ReflowFont::Mono => LayoutFont::Mono,
            ReflowFont::Named(name) => LayoutFont::Named(name.clone()),
        },
        font_size_pt: r.font_size_pt,
        line_height: r.line_height,
        margin_horizontal_pt: r.margin_horizontal_pt,
        margin_vertical_pt: r.margin_vertical_pt,
        align: match r.align {
            ReflowAlign::Publisher => LayoutAlign::Publisher,
            ReflowAlign::Start => LayoutAlign::Start,
            ReflowAlign::Justify => LayoutAlign::Justify,
        },
        hyphenate: r.hyphenate,
        publisher_styles: r.publisher_styles,
        pagination: match r.pagination {
            PaginationMode::Paginated => EpubPaginationMode::Paginated,
            PaginationMode::ContinuousChapter => EpubPaginationMode::ContinuousChapter,
        },
        eager: r.eager,
    }
}

fn layout_options(opts: &OpenOptions) -> LayoutOptions {
    let mut out = opts.reflow.as_ref().map(layout_from_reflow).unwrap_or_default();
    out.eager |= opts.eager;
    out
}

fn reflow_options_from_layout(layout: &LayoutOptions) -> ReflowOptions {
    ReflowOptions {
        page_width_pt: layout.page_width_pt,
        page_height_pt: layout.page_height_pt,
        font: match &layout.font {
            LayoutFont::Publisher => ReflowFont::Publisher,
            LayoutFont::Serif => ReflowFont::Serif,
            LayoutFont::Sans => ReflowFont::Sans,
            LayoutFont::Mono => ReflowFont::Mono,
            LayoutFont::Named(name) => ReflowFont::Named(name.clone()),
        },
        font_size_pt: layout.font_size_pt,
        line_height: layout.line_height,
        margin_horizontal_pt: layout.margin_horizontal_pt,
        margin_vertical_pt: layout.margin_vertical_pt,
        align: match layout.align {
            LayoutAlign::Publisher => ReflowAlign::Publisher,
            LayoutAlign::Start => ReflowAlign::Start,
            LayoutAlign::Justify => ReflowAlign::Justify,
        },
        hyphenate: layout.hyphenate,
        publisher_styles: layout.publisher_styles,
        pagination: match layout.pagination {
            EpubPaginationMode::Paginated => PaginationMode::Paginated,
            EpubPaginationMode::ContinuousChapter => PaginationMode::ContinuousChapter,
        },
        eager: layout.eager,
    }
}

static GENERIC_CACHE: [OnceLock<Option<FontFace>>; 12] = [const { OnceLock::new() }; 12];

struct CoreFontProvider;

impl FontProvider for CoreFontProvider {
    fn family(&self, name: &str, bold: bool, italic: bool) -> Option<FontFace> {
        crate::fonts::family(name, bold, italic)
    }

    fn generic(&self, family: GenericFamily, bold: bool, italic: bool) -> Option<FontFace> {
        let base = match family {
            GenericFamily::Serif => 0,
            GenericFamily::Sans => 4,
            GenericFamily::Mono => 8,
        };
        let index = base + usize::from(bold) * 2 + usize::from(italic);
        GENERIC_CACHE[index].get_or_init(|| resolve_generic(family, bold, italic)).clone()
    }

    fn covering(&self, ch: char, script: [u8; 4], lang: Option<&str>) -> Option<FontFace> {
        if let Some(face) = crate::fonts::covering(ch, script, lang) {
            return Some(face);
        }
        use hayro_interpret::hayro_font::StandardFont;
        let preferred = if matches!(ch as u32, 0x2700..=0x27BF) { StandardFont::ZapfDingBats } else { StandardFont::Symbol };
        preferred
            .try_get_font_data()
            .or_else(|| StandardFont::ZapfDingBats.try_get_font_data())
            .or_else(|| StandardFont::Symbol.try_get_font_data())
    }
}

fn resolve_generic(family: GenericFamily, bold: bool, italic: bool) -> Option<FontFace> {
    const SERIF: [&str; 8] = [
        "Georgia",
        "Charter",
        "Iowan Old Style",
        "Palatino",
        "Noto Serif",
        "Liberation Serif",
        "DejaVu Serif",
        "Times New Roman",
    ];
    const SANS: [&str; 8] = [
        "Inter",
        "SF Pro Text",
        "Helvetica Neue",
        "Segoe UI",
        "Noto Sans",
        "Liberation Sans",
        "DejaVu Sans",
        "Arial",
    ];
    const MONO: [&str; 7] = [
        "SF Mono",
        "Menlo",
        "Consolas",
        "Noto Sans Mono",
        "Liberation Mono",
        "DejaVu Sans Mono",
        "Courier New",
    ];
    let names: &[&str] = match family {
        GenericFamily::Serif => &SERIF,
        GenericFamily::Sans => &SANS,
        GenericFamily::Mono => &MONO,
    };
    for name in names {
        if let Some(face) = crate::fonts::family(name, bold, italic) {
            return Some(face);
        }
    }
    standard_generic(family, bold, italic)
}

fn standard_generic(family: GenericFamily, bold: bool, italic: bool) -> Option<FontFace> {
    use hayro_interpret::hayro_font::StandardFont;
    let font = match (family, bold, italic) {
        (GenericFamily::Serif, false, false) => StandardFont::TimesRoman,
        (GenericFamily::Serif, true, false) => StandardFont::TimesBold,
        (GenericFamily::Serif, false, true) => StandardFont::TimesItalic,
        (GenericFamily::Serif, true, true) => StandardFont::TimesBoldItalic,
        (GenericFamily::Sans, false, false) => StandardFont::Helvetica,
        (GenericFamily::Sans, true, false) => StandardFont::HelveticaBold,
        (GenericFamily::Sans, false, true) => StandardFont::HelveticaOblique,
        (GenericFamily::Sans, true, true) => StandardFont::HelveticaBoldOblique,
        (GenericFamily::Mono, false, false) => StandardFont::Courier,
        (GenericFamily::Mono, true, false) => StandardFont::CourierBold,
        (GenericFamily::Mono, false, true) => StandardFont::CourierOblique,
        (GenericFamily::Mono, true, true) => StandardFont::CourierBoldOblique,
    };
    font.try_get_font_data()
}

#[derive(Clone)]
struct CachedList {
    key: (usize, u32, u64),
    list: PageList,
}

struct EpubBackend {
    data: SharedBytes,
    layout: Arc<EpubLayout>,
    reflow_opts: ReflowOptions,
    list_cache: Mutex<Vec<CachedList>>,
}

impl EpubBackend {
    fn new(data: SharedBytes, layout: EpubLayout, reflow_opts: ReflowOptions) -> Self {
        Self {
            data,
            layout: Arc::new(layout),
            reflow_opts,
            list_cache: Mutex::new(Vec::new()),
        }
    }

    fn is_reflowable(&self) -> bool {
        self.layout.book().is_reflowable()
    }

    fn page_ref(
        &self,
        page: usize,
        cancel: Option<reader_format_epub::CancelFn<'_>>,
    ) -> Result<(Arc<ChapterLayout>, usize)> {
        if page >= self.layout.page_count() {
            return Err(Error::page(page, self.layout.page_count()));
        }
        let (ch, local) = self.layout.chapter_page(page, cancel).map_err(map_error)?;
        if local >= ch.pages.len() {
            return Err(map_error(reader_format_epub::Error::invalid("missing page layout")));
        }
        Ok((ch, local))
    }

    fn build_page_list(
        &self,
        page: usize,
        scale: f32,
        theme: PageTheme,
        max_bytes: usize,
        cancel: &CancelToken,
    ) -> Option<PageList> {
        if !scale.is_finite() || scale <= 0.0 || cancel.is_cancelled() {
            return None;
        }
        let is_cancelled = || cancel.is_cancelled();
        let cancel_fn: reader_format_epub::CancelFn<'_> = &is_cancelled;
        let (ch, local) = self.page_ref(page, Some(cancel_fn)).ok()?;
        let page_layout = &ch.pages[local];
        let size = Size::new(page_layout.width, page_layout.height);
        let (pw, ph) = RenderRequest::full_pixels(size, scale);
        if !RenderRequest::fits(pw, ph) {
            return None;
        }
        let book = self.layout.book();
        let mut builder = PageListBuilder::new(pw as u16, ph as u16, scale, theme, max_bytes);
        let base = Affine::scale(f64::from(scale));
        builder.set_transform(base);
        for cmd in &page_layout.cmds {
            if cancel.is_cancelled() {
                return None;
            }
            match cmd {
                DrawCmd::FillRect { rect, color, is_text } => {
                    let rgba = paint_rgba(color.0, theme, *is_text);
                    builder.set_transform(base);
                    builder.set_paint_rgba(rgba);
                    builder.fill_rect(&rect.to_kurbo());
                }
                DrawCmd::FillPath { path, fill_rule, paint, transform, is_text } => {
                    builder.set_transform(base * *transform);
                    builder.set_fill_rule(fill_rule_of(*fill_rule));
                    let (paint_type, paint_transform) = paint_of(paint, theme, *is_text);
                    builder.set_paint(paint_type);
                    builder.set_paint_transform(paint_transform);
                    builder.fill_path(path);
                    builder.set_paint_transform(Affine::IDENTITY);
                }
                DrawCmd::StrokePath { path, stroke, paint, transform } => {
                    builder.set_transform(base * *transform);
                    builder.set_stroke(stroke_of(stroke));
                    let (paint_type, paint_transform) = paint_of(paint, theme, false);
                    builder.set_paint(paint_type);
                    builder.set_paint_transform(paint_transform);
                    builder.stroke_path(path);
                    builder.set_paint_transform(Affine::IDENTITY);
                }
                DrawCmd::GlyphRun { font_id, font_size, color, glyphs, synthetic_italic, synthetic_bold } => {
                    if *font_size <= 0.0 || !font_size.is_finite() {
                        continue;
                    }
                    let ink = paint_rgba(color.0, theme, true);
                    let skew = Affine::new([1.0, 0.0, -0.21, 1.0, 0.0, 0.0]);
                    builder.set_fill_rule(Fill::NonZero);
                    builder.set_paint_rgba(ink);
                    if *synthetic_bold {
                        builder.set_stroke(Stroke::new(0.03));
                    }
                    for glyph in glyphs {
                        let Some(outline) = book.glyph_outline(*font_id, glyph.gid) else {
                            continue;
                        };
                        let mut glyph_transform = base * Affine::translate((f64::from(glyph.x), f64::from(glyph.y)));
                        if *synthetic_italic {
                            glyph_transform *= skew;
                        }
                        glyph_transform *= Affine::scale(f64::from(*font_size));
                        builder.set_transform(glyph_transform);
                        builder.fill_path(outline.as_ref());
                        if *synthetic_bold {
                            builder.stroke_path(outline.as_ref());
                        }
                    }
                    builder.set_transform(base);
                }
                DrawCmd::Image { rect, image_key, is_paper_sized, .. } => {
                    let target = (rect.width().max(rect.height()) * scale).ceil().clamp(1.0, 16384.0) as u32;
                    if let Some(image) = book.decode_image(image_key, Some(target), Some(cancel_fn)) {
                        builder.set_transform(base);
                        draw_decoded_image(&mut builder, rect, image.width, image.height, &image.rgba[..], *is_paper_sized, theme);
                    }
                }
                DrawCmd::InlineImage { rect, image, is_paper_sized, .. } => {
                    builder.set_transform(base);
                    draw_decoded_image(&mut builder, rect, image.width, image.height, &image.rgba[..], *is_paper_sized, theme);
                }
                DrawCmd::PushClipRect(rect) => {
                    builder.set_transform(base);
                    builder.push_clip_rect(&rect.to_kurbo());
                }
                DrawCmd::PushClipPath { path, transform } => {
                    builder.set_transform(base * *transform);
                    builder.push_clip_path(path);
                    builder.set_transform(base);
                }
                DrawCmd::PopClip => builder.pop_clip(),
                DrawCmd::PushOpacity(opacity) => {
                    builder.set_transform(base);
                    builder.push_layer(None, None, Some(opacity.clamp(0.0, 1.0)));
                }
                DrawCmd::PopOpacity => builder.pop_layer(),
            }
        }
        builder.set_transform(base);
        builder.finish()
    }

    fn cached_list(&self, page: usize, scale: f32, theme: PageTheme, max_bytes: usize, cancel: &CancelToken) -> Option<PageList> {
        let key = (page, scale.to_bits(), theme.to_bits());
        {
            let cache = self.list_cache.lock().unwrap_or_else(|e| e.into_inner());
            if let Some(hit) = cache.iter().find(|c| c.key == key) {
                return Some(hit.list.clone());
            }
        }
        let list = self.build_page_list(page, scale, theme, max_bytes, cancel)?;
        let mut cache = self.list_cache.lock().unwrap_or_else(|e| e.into_inner());
        cache.retain(|c| c.key != key);
        cache.insert(0, CachedList { key, list: list.clone() });
        cache.truncate(LIST_CACHE_LEN);
        Some(list)
    }

    fn content_styled_page(&self, page: usize) -> Result<PageContent> {
        let (ch, local) = self.page_ref(page, None)?;
        let page_layout = &ch.pages[local];
        let mut content = content_from_layout(page_layout, true);
        let mut seen: HashSet<u32> = HashSet::new();
        for glyph in &page_layout.glyphs {
            if !seen.insert(glyph.font_id) {
                continue;
            }
            if let Some(meta) = self.layout.book().font_meta(glyph.font_id) {
                content.fonts.push(FontInfo {
                    key: glyph.font_id,
                    name: meta.name.clone(),
                    bold: meta.bold,
                    italic: meta.italic,
                    mono: meta.mono,
                });
            }
        }
        Ok(content)
    }
}

fn core_rect(r: reader_format_epub::Rect) -> Rect {
    Rect::new(r.x0, r.y0, r.x1, r.y1)
}

fn content_from_layout(page_layout: &PageLayout, styled: bool) -> PageContent {
    let glyph = |g: &reader_format_epub::TextGlyph| RawGlyph {
        text: g.text.clone(),
        quad: Quad::from_rect(core_rect(g.rect)),
        size: g.size,
        invisible: g.invisible,
        font: if styled { g.font_id } else { 0 },
        weight: if styled { g.weight } else { 0 },
        ..Default::default()
    };
    let page_w = page_layout.width.max(0.0);
    let page_h = page_layout.height.max(0.0);
    PageContent {
        glyphs: page_layout.glyphs.iter().map(glyph).collect(),
        images: page_layout
            .images
            .iter()
            .filter_map(|r| {
                let x0 = r.x0.max(0.0);
                let y0 = r.y0.max(0.0);
                let x1 = r.x1.min(page_w);
                let y1 = r.y1.min(page_h);
                (x1 > x0 && y1 > y0).then(|| {
                    Quad::from_rect(Rect::new(x0, y0, x1, y1))
                })
            })
            .collect(),
        paths: page_layout
            .cmds
            .iter()
            .filter(|c| matches!(c, DrawCmd::FillRect { .. } | DrawCmd::FillPath { .. } | DrawCmd::StrokePath { .. }))
            .count(),
        fonts: Vec::new(),
        rules: if styled { page_layout.rules.iter().map(|r| core_rect(*r)).collect() } else { Vec::new() },
        image_mcids: Vec::new(),
    }
}

fn paint_rgba(rgba: [u8; 4], theme: PageTheme, text: bool) -> [u8; 4] {
    if text {
        theme.ink(rgba, true)
    } else {
        theme.paint(rgba, false, false)
    }
}

fn solid_paint(rgba: [u8; 4]) -> PaintType {
    PaintType::Solid(AlphaColor::<Srgb>::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3]))
}

fn paint_of(paint: &EpubPaint, theme: PageTheme, text: bool) -> (PaintType, Affine) {
    match paint {
        EpubPaint::Solid(color) => (solid_paint(paint_rgba(color.0, theme, text)), Affine::IDENTITY),
        EpubPaint::Gradient(gradient) => {
            let (g, transform) = match gradient {
                EpubGradient::Linear { x1, y1, x2, y2, stops, transform } => (
                    peniko::Gradient::new_linear((f64::from(*x1), f64::from(*y1)), (f64::from(*x2), f64::from(*y2)))
                        .with_extend(peniko::Extend::Pad)
                        .with_stops(gradient_stops(stops, theme, text).as_slice()),
                    *transform,
                ),
                EpubGradient::Radial { cx, cy, r, fx, fy, stops, transform } => (
                    peniko::Gradient::new_two_point_radial((f64::from(*fx), f64::from(*fy)), 0.0, (f64::from(*cx), f64::from(*cy)), *r)
                        .with_extend(peniko::Extend::Pad)
                        .with_stops(gradient_stops(stops, theme, text).as_slice()),
                    *transform,
                ),
            };
            (PaintType::Gradient(g), transform)
        }
    }
}

fn gradient_stops(stops: &[reader_format_epub::GradientStop], theme: PageTheme, text: bool) -> Vec<ColorStop> {
    stops
        .iter()
        .map(|stop| {
            let rgba = paint_rgba(stop.color.0, theme, text);
            ColorStop {
                offset: stop.offset,
                color: DynamicColor::from_alpha_color(AlphaColor::<Srgb>::from_rgba8(rgba[0], rgba[1], rgba[2], rgba[3])),
            }
        })
        .collect()
}

fn fill_rule_of(rule: EpubFillRule) -> Fill {
    match rule {
        EpubFillRule::NonZero => Fill::NonZero,
        EpubFillRule::EvenOdd => Fill::EvenOdd,
    }
}

fn stroke_of(style: &EpubStrokeStyle) -> Stroke {
    let cap = match style.cap {
        EpubLineCap::Butt => Cap::Butt,
        EpubLineCap::Round => Cap::Round,
        EpubLineCap::Square => Cap::Square,
    };
    let join = match style.join {
        EpubLineJoin::Miter => Join::Miter,
        EpubLineJoin::Round => Join::Round,
        EpubLineJoin::Bevel => Join::Bevel,
    };
    let mut stroke = Stroke::new(f64::from(style.width.max(0.0)))
        .with_join(join)
        .with_miter_limit(f64::from(style.miter_limit.max(1.0)))
        .with_caps(cap);
    if !style.dash.is_empty() {
        stroke = stroke.with_dashes(style.dash_offset, style.dash.iter().copied());
    }
    stroke
}

fn draw_decoded_image(
    builder: &mut PageListBuilder,
    rect: &reader_format_epub::Rect,
    width: u32,
    height: u32,
    rgba: &[u8],
    paper_sized: bool,
    theme: PageTheme,
) {
    let (Ok(w), Ok(h)) = (u16::try_from(width), u16::try_from(height)) else {
        return;
    };
    if w == 0 || h == 0 {
        return;
    }
    let Some(len) = usize::from(w).checked_mul(usize::from(h)).and_then(|n| n.checked_mul(4)) else {
        return;
    };
    if rgba.len() < len {
        return;
    }
    if theme.is_original() {
        builder.draw_rgba_image(rect.to_kurbo(), w, h, &rgba[..len]);
    } else {
        let mut adapted = rgba[..len].to_vec();
        theme.adapt_rgba_image(&mut adapted, width, height, paper_sized, false);
        builder.draw_rgba_image(rect.to_kurbo(), w, h, &adapted);
    }
}

fn attach_semantic_node(
    stack: &mut Vec<SemanticNode>,
    roots: &mut Vec<SemanticNode>,
    count: &mut usize,
) {
    let Some(node) = stack.pop() else {
        return;
    };
    if node.label.is_none() && node.children.is_empty() {
        *count = count.saturating_sub(1);
        return;
    }
    if let Some(parent) = stack.last_mut() {
        parent.children.push(node);
    } else {
        roots.push(node);
    }
}

fn glyphs_text_in_rect(page_layout: &PageLayout, rect: Rect) -> Option<String> {
    let mut out = String::new();
    let mut last_y: Option<f32> = None;
    let mut non_ws_bytes = 0usize;
    for glyph in &page_layout.glyphs {
        if glyph.invisible || glyph.text.is_empty() {
            continue;
        }
        let gr = core_rect(glyph.rect);
        let overlap = gr.intersect(&rect);
        let hit = !overlap.is_empty()
            && (overlap.area() >= 0.25 * gr.area().max(0.0001) || rect.contains(gr.center()));
        if !hit {
            continue;
        }
        if let Some(y) = last_y
            && (glyph.rect.y0 - y).abs() > glyph.size.max(1.0) * 0.5
            && !out.is_empty()
            && !out.ends_with(char::is_whitespace)
            && !glyph.text.starts_with(char::is_whitespace)
        {
            out.push(' ');
        }
        last_y = Some(glyph.rect.y0);
        out.push_str(&glyph.text);
        non_ws_bytes += glyph
            .text
            .chars()
            .filter(|c| !c.is_whitespace())
            .map(char::len_utf8)
            .sum::<usize>();
        if non_ws_bytes > a11y::MAX_TEXT_BYTES {
            break;
        }
    }
    a11y::clean_text(&out)
}

fn build_epub_semantics(page: usize, page_layout: &PageLayout, links: &[PageLink]) -> Option<PageSemantics> {
    let mut truncated = page_layout.semantics_truncated;
    let mut roots: Vec<SemanticNode> = Vec::new();
    let mut stack: Vec<SemanticNode> = Vec::new();
    let mut count = 0usize;
    let mut skip_below: Option<usize> = None;
    for entry in &page_layout.semantics {
        let depth = usize::from(entry.depth);
        if let Some(skip_depth) = skip_below {
            if depth > skip_depth {
                continue;
            }
            skip_below = None;
        }
        if depth > MAX_DEPTH {
            truncated = true;
            continue;
        }
        while stack.len() > depth {
            attach_semantic_node(&mut stack, &mut roots, &mut count);
        }
        if stack.len() < depth {
            truncated = true;
            continue;
        }
        let rect = core_rect(entry.rect);
        if !(rect.x0.is_finite() && rect.y0.is_finite() && rect.x1.is_finite() && rect.y1.is_finite())
            || rect.is_empty()
        {
            skip_below = Some(depth);
            continue;
        }
        let role = match entry.role {
            EpubSemanticRole::Heading { level } => CoreSemanticRole::Heading { level: level.clamp(1, 6) },
            EpubSemanticRole::Paragraph => CoreSemanticRole::Paragraph,
            EpubSemanticRole::Link => CoreSemanticRole::Link,
            EpubSemanticRole::Figure => CoreSemanticRole::Figure,
            EpubSemanticRole::List => CoreSemanticRole::List,
            EpubSemanticRole::ListItem => CoreSemanticRole::ListItem,
            EpubSemanticRole::Table => CoreSemanticRole::Table,
            EpubSemanticRole::Row => CoreSemanticRole::Row,
            EpubSemanticRole::HeaderCell => CoreSemanticRole::HeaderCell,
            EpubSemanticRole::DataCell => CoreSemanticRole::DataCell,
            EpubSemanticRole::Group => CoreSemanticRole::Group,
        };
        if role == CoreSemanticRole::Link {
            skip_below = Some(depth);
            continue;
        }
        let label = a11y::clean_text(&entry.label).map(|s| a11y::cap_text(&s, &mut truncated));
        let structural = matches!(
            role,
            CoreSemanticRole::List
                | CoreSemanticRole::ListItem
                | CoreSemanticRole::Table
                | CoreSemanticRole::Row
                | CoreSemanticRole::Group
                | CoreSemanticRole::HeaderCell
                | CoreSemanticRole::DataCell
        );
        if label.is_none() && !structural {
            skip_below = Some(depth);
            continue;
        }
        if count >= MAX_NODES_PER_PAGE {
            truncated = true;
            break;
        }
        count += 1;
        stack.push(SemanticNode { role, rect, label, description: None, link: None, children: Vec::new() });
    }
    while !stack.is_empty() {
        attach_semantic_node(&mut stack, &mut roots, &mut count);
    }
    if roots.is_empty() {
        return None;
    }
    let page_rect = Rect::new(0.0, 0.0, page_layout.width.max(0.0), page_layout.height.max(0.0));
    for (index, link) in links.iter().enumerate() {
        let Some(raw_rect) = a11y::link_rect(link) else { continue };
        let rect = raw_rect.intersect(&page_rect);
        if rect.is_empty() {
            continue;
        }
        if count >= MAX_NODES_PER_PAGE {
            truncated = true;
            break;
        }
        let overlap = glyphs_text_in_rect(page_layout, rect);
        let target = a11y::target_label(&link.target, &|_| None).and_then(|s| a11y::clean_text(&s));
        let Some(label_raw) = overlap.or_else(|| target.clone()) else { continue };
        let label = a11y::cap_text(&label_raw, &mut truncated);
        let description = target.map(|t| a11y::cap_text(&t, &mut truncated)).filter(|t| t != &label);
        let Some(link_index) = u32::try_from(index).ok() else { continue };
        let node = SemanticNode {
            role: CoreSemanticRole::Link,
            rect,
            label: Some(label),
            description,
            link: Some(link_index),
            children: Vec::new(),
        };
        let slot = roots
            .iter()
            .position(|n| {
                n.rect.y0 > rect.y0 + 0.5
                    || ((n.rect.y0 - rect.y0).abs() <= 0.5 && n.rect.x0 > rect.x0 + 0.5)
            })
            .unwrap_or(roots.len());
        roots.insert(slot, node);
        count += 1;
    }
    Some(PageSemantics {
        page,
        source: SemanticSource::Tagged,
        nodes: roots,
        links: links.to_vec(),
        truncated,
    })
}

impl Backend for EpubBackend {
    fn name(&self) -> &'static str {
        "epub"
    }

    fn format(&self) -> FormatId {
        FormatId::Epub
    }

    fn format_version(&self) -> Option<String> {
        Some(self.layout.book().metadata().version.clone())
    }

    fn capabilities(&self) -> FormatCapabilities {
        if self.is_reflowable() {
            FormatCapabilities::REFLOWABLE.union(EPUB_TEXT_CAPS)
        } else {
            FormatCapabilities::FIXED_PAGE.union(EPUB_TEXT_CAPS)
        }
    }

    fn reflow_options(&self) -> Option<&ReflowOptions> {
        self.is_reflowable().then_some(&self.reflow_opts)
    }

    fn reflow(&self, opts: &ReflowOptions, cancel: &CancelToken) -> Option<Result<Box<dyn Backend>>> {
        if !self.is_reflowable() {
            return None;
        }
        if cancel.is_cancelled() {
            return Some(Err(Error::cancelled()));
        }
        let token = cancel.clone();
        let is_cancelled = move || token.is_cancelled();
        let cancel_fn: reader_format_epub::CancelFn<'_> = &is_cancelled;
        let layout_opts = layout_from_reflow(opts);
        Some(
            self.layout
                .reflow(&layout_opts, Some(cancel_fn))
                .map_err(map_error)
                .map(|layout| {
                    let next_opts = reflow_options_from_layout(&layout_opts);
                    Box::new(EpubBackend {
                        data: self.data.clone(),
                        layout: Arc::new(layout),
                        reflow_opts: next_opts,
                        list_cache: Mutex::new(Vec::new()),
                    }) as Box<dyn Backend>
                }),
        )
    }

    fn pagination_state(&self) -> PaginationState {
        match self.layout.pagination_state() {
            EpubPaginationState::Exact => PaginationState::Exact,
            EpubPaginationState::Provisional { laid_out, total_spine } => PaginationState::Provisional { laid_out, total_spine },
        }
    }

    fn settle_pagination(&self, cancel: &CancelToken) -> Option<Result<Box<dyn Backend>>> {
        if matches!(self.layout.pagination_state(), EpubPaginationState::Exact) {
            return None;
        }
        if cancel.is_cancelled() {
            return Some(Err(Error::cancelled()));
        }
        let token = cancel.clone();
        let is_cancelled = move || token.is_cancelled();
        let cancel_fn: reader_format_epub::CancelFn<'_> = &is_cancelled;
        match self.layout.settle_pagination(Some(cancel_fn)) {
            Ok(Some(layout)) => Some(Ok(Box::new(EpubBackend {
                data: self.data.clone(),
                layout: Arc::new(layout),
                reflow_opts: self.reflow_opts.clone(),
                list_cache: Mutex::new(Vec::new()),
            }) as Box<dyn Backend>)),
            Ok(None) => None,
            Err(err) => Some(Err(map_error(err))),
        }
    }

    fn anchor_at(&self, page: usize, top: Option<f32>) -> DocLocation {
        if !self.is_reflowable() {
            return DocLocation::Page { page, top };
        }
        let loc = self.layout.anchor_at(page, top);
        DocLocation::Flow { spine: loc.spine, block: loc.block, char_offset: loc.char_offset, anchor: loc.anchor }
    }

    fn locate(&self, loc: &DocLocation) -> Option<(usize, Option<f32>)> {
        match loc {
            DocLocation::Page { page, top } => (*page < self.layout.page_count()).then_some((*page, *top)),
            DocLocation::Flow { spine, block, char_offset, anchor } => self.layout.locate(&reader_format_epub::FlowLocation {
                spine: *spine,
                block: *block,
                char_offset: *char_offset,
                anchor: anchor.clone(),
            }),
            DocLocation::Named(_) => None,
        }
    }

    fn note_preview(&self, page: usize, link_index: usize) -> Option<NotePreview> {
        self.layout.note_preview(page, link_index, None).map(|n| NotePreview {
            title: n.title,
            text: n.text,
            page: n.page,
            top: n.top,
        })
    }

    fn text_source(&self) -> TextSource {
        TextSource::Document
    }

    fn page_count(&self) -> usize {
        self.layout.page_count()
    }

    fn page_size(&self, page: usize) -> Result<Size> {
        self.layout
            .page_size(page)
            .map(|(w, h)| Size::new(w, h))
            .ok_or_else(|| Error::page(page, self.layout.page_count()))
    }

    fn info(&self) -> DocInfo {
        let meta = self.layout.book().metadata();
        DocInfo {
            title: meta.title.clone(),
            author: meta.author_string(),
            subject: meta.description.clone().or_else(|| meta.subjects.first().cloned()),
            keywords: (!meta.subjects.is_empty()).then(|| meta.subjects.join(", ")),
            creator: meta.publisher.clone(),
            producer: None,
            creation_date: meta.date.clone(),
            modification_date: meta.modified.clone(),
            pdf_version: String::new(),
            encrypted: false,
            page_layout: None,
            direction: match meta.progression {
                PageProgression::Rtl => Some("R2L".to_string()),
                PageProgression::Ltr => Some("L2R".to_string()),
                PageProgression::Default => None,
            },
            page_mode: None,
            non_full_screen_page_mode: None,
            has_form: false,
            lang: meta.primary_language().map(str::to_string),
        }
    }

    fn outline(&self) -> Vec<OutlineItem> {
        self.layout
            .outline()
            .into_iter()
            .map(|entry| outline_item(&entry))
            .collect()
    }

    fn links(&self, page: usize) -> Vec<PageLink> {
        let Ok((ch, local)) = self.page_ref(page, None) else {
            return Vec::new();
        };
        let page_layout = &ch.pages[local];
        page_layout
            .links
            .iter()
            .filter_map(|link| {
                let target = match &link.target {
                    reader_format_epub::LinkTarget::External(uri) => LinkTarget::Uri(uri.clone()),
                    reader_format_epub::LinkTarget::Internal { spine, anchor } => {
                        let (page, top) = self.layout.resolve_internal_link(*spine, anchor.as_deref())?;
                        LinkTarget::Page { page, top }
                    }
                };
                Some(PageLink {
                    rect: [link.rect.x0, link.rect.y0, link.rect.x1, link.rect.y1],
                    target,
                    next: Vec::new(),
                    place: crate::DestPlace::default(),
                })
            })
            .collect()
    }

    fn content(&self, page: usize) -> Result<PageContent> {
        let (ch, local) = self.page_ref(page, None)?;
        let page_layout = &ch.pages[local];
        Ok(content_from_layout(page_layout, false))
    }

    fn content_styled(&self, page: usize) -> Result<PageContent> {
        self.content_styled_page(page)
    }

    fn page_semantics(&self, page: usize, links: &[PageLink]) -> Option<PageSemantics> {
        let (ch, local) = self.page_ref(page, None).ok()?;
        let page_layout = &ch.pages[local];
        if page_layout.semantics.is_empty() {
            return None;
        }
        crate::error::contained(ErrorKind::InvalidDocument, "reading the page's structure", || {
            Ok(build_epub_semantics(page, page_layout, links))
        })
        .ok()
        .flatten()
    }

    fn rasterizer(&self) -> &dyn Rasterizer {
        self
    }

    fn bytes(&self) -> Option<&[u8]> {
        Some(self.data.as_ref().as_ref())
    }

    fn display_list(&self, page: usize, scale: f32, opts: ListOptions) -> Option<PageList> {
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        self.cached_list(page, scale, opts.theme, LIST_MAX_BYTES, &CancelToken::new())
    }
}

fn outline_item(entry: &reader_format_epub::ResolvedTocEntry) -> OutlineItem {
    OutlineItem {
        title: entry.title.clone(),
        page: entry.page,
        top: entry.top,
        open: false,
        action: entry.external_uri.clone().map(LinkTarget::Uri),
        children: entry.children.iter().map(outline_item).collect(),
    }
}

impl Rasterizer for EpubBackend {
    fn render(&self, req: &RenderRequest, cancel: &CancelToken) -> Result<Bitmap> {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        let scale = req.scale_f64();
        if !scale.is_finite() || scale <= 0.0 {
            return Err(Error::new(ErrorKind::InvalidArgument, format!("scale {scale} must be finite and positive")));
        }
        let size = self.page_size(req.page)?;
        let (pw, ph) = req.page_pixels(size);
        let record_scale = if RenderRequest::fits(pw, ph) {
            req.scale
        } else {
            RenderRequest::fitting_scale(size, req.scale)
        };
        let list = self.cached_list(req.page, record_scale, req.theme, LIST_MAX_BYTES, cancel).ok_or_else(|| {
            if cancel.is_cancelled() {
                Error::cancelled()
            } else {
                Error::new(ErrorKind::Render, "could not record the EPUB page")
            }
        })?;
        crate::display::render_page_list(&list, req, size, cancel)
    }
}
