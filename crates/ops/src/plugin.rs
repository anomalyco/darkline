//! Capability-filtered document context for plugin events, and revision-scoped page/quote anchors.
//!
//! The context is a bounded sample: it never carries raw PDF bytes, paths or document ids. Every
//! section is capped and then trimmed round-robin to fit the protocol's 32 KiB, depth and item
//! budgets, keeping non-empty fields represented before any array is emptied. Pages in the
//! context are 1-based; rectangles are page space `[x, y, width, height]` in points (origin
//! top-left of the displayed page, y down), rounded to 0.01.

use reader_core::outline::PageAnnot;
use reader_core::{Document, LinkTarget, OutlineItem, Size};
use serde_json::{Map, Value, json};

/// Mirrors the protocol's context budget so a context always validates.
const MAX_CONTEXT_BYTES: usize = 32 * 1024;
const MAX_CONTEXT_DEPTH: usize = 8;
const MAX_CONTEXT_ITEMS: usize = 1024;
const MAX_CONTEXT_STRING: usize = 2048;

/// Bounded samples per section before the round-robin fitter reduces them.
const MAX_ANNOTATIONS: usize = 16;
const MAX_ANNOT_LINES: usize = 4;
const MAX_OUTLINE_ITEMS: usize = 128;
const MAX_OUTLINE_DEPTH: usize = 3;
const MAX_LINES: usize = 64;
const MAX_LINE_SPANS: usize = 8;
const MAX_LINKS: usize = 32;
const MAX_STRING: usize = 512;
const MAX_SPAN: usize = 128;
/// Default preview scale: the host can crop from a 1024 px long-side handle, and the handle
/// resolves through `resolve` to its page without exposing a path or document id.
const PREVIEW_LONG_SIDE: f32 = 1024.0;

/// Build the bounded, capability-filtered context for `page` (0-based) at `revision`.
///
/// Always present: `revision`, `page` (1-based), `width` and `height`. The rest are gated by
/// the granted capability codes: `annotations.read`, `outline.read`, `page.text`,
/// `links.resolve`, `page.preview`, `pdf.query` and `table.compute`.
pub fn context(doc: &Document, page: usize, revision: u64, caps: &[&str]) -> Value {
    let has = |cap: &str| caps.contains(&cap);
    let pages = doc.page_count();
    let valid = page < pages;
    let size = valid.then(|| doc.page_size(page).ok()).flatten();
    let (width, height) = positive_size(size);

    let mut out = Map::new();
    out.insert("revision".into(), Value::String(revision.to_string()));
    out.insert("page".into(), json!(page + 1));
    out.insert("width".into(), json!(width));
    out.insert("height".into(), json!(height));

    let links_granted = has("links.resolve");
    if has("annotations.read") {
        let annotations = if valid {
            annotations_json(doc, page, revision)
        } else {
            Vec::new()
        };
        out.insert("annotations".into(), Value::Array(annotations));
    }
    if has("outline.read") {
        let mut budget = MAX_OUTLINE_ITEMS;
        let outline = outline_json(doc, &doc.outline(), pages, revision, links_granted, 0, &mut budget);
        out.insert("outline".into(), Value::Array(outline));
    }
    if has("page.text") {
        let lines = if valid {
            lines_json(doc, page, revision)
        } else {
            Vec::new()
        };
        out.insert("lines".into(), Value::Array(lines));
    }
    if links_granted {
        out.insert("anchor".into(), anchor_json(doc, page, pages, revision, valid));
    }
    if has("page.preview") {
        out.insert("preview".into(), preview_json(doc, page, revision, size, valid));
    }
    if has("pdf.query") {
        out.insert("query".into(), crate::query::page(doc, page));
    }
    if has("table.compute") {
        out.insert("table".into(), crate::query::table(doc, page));
    }
    finalize(out)
}

