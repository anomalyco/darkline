//! Pagination and page layout for fixed-layout and reflowable EPUB chapters.

use std::sync::Arc;

use kurbo::{Affine, BezPath, Shape};
use rustc_hash::FxHashMap;

use crate::budget::{Budget, CancelFn, Limits};
use crate::error::{Error, Result};
use crate::fonts::FontStore;
use crate::ir::{
    BgSize, Block, BlockKind, BorderEdge, BorderStyle, Borders, BreakRule, ChapterIr,
    ComputedStyle, Dim, Direction, Display, Edges, Hyphens, Inline, InlineStyle, ListItem,
    ListStyle, MediaKind, MediaRef, NOMINAL_ROOT_PT, Table, TableCell, TableRow, TextAlign,
};
use crate::shape::{self, LineRun, ShapedLine};
use crate::svg;
use crate::types::{
    BlockSpan, ChapterLayout, Color, DrawCmd, FillRule, FlowLocation, LayoutAlign, LayoutFont,
    LayoutOptions, LinkTarget, PageLayout, PageLink, PageSpread, Paint, PositionedGlyph, Rect,
    SemanticEntry, SemanticRole, TextGlyph,
};

const TALL_PAGE_PT: f32 = 14_400.0;
const MIN_CONTENT_PT: f32 = 40.0;
const MAX_SEMANTIC_ENTRIES: usize = 512;
const MAX_SEMANTIC_DEPTH: usize = 64;
const MAX_SEMANTIC_TEXT_BYTES: usize = 8 * 1024;
const MAX_SEMANTIC_PAGE_BYTES: usize = 64 * 1024;

/// Per-chapter layout environment and host callbacks.
pub struct LayoutEnv<'a> {
    pub spine: u32,
    pub is_cover_spine: bool,
    pub is_fxl: bool,
    pub spread: PageSpread,
    pub opts: &'a LayoutOptions,
    pub limits: &'a Limits,
    pub default_lang: Option<&'a str>,
    pub fonts: &'a FontStore,
    pub load_embedded_font: &'a dyn Fn(&str) -> Option<Vec<u8>>,
    pub load_bytes: &'a dyn Fn(&str) -> Option<Vec<u8>>,
    pub probe_media_size: &'a dyn Fn(&MediaRef) -> Option<(f32, f32)>,
    pub cancel: Option<CancelFn<'a>>,
}

#[derive(Clone)]
struct Mode {
    font_scale: f32,
    publisher_styles: bool,
    user_font: LayoutFont,
    hyphenate: bool,
    apply_user_opts: bool,
}

struct PageBuilder {
    width: f32,
    height: f32,
    y: f32,
    back: Vec<DrawCmd>,
    cmds: Vec<DrawCmd>,
    glyphs: Vec<TextGlyph>,
    images: Vec<Rect>,
    rules: Vec<Rect>,
    links: Vec<PageLink>,
    anchors: Vec<(String, f32)>,
    blocks: Vec<BlockSpan>,
    start: FlowLocation,
    start_set: bool,
    has_content: bool,
    is_fxl: bool,
    spread: PageSpread,
    semantics: Vec<SemanticEntry>,
    sem_open: Vec<usize>,
    sem_text_bytes: usize,
    sem_truncated: bool,
}

impl PageBuilder {
    fn new(width: f32, height: f32, spine: u32, is_fxl: bool, spread: PageSpread) -> Self {
        Self {
            width,
            height,
            y: 0.0,
            back: Vec::new(),
            cmds: Vec::new(),
            glyphs: Vec::new(),
            images: Vec::new(),
            rules: Vec::new(),
            links: Vec::new(),
            anchors: Vec::new(),
            blocks: Vec::new(),
            start: FlowLocation {
                spine,
                ..FlowLocation::default()
            },
            start_set: false,
            has_content: false,
            is_fxl,
            spread,
            semantics: Vec::new(),
            sem_open: Vec::new(),
            sem_text_bytes: 0,
            sem_truncated: false,
        }
    }

    fn finish(mut self) -> PageLayout {
        let mut cmds = std::mem::take(&mut self.back);
        cmds.extend(std::mem::take(&mut self.cmds));
        PageLayout {
            width: self.width,
            height: self.height,
            cmds,
            glyphs: self.glyphs,
            images: self.images,
            rules: self.rules,
            links: self.links,
            anchors: self.anchors,
            blocks: self.blocks,
            start: self.start,
            is_fxl: self.is_fxl,
            spread: self.spread,
            semantics: self.semantics,
            semantics_truncated: self.sem_truncated,
        }
    }

    fn sem_sync(&mut self, stack: &[SemanticRole]) -> bool {
        while self.sem_open.len() > stack.len() {
            self.sem_open.pop();
        }
        if self
            .sem_open
            .iter()
            .zip(stack)
            .any(|(&index, role)| self.semantics.get(index).is_none_or(|e| e.role != *role))
        {
            self.sem_open.clear();
        }
        for (depth, role) in stack.iter().enumerate().skip(self.sem_open.len()) {
            if self.semantics.len() >= MAX_SEMANTIC_ENTRIES || depth >= MAX_SEMANTIC_DEPTH {
                self.sem_truncated = true;
                return false;
            }
            let index = self.semantics.len();
            self.semantics.push(SemanticEntry {
                role: *role,
                rect: Rect::new(0.0, 0.0, 0.0, 0.0),
                label: String::new(),
                depth: depth as u16,
            });
            self.sem_open.push(index);
        }
        true
    }

    fn sem_close_to(&mut self, depth: usize) {
        while self.sem_open.len() > depth {
            self.sem_open.pop();
        }
    }

    fn sem_leaf(
        &mut self,
        stack: &[SemanticRole],
        role: SemanticRole,
        rect: Rect,
        label: &str,
    ) {
        if stack.len() >= MAX_SEMANTIC_DEPTH {
            self.sem_truncated = true;
            return;
        }
        if !rect.is_finite() || rect.is_empty() {
            return;
        }
        let page = Rect::new(0.0, 0.0, self.width, self.height);
        let rect = intersect_rect(rect, page);
        if !rect.is_finite() || rect.is_empty() {
            return;
        }
        let mut label = normalize_sem_text(label);
        if label.is_empty() {
            return;
        }
        if label.len() > MAX_SEMANTIC_TEXT_BYTES {
            let mut end = MAX_SEMANTIC_TEXT_BYTES;
            while end > 0 && !label.is_char_boundary(end) {
                end -= 1;
            }
            label.truncate(end);
            self.sem_truncated = true;
        }
        let remaining = MAX_SEMANTIC_PAGE_BYTES.saturating_sub(self.sem_text_bytes);
        if remaining == 0 {
            self.sem_truncated = true;
            return;
        }
        if label.len() > remaining {
            let mut end = remaining;
            while end > 0 && !label.is_char_boundary(end) {
                end -= 1;
            }
            label.truncate(end);
            self.sem_truncated = true;
        }
        let trimmed = label.trim_end().len();
        label.truncate(trimmed);
        if label.is_empty() {
            return;
        }
        let missing = stack.len().saturating_sub(self.sem_open.len());
        if self.semantics.len() + missing + 1 > MAX_SEMANTIC_ENTRIES {
            self.sem_truncated = true;
            return;
        }
        if !self.sem_sync(stack) {
            return;
        }
        let depth = stack.len() as u16;
        self.sem_text_bytes += label.len();
        self.semantics.push(SemanticEntry {
            role,
            rect,
            label,
            depth,
        });
        for &open in &self.sem_open {
            if let Some(entry) = self.semantics.get_mut(open) {
                entry.rect = if entry.rect.is_finite() && !entry.rect.is_empty() {
                    union_rect(entry.rect, rect)
                } else {
                    rect
                };
            }
        }
    }
}

