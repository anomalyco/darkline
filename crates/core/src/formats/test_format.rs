#![forbid(unsafe_code)]
//! A deterministic, line-based test document format. It exercises every format-seam feature
//! (metadata, errors, themes, images, text, outline, links, notes, attachments, reflow) with
//! trivially parseable bytes.

use crate::backend::{Backend, DocInfo, PageContent, Rasterizer, RawGlyph};
use crate::display::{PageList, PageListBuilder};
use crate::error::{Error, ErrorKind, Result};
use crate::format::{
    AttachmentMeta, DocLocation, DocSource, FormatCapabilities, FormatId, FormatMeta, FormatPlugin, NotePreview,
    OpenOptions, ReflowOptions, SealInfo, SharedBytes,
};
use crate::geom::{Quad, Rect, Size};
use crate::outline::{LinkTarget, OutlineItem, PageLink};
use crate::render::{Bitmap, CancelToken, PageTheme, RenderRequest};
use crate::text::TextSource;
use std::collections::{BTreeMap, HashMap};
use vello_cpu::kurbo::{Affine, Rect as KurboRect};

pub const MAGIC: &[u8] = b"RDRTEST1\n";
pub const SETTINGS_ID: &str = "test-doc";
pub const FORMAT_ID: FormatId = FormatId::Other(SETTINGS_ID);
pub const EXTENSION: &str = "rdrt";
pub const MIME: &str = "application/x-reader-test";
pub const DISPLAY_NAME: &str = "Test Document";

const MAX_PAGES: usize = 1024;
const MAX_LINES: usize = 200_000;
const MAX_TEXT_BLOCKS: usize = 100_000;
const PHOTO_SIZE: u32 = 16;
const LIST_MAX_BYTES: usize = 64 << 20;

const BASE_CAPS: FormatCapabilities = FormatCapabilities::TEXT
    .union(FormatCapabilities::OUTLINE)
    .union(FormatCapabilities::LINKS)
    .union(FormatCapabilities::DISPLAY_LIST)
    .union(FormatCapabilities::OCR_CANDIDATE)
    .union(FormatCapabilities::CONVERT_TO_PDF)
    .union(FormatCapabilities::ATTACHMENTS);

static META: FormatMeta = FormatMeta {
    id: FORMAT_ID,
    settings_id: SETTINGS_ID,
    display_name: DISPLAY_NAME,
    extensions: &[EXTENSION],
    mime_types: &[MIME],
    ut_types: &[],
    capabilities: FormatCapabilities::FIXED_PAGE.union(FormatCapabilities::REFLOWABLE).union(BASE_CAPS),
};

/// The plugin for the deterministic test format.
pub struct TestFormatPlugin;

impl TestFormatPlugin {
    pub fn new() -> Self {
        Self
    }
}

impl Default for TestFormatPlugin {
    fn default() -> Self {
        Self::new()
    }
}

impl FormatPlugin for TestFormatPlugin {
    fn meta(&self) -> &'static FormatMeta {
        &META
    }

    fn probe(&self, bytes: &[u8], _ext: Option<&str>) -> u8 {
        if bytes.starts_with(b"RDRTEST1") {
            240
        } else {
            0
        }
    }

    fn open(&self, source: DocSource, opts: &OpenOptions) -> Result<Box<dyn Backend>> {
        if let Some(cancel) = &opts.cancel
            && cancel.is_cancelled()
        {
            return Err(Error::cancelled());
        }
        let backend = TestBackend::parse(source, opts)?;
        if backend.reflowable
            && let Some(reflow_opts) = &opts.reflow
        {
            let cancel = opts.cancel.clone().unwrap_or_default();
            if cancel.is_cancelled() {
                return Err(Error::cancelled());
            }
            let reflowed = backend.reflow_layout(reflow_opts);
            return Ok(Box::new(reflowed));
        }
        Ok(Box::new(backend))
    }
}

#[derive(Clone)]
struct TextBlock {
    x: f32,
    y: f32,
    size: f32,
    rgb: [u8; 3],
    content: String,
    source_block: usize,
}

#[derive(Clone)]
enum Element {
    Rect { rect: Rect, rgba: [u8; 4] },
    Photo { rect: Rect, rgb: [u8; 3] },
    Text(usize),
}

#[derive(Clone)]
struct PageData {
    size: Size,
    elements: Vec<Element>,
    links: Vec<PageLink>,
}

