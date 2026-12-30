//! Portable page semantic accessibility extraction.
//!
//! Tagged PDFs are read from their structure tree in document order; untagged pages (and tagged
//! pages whose tree yields nothing) fall back to paragraphs and links in reading order. Every
//! rectangle is in page space: PDF points, top-left origin after `/Rotate` and `/CropBox`, y down.

use crate::geom::Rect;
use crate::outline::{LinkTarget, PageLink};
use crate::text::TextPage;

/// Deterministic safety bounds for one page's semantic tree.
pub const MAX_NODES_PER_PAGE: usize = 512;
pub const MAX_DEPTH: usize = 64;
pub const MAX_TEXT_BYTES: usize = 8 * 1024;
pub const MAX_STRUCT_ELEMENTS: usize = 20_000;

/// The meaning of a page node for assistive technology.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticRole {
    /// A heading, `level` in `1..=6`.
    Heading { level: u8 },
    Paragraph,
    Link,
    Figure,
    List,
    ListItem,
    Table,
    Row,
    /// A table header cell (`/TH`).
    HeaderCell,
    /// A table data cell (`/TD`).
    DataCell,
    /// A labelled or structural container.
    Group,
}

/// Where a page's semantics came from.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SemanticSource {
    /// The PDF's structure tree.
    Tagged,
    /// Paragraphs and links in reading order (untagged page or broken tree).
    ReadingOrder,
}

/// One semantic node on a page.
#[derive(Clone, Debug, PartialEq)]
pub struct SemanticNode {
    pub role: SemanticRole,
    pub rect: Rect,
    pub label: Option<String>,
    /// Optional secondary description (a link URI or destination when the label is visible text).
    pub description: Option<String>,
    /// For `SemanticRole::Link`: index into `PageSemantics::links`.
    pub link: Option<u32>,
    pub children: Vec<SemanticNode>,
}

/// The semantic structure of one page.
#[derive(Clone, Debug, PartialEq)]
pub struct PageSemantics {
    pub page: usize,
    pub source: SemanticSource,
    pub nodes: Vec<SemanticNode>,
    pub links: Vec<PageLink>,
    pub truncated: bool,
}

/// Collapse runs of whitespace to single spaces and trim.
pub(crate) fn collapse_ws(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for word in s.split_whitespace() {
        if !out.is_empty() {
            out.push(' ');
        }
        out.push_str(word);
    }
    out
}

/// Collapsed, non-empty text, or `None`.
pub(crate) fn clean_text(s: &str) -> Option<String> {
    let t = collapse_ws(s);
    (!t.is_empty()).then_some(t)
}

/// Truncate `s` to at most `MAX_TEXT_BYTES` on a UTF-8 character boundary.
pub(crate) fn cap_text(s: &str, truncated: &mut bool) -> String {
    if s.len() <= MAX_TEXT_BYTES {
        return s.to_string();
    }
    *truncated = true;
    let mut end = MAX_TEXT_BYTES;
    while !s.is_char_boundary(end) {
        end -= 1;
    }
    s[..end].to_string()
}

/// A link's clickable rectangle in page space, when finite and non-empty.
pub(crate) fn link_rect(link: &PageLink) -> Option<Rect> {
    let [x0, y0, x1, y1] = link.rect;
    let r = Rect::new(x0.min(x1), y0.min(y1), x0.max(x1), y0.max(y1));
    (r.x0.is_finite() && r.y0.is_finite() && r.x1.is_finite() && r.y1.is_finite() && !r.is_empty()).then_some(r)
}

/// Rectangles agree within `tol` points on every edge.
pub(crate) fn rect_close(a: &Rect, b: &Rect, tol: f32) -> bool {
    (a.x0 - b.x0).abs() <= tol && (a.y0 - b.y0).abs() <= tol && (a.x1 - b.x1).abs() <= tol && (a.y1 - b.y1).abs() <= tol
}