fn normalize_sem_text(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn union_rect(a: Rect, b: Rect) -> Rect {
    Rect::new(a.x0.min(b.x0), a.y0.min(b.y0), a.x1.max(b.x1), a.y1.max(b.y1))
}

fn glyphs_label(glyphs: &[TextGlyph], band: Option<(f32, f32)>) -> String {
    let mut out = String::new();
    let mut last_y: Option<f32> = None;
    for glyph in glyphs {
        if let Some((y0, y1)) = band
            && !(glyph.rect.y1 > y0 && glyph.rect.y0 < y1)
        {
            continue;
        }
        if glyph.invisible || glyph.text.is_empty() {
            continue;
        }
        if let Some(ly) = last_y
            && (glyph.rect.y0 - ly).abs() > glyph.size.max(1.0) * 0.5
            && !out.is_empty()
            && !out.ends_with(char::is_whitespace)
            && !glyph.text.starts_with(char::is_whitespace)
        {
            out.push(' ');
        }
        last_y = Some(glyph.rect.y0);
        out.push_str(&glyph.text);
    }
    out
}

#[derive(Clone)]
struct BoxDecor {
    bg_color: Option<Color>,
    bg_image: Option<String>,
    bg_size: BgSize,
    border: Borders,
    radius: f32,
    opacity: f32,
}

struct BlockBox {
    x: f32,
    w: f32,
    inner_x: f32,
    inner_w: f32,
    outer_top: f32,
    start_page: usize,
    start_block_len: usize,
    start_glyph_len: usize,
    start_image_len: usize,
    start_rule_len: usize,
    pad_top: f32,
    border_top: f32,
    open_pad_pushed: bool,
    decor: BoxDecor,
    pad_bottom: f32,
    border_bottom: f32,
    opacity_started: bool,
    margin_bottom: f32,
    break_after: BreakRule,
}

fn page_has_visual_content(page: &PageLayout) -> bool {
    !page.blocks.is_empty()
        || !page.glyphs.is_empty()
        || !page.images.is_empty()
        || !page.rules.is_empty()
}

fn check_cancel(env: &LayoutEnv<'_>) -> Result<()> {
    if let Some(f) = env.cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    Ok(())
}

fn fade_color(c: Color, opacity: f32) -> Color {
    if opacity >= 0.999 {
        c
    } else {
        c.with_alpha_mul(opacity)
    }
}

fn rounded_path(rect: Rect, radius: f32) -> BezPath {
    let rr = kurbo::RoundedRect::from_rect(rect.to_kurbo(), f64::from(radius.max(0.0)));
    rr.to_path(0.1)
}

fn push_round_rect(sink: &mut Vec<DrawCmd>, rect: Rect, radius: f32, color: Color) {
    if !rect.is_finite() || rect.is_empty() || color.is_transparent() {
        return;
    }
    if radius > 0.25 && rect.width() > 1.0 && rect.height() > 1.0 {
        sink.push(DrawCmd::FillPath {
            path: rounded_path(rect, radius),
            fill_rule: FillRule::NonZero,
            paint: Paint::Solid(color),
            transform: Affine::IDENTITY,
            is_text: false,
        });
    } else {
        sink.push(DrawCmd::FillRect {
            rect,
            color,
            is_text: false,
        });
    }
}

#[allow(clippy::too_many_arguments)]
fn push_edge_cmds(
    sink: &mut Vec<DrawCmd>,
    rules: &mut Vec<Rect>,
    edge: Rect,
    color: Color,
    style: BorderStyle,
    width: f32,
    along_x: bool,
) {
    if !edge.is_finite() || edge.is_empty() || width <= 0.0 || style == BorderStyle::None {
        return;
    }
    let len = if along_x {
        edge.x1 - edge.x0
    } else {
        edge.y1 - edge.y0
    };
    if len <= 0.0 {
        return;
    }
    let mut draw_one = |r: Rect| {
        if r.is_finite() && !r.is_empty() {
            sink.push(DrawCmd::FillRect {
                rect: r,
                color,
                is_text: false,
            });
            rules.push(r);
        }
    };
    match style {
        BorderStyle::None => {}
        BorderStyle::Solid => draw_one(edge),
        BorderStyle::Double => {
            let thin = (width / 3.0).max(0.25);
            if along_x {
                draw_one(Rect::new(edge.x0, edge.y0, edge.x1, edge.y0 + thin));
                draw_one(Rect::new(edge.x0, edge.y1 - thin, edge.x1, edge.y1));
            } else {
                draw_one(Rect::new(edge.x0, edge.y0, edge.x0 + thin, edge.y1));
                draw_one(Rect::new(edge.x1 - thin, edge.y0, edge.x1, edge.y1));
            }
        }
        BorderStyle::Dashed | BorderStyle::Dotted => {
            let dash = if style == BorderStyle::Dashed {
                (width * 3.0).max(2.0)
            } else {
                width.max(0.5)
            };
            let gap = if style == BorderStyle::Dashed {
                (width * 2.5).max(2.0)
            } else {
                (width * 1.5).max(1.0)
            };
            let step = (dash + gap).max(0.5);
            let count = ((len / step).ceil() as i64).clamp(1, 4096) as usize;
            for i in 0..count {
                let a = i as f32 * step;
                if a >= len {
                    break;
                }
                let b = (a + dash).min(len);
                let r = if along_x {
                    Rect::new(edge.x0 + a, edge.y0, edge.x0 + b, edge.y1)
                } else {
                    Rect::new(edge.x0, edge.y0 + a, edge.x1, edge.y0 + b)
                };
                draw_one(r);
            }
        }
    }
}

fn push_border_cmds(
    borders: &Borders,
    rect: Rect,
    scale: f32,
    sink: &mut Vec<DrawCmd>,
    rules: &mut Vec<Rect>,
) {
    if !rect.is_finite() || rect.is_empty() {
        return;
    }
    let draw = |edge: BorderEdge,
                r: Rect,
                along_x: bool,
                sink: &mut Vec<DrawCmd>,
                rules: &mut Vec<Rect>| {
        if !edge.visible() {
            return;
        }
        let color = edge.color.unwrap_or(Color::BLACK);
        if color.is_transparent() {
            return;
        }
        let width = (edge.width_pt * scale).max(0.25);
        push_edge_cmds(sink, rules, r, color, edge.style, width, along_x);
    };
    let tw = (borders.top.width_pt * scale).max(0.25);
    let bw = (borders.bottom.width_pt * scale).max(0.25);
    let lw = (borders.left.width_pt * scale).max(0.25);
    let rw = (borders.right.width_pt * scale).max(0.25);
    draw(
        borders.top,
        Rect::new(
            rect.x0,
            rect.y0,
            rect.x1,
            rect.y0 + tw.min(rect.height().max(0.25)),
        ),
        true,
        sink,
        rules,
    );
    draw(
        borders.bottom,
        Rect::new(
            rect.x0,
            rect.y1 - bw.min(rect.height().max(0.25)),
            rect.x1,
            rect.y1,
        ),
        true,
        sink,
        rules,
    );
    draw(
        borders.left,
        Rect::new(
            rect.x0,
            rect.y0,
            rect.x0 + lw.min(rect.width().max(0.25)),
            rect.y1,
        ),
        false,
        sink,
        rules,
    );
    draw(
        borders.right,
        Rect::new(
            rect.x1 - rw.min(rect.width().max(0.25)),
            rect.y0,
            rect.x1,
            rect.y1,
        ),
        false,
        sink,
        rules,
    );
}

fn borders_blank(b: &Borders) -> bool {
    !b.top.visible() && !b.right.visible() && !b.bottom.visible() && !b.left.visible()
}

fn scaled_edges(e: Edges, scale: f32) -> Edges {
    Edges {
        top: (e.top * scale).max(0.0),
        right: (e.right * scale).max(0.0),
        bottom: (e.bottom * scale).max(0.0),
        left: (e.left * scale).max(0.0),
    }
}

fn border_widths(b: &Borders, scale: f32) -> Edges {
    Edges {
        top: if b.top.visible() {
            b.top.width_pt * scale
        } else {
            0.0
        },
        right: if b.right.visible() {
            b.right.width_pt * scale
        } else {
            0.0
        },
        bottom: if b.bottom.visible() {
            b.bottom.width_pt * scale
        } else {
            0.0
        },
        left: if b.left.visible() {
            b.left.width_pt * scale
        } else {
            0.0
        },
    }
}

fn intersect_rect(a: Rect, b: Rect) -> Rect {
    Rect::new(
        a.x0.max(b.x0),
        a.y0.max(b.y0),
        a.x1.min(b.x1),
        a.y1.min(b.y1),
    )
}

fn path_lower(path: &str) -> String {
    path.split(['?', '#'])
        .next()
        .unwrap_or(path)
        .to_ascii_lowercase()
}

fn is_svg_path(path: &str) -> bool {
    let lower = path_lower(path);
    lower.starts_with("data:image/svg+xml") || lower.ends_with(".svg") || lower.ends_with(".svgz")
}

fn svg_base_for(path: &str, fallback: &str) -> String {
    if path_lower(path).starts_with("data:") {
        return fallback.to_string();
    }
    path.split(['?', '#']).next().unwrap_or(path).to_string()
}

fn read_svg_text(path: &str, env: &LayoutEnv<'_>) -> Option<String> {
    if path_lower(path).starts_with("data:") {
        let max = usize::try_from(env.limits.max_entry_bytes).unwrap_or(usize::MAX);
        let (_, bytes) = crate::image::decode_data_uri(path, max)?;
        let text = String::from_utf8_lossy(&bytes).into_owned();
        return Some(text.trim_start_matches('\u{feff}').to_string());
    }
    let bytes = (env.load_bytes)(path)?;
    let text = String::from_utf8_lossy(&bytes).into_owned();
    Some(text.trim_start_matches('\u{feff}').to_string())
}

#[allow(clippy::too_many_arguments)]
fn emit_media_cmds(
    sink: &mut Vec<DrawCmd>,
    image_rects: &mut Vec<Rect>,
    media: &MediaRef,
    rect: Rect,
    is_cover: bool,
    is_paper_sized: bool,
    env: &LayoutEnv<'_>,
    base_path: &str,
) -> Result<()> {
    if !rect.is_finite() || rect.is_empty() {
        return Ok(());
    }
    check_cancel(env)?;
    match &media.kind {
        MediaKind::Path(path) => {
            if is_svg_path(path) {
                let Some(xml) = read_svg_text(path, env) else {
                    return Ok(());
                };
                let base = svg_base_for(path, base_path);
                match svg::render_svg(
                    &xml,
                    &base,
                    rect,
                    is_cover,
                    env.limits,
                    env.load_bytes,
                    env.cancel,
                ) {
                    Ok((cmds, imgs)) => {
                        sink.extend(cmds);
                        if imgs.is_empty() {
                            image_rects.push(rect);
                        } else {
                            image_rects.extend(imgs);
                        }
                        Ok(())
                    }
                    Err(Error::Cancelled) => Err(Error::Cancelled),
                    Err(_) => Ok(()),
                }
            } else {
                sink.push(DrawCmd::Image {
                    rect,
                    image_key: path.clone(),
                    is_cover,
                    is_paper_sized,
                });
                image_rects.push(rect);
                Ok(())
            }
        }
        MediaKind::InlineSvg {
            xml,
            base_path: svg_base,
        } => {
            match svg::render_svg(
                xml,
                svg_base,
                rect,
                is_cover,
                env.limits,
                env.load_bytes,
                env.cancel,
            ) {
                Ok((cmds, imgs)) => {
                    sink.extend(cmds);
                    if imgs.is_empty() {
                        image_rects.push(rect);
                    } else {
                        image_rects.extend(imgs);
                    }
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(_) => {}
            }
            Ok(())
        }
    }
}

fn natural_media_size(media: &MediaRef, env: &LayoutEnv<'_>) -> Option<(f32, f32)> {
    let (w, h) = (env.probe_media_size)(media)?;
    if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
        Some((w, h))
    } else {
        None
    }
}

fn media_aspect(nat_pt: Option<(f32, f32)>, fallback: f32) -> f32 {
    match nat_pt {
        Some((w, h)) if h > 0.0 => (w / h).clamp(0.05, 20.0),
        _ => fallback.clamp(0.05, 20.0),
    }
}

/// Measures a media item honoring explicit dimensions, percent bases, natural size (px * 0.75),
/// max width/height, and available space; images are always shrunk to fit, never enlarged unless
/// the author asked for a specific size.
fn measure_media(
    media: &MediaRef,
    avail_w: f32,
    max_h: f32,
    env: &LayoutEnv<'_>,
    allow_height_fit: bool,
) -> (f32, f32) {
    let avail_w = if avail_w.is_finite() && avail_w > 1.0 {
        avail_w
    } else {
        300.0
    };
    let max_h = if max_h.is_finite() && max_h > 1.0 {
        max_h
    } else {
        TALL_PAGE_PT
    };
    let nat_px = natural_media_size(media, env);
    let nat = nat_px.map(|(w, h)| (w * 0.75, h * 0.75));
    let aspect = media_aspect(nat, 4.0 / 3.0);
    let height_basis = if max_h > 1.0 { max_h } else { avail_w / aspect };
    let w_attr = media
        .width
        .map(|d| d.resolve(avail_w))
        .filter(|v| v.is_finite() && *v > 0.0);
    let h_attr = media
        .height
        .map(|d| d.resolve(height_basis))
        .filter(|v| v.is_finite() && *v > 0.0);
    let (mut w, mut h) = match (w_attr, h_attr) {
        (Some(w), Some(h)) => (w, h),
        (Some(w), None) => (w, w / aspect),
        (None, Some(h)) => (h * aspect, h),
        (None, None) => match nat {
            Some((nw, nh)) => (nw, nh),
            None => {
                let w = avail_w.min(300.0);
                (w, w / aspect)
            }
        },
    };
    if let Some(mw) = media.max_width {
        let limit = mw.resolve(avail_w);
        if limit.is_finite() && limit > 0.0 && w > limit {
            h *= limit / w;
            w = limit;
        }
    }
    if let Some(mh) = media.max_height {
        let limit = mh.resolve(height_basis);
        if limit.is_finite() && limit > 0.0 && h > limit {
            w *= limit / h;
            h = limit;
        }
    }
    if w > avail_w && w > 0.0 {
        h *= avail_w / w;
        w = avail_w;
    }
    if allow_height_fit && h > max_h && h > 0.0 {
        w *= max_h / h;
        h = max_h;
    }
    if !(w.is_finite() && h.is_finite() && w > 0.5 && h > 0.5) {
        w = avail_w.min(120.0);
        h = (w / aspect).min(max_h.max(1.0));
    }
    (w.max(1.0), h.max(1.0))
}

fn effective_align(
    style: &ComputedStyle,
    allow_override: bool,
    opts: &LayoutOptions,
    mode: &Mode,
) -> TextAlign {
    if allow_override && mode.apply_user_opts {
        match opts.align {
            LayoutAlign::Start => TextAlign::Start,
            LayoutAlign::Justify => TextAlign::Justify,
            LayoutAlign::Publisher => style.text_align,
        }
    } else {
        style.text_align
    }
}

fn effective_line_height(
    style: &ComputedStyle,
    opts: &LayoutOptions,
    mode: &Mode,
    is_heading: bool,
) -> f32 {
    if !mode.apply_user_opts {
        return style.line_height.unwrap_or(opts.line_height);
    }
    const DEFAULT_LH: f32 = 1.45;
    let user_changed = (opts.line_height - DEFAULT_LH).abs() > 0.01;
    if user_changed {
        if is_heading {
            // Keep multi-line headings proportionally tighter while still responding gently.
            (style.line_height.unwrap_or(1.2) * (opts.line_height / DEFAULT_LH)).clamp(1.05, 1.8)
        } else {
            opts.line_height
        }
    } else if mode.publisher_styles {
        style.line_height.unwrap_or(opts.line_height)
    } else if is_heading {
        1.2
    } else {
        opts.line_height
    }
}

#[allow(clippy::too_many_arguments)]
fn shape_inlines(
    inlines: &[Inline],
    style: &ComputedStyle,
    opts: &LayoutOptions,
    env: &LayoutEnv<'_>,
    mode: &Mode,
    max_w: f32,
    align: TextAlign,
    is_heading: bool,
    is_code: bool,
    budget: &mut Budget<'_>,
) -> Result<shape::ParagraphLayout> {
    let measure = |media: &MediaRef, max_width: f32| -> (f32, f32) {
        measure_media(media, max_width, TALL_PAGE_PT, env, false)
    };
    let line_height_mult = effective_line_height(style, opts, mode, is_heading);
    let hyphenate =
        mode.hyphenate && !is_code && !style.is_monospace && style.hyphens != Hyphens::None;
    let params = shape::ShapeParams {
        max_width: max_w.max(1.0),
        first_line_indent: if is_code {
            0.0
        } else {
            style.text_indent_pt * mode.font_scale
        },
        align,
        direction: style.direction,
        base_font_size: style.font_size_pt * mode.font_scale,
        line_height_mult,
        font_scale: mode.font_scale,
        user_font: &mode.user_font,
        publisher_styles: mode.publisher_styles,
        hyphenate,
        is_heading,
        is_code,
        default_lang: style.lang.as_deref().or(env.default_lang),
        fonts: env.fonts,
        load_embedded: env.load_embedded_font,
        measure_image: &measure,
    };
    shape::layout_paragraph(inlines, &params, budget)
}

fn font_vmetrics(fonts: &FontStore, font_id: u32, size: f32) -> (f32, f32, f32, f32, f32, f32) {
    let fallback = (
        0.8 * size,
        0.2 * size,
        0.1 * size,
        0.05 * size,
        0.3 * size,
        0.05 * size,
    );
    if font_id == u32::MAX {
        return fallback;
    }
    let Some(loaded) = fonts.get(font_id) else {
        return fallback;
    };
    let m = loaded.metrics;
    let a = m.ascent * size;
    let d = m.descent * size;
    if a.is_finite() && d.is_finite() && a > 0.0 && d >= 0.0 {
        (
            a,
            d,
            m.underline_pos * size,
            (m.underline_thickness * size).max(0.4),
            m.strikeout_pos * size,
            (m.strikeout_thickness * size).max(0.4),
        )
    } else {
        fallback
    }
}

fn merge_link(links: &mut Vec<PageLink>, rect: Rect, target: &LinkTarget, is_noteref: bool) {
    if !rect.is_finite() || rect.is_empty() || rect.width() <= 0.0 {
        return;
    }
    if let Some(last) = links.last_mut()
        && last.is_noteref == is_noteref
        && &last.target == target
        && (last.rect.y0 - rect.y0).abs() < 0.6
        && (last.rect.y1 - rect.y1).abs() < 0.6
        && rect.x0 <= last.rect.x1 + 2.0
        && rect.x1 >= last.rect.x0 - 2.0
    {
        last.rect.x0 = last.rect.x0.min(rect.x0);
        last.rect.x1 = last.rect.x1.max(rect.x1);
        last.rect.y0 = last.rect.y0.min(rect.y0);
        last.rect.y1 = last.rect.y1.max(rect.y1);
        return;
    }
    links.push(PageLink {
        rect,
        target: target.clone(),
        is_noteref,
    });
}

#[allow(clippy::too_many_arguments)]
fn draw_lines_into_page(
    pb: &mut PageBuilder,
    lines: &[ShapedLine],
    x: f32,
    y_start: f32,
    direction: Direction,
    block_id: u32,
    env: &LayoutEnv<'_>,
    base_path: &str,
    spine: u32,
    record_spans: bool,
    sem_stack: &[SemanticRole],
    sem_role: Option<SemanticRole>,
) -> Result<f32> {
    if lines.is_empty() {
        return Ok(0.0);
    }
    if !pb.start_set {
        let first = &lines[0];
        let anchor = first.anchors.first().cloned();
        pb.start = FlowLocation {
            spine,
            block: block_id,
            char_offset: first.char_start,
            anchor: anchor.clone(),
        };
        pb.start_set = true;
    }
    pb.has_content = true;
    let mut y = y_start;
    let page_rect = Rect::new(0.0, 0.0, pb.width, pb.height);
    let mut sem_text = String::new();
    let mut sem_rect = Rect::new(0.0, 0.0, 0.0, 0.0);
    let mut sem_figures: Vec<(Rect, String)> = Vec::new();
    for line in lines {
        let line_top = y;
        let baseline = line_top + line.baseline_y;
        for name in &line.anchors {
            pb.anchors.push((name.clone(), line_top));
        }
        if record_spans {
            pb.blocks.push(BlockSpan {
                block: block_id,
                char_start: line.char_start,
                char_end: line.char_end.max(line.char_start),
                y_top: line_top,
                y_bottom: line_top + line.line_height.max(0.5),
            });
        }
        let content_top = baseline - line.ascent;
        for img in &line.images {
            let rect = Rect::new(
                x + img.x,
                content_top,
                x + img.x + img.width,
                content_top + img.height,
            );
            emit_media_cmds(
                &mut pb.cmds,
                &mut pb.images,
                &img.media,
                rect,
                false,
                false,
                env,
                base_path,
            )?;
            if let Some(link) = &img.media.link {
                merge_link(&mut pb.links, rect, &link.target, link.is_noteref);
            }
            if !img.media.alt.trim().is_empty() {
                sem_figures.push((rect, img.media.alt.clone()));
            }
        }
        let mut line_glyphs: Vec<TextGlyph> = Vec::new();
        let rtl = direction == Direction::Rtl;
        let run_iter: Box<dyn Iterator<Item = &LineRun>> = if rtl {
            Box::new(line.runs.iter().rev())
        } else {
            Box::new(line.runs.iter())
        };
        for run in run_iter {
            let (ascent, descent, ul_pos, ul_thick, st_pos, st_thick) =
                font_vmetrics(env.fonts, run.font_id, run.font_size);
            let shift = run.baseline_shift;
            let run_y0 = baseline + shift - ascent;
            let run_y1 = baseline + shift + descent;
            if let Some(bg) = run.background_color {
                let bg_rect = Rect::new(x + run.x, run_y0, x + run.x + run.width.max(0.0), run_y1);
                if bg_rect.is_finite() && !bg_rect.is_empty() {
                    pb.cmds.push(DrawCmd::FillRect {
                        rect: bg_rect,
                        color: bg,
                        is_text: false,
                    });
                }
            }
            if run.underline && run.width > 0.0 {
                let uy = baseline + shift + ul_pos;
                let rect = Rect::new(x + run.x, uy, x + run.x + run.width, uy + ul_thick);
                if rect.is_finite() && !rect.is_empty() {
                    pb.cmds.push(DrawCmd::FillRect {
                        rect,
                        color: run.color,
                        is_text: true,
                    });
                }
            }
            if run.line_through && run.width > 0.0 {
                let sy = baseline + shift - st_pos;
                let rect = Rect::new(
                    x + run.x,
                    sy - st_thick * 0.5,
                    x + run.x + run.width,
                    sy + st_thick * 0.5,
                );
                if rect.is_finite() && !rect.is_empty() {
                    pb.cmds.push(DrawCmd::FillRect {
                        rect,
                        color: run.color,
                        is_text: true,
                    });
                }
            }
            let mut positioned: Vec<PositionedGlyph> = Vec::with_capacity(run.glyphs.len());
            let mut pen = x + run.x;
            let mut visual_positions: Vec<(f32, f32, f32, usize)> =
                Vec::with_capacity(run.glyphs.len());
            for (gi, g) in run.glyphs.iter().enumerate() {
                let gx = pen + g.x_offset;
                let gy = baseline + shift + g.y_offset;
                pen += g.x_advance;
                visual_positions.push((gx, gy, g.x_advance, gi));
            }
            let ordered_positions: Vec<(f32, f32, f32, usize)> = if rtl {
                visual_positions.into_iter().rev().collect()
            } else {
                visual_positions
            };
            for (gx, gy, adv, gi) in ordered_positions {
                let g = &run.glyphs[gi];
                if !run.transparent_text && run.font_id != u32::MAX {
                    positioned.push(PositionedGlyph {
                        gid: g.gid,
                        x: gx,
                        y: gy,
                    });
                }
                if !run.is_hyphen && !g.cluster_text.is_empty() {
                    let adv = if adv.is_finite() && adv > 0.05 {
                        adv
                    } else {
                        run.font_size * 0.25
                    };
                    let raw = Rect::new(gx, gy - ascent, gx + adv, gy + descent);
                    let clipped = intersect_rect(raw, page_rect);
                    if clipped.is_finite() && !clipped.is_empty() {
                        line_glyphs.push(TextGlyph {
                            text: g.cluster_text.clone(),
                            rect: clipped,
                            size: run.font_size,
                            font_id: run.font_id,
                            weight: run.weight,
                            invisible: run.transparent_text,
                        });
                    }
                }
            }
            if !run.transparent_text && run.font_id != u32::MAX && !positioned.is_empty() {
                pb.cmds.push(DrawCmd::GlyphRun {
                    font_id: run.font_id,
                    font_size: run.font_size,
                    color: run.color,
                    glyphs: positioned,
                    synthetic_italic: run.synthetic_italic,
                    synthetic_bold: run.synthetic_bold,
                });
            }
            if let Some(link) = &run.link
                && run.width > 0.0
            {
                let rect = Rect::new(x + run.x, run_y0, x + run.x + run.width, run_y1);
                merge_link(&mut pb.links, rect, &link.target, link.is_noteref);
            }
        }
        if sem_role.is_some() {
            let line_text: String = line_glyphs
                .iter()
                .filter(|g| !g.invisible)
                .map(|g| g.text.as_str())
                .collect();
            if !line_text.trim().is_empty() {
                if !sem_text.is_empty() && !sem_text.ends_with(char::is_whitespace) {
                    sem_text.push(' ');
                }
                sem_text.push_str(&line_text);
            }
            for glyph in &line_glyphs {
                if glyph.invisible {
                    continue;
                }
                sem_rect = if sem_rect.is_finite() && !sem_rect.is_empty() {
                    union_rect(sem_rect, glyph.rect)
                } else {
                    glyph.rect
                };
            }
        }
        pb.glyphs.extend(line_glyphs);
        y += line.line_height.max(0.5);
    }
    if let Some(role) = sem_role
        && !normalize_sem_text(&sem_text).is_empty()
        && sem_rect.is_finite()
        && !sem_rect.is_empty()
    {
        pb.sem_leaf(sem_stack, role, sem_rect, &sem_text);
    }
    for (rect, alt) in sem_figures {
        pb.sem_leaf(sem_stack, SemanticRole::Figure, rect, &alt);
    }
    Ok(y - y_start)
}

#[allow(clippy::too_many_arguments)]
fn append_decor(
    decor: &BoxDecor,
    rect: Rect,
    env: &LayoutEnv<'_>,
    base_path: &str,
    sink: &mut Vec<DrawCmd>,
    rules: &mut Vec<Rect>,
    images: &mut Vec<Rect>,
    scale: f32,
) -> Result<()> {
    if !rect.is_finite() || rect.is_empty() {
        return Ok(());
    }
    let op = decor.opacity.clamp(0.0, 1.0);
    let wrapped = op < 0.999;
    if wrapped {
        sink.push(DrawCmd::PushOpacity(op));
    }
    if let Some(bg) = decor.bg_color {
        let color = fade_color(bg, op);
        push_round_rect(sink, rect, decor.radius, color);
    }
    if let Some(path) = &decor.bg_image {
        draw_background_image(sink, rect, path, decor.bg_size, env, base_path, op, images)?;
    }
    if !borders_blank(&decor.border) {
        let mut border_cmds: Vec<DrawCmd> = Vec::new();
        let mut border_rules: Vec<Rect> = Vec::new();
        push_border_cmds(
            &decor.border,
            rect,
            scale,
            &mut border_cmds,
            &mut border_rules,
        );
        if op < 0.999 {
            for c in &mut border_cmds {
                if let DrawCmd::FillRect { color, .. } = c {
                    *color = fade_color(*color, op);
                }
            }
        }
        sink.extend(border_cmds);
        rules.extend(border_rules);
    }
    if wrapped {
        sink.push(DrawCmd::PopOpacity);
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn draw_background_image(
    sink: &mut Vec<DrawCmd>,
    rect: Rect,
    path: &str,
    size: BgSize,
    env: &LayoutEnv<'_>,
    base_path: &str,
    opacity: f32,
    images: &mut Vec<Rect>,
) -> Result<()> {
    if !rect.is_finite() || rect.is_empty() {
        return Ok(());
    }
    let media = MediaRef {
        kind: MediaKind::Path(path.to_string()),
        alt: String::new(),
        width: None,
        height: None,
        max_width: None,
        max_height: None,
        link: None,
    };
    let nat_px = natural_media_size(&media, env);
    let nat = nat_px.map(|(w, h)| (w * 0.75, h * 0.75));
    let aspect = media_aspect(nat, rect.width() / rect.height().max(1.0));
    let target = match size {
        BgSize::Auto => {
            let (w, h) = nat.unwrap_or((rect.width(), rect.height()));
            Rect::new(rect.x0, rect.y0, rect.x0 + w, rect.y0 + h)
        }
        BgSize::Cover | BgSize::Contain => {
            let scale_x = rect.width() / (aspect * rect.height().max(1.0));
            let s = if matches!(size, BgSize::Cover) {
                scale_x.max(1.0)
            } else {
                scale_x.min(1.0)
            };
            let w = aspect * rect.height() * s;
            let h = rect.height() * s;
            let x0 = rect.x0 + (rect.width() - w) * 0.5;
            let y0 = rect.y0 + (rect.height() - h) * 0.5;
            Rect::new(x0, y0, x0 + w, y0 + h)
        }
        BgSize::Explicit(wd, hd) => {
            let w = wd
                .map(|d| d.resolve(rect.width()))
                .filter(|v| v.is_finite() && *v > 0.0);
            let h = hd
                .map(|d| d.resolve(rect.height()))
                .filter(|v| v.is_finite() && *v > 0.0);
            let (w, h) = match (w, h) {
                (Some(w), Some(h)) => (w, h),
                (Some(w), None) => (w, w / aspect),
                (None, Some(h)) => (h * aspect, h),
                (None, None) => (rect.width(), rect.height()),
            };
            Rect::new(rect.x0, rect.y0, rect.x0 + w, rect.y0 + h)
        }
    };
    if target.is_empty() {
        return Ok(());
    }
    let wrapped = opacity < 0.999;
    sink.push(DrawCmd::PushClipRect(rect));
    if wrapped {
        sink.push(DrawCmd::PushOpacity(opacity));
    }
    let mut tmp_rects: Vec<Rect> = Vec::new();
    let res = emit_media_cmds(
        sink,
        &mut tmp_rects,
        &media,
        target,
        false,
        false,
        env,
        base_path,
    );
    if wrapped {
        sink.push(DrawCmd::PopOpacity);
    }
    sink.push(DrawCmd::PopClip);
    match res {
        Err(Error::Cancelled) => Err(Error::Cancelled),
        _ => {
            for r in tmp_rects {
                let visible = intersect_rect(r, rect);
                if visible.is_finite() && !visible.is_empty() {
                    images.push(visible);
                }
            }
            Ok(())
        }
    }
}

struct Chunk {
    cmds: Vec<DrawCmd>,
    glyphs: Vec<TextGlyph>,
    images: Vec<Rect>,
    rules: Vec<Rect>,
    links: Vec<PageLink>,
    blocks: Vec<BlockSpan>,
    anchors: Vec<(String, f32)>,
    height: f32,
}

fn translate_cmd(cmd: &DrawCmd, dx: f32, dy: f32) -> DrawCmd {
    let tr = Affine::translate((f64::from(dx), f64::from(dy)));
    match cmd {
        DrawCmd::FillRect {
            rect,
            color,
            is_text,
        } => DrawCmd::FillRect {
            rect: rect.translate(dx, dy),
            color: *color,
            is_text: *is_text,
        },
        DrawCmd::FillPath {
            path,
            fill_rule,
            paint,
            transform,
            is_text,
        } => DrawCmd::FillPath {
            path: path.clone(),
            fill_rule: *fill_rule,
            paint: paint.clone(),
            transform: tr * *transform,
            is_text: *is_text,
        },
        DrawCmd::StrokePath {
            path,
            stroke,
            paint,
            transform,
        } => DrawCmd::StrokePath {
            path: path.clone(),
            stroke: stroke.clone(),
            paint: paint.clone(),
            transform: tr * *transform,
        },
        DrawCmd::GlyphRun {
            font_id,
            font_size,
            color,
            glyphs,
            synthetic_italic,
            synthetic_bold,
        } => DrawCmd::GlyphRun {
            font_id: *font_id,
            font_size: *font_size,
            color: *color,
            glyphs: glyphs
                .iter()
                .map(|g| PositionedGlyph {
                    gid: g.gid,
                    x: g.x + dx,
                    y: g.y + dy,
                })
                .collect(),
            synthetic_italic: *synthetic_italic,
            synthetic_bold: *synthetic_bold,
        },
        DrawCmd::Image {
            rect,
            image_key,
            is_cover,
            is_paper_sized,
        } => DrawCmd::Image {
            rect: rect.translate(dx, dy),
            image_key: image_key.clone(),
            is_cover: *is_cover,
            is_paper_sized: *is_paper_sized,
        },
        DrawCmd::InlineImage {
            rect,
            image,
            is_cover,
            is_paper_sized,
        } => DrawCmd::InlineImage {
            rect: rect.translate(dx, dy),
            image: Arc::clone(image),
            is_cover: *is_cover,
            is_paper_sized: *is_paper_sized,
        },
        DrawCmd::PushClipRect(rect) => DrawCmd::PushClipRect(rect.translate(dx, dy)),
        DrawCmd::PushClipPath { path, transform } => DrawCmd::PushClipPath {
            path: path.clone(),
            transform: tr * *transform,
        },
        DrawCmd::PopClip => DrawCmd::PopClip,
        DrawCmd::PushOpacity(v) => DrawCmd::PushOpacity(*v),
        DrawCmd::PopOpacity => DrawCmd::PopOpacity,
    }
}

fn draw_cmd_intersects(cmd: &DrawCmd, band: (f32, f32)) -> bool {
    let (y0, y1) = band;
    match cmd {
        DrawCmd::FillRect { rect, .. }
        | DrawCmd::Image { rect, .. }
        | DrawCmd::InlineImage { rect, .. } => rect.y1 > y0 && rect.y0 < y1,
        DrawCmd::GlyphRun { glyphs, .. } => glyphs.iter().any(|g| g.y >= y0 && g.y < y1),
        DrawCmd::FillPath { .. }
        | DrawCmd::StrokePath { .. }
        | DrawCmd::PushClipPath { .. }
        | DrawCmd::PushClipRect(_)
        | DrawCmd::PopClip
        | DrawCmd::PushOpacity(_)
        | DrawCmd::PopOpacity => true,
    }
}

#[allow(clippy::too_many_arguments)]
fn place_chunk(
    pb: &mut PageBuilder,
    chunk: &Chunk,
    dx: f32,
    dy: f32,
    band: Option<(f32, f32)>,
    clip_rect: Option<Rect>,
) {
    let wrapped_clip = if let Some(rect) = clip_rect {
        pb.cmds.push(DrawCmd::PushClipRect(rect));
        true
    } else {
        false
    };
    for cmd in &chunk.cmds {
        match cmd {
            DrawCmd::GlyphRun { glyphs, .. } => {
                if let Some((y0, y1)) = band {
                    let filtered: Vec<PositionedGlyph> = glyphs
                        .iter()
                        .filter(|g| g.y >= y0 && g.y < y1)
                        .cloned()
                        .collect();
                    if filtered.is_empty() {
                        continue;
                    }
                    if let DrawCmd::GlyphRun {
                        font_id,
                        font_size,
                        color,
                        synthetic_italic,
                        synthetic_bold,
                        ..
                    } = cmd
                    {
                        pb.cmds.push(DrawCmd::GlyphRun {
                            font_id: *font_id,
                            font_size: *font_size,
                            color: *color,
                            glyphs: filtered
                                .into_iter()
                                .map(|g| PositionedGlyph {
                                    gid: g.gid,
                                    x: g.x + dx,
                                    y: g.y + dy,
                                })
                                .collect(),
                            synthetic_italic: *synthetic_italic,
                            synthetic_bold: *synthetic_bold,
                        });
                    }
                } else {
                    pb.cmds.push(translate_cmd(cmd, dx, dy));
                }
            }
            DrawCmd::FillPath { .. } | DrawCmd::StrokePath { .. } => {
                if band.is_none_or(|(y0, _)| y0 <= 0.01) {
                    pb.cmds.push(translate_cmd(cmd, dx, dy));
                }
            }
            other => {
                if band.is_none_or(|b| draw_cmd_intersects(other, b)) {
                    pb.cmds.push(translate_cmd(other, dx, dy));
                }
            }
        }
    }
    for g in &chunk.glyphs {
        if band.is_none_or(|(y0, y1)| g.rect.y1 > y0 && g.rect.y0 < y1) {
            let mut ng = g.clone();
            ng.rect = g.rect.translate(dx, dy);
            pb.glyphs.push(ng);
        }
    }
    for r in &chunk.images {
        if band.is_none_or(|(y0, y1)| r.y1 > y0 && r.y0 < y1) {
            pb.images.push(r.translate(dx, dy));
        }
    }
    for r in &chunk.rules {
        if band.is_none_or(|(y0, y1)| r.y1 > y0 && r.y0 < y1) {
            pb.rules.push(r.translate(dx, dy));
        }
    }
    for l in &chunk.links {
        if band.is_none_or(|(y0, y1)| l.rect.y1 > y0 && l.rect.y0 < y1) {
            let mut nl = l.clone();
            nl.rect = l.rect.translate(dx, dy);
            pb.links.push(nl);
        }
    }
    for b in &chunk.blocks {
        if band.is_none_or(|(y0, y1)| b.y_bottom > y0 && b.y_top < y1) {
            pb.blocks.push(BlockSpan {
                block: b.block,
                char_start: b.char_start,
                char_end: b.char_end,
                y_top: b.y_top + dy,
                y_bottom: b.y_bottom + dy,
            });
        }
    }
    for (a, y) in &chunk.anchors {
        if band.is_none_or(|(y0, y1)| *y >= y0 && *y < y1) {
            pb.anchors.push((a.clone(), y + dy));
        }
    }
    if wrapped_clip {
        pb.cmds.push(DrawCmd::PopClip);
    }
}

fn page_content_bottom(page: &PageLayout) -> f32 {
    let mut bottom: f32 = 0.0;
    for b in &page.blocks {
        bottom = bottom.max(b.y_bottom);
    }
    for g in &page.glyphs {
        bottom = bottom.max(g.rect.y1);
    }
    for r in &page.images {
        bottom = bottom.max(r.y1);
    }
    for r in &page.rules {
        bottom = bottom.max(r.y1);
    }
    for l in &page.links {
        bottom = bottom.max(l.rect.y1);
    }
    for (_, y) in &page.anchors {
        bottom = bottom.max(*y);
    }
    for cmd in &page.cmds {
        match cmd {
            DrawCmd::FillRect {
                rect,
                is_text: false,
                ..
            } if rect.y1.is_finite() => {
                bottom = bottom.max(rect.y1);
            }
            DrawCmd::FillPath {
                path,
                transform,
                is_text: false,
                ..
            } => {
                let mut tr_path = path.clone();
                tr_path.apply_affine(*transform);
                let y1 = tr_path.bounding_box().y1 as f32;
                if y1.is_finite() {
                    bottom = bottom.max(y1);
                }
            }
            _ => {}
        }
    }
    bottom
}

fn build_chunk(pages: Vec<PageLayout>, fallback_height: f32) -> Chunk {
    let mut chunk = Chunk {
        cmds: Vec::new(),
        glyphs: Vec::new(),
        images: Vec::new(),
        rules: Vec::new(),
        links: Vec::new(),
        blocks: Vec::new(),
        anchors: Vec::new(),
        height: 0.0,
    };
    let mut offset = 0.0f32;
    for page in pages {
        let bottom = page_content_bottom(&page).max(0.0);
        if bottom <= 0.01 && !page.cmds.is_empty() {
            for c in page.cmds {
                chunk.cmds.push(translate_cmd(&c, 0.0, offset));
            }
            chunk.glyphs.extend(page.glyphs.into_iter().map(|mut g| {
                g.rect = g.rect.translate(0.0, offset);
                g
            }));
            continue;
        }
        for c in page.cmds {
            chunk.cmds.push(translate_cmd(&c, 0.0, offset));
        }
        chunk.glyphs.extend(page.glyphs.into_iter().map(|mut g| {
            g.rect = g.rect.translate(0.0, offset);
            g
        }));
        chunk
            .images
            .extend(page.images.into_iter().map(|r| r.translate(0.0, offset)));
        chunk
            .rules
            .extend(page.rules.into_iter().map(|r| r.translate(0.0, offset)));
        chunk.links.extend(page.links.into_iter().map(|mut l| {
            l.rect = l.rect.translate(0.0, offset);
            l
        }));
        chunk
            .blocks
            .extend(page.blocks.into_iter().map(|b| BlockSpan {
                block: b.block,
                char_start: b.char_start,
                char_end: b.char_end,
                y_top: b.y_top + offset,
                y_bottom: b.y_bottom + offset,
            }));
        chunk
            .anchors
            .extend(page.anchors.into_iter().map(|(a, y)| (a, y + offset)));
        let advance = if bottom > 0.01 { bottom } else { 0.0 };
        offset += advance;
        chunk.height = offset.max(chunk.height);
    }
    if chunk.height <= 0.01 {
        chunk.height = fallback_height;
    }
    chunk
}

fn code_block_style(style: &ComputedStyle) -> ComputedStyle {
    let mut out = style.clone();
    if out.background_color.is_none() {
        out.background_color = Some(Color::rgba(0, 0, 0, 12));
    }
    if borders_blank(&out.border) {
        let thin = BorderEdge {
            width_pt: 0.5,
            style: BorderStyle::Solid,
            color: Some(Color::rgba(0, 0, 0, 40)),
        };
        out.border = Borders {
            top: thin,
            right: thin,
            bottom: thin,
            left: thin,
        };
    }
    if out.padding.top == 0.0
        && out.padding.right == 0.0
        && out.padding.bottom == 0.0
        && out.padding.left == 0.0
    {
        out.padding = Edges {
            top: 6.0,
            right: 7.0,
            bottom: 6.0,
            left: 7.0,
        };
    }
    if out.border_radius_pt <= 0.0 {
        out.border_radius_pt = 3.0;
    }
    out
}

fn blockquote_style(style: &ComputedStyle) -> ComputedStyle {
    let mut out = style.clone();
    let rtl = style.direction == Direction::Rtl;
    let accent = BorderEdge {
        width_pt: 2.5,
        style: BorderStyle::Solid,
        color: Some(Color::rgba(0, 0, 0, 60)),
    };
    if rtl {
        if !out.border.right.visible() {
            out.border.right = accent;
            if out.padding.right < 10.0 {
                out.padding.right = 10.0;
            }
        }
    } else if !out.border.left.visible() {
        out.border.left = accent;
        if out.padding.left < 10.0 {
            out.padding.left = 10.0;
        }
    }
    out
}

struct Flow<'e, 'o, 'a> {
    env: &'e LayoutEnv<'a>,
    opts: &'o LayoutOptions,
    mode: Mode,
    page_w: f32,
    page_h: f32,
    y_top: f32,
    y_bot: f32,
    content_h: f32,
    pages: Vec<PageLayout>,
    cur: Option<PageBuilder>,
    anchors: FxHashMap<String, (usize, f32)>,
    budget: Budget<'a>,
    pending_margin: f32,
    /// Margin already applied directly above the cursor, as (page, y, margin). It only
    /// counts while the cursor is still there: a first child's top margin then collapses
    /// into it, and any border, padding or content in between ends the collapse.
    margin_above: (usize, f32, f32),
    /// A visible box's top border or padding is on the current page, so margins below it
    /// aren't at the page's top edge and apply even before any content.
    edge_above: bool,
    pending_break_after: bool,
    after_heading: bool,
    opacity_stack: Vec<f32>,
    open_box_pad_top: f32,
    base_path: String,
    sem_stack: Vec<SemanticRole>,
}

impl<'e, 'o, 'a> Flow<'e, 'o, 'a> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        env: &'e LayoutEnv<'a>,
        opts: &'o LayoutOptions,
        mode: Mode,
        page_w: f32,
        page_h: f32,
        y_top: f32,
        y_bot: f32,
        base_path: &str,
    ) -> Self {
        Self {
            env,
            opts,
            mode,
            page_w,
            page_h,
            y_top,
            y_bot,
            content_h: (y_bot - y_top).max(MIN_CONTENT_PT),
            pages: Vec::new(),
            cur: None,
            anchors: FxHashMap::default(),
            budget: Budget::new(env.limits, env.cancel),
            pending_margin: 0.0,
            margin_above: (0, 0.0, 0.0),
            edge_above: false,
            pending_break_after: false,
            after_heading: false,
            opacity_stack: Vec::new(),
            open_box_pad_top: 0.0,
            base_path: base_path.to_string(),
            sem_stack: Vec::new(),
        }
    }

    fn sem_push(&mut self, role: SemanticRole) {
        self.sem_stack.push(role);
    }

    fn sem_pop(&mut self) {
        self.sem_stack.pop();
        if let Some(cur) = self.cur.as_mut() {
            cur.sem_close_to(self.sem_stack.len());
        }
    }

    fn sem_leaf(&mut self, role: SemanticRole, rect: Rect, label: &str) {
        if let Some(cur) = self.cur.as_mut() {
            cur.sem_leaf(&self.sem_stack, role, rect, label);
        }
    }

    fn page_seq(&self) -> usize {
        self.pages.len()
    }

    fn ensure_page(&mut self) -> Result<()> {
        if self.cur.is_some() {
            return Ok(());
        }
        self.budget.tick_op()?;
        if self.pages.len() + 1 > self.env.limits.max_pages_per_chapter {
            return Err(Error::limit("chapter page count exceeds limit"));
        }
        let mut pb = PageBuilder::new(
            self.page_w,
            self.page_h,
            self.env.spine,
            self.env.is_fxl,
            self.env.spread,
        );
        pb.y = self.y_top;
        for &op in &self.opacity_stack {
            pb.cmds.push(DrawCmd::PushOpacity(op));
        }
        self.cur = Some(pb);
        Ok(())
    }

    fn new_page(&mut self) -> Result<()> {
        self.budget.tick_op()?;
        if let Some(mut pb) = self.cur.take() {
            for _ in 0..self.opacity_stack.len() {
                pb.cmds.push(DrawCmd::PopOpacity);
            }
            self.pages.push(pb.finish());
        }
        if self.pages.len() + 1 > self.env.limits.max_pages_per_chapter {
            return Err(Error::limit("chapter page count exceeds limit"));
        }
        let mut pb = PageBuilder::new(
            self.page_w,
            self.page_h,
            self.env.spine,
            self.env.is_fxl,
            self.env.spread,
        );
        pb.y = self.y_top + self.open_box_pad_top.min(self.content_h * 0.15).max(0.0);
        for &op in &self.opacity_stack {
            pb.cmds.push(DrawCmd::PushOpacity(op));
        }
        self.cur = Some(pb);
        self.pending_margin = 0.0;
        self.edge_above = false;
        self.after_heading = false;
        Ok(())
    }

    fn request_break(&mut self) -> Result<()> {
        let has = self.cur.as_ref().is_some_and(|c| c.has_content);
        if has {
            self.new_page()?;
        }
        self.pending_margin = 0.0;
        self.pending_break_after = false;
        Ok(())
    }

    fn cur_has_content(&self) -> bool {
        self.cur.as_ref().is_some_and(|c| c.has_content)
    }

    fn cur_y(&self) -> f32 {
        self.cur.as_ref().map_or(self.y_top, |c| c.y)
    }

    fn remaining_h(&self) -> f32 {
        match &self.cur {
            Some(c) => (self.y_bot - c.y).max(0.0),
            None => self.content_h,
        }
    }

    /// What `margin` still adds at the cursor after collapsing with the margin already there.
    fn margin_gap(&self, margin: f32) -> f32 {
        let (page, y, applied) = self.margin_above;
        if page == self.page_seq() && y == self.cur_y() {
            (margin - applied).max(0.0)
        } else {
            margin.max(0.0)
        }
    }

    fn add_anchor(&mut self, name: &str, y: f32) {
        let page_idx = self.pages.len();
        self.anchors
            .entry(name.to_string())
            .or_insert((page_idx, y));
        if let Some(cur) = self.cur.as_mut() {
            cur.anchors.push((name.to_string(), y));
        }
    }

    fn begin_box(
        &mut self,
        style: &ComputedStyle,
        x: f32,
        w: f32,
        block_id: u32,
        anchors: &[String],
    ) -> Result<BlockBox> {
        if style.break_before == BreakRule::Page || self.pending_break_after {
            self.request_break()?;
        }
        let scale = self.mode.font_scale;
        let has_content = self.cur_has_content();
        let raw_margin = self.pending_margin.max(style.margin.top * scale);
        // With nothing on the page yet there's no breaking to a fresh one, so cap the
        // collapsed top margin before computing the incremental gap and keep `cur.y`
        // within the page's content area.
        let margin = if has_content {
            raw_margin
        } else {
            raw_margin.min(self.content_h * 0.15)
        };
        let gap = self.margin_gap(margin);
        if has_content && self.cur_y() + gap > self.y_bot - 0.5 {
            self.new_page()?;
        } else if gap > 0.0 && (has_content || self.edge_above) {
            let room = if has_content {
                gap
            } else {
                gap.min(self.remaining_h())
            };
            if let Some(cur) = self.cur.as_mut() {
                cur.y += room;
            }
            self.margin_above = (self.page_seq(), self.cur_y(), margin);
        }
        self.pending_margin = 0.0;
        self.ensure_page()?;
        let w = w.max(0.0);
        let mut ml = if style.margin_left_auto {
            0.0
        } else {
            (style.margin.left * scale).max(0.0)
        };
        let mut mr = if style.margin_right_auto {
            0.0
        } else {
            (style.margin.right * scale).max(0.0)
        };
        let min_remaining = if w < 40.0 { w } else { (w * 0.4).max(40.0) };
        let max_margins = (w - min_remaining).max(0.0);
        let margins_total = ml + mr;
        if margins_total > max_margins && margins_total > 0.0 {
            let factor = max_margins / margins_total;
            ml *= factor;
            mr *= factor;
        }
        let avail_w = (w - ml - mr).max(0.0);
        let mut box_w = avail_w;
        if let Some(width) = style.width {
            let val = width.resolve(avail_w);
            if val.is_finite() && val > 0.0 {
                box_w = val;
            }
        }
        if let Some(min_w) = style.min_width {
            let val = min_w.resolve(avail_w);
            if val.is_finite() {
                box_w = box_w.max(val);
            }
        }
        if let Some(max_w) = style.max_width {
            let val = max_w.resolve(avail_w);
            if val.is_finite() {
                box_w = box_w.min(val);
            }
        }
        box_w = box_w.clamp(0.0, avail_w);
        let mut box_x = x + ml;
        if style.margin_left_auto && style.margin_right_auto {
            box_x = x + ml + (avail_w - box_w) * 0.5;
        } else if style.margin_left_auto {
            box_x = x + ml + (avail_w - box_w);
        }
        let bw = border_widths(&style.border, scale);
        let pad = scaled_edges(style.padding, scale);
        let inner_x = box_x + bw.left + pad.left;
        let inner_w = (box_w - bw.left - bw.right - pad.left - pad.right).max(1.0);
        let outer_top = self.cur_y();
        let top_edge = bw.top + pad.top;
        if top_edge > 0.0 {
            if let Some(cur) = self.cur.as_mut() {
                cur.y += top_edge;
            }
            self.edge_above = true;
            self.margin_above = (0, 0.0, 0.0);
        }
        let opacity = style.opacity;
        let mut opacity_started = false;
        if opacity.is_finite() && opacity < 0.999 {
            let op = opacity.clamp(0.0, 1.0);
            self.opacity_stack.push(op);
            if let Some(cur) = self.cur.as_mut() {
                cur.cmds.push(DrawCmd::PushOpacity(op));
            }
            opacity_started = true;
        }
        for a in anchors {
            self.add_anchor(a, outer_top);
        }
        if let Some(cur) = self.cur.as_mut()
            && !cur.start_set
        {
            cur.start = FlowLocation {
                spine: self.env.spine,
                block: block_id,
                char_offset: 0,
                anchor: anchors.first().cloned(),
            };
            cur.start_set = true;
        }
        let start_page = self.page_seq();
        let have_decor = style.background_color.is_some_and(|c| !c.is_transparent())
            || style.background_image.is_some()
            || !borders_blank(&style.border);
        if have_decor {
            self.open_box_pad_top += top_edge;
        }
        let (start_block_len, start_glyph_len, start_image_len, start_rule_len) =
            match self.cur.as_ref() {
                Some(cur) => (
                    cur.blocks.len(),
                    cur.glyphs.len(),
                    cur.images.len(),
                    cur.rules.len(),
                ),
                None => (0, 0, 0, 0),
            };
        Ok(BlockBox {
            x: box_x,
            w: box_w,
            inner_x,
            inner_w,
            outer_top,
            start_page,
            start_block_len,
            start_glyph_len,
            start_image_len,
            start_rule_len,
            pad_top: pad.top,
            border_top: bw.top,
            open_pad_pushed: have_decor,
            decor: BoxDecor {
                bg_color: style.background_color,
                bg_image: style.background_image.clone(),
                bg_size: style.background_size,
                border: style.border,
                radius: style.border_radius_pt * scale,
                opacity: if opacity.is_finite() {
                    opacity.clamp(0.0, 1.0)
                } else {
                    1.0
                },
            },
            pad_bottom: pad.bottom,
            border_bottom: bw.bottom,
            opacity_started,
            margin_bottom: style.margin.bottom * scale,
            break_after: style.break_after,
        })
    }

    fn end_box(&mut self, bx: BlockBox) -> Result<()> {
        self.ensure_page()?;
        let edge = bx.border_bottom + bx.pad_bottom;
        // The last child's bottom margin stays inside a box with a bottom border or padding,
        // cut short at the page's end; otherwise it collapses with the box's own (CSS 2.1
        // 8.3.1). A background alone doesn't keep it inside.
        let margin_bottom = if edge > 0.0 {
            let room = (self.y_bot - self.cur_y() - edge).max(0.0);
            let gap = self.margin_gap(self.pending_margin).min(room);
            if let Some(cur) = self.cur.as_mut() {
                cur.y += gap + edge;
            }
            self.edge_above = true;
            self.margin_above = (0, 0.0, 0.0);
            bx.margin_bottom
        } else {
            self.pending_margin.max(bx.margin_bottom)
        };
        let outer_bottom = self.cur_y();
        if bx.opacity_started {
            if let Some(cur) = self.cur.as_mut() {
                cur.cmds.push(DrawCmd::PopOpacity);
            }
            self.opacity_stack.pop();
        }
        let cur_idx = self.pages.len();
        let scale = self.mode.font_scale;
        let mut decor_cmds: Vec<DrawCmd> = Vec::new();
        let mut decor_rules: Vec<Rect> = Vec::new();
        let mut decor_images: Vec<Rect> = Vec::new();
        let have_decor = bx.decor.bg_color.is_some_and(|c| !c.is_transparent())
            || bx.decor.bg_image.is_some()
            || !borders_blank(&bx.decor.border);
        if bx.open_pad_pushed {
            self.open_box_pad_top = (self.open_box_pad_top - (bx.pad_top + bx.border_top)).max(0.0);
        }
        // Finished pages spanned by this box.
        let mut start_page = bx.start_page;
        let mut start_on_original = true;
        if have_decor && start_page < cur_idx {
            let start_has_content = self.pages.get(start_page).is_some_and(|page| {
                page.blocks.len() > bx.start_block_len
                    || page.glyphs.len() > bx.start_glyph_len
                    || page.images.len() > bx.start_image_len
                    || page.rules.len() > bx.start_rule_len
            });
            if !start_has_content {
                // The box began at the bottom of its first page and its child content
                // broke before painting anything there. Skip that empty fragment and
                // make the first page with real content the box's visual start.
                start_on_original = false;
                start_page = cur_idx;
                for page_idx in (bx.start_page + 1)..cur_idx {
                    if self
                        .pages
                        .get(page_idx)
                        .is_some_and(page_has_visual_content)
                    {
                        start_page = page_idx;
                        break;
                    }
                }
            }
        }
        if have_decor && start_page < cur_idx {
            for page_idx in start_page..cur_idx {
                if page_idx > start_page
                    && !self
                        .pages
                        .get(page_idx)
                        .is_some_and(page_has_visual_content)
                {
                    continue;
                }
                decor_cmds.clear();
                decor_rules.clear();
                decor_images.clear();
                let top = if page_idx == start_page && start_on_original {
                    bx.outer_top
                } else {
                    self.y_top
                };
                let frag = Rect::new(bx.x, top, bx.x + bx.w, self.y_bot);
                append_decor(
                    &bx.decor,
                    frag,
                    self.env,
                    &self.base_path,
                    &mut decor_cmds,
                    &mut decor_rules,
                    &mut decor_images,
                    scale,
                )?;
                if let Some(page) = self.pages.get_mut(page_idx) {
                    let mut merged: Vec<DrawCmd> = std::mem::take(&mut decor_cmds);
                    merged.extend(std::mem::take(&mut page.cmds));
                    page.cmds = merged;
                    page.rules.extend(decor_rules.iter().copied());
                    page.images.extend(decor_images.iter().copied());
                }
            }
        }
        if have_decor {
            decor_cmds.clear();
            decor_rules.clear();
            decor_images.clear();
            let top = if start_page == cur_idx && start_on_original {
                bx.outer_top
            } else {
                self.y_top
            };
            let frag = Rect::new(bx.x, top, bx.x + bx.w, outer_bottom);
            append_decor(
                &bx.decor,
                frag,
                self.env,
                &self.base_path,
                &mut decor_cmds,
                &mut decor_rules,
                &mut decor_images,
                scale,
            )?;
            if let Some(cur) = self.cur.as_mut() {
                cur.back.extend(decor_cmds);
                cur.rules.extend(decor_rules);
                cur.images.extend(decor_images);
            }
        }
        self.pending_margin = margin_bottom;
        if bx.break_after == BreakRule::Page {
            self.pending_break_after = true;
        }
        Ok(())
    }

    fn draw_lines_fragment(
        &mut self,
        lines: &[ShapedLine],
        x: f32,
        y0: f32,
        direction: Direction,
        block_id: u32,
        sem_role: SemanticRole,
    ) -> Result<()> {
        self.ensure_page()?;
        let (h, anchors) = {
            let Flow {
                env,
                cur,
                base_path,
                sem_stack,
                ..
            } = self;
            let cur = match cur.as_mut() {
                Some(c) => c,
                None => return Ok(()),
            };
            let before_anchors = cur.anchors.len();
            let h = draw_lines_into_page(
                cur,
                lines,
                x,
                y0,
                direction,
                block_id,
                env,
                base_path,
                env.spine,
                true,
                sem_stack,
                Some(sem_role),
            )?;
            let new_anchors = cur.anchors[before_anchors..].to_vec();
            (h, new_anchors)
        };
        if let Some(cur) = self.cur.as_mut() {
            cur.y += h;
        }
        let page_idx = self.pages.len();
        for (name, y) in anchors {
            self.anchors.entry(name).or_insert((page_idx, y));
        }
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn place_shaped_lines(
        &mut self,
        lines: &[ShapedLine],
        x: f32,
        direction: Direction,
        block_id: u32,
        orphans: usize,
        widows: usize,
        after_heading: bool,
        sem_role: SemanticRole,
    ) -> Result<()> {
        if lines.is_empty() {
            return Ok(());
        }
        let orphans = orphans.clamp(1, 8);
        let widows = widows.clamp(1, 8);
        let mut idx = 0usize;
        while idx < lines.len() {
            self.ensure_page()?;
            let avail = self.remaining_h();
            let mut fit = 0usize;
            let mut h_fit = 0.0f32;
            while idx + fit < lines.len() {
                let lh = lines[idx + fit].line_height.max(0.1);
                if h_fit + lh <= avail + 0.01 {
                    h_fit += lh;
                    fit += 1;
                } else {
                    break;
                }
            }
            let remaining = lines.len() - idx;
            if fit >= remaining {
                let y0 = self.cur_y();
                self.draw_lines_fragment(&lines[idx..], x, y0, direction, block_id, sem_role)?;
                self.pending_margin = 0.0;
                return Ok(());
            }
            let page_has = self.cur_has_content();
            if fit == 0 {
                if page_has {
                    self.new_page()?;
                    continue;
                }
                fit = 1;
                h_fit = lines[idx].line_height.max(0.1);
            }
            let mut take = fit;
            if remaining - take < widows {
                let max_take = remaining.saturating_sub(widows);
                if max_take > 0 && max_take < take {
                    take = max_take;
                }
                if take == 0 {
                    take = 1;
                }
            }
            if page_has && take < orphans {
                let rem_h: f32 = lines[idx..].iter().map(|l| l.line_height.max(0.1)).sum();
                // After a heading, prefer leaving at least its first following line
                // on the page over moving the whole block and stranding the heading.
                if rem_h <= self.content_h + 0.01 && !after_heading {
                    self.new_page()?;
                    continue;
                }
            }
            let y0 = self.cur_y();
            self.draw_lines_fragment(
                &lines[idx..idx + take],
                x,
                y0,
                direction,
                block_id,
                sem_role,
            )?;
            let _ = h_fit;
            self.pending_margin = 0.0;
            idx += take;
            if idx < lines.len() {
                self.new_page()?;
            }
        }
        Ok(())
    }

    fn estimate_min_block(&mut self, block: &Block, w: f32) -> Result<f32> {
        if block.style.display == Display::None {
            return Ok(0.0);
        }
        let scale = self.mode.font_scale;
        let fs = block.style.font_size_pt * scale;
        let is_heading = matches!(block.kind, BlockKind::Heading { .. });
        let lh =
            (fs * effective_line_height(&block.style, self.opts, &self.mode, is_heading)).max(1.0);
        let pad_v = (block.style.padding.top + block.style.padding.bottom) * scale;
        let border_v = border_widths(&block.style.border, scale).top
            + border_widths(&block.style.border, scale).bottom;
        Ok(match &block.kind {
            BlockKind::Heading { inlines, .. } => {
                let shaped = shape_inlines(
                    inlines,
                    &block.style,
                    self.opts,
                    self.env,
                    &self.mode,
                    w,
                    block.style.text_align,
                    true,
                    false,
                    &mut self.budget,
                )?;
                let h: f32 = shaped.lines.iter().map(|l| l.line_height.max(0.5)).sum();
                h + pad_v + border_v
            }
            BlockKind::Paragraph { .. } => (lh * 2.0).min(self.content_h) + pad_v + border_v,
            BlockKind::CodeBlock { .. } => (lh * 2.0).min(self.content_h) + pad_v + border_v + 12.0,
            BlockKind::Rule => 0.75 + lh * 0.6,
            BlockKind::Image(media) => {
                let (_, h) = measure_media(media, w.max(1.0), self.content_h, self.env, true);
                h + pad_v + border_v
            }
            BlockKind::Figure { blocks, caption } => {
                let mut sum = 0.0f32;
                if let Some(b) = blocks.first() {
                    sum += self.estimate_min_block(b, w)?;
                }
                if let Some(b) = caption.first() {
                    sum += self.estimate_min_block(b, w)?;
                }
                if sum <= 0.0 {
                    lh
                } else {
                    sum.min(self.content_h)
                }
            }
            BlockKind::Blockquote { blocks } | BlockKind::Container { blocks } => {
                match blocks.first() {
                    Some(b) => {
                        (self.estimate_min_block(b, w)? + pad_v + border_v).min(self.content_h)
                    }
                    None => (lh + pad_v + border_v).min(self.content_h),
                }
            }
            BlockKind::List { items, .. } => match items.first().and_then(|it| it.blocks.first()) {
                Some(b) => (self.estimate_min_block(b, w)? + pad_v + border_v).min(self.content_h),
                None => (lh + pad_v + border_v).min(self.content_h),
            },
            BlockKind::Table(_) => (lh * 2.0).min(self.content_h) + pad_v + border_v,
        })
    }

    fn keep_heading_with_next(&mut self, blocks: &[Block], idx: usize, w: f32) -> Result<()> {
        let first = &blocks[idx];
        if first.style.break_before == BreakRule::Page || self.pending_break_after {
            return Ok(());
        }
        if !self.cur_has_content() {
            return Ok(());
        }
        let mut chain_end = idx;
        while chain_end < blocks.len()
            && chain_end - idx < 4
            && matches!(blocks[chain_end].kind, BlockKind::Heading { .. })
        {
            chain_end += 1;
        }
        let scale = self.mode.font_scale;
        let mut needed = 0.0f32;
        let mut prev_margin_bottom = 0.0f32;
        for b in &blocks[idx..chain_end] {
            if prev_margin_bottom > 0.0 {
                needed += prev_margin_bottom.max(b.style.margin.top * scale);
            }
            needed += self.estimate_min_block(b, w)?;
            prev_margin_bottom = b.style.margin.bottom * scale;
        }
        if let Some(next) = blocks.get(chain_end) {
            needed += prev_margin_bottom.max(next.style.margin.top * scale);
            let next_h = match &next.kind {
                BlockKind::List { items, .. } => {
                    if let Some(first_item) = items.first()
                        && let Some(b) = first_item.blocks.first()
                    {
                        let h = self.estimate_min_block(b, w)?;
                        if self.after_heading {
                            let fs = b.style.font_size_pt * scale;
                            let lh = fs
                                * effective_line_height(
                                    &b.style,
                                    self.opts,
                                    &self.mode,
                                    matches!(b.kind, BlockKind::Heading { .. }),
                                );
                            (h - lh.max(1.0)).max(lh.max(1.0))
                        } else {
                            h
                        }
                    } else {
                        let fs = next.style.font_size_pt * scale;
                        fs * effective_line_height(&next.style, self.opts, &self.mode, false) * 1.5
                    }
                }
                _ => {
                    let h = self.estimate_min_block(next, w)?;
                    if self.after_heading
                        && matches!(
                            next.kind,
                            BlockKind::Paragraph { .. } | BlockKind::CodeBlock { .. }
                        )
                    {
                        let fs = next.style.font_size_pt * scale;
                        let lh = fs
                            * effective_line_height(
                                &next.style,
                                self.opts,
                                &self.mode,
                                matches!(next.kind, BlockKind::Heading { .. }),
                            );
                        (h - lh.max(1.0)).max(lh.max(1.0))
                    } else {
                        h
                    }
                }
            };
            needed += next_h.min(self.content_h * 0.5).max(1.0);
        } else {
            return Ok(());
        }
        if needed > self.content_h {
            needed = self.content_h;
        }
        let gap = self.margin_gap(
            self.pending_margin
                .max(first.style.margin.top * self.mode.font_scale),
        );
        let y = self.cur_y() + gap;
        if y + needed > self.y_bot + 0.01 && needed <= self.content_h + 0.01 {
            self.request_break()?;
        }
        Ok(())
    }

    /// Minimum height needed on the current page so a container with a top border or padding
    /// does not open empty near a page bottom and lose its first child's top margin after the
    /// child breaks to the next page.
    fn container_first_need(
        &mut self,
        block: &Block,
        effective: &ComputedStyle,
        w: f32,
        allow_align: bool,
    ) -> Result<Option<f32>> {
        let children: &[Block] = match &block.kind {
            BlockKind::Container { blocks } | BlockKind::Blockquote { blocks } => blocks,
            BlockKind::Figure { blocks, caption } => {
                if !blocks.is_empty() {
                    blocks
                } else {
                    caption
                }
            }
            BlockKind::List { items, .. } => {
                if let Some(item) = items.iter().find(|it| it.style.display != Display::None) {
                    &item.blocks
                } else {
                    return Ok(None);
                }
            }
            _ => return Ok(None),
        };
        let scale = self.mode.font_scale;
        let bw = border_widths(&effective.border, scale);
        let pad = scaled_edges(effective.padding, scale);
        let top_edge = bw.top + pad.top;
        if top_edge <= 0.0 {
            return Ok(None);
        }
        let w = w.max(0.0);
        let mut ml = if effective.margin_left_auto {
            0.0
        } else {
            (effective.margin.left * scale).max(0.0)
        };
        let mut mr = if effective.margin_right_auto {
            0.0
        } else {
            (effective.margin.right * scale).max(0.0)
        };
        let min_remaining = if w < 40.0 { w } else { (w * 0.4).max(40.0) };
        let max_margins = (w - min_remaining).max(0.0);
        let margins_total = ml + mr;
        if margins_total > max_margins && margins_total > 0.0 {
            let factor = max_margins / margins_total;
            ml *= factor;
            mr *= factor;
        }
        let avail_w = (w - ml - mr).max(0.0);
        let mut box_w = avail_w;
        if let Some(width) = effective.width {
            let val = width.resolve(avail_w);
            if val.is_finite() && val > 0.0 {
                box_w = val;
            }
        }
        if let Some(min_w) = effective.min_width {
            let val = min_w.resolve(avail_w);
            if val.is_finite() {
                box_w = box_w.max(val);
            }
        }
        if let Some(max_w) = effective.max_width {
            let val = max_w.resolve(avail_w);
            if val.is_finite() {
                box_w = box_w.min(val);
            }
        }
        box_w = box_w.clamp(0.0, avail_w);
        let inner_w = (box_w - bw.left - bw.right - pad.left - pad.right).max(1.0);

        let mut child_mt = 0.0f32;
        let mut cur_blocks = children;
        let mut target: Option<&Block> = None;
        for _ in 0..16 {
            let Some(first) = cur_blocks.iter().find(|b| b.style.display != Display::None) else {
                break;
            };
            child_mt = child_mt.max((first.style.margin.top * scale).max(0.0));
            let f_bw = border_widths(&first.style.border, scale);
            let f_pad = scaled_edges(first.style.padding, scale);
            if f_bw.top + f_pad.top == 0.0
                && let BlockKind::Container { blocks } = &first.kind
                && !blocks.is_empty()
            {
                cur_blocks = blocks;
                continue;
            }
            target = Some(first);
            break;
        }
        let Some(first) = target else {
            return Ok(None);
        };
        let min_h = match &first.kind {
            BlockKind::Paragraph { inlines } => {
                let align = effective_align(&first.style, allow_align, self.opts, &self.mode);
                let shaped = shape_inlines(
                    inlines,
                    &first.style,
                    self.opts,
                    self.env,
                    &self.mode,
                    inner_w,
                    align,
                    false,
                    false,
                    &mut self.budget,
                )?;
                let orphans = usize::from(first.style.orphans.clamp(1, 8));
                let widows = usize::from(first.style.widows.clamp(1, 8));
                let take = if shaped.lines.len() < orphans + widows {
                    shaped.lines.len()
                } else {
                    orphans
                };
                let lines_h: f32 = shaped
                    .lines
                    .iter()
                    .take(take)
                    .map(|l| l.line_height.max(0.1))
                    .sum();
                let fpad = (first.style.padding.top + first.style.padding.bottom) * scale;
                let fbw = border_widths(&first.style.border, scale);
                lines_h + fpad + fbw.top + fbw.bottom
            }
            _ => self.estimate_min_block(first, inner_w)?,
        };
        if min_h <= 0.0 {
            return Ok(None);
        }
        Ok(Some(top_edge + child_mt + min_h))
    }

    fn render_block(&mut self, block: &Block, x: f32, w: f32, allow_align: bool) -> Result<()> {
        let style = &block.style;
        if style.display == Display::None {
            return Ok(());
        }
        let owned = match &block.kind {
            BlockKind::CodeBlock { .. } => Some(code_block_style(style)),
            BlockKind::Blockquote { .. } => Some(blockquote_style(style)),
            BlockKind::Rule => {
                // The rule itself draws the single visible line; suppress the box border
                // so a styled <hr> cannot paint a second parallel line.
                let mut s = style.clone();
                s.border = Borders::default();
                Some(s)
            }
            _ => None,
        };
        let effective = owned.as_ref().unwrap_or(style);
        if effective.break_before != BreakRule::Page
            && !self.pending_break_after
            && self.cur_has_content()
            && let Some(need) = self.container_first_need(block, effective, w, allow_align)?
            && need <= self.content_h + 0.01
        {
            let gap = self.margin_gap(
                self.pending_margin
                    .max(effective.margin.top * self.mode.font_scale),
            );
            if self.cur_y() + gap + need > self.y_bot + 0.01 {
                self.request_break()?;
            }
        }
        let bx = self.begin_box(effective, x, w, block.id, &block.anchors)?;
        let after_heading = self.after_heading;
        let is_heading = matches!(block.kind, BlockKind::Heading { .. });
        self.after_heading = false;
        let result = self.render_block_inner(block, &bx, allow_align, after_heading);
        self.end_box(bx)?;
        if result.is_ok() {
            self.after_heading = is_heading;
        }
        result
    }

    fn render_block_inner(
        &mut self,
        block: &Block,
        bx: &BlockBox,
        allow_align: bool,
        after_heading: bool,
    ) -> Result<()> {
        let style = &block.style;
        let scale = self.mode.font_scale;
        match &block.kind {
            BlockKind::Heading { level, inlines } => {
                let sem_role = SemanticRole::Heading {
                    level: (*level).clamp(1, 6),
                };
                let align = style.text_align;
                let shaped = shape_inlines(
                    inlines,
                    style,
                    self.opts,
                    self.env,
                    &self.mode,
                    bx.inner_w,
                    align,
                    true,
                    false,
                    &mut self.budget,
                )?;
                let orphans = usize::from(style.orphans.clamp(1, 4));
                let widows = usize::from(style.widows.clamp(1, 4));
                self.place_shaped_lines(
                    &shaped.lines,
                    bx.inner_x,
                    shaped.direction,
                    block.id,
                    orphans,
                    widows,
                    false,
                    sem_role,
                )
            }
            BlockKind::Paragraph { inlines } => {
                let align = effective_align(style, allow_align, self.opts, &self.mode);
                let shaped = shape_inlines(
                    inlines,
                    style,
                    self.opts,
                    self.env,
                    &self.mode,
                    bx.inner_w,
                    align,
                    false,
                    false,
                    &mut self.budget,
                )?;
                let orphans = usize::from(style.orphans.clamp(1, 8));
                let widows = usize::from(style.widows.clamp(1, 8));
                self.place_shaped_lines(
                    &shaped.lines,
                    bx.inner_x,
                    shaped.direction,
                    block.id,
                    orphans,
                    widows,
                    after_heading,
                    SemanticRole::Paragraph,
                )
            }
            BlockKind::CodeBlock { inlines } => {
                let shaped = shape_inlines(
                    inlines,
                    style,
                    self.opts,
                    self.env,
                    &self.mode,
                    bx.inner_w.max(1.0),
                    TextAlign::Start,
                    false,
                    true,
                    &mut self.budget,
                )?;
                let _ = scale;
                self.place_shaped_lines(
                    &shaped.lines,
                    bx.inner_x,
                    shaped.direction,
                    block.id,
                    1,
                    1,
                    after_heading,
                    SemanticRole::Paragraph,
                )
            }
            BlockKind::Rule => {
                self.ensure_page()?;
                let top = style.border.top;
                let (line_w, color) = if top.visible() {
                    (
                        (top.width_pt * scale).clamp(0.25, 12.0),
                        top.color.unwrap_or(Color::BLACK),
                    )
                } else {
                    (0.75, Color::rgba(0, 0, 0, 110))
                };
                let gap = 0.4 * style.font_size_pt * scale;
                let avail = self.remaining_h();
                if avail < gap * 2.0 + line_w && self.cur_has_content() {
                    self.new_page()?;
                } else if self.cur_has_content()
                    && let Some(cur) = self.cur.as_mut()
                {
                    cur.y += gap;
                }
                let y = self.cur_y();
                let rect = Rect::new(bx.inner_x, y, bx.inner_x + bx.inner_w, y + line_w);
                if let Some(cur) = self.cur.as_mut() {
                    if !cur.start_set {
                        cur.start = FlowLocation {
                            spine: self.env.spine,
                            block: block.id,
                            ..FlowLocation::default()
                        };
                        cur.start_set = true;
                    }
                    cur.has_content = true;
                    cur.cmds.push(DrawCmd::FillRect {
                        rect,
                        color,
                        is_text: false,
                    });
                    cur.rules.push(rect);
                    cur.blocks.push(BlockSpan {
                        block: block.id,
                        char_start: 0,
                        char_end: 0,
                        y_top: y,
                        y_bottom: y + line_w,
                    });
                    cur.y += line_w + gap;
                }
                self.pending_margin = 0.0;
                Ok(())
            }
            BlockKind::Image(media) => {
                self.ensure_page()?;
                let (w_img, h_img) =
                    measure_media(media, bx.inner_w, self.content_h, self.env, true);
                let gap = if self.cur_has_content() {
                    self.pending_margin.max(0.0)
                } else {
                    0.0
                };
                if self.cur_has_content() && self.remaining_h() < h_img + gap + 0.5 {
                    self.new_page()?;
                } else if gap > 0.0
                    && let Some(cur) = self.cur.as_mut()
                {
                    cur.y += gap;
                }
                self.pending_margin = 0.0;
                let centered = style.text_align == TextAlign::Center
                    || (style.margin_left_auto && style.margin_right_auto);
                let x_img = if centered {
                    bx.inner_x + (bx.inner_w - w_img) * 0.5
                } else {
                    bx.inner_x
                };
                let y_img = self.cur_y();
                let rect = Rect::new(x_img, y_img, x_img + w_img, y_img + h_img);
                let mut links_to_add: Vec<(Rect, LinkTarget, bool)> = Vec::new();
                {
                    self.ensure_page()?;
                    let cur = match self.cur.as_mut() {
                        Some(c) => c,
                        None => return Ok(()),
                    };
                    emit_media_cmds(
                        &mut cur.cmds,
                        &mut cur.images,
                        media,
                        rect,
                        false,
                        false,
                        self.env,
                        &self.base_path,
                    )?;
                    if !cur.start_set {
                        cur.start = FlowLocation {
                            spine: self.env.spine,
                            block: block.id,
                            ..FlowLocation::default()
                        };
                        cur.start_set = true;
                    }
                    cur.has_content = true;
                    cur.blocks.push(BlockSpan {
                        block: block.id,
                        char_start: 0,
                        char_end: 0,
                        y_top: rect.y0,
                        y_bottom: rect.y1,
                    });
                    cur.y += h_img;
                    if let Some(link) = &media.link {
                        links_to_add.push((rect, link.target.clone(), link.is_noteref));
                    }
                }
                if let Some(cur) = self.cur.as_mut() {
                    for (r, target, nr) in links_to_add {
                        merge_link(&mut cur.links, r, &target, nr);
                    }
                }
                if !media.alt.trim().is_empty() {
                    self.sem_leaf(SemanticRole::Figure, rect, &media.alt);
                }
                Ok(())
            }
            BlockKind::Figure { blocks, caption } => {
                self.layout_sequence(blocks, bx.inner_x, bx.inner_w, allow_align)?;
                if !caption.is_empty() {
                    self.layout_sequence(caption, bx.inner_x, bx.inner_w, false)?;
                }
                Ok(())
            }
            BlockKind::Blockquote { blocks } => {
                self.layout_sequence(blocks, bx.inner_x, bx.inner_w, allow_align)
            }
            BlockKind::Container { blocks } => {
                self.layout_sequence(blocks, bx.inner_x, bx.inner_w, allow_align)
            }
            BlockKind::List {
                ordered,
                start,
                items,
            } => self.render_list(*ordered, *start, items, bx, block.id),
            BlockKind::Table(table) => self.render_table(table, bx, block.id),
        }
    }

    fn layout_sequence(
        &mut self,
        blocks: &[Block],
        x: f32,
        w: f32,
        allow_align: bool,
    ) -> Result<()> {
        for i in 0..blocks.len() {
            let block = &blocks[i];
            if block.style.display == Display::None {
                continue;
            }
            self.budget.tick_op()?;
            if matches!(block.kind, BlockKind::Heading { .. }) {
                self.keep_heading_with_next(blocks, i, w)?;
            } else if matches!(block.kind, BlockKind::Figure { .. }) {
                self.keep_figure_together(block, w)?;
            }
            self.render_block(block, x, w, allow_align)?;
        }
        Ok(())
    }

    fn estimate_figure_total(&mut self, block: &Block, w: f32) -> Result<f32> {
        let BlockKind::Figure { blocks, caption } = &block.kind else {
            return self.estimate_min_block(block, w);
        };
        let style = &block.style;
        let scale = self.mode.font_scale;
        let pad_v = (style.padding.top + style.padding.bottom) * scale;
        let border_v = border_widths(&style.border, scale);
        let top_edge = style.padding.top * scale + border_v.top;
        let bot_edge = style.padding.bottom * scale + border_v.bottom;
        let mut total = pad_v + border_v.top + border_v.bottom;
        let mut prev_bottom = 0.0f32;
        let mut any = false;
        for child in blocks.iter().chain(caption.iter()) {
            if child.style.display == Display::None {
                continue;
            }
            let h = match &child.kind {
                BlockKind::Paragraph { inlines }
                | BlockKind::Heading { inlines, .. }
                | BlockKind::CodeBlock { inlines } => {
                    let is_heading = matches!(&child.kind, BlockKind::Heading { .. });
                    let is_code = matches!(&child.kind, BlockKind::CodeBlock { .. });
                    let shaped = shape_inlines(
                        inlines,
                        &child.style,
                        self.opts,
                        self.env,
                        &self.mode,
                        w.max(1.0),
                        child.style.text_align,
                        is_heading,
                        is_code,
                        &mut self.budget,
                    )?;
                    let lines_h: f32 = shaped.lines.iter().map(|l| l.line_height.max(0.5)).sum();
                    let cpad = (child.style.padding.top + child.style.padding.bottom) * scale;
                    let cb = border_widths(&child.style.border, scale);
                    lines_h + cpad + cb.top + cb.bottom
                }
                _ => self.estimate_min_block(child, w)?,
            };
            let mt = (child.style.margin.top * scale).max(0.0);
            let mb = (child.style.margin.bottom * scale).max(0.0);
            let gap = if !any && top_edge == 0.0 {
                (mt - (style.margin.top * scale).max(0.0)).max(0.0)
            } else {
                prev_bottom.max(mt)
            };
            any = true;
            total += gap + h;
            prev_bottom = mb;
        }
        if !any {
            total += style.font_size_pt
                * scale
                * effective_line_height(style, self.opts, &self.mode, false);
        } else if bot_edge > 0.0 {
            total += prev_bottom;
        }
        Ok(total)
    }

    fn keep_figure_together(&mut self, block: &Block, w: f32) -> Result<()> {
        if block.style.break_before == BreakRule::Page || self.pending_break_after {
            return Ok(());
        }
        if !self.cur_has_content() {
            return Ok(());
        }
        let total = if matches!(block.kind, BlockKind::Figure { .. }) {
            self.estimate_figure_total(block, w)?
        } else {
            self.estimate_min_block(block, w)?
        };
        if total <= 0.0 {
            return Ok(());
        }
        let fits_fresh = total <= self.content_h + 0.01;
        if !fits_fresh {
            return Ok(());
        }
        let gap = self.margin_gap(
            self.pending_margin
                .max(block.style.margin.top * self.mode.font_scale),
        );
        if self.cur_y() + gap + total > self.y_bot + 0.01 {
            self.request_break()?;
        }
        Ok(())
    }

    fn draw_marker(
        &mut self,
        marker: &str,
        style: &ComputedStyle,
        x: f32,
        max_w: f32,
        block_id: u32,
    ) -> Result<f32> {
        if marker.is_empty() {
            return Ok(0.0);
        }
        let mut marker_style = style.clone();
        marker_style.text_indent_pt = 0.0;
        marker_style.margin = Edges::default();
        marker_style.padding = Edges::default();
        marker_style.border = Borders::default();
        marker_style.background_color = None;
        marker_style.background_image = None;
        marker_style.width = None;
        marker_style.min_width = None;
        marker_style.max_width = None;
        marker_style.height = None;
        marker_style.opacity = 1.0;
        marker_style.text_align = TextAlign::Start;
        let inline_style = InlineStyle::from_computed(&marker_style, false);
        let inlines = vec![Inline::Text {
            text: marker.to_string(),
            style: inline_style,
            link: None,
        }];
        let shaped = shape_inlines(
            &inlines,
            &marker_style,
            self.opts,
            self.env,
            &self.mode,
            max_w.max(1.0),
            TextAlign::Start,
            false,
            style.is_monospace,
            &mut self.budget,
        )?;
        self.ensure_page()?;
        let y = self.cur_y();
        let mut h = 0.0f32;
        let direction = shaped.direction;
        {
            let cur = match self.cur.as_mut() {
                Some(c) => c,
                None => return Ok(0.0),
            };
            if let Some(first) = shaped.lines.first() {
                let h1 = draw_lines_into_page(
                    cur,
                    std::slice::from_ref(first),
                    x,
                    y,
                    direction,
                    block_id,
                    self.env,
                    &self.base_path,
                    self.env.spine,
                    false,
                    &[],
                    None,
                )?;
                h += h1;
            }
        }
        Ok(h)
    }

    fn render_list(
        &mut self,
        ordered: bool,
        start: i32,
        items: &[ListItem],
        bx: &BlockBox,
        block_id: u32,
    ) -> Result<()> {
        self.sem_push(SemanticRole::List);
        let mut counter = start;
        for item in items {
            if item.style.display == Display::None {
                continue;
            }
            let value = item.value.unwrap_or(counter);
            let marker = {
                let ls = item.style.list_style;
                if ordered {
                    ordered_marker(ls, value)
                } else {
                    unordered_marker(ls)
                }
            };
            if ordered {
                counter = value.saturating_add(1);
            } else if let Some(v) = item.value {
                counter = v.saturating_add(1);
            }
            let rtl = item.style.direction == Direction::Rtl;
            let scale = self.mode.font_scale;
            let fs = item.style.font_size_pt * scale;
            let marker_w = if marker.is_empty() {
                0.0
            } else {
                (fs * 1.7).max(12.0)
            };
            let content_w = (bx.inner_w - marker_w).max(1.0);
            if let Some(first) = item.blocks.first() {
                let need = self.estimate_min_block(first, content_w)?;
                let gap = self.margin_gap(self.pending_margin.max(item.style.margin.top * scale));
                if self.cur_has_content()
                    && gap + need > self.remaining_h() + 0.01
                    && need <= self.content_h + 0.01
                {
                    self.request_break()?;
                }
            }
            self.sem_push(SemanticRole::ListItem);
            let ibx =
                self.begin_box(&item.style, bx.inner_x, bx.inner_w, block_id, &item.anchors)?;
            let item_inner_x = if rtl {
                ibx.inner_x
            } else {
                ibx.inner_x + marker_w
            };
            let item_inner_w = (ibx.inner_w - marker_w).max(1.0);
            let marker_x = if rtl {
                ibx.inner_x + ibx.inner_w - marker_w
            } else {
                ibx.inner_x
            };
            self.ensure_page()?;
            let marker_y = self.cur_y();
            if !marker.is_empty() {
                let _ = self.draw_marker(&marker, &item.style, marker_x, marker_w, block_id)?;
                if let Some(cur) = self.cur.as_mut() {
                    cur.y = marker_y;
                }
                // Restore y because the marker does not advance the item flow.
            }
            self.layout_sequence(&item.blocks, item_inner_x, item_inner_w, true)?;
            self.end_box(ibx)?;
            self.sem_pop();
        }
        self.sem_pop();
        Ok(())
    }

    fn finish_into_pages(&mut self) -> Result<Vec<PageLayout>> {
        if let Some(mut pb) = self.cur.take()
            && (pb.has_content || self.pages.is_empty())
        {
            for _ in 0..self.opacity_stack.len() {
                pb.cmds.push(DrawCmd::PopOpacity);
            }
            self.pages.push(pb.finish());
        }
        if self.pages.is_empty() {
            let pb = PageBuilder::new(
                self.page_w,
                self.page_h,
                self.env.spine,
                self.env.is_fxl,
                self.env.spread,
            );
            self.pages.push(pb.finish());
        }
        Ok(std::mem::take(&mut self.pages))
    }

    fn place_cell_row(
        &mut self,
        row: &RowLayout,
        table_x: f32,
        col_widths: &[f32],
        scale: f32,
        is_header: bool,
    ) -> Result<()> {
        // Compute row height.
        let row_h = row.height.max(0.5);
        if row_h > self.content_h + 0.01 {
            return self.place_cell_row_split(row, table_x, col_widths, scale, is_header);
        }
        if self.cur_has_content() && self.remaining_h() + 0.01 < row_h {
            self.new_page()?;
        }
        let y0 = self.cur_y();
        self.sem_push(SemanticRole::Row);
        // Cell decorations behind content.
        let mut decor: Vec<DrawCmd> = Vec::new();
        let mut rules: Vec<Rect> = Vec::new();
        for cell in &row.cells {
            let col0 = cell.col.min(col_widths.len().saturating_sub(1));
            let span = cell
                .col_span
                .max(1)
                .min(col_widths.len().saturating_sub(col0));
            let cx0: f32 = table_x + col_widths[..col0].iter().sum::<f32>();
            let cw: f32 = col_widths[col0..col0 + span].iter().sum::<f32>();
            let rect = Rect::new(cx0, y0, cx0 + cw, y0 + row_h);
            let bg = cell.bg_color.or_else(|| {
                if is_header || cell.is_header {
                    Some(Color::rgba(0, 0, 0, 14))
                } else {
                    None
                }
            });
            if let Some(bg) = bg {
                decor.push(DrawCmd::FillRect {
                    rect,
                    color: bg,
                    is_text: false,
                });
            }
            if cell.borders_blank {
                let gray = Color::rgba(0, 0, 0, 80);
                let e = BorderEdge {
                    width_pt: 0.5,
                    style: BorderStyle::Solid,
                    color: Some(gray),
                };
                let b = Borders {
                    top: e,
                    right: e,
                    bottom: e,
                    left: e,
                };
                push_border_cmds(&b, rect, 1.0, &mut decor, &mut rules);
            } else {
                push_border_cmds(&cell.border, rect, scale, &mut decor, &mut rules);
            }
        }
        self.ensure_page()?;
        if let Some(cur) = self.cur.as_mut() {
            cur.back.extend(decor);
            cur.rules.extend(rules);
            cur.has_content = true;
            if !cur.start_set {
                cur.start = FlowLocation {
                    spine: self.env.spine,
                    block: row.block_id,
                    ..FlowLocation::default()
                };
                cur.start_set = true;
            }
        }
        let page_idx = self.pages.len();
        let mut anchors: Vec<(String, f32)> = Vec::new();
        for cell in &row.cells {
            let col0 = cell.col.min(col_widths.len().saturating_sub(1));
            let span = cell
                .col_span
                .max(1)
                .min(col_widths.len().saturating_sub(col0));
            let cx0: f32 = table_x + col_widths[..col0].iter().sum::<f32>();
            let cw: f32 = col_widths[col0..col0 + span].iter().sum::<f32>();
            let inner_x = cx0 + cell.pad_left;
            let inner_y = y0 + cell.pad_top;
            if let Some(cur) = self.cur.as_mut() {
                place_chunk(cur, &cell.chunk, inner_x, inner_y, None, None);
                cur.blocks.push(BlockSpan {
                    block: row.block_id,
                    char_start: 0,
                    char_end: 0,
                    y_top: y0,
                    y_bottom: y0 + row_h,
                });
            }
            let role = if cell.semantic_header {
                SemanticRole::HeaderCell
            } else {
                SemanticRole::DataCell
            };
            let label = glyphs_label(&cell.chunk.glyphs, None);
            self.sem_leaf(role, Rect::new(cx0, y0, cx0 + cw, y0 + row_h), &label);
            for (a, y) in &cell.chunk.anchors {
                anchors.push((a.clone(), inner_y + *y));
            }
        }
        for (name, y) in anchors {
            self.anchors.entry(name).or_insert((page_idx, y));
        }
        if let Some(cur) = self.cur.as_mut() {
            cur.y = y0 + row_h;
        }
        self.pending_margin = 0.0;
        self.sem_pop();
        Ok(())
    }

    fn place_cell_row_split(
        &mut self,
        row: &RowLayout,
        table_x: f32,
        col_widths: &[f32],
        scale: f32,
        is_header: bool,
    ) -> Result<()> {
        let mut offset = 0.0f32;
        let total_h = row.height.max(0.5);
        while offset < total_h - 0.01 {
            self.ensure_page()?;
            let mut avail = self.remaining_h();
            if avail < 8.0 && self.cur_has_content() {
                self.new_page()?;
                avail = self.remaining_h();
            }
            if avail < 1.0 {
                self.new_page()?;
                avail = self.remaining_h();
            }
            let band_h = avail.min(total_h - offset).max(1.0);
            let y0 = self.cur_y();
            self.sem_push(SemanticRole::Row);
            let band = (offset, offset + band_h);
            let mut decor: Vec<DrawCmd> = Vec::new();
            let mut rules: Vec<Rect> = Vec::new();
            for cell in &row.cells {
                let col0 = cell.col.min(col_widths.len().saturating_sub(1));
                let span = cell
                    .col_span
                    .max(1)
                    .min(col_widths.len().saturating_sub(col0));
                let cx0: f32 = table_x + col_widths[..col0].iter().sum::<f32>();
                let cw: f32 = col_widths[col0..col0 + span].iter().sum::<f32>();
                let rect = Rect::new(cx0, y0, cx0 + cw, y0 + band_h);
                let bg = cell.bg_color.or_else(|| {
                    if is_header || cell.is_header {
                        Some(Color::rgba(0, 0, 0, 14))
                    } else {
                        None
                    }
                });
                if let Some(bg) = bg {
                    decor.push(DrawCmd::FillRect {
                        rect,
                        color: bg,
                        is_text: false,
                    });
                }
                if cell.borders_blank {
                    let gray = Color::rgba(0, 0, 0, 80);
                    let e = BorderEdge {
                        width_pt: 0.5,
                        style: BorderStyle::Solid,
                        color: Some(gray),
                    };
                    let b = Borders {
                        top: e,
                        right: e,
                        bottom: e,
                        left: e,
                    };
                    push_border_cmds(&b, rect, 1.0, &mut decor, &mut rules);
                } else {
                    push_border_cmds(&cell.border, rect, scale, &mut decor, &mut rules);
                }
            }
            self.ensure_page()?;
            if let Some(cur) = self.cur.as_mut() {
                cur.back.extend(decor);
                cur.rules.extend(rules);
                cur.has_content = true;
            }
            let page_idx = self.pages.len();
            let mut anchors: Vec<(String, f32)> = Vec::new();
            for cell in &row.cells {
                let col0 = cell.col.min(col_widths.len().saturating_sub(1));
                let span = cell
                    .col_span
                    .max(1)
                    .min(col_widths.len().saturating_sub(col0));
                let cx0: f32 = table_x + col_widths[..col0].iter().sum::<f32>();
                let cw: f32 = col_widths[col0..col0 + span].iter().sum::<f32>();
                let inner_x = cx0 + cell.pad_left;
                let inner_y = y0 + cell.pad_top;
                let clip = Rect::new(cx0, y0, cx0 + cw, y0 + band_h);
                if let Some(cur) = self.cur.as_mut() {
                    place_chunk(
                        cur,
                        &cell.chunk,
                        inner_x,
                        inner_y - offset,
                        Some(band),
                        Some(clip),
                    );
                    cur.blocks.push(BlockSpan {
                        block: row.block_id,
                        char_start: 0,
                        char_end: 0,
                        y_top: y0,
                        y_bottom: y0 + band_h,
                    });
                }
                let role = if cell.semantic_header {
                    SemanticRole::HeaderCell
                } else {
                    SemanticRole::DataCell
                };
                let label = glyphs_label(&cell.chunk.glyphs, Some(band));
                self.sem_leaf(role, Rect::new(cx0, y0, cx0 + cw, y0 + band_h), &label);
                for (a, y) in &cell.chunk.anchors {
                    if *y >= band.0 && *y < band.1 {
                        anchors.push((a.clone(), inner_y + *y - offset));
                    }
                }
            }
            for (name, y) in anchors {
                self.anchors.entry(name).or_insert((page_idx, y));
            }
            if let Some(cur) = self.cur.as_mut() {
                cur.y = y0 + band_h;
            }
            self.sem_pop();
            offset += band_h;
            if offset < total_h - 0.01 {
                self.new_page()?;
            }
        }
        Ok(())
    }

    fn render_table(&mut self, table: &Table, bx: &BlockBox, block_id: u32) -> Result<()> {
        // Caption first (not clobbered by user alignment override).
        if !table.caption.is_empty() {
            let mut caption_style = caption_style();
            caption_style.text_align = TextAlign::Center;
            let shaped = shape_inlines(
                &table.caption,
                &caption_style,
                self.opts,
                self.env,
                &self.mode,
                bx.inner_w,
                TextAlign::Center,
                false,
                false,
                &mut self.budget,
            )?;
            self.ensure_page()?;
            let y0 = self.cur_y();
            let h = {
                let sem_stack = self.sem_stack.clone();
                let cur = match self.cur.as_mut() {
                    Some(c) => c,
                    None => return Ok(()),
                };
                draw_lines_into_page(
                    cur,
                    &shaped.lines,
                    bx.inner_x,
                    y0,
                    shaped.direction,
                    block_id,
                    self.env,
                    &self.base_path,
                    self.env.spine,
                    true,
                    &sem_stack,
                    Some(SemanticRole::Paragraph),
                )?
            };
            if let Some(cur) = self.cur.as_mut() {
                cur.y += h + 4.0;
            }
            self.pending_margin = 0.0;
        }
        let grid = build_grid(table);
        if grid.rows.is_empty() || grid.ncols == 0 {
            return Ok(());
        }
        self.sem_push(SemanticRole::Table);
        let mut layout = build_table_layout(
            table,
            &grid,
            bx.inner_w,
            self.env,
            self.opts,
            &self.mode,
            &self.base_path,
            &mut self.budget,
        )?;
        for row in &mut layout.rows {
            row.block_id = block_id;
        }
        let col_widths = layout.col_widths;
        let table_x = bx.inner_x;

        let mut header_layouts: Vec<&RowLayout> = Vec::new();
        let mut body_layouts: Vec<&RowLayout> = Vec::new();
        let mut footer_layouts: Vec<&RowLayout> = Vec::new();
        for row in &layout.rows {
            match row.group {
                0 => header_layouts.push(row),
                1 => body_layouts.push(row),
                _ => footer_layouts.push(row),
            }
        }
        let thead_h: f32 = header_layouts.iter().map(|r| r.height.max(0.5)).sum();
        let can_repeat_header =
            !header_layouts.is_empty() && thead_h <= self.content_h * 0.25 && thead_h > 0.0;
        if !header_layouts.is_empty() {
            let first_row_h = body_layouts
                .first()
                .or_else(|| footer_layouts.first())
                .map(|r| r.height.max(0.5))
                .unwrap_or(0.0);
            let need = thead_h + first_row_h;
            if self.cur_has_content()
                && self.remaining_h() + 0.01 < need
                && need <= self.content_h + 0.01
            {
                self.new_page()?;
            }
        }

        for row in &header_layouts {
            self.place_table_row_checked(row, table_x, &col_widths, layout.scale, true, true)?;
        }
        for row in &body_layouts {
            self.place_body_row(
                row,
                table_x,
                &col_widths,
                layout.scale,
                &header_layouts,
                can_repeat_header,
            )?;
        }
        for row in &footer_layouts {
            self.place_body_row(
                row,
                table_x,
                &col_widths,
                layout.scale,
                &header_layouts,
                can_repeat_header,
            )?;
        }
        self.sem_pop();
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    fn place_table_row_checked(
        &mut self,
        row: &RowLayout,
        table_x: f32,
        col_widths: &[f32],
        scale: f32,
        is_header: bool,
        allow_split: bool,
    ) -> Result<()> {
        if row.height <= 0.01 {
            return Ok(());
        }
        let row_h = row.height.max(0.5);
        let page_has = self.cur_has_content();
        if page_has && self.remaining_h() + 0.01 < row_h {
            if row_h <= self.content_h + 0.01 {
                self.new_page()?;
            } else if allow_split {
                self.place_cell_row_split(row, table_x, col_widths, scale, is_header)?;
                return Ok(());
            } else {
                self.new_page()?;
            }
        }
        if row_h > self.content_h + 0.01 {
            self.place_cell_row_split(row, table_x, col_widths, scale, is_header)?;
            return Ok(());
        }
        self.place_cell_row(row, table_x, col_widths, scale, is_header)
    }

    #[allow(clippy::too_many_arguments)]
    fn place_body_row(
        &mut self,
        row: &RowLayout,
        table_x: f32,
        col_widths: &[f32],
        scale: f32,
        header_layouts: &[&RowLayout],
        repeat_header: bool,
    ) -> Result<()> {
        let row_h = row.height.max(0.5);
        let page_has = self.cur_has_content();
        let thead_h: f32 = header_layouts.iter().map(|r| r.height.max(0.5)).sum();
        let can_repeat_here = repeat_header
            && thead_h > 0.0
            && thead_h <= self.content_h * 0.25
            && thead_h + row_h <= self.content_h + 0.01;
        let need_h = if can_repeat_here {
            thead_h + row_h
        } else {
            row_h
        };
        if page_has && self.remaining_h() + 0.01 < need_h && row_h <= self.content_h + 0.01 {
            self.new_page()?;
            if can_repeat_here {
                for hrow in header_layouts {
                    self.place_table_row_checked(hrow, table_x, col_widths, scale, true, false)?;
                }
            }
        }
        if row_h > self.content_h + 0.01 {
            self.place_cell_row_split(row, table_x, col_widths, scale, false)?;
            return Ok(());
        }
        if self.cur_has_content() && self.remaining_h() + 0.01 < row_h {
            self.new_page()?;
            if can_repeat_here {
                for hrow in header_layouts {
                    self.place_table_row_checked(hrow, table_x, col_widths, scale, true, false)?;
                }
            }
        }
        self.place_cell_row(row, table_x, col_widths, scale, false)
    }
}

fn caption_style() -> ComputedStyle {
    ComputedStyle {
        text_align: TextAlign::Center,
        font_size_pt: 10.5,
        widows: 1,
        orphans: 1,
        ..ComputedStyle::default()
    }
}

fn unordered_marker(style: ListStyle) -> String {
    match style {
        ListStyle::Circle => "◦".to_string(),
        ListStyle::Square => "▪".to_string(),
        ListStyle::None => String::new(),
        ListStyle::Disc
        | ListStyle::Decimal
        | ListStyle::DecimalLeadingZero
        | ListStyle::LowerAlpha
        | ListStyle::UpperAlpha
        | ListStyle::LowerRoman
        | ListStyle::UpperRoman => "•".to_string(),
    }
}

fn to_roman(n: i32) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let table: [(i32, &str); 13] = [
        (1000, "m"),
        (900, "cm"),
        (500, "d"),
        (400, "cd"),
        (100, "c"),
        (90, "xc"),
        (50, "l"),
        (40, "xl"),
        (10, "x"),
        (9, "ix"),
        (5, "v"),
        (4, "iv"),
        (1, "i"),
    ];
    let mut out = String::new();
    let mut v = n.min(3999);
    for (val, sym) in table {
        while v >= val {
            out.push_str(sym);
            v -= val;
        }
    }
    out
}

fn to_alpha(mut n: i32, upper: bool) -> String {
    if n <= 0 {
        return n.to_string();
    }
    let mut out = String::new();
    while n > 0 {
        n -= 1;
        let c = (b'a' + (n % 26) as u8) as char;
        out.insert(0, c);
        n /= 26;
    }
    if upper { out.to_ascii_uppercase() } else { out }
}

fn ordered_marker(style: ListStyle, value: i32) -> String {
    match style {
        ListStyle::None => String::new(),
        ListStyle::DecimalLeadingZero => {
            if (0..10).contains(&value) {
                format!("0{value}.")
            } else {
                format!("{value}.")
            }
        }
        ListStyle::LowerAlpha => format!("{}.", to_alpha(value, false)),
        ListStyle::UpperAlpha => format!("{}.", to_alpha(value, true)),
        ListStyle::LowerRoman => format!("{}.", to_roman(value)),
        ListStyle::UpperRoman => format!("{}.", to_roman(value).to_ascii_uppercase()),
        ListStyle::Disc | ListStyle::Circle | ListStyle::Square | ListStyle::Decimal => {
            format!("{value}.")
        }
    }
}

struct GridCell<'t> {
    col: usize,
    col_span: usize,
    cell: &'t TableCell,
    is_header: bool,
}