/// Resolve a revision- and document-scoped opaque anchor (page, quote, preview handle or
/// annotation id) back to its 0-based page. Raw page numbers and tokens from another revision or
/// document are refused.
pub fn resolve(doc: &Document, revision: u64, anchor: &str) -> Option<usize> {
    let (_kind, page, _aux) = open_token(doc, revision, anchor.trim())?;
    Some(page)
}

fn finalize(out: Map<String, Value>) -> Value {
    let mut root = Value::Object(out);
    sanitize(&mut root);
    normalize_depth(&mut root, 0);
    fit_budget(&mut root);
    root
}

fn positive_size(size: Option<Size>) -> (f64, f64) {
    match size {
        Some(s) if s.w.is_finite() && s.h.is_finite() && s.w > 0.0 && s.h > 0.0 => {
            (num(s.w).clamp(0.01, 1_000_000.0), num(s.h).clamp(0.01, 1_000_000.0))
        }
        _ => (1.0, 1.0),
    }
}

// ---- Opaque tokens ----

fn mix64(mut x: u64) -> u64 {
    x = x.wrapping_add(0x9E37_79B9_7F4A_7C15);
    x = (x ^ (x >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x = (x ^ (x >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^ (x >> 31)
}

fn token_key(doc: &Document, revision: u64) -> u64 {
    mix64(doc.id() ^ mix64(revision ^ 0xA076_1D64_78BD_642F))
}

fn token_seed(kind: u8) -> Option<u64> {
    match kind {
        b'p' => Some(0xE703_7ED1_A0B4_28DB),
        b'q' => Some(0x8EBC_6AF0_9C88_C6E3),
        b'a' => Some(0x5899_65CC_7537_4CC3),
        b'v' => Some(0x1D8E_4E27_C47D_124F),
        _ => None,
    }
}

fn seal_token(doc: &Document, revision: u64, kind: u8, page: usize, aux: u32) -> String {
    let key = token_key(doc, revision);
    let payload = ((page as u64) << 32) | u64::from(aux);
    let seed = token_seed(kind).unwrap_or(0);
    let enc = payload ^ mix64(key ^ seed);
    let check = mix64(key ^ payload ^ 0xC2B2_AE3D_27D4_EB4F) as u32;
    format!("{}{:016x}{:08x}", kind as char, enc, check)
}

fn open_token(doc: &Document, revision: u64, token: &str) -> Option<(u8, usize, u32)> {
    let bytes = token.as_bytes();
    if bytes.len() != 25 || !token.is_ascii() {
        return None;
    }
    let kind = bytes[0];
    let seed = token_seed(kind)?;
    let hex = &token[1..];
    let enc = u64::from_str_radix(&hex[..16], 16).ok()?;
    let check = u32::from_str_radix(&hex[16..], 16).ok()?;
    let key = token_key(doc, revision);
    let payload = enc ^ mix64(key ^ seed);
    if (mix64(key ^ payload ^ 0xC2B2_AE3D_27D4_EB4F) as u32) != check {
        return None;
    }
    let page = (payload >> 32) as usize;
    let aux = payload as u32;
    (page < doc.page_count()).then_some((kind, page, aux))
}

fn quote_aux(text: &str, line: usize, word: usize) -> u32 {
    let mut h = 0xCBF2_9CE4_8422_2325u64;
    for byte in text.as_bytes() {
        h ^= u64::from(*byte);
        h = h.wrapping_mul(0x0000_0100_0000_01B3);
    }
    h ^= (line as u64).rotate_left(20) ^ (word as u64);
    mix64(h) as u32
}

// ---- Context sections ----

fn anchor_json(doc: &Document, page: usize, pages: usize, revision: u64, valid: bool) -> Value {
    let mut out = Map::new();
    if valid {
        out.insert("page".into(), Value::String(seal_token(doc, revision, b'p', page, 0)));
    }
    let mut links = Vec::new();
    if valid {
        for link in doc.links(page).into_iter().take(MAX_LINKS) {
            links.push(link_json(doc, &link.rect, &link.target, page, pages, revision));
        }
    }
    out.insert("links".into(), Value::Array(links));
    Value::Object(out)
}

fn link_json(doc: &Document, rect: &[f32; 4], target: &LinkTarget, page: usize, pages: usize, revision: u64) -> Value {
    let mut out = Map::new();
    out.insert("rect".into(), bounds_xywh(rect[0], rect[1], rect[2], rect[3]));
    match target {
        LinkTarget::Page { page: target_page, top } => {
            out.insert("kind".into(), Value::String("page".into()));
            insert_page_target(doc, &mut out, *target_page, pages, revision);
            if let Some(top) = top
                && top.is_finite()
            {
                out.insert("top".into(), json!(num(*top)));
            }
        }
        // URI actions can carry file: URLs, user information and private query
        // strings. The host may navigate; an extension only learns the kind.
        LinkTarget::Uri(_) => {
            out.insert("kind".into(), Value::String("uri".into()));
        }
        LinkTarget::Named(name) => {
            out.insert("kind".into(), Value::String("named".into()));
            out.insert("name".into(), Value::String(clean(name.as_pdf_name(), 64, false)));
            if let Some(target_page) = name.target_page(page, pages) {
                insert_page_target(doc, &mut out, target_page, pages, revision);
            }
        }
        LinkTarget::View3D { page: target_page, .. } => {
            out.insert("kind".into(), Value::String("view3d".into()));
            if let Some(target_page) = target_page {
                insert_page_target(doc, &mut out, *target_page, pages, revision);
            }
        }
        LinkTarget::GoToR { .. } => {
            out.insert("kind".into(), Value::String("goto_remote".into()));
        }
        LinkTarget::Media(_) => {
            out.insert("kind".into(), Value::String("media".into()));
        }
        LinkTarget::SetOcgState(_) => {
            out.insert("kind".into(), Value::String("ocg".into()));
        }
        LinkTarget::JavaScript(_) => {
            out.insert("kind".into(), Value::String("javascript".into()));
        }
        LinkTarget::SubmitForm { .. } => {
            out.insert("kind".into(), Value::String("submit_form".into()));
        }
        LinkTarget::Launch { .. } => {
            out.insert("kind".into(), Value::String("launch".into()));
        }
    }
    Value::Object(out)
}

fn insert_page_target(doc: &Document, out: &mut Map<String, Value>, page: usize, pages: usize, revision: u64) {
    if page < pages {
        out.insert("page".into(), json!(page + 1));
        out.insert("anchor".into(), Value::String(seal_token(doc, revision, b'p', page, 0)));
    }
}

fn annotations_json(doc: &Document, page: usize, revision: u64) -> Vec<Value> {
    doc.annots(page)
        .iter()
        .take(MAX_ANNOTATIONS)
        .map(|a| annotation_json(doc, page, revision, a))
        .collect()
}

fn annotation_json(doc: &Document, page: usize, revision: u64, a: &PageAnnot) -> Value {
    let mut out = Map::new();
    out.insert(
        "id".into(),
        Value::String(seal_token(doc, revision, b'a', page, a.index as u32)),
    );
    out.insert("subtype".into(), Value::String(clean(&a.subtype, 64, false)));
    out.insert("rect".into(), bounds_xywh(a.rect[0], a.rect[1], a.rect[2], a.rect[3]));
    if !a.lines.is_empty() {
        let lines: Vec<Value> = a
            .lines
            .iter()
            .take(MAX_ANNOT_LINES)
            .map(|r| bounds_xywh(r[0], r[1], r[2], r[3]))
            .collect();
        out.insert("lines".into(), Value::Array(lines));
    }
    if let Some(contents) = &a.contents {
        out.insert("text".into(), Value::String(clean(contents, MAX_STRING, false)));
    }
    if let Some(author) = &a.author {
        out.insert("author".into(), Value::String(clean(author, 64, false)));
    }
    if let Some(modified) = &a.modified {
        out.insert("modified".into(), Value::String(clean(modified, 64, false)));
    }
    if let Some(color) = a.color {
        out.insert("color".into(), json!(rgb(color)));
    }
    if let Some(reply) = a.reply_to {
        out.insert("replyTo".into(), json!(reply));
    }
    if let Some(state) = &a.state {
        out.insert("state".into(), Value::String(clean(state, 32, false)));
    }
    Value::Object(out)
}

fn lines_json(doc: &Document, page: usize, revision: u64) -> Vec<Value> {
    let Ok(tp) = doc.text_page(page) else { return Vec::new() };
    let Some(regions) = crate::query::widget_regions(doc, page) else {
        return Vec::new();
    };
    let mut out = Vec::new();
    for (line_index, line) in tp.lines.iter().enumerate().take(MAX_LINES) {
        if regions.iter().any(|r| r.intersects(&line.bbox)) {
            continue;
        }
        let text = clean(&tp.text_range(line.chars.clone()), MAX_STRING, false);
        if text.trim().is_empty() {
            continue;
        }
        let mut item = Map::new();
        item.insert("text".into(), Value::String(text.clone()));
        item.insert("rect".into(), rect_xywh(line.bbox));
        item.insert(
            "anchor".into(),
            Value::String(seal_token(doc, revision, b'q', page, quote_aux(&text, line_index, 0))),
        );
        let mut spans = Vec::new();
        for (span_index, word_index) in line.words.clone().enumerate().take(MAX_LINE_SPANS) {
            let Some(word) = tp.words.get(word_index) else { continue };
            let span = clean(&tp.text_range(word.chars.clone()), MAX_SPAN, false);
            if span.trim().is_empty() {
                continue;
            }
            let aux = quote_aux(&span, line_index, span_index + 1);
            let mut entry = Map::new();
            entry.insert("text".into(), Value::String(span));
            entry.insert("rect".into(), rect_xywh(word.bbox));
            entry.insert(
                "anchor".into(),
                Value::String(seal_token(doc, revision, b'q', page, aux)),
            );
            spans.push(Value::Object(entry));
        }
        if !spans.is_empty() {
            item.insert("spans".into(), Value::Array(spans));
        }
        out.push(Value::Object(item));
    }
    out
}

fn outline_json(
    doc: &Document,
    items: &[OutlineItem],
    pages: usize,
    revision: u64,
    links: bool,
    depth: usize,
    budget: &mut usize,
) -> Vec<Value> {
    let mut out = Vec::new();
    for item in items {
        if *budget == 0 {
            break;
        }
        *budget -= 1;
        let mut entry = Map::new();
        entry.insert("title".into(), Value::String(clean(&item.title, MAX_STRING, false)));
        if let Some(page) = item.page.filter(|p| *p < pages) {
            entry.insert("page".into(), json!(page + 1));
            if links {
                entry.insert("anchor".into(), Value::String(seal_token(doc, revision, b'p', page, 0)));
            }
        }
        if let Some(top) = item.top.filter(|v| v.is_finite()) {
            entry.insert("top".into(), json!(num(top)));
        }
        if depth + 1 < MAX_OUTLINE_DEPTH && !item.children.is_empty() && *budget > 0 {
            let children = outline_json(doc, &item.children, pages, revision, links, depth + 1, budget);
            if !children.is_empty() {
                entry.insert("children".into(), Value::Array(children));
            }
        }
        out.push(Value::Object(entry));
    }
    out
}

fn preview_json(doc: &Document, page: usize, revision: u64, size: Option<Size>, valid: bool) -> Value {
    let mut out = Map::new();
    if valid {
        out.insert("handle".into(), Value::String(seal_token(doc, revision, b'v', page, 0)));
    }
    if let Some(size) = size.filter(|s| s.w.is_finite() && s.h.is_finite() && s.w > 0.0 && s.h > 0.0) {
        let longest = size.w.max(size.h);
        let scale = (PREVIEW_LONG_SIDE / longest).clamp(0.0001, 1_000_000.0);
        let width = (size.w * scale).ceil().clamp(1.0, 1_000_000.0);
        let height = (size.h * scale).ceil().clamp(1.0, 1_000_000.0);
        out.insert("width".into(), json!(width.round() as u64));
        out.insert("height".into(), json!(height.round() as u64));
        out.insert("scale".into(), json!(round2(f64::from(scale))));
        out.insert("dpi".into(), json!(round2(f64::from(scale) * 72.0)));
        out.insert("rect".into(), bounds_xywh(0.0, 0.0, size.w, size.h));
    } else {
        out.insert("width".into(), json!(0));
        out.insert("height".into(), json!(0));
        out.insert("scale".into(), json!(0.0));
        out.insert("dpi".into(), json!(0.0));
        out.insert("rect".into(), json!([0.0, 0.0, 0.0, 0.0]));
    }
    Value::Object(out)
}

// ---- Geometry and strings ----

fn bounds_xywh(x0: f32, y0: f32, x1: f32, y1: f32) -> Value {
    let x = num(x0);
    let y = num(y0);
    let w = round2((num(x1) - x).max(0.0));
    let h = round2((num(y1) - y).max(0.0));
    json!([x, y, w, h])
}

fn rect_xywh(r: reader_core::Rect) -> Value {
    bounds_xywh(r.x0, r.y0, r.x1, r.y1)
}

fn round2(v: f64) -> f64 {
    if v.is_finite() {
        (v * 100.0).round() / 100.0
    } else {
        0.0
    }
}

fn num(v: f32) -> f64 {
    round2(f64::from(v))
}

fn rgb(c: [f32; 3]) -> u32 {
    let channel = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u32;
    (channel(c[0]) << 16) | (channel(c[1]) << 8) | channel(c[2])
}

/// Remove characters the protocol rejects and bound the UTF-8 length, keeping whole characters.
fn clean(input: &str, max_bytes: usize, keep_layout: bool) -> String {
    let mut out = String::new();
    for c in input.chars() {
        if forbidden(c, keep_layout) {
            continue;
        }
        if out.len() + c.len_utf8() > max_bytes {
            break;
        }
        out.push(c);
    }
    out
}

fn forbidden(c: char, layout: bool) -> bool {
    if layout && matches!(c, '\n' | '\r' | '\t') {
        return false;
    }
    matches!(
        c as u32,
        0x00..=0x1F
            | 0x7F..=0x9F
            | 0x061C
            | 0x180E
            | 0x200B..=0x200F
            | 0x2028..=0x202E
            | 0x2060..=0x206F
            | 0xFEFF
    ) || (!layout && matches!(c, '\n' | '\r' | '\t'))
}

fn sanitize(value: &mut Value) {
    match value {
        Value::Null | Value::Bool(_) => {}
        Value::Number(number) => {
            if !number.as_f64().is_some_and(f64::is_finite) {
                *value = Value::Null;
            }
        }
        Value::String(text) => *text = clean(text, MAX_CONTEXT_STRING, true),
        Value::Array(items) => {
            if items.len() > MAX_CONTEXT_ITEMS {
                items.truncate(MAX_CONTEXT_ITEMS);
            }
            for item in items.iter_mut() {
                sanitize(item);
            }
        }
        Value::Object(map) => {
            map.retain(|key, _| !key.is_empty() && key.len() <= 64 && key.chars().all(|c| !forbidden(c, false)));
            if map.len() > MAX_CONTEXT_ITEMS {
                let extra: Vec<String> = map.keys().skip(MAX_CONTEXT_ITEMS).cloned().collect();
                for key in extra {
                    map.remove(&key);
                }
            }
            for item in map.values_mut() {
                sanitize(item);
            }
        }
    }
}

fn normalize_depth(value: &mut Value, depth: usize) {
    match value {
        Value::Array(items) => {
            if depth >= MAX_CONTEXT_DEPTH {
                items.clear();
                return;
            }
            for item in items.iter_mut() {
                normalize_depth(item, depth + 1);
            }
        }
        Value::Object(map) => {
            if depth >= MAX_CONTEXT_DEPTH {
                map.clear();
                return;
            }
            for item in map.values_mut() {
                normalize_depth(item, depth + 1);
            }
        }
        _ => {}
    }
}

// ---- Context budget fitting ----

fn protocol_cost(value: &Value) -> usize {
    match value {
        Value::Null | Value::Bool(_) => 4,
        Value::Number(_) => 24,
        Value::String(text) => text.len(),
        Value::Array(items) => items
            .iter()
            .fold(2usize, |cost, item| cost.saturating_add(protocol_cost(item))),
        Value::Object(map) => map.iter().fold(2usize, |cost, (key, item)| {
            cost.saturating_add(key.len()).saturating_add(protocol_cost(item))
        }),
    }
}

/// Fixed-shape tuples (rects, vertex pairs, numeric lists) are never trimmed; only collections
/// of records or texts are.
fn trimmable_array(items: &[Value]) -> bool {
    !items.iter().all(Value::is_number)
}

fn max_array_len(value: &Value) -> usize {
    match value {
        Value::Array(items) => {
            let own = if trimmable_array(items) { items.len() } else { 0 };
            items.iter().fold(own, |max, item| max.max(max_array_len(item)))
        }
        Value::Object(map) => map.values().fold(0, |max, item| max.max(max_array_len(item))),
        _ => 0,
    }
}

/// Cost after every array removes `rounds` trailing items, never below `min_len`, in every pass.
fn trimmed_cost(value: &Value, min_len: usize, rounds: usize) -> usize {
    match value {
        Value::Null | Value::Bool(_) => 4,
        Value::Number(_) => 24,
        Value::String(text) => text.len(),
        Value::Array(items) => {
            let keep = if trimmable_array(items) {
                items.len().saturating_sub(rounds).max(min_len).min(items.len())
            } else {
                items.len()
            };
            items[..keep].iter().fold(2usize, |cost, item| {
                cost.saturating_add(trimmed_cost(item, min_len, rounds))
            })
        }
        Value::Object(map) => map.iter().fold(2usize, |cost, (key, item)| {
            cost.saturating_add(key.len())
                .saturating_add(trimmed_cost(item, min_len, rounds))
        }),
    }
}

fn apply_trim(value: &mut Value, min_len: usize, rounds: usize) {
    match value {
        Value::Array(items) => {
            if trimmable_array(items) {
                let keep = items.len().saturating_sub(rounds).max(min_len).min(items.len());
                items.truncate(keep);
            }
            for item in items.iter_mut() {
                apply_trim(item, min_len, rounds);
            }
        }
        Value::Object(map) => {
            for item in map.values_mut() {
                apply_trim(item, min_len, rounds);
            }
        }
        _ => {}
    }
}

fn fit_rounds(root: &Value, min_len: usize, max_len: usize, budget: usize) -> Option<usize> {
    if trimmed_cost(root, min_len, max_len) > budget {
        return None;
    }
    let (mut lo, mut hi) = (0, max_len);
    while lo < hi {
        let mid = lo + (hi - lo) / 2;
        if trimmed_cost(root, min_len, mid) <= budget {
            hi = mid;
        } else {
            lo = mid + 1;
        }
    }
    Some(lo)
}

/// Shrink arrays round-robin: first pass keeps every non-empty array at least one item, so all
/// fields stay represented; only if that still exceeds the budget may arrays be emptied.
fn fit_budget(root: &mut Value) {
    if protocol_cost(root) <= MAX_CONTEXT_BYTES {
        return;
    }
    let max_len = max_array_len(root);
    if let Some(rounds) = fit_rounds(root, 1, max_len, MAX_CONTEXT_BYTES) {
        apply_trim(root, 1, rounds);
        if protocol_cost(root) <= MAX_CONTEXT_BYTES {
            return;
        }
    } else {
        apply_trim(root, 1, max_len);
    }
    let max_len = max_array_len(root);
    if let Some(rounds) = fit_rounds(root, 0, max_len, MAX_CONTEXT_BYTES) {
        apply_trim(root, 0, rounds);
    } else {
        apply_trim(root, 0, max_len);
    }
}
