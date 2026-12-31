//! XHTML chapter parsing into the compact chapter IR, plus style-free footnote previews.
//!
//! Chapters are sanitized and parsed once, with author styles driven by a bounded cascade.
//! Note previews operate directly on raw chapter bytes so they never load stylesheets or
//! run layout.

use std::sync::Arc;

use roxmltree::Node;
use rustc_hash::FxHashSet;

use crate::budget::{Budget, CancelFn, Limits};
use crate::container::{is_external_uri, is_safe_external_uri, percent_decode, resolve_href};
use crate::error::Result;
use crate::ir::{
    Block, BlockKind, ChapterIr, ComputedStyle, Dim, Display, FontFaceRule, Inline, InlineLink,
    InlineStyle, ListItem, MediaKind, MediaRef, Table, TableCell, TableRow, TextTransform,
    VerticalAlign, Viewport, WhiteSpace,
};
use crate::package::Package;
use crate::sanitize;
use crate::style::{StyleIndex, Stylesheet};
use crate::types::LinkTarget;

const XHTML_NS: &str = "http://www.w3.org/1999/xhtml";
const EPUB_NS: &str = "http://www.idpf.org/2007/ops";
const XLINK_NS: &str = "http://www.w3.org/1999/xlink";
const XML_NS: &str = "http://www.w3.org/XML/1998/namespace";
const XMLNS_NS: &str = "http://www.w3.org/2000/xmlns/";

/// Per-chapter parsing context supplied by the book loader.
pub struct ChapterParseCtx<'a> {
    pub chapter_path: &'a str,
    pub spine_index: u32,
    pub package: &'a Package,
    pub limits: &'a Limits,
    pub apply_author_styles: bool,
    pub is_fxl: bool,
    pub load_stylesheet: &'a mut dyn FnMut(&str) -> Option<Arc<Stylesheet>>,
    pub cancel: Option<CancelFn<'a>>,
}

/// Parse one chapter's XHTML bytes into a style-resolved [`ChapterIr`].
pub fn parse_chapter<'a>(bytes: &[u8], ctx: &mut ChapterParseCtx<'a>) -> Result<ChapterIr> {
    let xml = sanitize::sanitize_xhtml(bytes, ctx.limits, ctx.cancel)?;
    match sanitize::parse_xml(&xml, ctx.limits) {
        Ok(doc) => parse_document(&doc, bytes.len(), ctx),
        Err(_) => Ok(fallback_plain(bytes, ctx.chapter_path)),
    }
}

fn fallback_plain(bytes: &[u8], chapter_path: &str) -> ChapterIr {
    let plain = sanitize::strip_tags_plain_text(bytes);
    let body_style = ComputedStyle::default();
    let text_style = InlineStyle::from_computed(&body_style, false);
    let mut blocks = Vec::new();
    let mut next_id = 0u32;
    let mut push_paragraph = |text: &str, blocks: &mut Vec<Block>| {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        let id = next_id;
        next_id = next_id.saturating_add(1);
        blocks.push(Block {
            id,
            anchors: Vec::new(),
            style: ComputedStyle {
                display: Display::Block,
                ..ComputedStyle::default()
            },
            kind: BlockKind::Paragraph {
                inlines: vec![Inline::Text {
                    text: trimmed.to_string(),
                    style: text_style.clone(),
                    link: None,
                }],
            },
        });
    };
    let mut any_line = false;
    for line in plain.lines() {
        if !line.trim().is_empty() {
            any_line = true;
            push_paragraph(line, &mut blocks);
        }
    }
    if !any_line && !plain.trim().is_empty() {
        push_paragraph(&plain, &mut blocks);
    }
    ChapterIr {
        title: None,
        base_path: chapter_path.to_string(),
        body_style,
        viewport: None,
        blocks,
        font_faces: Vec::new(),
        is_single_image_page: false,
        approx_bytes: bytes.len(),
    }
}

struct HeadData {
    title: Option<String>,
    viewport_px: Option<(f32, f32)>,
    style_viewport: Option<(f32, f32)>,
    sheets: Vec<Arc<Stylesheet>>,
    font_faces: Vec<FontFaceRule>,
}

fn parse_document<'a>(
    doc: &roxmltree::Document<'_>,
    byte_len: usize,
    ctx: &mut ChapterParseCtx<'a>,
) -> Result<ChapterIr> {
    let chapter_path = ctx.chapter_path;
    let spine_index = ctx.spine_index;
    let package = ctx.package;
    let limits = ctx.limits;
    let apply_author = ctx.apply_author_styles;
    let is_fxl = ctx.is_fxl;
    let cancel = ctx.cancel;
    let root = doc.root_element();
    let mut budget = Budget::new(limits, cancel);
    budget.check_cancel()?;
    let head = parse_head(
        root,
        chapter_path,
        limits,
        apply_author,
        &mut *ctx.load_stylesheet,
        &mut budget,
    )?;
    let HeadData {
        title,
        viewport_px,
        style_viewport,
        sheets,
        font_faces,
    } = head;
    let sheet_refs: Vec<&Stylesheet> = sheets.iter().map(|s| &**s).collect();
    let index = StyleIndex::build(&sheet_refs, limits);
    let mut parser = Parser {
        package,
        limits,
        chapter_path,
        spine_index,
        apply_author,
        index,
        style_viewport,
        budget,
        next_block_id: 0,
        table_cells: 0,
    };

    let root_tag = local_tag(root);
    let root_style = parser.style_for(root, &root_tag, &ComputedStyle::default());
    let flags = FlowFlags::default();
    let mut blocks = Vec::new();
    let body_node = if root_tag == "html" {
        root.children()
            .find(|c| c.is_element() && local_tag(*c) == "body")
            .or_else(|| {
                root.descendants()
                    .skip(1)
                    .find(|c| c.is_element() && local_tag(*c) == "body")
            })
    } else if root_tag == "body" {
        Some(root)
    } else {
        None
    };
    let body_style = if let Some(body) = body_node {
        let mut style = parser.style_for(body, "body", &root_style);
        if is_fxl {
            style.margin = crate::ir::Edges::default();
            style.padding = crate::ir::Edges::default();
        }
        let body_anchors = node_anchors(body);
        blocks = parser.parse_flow_children(body, &style, &flags)?;
        if !body_anchors.is_empty() {
            parser.attach_anchors(&mut blocks, body_anchors, &style);
        }
        style
    } else if root_tag == "svg" {
        let mut style = root_style.clone();
        if is_fxl {
            style.margin = crate::ir::Edges::default();
            style.padding = crate::ir::Edges::default();
        }
        parser.parse_block_element(root, "svg", root_style, &flags, &mut blocks)?;
        style
    } else {
        let mut style = root_style.clone();
        if is_fxl {
            style.margin = crate::ir::Edges::default();
            style.padding = crate::ir::Edges::default();
        }
        if root_tag == "html" {
            blocks = parser.parse_flow_children(root, &style, &flags)?;
        } else {
            parser.parse_block_element(root, &root_tag, root_style, &flags, &mut blocks)?;
        }
        style
    };

    let (image_count, text_chars) = analyze_blocks(&blocks);
    let is_single_image_page = image_count == 1 && text_chars == 0;
    // Fixed-layout Viewport values are stored in points (CSS px * 0.75), matching
    // style resolution of px and vw/vh lengths.
    let viewport = viewport_px.map(|(width, height)| Viewport {
        width: (width * 0.75).clamp(32.0, 4096.0),
        height: (height * 0.75).clamp(32.0, 4096.0),
    });
    Ok(ChapterIr {
        title,
        base_path: chapter_path.to_string(),
        body_style,
        viewport,
        blocks,
        font_faces,
        is_single_image_page,
        approx_bytes: byte_len,
    })
}