struct Grid<'t> {
    rows: Vec<GridRow<'t>>,
    ncols: usize,
}

struct GridRow<'t> {
    cells: Vec<GridCell<'t>>,
    group: u8,
    is_header: bool,
}

fn build_grid<'t>(table: &'t Table) -> Grid<'t> {
    let mut source: Vec<(&'t TableRow, u8, bool)> = Vec::new();
    for r in &table.header_rows {
        source.push((r, 0, true));
    }
    for r in &table.body_rows {
        source.push((r, 1, false));
    }
    for r in &table.footer_rows {
        source.push((r, 2, false));
    }
    let nrows = source.len();
    let mut group_end = vec![0usize; nrows];
    for r in 0..nrows {
        let g = source[r].1;
        let mut end = r + 1;
        while end < nrows && source[end].1 == g {
            end += 1;
        }
        group_end[r] = end;
    }
    let mut occupied: Vec<Vec<bool>> = vec![Vec::new(); nrows];
    let mut rows: Vec<GridRow<'t>> = Vec::with_capacity(nrows);
    let mut ncols = 0usize;
    for r in 0..nrows {
        let (row_ref, group, is_header) = source[r];
        let mut cells: Vec<GridCell<'t>> = Vec::new();
        let mut col = 0usize;
        for cell in &row_ref.cells {
            if col >= 512 {
                break;
            }
            while occupied[r].get(col).copied().unwrap_or(false) {
                col += 1;
                if col >= 512 {
                    break;
                }
            }
            if col >= 512 {
                break;
            }
            let col_span = cell.colspan.clamp(1, 64).min(512 - col);
            let row_span = if cell.rowspan == 0 {
                group_end[r].saturating_sub(r).max(1)
            } else {
                cell.rowspan.clamp(1, nrows - r)
            };
            let need = col + col_span;
            for row in occupied.iter_mut().take((r + row_span).min(nrows)).skip(r) {
                if row.len() < need {
                    row.resize(need, false);
                }
                for slot in &mut row[col..need] {
                    *slot = true;
                }
            }
            ncols = ncols.max(col + col_span);
            cells.push(GridCell {
                col,
                col_span,
                cell,
                is_header,
            });
            col += col_span;
        }
        rows.push(GridRow {
            cells,
            group,
            is_header,
        });
    }
    Grid { rows, ncols }
}