#[derive(Clone)]
struct FlowSourceBlock {
    block_id: usize,
    rgb: [u8; 3],
    content: String,
}

struct TestBackend {
    data: SharedBytes,
    info: DocInfo,
    version: Option<String>,
    pages: Vec<PageData>,
    texts: Vec<TextBlock>,
    flow_source: Vec<FlowSourceBlock>,
    outline: Vec<OutlineItem>,
    notes: HashMap<(usize, usize), NotePreview>,
    attachments: Vec<(AttachmentMeta, Vec<u8>)>,
    reflowable: bool,
    reflow_opts: ReflowOptions,
    flow_positions: Vec<(usize, usize, f32)>,
}

fn bad(message: impl Into<String>) -> Error {
    Error::invalid_document(FORMAT_ID, message.into())
}

fn parse_f32(s: &str) -> Result<f32> {
    let t = s.trim();
    let v: f32 = t.parse().map_err(|_| bad("invalid number"))?;
    if !v.is_finite() {
        return Err(bad("non-finite number"));
    }
    Ok(v)
}

fn parse_usize(s: &str) -> Result<usize> {
    s.trim().parse::<usize>().map_err(|_| bad("invalid integer"))
}

fn parse_opt_f32(s: &str) -> Result<Option<f32>> {
    let t = s.trim();
    if t.is_empty() || t.eq_ignore_ascii_case("none") || t == "-" {
        Ok(None)
    } else {
        parse_f32(t).map(Some)
    }
}

fn parse_u8(s: &str) -> Result<u8> {
    let v = parse_f32(s)?;
    if !(0.0..=255.0).contains(&v) {
        return Err(bad("colour component out of range"));
    }
    Ok(v.round() as u8)
}

fn parse_rgb(parts: &[&str]) -> Result<[u8; 3]> {
    if parts.len() != 3 {
        return Err(bad("invalid colour"));
    }
    Ok([parse_u8(parts[0])?, parse_u8(parts[1])?, parse_u8(parts[2])?])
}

fn parse_rgba(parts: &[&str]) -> Result<[u8; 4]> {
    if parts.len() != 4 {
        return Err(bad("invalid colour"));
    }
    Ok([parse_u8(parts[0])?, parse_u8(parts[1])?, parse_u8(parts[2])?, parse_u8(parts[3])?])
}

fn parse_rect(parts: &[&str]) -> Result<Rect> {
    if parts.len() != 4 {
        return Err(bad("invalid rectangle"));
    }
    let (x, y, w, h) = (parse_f32(parts[0])?, parse_f32(parts[1])?, parse_f32(parts[2])?, parse_f32(parts[3])?);
    if w < 0.0 || h < 0.0 {
        return Err(bad("negative rectangle size"));
    }
    if !(x + w).is_finite() || !(y + h).is_finite() {
        return Err(bad("invalid rectangle"));
    }
    Ok(Rect::new(x, y, x + w, y + h))
}

fn current_page(pages: &mut [PageData]) -> Result<&mut PageData> {
    pages.last_mut().ok_or_else(|| bad("page content before any page"))
}

fn char_advance(c: char, size: f32) -> f32 {
    if c.is_whitespace() {
        size * 0.3
    } else if crate::text::is_cjk(c) {
        size
    } else {
        size * 0.6
    }
}

fn glyph_rects(block: &TextBlock, mut f: impl FnMut(char, Rect)) {
    let mut x = block.x;
    for ch in block.content.chars() {
        let w = char_advance(ch, block.size);
        f(ch, Rect::new(x, block.y, x + w, block.y + block.size));
        x += w;
    }
}

fn text_width(text: &str, size: f32) -> f32 {
    text.chars().map(|c| char_advance(c, size)).sum()
}

fn wrap_text(content: &str, max_width: f32, size: f32) -> Vec<String> {
    let mut lines = Vec::new();
    let mut current = String::new();
    let mut current_width = 0.0f32;
    let space_width = char_advance(' ', size);
    let push_long = |word: &str, current: &mut String, current_width: &mut f32, lines: &mut Vec<String>| {
        for ch in word.chars() {
            let cw = char_advance(ch, size);
            if !current.is_empty() && *current_width + cw > max_width {
                lines.push(std::mem::take(current));
                *current_width = 0.0;
            }
            current.push(ch);
            *current_width += cw;
        }
    };
    for word in content.split_whitespace() {
        let ww = text_width(word, size);
        if current.is_empty() {
            if ww <= max_width {
                current.push_str(word);
                current_width = ww;
            } else {
                push_long(word, &mut current, &mut current_width, &mut lines);
            }
        } else if current_width + space_width + ww <= max_width {
            current.push(' ');
            current.push_str(word);
            current_width += space_width + ww;
        } else {
            lines.push(std::mem::take(&mut current));
            current_width = 0.0;
            if ww <= max_width {
                current.push_str(word);
                current_width = ww;
            } else {
                push_long(word, &mut current, &mut current_width, &mut lines);
            }
        }
    }
    if !current.is_empty() {
        lines.push(current);
    }
    lines
}