fn parse_head<'a>(
    root: Node<'_, '_>,
    chapter_path: &str,
    limits: &'a Limits,
    apply_author: bool,
    load_stylesheet: &mut dyn FnMut(&str) -> Option<Arc<Stylesheet>>,
    budget: &mut Budget<'a>,
) -> Result<HeadData> {
    let mut data = HeadData {
        title: None,
        viewport_px: None,
        style_viewport: None,
        sheets: Vec::new(),
        font_faces: Vec::new(),
    };
    let head = if local_tag(root) == "head" {
        Some(root)
    } else {
        root.children()
            .find(|c| c.is_element() && local_tag(*c) == "head")
    };
    let Some(head) = head else {
        return Ok(data);
    };
    let mut visited: FxHashSet<String> = FxHashSet::default();
    let mut max_order = 0u32;
    for child in head.children() {
        budget.tick_op()?;
        if !child.is_element() {
            continue;
        }
        let tag = local_tag(child);
        match tag.as_str() {
            "title" => {
                if data.title.is_none() {
                    let text = trim_collapse(&node_text_content(child));
                    if !text.is_empty() {
                        data.title = Some(text);
                    }
                }
            }
            "meta" => {
                if data.viewport_px.is_none()
                    && attr_ci(child, "name")
                        .is_some_and(|n| n.trim().eq_ignore_ascii_case("viewport"))
                    && let Some(content) = attr_ci(child, "content")
                    && let Some((w, h)) = parse_viewport_content(content)
                {
                    let w = w.clamp(32.0, 4096.0);
                    let h = h.clamp(32.0, 4096.0);
                    data.viewport_px = Some((w, h));
                    data.style_viewport = Some((
                        (w * 0.75).clamp(32.0, 4096.0),
                        (h * 0.75).clamp(32.0, 4096.0),
                    ));
                }
            }
            "link" => {
                let rel = attr_ci(child, "rel").unwrap_or("");
                let is_stylesheet = rel
                    .split_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("stylesheet"));
                let is_alternate = rel
                    .split_whitespace()
                    .any(|t| t.eq_ignore_ascii_case("alternate"));
                if !is_stylesheet || is_alternate || is_print_media(child) {
                    continue;
                }
                if let Some(mt) = attr_ci(child, "type") {
                    let mt = mt.trim();
                    if !mt.is_empty() && !mt.eq_ignore_ascii_case("text/css") {
                        continue;
                    }
                }
                let Some(href) = attr_ci(child, "href") else {
                    continue;
                };
                let Some((path, _frag)) = resolve_href(chapter_path, href) else {
                    continue;
                };
                load_sheet_recursive(
                    &path,
                    0,
                    limits,
                    apply_author,
                    load_stylesheet,
                    &mut visited,
                    &mut data.sheets,
                    &mut data.font_faces,
                    &mut max_order,
                );
            }
            "style" => {
                if is_print_media(child) {
                    continue;
                }
                let css = node_text_content(child);
                if css.trim().is_empty() {
                    continue;
                }
                let mut order_base = max_order;
                let sheet = Stylesheet::parse(&css, chapter_path, limits, &mut order_base);
                max_order = max_order.max(order_base);
                let sheet = Arc::new(sheet);
                for import in &sheet.imports {
                    load_sheet_recursive(
                        import,
                        1,
                        limits,
                        apply_author,
                        load_stylesheet,
                        &mut visited,
                        &mut data.sheets,
                        &mut data.font_faces,
                        &mut max_order,
                    );
                }
                if apply_author && data.font_faces.len() < limits.max_style_rules {
                    for face in &sheet.font_faces {
                        if data.font_faces.len() >= limits.max_style_rules {
                            break;
                        }
                        data.font_faces.push(face.clone());
                    }
                }
                if data.sheets.len() < limits.max_style_rules {
                    data.sheets.push(sheet);
                }
            }
            _ => {}
        }
    }
    Ok(data)
}

#[allow(clippy::too_many_arguments)]
fn load_sheet_recursive(
    path: &str,
    depth: usize,
    limits: &Limits,
    apply_author: bool,
    load_stylesheet: &mut dyn FnMut(&str) -> Option<Arc<Stylesheet>>,
    visited: &mut FxHashSet<String>,
    sheets: &mut Vec<Arc<Stylesheet>>,
    font_faces: &mut Vec<FontFaceRule>,
    max_order: &mut u32,
) {
    if sheets.len() >= limits.max_style_rules {
        return;
    }
    if !visited.insert(path.to_string()) {
        return;
    }
    let Some(sheet) = load_stylesheet(path) else {
        return;
    };
    if depth < 2 {
        for import in &sheet.imports {
            load_sheet_recursive(
                import,
                depth + 1,
                limits,
                apply_author,
                load_stylesheet,
                visited,
                sheets,
                font_faces,
                max_order,
            );
        }
    }
    for rule in &sheet.rules {
        let next = rule.order.saturating_add(1);
        if next > *max_order {
            *max_order = next;
        }
    }
    if apply_author && font_faces.len() < limits.max_style_rules {
        for face in &sheet.font_faces {
            if font_faces.len() >= limits.max_style_rules {
                break;
            }
            font_faces.push(face.clone());
        }
    }
    if sheets.len() < limits.max_style_rules {
        sheets.push(sheet);
    }
}

fn is_print_media(node: Node<'_, '_>) -> bool {
    let Some(media) = attr_ci(node, "media") else {
        return false;
    };
    media
        .split(',')
        .any(|part| part.trim().eq_ignore_ascii_case("print"))
}

fn parse_viewport_content(content: &str) -> Option<(f32, f32)> {
    let w = find_viewport_dim(content, "width")?;
    let h = find_viewport_dim(content, "height")?;
    Some((w, h))
}

fn find_viewport_dim(content: &str, key: &str) -> Option<f32> {
    let lower = content.to_ascii_lowercase();
    let bytes = lower.as_bytes();
    for (idx, _) in lower.match_indices(key) {
        if idx > 0 {
            let prev = bytes.get(idx - 1).copied().unwrap_or(b' ');
            if prev.is_ascii_alphanumeric() || prev == b'-' || prev == b'_' {
                continue;
            }
        }
        let mut i = idx.saturating_add(key.len());
        while bytes.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
            i += 1;
        }
        if bytes.get(i) != Some(&b'=') {
            continue;
        }
        i += 1;
        while bytes.get(i).is_some_and(|b| b.is_ascii_whitespace()) {
            i += 1;
        }
        let start = i;
        while bytes
            .get(i)
            .is_some_and(|b| b.is_ascii_digit() || *b == b'.')
        {
            i += 1;
        }
        if i == start {
            continue;
        }
        let Some(raw) = lower.get(start..i) else {
            continue;
        };
        if let Ok(n) = raw.parse::<f32>()
            && n.is_finite()
        {
            return Some(n);
        }
    }
    None
}

#[derive(Clone, Default)]
struct FlowFlags {
    link: Option<InlineLink>,
    in_nav: bool,
    in_sup_sub: bool,
    list_depth: usize,
    table_depth: usize,
}

struct InlineSink {
    items: Vec<Inline>,
}

impl InlineSink {
    fn new() -> Self {
        Self { items: Vec::new() }
    }
}

struct Parser<'a> {
    package: &'a Package,
    limits: &'a Limits,
    chapter_path: &'a str,
    spine_index: u32,
    apply_author: bool,
    index: StyleIndex,
    style_viewport: Option<(f32, f32)>,
    budget: Budget<'a>,
    next_block_id: u32,
    table_cells: usize,
}

impl<'a> Parser<'a> {
    fn next_id(&mut self) -> u32 {
        let id = self.next_block_id;
        self.next_block_id = self.next_block_id.saturating_add(1);
        id
    }

    fn style_for(&self, node: Node<'_, '_>, tag: &str, parent: &ComputedStyle) -> ComputedStyle {
        let inline = attr_ci(node, "style");
        let mut style = self.index.compute(
            node,
            tag,
            parent,
            inline,
            self.chapter_path,
            self.style_viewport,
            self.apply_author,
        );
        if style.vertical_align == VerticalAlign::Baseline
            && matches!(
                parent.vertical_align,
                VerticalAlign::Super | VerticalAlign::Sub
            )
        {
            style.vertical_align = parent.vertical_align;
        }
        style
    }

    fn push_text(
        &self,
        sink: &mut InlineSink,
        raw: &str,
        style: &ComputedStyle,
        link: Option<&InlineLink>,
    ) {
        if raw.is_empty() {
            return;
        }
        let mut text = apply_text_transform(raw, style.text_transform);
        if matches!(
            style.white_space,
            WhiteSpace::Pre | WhiteSpace::PreWrap | WhiteSpace::PreLine
        ) && text.contains('\t')
        {
            text = text.replace('\t', "    ");
        }
        sink.items.push(Inline::Text {
            text,
            style: InlineStyle::from_computed(style, link.is_some()),
            link: link.cloned(),
        });
    }

    fn parse_flow_children(
        &mut self,
        parent: Node<'_, '_>,
        parent_style: &ComputedStyle,
        flags: &FlowFlags,
    ) -> Result<Vec<Block>> {
        self.parse_flow_inner(parent, parent_style, flags, None)
    }

    fn parse_flow_inner(
        &mut self,
        parent: Node<'_, '_>,
        parent_style: &ComputedStyle,
        flags: &FlowFlags,
        mut caption: Option<&mut Vec<Block>>,
    ) -> Result<Vec<Block>> {
        let mut blocks = Vec::new();
        let mut sink = InlineSink::new();
        for child in parent.children() {
            self.budget.tick_op()?;
            if child.is_text() {
                if let Some(text) = child.text() {
                    self.push_text(&mut sink, text, parent_style, flags.link.as_ref());
                }
                continue;
            }
            if !child.is_element() {
                continue;
            }
            let tag = local_tag(child);
            if is_skipped_tag(&tag) {
                continue;
            }
            let child_style = self.style_for(child, &tag, parent_style);
            if child_style.display == Display::None {
                continue;
            }
            if tag == "figcaption" && caption.is_some() {
                self.flush_inline(&mut sink, parent_style, &mut blocks);
                let cap_anchors = node_anchors(child);
                let mut cap_blocks = self.parse_flow_children(child, &child_style, flags)?;
                if !cap_blocks.is_empty() {
                    let id = self.next_id();
                    let wrapper = Block {
                        id,
                        anchors: cap_anchors,
                        style: child_style,
                        kind: BlockKind::Container { blocks: cap_blocks },
                    };
                    if let Some(cap) = caption.as_mut() {
                        (*cap).push(wrapper);
                    }
                } else {
                    self.attach_anchors(&mut cap_blocks, cap_anchors, &child_style);
                    if let Some(cap) = caption.as_mut() {
                        (*cap).extend(cap_blocks);
                    }
                }
                continue;
            }
            if is_flow_block(&tag, &child_style) {
                self.flush_inline(&mut sink, parent_style, &mut blocks);
                self.parse_block_element(child, &tag, child_style, flags, &mut blocks)?;
            } else {
                self.collect_inline_element(child, &tag, &child_style, flags, &mut sink)?;
            }
        }
        self.flush_inline(&mut sink, parent_style, &mut blocks);
        Ok(blocks)
    }