/// A link target as readable text: the URI, the remote file, the page label, or the 1-based page
/// number. Never invents a word of its own.
pub(crate) fn target_label(target: &LinkTarget, page_label: &dyn Fn(usize) -> Option<String>) -> Option<String> {
    let page_text = |page: usize| -> Option<String> {
        page_label(page)
            .and_then(|s| clean_text(&s))
            .or_else(|| Some((page + 1).to_string()))
    };
    let nonempty = |s: &str| clean_text(s);
    match target {
        LinkTarget::Page { page, .. } => page_text(*page),
        LinkTarget::Uri(uri) => nonempty(uri),
        LinkTarget::GoToR { file, dest, .. } => {
            let name = nonempty(file.raw_display());
            name.or_else(|| match dest {
                Some(crate::gotor::RemoteDest::Named(n)) => nonempty(n),
                Some(crate::gotor::RemoteDest::Explicit { page, .. }) => Some((page + 1).to_string()),
                None => None,
            })
        }
        LinkTarget::Named(action) => nonempty(action.as_pdf_name()),
        LinkTarget::Media(action) => match &**action {
            crate::media::MediaAction::RichMediaExecute { command, .. } => nonempty(command),
            crate::media::MediaAction::Movie { title, .. } => title.as_deref().and_then(nonempty),
            _ => None,
        },
        LinkTarget::SetOcgState(_) => None,
        LinkTarget::JavaScript(source) => nonempty(source),
        LinkTarget::SubmitForm { url, .. } => nonempty(url),
        LinkTarget::Launch { target } => nonempty(target),
        LinkTarget::View3D { page, .. } => page.and_then(page_text),
    }
}

/// Text of the page's characters whose boxes overlap `rect`, in reading order.
pub(crate) fn text_in_rect(tp: &TextPage, rect: &Rect) -> Option<String> {
    let mut out = String::new();
    for line in &tp.lines {
        if !line.bbox.intersects(rect) {
            continue;
        }
        let mut selected = false;
        let mut prev: Option<usize> = None;
        for ci in line.chars.clone() {
            let c = &tp.chars[ci];
            let cb = c.quad.bbox();
            let overlap = cb.intersect(rect);
            let hit = !overlap.is_empty() && (overlap.area() >= 0.25 * cb.area().max(0.0001) || rect.contains(cb.center()));
            if !hit {
                continue;
            }
            if let Some(p) = prev
                && ci != p + 1
                && !out.is_empty()
                && !out.ends_with(' ')
            {
                out.push(' ');
            }
            out.push(c.c);
            prev = Some(ci);
            selected = true;
        }
        if selected && !out.is_empty() && !out.ends_with(' ') {
            out.push(' ');
        }
    }
    clean_text(&out)
}

fn append_capped(out: &mut String, piece: &str, truncated: &mut bool) {
    if out.len() >= MAX_TEXT_BYTES {
        if !piece.is_empty() {
            *truncated = true;
        }
        return;
    }
    let remaining = MAX_TEXT_BYTES - out.len();
    if piece.len() <= remaining {
        out.push_str(piece);
        return;
    }
    let mut end = remaining;
    while end > 0 && !piece.is_char_boundary(end) {
        end -= 1;
    }
    out.push_str(&piece[..end]);
    *truncated = true;
}

struct Block {
    rect: Rect,
    text: String,
    lines: std::ops::Range<usize>,
    last: Rect,
    last_hyphenated: bool,
}

fn same_paragraph(prev: &Rect, line_bbox: &Rect) -> bool {
    let (ph, h) = (prev.height(), line_bbox.height());
    if ph <= 0.0 || h <= 0.0 {
        return false;
    }
    let max_h = ph.max(h);
    let min_h = ph.min(h);
    if max_h / min_h > 1.35 {
        return false;
    }
    let dy = line_bbox.y0 - prev.y1;
    if dy < 0.0 || dy > 0.65 * max_h {
        return false;
    }
    let overlap = prev.x1.min(line_bbox.x1) - prev.x0.max(line_bbox.x0);
    overlap > 0.0
}