struct CellPlacement {
    col: usize,
    col_span: usize,
    is_header: bool,
    semantic_header: bool,
    chunk: Chunk,
    pad_left: f32,
    pad_top: f32,
    bg_color: Option<Color>,
    border: Borders,
    borders_blank: bool,
}

struct RowLayout {
    cells: Vec<CellPlacement>,
    height: f32,
    group: u8,
    is_header: bool,
    block_id: u32,
}

struct TableLayout {
    col_widths: Vec<f32>,
    rows: Vec<RowLayout>,
    scale: f32,
}

const TABLE_MIN_SAFETY_PT: f32 = 1.5;
const TABLE_MIN_PADDING_PT: f32 = 2.5;
const MIN_TABLE_FONT_PT: f32 = 7.5;

fn scaled_cell_pad(side: f32, scale: f32, pad_factor: f32) -> f32 {
    let scaled = side.max(0.0) * scale;
    if scaled <= 0.0 {
        return 0.0;
    }
    let floor = TABLE_MIN_PADDING_PT.min(scaled);
    (scaled * pad_factor.max(0.0)).max(floor)
}

fn cell_inlines_width(
    cell: &TableCell,
    params_base: &ShapeParamsFactory<'_, '_, '_>,
    budget: &mut Budget<'_>,
) -> Result<(f32, f32)> {
    let mut min_w = 0.0f32;
    let mut max_w = 0.0f32;
    for block in &cell.blocks {
        let (mn, mx) = block_intrinsic_widths(block, params_base, budget)?;
        min_w = min_w.max(mn);
        max_w = max_w.max(mx);
    }
    Ok((min_w, max_w))
}