    fn flush_inline(
        &mut self,
        sink: &mut InlineSink,
        parent_style: &ComputedStyle,
        blocks: &mut Vec<Block>,
    ) {
        let items = finalize_inlines(std::mem::take(&mut sink.items));
        if items.is_empty() {
            return;
        }
        let style = ComputedStyle::inherit_from(parent_style);
        let id = self.next_id();
        blocks.push(Block {
            id,
            anchors: Vec::new(),
            style,
            kind: BlockKind::Paragraph { inlines: items },
        });
    }

    fn attach_anchors(
        &mut self,
        blocks: &mut Vec<Block>,
        anchors: Vec<String>,
        style: &ComputedStyle,
    ) {
        if anchors.is_empty() {
            return;
        }
        if let Some(first) = blocks.first_mut() {
            let mut combined = anchors;
            combined.append(&mut first.anchors);
            first.anchors = combined;
            return;
        }
        let id = self.next_id();
        let block_style = ComputedStyle::inherit_from(style);
        blocks.push(Block {
            id,
            anchors,
            style: block_style,
            kind: BlockKind::Paragraph {
                inlines: Vec::new(),
            },
        });
    }

    fn collect_inline_children(
        &mut self,
        node: Node<'_, '_>,
        style: &ComputedStyle,
        flags: &FlowFlags,
        sink: &mut InlineSink,
    ) -> Result<()> {
        for child in node.children() {
            self.budget.tick_op()?;
            if child.is_text() {
                if let Some(text) = child.text() {
                    self.push_text(sink, text, style, flags.link.as_ref());
                }
            } else if child.is_element() {
                let tag = local_tag(child);
                if is_skipped_tag(&tag) {
                    continue;
                }
                let child_style = self.style_for(child, &tag, style);
                if child_style.display == Display::None {
                    continue;
                }
                self.collect_inline_element(child, &tag, &child_style, flags, sink)?;
            }
        }
        Ok(())
    }

    fn collect_inline_element(
        &mut self,
        node: Node<'_, '_>,
        tag: &str,
        style: &ComputedStyle,
        flags: &FlowFlags,
        sink: &mut InlineSink,
    ) -> Result<()> {
        for anchor in node_anchors(node) {
            sink.items.push(Inline::Anchor(anchor));
        }
        match tag {
            "br" => {
                sink.items.push(Inline::Break);
                Ok(())
            }
            "wbr" => Ok(()),
            "img" => {
                if let Some(media) =
                    self.media_ref_for_node(node, "img", style, flags.link.as_ref())
                {
                    sink.items.push(Inline::Image(media));
                }
                Ok(())
            }
            "svg" => {
                if let Some(media) = self.svg_media(node, style, flags.link.as_ref()) {
                    sink.items.push(Inline::Image(media));
                }
                Ok(())
            }
            "picture" => {
                if let Some(media) = self.picture_media(node, style, flags) {
                    sink.items.push(Inline::Image(media));
                }
                Ok(())
            }
            "math" => {
                if let Some(media) = self.math_altimg_media(node, style, flags.link.as_ref()) {
                    sink.items.push(Inline::Image(media));
                    return Ok(());
                }
                if let Some(alttext) = attr_ci(node, "alttext")
                    && !alttext.trim().is_empty()
                {
                    self.push_text(sink, alttext, style, flags.link.as_ref());
                    return Ok(());
                }
                self.collect_math_element(node, "math", style, flags, sink)
            }
            "ruby" => self.collect_ruby(node, style, flags, sink),
            "a" => {
                let link = self.link_for(node, style, flags);
                let mut child_flags = (*flags).clone();
                child_flags.link = link;
                self.collect_inline_children(node, style, &child_flags, sink)
            }
            "sup" | "sub" => {
                let mut child_flags = (*flags).clone();
                child_flags.in_sup_sub = true;
                self.collect_inline_children(node, style, &child_flags, sink)
            }
            _ => self.collect_inline_children(node, style, flags, sink),
        }
    }

    fn link_for(
        &self,
        node: Node<'_, '_>,
        style: &ComputedStyle,
        flags: &FlowFlags,
    ) -> Option<InlineLink> {
        let href = attr_ci(node, "href")?;
        let href = href.trim();
        if href.is_empty() {
            return None;
        }
        let target = if let Some((path, fragment)) = resolve_href(self.chapter_path, href) {
            if let Some(spine) = self.package.spine_index_for_path(&path) {
                LinkTarget::Internal {
                    spine,
                    anchor: fragment,
                }
            } else if path == self.chapter_path {
                LinkTarget::Internal {
                    spine: self.spine_index,
                    anchor: fragment,
                }
            } else {
                return None;
            }
        } else if is_external_uri(href) {
            if !is_safe_external_uri(href) {
                return None;
            }
            LinkTarget::External(href.to_string())
        } else {
            return None;
        };
        let is_noteref = self.is_noteref(node, style, &target, flags);
        Some(InlineLink { target, is_noteref })
    }

    fn is_noteref(
        &self,
        node: Node<'_, '_>,
        style: &ComputedStyle,
        target: &LinkTarget,
        flags: &FlowFlags,
    ) -> bool {
        if flags.in_nav {
            return false;
        }
        let role = attr_ci(node, "role");
        if role.is_some_and(|r| {
            r.split_whitespace().any(|t| {
                t.eq_ignore_ascii_case("doc-link") || t.eq_ignore_ascii_case("doc-backlink")
            })
        }) {
            return false;
        }
        let epub_type = attr_ci(node, "epub:type").or_else(|| attr_ci(node, "ops:type"));
        if epub_type.is_some_and(|v| {
            v.split_whitespace()
                .any(|t| t.eq_ignore_ascii_case("backlink"))
        }) {
            return false;
        }
        let LinkTarget::Internal {
            spine,
            anchor: Some(anchor),
        } = target
        else {
            return false;
        };
        if self.package.toc_targets.contains(&(*spine, anchor.clone())) {
            return false;
        }
        if has_token(epub_type, "noteref") || has_token(role, "doc-noteref") {
            return true;
        }
        let in_sup = flags.in_sup_sub
            || matches!(
                style.vertical_align,
                VerticalAlign::Super | VerticalAlign::Sub
            )
            || sole_child_is_sup_sub(node);
        if !in_sup {
            return false;
        }
        let marker = trim_collapse(&node_text_content(node));
        is_note_marker(&marker)
    }

    fn parse_block_element(
        &mut self,
        node: Node<'_, '_>,
        tag: &str,
        style: ComputedStyle,
        flags: &FlowFlags,
        out: &mut Vec<Block>,
    ) -> Result<()> {
        let anchors = node_anchors(node);
        match tag {
            "h1" | "h2" | "h3" | "h4" | "h5" | "h6" => {
                let mut sink = InlineSink::new();
                self.collect_inline_children(node, &style, flags, &mut sink)?;
                let inlines = finalize_inlines(std::mem::take(&mut sink.items));
                if inlines.is_empty() && anchors.is_empty() {
                    return Ok(());
                }
                let level = tag
                    .as_bytes()
                    .get(1)
                    .copied()
                    .unwrap_or(b'1')
                    .saturating_sub(b'0')
                    .clamp(1, 6);
                let id = self.next_id();
                out.push(Block {
                    id,
                    anchors,
                    style,
                    kind: BlockKind::Heading { level, inlines },
                });
            }
            "p" | "dt" | "dd" | "figcaption" => {
                self.parse_paragraph_like(node, style, flags, anchors, out)?;
            }
            "pre" => {
                let mut sink = InlineSink::new();
                self.collect_inline_children(node, &style, flags, &mut sink)?;
                let inlines = finalize_inlines(std::mem::take(&mut sink.items));
                if inlines.is_empty() && anchors.is_empty() {
                    return Ok(());
                }
                let id = self.next_id();
                out.push(Block {
                    id,
                    anchors,
                    style,
                    kind: BlockKind::CodeBlock { inlines },
                });
            }
            "blockquote" => {
                let id = self.next_id();
                let blocks = self.parse_flow_children(node, &style, flags)?;
                out.push(Block {
                    id,
                    anchors,
                    style,
                    kind: BlockKind::Blockquote { blocks },
                });
            }
            "ul" | "ol" => {
                self.parse_list(node, tag, style, flags, anchors, out)?;
            }
            "hr" => {
                let id = self.next_id();
                out.push(Block {
                    id,
                    anchors,
                    style,
                    kind: BlockKind::Rule,
                });
            }
            "figure" => {
                let id = self.next_id();
                let mut caption = Vec::new();
                let blocks = self.parse_flow_inner(node, &style, flags, Some(&mut caption))?;
                out.push(Block {
                    id,
                    anchors,
                    style,
                    kind: BlockKind::Figure { blocks, caption },
                });
            }
            "table" => {
                let block = self.parse_table(node, style, flags, anchors)?;
                out.push(block);
            }
            "img" => {
                if let Some(media) =
                    self.media_ref_for_node(node, "img", &style, flags.link.as_ref())
                {
                    let id = self.next_id();
                    out.push(Block {
                        id,
                        anchors,
                        style,
                        kind: BlockKind::Image(media),
                    });
                }
            }
            "picture" => {
                if let Some(media) = self.picture_media(node, &style, flags) {
                    let id = self.next_id();
                    out.push(Block {
                        id,
                        anchors,
                        style,
                        kind: BlockKind::Image(media),
                    });
                }
            }
            "svg" => {
                if let Some(media) = self.svg_media(node, &style, flags.link.as_ref()) {
                    let id = self.next_id();
                    out.push(Block {
                        id,
                        anchors,
                        style,
                        kind: BlockKind::Image(media),
                    });
                }
            }
            "math" => {
                if let Some(media) = self.math_altimg_media(node, &style, flags.link.as_ref()) {
                    let id = self.next_id();
                    out.push(Block {
                        id,
                        anchors,
                        style,
                        kind: BlockKind::Image(media),
                    });
                    return Ok(());
                }
                let mut sink = InlineSink::new();
                if let Some(alttext) = attr_ci(node, "alttext") {
                    if !alttext.trim().is_empty() {
                        self.push_text(&mut sink, alttext, &style, flags.link.as_ref());
                    } else {
                        self.collect_math_element(node, "math", &style, flags, &mut sink)?;
                    }
                } else {
                    self.collect_math_element(node, "math", &style, flags, &mut sink)?;
                }
                let inlines = finalize_inlines(std::mem::take(&mut sink.items));
                if inlines.is_empty() && anchors.is_empty() {
                    return Ok(());
                }
                let id = self.next_id();
                out.push(Block {
                    id,
                    anchors,
                    style,
                    kind: BlockKind::Paragraph { inlines },
                });
            }
            _ => {
                let id = self.next_id();
                let mut child_flags = (*flags).clone();
                if tag == "nav" {
                    child_flags.in_nav = true;
                }
                let blocks = self.parse_flow_children(node, &style, &child_flags)?;
                // Retain the container even when it has no children: an empty box can
                // still paint a background image, background color, border, or explicit size.
                out.push(Block {
                    id,
                    anchors,
                    style,
                    kind: BlockKind::Container { blocks },
                });
            }
        }
        Ok(())
    }