fn build_outline(entries: Vec<(usize, OutlineItem)>) -> Vec<OutlineItem> {
    let mut roots = Vec::new();
    let mut stack: Vec<OutlineItem> = Vec::new();
    for (depth, item) in entries {
        while stack.len() > depth {
            let done = stack.pop().expect("stack length checked");
            match stack.last_mut() {
                Some(parent) => parent.children.push(done),
                None => roots.push(done),
            }
        }
        stack.push(item);
    }
    while let Some(done) = stack.pop() {
        match stack.last_mut() {
            Some(parent) => parent.children.push(done),
            None => roots.push(done),
        }
    }
    roots
}

fn flow_positions_from(pages: &[PageData], texts: &[TextBlock]) -> Vec<(usize, usize, f32)> {
    let mut first: BTreeMap<usize, (usize, f32)> = BTreeMap::new();
    for (pi, page) in pages.iter().enumerate() {
        for el in &page.elements {
            if let Element::Text(i) = *el
                && let Some(block) = texts.get(i)
            {
                first.entry(block.source_block).or_insert((pi, block.y));
            }
        }
    }
    first.into_iter().map(|(b, (p, y))| (b, p, y)).collect()
}

impl TestBackend {
    fn parse(source: DocSource, opts: &OpenOptions) -> Result<Self> {
        if let Some(cancel) = &opts.cancel
            && cancel.is_cancelled()
        {
            return Err(Error::cancelled());
        }
        let bytes = source.bytes();
        if !bytes.starts_with(MAGIC) {
            return Err(bad("missing test document header"));
        }
        let body = std::str::from_utf8(&bytes[MAGIC.len()..]).map_err(|_| bad("document is not valid UTF-8"))?;
        let mut info = DocInfo::default();
        let mut version = None;
        let mut pages: Vec<PageData> = Vec::new();
        let mut texts: Vec<TextBlock> = Vec::new();
        let mut outline_entries: Vec<(usize, OutlineItem)> = Vec::new();
        let mut notes = HashMap::new();
        let mut attachments = Vec::new();
        let mut reflowable = false;
        for (line_no, raw_line) in body.split('\n').enumerate() {
            if line_no >= MAX_LINES {
                return Err(bad("too many lines"));
            }
            let line = raw_line.strip_suffix('\r').unwrap_or(raw_line);
            if line.is_empty() {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                return Err(bad("malformed line"));
            };
            match key {
                "title" => info.title = Some(value.to_string()),
                "author" => info.author = Some(value.to_string()),
                "subject" => info.subject = Some(value.to_string()),
                "keywords" => info.keywords = Some(value.to_string()),
                "creator" => info.creator = Some(value.to_string()),
                "version" => {
                    version = Some(value.to_string());
                }
                "drm" => {
                    if value.trim() == "1" {
                        return Err(Error::drm_protected("this document is protected by digital rights management (DRM)"));
                    }
                }
                "invalid" => {
                    if value.trim() == "1" {
                        return Err(Error::invalid_document(FORMAT_ID, "marked invalid"));
                    }
                }
                "reflowable" => reflowable = value.trim() == "1",
                "page" => {
                    let parts: Vec<&str> = value.split(',').collect();
                    if parts.len() != 2 {
                        return Err(bad("invalid page size"));
                    }
                    let (w, h) = (parse_f32(parts[0])?, parse_f32(parts[1])?);
                    if !(1.0..=14400.0).contains(&w) || !(1.0..=14400.0).contains(&h) {
                        return Err(bad("invalid page size"));
                    }
                    if pages.len() >= MAX_PAGES {
                        return Err(bad("too many pages"));
                    }
                    pages.push(PageData { size: Size::new(w, h), elements: Vec::new(), links: Vec::new() });
                }
                "rect" => {
                    let parts: Vec<&str> = value.split(',').collect();
                    if parts.len() != 8 {
                        return Err(bad("invalid rect"));
                    }
                    let rect = parse_rect(&parts[..4])?;
                    let rgba = parse_rgba(&parts[4..])?;
                    current_page(&mut pages)?.elements.push(Element::Rect { rect, rgba });
                }
                "photo" => {
                    let parts: Vec<&str> = value.split(',').collect();
                    if parts.len() != 7 {
                        return Err(bad("invalid photo"));
                    }
                    let rect = parse_rect(&parts[..4])?;
                    let rgb = parse_rgb(&parts[4..])?;
                    current_page(&mut pages)?.elements.push(Element::Photo { rect, rgb });
                }
                "text" => {
                    let Some((header, content)) = value.split_once('|') else {
                        return Err(bad("invalid text line"));
                    };
                    let parts: Vec<&str> = header.split(',').collect();
                    if parts.len() != 6 {
                        return Err(bad("invalid text line"));
                    }
                    let x = parse_f32(parts[0])?;
                    let y = parse_f32(parts[1])?;
                    let size = parse_f32(parts[2])?;
                    if size <= 0.0 {
                        return Err(bad("invalid text size"));
                    }
                    let rgb = parse_rgb(&parts[3..])?;
                    let page = current_page(&mut pages)?;
                    if texts.len() >= MAX_TEXT_BLOCKS {
                        return Err(bad("too many text blocks"));
                    }
                    let block_index = texts.len();
                    texts.push(TextBlock { x, y, size, rgb, content: content.to_string(), source_block: block_index });
                    page.elements.push(Element::Text(block_index));
                }
                "outline" => {
                    let Some((header, title)) = value.split_once('|') else {
                        return Err(bad("invalid outline line"));
                    };
                    let parts: Vec<&str> = header.split(',').collect();
                    if parts.len() != 3 {
                        return Err(bad("invalid outline line"));
                    }
                    let depth = parse_usize(parts[0])?;
                    let page = parse_usize(parts[1])?;
                    let top = parse_opt_f32(parts[2])?;
                    outline_entries.push((
                        depth,
                        OutlineItem { title: title.to_string(), page: Some(page), top, ..Default::default() },
                    ));
                }
                "link" => {
                    let parts: Vec<&str> = value.split(',').collect();
                    if parts.len() != 6 {
                        return Err(bad("invalid link"));
                    }
                    let rect_parts = &parts[..4];
                    if rect_parts.len() != 4 {
                        return Err(bad("invalid link"));
                    }
                    let rect = [
                        parse_f32(rect_parts[0])?,
                        parse_f32(rect_parts[1])?,
                        parse_f32(rect_parts[2])?,
                        parse_f32(rect_parts[3])?,
                    ];
                    let page = parse_usize(parts[4])?;
                    let top = parse_opt_f32(parts[5])?;
                    current_page(&mut pages)?.links.push(PageLink {
                        rect,
                        target: LinkTarget::Page { page, top },
                        next: Vec::new(),
                        place: crate::DestPlace::default(),
                    });
                }
                "linkuri" => {
                    let Some((header, uri)) = value.split_once('|') else {
                        return Err(bad("invalid link"));
                    };
                    let parts: Vec<&str> = header.split(',').collect();
                    if parts.len() != 4 {
                        return Err(bad("invalid link"));
                    }
                    let rect = [parse_f32(parts[0])?, parse_f32(parts[1])?, parse_f32(parts[2])?, parse_f32(parts[3])?];
                    current_page(&mut pages)?.links.push(PageLink {
                        rect,
                        target: LinkTarget::Uri(uri.to_string()),
                        next: Vec::new(),
                        place: crate::DestPlace::default(),
                    });
                }
                "note" => {
                    let Some((header, text)) = value.split_once('|') else {
                        return Err(bad("invalid note"));
                    };
                    let parts: Vec<&str> = header.split(',').collect();
                    if parts.len() != 2 {
                        return Err(bad("invalid note"));
                    }
                    let page = parse_usize(parts[0])?;
                    let link_index = parse_usize(parts[1])?;
                    notes.insert(
                        (page, link_index),
                        NotePreview { title: None, text: text.to_string(), page: Some(page), top: None },
                    );
                }
                "attach" => {
                    let mut parts = value.splitn(3, '|');
                    let name = parts.next().ok_or_else(|| bad("invalid attachment"))?;
                    let mime = parts.next().ok_or_else(|| bad("invalid attachment"))?;
                    let payload = parts.next().ok_or_else(|| bad("invalid attachment"))?.as_bytes().to_vec();
                    let meta = AttachmentMeta {
                        name: name.to_string(),
                        description: None,
                        mime_type: (!mime.is_empty()).then(|| mime.to_string()),
                        size: payload.len() as u64,
                    };
                    attachments.push((meta, payload));
                }
                _ => return Err(bad(format!("unknown line: {key}"))),
            }
        }
        if pages.is_empty() {
            return Err(Error::invalid_document(FORMAT_ID, "document has no pages"));
        }
        let outline = build_outline(outline_entries);
        let flow_positions = if reflowable { flow_positions_from(&pages, &texts) } else { Vec::new() };
        let flow_source = if reflowable {
            texts
                .iter()
                .map(|t| FlowSourceBlock { block_id: t.source_block, rgb: t.rgb, content: t.content.clone() })
                .collect()
        } else {
            Vec::new()
        };
        Ok(Self {
            data: source.shared(),
            info,
            version,
            pages,
            texts,
            flow_source,
            outline,
            notes,
            attachments,
            reflowable,
            reflow_opts: ReflowOptions::default(),
            flow_positions,
        })
    }