/// Paragraphs and links in reading order, from a page's text layer and links.
pub(crate) fn reading_order(
    page: usize,
    tp: &TextPage,
    links: &[PageLink],
    link_contents: &[(Rect, String)],
    page_label: &dyn Fn(usize) -> Option<String>,
) -> PageSemantics {
    let mut truncated = false;
    let mut blocks: Vec<Block> = Vec::new();
    for (li, line) in tp.lines.iter().enumerate() {
        let bbox = line.bbox;
        if !(bbox.x0.is_finite() && bbox.y0.is_finite() && bbox.x1.is_finite() && bbox.y1.is_finite()) || bbox.is_empty() {
            continue;
        }
        let raw = tp.text_range(line.chars.clone());
        let text = collapse_ws(&raw);
        if text.is_empty() {
            continue;
        }
        let merge = blocks.last().is_some_and(|b| same_paragraph(&b.last, &bbox) && !(b.text.len() >= MAX_TEXT_BYTES));
        let idx = if merge {
            blocks.len() - 1
        } else {
            if blocks.len() >= MAX_NODES_PER_PAGE {
                truncated = true;
                break;
            }
            blocks.push(Block { rect: bbox, text: String::new(), lines: li..li + 1, last: bbox, last_hyphenated: false });
            blocks.len() - 1
        };
        let b = &mut blocks[idx];
        b.rect = b.rect.union(&bbox);
        b.lines.end = li + 1;
        if merge {
            if b.last_hyphenated && b.text.ends_with('-') {
                b.text.pop();
                append_capped(&mut b.text, &text, &mut truncated);
            } else {
                if !b.text.is_empty() {
                    append_capped(&mut b.text, " ", &mut truncated);
                }
                append_capped(&mut b.text, &text, &mut truncated);
            }
        } else {
            append_capped(&mut b.text, &text, &mut truncated);
        }
        b.last = bbox;
        b.last_hyphenated = line.hyphenated;
    }

    struct PendingLink {
        slot: usize,
        y0: f32,
        x0: f32,
        node: SemanticNode,
    }
    let mut pending: Vec<PendingLink> = Vec::new();
    for (index, link) in links.iter().enumerate() {
        let Some(rect) = link_rect(link) else { continue };
        let overlap = text_in_rect(tp, &rect).and_then(|s| clean_text(&s));
        let contents = link_contents
            .iter()
            .find(|(r, _)| rect_close(r, &rect, 1.0))
            .and_then(|(_, s)| clean_text(s));
        let target = target_label(&link.target, page_label).and_then(|s| clean_text(&s));
        let Some(label_raw) = overlap.or(contents).or_else(|| target.clone()) else { continue };
        let label = cap_text(&label_raw, &mut truncated);
        let description = target.map(|t| cap_text(&t, &mut truncated)).filter(|t| t != &label);
        let Some(index_u32) = u32::try_from(index).ok() else { continue };
        let node = SemanticNode {
            role: SemanticRole::Link,
            rect,
            label: Some(label),
            description,
            link: Some(index_u32),
            children: Vec::new(),
        };
        let slot = tp
            .lines
            .iter()
            .enumerate()
            .find(|(_, l)| l.bbox.intersects(&rect))
            .and_then(|(li, _)| blocks.iter().position(|b| b.lines.contains(&li)))
            .map(|bi| bi + 1)
            .unwrap_or_else(|| blocks.iter().rposition(|b| b.rect.y0 <= rect.y0).map_or(0, |i| i + 1));
        pending.push(PendingLink { slot, y0: rect.y0, x0: rect.x0, node });
    }
    pending.sort_by(|a, b| a.slot.cmp(&b.slot).then(a.y0.total_cmp(&b.y0)).then(a.x0.total_cmp(&b.x0)));

    let mut nodes: Vec<SemanticNode> = Vec::new();
    let mut pi = 0usize;
    for slot in 0..=blocks.len() {
        while pi < pending.len() && pending[pi].slot == slot {
            if nodes.len() >= MAX_NODES_PER_PAGE {
                truncated = true;
                break;
            }
            nodes.push(pending[pi].node.clone());
            pi += 1;
        }
        if slot < blocks.len() {
            if nodes.len() >= MAX_NODES_PER_PAGE {
                truncated = true;
                break;
            }
            let b = &blocks[slot];
            let label = Some(cap_text(b.text.trim(), &mut truncated)).filter(|s| !s.is_empty());
            nodes.push(SemanticNode {
                role: SemanticRole::Paragraph,
                rect: b.rect,
                label,
                description: None,
                link: None,
                children: Vec::new(),
            });
        }
    }

    PageSemantics { page, source: SemanticSource::ReadingOrder, nodes, links: links.to_vec(), truncated }
}