    fn parse_paragraph_like(
        &mut self,
        node: Node<'_, '_>,
        style: ComputedStyle,
        flags: &FlowFlags,
        anchors: Vec<String>,
        out: &mut Vec<Block>,
    ) -> Result<()> {
        let mut has_block = false;
        for child in node.children() {
            if !child.is_element() {
                continue;
            }
            let tag = local_tag(child);
            if is_skipped_tag(&tag) {
                continue;
            }
            let child_style = self.style_for(child, &tag, &style);
            if child_style.display == Display::None {
                continue;
            }
            if is_block_child(&tag, &child_style) {
                has_block = true;
                break;
            }
        }
        if !has_block {
            let mut sink = InlineSink::new();
            self.collect_inline_children(node, &style, flags, &mut sink)?;
            let inlines = finalize_inlines(std::mem::take(&mut sink.items));
            if inlines.is_empty() && anchors.is_empty() {
                return Ok(());
            }
            let id = self.next_id();
            out.push(Block {
                id,
                anchors,
                style,
                kind: BlockKind::Paragraph { inlines },
            });
        } else {
            let mut blocks = self.parse_flow_children(node, &style, flags)?;
            self.attach_anchors(&mut blocks, anchors, &style);
            out.extend(blocks);
        }
        Ok(())
    }

    fn parse_list(
        &mut self,
        node: Node<'_, '_>,
        tag: &str,
        style: ComputedStyle,
        flags: &FlowFlags,
        anchors: Vec<String>,
        out: &mut Vec<Block>,
    ) -> Result<()> {
        let id = self.next_id();
        if flags.list_depth >= self.limits.max_list_depth {
            let mut child_flags = (*flags).clone();
            child_flags.list_depth = flags.list_depth.saturating_add(1);
            let blocks = self.parse_flow_children(node, &style, &child_flags)?;
            out.push(Block {
                id,
                anchors,
                style,
                kind: BlockKind::Container { blocks },
            });
            return Ok(());
        }
        let ordered = tag == "ol";
        let start = if ordered {
            parse_i32_attr(node, "start")
                .unwrap_or(1)
                .clamp(-1_000_000, 1_000_000)
        } else {
            1
        };
        let mut child_flags = (*flags).clone();
        child_flags.list_depth = flags.list_depth.saturating_add(1);
        let mut items = Vec::new();
        for child in node.children() {
            self.budget.tick_op()?;
            if !child.is_element() {
                continue;
            }
            let child_tag = local_tag(child);
            if child_tag != "li" || is_skipped_tag(&child_tag) {
                continue;
            }
            let li_style = self.style_for(child, "li", &style);
            if li_style.display == Display::None {
                continue;
            }
            let li_anchors = node_anchors(child);
            let value = parse_i32_attr(child, "value").map(|v| v.clamp(-1_000_000, 1_000_000));
            let blocks = self.parse_flow_children(child, &li_style, &child_flags)?;
            items.push(ListItem {
                anchors: li_anchors,
                value,
                style: li_style,
                blocks,
            });
        }
        out.push(Block {
            id,
            anchors,
            style,
            kind: BlockKind::List {
                ordered,
                start,
                items,
            },
        });
        Ok(())
    }

    fn parse_table(
        &mut self,
        node: Node<'_, '_>,
        style: ComputedStyle,
        flags: &FlowFlags,
        anchors: Vec<String>,
    ) -> Result<Block> {
        let id = self.next_id();
        if flags.table_depth >= self.limits.max_table_depth {
            let blocks = self.parse_flow_children(node, &style, flags)?;
            return Ok(Block {
                id,
                anchors,
                style,
                kind: BlockKind::Container { blocks },
            });
        }
        let mut child_flags = (*flags).clone();
        child_flags.table_depth = flags.table_depth.saturating_add(1);
        let mut caption = Vec::new();
        let mut col_widths = Vec::new();
        let mut header_rows = Vec::new();
        let mut body_rows = Vec::new();
        let mut footer_rows = Vec::new();
        for child in node.children() {
            self.budget.tick_op()?;
            if !child.is_element() {
                continue;
            }
            let tag = local_tag(child);
            if is_skipped_tag(&tag) {
                continue;
            }
            match tag.as_str() {
                "caption" => {
                    if caption.is_empty() {
                        let cap_style = self.style_for(child, "caption", &style);
                        if cap_style.display != Display::None {
                            let mut sink = InlineSink::new();
                            self.collect_inline_children(child, &cap_style, flags, &mut sink)?;
                            caption = finalize_inlines(std::mem::take(&mut sink.items));
                        }
                    }
                }
                "colgroup" => {
                    let group_style = self.style_for(child, "colgroup", &style);
                    if group_style.display != Display::None {
                        self.collect_table_cols(child, &group_style, &mut col_widths);
                    }
                }
                "col" => {
                    let col_style = self.style_for(child, "col", &style);
                    if col_style.display != Display::None {
                        self.push_col_width(child, &col_style, 1, &mut col_widths);
                    }
                }
                "thead" | "tbody" | "tfoot" => {
                    let group_style = self.style_for(child, &tag, &style);
                    if group_style.display == Display::None {
                        continue;
                    }
                    let target = match tag.as_str() {
                        "thead" => &mut header_rows,
                        "tfoot" => &mut footer_rows,
                        _ => &mut body_rows,
                    };
                    self.parse_table_group(child, &group_style, &child_flags, target)?;
                }
                "tr" => {
                    if let Some(row) = self.parse_table_row(child, &style, &child_flags)? {
                        body_rows.push(row);
                    }
                }
                _ => {}
            }
        }
        Ok(Block {
            id,
            anchors,
            style,
            kind: BlockKind::Table(Box::new(Table {
                caption,
                col_widths,
                header_rows,
                body_rows,
                footer_rows,
            })),
        })
    }

    fn collect_table_cols(
        &mut self,
        group: Node<'_, '_>,
        group_style: &ComputedStyle,
        out: &mut Vec<Option<Dim>>,
    ) {
        let mut found = false;
        for child in group.children() {
            if !child.is_element() {
                continue;
            }
            let tag = local_tag(child);
            if tag != "col" {
                continue;
            }
            let col_style = self.style_for(child, "col", group_style);
            if col_style.display == Display::None {
                continue;
            }
            found = true;
            self.push_col_width(child, &col_style, 1, out);
        }
        if !found {
            self.push_col_width(group, group_style, 1, out);
        }
    }

    fn push_col_width(
        &self,
        node: Node<'_, '_>,
        style: &ComputedStyle,
        default_span: usize,
        out: &mut Vec<Option<Dim>>,
    ) {
        let span = parse_usize_attr(node, "span")
            .unwrap_or(default_span)
            .clamp(1, 64);
        let width = style
            .width
            .or_else(|| attr_ci(node, "width").and_then(parse_dim_attr));
        if width.is_none() && out.is_empty() {
            return;
        }
        let remaining = 512usize.saturating_sub(out.len());
        for _ in 0..span.min(remaining) {
            out.push(width);
        }
    }

    fn parse_table_group(
        &mut self,
        group: Node<'_, '_>,
        group_style: &ComputedStyle,
        flags: &FlowFlags,
        out_rows: &mut Vec<TableRow>,
    ) -> Result<()> {
        for child in group.children() {
            self.budget.tick_op()?;
            if !child.is_element() {
                continue;
            }
            let tag = local_tag(child);
            if tag != "tr" {
                continue;
            }
            if let Some(row) = self.parse_table_row(child, group_style, flags)? {
                out_rows.push(row);
            }
        }
        Ok(())
    }