struct ShapeParamsFactory<'o, 'e, 'a> {
    opts: &'o LayoutOptions,
    env: &'e LayoutEnv<'a>,
    mode: Mode,
    font_scale: f32,
}

impl ShapeParamsFactory<'_, '_, '_> {
    fn measure_block(&self, block: &Block, budget: &mut Budget<'_>) -> Result<(f32, f32)> {
        match &block.kind {
            BlockKind::Paragraph { inlines } | BlockKind::Heading { inlines, .. } => {
                let measure = |media: &MediaRef, max_width: f32| -> (f32, f32) {
                    measure_media(media, max_width, TALL_PAGE_PT, self.env, false)
                };
                let style = &block.style;
                let params = shape::ShapeParams {
                    max_width: 1_000_000.0,
                    first_line_indent: 0.0,
                    align: TextAlign::Start,
                    direction: style.direction,
                    base_font_size: style.font_size_pt * self.font_scale,
                    line_height_mult: effective_line_height(
                        style,
                        self.opts,
                        &self.mode,
                        matches!(block.kind, BlockKind::Heading { .. }),
                    ),
                    font_scale: self.font_scale,
                    user_font: &self.mode.user_font,
                    publisher_styles: self.mode.publisher_styles,
                    hyphenate: false,
                    is_heading: matches!(block.kind, BlockKind::Heading { .. }),
                    is_code: false,
                    default_lang: style.lang.as_deref().or(self.env.default_lang),
                    fonts: self.env.fonts,
                    load_embedded: self.env.load_embedded_font,
                    measure_image: &measure,
                };
                shape::measure_intrinsic_widths(inlines, &params, budget)
            }
            BlockKind::CodeBlock { inlines } => {
                let measure = |media: &MediaRef, max_width: f32| -> (f32, f32) {
                    measure_media(media, max_width, TALL_PAGE_PT, self.env, false)
                };
                let style = &block.style;
                let params = shape::ShapeParams {
                    max_width: 1_000_000.0,
                    first_line_indent: 0.0,
                    align: TextAlign::Start,
                    direction: style.direction,
                    base_font_size: style.font_size_pt * self.font_scale,
                    line_height_mult: effective_line_height(style, self.opts, &self.mode, false),
                    font_scale: self.font_scale,
                    user_font: &self.mode.user_font,
                    publisher_styles: self.mode.publisher_styles,
                    hyphenate: false,
                    is_heading: false,
                    is_code: true,
                    default_lang: style.lang.as_deref().or(self.env.default_lang),
                    fonts: self.env.fonts,
                    load_embedded: self.env.load_embedded_font,
                    measure_image: &measure,
                };
                shape::measure_intrinsic_widths(inlines, &params, budget)
            }
            BlockKind::Image(media) => {
                let (w, _) = measure_media(media, 1_000_000.0, TALL_PAGE_PT, self.env, false);
                Ok((w, w))
            }
            BlockKind::Rule => Ok((0.0, 0.0)),
            BlockKind::Blockquote { blocks } | BlockKind::Container { blocks } => {
                let mut mn = 0.0f32;
                let mut mx = 0.0f32;
                for b in blocks {
                    let (a, c) = self.measure_block(b, budget)?;
                    mn = mn.max(a);
                    mx = mx.max(c);
                }
                Ok((mn, mx))
            }
            BlockKind::List { items, .. } => {
                let mut mn = 0.0f32;
                let mut mx = 0.0f32;
                for item in items {
                    for b in &item.blocks {
                        let (a, c) = self.measure_block(b, budget)?;
                        mn = mn.max(a + 12.0);
                        mx = mx.max(c + 12.0);
                    }
                }
                Ok((mn, mx))
            }
            BlockKind::Figure { blocks, caption } => {
                let mut mn = 0.0f32;
                let mut mx = 0.0f32;
                for b in blocks.iter().chain(caption.iter()) {
                    let (a, c) = self.measure_block(b, budget)?;
                    mn = mn.max(a);
                    mx = mx.max(c);
                }
                Ok((mn, mx))
            }
            BlockKind::Table(_) => Ok((0.0, 0.0)),
        }
    }
}