    fn reflow_layout(&self, opts: &ReflowOptions) -> Self {
        let defaults = ReflowOptions::default();
        let page_w = if opts.page_width_pt.is_finite() && opts.page_width_pt >= 1.0 {
            opts.page_width_pt
        } else {
            defaults.page_width_pt
        };
        let page_h = if opts.page_height_pt.is_finite() && opts.page_height_pt >= 1.0 {
            opts.page_height_pt
        } else {
            defaults.page_height_pt
        };
        let font_size = if opts.font_size_pt.is_finite() && opts.font_size_pt > 0.0 {
            opts.font_size_pt
        } else {
            defaults.font_size_pt
        };
        let line_factor = if opts.line_height.is_finite() && opts.line_height > 0.0 {
            opts.line_height
        } else {
            defaults.line_height
        };
        let margin_h = if opts.margin_horizontal_pt.is_finite() && opts.margin_horizontal_pt >= 0.0 {
            opts.margin_horizontal_pt.min(page_w * 0.45)
        } else {
            defaults.margin_horizontal_pt.min(page_w * 0.45)
        };
        let margin_v = if opts.margin_vertical_pt.is_finite() && opts.margin_vertical_pt >= 0.0 {
            opts.margin_vertical_pt.min(page_h * 0.45)
        } else {
            defaults.margin_vertical_pt.min(page_h * 0.45)
        };
        let line_height = match font_size * line_factor {
            v if v.is_finite() && v > 0.0 => v,
            _ => defaults.font_size_pt * defaults.line_height,
        };
        let max_width = (page_w - 2.0 * margin_h).max(font_size);
        let page_size = Size::new(page_w, page_h);
        let mut pages = vec![PageData { size: page_size, elements: Vec::new(), links: Vec::new() }];
        let mut new_texts: Vec<TextBlock> = Vec::new();
        let mut positions: BTreeMap<usize, (usize, f32)> = BTreeMap::new();
        let mut page_idx = 0usize;
        let mut y = margin_v;
        'blocks: for block in &self.flow_source {
            let lines = wrap_text(&block.content, max_width, font_size);
            if lines.is_empty() {
                positions.entry(block.block_id).or_insert((page_idx, y));
                continue;
            }
            for line in lines {
                if y + font_size > page_h - margin_v + 1e-3 && y > margin_v {
                    if pages.len() >= MAX_PAGES {
                        break 'blocks;
                    }
                    pages.push(PageData { size: page_size, elements: Vec::new(), links: Vec::new() });
                    page_idx = pages.len() - 1;
                    y = margin_v;
                }
                let idx = new_texts.len();
                new_texts.push(TextBlock {
                    x: margin_h,
                    y,
                    size: font_size,
                    rgb: block.rgb,
                    content: line,
                    source_block: block.block_id,
                });
                if let Some(page) = pages.get_mut(page_idx) {
                    page.elements.push(Element::Text(idx));
                }
                positions.entry(block.block_id).or_insert((page_idx, y));
                y += line_height;
            }
        }
        let flow_positions = positions.into_iter().map(|(b, (p, t))| (b, p, t)).collect();
        for (i, old) in self.pages.iter().enumerate() {
            if let Some(new_page) = pages.get_mut(i) {
                new_page.links = old.links.clone();
            }
        }
        Self {
            data: self.data.clone(),
            info: self.info.clone(),
            version: self.version.clone(),
            pages,
            texts: new_texts,
            flow_source: self.flow_source.clone(),
            outline: self.outline.clone(),
            notes: self.notes.clone(),
            attachments: self.attachments.clone(),
            reflowable: true,
            reflow_opts: ReflowOptions {
                page_width_pt: page_w,
                page_height_pt: page_h,
                font: opts.font.clone(),
                font_size_pt: font_size,
                line_height: line_factor,
                margin_horizontal_pt: margin_h,
                margin_vertical_pt: margin_v,
                align: opts.align,
                hyphenate: opts.hyphenate,
                publisher_styles: opts.publisher_styles,
                pagination: opts.pagination,
                eager: opts.eager,
            },
            flow_positions,
        }
    }

    fn build_page_list(&self, page: usize, scale: f32, theme: PageTheme, max_bytes: usize) -> Option<PageList> {
        let page_data = self.pages.get(page)?;
        if !scale.is_finite() || scale <= 0.0 {
            return None;
        }
        let (pw, ph) = RenderRequest::full_pixels(page_data.size, scale);
        if !RenderRequest::fits(pw, ph) {
            return None;
        }
        let mut builder = PageListBuilder::new(pw as u16, ph as u16, scale, theme, max_bytes);
        builder.set_transform(Affine::scale(f64::from(scale)));
        for el in &page_data.elements {
            match el {
                Element::Rect { rect, rgba } => {
                    builder.set_paint_rgba(theme.paint(*rgba, false, false));
                    builder.fill_rect(&KurboRect::new(rect.x0 as f64, rect.y0 as f64, rect.x1 as f64, rect.y1 as f64));
                }
                Element::Photo { rect, rgb } => {
                    let mut rgba = photo_rgba(*rgb);
                    theme.adapt_rgba_image(&mut rgba, PHOTO_SIZE, PHOTO_SIZE, false, false);
                    builder.draw_rgba_image(
                        KurboRect::new(rect.x0 as f64, rect.y0 as f64, rect.x1 as f64, rect.y1 as f64),
                        PHOTO_SIZE as u16,
                        PHOTO_SIZE as u16,
                        &rgba,
                    );
                }
                Element::Text(i) => {
                    let Some(block) = self.texts.get(*i) else { continue };
                    let ink = theme.ink([block.rgb[0], block.rgb[1], block.rgb[2], 255], true);
                    builder.set_paint_rgba(ink);
                    glyph_rects(block, |ch, r| {
                        if !ch.is_whitespace() {
                            builder.fill_rect(&KurboRect::new(r.x0 as f64, r.y0 as f64, r.x1 as f64, r.y1 as f64));
                        }
                    });
                }
            }
        }
        builder.finish()
    }
}