    fn parse_table_row(
        &mut self,
        node: Node<'_, '_>,
        parent_style: &ComputedStyle,
        flags: &FlowFlags,
    ) -> Result<Option<TableRow>> {
        let row_style = self.style_for(node, "tr", parent_style);
        if row_style.display == Display::None {
            return Ok(None);
        }
        let row_anchors = node_anchors(node);
        let mut cells = Vec::new();
        for child in node.children() {
            self.budget.tick_op()?;
            if !child.is_element() {
                continue;
            }
            let tag = local_tag(child);
            if tag != "td" && tag != "th" {
                continue;
            }
            if is_skipped_tag(&tag) {
                continue;
            }
            let cell_style = self.style_for(child, &tag, &row_style);
            if cell_style.display == Display::None {
                continue;
            }
            if self.table_cells >= self.limits.max_table_cells {
                break;
            }
            self.table_cells = self.table_cells.saturating_add(1);
            let cell_anchors = node_anchors(child);
            let colspan = parse_usize_attr(child, "colspan").unwrap_or(1).clamp(1, 64);
            let rowspan = parse_usize_attr(child, "rowspan")
                .map(|v| if v == 0 { 0 } else { v.clamp(1, 256) })
                .unwrap_or(1);
            let blocks = self.parse_flow_children(child, &cell_style, flags)?;
            cells.push(TableCell {
                anchors: cell_anchors,
                is_header: tag == "th",
                colspan,
                rowspan,
                style: cell_style,
                blocks,
            });
        }
        Ok(Some(TableRow {
            anchors: row_anchors,
            style: row_style,
            cells,
        }))
    }

    fn resolve_media_path(&self, raw: &str) -> Option<String> {
        let src = raw.trim();
        if src.is_empty() {
            return None;
        }
        if src
            .get(..5)
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case("data:"))
        {
            let rest = src.get(5..).unwrap_or("");
            if rest
                .get(..6)
                .is_some_and(|prefix| prefix.eq_ignore_ascii_case("image/"))
            {
                return Some(src.to_string());
            }
            return None;
        }
        if is_external_uri(src) {
            return None;
        }
        let (path, _frag) = resolve_href(self.chapter_path, src)?;
        Some(path)
    }

    fn media_ref_for_node(
        &self,
        node: Node<'_, '_>,
        _tag: &str,
        style: &ComputedStyle,
        link: Option<&InlineLink>,
    ) -> Option<MediaRef> {
        let src = attr_ci(node, "src")?;
        let path = self.resolve_media_path(src)?;
        let alt = attr_ci(node, "alt").unwrap_or("").to_string();
        let mut width = style.width;
        let mut height = style.height;
        if width.is_none() {
            width = attr_ci(node, "width").and_then(parse_dim_attr);
        }
        if height.is_none() {
            height = attr_ci(node, "height").and_then(parse_dim_attr);
        }
        Some(MediaRef {
            kind: MediaKind::Path(path),
            alt,
            width,
            height,
            max_width: style.max_width,
            max_height: style.max_height,
            link: link.cloned(),
        })
    }

    fn picture_media(
        &self,
        node: Node<'_, '_>,
        style: &ComputedStyle,
        flags: &FlowFlags,
    ) -> Option<MediaRef> {
        for child in node.children() {
            if !child.is_element() {
                continue;
            }
            let tag = local_tag(child);
            if tag == "source" {
                let source_style = self.style_for(child, "source", style);
                if source_style.display == Display::None {
                    continue;
                }
                let type_ok = attr_ci(child, "type")
                    .map(|t| t.trim().to_ascii_lowercase().starts_with("image/"))
                    .unwrap_or(true);
                if !type_ok {
                    continue;
                }
                if let Some(src) = attr_ci(child, "src")
                    && let Some(media) = self.media_from_resolved_src(
                        src,
                        child,
                        &source_style,
                        flags.link.as_ref(),
                        None,
                    )
                {
                    return Some(media);
                }
                if let Some(srcset) = attr_ci(child, "srcset") {
                    for candidate in srcset.split(',') {
                        let Some(url) = candidate.split_whitespace().next() else {
                            continue;
                        };
                        if let Some(media) = self.media_from_resolved_src(
                            url,
                            child,
                            &source_style,
                            flags.link.as_ref(),
                            None,
                        ) {
                            return Some(media);
                        }
                    }
                }
            } else if tag == "img" {
                let img_style = self.style_for(child, "img", style);
                if img_style.display == Display::None {
                    continue;
                }
                if let Some(media) =
                    self.media_ref_for_node(child, "img", &img_style, flags.link.as_ref())
                {
                    return Some(media);
                }
            }
        }
        None
    }

    fn media_from_resolved_src(
        &self,
        src: &str,
        node: Node<'_, '_>,
        style: &ComputedStyle,
        link: Option<&InlineLink>,
        alt_override: Option<&str>,
    ) -> Option<MediaRef> {
        let path = self.resolve_media_path(src)?;
        let alt = alt_override
            .map(str::to_string)
            .or_else(|| attr_ci(node, "alt").map(str::to_string))
            .unwrap_or_default();
        let mut width = style.width;
        let mut height = style.height;
        if width.is_none() {
            width = attr_ci(node, "width").and_then(parse_dim_attr);
        }
        if height.is_none() {
            height = attr_ci(node, "height").and_then(parse_dim_attr);
        }
        Some(MediaRef {
            kind: MediaKind::Path(path),
            alt,
            width,
            height,
            max_width: style.max_width,
            max_height: style.max_height,
            link: link.cloned(),
        })
    }

    fn svg_media(
        &self,
        node: Node<'_, '_>,
        style: &ComputedStyle,
        link: Option<&InlineLink>,
    ) -> Option<MediaRef> {
        let mut xml = String::new();
        serialize_svg(node, &mut xml, 0, true);
        if xml.is_empty() {
            return None;
        }
        let alt = attr_ci(node, "aria-label")
            .map(|s| s.trim().to_string())
            .filter(|s| !s.is_empty())
            .or_else(|| {
                node.descendants()
                    .find(|n| n.is_element() && local_tag(*n) == "title")
                    .map(|n| trim_collapse(&node_text_content(n)))
                    .filter(|s| !s.is_empty())
            })
            .unwrap_or_default();
        let mut width = style.width;
        let mut height = style.height;
        if width.is_none() {
            width = attr_ci(node, "width").and_then(parse_dim_attr);
        }
        if height.is_none() {
            height = attr_ci(node, "height").and_then(parse_dim_attr);
        }
        Some(MediaRef {
            kind: MediaKind::InlineSvg {
                xml,
                base_path: self.chapter_path.to_string(),
            },
            alt,
            width,
            height,
            max_width: style.max_width,
            max_height: style.max_height,
            link: link.cloned(),
        })
    }

    fn math_altimg_media(
        &self,
        node: Node<'_, '_>,
        style: &ComputedStyle,
        link: Option<&InlineLink>,
    ) -> Option<MediaRef> {
        let src = attr_ci(node, "altimg")?;
        let path = self.resolve_media_path(src)?;
        let alt = attr_ci(node, "alttext").unwrap_or("").to_string();
        let width = style
            .width
            .or_else(|| attr_ci(node, "altimg-width").and_then(parse_dim_attr));
        let height = style
            .height
            .or_else(|| attr_ci(node, "altimg-height").and_then(parse_dim_attr));
        Some(MediaRef {
            kind: MediaKind::Path(path),
            alt,
            width,
            height,
            max_width: style.max_width,
            max_height: style.max_height,
            link: link.cloned(),
        })
    }

    fn collect_ruby(
        &mut self,
        node: Node<'_, '_>,
        style: &ComputedStyle,
        flags: &FlowFlags,
        sink: &mut InlineSink,
    ) -> Result<()> {
        let has_rp = node
            .descendants()
            .skip(1)
            .any(|n| n.is_element() && local_tag(n) == "rp");
        for child in node.children() {
            self.budget.tick_op()?;
            if child.is_text() {
                if let Some(text) = child.text() {
                    self.push_text(sink, text, style, flags.link.as_ref());
                }
                continue;
            }
            if !child.is_element() {
                continue;
            }
            let tag = local_tag(child);
            match tag.as_str() {
                "rt" => {
                    let text = trim_collapse(&node_text_content(child));
                    if text.is_empty() {
                        continue;
                    }
                    let mut small = self.style_for(child, "rt", style);
                    small.font_size_pt = (style.font_size_pt * 0.62).clamp(4.0, 96.0);
                    small.vertical_align = VerticalAlign::Baseline;
                    if !has_rp {
                        self.push_text(sink, "(", &small, flags.link.as_ref());
                    }
                    self.push_text(sink, &text, &small, flags.link.as_ref());
                    if !has_rp {
                        self.push_text(sink, ")", &small, flags.link.as_ref());
                    }
                }
                "rp" => {}
                _ => {
                    if is_skipped_tag(&tag) {
                        continue;
                    }
                    let child_style = self.style_for(child, &tag, style);
                    if child_style.display == Display::None {
                        continue;
                    }
                    self.collect_inline_element(child, &tag, &child_style, flags, sink)?;
                }
            }
        }
        Ok(())
    }

    fn collect_math_node(
        &mut self,
        node: Node<'_, '_>,
        parent_style: &ComputedStyle,
        flags: &FlowFlags,
        sink: &mut InlineSink,
    ) -> Result<()> {
        if node.is_text() {
            if let Some(text) = node.text() {
                self.push_text(sink, text, parent_style, flags.link.as_ref());
            }
            return Ok(());
        }
        if !node.is_element() {
            return Ok(());
        }
        let tag = local_tag(node);
        if tag == "annotation" || tag == "annotation-xml" {
            return Ok(());
        }
        let style = self.style_for(node, &tag, parent_style);
        if style.display == Display::None {
            return Ok(());
        }
        self.collect_math_element(node, &tag, &style, flags, sink)
    }

    fn collect_math_node_with_style(
        &mut self,
        node: Node<'_, '_>,
        style: &ComputedStyle,
        flags: &FlowFlags,
        sink: &mut InlineSink,
    ) -> Result<()> {
        if node.is_text() {
            if let Some(text) = node.text() {
                self.push_text(sink, text, style, flags.link.as_ref());
            }
            return Ok(());
        }
        if !node.is_element() {
            return Ok(());
        }
        let tag = local_tag(node);
        if tag == "annotation" || tag == "annotation-xml" {
            return Ok(());
        }
        self.collect_math_element(node, &tag, style, flags, sink)
    }

    fn collect_math_element(
        &mut self,
        node: Node<'_, '_>,
        tag: &str,
        style: &ComputedStyle,
        flags: &FlowFlags,
        sink: &mut InlineSink,
    ) -> Result<()> {
        self.budget.tick_op()?;
        match tag {
            "msup" | "msub" => {
                let kids = math_child_nodes(node);
                if let Some(base) = kids.first() {
                    self.collect_math_node(*base, style, flags, sink)?;
                }
                if let Some(script) = kids.get(1) {
                    let mut script_style = style.clone();
                    script_style.font_size_pt = (style.font_size_pt * 0.72).clamp(4.0, 96.0);
                    script_style.vertical_align = if tag == "msup" {
                        VerticalAlign::Super
                    } else {
                        VerticalAlign::Sub
                    };
                    self.collect_math_node_with_style(*script, &script_style, flags, sink)?;
                    for extra in kids.iter().skip(2) {
                        self.collect_math_node(*extra, style, flags, sink)?;
                    }
                }
            }
            "mfrac" => {
                let kids = math_child_nodes(node);
                self.push_text(sink, "(", style, flags.link.as_ref());
                if let Some(num) = kids.first() {
                    self.collect_math_node(*num, style, flags, sink)?;
                }
                self.push_text(sink, ")/(", style, flags.link.as_ref());
                if let Some(den) = kids.get(1) {
                    self.collect_math_node(*den, style, flags, sink)?;
                }
                self.push_text(sink, ")", style, flags.link.as_ref());
            }
            "msqrt" | "mroot" => {
                let open = if tag == "msqrt" { "√(" } else { "√[" };
                let close = if tag == "msqrt" { ")" } else { "]" };
                self.push_text(sink, open, style, flags.link.as_ref());
                for kid in math_child_nodes(node) {
                    self.collect_math_node(kid, style, flags, sink)?;
                }
                self.push_text(sink, close, style, flags.link.as_ref());
            }
            "semantics" => {
                if let Some(first) = node.children().find(|c| c.is_element()) {
                    self.collect_math_node(first, style, flags, sink)?;
                }
            }
            "annotation" | "annotation-xml" | "mprescripts" | "none" => {}
            "mi" | "mn" | "mo" | "mtext" | "ms" => {
                let text = node_text_content(node);
                if !text.is_empty() {
                    self.push_text(sink, &text, style, flags.link.as_ref());
                }
            }
            _ => {
                for child in node.children() {
                    self.budget.tick_op()?;
                    if child.is_text() {
                        if let Some(text) = child.text() {
                            self.push_text(sink, text, style, flags.link.as_ref());
                        }
                    } else if child.is_element() {
                        self.collect_math_node(child, style, flags, sink)?;
                    }
                }
            }
        }
        Ok(())
    }
}