fn block_intrinsic_widths(
    block: &Block,
    params: &ShapeParamsFactory<'_, '_, '_>,
    budget: &mut Budget<'_>,
) -> Result<(f32, f32)> {
    params.measure_block(block, budget)
}

#[allow(clippy::too_many_arguments)]
fn compute_table_intrinsic(
    grid: &Grid<'_>,
    col_hints: &[Option<f32>],
    avail_w: f32,
    env: &LayoutEnv<'_>,
    opts: &LayoutOptions,
    mode: &Mode,
    scale: f32,
    pad_factor: f32,
    min_w: &mut [f32],
    max_w: &mut [f32],
    budget: &mut Budget<'_>,
) -> Result<()> {
    min_w.fill(0.0);
    max_w.fill(0.0);
    let factory = ShapeParamsFactory {
        opts,
        env,
        mode: mode.clone(),
        font_scale: scale,
    };
    for row in &grid.rows {
        for gc in &row.cells {
            let style = &gc.cell.style;
            let pad_h = scaled_cell_pad(style.padding.left, scale, pad_factor)
                + scaled_cell_pad(style.padding.right, scale, pad_factor);
            let bw = border_widths(&style.border, scale);
            let pad = pad_h + bw.left + bw.right + TABLE_MIN_SAFETY_PT;
            let (mn, mx) = cell_inlines_width(gc.cell, &factory, budget)?;
            let mn = mn.max(0.0) + pad;
            let mx = mx.max(mn - pad) + pad;
            if gc.col_span == 1 && gc.col < grid.ncols {
                min_w[gc.col] = min_w[gc.col].max(mn);
                max_w[gc.col] = max_w[gc.col].max(mx);
            }
        }
    }
    for row in &grid.rows {
        for gc in &row.cells {
            if gc.col_span <= 1 {
                continue;
            }
            let style = &gc.cell.style;
            let bw = border_widths(&style.border, scale);
            let pad = scaled_cell_pad(style.padding.left, scale, pad_factor)
                + scaled_cell_pad(style.padding.right, scale, pad_factor)
                + bw.left
                + bw.right
                + TABLE_MIN_SAFETY_PT;
            let (mn, mx) = cell_inlines_width(gc.cell, &factory, budget)?;
            let mn = mn.max(0.0) + pad;
            let mx = mx.max(mn - pad) + pad;
            let end = (gc.col + gc.col_span).min(grid.ncols);
            if end <= gc.col {
                continue;
            }
            let cols = end - gc.col;
            let cur_min: f32 = min_w[gc.col..end].iter().sum();
            let cur_max: f32 = max_w[gc.col..end].iter().sum();
            if mn > cur_min {
                let add = (mn - cur_min) / cols as f32;
                for v in &mut min_w[gc.col..end] {
                    *v += add;
                }
            }
            if mx > cur_max {
                let add = (mx - cur_max.max(cur_min)) / cols as f32;
                for v in &mut max_w[gc.col..end] {
                    *v += add.max(0.0);
                }
            }
        }
    }
    for i in 0..grid.ncols {
        if let Some(hint) = col_hints.get(i).copied().flatten() {
            min_w[i] = min_w[i].max(hint.min(avail_w * 0.8));
            max_w[i] = max_w[i].max(hint);
        }
        if max_w[i] < min_w[i] {
            max_w[i] = min_w[i];
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn build_table_layout<'o, 'e, 'a>(
    table: &Table,
    grid: &Grid<'_>,
    avail_w: f32,
    env: &'e LayoutEnv<'a>,
    opts: &'o LayoutOptions,
    mode: &Mode,
    base_path: &str,
    budget: &mut Budget<'_>,
) -> Result<TableLayout> {
    let avail_w = avail_w.max(1.0);
    // First pass: base scale intrinsic widths.
    let base_scale = mode.font_scale;
    let mut min_w = vec![0.0f32; grid.ncols];
    let mut max_w = vec![0.0f32; grid.ncols];
    let mut col_hints: Vec<Option<f32>> = vec![None; grid.ncols];
    for (i, hint) in table.col_widths.iter().enumerate() {
        if i >= grid.ncols {
            break;
        }
        if let Some(dim) = hint {
            let v = match *dim {
                Dim::Percent(p) => avail_w * (p / 100.0),
                Dim::Pt(pt) => pt * base_scale,
            };
            if v.is_finite() && v > 0.0 {
                col_hints[i] = Some(v);
            }
        }
    }
    compute_table_intrinsic(
        grid, &col_hints, avail_w, env, opts, mode, base_scale, 1.0, &mut min_w, &mut max_w, budget,
    )?;
    let mut cell_scale = base_scale;
    let mut pad_factor = 1.0f32;
    let sum_min: f32 = min_w.iter().sum();
    if sum_min > avail_w && sum_min > 0.0 {
        let mut min_font_scale = 0.0f32;
        for row in &grid.rows {
            for gc in &row.cells {
                let fs = gc.cell.style.font_size_pt;
                if fs > 0.0 {
                    min_font_scale = min_font_scale.max(MIN_TABLE_FONT_PT / fs);
                }
            }
        }
        let floor_scale = (base_scale * 0.72)
            .max(min_font_scale.min(base_scale))
            .min(base_scale);
        let target = (base_scale * (avail_w / sum_min)).clamp(floor_scale, base_scale);
        if target < base_scale - 0.0001 {
            cell_scale = target;
            compute_table_intrinsic(
                grid, &col_hints, avail_w, env, opts, mode, cell_scale, 1.0, &mut min_w,
                &mut max_w, budget,
            )?;
        }
        let sum_after_scale: f32 = min_w.iter().sum();
        if sum_after_scale > avail_w + 0.01 {
            for factor in [0.75f32, 0.5, 0.25, 0.0] {
                pad_factor = factor;
                compute_table_intrinsic(
                    grid, &col_hints, avail_w, env, opts, mode, cell_scale, pad_factor, &mut min_w,
                    &mut max_w, budget,
                )?;
                let fitted: f32 = min_w.iter().sum();
                if fitted <= avail_w + 0.01 {
                    break;
                }
            }
        }
    }
    let sum_min2: f32 = min_w.iter().sum();
    let mut widths = vec![0.0f32; grid.ncols];
    let use_hints_all = col_hints.iter().all(|h| h.is_some());
    let mut use_hint_widths = false;
    if use_hints_all {
        let hint_sum: f32 = col_hints.iter().filter_map(|h| *h).sum();
        if hint_sum > 0.0 {
            let f = avail_w / hint_sum;
            for i in 0..grid.ncols {
                widths[i] = col_hints[i].unwrap_or(0.0) * f;
            }
            use_hint_widths = true;
        }
    }
    let hints_violate_min = use_hint_widths
        && sum_min2 <= avail_w + 0.01
        && widths.iter().enumerate().any(|(i, w)| *w + 0.01 < min_w[i]);
    if !use_hint_widths || hints_violate_min {
        widths.fill(0.0);
        let cols = grid.ncols.max(1) as f32;
        if sum_min2 > avail_w + 0.01 && sum_min2 > 0.0 {
            // The minimum content widths exceed the available width. Keep as many
            // columns at their full min width as fit; only the widest columns give
            // way, so a single oversized cell does not force every short word in
            // its neighbours to be emergency-broken.
            let ncols = grid.ncols;
            let mut kept = vec![false; ncols];
            loop {
                let remaining_cols = kept.iter().filter(|k| !**k).count();
                if remaining_cols == 0 {
                    break;
                }
                let kept_sum: f32 = (0..ncols)
                    .filter(|&i| kept[i])
                    .map(|i| min_w[i])
                    .sum();
                let share = (avail_w - kept_sum).max(0.0) / remaining_cols as f32;
                let mut changed = false;
                for i in 0..ncols {
                    if !kept[i] && min_w[i] <= share + 0.001 {
                        kept[i] = true;
                        changed = true;
                    }
                }
                if !changed {
                    break;
                }
            }
            let kept_sum: f32 = (0..ncols)
                .filter(|&i| kept[i])
                .map(|i| min_w[i])
                .sum();
            let remaining = (avail_w - kept_sum).max(0.0);
            let loose_sum: f32 = (0..ncols)
                .filter(|&i| !kept[i])
                .map(|i| min_w[i].max(0.01))
                .sum();
            for i in 0..ncols {
                if kept[i] {
                    widths[i] = min_w[i];
                } else if loose_sum > 0.0 {
                    widths[i] = remaining * (min_w[i].max(0.01) / loose_sum);
                } else {
                    widths[i] = remaining / ncols.max(1) as f32;
                }
            }
        } else {
            let remaining = (avail_w - sum_min2).max(0.0);
            let extras: Vec<f32> = (0..grid.ncols)
                .map(|i| (max_w[i].max(min_w[i]) - min_w[i]).max(0.0))
                .collect();
            let esum: f32 = extras.iter().sum();
            for i in 0..grid.ncols {
                let add = if esum > 0.01 {
                    remaining * (extras[i] / esum)
                } else if sum_min2 > 0.0 {
                    remaining * (min_w[i] / sum_min2)
                } else {
                    remaining / cols
                };
                widths[i] = min_w[i] + add;
            }
        }
    }
    let total: f32 = widths.iter().sum();
    if total > 0.0 && (total - avail_w).abs() > 0.001 {
        let f = avail_w / total;
        for w in &mut widths {
            *w *= f;
        }
    }

    let mut rows: Vec<RowLayout> = Vec::with_capacity(grid.rows.len());
    for grow in &grid.rows {
        let mut cells: Vec<CellPlacement> = Vec::new();
        let mut row_h = 0.0f32;
        for gc in &grow.cells {
            let style = &gc.cell.style;
            let pad = Edges {
                top: scaled_cell_pad(style.padding.top, cell_scale, pad_factor),
                right: scaled_cell_pad(style.padding.right, cell_scale, pad_factor),
                bottom: scaled_cell_pad(style.padding.bottom, cell_scale, pad_factor),
                left: scaled_cell_pad(style.padding.left, cell_scale, pad_factor),
            };
            let bw = border_widths(&style.border, cell_scale);
            let col0 = gc.col.min(widths.len().saturating_sub(1));
            let span = gc.col_span.max(1).min(widths.len().saturating_sub(col0));
            let cw: f32 = widths[col0..col0 + span].iter().sum::<f32>().max(0.5);
            let raw_left = pad.left + bw.left;
            let raw_right = pad.right + bw.right;
            let scale_pad = if raw_left + raw_right > cw * 0.5 {
                (cw * 0.5 / (raw_left + raw_right).max(0.001)).clamp(0.0, 1.0)
            } else {
                1.0
            };
            let pad_left = raw_left * scale_pad;
            let pad_top = (pad.top + bw.top) * scale_pad;
            let inner_w = (cw - (raw_left + raw_right) * scale_pad).max(0.5);
            let env_local = env;
            let opts_local = opts;
            let mode_local = Mode {
                font_scale: cell_scale,
                publisher_styles: mode.publisher_styles,
                user_font: mode.user_font.clone(),
                hyphenate: mode.hyphenate,
                apply_user_opts: mode.apply_user_opts,
            };
            let mut flow = Flow::new(
                env_local,
                opts_local,
                mode_local,
                inner_w,
                TALL_PAGE_PT,
                0.0,
                TALL_PAGE_PT,
                base_path,
            );
            flow.layout_sequence(&gc.cell.blocks, 0.0, inner_w, false)?;
            let pages = flow.finish_into_pages()?;
            let height = pages.last().map(page_content_bottom).unwrap_or(0.0);
            let filtered: Vec<PageLayout> = pages
                .into_iter()
                .filter(|p| {
                    !p.cmds.is_empty()
                        || !p.glyphs.is_empty()
                        || !p.images.is_empty()
                        || !p.rules.is_empty()
                        || !p.blocks.is_empty()
                })
                .collect();
            let chunk = build_chunk(filtered, height);
            let cell_h = chunk.height + pad.top + pad.bottom + bw.top + bw.bottom;
            row_h = row_h.max(cell_h);
            cells.push(CellPlacement {
                col: gc.col,
                col_span: gc.col_span,
                is_header: gc.is_header,
                semantic_header: gc.is_header || gc.cell.is_header,
                chunk,
                pad_left,
                pad_top,
                bg_color: style.background_color,
                border: style.border,
                borders_blank: borders_blank(&style.border),
            });
        }
        rows.push(RowLayout {
            cells,
            height: row_h.max(1.0),
            group: grow.group,
            is_header: grow.is_header,
            block_id: 0,
            // Row-level block spans use the table block id when placed; overwritten below.
        });
    }
    Ok(TableLayout {
        col_widths: widths,
        rows,
        scale: cell_scale,
    })
}

fn find_first_media(blocks: &[Block]) -> Option<MediaRef> {
    for b in blocks {
        match &b.kind {
            BlockKind::Image(m) => return Some(m.clone()),
            BlockKind::Figure { blocks, caption } => {
                if let Some(m) = find_first_media(blocks) {
                    return Some(m);
                }
                if let Some(m) = find_first_media(caption) {
                    return Some(m);
                }
            }
            BlockKind::Blockquote { blocks } | BlockKind::Container { blocks } => {
                if let Some(m) = find_first_media(blocks) {
                    return Some(m);
                }
            }
            BlockKind::Paragraph { inlines }
            | BlockKind::Heading { inlines, .. }
            | BlockKind::CodeBlock { inlines } => {
                for i in inlines {
                    if let Inline::Image(m) = i {
                        return Some(m.clone());
                    }
                }
            }
            BlockKind::List { items, .. } => {
                for it in items {
                    if let Some(m) = find_first_media(&it.blocks) {
                        return Some(m);
                    }
                }
            }
            BlockKind::Table(_) | BlockKind::Rule => {}
        }
    }
    None
}

fn fit_media_rect(aspect: f32, page: Rect, cover: bool) -> Rect {
    let pw = page.width().max(1.0);
    let ph = page.height().max(1.0);
    let pa = pw / ph;
    let a = aspect.clamp(0.05, 20.0);
    let (w, h) = if cover {
        if a > pa { (ph * a, ph) } else { (pw, pw / a) }
    } else if a > pa {
        (pw, pw / a)
    } else {
        (ph * a, ph)
    };
    let x0 = page.x0 + (pw - w) * 0.5;
    let y0 = page.y0 + (ph - h) * 0.5;
    Rect::new(x0, y0, x0 + w, y0 + h)
}

fn media_reft_aspect(media: &MediaRef, env: &LayoutEnv<'_>) -> f32 {
    let nat = natural_media_size(media, env);
    let nat_pt = nat.map(|(w, h)| (w * 0.75, h * 0.75));
    let a = media_aspect(nat_pt, 4.0 / 3.0);
    if nat_pt.is_none()
        && let (Some(Dim::Pt(w)), Some(Dim::Pt(h))) = (media.width, media.height)
        && w > 0.0
        && h > 0.0
    {
        return (w / h).clamp(0.05, 20.0);
    }
    a
}

/// Lay out one parsed chapter into pages.
pub fn layout_chapter(ir: &ChapterIr, env: &LayoutEnv<'_>) -> Result<ChapterLayout> {
    check_cancel(env)?;
    if env.is_fxl {
        return layout_fxl_chapter(ir, env);
    }
    let opts = env.opts.sanitized();
    let mode = Mode {
        font_scale: opts.font_size_pt / NOMINAL_ROOT_PT,
        publisher_styles: opts.publisher_styles,
        user_font: opts.font.clone(),
        hyphenate: opts.hyphenate,
        apply_user_opts: true,
    };
    // Full-bleed cover branch for reflowable books.
    if (env.is_cover_spine || env.spine == 0)
        && ir.is_single_image_page
        && let Some(media) = find_first_media(&ir.blocks)
    {
        let page_w = opts.page_width_pt;
        let page_h = opts.page_height_pt;
        let page_rect = Rect::new(0.0, 0.0, page_w, page_h);
        let aspect = media_reft_aspect(&media, env);
        let page_aspect = page_w / page_h.max(1.0);
        let ratio = (aspect / page_aspect).max(page_aspect / aspect);
        let use_cover = ratio <= 1.35;
        let rect = fit_media_rect(aspect, page_rect, use_cover);
        let mut pb = PageBuilder::new(page_w, page_h, env.spine, false, env.spread);
        pb.start = FlowLocation {
            spine: env.spine,
            block: ir.blocks.first().map(|b| b.id).unwrap_or(0),
            ..FlowLocation::default()
        };
        pb.start_set = true;
        pb.has_content = true;
        pb.back.push(DrawCmd::PushClipRect(page_rect));
        emit_media_cmds(
            &mut pb.back,
            &mut pb.images,
            &media,
            rect,
            true,
            true,
            env,
            &ir.base_path,
        )?;
        pb.back.push(DrawCmd::PopClip);
        if let Some(link) = &media.link {
            merge_link(&mut pb.links, rect, &link.target, link.is_noteref);
        }
        if !media.alt.trim().is_empty() {
            pb.sem_leaf(&[], SemanticRole::Figure, rect, &media.alt);
        }
        for b in &ir.blocks {
            for a in &b.anchors {
                pb.anchors.push((a.clone(), 0.0));
            }
        }
        let page = pb.finish();
        let mut anchors = FxHashMap::default();
        for (a, y) in &page.anchors {
            anchors.entry(a.clone()).or_insert((0, *y));
        }
        let approx_bytes = page.approx_bytes() + std::mem::size_of::<ChapterLayout>();
        return Ok(ChapterLayout {
            spine: env.spine,
            pages: vec![page],
            anchors,
            approx_bytes,
        });
    }
    // Reflowable layout.
    let mh = opts.margin_horizontal_pt;
    let mv = opts.margin_vertical_pt;
    let content_x = mh;
    let content_w = (opts.page_width_pt - 2.0 * mh).max(MIN_CONTENT_PT);
    let y_top = mv;
    let continuous = opts.pagination == crate::types::PaginationMode::ContinuousChapter;
    let (page_h, y_bot) = if continuous {
        let y_bot = (TALL_PAGE_PT - mv).max(y_top + MIN_CONTENT_PT);
        (TALL_PAGE_PT, y_bot)
    } else {
        let y_bot = (opts.page_height_pt - mv).max(y_top + MIN_CONTENT_PT);
        (opts.page_height_pt, y_bot)
    };
    let mut flow = Flow::new(
        env,
        &opts,
        mode,
        opts.page_width_pt,
        page_h,
        y_top,
        y_bot,
        &ir.base_path,
    );
    flow.mode.apply_user_opts = true;
    flow.layout_sequence(&ir.blocks, content_x, content_w, true)?;
    let mut pages = flow.finish_into_pages()?;
    let mut anchors = std::mem::take(&mut flow.anchors);
    if continuous && let Some(last) = pages.last_mut() {
        let bottom = page_content_bottom(last);
        let min_h = opts.page_height_pt.min(200.0);
        let new_h = (bottom + mv).max(min_h).min(page_h).max(1.0);
        last.height = new_h;
        for p in &mut pages {
            p.width = opts.page_width_pt;
        }
    }
    for (pi, p) in pages.iter().enumerate() {
        for (a, y) in &p.anchors {
            anchors.entry(a.clone()).or_insert((pi, *y));
        }
    }
    let approx_bytes: usize = pages.iter().map(PageLayout::approx_bytes).sum::<usize>()
        + std::mem::size_of::<ChapterLayout>();
    Ok(ChapterLayout {
        spine: env.spine,
        pages,
        anchors,
        approx_bytes,
    })
}

fn layout_fxl_chapter(ir: &ChapterIr, env: &LayoutEnv<'_>) -> Result<ChapterLayout> {
    let opts = env.opts.sanitized();
    let mut page_w = opts.page_width_pt;
    let mut page_h = opts.page_height_pt;
    if let Some(vp) = ir.viewport {
        if vp.width.is_finite() && vp.height.is_finite() && vp.width > 0.0 && vp.height > 0.0 {
            page_w = vp.width;
            page_h = vp.height;
        }
    } else if let Some(media) = find_first_media(&ir.blocks)
        && let Some((nw, nh)) = natural_media_size(&media, env)
    {
        page_w = nw * 0.75;
        page_h = nh * 0.75;
    }
    page_w = page_w.clamp(32.0, 4096.0);
    page_h = page_h.clamp(32.0, 4096.0);
    let mode = Mode {
        font_scale: 1.0,
        publisher_styles: true,
        user_font: LayoutFont::Publisher,
        hyphenate: false,
        apply_user_opts: false,
    };
    let mut pb = PageBuilder::new(page_w, page_h, env.spine, true, env.spread);
    pb.start = FlowLocation {
        spine: env.spine,
        block: ir.blocks.first().map(|b| b.id).unwrap_or(0),
        ..FlowLocation::default()
    };
    pb.start_set = true;
    // Body background and clip.
    let body_decor = BoxDecor {
        bg_color: ir.body_style.background_color,
        bg_image: ir.body_style.background_image.clone(),
        bg_size: ir.body_style.background_size,
        border: Borders::default(),
        radius: 0.0,
        opacity: 1.0,
    };
    let mut tmp_rules: Vec<Rect> = Vec::new();
    let mut tmp_images: Vec<Rect> = Vec::new();
    append_decor(
        &body_decor,
        Rect::new(0.0, 0.0, page_w, page_h),
        env,
        &ir.base_path,
        &mut pb.back,
        &mut tmp_rules,
        &mut tmp_images,
        1.0,
    )?;
    pb.images.extend(tmp_images);
    pb.cmds
        .push(DrawCmd::PushClipRect(Rect::new(0.0, 0.0, page_w, page_h)));
    let fxl = FxlCtx {
        env,
        mode,
        base_path: &ir.base_path,
        opts,
    };
    let mut flow = FxlFlow {
        pb: &mut pb,
        fxl: &fxl,
        budget: Budget::new(env.limits, env.cancel),
        sem_stack: Vec::new(),
    };
    flow.render_blocks(&ir.blocks, 0.0, 0.0, page_w, page_h, true)?;
    let mut absolute: Vec<&Block> = Vec::new();
    collect_absolute(&ir.blocks, &mut absolute);
    absolute.sort_by_key(|b| b.style.z_index);
    for ab in absolute {
        flow.render_absolute(ab, page_w, page_h)?;
    }
    pb.cmds.push(DrawCmd::PopClip);
    pb.has_content = true;
    let page = pb.finish();
    let mut anchors = FxHashMap::default();
    for (a, y) in &page.anchors {
        anchors.entry(a.clone()).or_insert((0, *y));
    }
    let approx_bytes = page.approx_bytes() + std::mem::size_of::<ChapterLayout>();
    Ok(ChapterLayout {
        spine: env.spine,
        pages: vec![page],
        anchors,
        approx_bytes,
    })
}

struct FxlCtx<'e, 'a> {
    env: &'e LayoutEnv<'a>,
    mode: Mode,
    base_path: &'e str,
    opts: LayoutOptions,
}

struct FxlFlow<'p, 'e, 'a> {
    pb: &'p mut PageBuilder,
    fxl: &'p FxlCtx<'e, 'a>,
    budget: Budget<'a>,
    sem_stack: Vec<SemanticRole>,
}

impl<'p, 'e, 'a> FxlFlow<'p, 'e, 'a> {
    fn add_anchor(&mut self, name: &str, y: f32) {
        self.pb.anchors.push((name.to_string(), y));
    }

    fn sem_push(&mut self, role: SemanticRole) {
        self.sem_stack.push(role);
    }

    fn sem_pop(&mut self) {
        self.sem_stack.pop();
        self.pb.sem_close_to(self.sem_stack.len());
    }

    fn sem_leaf(&mut self, role: SemanticRole, rect: Rect, label: &str) {
        let FxlFlow { pb, sem_stack, .. } = self;
        pb.sem_leaf(sem_stack, role, rect, label);
    }

    #[allow(clippy::too_many_arguments)]
    fn render_blocks(
        &mut self,
        blocks: &[Block],
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        ignore_margins: bool,
    ) -> Result<f32> {
        let mut cy = y;
        for block in blocks {
            if block.style.display == Display::None {
                continue;
            }
            self.budget.tick_op()?;
            if block.style.position == crate::ir::Position::Absolute {
                continue;
            }
            let bh = self.render_block(block, x, cy, w, (h - (cy - y)).max(0.0), ignore_margins)?;
            cy += bh;
        }
        Ok(cy - y)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_block(
        &mut self,
        block: &Block,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        ignore_margins: bool,
    ) -> Result<f32> {
        if block.style.position == crate::ir::Position::Absolute
            || block.style.display == Display::None
        {
            return Ok(0.0);
        }
        let style = &block.style;
        let scale = 1.0f32;
        let bw = border_widths(&style.border, scale);
        let pad = scaled_edges(style.padding, scale);
        let margin_top = if ignore_margins {
            0.0
        } else {
            style.margin.top
        };
        let margin_bottom = if ignore_margins {
            0.0
        } else {
            style.margin.bottom
        };
        let outer_y = y + margin_top;
        let mut box_w = w;
        if let Some(width) = style.width {
            let v = width.resolve(w);
            if v.is_finite() && v > 0.0 {
                box_w = v;
            }
        }
        box_w = box_w.clamp(0.0, w.max(0.0));
        let mut box_x = x;
        if style.margin_left_auto && style.margin_right_auto {
            box_x = x + (w - box_w) * 0.5;
        } else if style.margin_left_auto {
            box_x = x + (w - box_w);
        }
        let inner_x = box_x + bw.left + pad.left;
        let inner_w = (box_w - bw.left - bw.right - pad.left - pad.right).max(1.0);
        let inner_y = outer_y + bw.top + pad.top;
        for a in &block.anchors {
            self.add_anchor(a, outer_y);
        }
        if !self.pb.start_set {
            self.pb.start = FlowLocation {
                spine: self.fxl.env.spine,
                block: block.id,
                char_offset: 0,
                anchor: block.anchors.first().cloned(),
            };
            self.pb.start_set = true;
        }
        let decor = BoxDecor {
            bg_color: style.background_color,
            bg_image: style.background_image.clone(),
            bg_size: style.background_size,
            border: if matches!(block.kind, BlockKind::Rule) {
                Borders::default()
            } else {
                style.border
            },
            radius: style.border_radius_pt,
            opacity: if style.opacity.is_finite() {
                style.opacity.clamp(0.0, 1.0)
            } else {
                1.0
            },
        };
        let content_h = self.content_height(block, inner_w, h);
        let cmd_mark = self.pb.cmds.len();
        let used_h = self
            .render_block_inner(block, inner_x, inner_y, inner_w, content_h)?
            .max(0.0);
        let mut box_h = bw.top + pad.top + used_h + bw.bottom + pad.bottom;
        if used_h <= 0.01
            && let Some(hd) = style.height
        {
            let declared = hd.resolve(h.max(1.0));
            if declared.is_finite() && declared > 0.0 {
                box_h = box_h.max(declared + bw.top + bw.bottom + pad.top + pad.bottom);
            }
        }
        let box_rect = Rect::new(box_x, outer_y, box_x + box_w, outer_y + box_h);
        let mut sink: Vec<DrawCmd> = Vec::new();
        let mut rules: Vec<Rect> = Vec::new();
        let mut images: Vec<Rect> = Vec::new();
        append_decor(
            &decor,
            box_rect,
            self.fxl.env,
            self.fxl.base_path,
            &mut sink,
            &mut rules,
            &mut images,
            scale,
        )?;
        // Paint this block's background and border above the body background and earlier siblings,
        // yet behind its own children.
        if !sink.is_empty() {
            self.pb.cmds.splice(cmd_mark..cmd_mark, sink);
        }
        self.pb.rules.extend(rules);
        self.pb.images.extend(images);
        Ok(margin_top + box_h + margin_bottom)
    }

    fn render_absolute(&mut self, block: &Block, page_w: f32, page_h: f32) -> Result<()> {
        let style = &block.style;
        let left = style.left.map(|d| d.resolve(page_w));
        let right = style.right.map(|d| d.resolve(page_w));
        let top = style.top.map(|d| d.resolve(page_h));
        let bottom = style.bottom.map(|d| d.resolve(page_h));
        let mut w = style.width.map(|d| d.resolve(page_w));
        if w.is_none()
            && let (Some(l), Some(r)) = (left, right)
        {
            w = Some((page_w - l - r).max(1.0));
        }
        let mut h = style.height.map(|d| d.resolve(page_h));
        if h.is_none()
            && let (Some(t), Some(b)) = (top, bottom)
        {
            h = Some((page_h - t - b).max(1.0));
        }
        let box_w = w.unwrap_or_else(|| match (left, right) {
            (Some(l), None) => (page_w - l).max(1.0),
            (None, Some(r)) => (page_w - r).max(1.0),
            _ => page_w,
        });
        let box_h = h;
        let x = left.unwrap_or(match (right, box_w) {
            (Some(r), _) => page_w - r - box_w,
            _ => 0.0,
        });
        let y = top.unwrap_or(match (bottom, box_h) {
            (Some(b), Some(bh)) => page_h - b - bh,
            (Some(b), None) => page_h - b,
            _ => 0.0,
        });
        let bw = border_widths(&style.border, 1.0);
        let pad = scaled_edges(style.padding, 1.0);
        let inner_x = x + bw.left + pad.left;
        let inner_w = (box_w - bw.left - bw.right - pad.left - pad.right).max(1.0);
        let inner_y = y + bw.top + pad.top;
        for a in &block.anchors {
            self.add_anchor(a, y);
        }
        if !self.pb.start_set {
            self.pb.start = FlowLocation {
                spine: self.fxl.env.spine,
                block: block.id,
                char_offset: 0,
                anchor: block.anchors.first().cloned(),
            };
            self.pb.start_set = true;
        }
        let avail_h = box_h
            .map(|bh| (bh - bw.top - bw.bottom - pad.top - pad.bottom).max(1.0))
            .unwrap_or_else(|| (page_h - inner_y).max(1.0));
        let cmd_mark = self.pb.cmds.len();
        let used_h = self
            .render_block_inner(block, inner_x, inner_y, inner_w, avail_h)?
            .max(0.0);
        let final_h = box_h.unwrap_or_else(|| {
            (used_h + bw.top + pad.top + bw.bottom + pad.bottom).max(1.0)
        });
        let rect = Rect::new(x, y, x + box_w, y + final_h);
        let decor = BoxDecor {
            bg_color: style.background_color,
            bg_image: style.background_image.clone(),
            bg_size: style.background_size,
            border: if matches!(block.kind, BlockKind::Rule) {
                Borders::default()
            } else {
                style.border
            },
            radius: style.border_radius_pt,
            opacity: if style.opacity.is_finite() {
                style.opacity.clamp(0.0, 1.0)
            } else {
                1.0
            },
        };
        let mut sink: Vec<DrawCmd> = Vec::new();
        let mut rules: Vec<Rect> = Vec::new();
        let mut images: Vec<Rect> = Vec::new();
        append_decor(
            &decor,
            rect,
            self.fxl.env,
            self.fxl.base_path,
            &mut sink,
            &mut rules,
            &mut images,
            1.0,
        )?;
        if !sink.is_empty() {
            self.pb.cmds.splice(cmd_mark..cmd_mark, sink);
        }
        self.pb.rules.extend(rules);
        self.pb.images.extend(images);
        self.pb.blocks.push(BlockSpan {
            block: block.id,
            char_start: 0,
            char_end: 0,
            y_top: y,
            y_bottom: y + final_h,
        });
        Ok(())
    }

    fn content_height(&self, block: &Block, inner_w: f32, avail_h: f32) -> f32 {
        if let Some(hd) = block.style.height {
            let v = hd.resolve(avail_h.max(1.0));
            if v.is_finite() && v > 0.0 {
                return v;
            }
        }
        let _ = inner_w;
        avail_h.max(1.0)
    }

    fn render_block_inner(&mut self, block: &Block, x: f32, y: f32, w: f32, h: f32) -> Result<f32> {
        let style = &block.style;
        let direction = style.direction;
        match &block.kind {
            BlockKind::Heading { level, inlines } => {
                let sem_role = SemanticRole::Heading {
                    level: (*level).clamp(1, 6),
                };
                let shaped = shape_inlines(
                    inlines,
                    style,
                    &self.fxl.opts,
                    self.fxl.env,
                    &self.fxl.mode,
                    w,
                    style.text_align,
                    true,
                    false,
                    &mut self.budget,
                )?;
                self.paint_shaped(&shaped.lines, x, y, w, block.id, direction, Some(sem_role))
            }
            BlockKind::Paragraph { inlines } => {
                let shaped = shape_inlines(
                    inlines,
                    style,
                    &self.fxl.opts,
                    self.fxl.env,
                    &self.fxl.mode,
                    w,
                    style.text_align,
                    false,
                    false,
                    &mut self.budget,
                )?;
                self.paint_shaped(
                    &shaped.lines,
                    x,
                    y,
                    w,
                    block.id,
                    direction,
                    Some(SemanticRole::Paragraph),
                )
            }
            BlockKind::CodeBlock { inlines } => {
                let shaped = shape_inlines(
                    inlines,
                    style,
                    &self.fxl.opts,
                    self.fxl.env,
                    &self.fxl.mode,
                    w,
                    TextAlign::Start,
                    false,
                    true,
                    &mut self.budget,
                )?;
                self.paint_shaped(
                    &shaped.lines,
                    x + 5.0,
                    y,
                    (w - 10.0).max(1.0),
                    block.id,
                    direction,
                    Some(SemanticRole::Paragraph),
                )
            }
            BlockKind::Rule => {
                let top = style.border.top;
                let (line_w, color) = if top.visible() {
                    (
                        top.width_pt.clamp(0.25, 12.0),
                        top.color.unwrap_or(Color::BLACK),
                    )
                } else {
                    (0.75, Color::rgba(0, 0, 0, 110))
                };
                let rect = Rect::new(x, y, x + w, y + line_w);
                self.pb.cmds.push(DrawCmd::FillRect {
                    rect,
                    color,
                    is_text: false,
                });
                self.pb.rules.push(rect);
                self.pb.blocks.push(BlockSpan {
                    block: block.id,
                    char_start: 0,
                    char_end: 0,
                    y_top: y,
                    y_bottom: y + line_w,
                });
                Ok(line_w)
            }
            BlockKind::Image(media) => {
                let (iw, ih) = measure_media(media, w, h.max(1.0), self.fxl.env, true);
                let rect = Rect::new(x, y, x + iw, y + ih);
                emit_media_cmds(
                    &mut self.pb.cmds,
                    &mut self.pb.images,
                    media,
                    rect,
                    style.text_align == TextAlign::Center,
                    false,
                    self.fxl.env,
                    self.fxl.base_path,
                )?;
                if let Some(link) = &media.link {
                    merge_link(&mut self.pb.links, rect, &link.target, link.is_noteref);
                }
                if !media.alt.trim().is_empty() {
                    self.sem_leaf(SemanticRole::Figure, rect, &media.alt);
                }
                self.pb.blocks.push(BlockSpan {
                    block: block.id,
                    char_start: 0,
                    char_end: 0,
                    y_top: y,
                    y_bottom: y + ih,
                });
                Ok(ih)
            }
            BlockKind::Figure { blocks, caption } => {
                let mut cy = y;
                for b in blocks {
                    let bh = self.render_block(b, x, cy, w, (y + h - cy).max(1.0), true)?;
                    cy += bh;
                }
                for b in caption {
                    let bh = self.render_block(b, x, cy, w, (y + h - cy).max(1.0), true)?;
                    cy += bh;
                }
                Ok(cy - y)
            }
            BlockKind::Blockquote { blocks } | BlockKind::Container { blocks } => {
                // Static children stack sequentially from the container content box top;
                // absolutely positioned descendants are rendered separately.
                self.render_blocks(blocks, x, y, w, h, false)
            }
            BlockKind::List {
                ordered,
                start,
                items,
            } => {
                self.sem_push(SemanticRole::List);
                let mut cy = y;
                let mut counter = *start;
                for item in items {
                    if item.style.display == Display::None {
                        continue;
                    }
                    self.sem_push(SemanticRole::ListItem);
                    let value = item.value.unwrap_or(counter);
                    let marker = if *ordered {
                        ordered_marker(item.style.list_style, value)
                    } else {
                        unordered_marker(item.style.list_style)
                    };
                    if *ordered {
                        counter = value.saturating_add(1);
                    }
                    let fs = item.style.font_size_pt;
                    let marker_w = if marker.is_empty() {
                        0.0
                    } else {
                        (fs * 1.7).max(12.0)
                    };
                    let rtl = item.style.direction == Direction::Rtl;
                    let item_x = if rtl { x } else { x + marker_w };
                    let item_w = (w - marker_w).max(1.0);
                    if !marker.is_empty() {
                        let mut marker_style = item.style.clone();
                        marker_style.text_indent_pt = 0.0;
                        marker_style.text_align = TextAlign::Start;
                        marker_style.margin = Edges::default();
                        marker_style.padding = Edges::default();
                        marker_style.border = Borders::default();
                        marker_style.background_color = None;
                        marker_style.background_image = None;
                        let istyle = InlineStyle::from_computed(&marker_style, false);
                        let inlines = vec![Inline::Text {
                            text: marker,
                            style: istyle,
                            link: None,
                        }];
                        let shaped = shape_inlines(
                            &inlines,
                            &marker_style,
                            &self.fxl.opts,
                            self.fxl.env,
                            &self.fxl.mode,
                            marker_w.max(1.0),
                            TextAlign::Start,
                            false,
                            item.style.is_monospace,
                            &mut self.budget,
                        )?;
                        let mx = if rtl { x + w - marker_w } else { x };
                        let _ = self.paint_shaped(
                            &shaped.lines,
                            mx,
                            cy,
                            marker_w,
                            block.id,
                            shaped.direction,
                            None,
                        )?;
                    }
                    let mut icy = cy;
                    for b in &item.blocks {
                        let bh = self.render_block(
                            b,
                            item_x,
                            icy,
                            item_w,
                            (y + h - icy).max(1.0),
                            true,
                        )?;
                        icy += bh;
                    }
                    cy = icy;
                    self.sem_pop();
                }
                self.sem_pop();
                Ok(cy - y)
            }
            BlockKind::Table(table) => self.render_table_fxl(table, x, y, w, h, block.id),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn paint_shaped(
        &mut self,
        lines: &[ShapedLine],
        x: f32,
        y: f32,
        _w: f32,
        block_id: u32,
        direction: Direction,
        sem_role: Option<SemanticRole>,
    ) -> Result<f32> {
        let FxlFlow {
            pb,
            fxl,
            sem_stack,
            ..
        } = self;
        let env = fxl.env;
        let h = draw_lines_into_page(
            pb,
            lines,
            x,
            y,
            direction,
            block_id,
            env,
            fxl.base_path,
            env.spine,
            true,
            sem_stack,
            sem_role,
        )?;
        Ok(h)
    }

    #[allow(clippy::too_many_arguments)]
    fn render_table_fxl(
        &mut self,
        table: &Table,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        block_id: u32,
    ) -> Result<f32> {
        let mut cy = y;
        if !table.caption.is_empty() {
            let mut cstyle = ComputedStyle {
                text_align: TextAlign::Center,
                font_size_pt: 10.5,
                ..ComputedStyle::default()
            };
            cstyle.direction = table_style_direction(table);
            let shaped = shape_inlines(
                &table.caption,
                &cstyle,
                &self.fxl.opts,
                self.fxl.env,
                &self.fxl.mode,
                w,
                TextAlign::Center,
                false,
                false,
                &mut self.budget,
            )?;
            cy += self.paint_shaped(
                &shaped.lines,
                x,
                cy,
                w,
                block_id,
                shaped.direction,
                Some(SemanticRole::Paragraph),
            )?;
        }
        let grid = build_grid(table);
        if grid.rows.is_empty() || grid.ncols == 0 {
            return Ok(cy - y);
        }
        self.sem_push(SemanticRole::Table);
        let mode = self.fxl.mode.clone();
        let mut layout = build_table_layout(
            table,
            &grid,
            w,
            self.fxl.env,
            &self.fxl.opts,
            &mode,
            self.fxl.base_path,
            &mut self.budget,
        )?;
        for row in &mut layout.rows {
            row.block_id = block_id;
        }
        let col_widths = layout.col_widths;
        for row in &layout.rows {
            let y0 = cy;
            let row_h = row.height.max(1.0);
            self.sem_push(SemanticRole::Row);
            let mut decor: Vec<DrawCmd> = Vec::new();
            let mut rules: Vec<Rect> = Vec::new();
            for cell in &row.cells {
                let col0 = cell.col.min(col_widths.len().saturating_sub(1));
                let span = cell
                    .col_span
                    .max(1)
                    .min(col_widths.len().saturating_sub(col0));
                let cx0: f32 = x + col_widths[..col0].iter().sum::<f32>();
                let cw: f32 = col_widths[col0..col0 + span].iter().sum::<f32>();
                let rect = Rect::new(cx0, y0, cx0 + cw, y0 + row_h);
                let bg = cell.bg_color.or_else(|| {
                    if row.is_header || cell.is_header {
                        Some(Color::rgba(0, 0, 0, 14))
                    } else {
                        None
                    }
                });
                if let Some(bg) = bg {
                    decor.push(DrawCmd::FillRect {
                        rect,
                        color: bg,
                        is_text: false,
                    });
                }
                if cell.borders_blank {
                    let gray = Color::rgba(0, 0, 0, 80);
                    let e = BorderEdge {
                        width_pt: 0.5,
                        style: BorderStyle::Solid,
                        color: Some(gray),
                    };
                    let b = Borders {
                        top: e,
                        right: e,
                        bottom: e,
                        left: e,
                    };
                    push_border_cmds(&b, rect, 1.0, &mut decor, &mut rules);
                } else {
                    push_border_cmds(&cell.border, rect, layout.scale, &mut decor, &mut rules);
                }
            }
            let mut new_back = decor;
            new_back.extend(std::mem::take(&mut self.pb.back));
            self.pb.back = new_back;
            self.pb.rules.extend(rules);
            for cell in &row.cells {
                let col0 = cell.col.min(col_widths.len().saturating_sub(1));
                let span = cell
                    .col_span
                    .max(1)
                    .min(col_widths.len().saturating_sub(col0));
                let cx0: f32 = x + col_widths[..col0].iter().sum::<f32>();
                let cw: f32 = col_widths[col0..col0 + span].iter().sum::<f32>();
                place_chunk(
                    self.pb,
                    &cell.chunk,
                    cx0 + cell.pad_left,
                    y0 + cell.pad_top,
                    None,
                    None,
                );
                let role = if cell.semantic_header {
                    SemanticRole::HeaderCell
                } else {
                    SemanticRole::DataCell
                };
                let label = glyphs_label(&cell.chunk.glyphs, None);
                self.sem_leaf(role, Rect::new(cx0, y0, cx0 + cw, y0 + row_h), &label);
            }
            self.pb.blocks.push(BlockSpan {
                block: block_id,
                char_start: 0,
                char_end: 0,
                y_top: y0,
                y_bottom: y0 + row_h,
            });
            cy += row_h;
            self.sem_pop();
            if cy > y + h {
                break;
            }
        }
        self.sem_pop();
        Ok((cy - y).min(h.max(1.0)))
    }
}

fn collect_absolute<'b>(blocks: &'b [Block], out: &mut Vec<&'b Block>) {
    for b in blocks {
        if b.style.display == Display::None {
            continue;
        }
        if b.style.position == crate::ir::Position::Absolute {
            out.push(b);
            continue;
        }
        match &b.kind {
            BlockKind::Container { blocks } | BlockKind::Blockquote { blocks } => {
                collect_absolute(blocks, out)
            }
            BlockKind::Figure { blocks, caption } => {
                collect_absolute(blocks, out);
                collect_absolute(caption, out);
            }
            BlockKind::List { items, .. } => {
                for it in items {
                    collect_absolute(&it.blocks, out);
                }
            }
            _ => {}
        }
    }
}

fn table_style_direction(table: &Table) -> Direction {
    for row in table.header_rows.iter().chain(table.body_rows.iter()) {
        if let Some(cell) = row.cells.first()
            && cell.style.direction != Direction::Auto
        {
            return cell.style.direction;
        }
    }
    Direction::Ltr
}

/// Lay out a standalone raster image or SVG spine item as a single page.
pub fn layout_raw_image_chapter(
    spine: u32,
    path: &str,
    is_svg: bool,
    env: &LayoutEnv<'_>,
) -> Result<ChapterLayout> {
    check_cancel(env)?;
    let opts = env.opts.sanitized();
    let page_w = opts.page_width_pt;
    let page_h = opts.page_height_pt;
    let page_rect = Rect::new(0.0, 0.0, page_w, page_h);
    let media = MediaRef {
        kind: MediaKind::Path(path.to_string()),
        alt: String::new(),
        width: None,
        height: None,
        max_width: None,
        max_height: None,
        link: None,
    };
    let aspect = if is_svg {
        if let Some((_, bytes)) = crate::image::decode_data_uri(path, 1 << 24) {
            let xml = String::from_utf8_lossy(&bytes);
            svg::probe_svg_size(&xml)
                .map(|s| (s.width / s.height.max(1.0)).clamp(0.05, 20.0))
                .unwrap_or(4.0 / 3.0)
        } else if let Some(bytes) = (env.load_bytes)(path) {
            let xml = String::from_utf8_lossy(&bytes);
            svg::probe_svg_size(&xml)
                .map(|s| (s.width / s.height.max(1.0)).clamp(0.05, 20.0))
                .unwrap_or(4.0 / 3.0)
        } else {
            4.0 / 3.0
        }
    } else {
        media_reft_aspect(&media, env)
    };
    let page_aspect = page_w / page_h.max(1.0);
    let ratio = (aspect / page_aspect).max(page_aspect / aspect);
    let rect = fit_media_rect(aspect, page_rect, ratio <= 1.35);
    let mut pb = PageBuilder::new(page_w, page_h, spine, env.is_fxl, env.spread);
    pb.start = FlowLocation {
        spine,
        ..FlowLocation::default()
    };
    pb.start_set = true;
    pb.has_content = true;
    emit_media_cmds(
        &mut pb.cmds,
        &mut pb.images,
        &media,
        rect,
        env.is_cover_spine,
        true,
        env,
        "",
    )?;
    let page = pb.finish();
    let approx_bytes = page.approx_bytes() + std::mem::size_of::<ChapterLayout>();
    Ok(ChapterLayout {
        spine,
        pages: vec![page],
        anchors: FxHashMap::default(),
        approx_bytes,
    })
}