fn photo_rgba(rgb: [u8; 3]) -> Vec<u8> {
    let mut out = vec![0u8; (PHOTO_SIZE * PHOTO_SIZE * 4) as usize];
    for y in 0..PHOTO_SIZE {
        for x in 0..PHOTO_SIZE {
            let t = (x + y) as i32;
            let delta = 30 - (t * 60 / (2 * (PHOTO_SIZE as i32 - 1)));
            let idx = ((y * PHOTO_SIZE + x) * 4) as usize;
            for (dst, &base) in out[idx..idx + 3].iter_mut().zip(&rgb) {
                *dst = (i32::from(base) + delta).clamp(0, 255) as u8;
            }
            out[idx + 3] = 255;
        }
    }
    out
}

impl Backend for TestBackend {
    fn name(&self) -> &'static str {
        "test-format"
    }

    fn format(&self) -> FormatId {
        FORMAT_ID
    }

    fn capabilities(&self) -> FormatCapabilities {
        let layout = if self.reflowable { FormatCapabilities::REFLOWABLE } else { FormatCapabilities::FIXED_PAGE };
        layout | BASE_CAPS
    }

    fn format_version(&self) -> Option<String> {
        self.version.clone()
    }

    fn reflow_options(&self) -> Option<&ReflowOptions> {
        self.reflowable.then_some(&self.reflow_opts)
    }

    fn reflow(&self, opts: &ReflowOptions, cancel: &CancelToken) -> Option<Result<Box<dyn Backend>>> {
        if !self.reflowable {
            return None;
        }
        if cancel.is_cancelled() {
            return Some(Err(Error::cancelled()));
        }
        Some(Ok(Box::new(self.reflow_layout(opts))))
    }

    fn anchor_at(&self, page: usize, top: Option<f32>) -> DocLocation {
        if !self.reflowable {
            return DocLocation::Page { page, top };
        }
        let mut best: Option<(usize, f32)> = None;
        for &(block, p, y) in &self.flow_positions {
            if p != page {
                continue;
            }
            let dist = match top {
                Some(t) => (y - t).abs(),
                None => y,
            };
            if best.is_none_or(|(b, bd)| dist < bd || (dist == bd && block < b)) {
                best = Some((block, dist));
            }
        }
        let block = best
            .map(|(b, _)| b)
            .or_else(|| self.flow_positions.first().map(|&(b, _, _)| b))
            .unwrap_or(0) as u32;
        DocLocation::Flow { spine: 0, block, char_offset: 0, anchor: None }
    }

    fn locate(&self, loc: &DocLocation) -> Option<(usize, Option<f32>)> {
        match loc {
            DocLocation::Page { page, top } => (*page < self.pages.len()).then_some((*page, *top)),
            DocLocation::Flow { block, .. } if self.reflowable => {
                let block = *block as usize;
                self.flow_positions.iter().find(|(b, _, _)| *b == block).map(|&(_, p, y)| (p, Some(y)))
            }
            _ => None,
        }
    }

    fn note_preview(&self, page: usize, link_index: usize) -> Option<NotePreview> {
        self.notes.get(&(page, link_index)).cloned()
    }

    fn seals(&self) -> &[SealInfo] {
        &[]
    }

    fn text_source(&self) -> TextSource {
        TextSource::Document
    }

    fn attachments_meta(&self) -> Vec<AttachmentMeta> {
        self.attachments.iter().map(|(m, _)| m.clone()).collect()
    }

    fn read_attachment(&self, index: usize, max_bytes: usize) -> Result<Vec<u8>> {
        let Some((_, payload)) = self.attachments.get(index) else {
            return Err(Error::new(ErrorKind::InvalidArgument, format!("attachment index {index} is out of range")));
        };
        if payload.len() > max_bytes {
            return Err(Error::new(
                ErrorKind::Limit,
                format!("attachment is {} bytes, over the {max_bytes} byte limit", payload.len()),
            ));
        }
        Ok(payload.clone())
    }

    fn page_count(&self) -> usize {
        self.pages.len()
    }

    fn page_size(&self, page: usize) -> Result<Size> {
        self.pages.get(page).map(|p| p.size).ok_or_else(|| Error::page(page, self.pages.len()))
    }

    fn info(&self) -> DocInfo {
        self.info.clone()
    }

    fn outline(&self) -> Vec<OutlineItem> {
        self.outline.clone()
    }

    fn links(&self, page: usize) -> Vec<PageLink> {
        self.pages.get(page).map(|p| p.links.clone()).unwrap_or_default()
    }

    fn content(&self, page: usize) -> Result<PageContent> {
        let page_data = self.pages.get(page).ok_or_else(|| Error::page(page, self.pages.len()))?;
        let mut content = PageContent::default();
        for el in &page_data.elements {
            match el {
                Element::Rect { .. } => content.paths += 1,
                Element::Photo { rect, .. } => content.images.push(Quad::from_rect(*rect)),
                Element::Text(i) => {
                    let Some(block) = self.texts.get(*i) else { continue };
                    glyph_rects(block, |ch, r| {
                        content.glyphs.push(RawGlyph {
                            text: ch.to_string(),
                            quad: Quad::from_rect(r),
                            size: block.size,
                            ..Default::default()
                        });
                    });
                }
            }
        }
        Ok(content)
    }

    fn rasterizer(&self) -> &dyn Rasterizer {
        self
    }

    fn bytes(&self) -> Option<&[u8]> {
        Some(self.data.as_ref().as_ref())
    }

    fn display_list(&self, page: usize, scale: f32, opts: crate::display::ListOptions) -> Option<PageList> {
        self.build_page_list(page, scale, opts.theme, LIST_MAX_BYTES)
    }
}