fn serialize_svg(node: Node<'_, '_>, out: &mut String, depth: usize, root: bool) {
    if depth > 256 {
        return;
    }
    let tag = node.tag_name().name();
    let qname = if depth > 0 && node.tag_name().namespace() == Some(XHTML_NS) {
        format!("xhtml:{tag}")
    } else {
        tag.to_string()
    };
    out.push('<');
    out.push_str(&qname);
    if root {
        out.push_str(" xmlns=\"http://www.w3.org/2000/svg\"");
        out.push_str(" xmlns:xlink=\"http://www.w3.org/1999/xlink\"");
        out.push_str(" xmlns:xhtml=\"http://www.w3.org/1999/xhtml\"");
        out.push_str(" xmlns:epub=\"http://www.idpf.org/2007/ops\"");
    }
    for attr in node.attributes() {
        let name = attr.name();
        if name.eq_ignore_ascii_case("xmlns")
            || name.to_ascii_lowercase().starts_with("xmlns:")
            || attr.namespace() == Some(XMLNS_NS)
        {
            continue;
        }
        let attr_name = if let Some(ns) = attr.namespace() {
            if ns == XLINK_NS {
                format!("xlink:{name}")
            } else if ns == XML_NS {
                format!("xml:{name}")
            } else if ns == EPUB_NS {
                format!("epub:{name}")
            } else if ns == XHTML_NS {
                format!("xhtml:{name}")
            } else {
                name.to_string()
            }
        } else {
            name.to_string()
        };
        out.push(' ');
        out.push_str(&attr_name);
        out.push_str("=\"");
        push_xml_escaped(out, attr.value(), true);
        out.push('"');
    }
    let has_children = node
        .children()
        .any(|c| (c.is_text() && c.text().is_some_and(|t| !t.is_empty())) || c.is_element());
    if !has_children {
        out.push_str("/>");
        return;
    }
    out.push('>');
    for child in node.children() {
        if child.is_text() {
            if let Some(text) = child.text() {
                push_xml_escaped(out, text, false);
            }
        } else if child.is_element() {
            serialize_svg(child, out, depth + 1, false);
        }
    }
    out.push_str("</");
    out.push_str(&qname);
    out.push('>');
}

fn push_xml_escaped(out: &mut String, text: &str, attr: bool) {
    for c in text.chars() {
        match c {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            '"' if attr => out.push_str("&quot;"),
            _ => out.push(c),
        }
    }
}

fn analyze_blocks(blocks: &[Block]) -> (usize, usize) {
    let mut images = 0usize;
    let mut text_chars = 0usize;
    for block in blocks {
        match &block.kind {
            BlockKind::Heading { inlines, .. }
            | BlockKind::Paragraph { inlines }
            | BlockKind::CodeBlock { inlines } => {
                analyze_inlines(inlines, &mut images, &mut text_chars);
            }
            BlockKind::Blockquote { blocks } | BlockKind::Container { blocks } => {
                let (i, t) = analyze_blocks(blocks);
                images += i;
                text_chars += t;
            }
            BlockKind::Figure { blocks, caption } => {
                let (i1, t1) = analyze_blocks(blocks);
                let (i2, t2) = analyze_blocks(caption);
                images += i1 + i2;
                text_chars += t1 + t2;
            }
            BlockKind::List { items, .. } => {
                for item in items {
                    let (i, t) = analyze_blocks(&item.blocks);
                    images += i;
                    text_chars += t;
                }
            }
            BlockKind::Table(table) => {
                analyze_inlines(&table.caption, &mut images, &mut text_chars);
                for row in table
                    .header_rows
                    .iter()
                    .chain(table.body_rows.iter())
                    .chain(table.footer_rows.iter())
                {
                    for cell in &row.cells {
                        let (i, t) = analyze_blocks(&cell.blocks);
                        images += i;
                        text_chars += t;
                    }
                }
            }
            BlockKind::Image(_) => images += 1,
            BlockKind::Rule => {}
        }
    }
    (images, text_chars)
}

fn analyze_inlines(inlines: &[Inline], images: &mut usize, text_chars: &mut usize) {
    for inline in inlines {
        match inline {
            Inline::Text { text, .. } => {
                if text.chars().any(|c| !c.is_whitespace()) {
                    *text_chars += text.chars().count();
                }
            }
            Inline::Image(_) => *images += 1,
            Inline::Break | Inline::Anchor(_) => {}
        }
    }
}

fn is_skipped_tag(tag: &str) -> bool {
    matches!(
        tag,
        "script"
            | "style"
            | "iframe"
            | "form"
            | "audio"
            | "video"
            | "canvas"
            | "template"
            | "noscript"
            | "head"
            | "meta"
            | "link"
            | "title"
    )
}

fn is_block_child(tag: &str, style: &ComputedStyle) -> bool {
    if is_inline_tag(tag) {
        return matches!(
            style.display,
            Display::Block
                | Display::ListItem
                | Display::Table
                | Display::TableRow
                | Display::TableCell
                | Display::TableRowGroup
                | Display::TableHeaderGroup
                | Display::TableFooterGroup
                | Display::TableCaption
        );
    }
    matches!(
        style.display,
        Display::Block
            | Display::ListItem
            | Display::Table
            | Display::TableRow
            | Display::TableCell
            | Display::TableRowGroup
            | Display::TableHeaderGroup
            | Display::TableFooterGroup
            | Display::TableCaption
    ) || matches!(
        tag,
        "h1" | "h2"
            | "h3"
            | "h4"
            | "h5"
            | "h6"
            | "p"
            | "pre"
            | "blockquote"
            | "ul"
            | "ol"
            | "dl"
            | "dt"
            | "dd"
            | "hr"
            | "figure"
            | "figcaption"
            | "table"
            | "div"
            | "section"
            | "article"
            | "aside"
            | "header"
            | "footer"
            | "nav"
            | "main"
            | "address"
            | "center"
            | "hgroup"
            | "details"
            | "summary"
            | "fieldset"
            | "legend"
            | "li"
    )
}

fn is_flow_block(tag: &str, style: &ComputedStyle) -> bool {
    if matches!(tag, "img" | "picture" | "svg" | "math") {
        return true;
    }
    is_block_child(tag, style)
}

fn is_inline_tag(tag: &str) -> bool {
    matches!(
        tag,
        "a" | "span"
            | "em"
            | "strong"
            | "b"
            | "i"
            | "u"
            | "s"
            | "strike"
            | "del"
            | "ins"
            | "small"
            | "big"
            | "sup"
            | "sub"
            | "code"
            | "kbd"
            | "samp"
            | "tt"
            | "var"
            | "cite"
            | "dfn"
            | "abbr"
            | "acronym"
            | "q"
            | "mark"
            | "time"
            | "data"
            | "bdi"
            | "bdo"
            | "ruby"
            | "rt"
            | "rp"
            | "font"
            | "blink"
            | "nobr"
            | "br"
            | "wbr"
            | "label"
            | "button"
            | "input"
            | "select"
            | "textarea"
            | "output"
    )
}

fn local_tag(node: Node<'_, '_>) -> String {
    node.tag_name().name().to_ascii_lowercase()
}

fn attr_ci<'a>(node: Node<'a, '_>, name: &str) -> Option<&'a str> {
    let (prefix, local) = match name.split_once(':') {
        Some((p, l)) => (Some(p), l),
        None => (None, name),
    };
    for attr in node.attributes() {
        if !attr.name().eq_ignore_ascii_case(local) {
            continue;
        }
        if let Some(prefix) = prefix {
            let ok = if prefix.eq_ignore_ascii_case("epub") || prefix.eq_ignore_ascii_case("ops") {
                attr.namespace() == Some(EPUB_NS)
            } else if prefix.eq_ignore_ascii_case("xlink") {
                attr.namespace() == Some(XLINK_NS)
            } else if prefix.eq_ignore_ascii_case("xml") {
                attr.namespace() == Some(XML_NS)
            } else {
                false
            };
            if ok {
                return Some(attr.value());
            }
        } else if attr.namespace().is_none() || attr.namespace() == Some(XHTML_NS) {
            return Some(attr.value());
        }
    }
    for attr in node.attributes() {
        if attr.name().eq_ignore_ascii_case(name) {
            return Some(attr.value());
        }
    }
    None
}

fn node_anchors(node: Node<'_, '_>) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(id) = attr_ci(node, "id") {
        let trimmed = id.trim();
        if !trimmed.is_empty() {
            out.push(trimmed.to_string());
        }
    }
    if let Some(name) = attr_ci(node, "name") {
        let trimmed = name.trim();
        if !trimmed.is_empty() && !out.iter().any(|a| a == trimmed) {
            out.push(trimmed.to_string());
        }
    }
    out
}

fn has_token(value: Option<&str>, token: &str) -> bool {
    value.is_some_and(|v| v.split_whitespace().any(|t| t.eq_ignore_ascii_case(token)))
}

fn sole_child_is_sup_sub(node: Node<'_, '_>) -> bool {
    let mut found = false;
    for child in node.children() {
        if child.is_element() {
            let tag = local_tag(child);
            if tag == "sup" || tag == "sub" {
                if found {
                    return false;
                }
                found = true;
            } else {
                return false;
            }
        } else if child.is_text() && child.text().is_some_and(|t| !t.trim().is_empty()) {
            return false;
        }
    }
    found
}

fn is_note_marker(marker: &str) -> bool {
    let count = marker.chars().count();
    if !(1..=6).contains(&count) {
        return false;
    }
    if marker.chars().all(|c| c.is_ascii_digit()) {
        if count == 4
            && let Ok(year) = marker.parse::<u32>()
            && (1000..=2999).contains(&year)
        {
            return false;
        }
        return true;
    }
    let bracketed = marker
        .strip_prefix('[')
        .and_then(|rest| rest.strip_suffix(']'))
        .or_else(|| {
            marker
                .strip_prefix('(')
                .and_then(|rest| rest.strip_suffix(')'))
        });
    if let Some(core) = bracketed
        && !core.is_empty()
        && core.chars().all(|c| c.is_ascii_digit())
        && core.chars().count() <= 4
    {
        return true;
    }
    if marker.chars().all(|c| matches!(c, '*' | '†' | '‡')) {
        return true;
    }
    if marker.chars().all(|c| {
        matches!(
            c,
            'I' | 'V' | 'X' | 'L' | 'C' | 'D' | 'M' | 'i' | 'v' | 'x' | 'l' | 'c' | 'd' | 'm'
        )
    }) {
        return true;
    }
    count == 1 && marker.chars().next().is_some_and(|c| c.is_alphabetic())
}

fn parse_dim_attr(value: &str) -> Option<Dim> {
    let trimmed = value.trim();
    if trimmed.is_empty() {
        return None;
    }
    if let Some(pct) = trimmed.strip_suffix('%') {
        let n = pct.trim().parse::<f32>().ok()?;
        if n.is_finite() {
            return Some(Dim::Percent(n.clamp(0.0, 1000.0)));
        }
        return None;
    }
    let mut end = 0usize;
    for (idx, c) in trimmed.char_indices() {
        if c.is_ascii_digit() || c == '.' || (idx == 0 && (c == '-' || c == '+')) {
            end = idx + c.len_utf8();
        } else {
            break;
        }
    }
    if end == 0 {
        return None;
    }
    let n = trimmed.get(..end)?.parse::<f32>().ok()?;
    if n.is_finite() {
        Some(Dim::Pt((n * 0.75).clamp(0.0, 20_000.0)))
    } else {
        None
    }
}

fn parse_i32_attr(node: Node<'_, '_>, name: &str) -> Option<i32> {
    attr_ci(node, name).and_then(|v| v.trim().parse::<i32>().ok())
}

fn parse_usize_attr(node: Node<'_, '_>, name: &str) -> Option<usize> {
    attr_ci(node, name).and_then(|v| v.trim().parse::<usize>().ok())
}

fn node_text_content(node: Node<'_, '_>) -> String {
    let mut out = String::new();
    collect_text(node, &mut out);
    out
}

fn collect_text(node: Node<'_, '_>, out: &mut String) {
    for child in node.children() {
        if child.is_text() {
            if let Some(text) = child.text() {
                out.push_str(text);
            }
        } else if child.is_element() {
            let tag = local_tag(child);
            if tag == "script" || tag == "style" {
                continue;
            }
            collect_text(child, out);
        }
    }
}