impl Rasterizer for TestBackend {
    fn render(&self, req: &RenderRequest, cancel: &CancelToken) -> Result<Bitmap> {
        if cancel.is_cancelled() {
            return Err(Error::cancelled());
        }
        let scale = req.scale_f64();
        if !scale.is_finite() || scale <= 0.0 {
            return Err(Error::new(ErrorKind::InvalidArgument, format!("scale {scale} must be finite and positive")));
        }
        let size = self.page_size(req.page)?;
        let list = self
            .build_page_list(req.page, scale as f32, req.theme, LIST_MAX_BYTES)
            .ok_or_else(|| Error::new(ErrorKind::Render, "could not record the test page"))?;
        crate::display::render_page_list(&list, req, size, cancel)
    }
}

/// Builds bytes in the test format.
#[derive(Clone, Debug, Default)]
pub struct TestDocBuilder {
    lines: Vec<String>,
}

impl TestDocBuilder {
    pub fn new() -> Self {
        Self { lines: Vec::new() }
    }

    fn push(mut self, line: String) -> Self {
        self.lines.push(line);
        self
    }

    pub fn title(self, value: impl Into<String>) -> Self {
        self.push(format!("title={}", value.into()))
    }
    pub fn author(self, value: impl Into<String>) -> Self {
        self.push(format!("author={}", value.into()))
    }
    pub fn subject(self, value: impl Into<String>) -> Self {
        self.push(format!("subject={}", value.into()))
    }
    pub fn keywords(self, value: impl Into<String>) -> Self {
        self.push(format!("keywords={}", value.into()))
    }
    pub fn creator(self, value: impl Into<String>) -> Self {
        self.push(format!("creator={}", value.into()))
    }
    pub fn version(self, value: impl Into<String>) -> Self {
        self.push(format!("version={}", value.into()))
    }
    pub fn drm(self) -> Self {
        self.push("drm=1".into())
    }
    pub fn invalid(self) -> Self {
        self.push("invalid=1".into())
    }
    pub fn reflowable(self) -> Self {
        self.push("reflowable=1".into())
    }
    pub fn page(self, w: f32, h: f32) -> Self {
        self.push(format!("page={w},{h}"))
    }
    #[allow(clippy::too_many_arguments)]
    pub fn rect(mut self, x: f32, y: f32, w: f32, h: f32, r: u8, g: u8, b: u8, a: u8) -> Self {
        self.lines.push(format!("rect={x},{y},{w},{h},{r},{g},{b},{a}"));
        self
    }
    #[allow(clippy::too_many_arguments)]
    pub fn photo(mut self, x: f32, y: f32, w: f32, h: f32, r: u8, g: u8, b: u8) -> Self {
        self.lines.push(format!("photo={x},{y},{w},{h},{r},{g},{b}"));
        self
    }
    #[allow(clippy::too_many_arguments)]
    pub fn text(mut self, x: f32, y: f32, size: f32, r: u8, g: u8, b: u8, content: impl Into<String>) -> Self {
        self.lines.push(format!("text={x},{y},{size},{r},{g},{b}|{}", content.into()));
        self
    }
    pub fn outline(self, depth: usize, page: usize, top: Option<f32>, title: impl Into<String>) -> Self {
        let top = top.map(|t| t.to_string()).unwrap_or_default();
        self.push(format!("outline={depth},{page},{top}|{}", title.into()))
    }
    pub fn link_page(self, x0: f32, y0: f32, x1: f32, y1: f32, page: usize, top: Option<f32>) -> Self {
        let top = top.map(|t| t.to_string()).unwrap_or_default();
        self.push(format!("link={x0},{y0},{x1},{y1},{page},{top}"))
    }
    pub fn link_uri(self, x0: f32, y0: f32, x1: f32, y1: f32, uri: impl Into<String>) -> Self {
        self.push(format!("linkuri={x0},{y0},{x1},{y1}|{}", uri.into()))
    }
    pub fn note(self, page: usize, link_index: usize, text: impl Into<String>) -> Self {
        self.push(format!("note={page},{link_index}|{}", text.into()))
    }
    pub fn attachment(self, name: impl Into<String>, mime: impl Into<String>, payload: impl AsRef<[u8]>) -> Self {
        let payload = String::from_utf8_lossy(payload.as_ref());
        self.push(format!("attach={}|{}|{payload}", name.into(), mime.into()))
    }

    pub fn build(self) -> Vec<u8> {
        let mut out = Vec::with_capacity(MAGIC.len() + self.lines.iter().map(|l| l.len() + 1).sum::<usize>());
        out.extend_from_slice(MAGIC);
        for line in self.lines {
            out.extend_from_slice(line.as_bytes());
            out.push(b'\n');
        }
        out
    }
}