fn trim_collapse(text: &str) -> String {
    let mut out = String::new();
    for word in text.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

fn apply_text_transform(input: &str, transform: TextTransform) -> String {
    match transform {
        TextTransform::None => input.to_string(),
        TextTransform::Uppercase => input.to_uppercase(),
        TextTransform::Lowercase => input.to_lowercase(),
        TextTransform::Capitalize => {
            let mut out = String::with_capacity(input.len());
            let mut boundary = true;
            for c in input.chars() {
                if c.is_whitespace() || matches!(c, '-' | '/' | '(' | '[' | '"' | '\'') {
                    out.push(c);
                    boundary = true;
                } else if boundary && c.is_alphabetic() {
                    out.extend(c.to_uppercase());
                    boundary = false;
                } else {
                    out.push(c);
                    if c.is_alphanumeric() {
                        boundary = false;
                    }
                }
            }
            out
        }
    }
}

fn collapse_ascii_ws(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut in_ws = false;
    for c in input.chars() {
        if matches!(c, ' ' | '\t' | '\n' | '\r' | '\u{000C}') {
            if !in_ws {
                out.push(' ');
                in_ws = true;
            }
        } else {
            out.push(c);
            in_ws = false;
        }
    }
    out
}

fn merge_text(out: &mut Vec<Inline>, text: String, style: InlineStyle, link: Option<InlineLink>) {
    if let Some(Inline::Text {
        text: prev,
        style: prev_style,
        link: prev_link,
    }) = out.last_mut()
        && *prev_style == style
        && *prev_link == link
    {
        prev.push_str(&text);
        return;
    }
    out.push(Inline::Text { text, style, link });
}

fn finalize_inlines(items: Vec<Inline>) -> Vec<Inline> {
    let mut out: Vec<Inline> = Vec::new();
    let mut has_text_before = false;
    let mut prev_space = false;
    let mut prev_break = false;
    for item in items {
        match item {
            Inline::Text {
                mut text,
                style,
                link,
            } => {
                let collapsible =
                    matches!(style.white_space, WhiteSpace::Normal | WhiteSpace::NoWrap);
                if collapsible {
                    text = collapse_ascii_ws(&text);
                    if text.starts_with(' ') && (!has_text_before || prev_space || prev_break) {
                        text.remove(0);
                    }
                    if text.is_empty() {
                        continue;
                    }
                    let ends_space = text.ends_with(' ');
                    let has_nonspace = text.chars().any(|c| c != ' ');
                    merge_text(&mut out, text, style, link);
                    if has_nonspace {
                        has_text_before = true;
                    }
                    prev_space = ends_space;
                    prev_break = false;
                } else {
                    if text.is_empty() {
                        continue;
                    }
                    let ends_space = text.chars().last().is_some_and(|c| c.is_whitespace());
                    has_text_before = true;
                    merge_text(&mut out, text, style, link);
                    prev_space = ends_space;
                    prev_break = false;
                }
            }
            Inline::Break => {
                out.push(Inline::Break);
                has_text_before = true;
                prev_space = false;
                prev_break = true;
            }
            Inline::Anchor(anchor) => {
                out.push(Inline::Anchor(anchor));
            }
            Inline::Image(image) => {
                out.push(Inline::Image(image));
                has_text_before = true;
                prev_space = false;
                prev_break = false;
            }
        }
    }
    if let Some(pos) = out
        .iter()
        .rposition(|item| matches!(item, Inline::Text { .. }))
    {
        let mut remove = false;
        if let Some(Inline::Text { text, style, .. }) = out.get_mut(pos)
            && matches!(style.white_space, WhiteSpace::Normal | WhiteSpace::NoWrap)
        {
            while text.ends_with(' ') {
                text.pop();
            }
            remove = text.is_empty();
        }
        if remove {
            out.remove(pos);
        }
    }
    out
}

fn math_child_nodes<'a, 'i>(node: Node<'a, 'i>) -> Vec<Node<'a, 'i>> {
    node.children()
        .filter(|child| {
            if child.is_element() {
                true
            } else if child.is_text() {
                child.text().is_some_and(|t| !t.trim().is_empty())
            } else {
                false
            }
        })
        .collect()
}

// ---------------------------------------------------------------------------
// Footnote/endnote previews without stylesheet loading or layout
// ---------------------------------------------------------------------------

/// Extract a footnote preview from raw chapter bytes without parsing stylesheets or layout.
pub fn extract_note_preview(
    bytes: &[u8],
    anchor: &str,
    limits: &Limits,
    cancel: Option<CancelFn<'_>>,
) -> Option<(Option<String>, String)> {
    if cancel.is_some_and(|f| f()) {
        return None;
    }
    let anchor = anchor.trim();
    let anchor = anchor.strip_prefix('#').unwrap_or(anchor);
    if anchor.is_empty() {
        return None;
    }
    let xml = sanitize::sanitize_xhtml(bytes, limits, cancel).ok()?;
    if cancel.is_some_and(|f| f()) {
        return None;
    }
    let doc = sanitize::parse_xml(&xml, limits).ok()?;
    let mut candidates: Vec<String> = vec![anchor.to_string()];
    let decoded = percent_decode(anchor);
    if decoded.as_str() != anchor {
        candidates.push(decoded);
    }
    let found = doc
        .descendants()
        .find(|node| node.is_element() && node_matches_anchor(*node, &candidates))?;
    let mut container = found;
    let found_tag = local_tag(container);
    if (found_tag == "a" || found_tag == "span")
        && trim_collapse(&node_text_content(container)).is_empty()
    {
        let mut climb = container.parent_element();
        while let Some(parent) = climb {
            if local_tag(parent) == "body" {
                break;
            }
            if is_note_container(parent) {
                container = parent;
                break;
            }
            climb = parent.parent_element();
        }
    }
    let container_tag = local_tag(container);
    if container_tag == "body" {
        return None;
    }
    let is_heading_container = matches!(
        container_tag.as_str(),
        "h1" | "h2" | "h3" | "h4" | "h5" | "h6"
    );
    let mut title: Option<String> = None;
    let mut out = String::new();
    let mut pending_space = false;
    if is_heading_container {
        let heading = trim_collapse(&node_text_content(container));
        if !heading.is_empty() {
            title = Some(heading);
        }
    }
    collect_note_node(
        container,
        &mut out,
        &mut pending_space,
        &mut title,
        is_heading_container,
    );
    let mut text = trim_collapse_preserving_paragraphs(&out);
    if text.is_empty() {
        return None;
    }
    if text.chars().count() > 4000 {
        text = text.chars().take(3999).collect::<String>();
        text.push('…');
    }
    if let Some(t) = &title {
        let capped: String = t.chars().take(200).collect();
        title = Some(capped);
    }
    Some((title, text))
}

fn node_matches_anchor(node: Node<'_, '_>, candidates: &[String]) -> bool {
    for name in ["id", "name"] {
        let Some(value) = attr_ci(node, name) else {
            continue;
        };
        let trimmed = value.trim();
        if trimmed.is_empty() {
            continue;
        }
        if candidates.iter().any(|c| c.as_str() == trimmed) {
            return true;
        }
        let decoded = percent_decode(trimmed);
        if candidates.iter().any(|c| c.as_str() == decoded.as_str()) {
            return true;
        }
    }
    false
}

fn is_note_container(node: Node<'_, '_>) -> bool {
    let tag = local_tag(node);
    match tag.as_str() {
        "aside" | "li" | "dd" | "p" => true,
        "div" => attr_ci(node, "epub:type")
            .or_else(|| attr_ci(node, "ops:type"))
            .is_some_and(|value| {
                value.split_whitespace().any(|t| {
                    matches!(
                        t.to_ascii_lowercase().as_str(),
                        "footnote"
                            | "endnote"
                            | "rearnote"
                            | "note"
                            | "doc-footnote"
                            | "doc-endnote"
                    )
                })
            }),
        _ => false,
    }
}

fn is_backlink_element(node: Node<'_, '_>) -> bool {
    let role = attr_ci(node, "role");
    if role.is_some_and(|r| {
        r.split_whitespace()
            .any(|t| t.eq_ignore_ascii_case("doc-backlink"))
    }) {
        return true;
    }
    let epub_type = attr_ci(node, "epub:type").or_else(|| attr_ci(node, "ops:type"));
    if epub_type.is_some_and(|v| {
        v.split_whitespace()
            .any(|t| t.eq_ignore_ascii_case("backlink"))
    }) {
        return true;
    }
    if local_tag(node) == "a" {
        let text = trim_collapse(&node_text_content(node));
        if matches!(text.as_str(), "↩" | "↑" | "[back]" | "↩︎" | "⤴")
            || (text.starts_with('↩') && text.chars().count() <= 2)
            || (text.starts_with('↑') && text.chars().count() <= 2)
        {
            return true;
        }
    }
    false
}

fn collect_note_node(
    node: Node<'_, '_>,
    out: &mut String,
    pending_space: &mut bool,
    title: &mut Option<String>,
    root_is_heading: bool,
) {
    for child in node.children() {
        if child.is_text() {
            if let Some(text) = child.text() {
                append_note_text(out, pending_space, text);
            }
            continue;
        }
        if !child.is_element() {
            continue;
        }
        let tag = local_tag(child);
        if matches!(
            tag.as_str(),
            "script" | "style" | "head" | "noscript" | "template" | "rp"
        ) {
            continue;
        }
        if is_backlink_element(child) {
            continue;
        }
        if matches!(tag.as_str(), "h1" | "h2" | "h3" | "h4" | "h5" | "h6")
            && title.is_none()
            && !root_is_heading
        {
            let heading = trim_collapse(&node_text_content(child));
            if !heading.is_empty() {
                *title = Some(heading);
            }
            continue;
        }
        let is_block = matches!(
            tag.as_str(),
            "p" | "div"
                | "li"
                | "dd"
                | "dt"
                | "blockquote"
                | "aside"
                | "section"
                | "article"
                | "figure"
                | "figcaption"
                | "h1"
                | "h2"
                | "h3"
                | "h4"
                | "h5"
                | "h6"
                | "tr"
                | "ul"
                | "ol"
                | "dl"
                | "table"
                | "td"
                | "th"
        );
        if is_block {
            begin_note_paragraph(out, pending_space);
        }
        collect_note_node(child, out, pending_space, title, root_is_heading);
        if is_block {
            end_note_paragraph(out, pending_space);
        }
    }
}

fn append_note_text(out: &mut String, pending_space: &mut bool, text: &str) {
    for c in text.chars() {
        if c.is_whitespace() {
            if !out.is_empty() && !out.ends_with(' ') && !out.ends_with('\n') {
                *pending_space = true;
            }
        } else {
            if *pending_space {
                if !out.is_empty() && !out.ends_with('\n') {
                    out.push(' ');
                }
                *pending_space = false;
            }
            out.push(c);
        }
    }
}

fn trim_end_spaces(out: &mut String) {
    while out.ends_with(' ') {
        out.pop();
    }
}

fn begin_note_paragraph(out: &mut String, pending_space: &mut bool) {
    trim_end_spaces(out);
    if !out.is_empty() && !out.ends_with("\n\n") {
        if out.ends_with('\n') {
            out.push('\n');
        } else {
            out.push_str("\n\n");
        }
    }
    *pending_space = false;
}

fn end_note_paragraph(out: &mut String, pending_space: &mut bool) {
    trim_end_spaces(out);
    if !out.is_empty() && !out.ends_with("\n\n") {
        if out.ends_with('\n') {
            out.push('\n');
        } else {
            out.push_str("\n\n");
        }
    }
    *pending_space = false;
}

fn trim_collapse_preserving_paragraphs(out: &str) -> String {
    out.split("\n\n")
        .map(trim_collapse)
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n")
}
