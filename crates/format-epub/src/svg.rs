//! SVG size probing, single-image cover extraction, and vector/raster command emission.

use crate::budget::{CancelFn, Limits};
use crate::container::resolve_href;
use crate::error::{Error, Result};
use crate::image::{decode_data_uri, decode_raster};
use crate::sanitize::{parse_xml, sanitize_xml};
use crate::style::{parse_color, parse_declarations};
use crate::types::{Color, DrawCmd, FillRule, LineCap, LineJoin, Paint, Rect, StrokeStyle};
#[cfg(feature = "svg")]
use crate::types::{Gradient, GradientStop};
use kurbo::{Affine, BezPath};
use std::sync::Arc;

/// Intrinsic or viewBox dimensions of an SVG document in CSS pixels.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SvgSize {
    pub width: f32,
    pub height: f32,
}

#[derive(Clone, Copy, Debug)]
struct ViewBox {
    x: f32,
    y: f32,
    w: f32,
    h: f32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Align {
    None,
    XMinYMin,
    XMidYMin,
    XMaxYMin,
    XMinYMid,
    XMidYMid,
    XMaxYMid,
    XMinYMax,
    XMidYMax,
    XMaxYMax,
}

#[derive(Clone, Copy, Debug)]
struct PreserveAspect {
    align: Align,
    slice: bool,
}

impl Default for PreserveAspect {
    fn default() -> Self {
        Self {
            align: Align::XMidYMid,
            slice: false,
        }
    }
}

#[derive(Clone, Copy, Debug)]
struct SvgLen {
    value: f32,
    percent: bool,
}

#[derive(Clone, Copy, Debug, Default)]
struct RootAttrs {
    view_box: Option<ViewBox>,
    width: Option<SvgLen>,
    height: Option<SvgLen>,
    preserve_aspect_ratio: PreserveAspect,
}

/// Extract the intrinsic SVG size from the root element's viewBox or absolute width/height.
pub fn probe_svg_size(xml: &str) -> Option<SvgSize> {
    let attrs = root_attrs_from_doc(xml).or_else(|| scan_root_attrs(xml))?;
    size_from_attrs(&attrs)
}

fn size_from_attrs(attrs: &RootAttrs) -> Option<SvgSize> {
    let vb = attrs.view_box;
    let w = attrs.width.filter(|l| !l.percent).map(|l| l.value);
    let h = attrs.height.filter(|l| !l.percent).map(|l| l.value);
    let size = match (vb, w, h) {
        (Some(_), Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w, h),
        (Some(vb), Some(w), None) if w > 0.0 => (w, vb.h * w / vb.w),
        (Some(vb), None, Some(h)) if h > 0.0 => (vb.w * h / vb.h, h),
        (Some(vb), None, None) => (vb.w, vb.h),
        (None, Some(w), Some(h)) if w > 0.0 && h > 0.0 => (w, h),
        _ => return None,
    };
    let (width, height) = size;
    if width.is_finite() && height.is_finite() && width > 0.0 && height > 0.0 {
        Some(SvgSize { width, height })
    } else {
        None
    }
}

fn attrs_from_svg_node(node: roxmltree::Node<'_, '_>) -> RootAttrs {
    RootAttrs {
        view_box: node
            .attribute("viewBox")
            .or_else(|| node.attribute("viewbox"))
            .and_then(parse_viewbox),
        width: node.attribute("width").and_then(parse_svg_len),
        height: node.attribute("height").and_then(parse_svg_len),
        preserve_aspect_ratio: parse_preserve_aspect_ratio(node.attribute("preserveAspectRatio")),
    }
}

fn find_svg_root<'a, 'i>(doc: &'a roxmltree::Document<'i>) -> Option<roxmltree::Node<'a, 'i>> {
    let root = doc.root_element();
    if root.tag_name().name().eq_ignore_ascii_case("svg") {
        Some(root)
    } else {
        root.descendants()
            .find(|n| n.is_element() && n.tag_name().name().eq_ignore_ascii_case("svg"))
    }
}

fn root_attrs_from_doc(xml: &str) -> Option<RootAttrs> {
    let opts = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 200_000,
        entity_resolver: None,
    };
    let doc = roxmltree::Document::parse_with_options(xml, opts).ok()?;
    let svg = find_svg_root(&doc)?;
    Some(attrs_from_svg_node(svg))
}

fn parse_viewbox(s: &str) -> Option<ViewBox> {
    let nums = scan_numbers(s, 4);
    if nums.len() != 4 {
        return None;
    }
    let x = nums[0] as f32;
    let y = nums[1] as f32;
    let w = nums[2] as f32;
    let h = nums[3] as f32;
    if x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
        Some(ViewBox { x, y, w, h })
    } else {
        None
    }
}

fn parse_preserve_aspect_ratio(value: Option<&str>) -> PreserveAspect {
    let Some(value) = value else {
        return PreserveAspect::default();
    };
    let mut par = PreserveAspect::default();
    let mut seen_align = false;
    for token in value.split_ascii_whitespace() {
        let low = token.to_ascii_lowercase();
        if low == "defer" {
            continue;
        }
        if !seen_align {
            let align = match low.as_str() {
                "none" => Align::None,
                "xminymin" => Align::XMinYMin,
                "xmidymin" => Align::XMidYMin,
                "xmaxymin" => Align::XMaxYMin,
                "xminymid" => Align::XMinYMid,
                "xmidymid" => Align::XMidYMid,
                "xmaxymid" => Align::XMaxYMid,
                "xminymax" => Align::XMinYMax,
                "xmidymax" => Align::XMidYMax,
                "xmaxymax" => Align::XMaxYMax,
                _ => continue,
            };
            par.align = align;
            seen_align = true;
        } else if low == "slice" {
            par.slice = true;
        } else if low == "meet" {
            par.slice = false;
        }
    }
    par
}

fn parse_svg_len(s: &str) -> Option<SvgLen> {
    let (value, end) = scan_number(s, 0)?;
    let rest = s.get(end..)?.trim();
    if rest.starts_with('%') {
        if rest.len() == 1 {
            let v = value as f32;
            return if v.is_finite() {
                Some(SvgLen {
                    value: v,
                    percent: true,
                })
            } else {
                None
            };
        }
        return None;
    }
    let unit = rest.to_ascii_lowercase();
    let factor = match unit.as_str() {
        "" | "px" => 1.0,
        "pt" => 4.0 / 3.0,
        "pc" => 16.0,
        "in" => 96.0,
        "cm" => 96.0 / 2.54,
        "mm" => 96.0 / 25.4,
        "q" => 96.0 / 101.6,
        _ => return None,
    };
    let v = (value * factor) as f32;
    if v.is_finite() {
        Some(SvgLen {
            value: v,
            percent: false,
        })
    } else {
        None
    }
}

fn scan_number(s: &str, start: usize) -> Option<(f64, usize)> {
    let bytes = s.as_bytes();
    let mut i = start;
    while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
        i += 1;
    }
    let begin = i;
    if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
        i += 1;
    }
    let mut digits = false;
    while i < bytes.len() && bytes[i].is_ascii_digit() {
        i += 1;
        digits = true;
    }
    if i < bytes.len() && bytes[i] == b'.' {
        i += 1;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
            digits = true;
        }
    }
    if !digits {
        return None;
    }
    if i < bytes.len() && (bytes[i] == b'e' || bytes[i] == b'E') {
        let save = i;
        i += 1;
        if i < bytes.len() && (bytes[i] == b'+' || bytes[i] == b'-') {
            i += 1;
        }
        let exp_start = i;
        while i < bytes.len() && bytes[i].is_ascii_digit() {
            i += 1;
        }
        if i == exp_start {
            i = save;
        }
    }
    let value: f64 = s.get(begin..i)?.parse().ok()?;
    if value.is_finite() {
        Some((value, i))
    } else {
        None
    }
}

fn scan_numbers(s: &str, max: usize) -> Vec<f64> {
    let mut out = Vec::new();
    let mut i = 0usize;
    let bytes = s.as_bytes();
    while i < bytes.len() && out.len() < max {
        if let Some((value, next)) = scan_number(s, i) {
            out.push(value);
            i = next;
        } else {
            while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
                i += 1;
            }
            if i < bytes.len() && scan_number(s, i).is_none() {
                break;
            }
        }
    }
    out
}

fn find_bytes(bytes: &[u8], from: usize, needle: &[u8]) -> Option<usize> {
    if needle.is_empty() || from > bytes.len() || needle.len() > bytes.len() - from {
        return None;
    }
    let slice = bytes.get(from..)?;
    slice
        .windows(needle.len())
        .position(|w| w == needle)
        .map(|p| from + p)
}

fn skip_bang(bytes: &[u8], mut i: usize) -> usize {
    let mut bracket = 0i32;
    let mut quote = 0u8;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
            i += 1;
            continue;
        }
        if b == b'"' || b == 39 {
            quote = b;
            i += 1;
            continue;
        }
        if b == b'[' {
            bracket += 1;
        } else if b == b']' && bracket > 0 {
            bracket -= 1;
        } else if b == b'>' && bracket == 0 {
            return i + 1;
        }
        i += 1;
    }
    bytes.len()
}

fn find_tag_end(bytes: &[u8], start: usize) -> Option<usize> {
    let mut i = start;
    let mut quote = 0u8;
    while i < bytes.len() {
        let b = bytes[i];
        if quote != 0 {
            if b == quote {
                quote = 0;
            }
        } else if b == b'"' || b == 39 {
            quote = b;
        } else if b == b'>' {
            return Some(i);
        }
        i += 1;
    }
    None
}

fn scan_root_attrs(xml: &str) -> Option<RootAttrs> {
    let bytes = xml.as_bytes();
    let mut i = 0usize;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        i = 3;
    }
    loop {
        while i < bytes.len() && bytes[i] != b'<' {
            i += 1;
        }
        if i >= bytes.len() {
            return None;
        }
        let rest = bytes.get(i..)?;
        if rest.starts_with(b"<?") {
            i = find_bytes(bytes, i + 2, b"?>")
                .map(|p| p + 2)
                .unwrap_or(bytes.len());
            continue;
        }
        if rest.starts_with(b"<!--") {
            i = find_bytes(bytes, i + 4, b"-->")
                .map(|p| p + 3)
                .unwrap_or(bytes.len());
            continue;
        }
        if rest.starts_with(b"<!") {
            i = skip_bang(bytes, i + 2);
            continue;
        }
        if rest.starts_with(b"</") {
            i = find_bytes(bytes, i + 2, b">")
                .map(|p| p + 1)
                .unwrap_or(bytes.len());
            continue;
        }
        break;
    }
    let start = i + 1;
    let end = find_tag_end(bytes, start)?;
    let tag = xml.get(start..end)?;
    let tb = tag.as_bytes();
    let mut j = 0usize;
    while j < tb.len() && tb[j].is_ascii_whitespace() {
        j += 1;
    }
    let name_start = j;
    while j < tb.len() && !tb[j].is_ascii_whitespace() && tb[j] != b'/' {
        j += 1;
    }
    let root_name = tag.get(name_start..j)?;
    let root_local = root_name.rsplit(':').next().unwrap_or(root_name);
    if !root_local.eq_ignore_ascii_case("svg") {
        return None;
    }
    let mut attrs = RootAttrs::default();
    while j < tb.len() {
        while j < tb.len() && (tb[j].is_ascii_whitespace() || tb[j] == b'/') {
            j += 1;
        }
        if j >= tb.len() {
            break;
        }
        let attr_start = j;
        while j < tb.len() && !tb[j].is_ascii_whitespace() && tb[j] != b'=' && tb[j] != b'/' {
            j += 1;
        }
        let attr_name = tag.get(attr_start..j)?;
        while j < tb.len() && tb[j].is_ascii_whitespace() {
            j += 1;
        }
        if tb.get(j) != Some(&b'=') {
            if j == attr_start {
                j += 1;
            }
            continue;
        }
        j += 1;
        while j < tb.len() && tb[j].is_ascii_whitespace() {
            j += 1;
        }
        let quote = *tb.get(j)?;
        let value = if quote == b'"' || quote == 39 {
            j += 1;
            let vstart = j;
            while j < tb.len() && tb[j] != quote {
                j += 1;
            }
            let v = tag.get(vstart..j)?;
            if j < tb.len() {
                j += 1;
            }
            v
        } else {
            let vstart = j;
            while j < tb.len() && !tb[j].is_ascii_whitespace() {
                j += 1;
            }
            tag.get(vstart..j)?
        };
        if attr_name.eq_ignore_ascii_case("viewBox") {
            attrs.view_box = parse_viewbox(value);
        } else if attr_name.eq_ignore_ascii_case("width") {
            attrs.width = parse_svg_len(value);
        } else if attr_name.eq_ignore_ascii_case("height") {
            attrs.height = parse_svg_len(value);
        } else if attr_name.eq_ignore_ascii_case("preserveAspectRatio") {
            attrs.preserve_aspect_ratio = parse_preserve_aspect_ratio(Some(value));
        }
    }
    Some(attrs)
}

fn href_attr<'a, 'i: 'a>(node: roxmltree::Node<'a, 'i>) -> Option<&'a str> {
    let mut fallback = None;
    for attr in node.attributes() {
        if attr.name() == "href" {
            if attr.namespace().is_none() {
                return Some(attr.value());
            }
            if fallback.is_none() {
                fallback = Some(attr.value());
            }
        }
    }
    fallback
}

fn is_non_rendered_tag(lower: &str) -> bool {
    matches!(
        lower,
        "defs"
            | "clippath"
            | "mask"
            | "pattern"
            | "lineargradient"
            | "radialgradient"
            | "filter"
            | "symbol"
            | "marker"
            | "style"
            | "title"
            | "desc"
            | "metadata"
            | "script"
            | "text"
            | "tspan"
            | "textpath"
            | "foreignobject"
            | "use"
            | "animate"
            | "animatetransform"
            | "animatemotion"
            | "set"
    )
}

#[allow(dead_code)]
fn node_hidden(node: roxmltree::Node<'_, '_>) -> bool {
    if node
        .attribute("display")
        .is_some_and(|v| v.trim().eq_ignore_ascii_case("none"))
    {
        return true;
    }
    if node.attribute("visibility").is_some_and(|v| {
        let v = v.trim();
        v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse")
    }) {
        return true;
    }
    if let Some(style) = node.attribute("style") {
        for d in parse_declarations(style) {
            if d.name == "display" && d.value.trim().eq_ignore_ascii_case("none") {
                return true;
            }
            if d.name == "visibility"
                && (d.value.trim().eq_ignore_ascii_case("hidden")
                    || d.value.trim().eq_ignore_ascii_case("collapse"))
            {
                return true;
            }
        }
    }
    false
}

#[allow(dead_code)]
fn scan_single_image<'a, 'i>(
    node: roxmltree::Node<'a, 'i>,
    images: &mut usize,
    href: &mut Option<&'a str>,
    other: &mut bool,
    depth: u32,
) {
    if depth > 64 {
        *other = true;
        return;
    }
    for child in node.children().filter(|n| n.is_element()) {
        let name = child.tag_name().name().to_ascii_lowercase();
        if is_non_rendered_tag(&name) || node_hidden(child) {
            continue;
        }
        match name.as_str() {
            "image" => {
                *images += 1;
                if href.is_none() {
                    *href = href_attr(child);
                }
                if *images > 1 {
                    *other = true;
                }
            }
            "g" | "a" | "svg" | "switch" => {
                scan_single_image(child, images, href, other, depth + 1)
            }
            "path" | "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "text"
            | "tspan" | "textpath" | "foreignobject" | "use" => *other = true,
            _ => {}
        }
    }
}

fn data_uri_like(value: &str) -> bool {
    value
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
}

#[allow(dead_code)]
fn parse_doc_raw(xml: &str) -> Option<roxmltree::Document<'_>> {
    let opts = roxmltree::ParsingOptions {
        allow_dtd: false,
        nodes_limit: 200_000,
        entity_resolver: None,
    };
    roxmltree::Document::parse_with_options(xml, opts).ok()
}

/// If the SVG only wraps one visible image element, return its resolved href and optional size.
#[allow(dead_code)]
pub fn extract_single_svg_image(
    xml: &str,
    base_path: &str,
) -> Option<(String, Option<(f32, f32)>)> {
    if let Some(doc) = parse_doc_raw(xml) {
        return extract_from_doc(&doc, base_path);
    }
    let cleaned = sanitize_xml(xml.as_bytes(), &Limits::default(), None).ok()?;
    let doc = parse_doc_raw(&cleaned)?;
    extract_from_doc(&doc, base_path)
}

#[allow(dead_code)]
fn extract_from_doc(
    doc: &roxmltree::Document<'_>,
    base_path: &str,
) -> Option<(String, Option<(f32, f32)>)> {
    let svg = find_svg_root(doc)?;
    let mut images = 0usize;
    let mut href: Option<&str> = None;
    let mut other = false;
    scan_single_image(svg, &mut images, &mut href, &mut other, 0);
    if other || images != 1 {
        return None;
    }
    let raw = href?;
    let raw = raw.trim();
    if raw.is_empty() || raw.starts_with('#') {
        return None;
    }
    let resolved = if data_uri_like(raw) {
        raw.to_string()
    } else {
        resolve_href(base_path, raw)?.0
    };
    let attrs = attrs_from_svg_node(svg);
    let size = size_from_attrs(&attrs).map(|s| (s.width, s.height));
    Some((resolved, size))
}

fn align_factors_xy(align: Align) -> (f64, f64) {
    let x = match align {
        Align::None | Align::XMinYMin | Align::XMinYMid | Align::XMinYMax => 0.0,
        Align::XMidYMin | Align::XMidYMid | Align::XMidYMax => 0.5,
        Align::XMaxYMin | Align::XMaxYMid | Align::XMaxYMax => 1.0,
    };
    let y = match align {
        Align::None | Align::XMinYMin | Align::XMidYMin | Align::XMaxYMin => 0.0,
        Align::XMinYMid | Align::XMidYMid | Align::XMaxYMid => 0.5,
        Align::XMinYMax | Align::XMidYMax | Align::XMaxYMax => 1.0,
    };
    (x, y)
}

fn fit_affine(src: ViewBox, target: Rect, par: PreserveAspect) -> Affine {
    let tx = f64::from(target.x0);
    let ty = f64::from(target.y0);
    let tw = f64::from(target.width());
    let th = f64::from(target.height());
    let sw = f64::from(src.w);
    let sh = f64::from(src.h);
    if !(sw > 0.0
        && sh > 0.0
        && tw > 0.0
        && th > 0.0
        && sw.is_finite()
        && sh.is_finite()
        && tw.is_finite()
        && th.is_finite())
    {
        return Affine::IDENTITY;
    }
    let sx = tw / sw;
    let sy = th / sh;
    if par.align == Align::None {
        let e = tx - f64::from(src.x) * sx;
        let f = ty - f64::from(src.y) * sy;
        return Affine::new([sx, 0.0, 0.0, sy, e, f]);
    }
    let s = if par.slice { sx.max(sy) } else { sx.min(sy) };
    let (fx, fy) = align_factors_xy(par.align);
    let off_x = (tw - sw * s) * fx;
    let off_y = (th - sh * s) * fy;
    let e = tx + off_x - f64::from(src.x) * s;
    let f = ty + off_y - f64::from(src.y) * s;
    Affine::new([s, 0.0, 0.0, s, e, f])
}

fn transform_rect(a: Affine, x: f32, y: f32, w: f32, h: f32) -> Rect {
    if !(x.is_finite() && y.is_finite() && w.is_finite() && h.is_finite()) || w <= 0.0 || h <= 0.0 {
        return Rect::default();
    }
    let x0 = f64::from(x);
    let y0 = f64::from(y);
    let x1 = x0 + f64::from(w);
    let y1 = y0 + f64::from(h);
    let p0 = a * kurbo::Point::new(x0, y0);
    let p1 = a * kurbo::Point::new(x1, y0);
    let p2 = a * kurbo::Point::new(x1, y1);
    let p3 = a * kurbo::Point::new(x0, y1);
    let min_x = p0.x.min(p1.x).min(p2.x).min(p3.x);
    let max_x = p0.x.max(p1.x).max(p2.x).max(p3.x);
    let min_y = p0.y.min(p1.y).min(p2.y).min(p3.y);
    let max_y = p0.y.max(p1.y).max(p2.y).max(p3.y);
    if min_x.is_finite() && max_x.is_finite() && min_y.is_finite() && max_y.is_finite() {
        Rect::new(min_x as f32, min_y as f32, max_x as f32, max_y as f32)
    } else {
        Rect::default()
    }
}

fn page_hint(rect: Rect) -> u32 {
    rect.width().max(rect.height()).ceil().clamp(1.0, 16384.0) as u32
}

fn parse_length_with_basis(s: &str, basis: f32) -> Option<f32> {
    let len = parse_svg_len(s)?;
    let value = if len.percent {
        basis * len.value / 100.0
    } else {
        len.value
    };
    if value.is_finite() { Some(value) } else { None }
}

fn parse_opacity_str(s: &str) -> f32 {
    let text = s.trim();
    let Some((value, end)) = scan_number(text, 0) else {
        return 1.0;
    };
    let rest = text.get(end..).unwrap_or("").trim();
    let v = if rest.starts_with('%') {
        value / 100.0
    } else {
        value
    };
    if v.is_finite() {
        v.clamp(0.0, 1.0) as f32
    } else {
        1.0
    }
}

#[cfg(feature = "svg")]
use rustc_hash::FxHashSet;
#[cfg(feature = "svg")]
use std::collections::HashMap;
#[cfg(feature = "svg")]
use std::sync::atomic::{AtomicUsize, Ordering};

/// Render SVG to drawing commands within `target`.
pub fn render_svg(
    xml: &str,
    base_path: &str,
    target: Rect,
    is_cover: bool,
    limits: &Limits,
    load_bytes: &dyn Fn(&str) -> Option<Vec<u8>>,
    cancel: Option<CancelFn<'_>>,
) -> Result<(Vec<DrawCmd>, Vec<Rect>)> {
    if let Some(f) = cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    if !target.is_finite() || target.is_empty() {
        return Ok((Vec::new(), Vec::new()));
    }
    let clean = sanitize_xml(xml.as_bytes(), limits, cancel)?;
    #[cfg(feature = "svg")]
    {
        if let Some(result) = try_render_usvg(
            &clean, base_path, target, is_cover, limits, load_bytes, cancel,
        )? {
            return Ok(result);
        }
    }
    render_svg_lite(
        &clean, base_path, target, is_cover, limits, load_bytes, cancel,
    )
}

#[cfg(feature = "svg")]
const MAX_NESTED_SVGS: usize = 16;

#[cfg(feature = "svg")]
fn raster_image_kind(data: Arc<Vec<u8>>) -> Option<usvg::ImageKind> {
    let b = data.as_slice();
    if b.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        Some(usvg::ImageKind::PNG(data))
    } else if b.starts_with(&[0xFF, 0xD8]) {
        Some(usvg::ImageKind::JPEG(data))
    } else if b.starts_with(b"GIF87a") || b.starts_with(b"GIF89a") {
        Some(usvg::ImageKind::GIF(data))
    } else if b.len() >= 12 && b.starts_with(b"RIFF") && b.get(8..12) == Some(&b"WEBP"[..]) {
        Some(usvg::ImageKind::WEBP(data))
    } else {
        None
    }
}

#[cfg(feature = "svg")]
fn sanitized_svg_kind(
    data: &[u8],
    limits: &Limits,
    nested_svgs: &Arc<AtomicUsize>,
) -> Option<usvg::ImageKind> {
    if nested_svgs
        .try_update(Ordering::Relaxed, Ordering::Relaxed, |count| {
            (count < MAX_NESTED_SVGS).then_some(count + 1)
        })
        .is_err()
    {
        return None;
    }
    let clean = sanitize_xml(data, limits, None).ok()?;
    let doc = parse_xml(&clean, limits).ok()?;
    let defaults = usvg::Options::default();
    let default_size = usvg::Size::from_wh(300.0, 150.0).unwrap_or(defaults.default_size);
    let opt = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data: Box::new(
                |_mime: &str, data: Arc<Vec<u8>>, _opts: &usvg::Options| -> Option<usvg::ImageKind> {
                    raster_image_kind(data)
                },
            ),
            resolve_string: Box::new(
                |_href: &str, _opts: &usvg::Options| -> Option<usvg::ImageKind> { None },
            ),
        },
        max_depth: u32::try_from(limits.max_xml_depth)
            .unwrap_or(128)
            .clamp(1, 256),
        default_size,
        ..defaults
    };
    usvg::Tree::from_xmltree(&doc, &opt)
        .ok()
        .map(usvg::ImageKind::SVG)
}

#[cfg(feature = "svg")]
fn usvg_affine(t: usvg::Transform) -> Affine {
    Affine::new([
        f64::from(t.sx),
        f64::from(t.ky),
        f64::from(t.kx),
        f64::from(t.sy),
        f64::from(t.tx),
        f64::from(t.ty),
    ])
}

#[cfg(feature = "svg")]
fn tiny_path_to_bez(data: &usvg::tiny_skia_path::Path) -> BezPath {
    let mut out = BezPath::new();
    for seg in data.segments() {
        match seg {
            usvg::tiny_skia_path::PathSegment::MoveTo(p) => {
                out.move_to((f64::from(p.x), f64::from(p.y)));
            }
            usvg::tiny_skia_path::PathSegment::LineTo(p) => {
                out.line_to((f64::from(p.x), f64::from(p.y)));
            }
            usvg::tiny_skia_path::PathSegment::QuadTo(c, p) => {
                out.quad_to(
                    (f64::from(c.x), f64::from(c.y)),
                    (f64::from(p.x), f64::from(p.y)),
                );
            }
            usvg::tiny_skia_path::PathSegment::CubicTo(c1, c2, p) => {
                out.curve_to(
                    (f64::from(c1.x), f64::from(c1.y)),
                    (f64::from(c2.x), f64::from(c2.y)),
                    (f64::from(p.x), f64::from(p.y)),
                );
            }
            usvg::tiny_skia_path::PathSegment::Close => out.close_path(),
        }
    }
    out
}

#[cfg(feature = "svg")]
fn usvg_stops(stops: &[usvg::Stop], opacity: f32) -> Option<Vec<GradientStop>> {
    if stops.is_empty() {
        return None;
    }
    let mut out = Vec::new();
    out.try_reserve_exact(stops.len()).ok()?;
    for stop in stops {
        let c = stop.color();
        let alpha = (stop.opacity().get() * opacity).clamp(0.0, 1.0);
        let a = (alpha * 255.0).round().clamp(0.0, 255.0) as u8;
        out.push(GradientStop {
            offset: stop.offset().get().clamp(0.0, 1.0),
            color: Color::rgba(c.red, c.green, c.blue, a),
        });
    }
    Some(out)
}

#[cfg(feature = "svg")]
fn usvg_paint(paint: &usvg::Paint, opacity: f32) -> Option<Paint> {
    match paint {
        usvg::Paint::Color(c) => {
            let a = (opacity.clamp(0.0, 1.0) * 255.0).round().clamp(0.0, 255.0) as u8;
            Some(Paint::Solid(Color::rgba(c.red, c.green, c.blue, a)))
        }
        usvg::Paint::LinearGradient(g) => {
            let stops = usvg_stops(g.stops(), opacity)?;
            Some(Paint::Gradient(Gradient::Linear {
                x1: g.x1(),
                y1: g.y1(),
                x2: g.x2(),
                y2: g.y2(),
                stops,
                transform: usvg_affine(g.transform()),
            }))
        }
        usvg::Paint::RadialGradient(g) => {
            let stops = usvg_stops(g.stops(), opacity)?;
            Some(Paint::Gradient(Gradient::Radial {
                cx: g.cx(),
                cy: g.cy(),
                r: g.r().get(),
                fx: g.fx(),
                fy: g.fy(),
                stops,
                transform: usvg_affine(g.transform()),
            }))
        }
        usvg::Paint::Pattern(_) => None,
    }
}

#[cfg(feature = "svg")]
fn usvg_fill(fill: &usvg::Fill) -> Option<(Paint, FillRule)> {
    let paint = usvg_paint(fill.paint(), fill.opacity().get())?;
    let rule = match fill.rule() {
        usvg::FillRule::EvenOdd => FillRule::EvenOdd,
        usvg::FillRule::NonZero => FillRule::NonZero,
    };
    Some((paint, rule))
}

#[cfg(feature = "svg")]
fn usvg_stroke(stroke: &usvg::Stroke) -> Option<(Paint, StrokeStyle)> {
    let width = stroke.width().get();
    if !(width.is_finite() && width > 0.0) {
        return None;
    }
    let paint = usvg_paint(stroke.paint(), stroke.opacity().get())?;
    let cap = match stroke.linecap() {
        usvg::LineCap::Butt => LineCap::Butt,
        usvg::LineCap::Round => LineCap::Round,
        usvg::LineCap::Square => LineCap::Square,
    };
    let join = match stroke.linejoin() {
        usvg::LineJoin::Miter | usvg::LineJoin::MiterClip => LineJoin::Miter,
        usvg::LineJoin::Round => LineJoin::Round,
        usvg::LineJoin::Bevel => LineJoin::Bevel,
    };
    let miter_limit = stroke.miterlimit().get().max(1.0);
    let dash: Vec<f64> = stroke
        .dasharray()
        .map(|arr| {
            arr.iter()
                .map(|v| f64::from(*v))
                .filter(|v| v.is_finite() && *v >= 0.0)
                .collect()
        })
        .unwrap_or_default();
    Some((
        paint,
        StrokeStyle {
            width,
            cap,
            join,
            miter_limit,
            dash,
            dash_offset: f64::from(stroke.dashoffset()),
        },
    ))
}

#[cfg(feature = "svg")]
struct UsvgCtx<'a> {
    limits: &'a Limits,
    cancel: Option<CancelFn<'a>>,
    cmds: Vec<DrawCmd>,
    image_rects: Vec<Rect>,
    nodes: u32,
    decoded_images: HashMap<(usize, u32), Arc<crate::types::DecodedImage>>,
    decoded_bytes: usize,
}

#[cfg(feature = "svg")]
impl<'a> UsvgCtx<'a> {
    fn check(&mut self) -> Result<()> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > self.limits.max_xml_nodes.max(1) {
            return Err(Error::limit("SVG node count exceeded"));
        }
        if let Some(f) = self.cancel
            && f()
        {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn collect_clip_paths(g: &usvg::Group, ctm: Affine, out: &mut BezPath) {
        for node in g.children() {
            match node {
                usvg::Node::Path(p) if p.is_visible() => {
                    let mut bp = tiny_path_to_bez(p.data());
                    if !bp.is_empty() {
                        bp.apply_affine(ctm * usvg_affine(p.abs_transform()));
                        if bp.is_finite() {
                            for el in bp.elements() {
                                out.push(*el);
                            }
                        }
                    }
                }
                usvg::Node::Group(child) => Self::collect_clip_paths(child, ctm, out),
                _ => {}
            }
        }
    }

    fn group(&mut self, g: &usvg::Group, base: Affine, depth: u32) -> Result<()> {
        if depth > 24 {
            return Ok(());
        }
        self.check()?;
        let mut clip_pushed = 0usize;
        if let Some(clip) = g.clip_path() {
            let ctm = base * usvg_affine(g.abs_transform());
            let mut clips: Vec<BezPath> = Vec::new();
            let mut current = Some(clip);
            let mut hops = 0usize;
            while let Some(c) = current {
                if hops > 8 {
                    break;
                }
                let mut merged = BezPath::new();
                Self::collect_clip_paths(c.root(), ctm * usvg_affine(c.transform()), &mut merged);
                if merged.is_empty() {
                    return Ok(());
                }
                clips.push(merged);
                current = c.clip_path();
                hops += 1;
            }
            for clip_path in clips {
                self.cmds.push(DrawCmd::PushClipPath {
                    path: clip_path,
                    transform: Affine::IDENTITY,
                });
                clip_pushed += 1;
            }
        }
        let opacity = g.opacity().get();
        let has_opacity = opacity.is_finite() && opacity < 0.999;
        if has_opacity {
            self.cmds
                .push(DrawCmd::PushOpacity(opacity.clamp(0.0, 1.0)));
        }
        for node in g.children() {
            self.check()?;
            match node {
                usvg::Node::Group(child) => self.group(child, base, depth + 1)?,
                usvg::Node::Path(p) => self.path(p, base)?,
                usvg::Node::Image(img) => self.image(img, base, depth + 1)?,
                usvg::Node::Text(t) => {
                    let flattened = t.flattened();
                    if flattened.has_children() {
                        self.group(flattened, base, depth + 1)?;
                    }
                }
            }
        }
        if has_opacity {
            self.cmds.push(DrawCmd::PopOpacity);
        }
        for _ in 0..clip_pushed {
            self.cmds.push(DrawCmd::PopClip);
        }
        Ok(())
    }

    fn path(&mut self, p: &usvg::Path, base: Affine) -> Result<()> {
        if !p.is_visible() {
            return Ok(());
        }
        let path = tiny_path_to_bez(p.data());
        if path.is_empty() || !path.is_finite() {
            return Ok(());
        }
        let transform = base * usvg_affine(p.abs_transform());
        let fill = p.fill().and_then(usvg_fill);
        let stroke = p.stroke().and_then(usvg_stroke);
        let emit_fill = |cmds: &mut Vec<DrawCmd>| {
            if let Some((paint, fill_rule)) = fill.as_ref() {
                cmds.push(DrawCmd::FillPath {
                    path: path.clone(),
                    fill_rule: *fill_rule,
                    paint: paint.clone(),
                    transform,
                    is_text: false,
                });
            }
        };
        let emit_stroke = |cmds: &mut Vec<DrawCmd>| {
            if let Some((paint, style)) = stroke.as_ref() {
                cmds.push(DrawCmd::StrokePath {
                    path: path.clone(),
                    stroke: style.clone(),
                    paint: paint.clone(),
                    transform,
                });
            }
        };
        match p.paint_order() {
            usvg::PaintOrder::StrokeAndFill => {
                emit_stroke(&mut self.cmds);
                emit_fill(&mut self.cmds);
            }
            usvg::PaintOrder::FillAndStroke => {
                emit_fill(&mut self.cmds);
                emit_stroke(&mut self.cmds);
            }
        }
        Ok(())
    }

    fn image(&mut self, img: &usvg::Image, base: Affine, depth: u32) -> Result<()> {
        if !img.is_visible() {
            return Ok(());
        }
        let b = img.abs_bounding_box();
        let rect_page = transform_rect(base, b.x(), b.y(), b.width(), b.height());
        if rect_page.is_empty() {
            return Ok(());
        }
        match img.kind() {
            usvg::ImageKind::JPEG(data)
            | usvg::ImageKind::PNG(data)
            | usvg::ImageKind::GIF(data)
            | usvg::ImageKind::WEBP(data) => {
                let hint = page_hint(rect_page);
                let key = (Arc::as_ptr(data) as *const () as usize, hint);
                if let Some(image) = self.decoded_images.get(&key).cloned() {
                    self.cmds.push(DrawCmd::InlineImage {
                        rect: rect_page,
                        image,
                        is_cover: false,
                        is_paper_sized: false,
                    });
                    self.image_rects.push(rect_page);
                } else if self.decoded_bytes < self.limits.max_image_cache_bytes {
                    match decode_raster(data.as_slice(), self.limits, Some(hint), self.cancel) {
                        Ok(decoded) => {
                            let total = self.decoded_bytes.saturating_add(decoded.rgba.len());
                            self.decoded_bytes = total;
                            if total <= self.limits.max_image_cache_bytes {
                                let image = Arc::new(decoded);
                                self.decoded_images.insert(key, Arc::clone(&image));
                                self.cmds.push(DrawCmd::InlineImage {
                                    rect: rect_page,
                                    image,
                                    is_cover: false,
                                    is_paper_sized: false,
                                });
                                self.image_rects.push(rect_page);
                            }
                        }
                        Err(Error::Cancelled) => return Err(Error::Cancelled),
                        Err(_) => {}
                    }
                }
            }
            usvg::ImageKind::SVG(tree) => {
                if depth > 24 {
                    return Ok(());
                }
                let nested_base = base * usvg_affine(img.abs_transform());
                self.group(tree.root(), nested_base, depth + 1)?;
                self.image_rects.push(rect_page);
            }
        }
        Ok(())
    }
}

#[cfg(feature = "svg")]
fn try_render_usvg(
    clean: &str,
    base_path: &str,
    target: Rect,
    is_cover: bool,
    limits: &Limits,
    load_bytes: &dyn Fn(&str) -> Option<Vec<u8>>,
    cancel: Option<CancelFn<'_>>,
) -> Result<Option<(Vec<DrawCmd>, Vec<Rect>)>> {
    let doc = match parse_xml(clean, limits) {
        Ok(doc) => doc,
        Err(_) => return Ok(None),
    };
    let mut hrefs: Vec<String> = Vec::new();
    let mut seen: FxHashSet<String> = FxHashSet::default();
    for node in doc.descendants() {
        if node.is_element()
            && node.tag_name().name().eq_ignore_ascii_case("image")
            && let Some(h) = href_attr(node)
        {
            let h = h.trim();
            if h.is_empty() || h.starts_with('#') || data_uri_like(h) {
                continue;
            }
            if let Some((resolved, _)) = resolve_href(base_path, h)
                && seen.insert(resolved.clone())
            {
                hrefs.push(resolved);
            }
        }
    }
    let mut loaded: HashMap<String, Arc<Vec<u8>>> = HashMap::new();
    let mut loaded_bytes = 0usize;
    for resolved in hrefs {
        if loaded_bytes >= limits.max_image_cache_bytes {
            break;
        }
        if let Some(bytes) = load_bytes(&resolved)
            && bytes.len() as u64 <= limits.max_entry_bytes
            && let Some(total) = loaded_bytes.checked_add(bytes.len())
            && total <= limits.max_image_cache_bytes
        {
            loaded_bytes = total;
            loaded.insert(resolved, Arc::new(bytes));
        }
    }
    let nested_svgs = Arc::new(AtomicUsize::new(0));
    let data_budget = Arc::clone(&nested_svgs);
    let string_budget = Arc::clone(&nested_svgs);
    let data_limits = *limits;
    let string_limits = *limits;
    let loaded_map = Arc::new(loaded);
    let base_owned = base_path.to_string();
    let resolve_data: usvg::ImageHrefDataResolverFn<'static> = Box::new(
        move |mime: &str, data: Arc<Vec<u8>>, _opts: &usvg::Options| -> Option<usvg::ImageKind> {
            if let Some(kind) = raster_image_kind(Arc::clone(&data)) {
                return Some(kind);
            }
            let is_svg =
                mime.eq_ignore_ascii_case("image/svg+xml") || crate::image::is_svg_bytes(data.as_slice(), "");
            if !is_svg {
                return None;
            }
            sanitized_svg_kind(data.as_slice(), &data_limits, &data_budget)
        },
    );
    let resolve_string: usvg::ImageHrefStringResolverFn<'static> = Box::new(
        move |href: &str, _opts: &usvg::Options| -> Option<usvg::ImageKind> {
            let (resolved, _) = resolve_href(&base_owned, href)?;
            let data = loaded_map.get(&resolved)?.clone();
            if let Some(kind) = raster_image_kind(Arc::clone(&data)) {
                return Some(kind);
            }
            if crate::image::is_svg_bytes(data.as_slice(), &resolved) {
                return sanitized_svg_kind(data.as_slice(), &string_limits, &string_budget);
            }
            None
        },
    );
    let defaults = usvg::Options::default();
    let default_size = usvg::Size::from_wh(target.width().max(1.0), target.height().max(1.0))
        .unwrap_or(defaults.default_size);
    let opt = usvg::Options {
        image_href_resolver: usvg::ImageHrefResolver {
            resolve_data,
            resolve_string,
        },
        max_depth: u32::try_from(limits.max_xml_depth)
            .unwrap_or(128)
            .clamp(1, 256),
        default_size,
        ..defaults
    };
    let Ok(tree) = usvg::Tree::from_xmltree(&doc, &opt) else {
        return Ok(None);
    };
    if let Some(f) = cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    let size = tree.size();
    let vw = size.width();
    let vh = size.height();
    if !(vw.is_finite() && vh.is_finite() && vw > 0.0 && vh > 0.0) {
        return Ok(None);
    }
    let attrs = root_attrs_from_doc(clean)
        .or_else(|| scan_root_attrs(clean))
        .unwrap_or_default();
    let par = if is_cover && attrs.preserve_aspect_ratio.align == Align::None {
        PreserveAspect::default()
    } else {
        attrs.preserve_aspect_ratio
    };
    let outer = fit_affine(
        ViewBox {
            x: 0.0,
            y: 0.0,
            w: vw,
            h: vh,
        },
        target,
        par,
    );
    let mut ctx = UsvgCtx {
        limits,
        cancel,
        cmds: Vec::new(),
        image_rects: Vec::new(),
        nodes: 0,
        decoded_images: HashMap::new(),
        decoded_bytes: 0,
    };
    ctx.cmds.push(DrawCmd::PushClipRect(target));
    ctx.group(tree.root(), outer, 0)?;
    ctx.cmds.push(DrawCmd::PopClip);
    Ok(Some((ctx.cmds, ctx.image_rects)))
}

#[derive(Clone)]
struct LiteStyle {
    fill: Option<Color>,
    fill_opacity: f32,
    fill_rule: FillRule,
    stroke: Option<Color>,
    stroke_width: f32,
    stroke_opacity: f32,
    cap: LineCap,
    join: LineJoin,
    miter_limit: f32,
    dash: Vec<f64>,
    dash_offset: f64,
    color: Color,
    visible: bool,
}

impl Default for LiteStyle {
    fn default() -> Self {
        Self {
            fill: Some(Color::BLACK),
            fill_opacity: 1.0,
            fill_rule: FillRule::NonZero,
            stroke: None,
            stroke_width: 1.0,
            stroke_opacity: 1.0,
            cap: LineCap::Butt,
            join: LineJoin::Miter,
            miter_limit: 4.0,
            dash: Vec::new(),
            dash_offset: 0.0,
            color: Color::BLACK,
            visible: true,
        }
    }
}

fn lookup_prop(
    node: roxmltree::Node<'_, '_>,
    decls: &[crate::style::Declaration],
    name: &str,
) -> Option<String> {
    if let Some(d) = decls
        .iter()
        .rev()
        .find(|d| d.name.eq_ignore_ascii_case(name))
    {
        return Some(d.value.clone());
    }
    node.attribute(name).map(str::to_owned)
}

fn opacity_prop(node: roxmltree::Node<'_, '_>, decls: &[crate::style::Declaration]) -> f32 {
    lookup_prop(node, decls, "opacity")
        .as_deref()
        .map_or(1.0, parse_opacity_str)
}

fn parse_lite_paint(value: &str, current: Color) -> Option<Option<Color>> {
    let text = value.trim();
    if text.is_empty() {
        return None;
    }
    if text.eq_ignore_ascii_case("none") {
        return Some(None);
    }
    if text.eq_ignore_ascii_case("inherit") {
        return None;
    }
    if text.eq_ignore_ascii_case("currentcolor") {
        return Some(Some(current));
    }
    if text
        .get(..4)
        .is_some_and(|p| p.eq_ignore_ascii_case("url("))
    {
        let after = text.get(4..).unwrap_or("").trim_start();
        let fallback = after
            .find(')')
            .map_or("", |close| after.get(close + 1..).unwrap_or("").trim());
        if fallback.is_empty() || fallback.eq_ignore_ascii_case("none") {
            return Some(None);
        }
        return parse_color(fallback).map(Some);
    }
    parse_color(text).map(Some)
}

fn apply_inherited_style(
    node: roxmltree::Node<'_, '_>,
    decls: &[crate::style::Declaration],
    style: &mut LiteStyle,
    view_w: f32,
    view_h: f32,
) {
    if let Some(v) = lookup_prop(node, decls, "color")
        && let Some(c) = parse_color(&v)
    {
        style.color = c;
    }
    if let Some(v) = lookup_prop(node, decls, "fill")
        && let Some(paint) = parse_lite_paint(&v, style.color)
    {
        style.fill = paint;
    }
    if let Some(v) = lookup_prop(node, decls, "fill-opacity") {
        style.fill_opacity = parse_opacity_str(&v);
    }
    if let Some(v) = lookup_prop(node, decls, "fill-rule") {
        let v = v.trim();
        if v.eq_ignore_ascii_case("evenodd") {
            style.fill_rule = FillRule::EvenOdd;
        } else if v.eq_ignore_ascii_case("nonzero") {
            style.fill_rule = FillRule::NonZero;
        }
    }
    if let Some(v) = lookup_prop(node, decls, "stroke")
        && let Some(paint) = parse_lite_paint(&v, style.color)
    {
        style.stroke = paint;
    }
    if let Some(v) = lookup_prop(node, decls, "stroke-opacity") {
        style.stroke_opacity = parse_opacity_str(&v);
    }
    if let Some(v) = lookup_prop(node, decls, "stroke-width") {
        let basis = ((view_w * view_w + view_h * view_h) * 0.5).sqrt().max(1.0);
        if let Some(w) = parse_length_with_basis(&v, basis)
            && w.is_finite()
            && w >= 0.0
        {
            style.stroke_width = w;
        }
    }
    if let Some(v) = lookup_prop(node, decls, "stroke-linecap") {
        let v = v.trim();
        if v.eq_ignore_ascii_case("round") {
            style.cap = LineCap::Round;
        } else if v.eq_ignore_ascii_case("square") {
            style.cap = LineCap::Square;
        } else if v.eq_ignore_ascii_case("butt") {
            style.cap = LineCap::Butt;
        }
    }
    if let Some(v) = lookup_prop(node, decls, "stroke-linejoin") {
        let v = v.trim();
        if v.eq_ignore_ascii_case("round") {
            style.join = LineJoin::Round;
        } else if v.eq_ignore_ascii_case("bevel") {
            style.join = LineJoin::Bevel;
        } else if v.eq_ignore_ascii_case("miter") || v.eq_ignore_ascii_case("miter-clip") {
            style.join = LineJoin::Miter;
        }
    }
    if let Some(v) = lookup_prop(node, decls, "stroke-miterlimit")
        && let Some((n, _)) = scan_number(&v, 0)
        && n.is_finite()
    {
        style.miter_limit = (n as f32).max(1.0);
    }
    if let Some(v) = lookup_prop(node, decls, "stroke-dasharray") {
        let v = v.trim();
        if v.eq_ignore_ascii_case("none") {
            style.dash.clear();
        } else {
            let nums = scan_numbers(v, 1024);
            if !nums.is_empty() {
                let mut dash: Vec<f64> = nums
                    .into_iter()
                    .filter(|n| n.is_finite() && *n >= 0.0)
                    .collect();
                if !dash.len().is_multiple_of(2) {
                    let first = dash[0];
                    dash.push(first);
                }
                style.dash = dash;
            }
        }
    }
    if let Some(v) = lookup_prop(node, decls, "stroke-dashoffset")
        && let Some((n, _)) = scan_number(&v, 0)
        && n.is_finite()
    {
        style.dash_offset = n;
    }
    if let Some(v) = lookup_prop(node, decls, "visibility") {
        let v = v.trim();
        if v.eq_ignore_ascii_case("hidden") || v.eq_ignore_ascii_case("collapse") {
            style.visible = false;
        } else if v.eq_ignore_ascii_case("visible") {
            style.visible = true;
        }
    }
}

fn parse_transform(s: &str) -> Affine {
    let mut result = Affine::IDENTITY;
    let bytes = s.as_bytes();
    let mut i = 0usize;
    while i < bytes.len() {
        while i < bytes.len() && (bytes[i].is_ascii_whitespace() || bytes[i] == b',') {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let name_start = i;
        while i < bytes.len() && bytes[i].is_ascii_alphabetic() {
            i += 1;
        }
        if i == name_start {
            break;
        }
        let name = s.get(name_start..i).unwrap_or("").to_ascii_lowercase();
        while i < bytes.len() && bytes[i].is_ascii_whitespace() {
            i += 1;
        }
        if bytes.get(i) != Some(&b'(') {
            break;
        }
        i += 1;
        let args_start = i;
        while i < bytes.len() && bytes[i] != b')' {
            i += 1;
        }
        if i >= bytes.len() {
            break;
        }
        let args = s.get(args_start..i).unwrap_or("");
        i += 1;
        let nums = scan_numbers(args, 6);
        let t = match name.as_str() {
            "matrix" if nums.len() >= 6 => {
                Affine::new([nums[0], nums[1], nums[2], nums[3], nums[4], nums[5]])
            }
            "translate" if !nums.is_empty() => {
                let tx = nums[0];
                let ty = nums.get(1).copied().unwrap_or(0.0);
                Affine::translate((tx, ty))
            }
            "scale" if !nums.is_empty() => {
                let sx = nums[0];
                let sy = nums.get(1).copied().unwrap_or(sx);
                Affine::scale_non_uniform(sx, sy)
            }
            "rotate" if !nums.is_empty() => {
                let angle = nums[0].to_radians();
                if nums.len() >= 3 {
                    Affine::rotate_about(angle, kurbo::Point::new(nums[1], nums[2]))
                } else {
                    Affine::rotate(angle)
                }
            }
            "skewx" if !nums.is_empty() => {
                let t = nums[0].to_radians().tan();
                if t.is_finite() {
                    Affine::new([1.0, 0.0, t, 1.0, 0.0, 0.0])
                } else {
                    continue;
                }
            }
            "skewy" if !nums.is_empty() => {
                let t = nums[0].to_radians().tan();
                if t.is_finite() {
                    Affine::new([1.0, t, 0.0, 1.0, 0.0, 0.0])
                } else {
                    continue;
                }
            }
            _ => continue,
        };
        result *= t;
    }
    if result.is_finite() {
        result
    } else {
        Affine::IDENTITY
    }
}

const KAPPA: f64 = 0.552_284_749_830_793_6;

fn rect_path(x: f64, y: f64, w: f64, h: f64, rx: f64, ry: f64) -> BezPath {
    let mut p = BezPath::new();
    if !(w > 0.0 && h > 0.0 && w.is_finite() && h.is_finite() && x.is_finite() && y.is_finite()) {
        return p;
    }
    let rx = if rx.is_finite() {
        rx.clamp(0.0, w / 2.0)
    } else {
        0.0
    };
    let ry = if ry.is_finite() {
        ry.clamp(0.0, h / 2.0)
    } else {
        0.0
    };
    if rx <= 0.0 || ry <= 0.0 {
        p.move_to((x, y));
        p.line_to((x + w, y));
        p.line_to((x + w, y + h));
        p.line_to((x, y + h));
        p.close_path();
        return p;
    }
    let x1 = x + w;
    let y1 = y + h;
    p.move_to((x + rx, y));
    p.line_to((x1 - rx, y));
    p.curve_to(
        (x1 - rx + KAPPA * rx, y),
        (x1, y + ry - KAPPA * ry),
        (x1, y + ry),
    );
    p.line_to((x1, y1 - ry));
    p.curve_to(
        (x1, y1 - ry + KAPPA * ry),
        (x1 - rx + KAPPA * rx, y1),
        (x1 - rx, y1),
    );
    p.line_to((x + rx, y1));
    p.curve_to(
        (x + rx - KAPPA * rx, y1),
        (x, y1 - ry + KAPPA * ry),
        (x, y1 - ry),
    );
    p.line_to((x, y + ry));
    p.curve_to(
        (x, y + ry - KAPPA * ry),
        (x + rx - KAPPA * rx, y),
        (x + rx, y),
    );
    p.close_path();
    p
}

fn ellipse_path(cx: f64, cy: f64, rx: f64, ry: f64) -> BezPath {
    let mut p = BezPath::new();
    if !(rx > 0.0
        && ry > 0.0
        && rx.is_finite()
        && ry.is_finite()
        && cx.is_finite()
        && cy.is_finite())
    {
        return p;
    }
    p.move_to((cx + rx, cy));
    p.curve_to(
        (cx + rx, cy + KAPPA * ry),
        (cx + KAPPA * rx, cy + ry),
        (cx, cy + ry),
    );
    p.curve_to(
        (cx - KAPPA * rx, cy + ry),
        (cx - rx, cy + KAPPA * ry),
        (cx - rx, cy),
    );
    p.curve_to(
        (cx - rx, cy - KAPPA * ry),
        (cx - KAPPA * rx, cy - ry),
        (cx, cy - ry),
    );
    p.curve_to(
        (cx + KAPPA * rx, cy - ry),
        (cx + rx, cy - KAPPA * ry),
        (cx + rx, cy),
    );
    p.close_path();
    p
}

fn len_prop(
    node: roxmltree::Node<'_, '_>,
    decls: &[crate::style::Declaration],
    name: &str,
    basis: f32,
) -> Option<f32> {
    let v = lookup_prop(node, decls, name)?;
    parse_length_with_basis(&v, basis)
}

fn build_shape(
    node: roxmltree::Node<'_, '_>,
    decls: &[crate::style::Declaration],
    tag: &str,
    view_w: f32,
    view_h: f32,
) -> Option<BezPath> {
    match tag {
        "rect" => {
            let x = len_prop(node, decls, "x", view_w).unwrap_or(0.0);
            let y = len_prop(node, decls, "y", view_h).unwrap_or(0.0);
            let w = len_prop(node, decls, "width", view_w)?;
            let h = len_prop(node, decls, "height", view_h)?;
            if !(w > 0.0 && h > 0.0) {
                return None;
            }
            let rx = len_prop(node, decls, "rx", view_w);
            let ry = len_prop(node, decls, "ry", view_h);
            let (rx, ry) = match (rx, ry) {
                (Some(a), Some(b)) => (a, b),
                (Some(a), None) => (a, a),
                (None, Some(b)) => (b, b),
                (None, None) => (0.0, 0.0),
            };
            let path = rect_path(
                f64::from(x),
                f64::from(y),
                f64::from(w),
                f64::from(h),
                f64::from(rx),
                f64::from(ry),
            );
            if path.is_empty() { None } else { Some(path) }
        }
        "circle" => {
            let cx = len_prop(node, decls, "cx", view_w).unwrap_or(0.0);
            let cy = len_prop(node, decls, "cy", view_h).unwrap_or(0.0);
            let diag = ((view_w * view_w + view_h * view_h) * 0.5).sqrt().max(1.0);
            let r = len_prop(node, decls, "r", diag)?;
            let path = ellipse_path(f64::from(cx), f64::from(cy), f64::from(r), f64::from(r));
            if path.is_empty() { None } else { Some(path) }
        }
        "ellipse" => {
            let cx = len_prop(node, decls, "cx", view_w).unwrap_or(0.0);
            let cy = len_prop(node, decls, "cy", view_h).unwrap_or(0.0);
            let rx = len_prop(node, decls, "rx", view_w)?;
            let ry = len_prop(node, decls, "ry", view_h)?;
            let path = ellipse_path(f64::from(cx), f64::from(cy), f64::from(rx), f64::from(ry));
            if path.is_empty() { None } else { Some(path) }
        }
        "line" => {
            let x1 = len_prop(node, decls, "x1", view_w).unwrap_or(0.0);
            let y1 = len_prop(node, decls, "y1", view_h).unwrap_or(0.0);
            let x2 = len_prop(node, decls, "x2", view_w).unwrap_or(0.0);
            let y2 = len_prop(node, decls, "y2", view_h).unwrap_or(0.0);
            let mut p = BezPath::new();
            p.move_to((f64::from(x1), f64::from(y1)));
            p.line_to((f64::from(x2), f64::from(y2)));
            Some(p)
        }
        "polyline" | "polygon" => {
            let points = lookup_prop(node, decls, "points")?;
            let nums = scan_numbers(points.as_str(), 131_072);
            if nums.len() < 4 || !nums.len().is_multiple_of(2) {
                return None;
            }
            let mut p = BezPath::new();
            let mut first = true;
            for pair in nums.as_chunks::<2>().0 {
                if first {
                    p.move_to((pair[0], pair[1]));
                    first = false;
                } else {
                    p.line_to((pair[0], pair[1]));
                }
            }
            if tag == "polygon" {
                p.close_path();
            }
            Some(p)
        }
        "path" => {
            let d = lookup_prop(node, decls, "d")?;
            let path = BezPath::from_svg(d.as_str()).ok()?;
            if path.is_empty() { None } else { Some(path) }
        }
        _ => None,
    }
}

fn is_display_none(node: roxmltree::Node<'_, '_>, decls: &[crate::style::Declaration]) -> bool {
    lookup_prop(node, decls, "display").is_some_and(|v| v.trim().eq_ignore_ascii_case("none"))
}

struct LiteCtx<'a> {
    base_path: &'a str,
    limits: &'a Limits,
    load_bytes: &'a dyn Fn(&str) -> Option<Vec<u8>>,
    cancel: Option<CancelFn<'a>>,
    cmds: Vec<DrawCmd>,
    image_rects: Vec<Rect>,
    nodes: u32,
    view_w: f32,
    view_h: f32,
}

impl<'a> LiteCtx<'a> {
    fn check(&mut self) -> Result<()> {
        self.nodes = self.nodes.saturating_add(1);
        if self.nodes > self.limits.max_xml_nodes.max(1) {
            return Err(Error::limit("SVG node count exceeded"));
        }
        if let Some(f) = self.cancel
            && f()
        {
            return Err(Error::Cancelled);
        }
        Ok(())
    }

    fn walk_children(
        &mut self,
        parent: roxmltree::Node<'_, '_>,
        ctm: Affine,
        style: &LiteStyle,
        depth: u32,
    ) -> Result<()> {
        if depth > 24 {
            return Ok(());
        }
        for child in parent.children().filter(|n| n.is_element()) {
            self.check()?;
            self.element(child, ctm, style, depth)?;
        }
        Ok(())
    }

    fn element(
        &mut self,
        node: roxmltree::Node<'_, '_>,
        ctm: Affine,
        parent_style: &LiteStyle,
        depth: u32,
    ) -> Result<()> {
        let tag = node.tag_name().name().to_ascii_lowercase();
        if is_non_rendered_tag(&tag) {
            return Ok(());
        }
        let decls = node
            .attribute("style")
            .map_or_else(Vec::new, parse_declarations);
        if is_display_none(node, &decls) {
            return Ok(());
        }
        let mut style = parent_style.clone();
        apply_inherited_style(node, &decls, &mut style, self.view_w, self.view_h);
        let transform_attr = lookup_prop(node, &decls, "transform").unwrap_or_default();
        let elem_ctm = ctm * parse_transform(&transform_attr);
        match tag.as_str() {
            "g" | "a" | "switch" => {
                let opacity = opacity_prop(node, &decls);
                let pushed = opacity < 0.999;
                if pushed {
                    self.cmds.push(DrawCmd::PushOpacity(opacity));
                }
                self.walk_children(node, elem_ctm, &style, depth + 1)?;
                if pushed {
                    self.cmds.push(DrawCmd::PopOpacity);
                }
            }
            "svg" => {
                let x = len_prop(node, &decls, "x", self.view_w).unwrap_or(0.0);
                let y = len_prop(node, &decls, "y", self.view_h).unwrap_or(0.0);
                let nested_ctm = elem_ctm * Affine::translate((f64::from(x), f64::from(y)));
                let opacity = opacity_prop(node, &decls);
                let pushed = opacity < 0.999;
                if pushed {
                    self.cmds.push(DrawCmd::PushOpacity(opacity));
                }
                self.walk_children(node, nested_ctm, &style, depth + 1)?;
                if pushed {
                    self.cmds.push(DrawCmd::PopOpacity);
                }
            }
            "rect" | "circle" | "ellipse" | "line" | "polyline" | "polygon" | "path" => {
                if let Some(path) = build_shape(node, &decls, &tag, self.view_w, self.view_h) {
                    let opacity = opacity_prop(node, &decls);
                    let stroke_first = lookup_prop(node, &decls, "paint-order").is_some_and(|v| {
                        v.split_whitespace()
                            .next()
                            .is_some_and(|w| w.eq_ignore_ascii_case("stroke"))
                    });
                    self.emit_shape(&style, path, elem_ctm, opacity, stroke_first);
                }
            }
            "image" => self.image(node, &decls, elem_ctm)?,
            _ => {}
        }
        Ok(())
    }

    fn emit_shape(
        &mut self,
        style: &LiteStyle,
        path: BezPath,
        ctm: Affine,
        opacity: f32,
        stroke_first: bool,
    ) {
        if path.is_empty() || !path.is_finite() || !style.visible {
            return;
        }
        let fill_color = style
            .fill
            .map(|c| c.with_alpha_mul(style.fill_opacity))
            .filter(|c| !c.is_transparent());
        let stroke_color = if style.stroke_width > 0.0 {
            style
                .stroke
                .map(|c| c.with_alpha_mul(style.stroke_opacity))
                .filter(|c| !c.is_transparent())
        } else {
            None
        };
        if fill_color.is_none() && stroke_color.is_none() {
            return;
        }
        let pushed = opacity.is_finite() && opacity < 0.999;
        if pushed {
            self.cmds
                .push(DrawCmd::PushOpacity(opacity.clamp(0.0, 1.0)));
        }
        let mut fill_path = fill_color.map(|_| path.clone());
        let mut stroke_path = stroke_color.map(|_| path);
        let mut do_fill = |cmds: &mut Vec<DrawCmd>| {
            if let (Some(color), Some(p)) = (fill_color, fill_path.take()) {
                cmds.push(DrawCmd::FillPath {
                    path: p,
                    fill_rule: style.fill_rule,
                    paint: Paint::Solid(color),
                    transform: ctm,
                    is_text: false,
                });
            }
        };
        let mut do_stroke = |cmds: &mut Vec<DrawCmd>| {
            if let (Some(color), Some(p)) = (stroke_color, stroke_path.take()) {
                cmds.push(DrawCmd::StrokePath {
                    path: p,
                    stroke: StrokeStyle {
                        width: style.stroke_width,
                        cap: style.cap,
                        join: style.join,
                        miter_limit: style.miter_limit,
                        dash: style.dash.clone(),
                        dash_offset: style.dash_offset,
                    },
                    paint: Paint::Solid(color),
                    transform: ctm,
                });
            }
        };
        if stroke_first {
            do_stroke(&mut self.cmds);
            do_fill(&mut self.cmds);
        } else {
            do_fill(&mut self.cmds);
            do_stroke(&mut self.cmds);
        }
        if pushed {
            self.cmds.push(DrawCmd::PopOpacity);
        }
    }

    fn image(
        &mut self,
        node: roxmltree::Node<'_, '_>,
        decls: &[crate::style::Declaration],
        ctm: Affine,
    ) -> Result<()> {
        let Some(href) = href_attr(node) else {
            return Ok(());
        };
        let href = href.trim();
        if href.is_empty() || href.starts_with('#') {
            return Ok(());
        }
        let x = len_prop(node, decls, "x", self.view_w).unwrap_or(0.0);
        let y = len_prop(node, decls, "y", self.view_h).unwrap_or(0.0);
        let w_attr = lookup_prop(node, decls, "width");
        let h_attr = lookup_prop(node, decls, "height");
        let mut w = match w_attr.as_deref() {
            Some(v) => parse_length_with_basis(v, self.view_w).unwrap_or(0.0),
            None => 0.0,
        };
        let mut h = match h_attr.as_deref() {
            Some(v) => parse_length_with_basis(v, self.view_h).unwrap_or(0.0),
            None => 0.0,
        };
        if w_attr.is_some() && w <= 0.0 {
            return Ok(());
        }
        if h_attr.is_some() && h <= 0.0 {
            return Ok(());
        }
        if data_uri_like(href) {
            let max_bytes = usize::try_from(self.limits.max_entry_bytes).unwrap_or(usize::MAX);
            let Some((_mime, bytes)) = decode_data_uri(href, max_bytes) else {
                return Ok(());
            };
            if crate::image::is_svg_bytes(&bytes, "") {
                return Ok(());
            }
            if (w <= 0.0 || h <= 0.0)
                && let Some((iw, ih)) = crate::image::probe_dimensions(&bytes)
            {
                if w <= 0.0 {
                    w = iw as f32;
                }
                if h <= 0.0 {
                    h = ih as f32;
                }
            }
            if !(w > 0.0 && h > 0.0) {
                return Ok(());
            }
            let rect_page = transform_rect(ctm, x, y, w, h);
            if rect_page.is_empty() {
                return Ok(());
            }
            let hint = page_hint(rect_page);
            match decode_raster(&bytes, self.limits, Some(hint), self.cancel) {
                Ok(decoded) => {
                    let image = Arc::new(decoded);
                    self.cmds.push(DrawCmd::InlineImage {
                        rect: rect_page,
                        image,
                        is_cover: false,
                        is_paper_sized: false,
                    });
                    self.image_rects.push(rect_page);
                }
                Err(Error::Cancelled) => return Err(Error::Cancelled),
                Err(_) => {}
            }
            return Ok(());
        }
        let Some((resolved, _)) = resolve_href(self.base_path, href) else {
            return Ok(());
        };
        if (w <= 0.0 || h <= 0.0)
            && let Some(bytes) = (self.load_bytes)(&resolved)
            && let Some((iw, ih)) = crate::image::probe_dimensions(&bytes)
        {
            if w <= 0.0 {
                w = iw as f32;
            }
            if h <= 0.0 {
                h = ih as f32;
            }
        }
        if !(w > 0.0 && h > 0.0) {
            return Ok(());
        }
        let rect_page = transform_rect(ctm, x, y, w, h);
        if rect_page.is_empty() {
            return Ok(());
        }
        self.cmds.push(DrawCmd::Image {
            rect: rect_page,
            image_key: resolved,
            is_cover: false,
            is_paper_sized: false,
        });
        self.image_rects.push(rect_page);
        Ok(())
    }
}

fn lite_viewport_size(attrs: &RootAttrs) -> (f32, f32) {
    if let Some(vb) = attrs.view_box {
        let has_w = attrs.width.is_some();
        let has_h = attrs.height.is_some();
        let mut w = match attrs.width {
            Some(l) if l.percent => vb.w * l.value / 100.0,
            Some(l) => l.value,
            None => vb.w,
        };
        let mut h = match attrs.height {
            Some(l) if l.percent => vb.h * l.value / 100.0,
            Some(l) => l.value,
            None => vb.h,
        };
        match (has_w, has_h) {
            (true, false) => h = vb.h * w / vb.w,
            (false, true) => w = vb.w * h / vb.h,
            _ => {}
        }
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            (w, h)
        } else {
            (vb.w, vb.h)
        }
    } else {
        let w = match attrs.width {
            Some(l) if l.percent => 300.0 * l.value / 100.0,
            Some(l) => l.value,
            None => 300.0,
        };
        let h = match attrs.height {
            Some(l) if l.percent => 150.0 * l.value / 100.0,
            Some(l) => l.value,
            None => 150.0,
        };
        if w.is_finite() && h.is_finite() && w > 0.0 && h > 0.0 {
            (w, h)
        } else {
            (300.0, 150.0)
        }
    }
}

fn render_svg_lite(
    clean: &str,
    base_path: &str,
    target: Rect,
    is_cover: bool,
    limits: &Limits,
    load_bytes: &dyn Fn(&str) -> Option<Vec<u8>>,
    cancel: Option<CancelFn<'_>>,
) -> Result<(Vec<DrawCmd>, Vec<Rect>)> {
    let doc = parse_xml(clean, limits)?;
    let svg = find_svg_root(&doc).ok_or_else(|| Error::invalid("SVG root element missing"))?;
    let attrs = attrs_from_svg_node(svg);
    let (vw, vh) = lite_viewport_size(&attrs);
    if !(vw.is_finite() && vh.is_finite() && vw > 0.0 && vh > 0.0) {
        return Err(Error::invalid("SVG has no valid size"));
    }
    let par = if is_cover && attrs.preserve_aspect_ratio.align == Align::None {
        PreserveAspect::default()
    } else {
        attrs.preserve_aspect_ratio
    };
    let outer = fit_affine(
        ViewBox {
            x: 0.0,
            y: 0.0,
            w: vw,
            h: vh,
        },
        target,
        par,
    );
    let root_decls = svg
        .attribute("style")
        .map_or_else(Vec::new, parse_declarations);
    let root_transform_attr = lookup_prop(svg, &root_decls, "transform").unwrap_or_default();
    let viewbox_transform = match attrs.view_box {
        Some(vb) => fit_affine(vb, Rect::new(0.0, 0.0, vw, vh), par),
        None => Affine::IDENTITY,
    };
    let root_ctm = outer * parse_transform(&root_transform_attr) * viewbox_transform;
    let (view_w, view_h) = match attrs.view_box {
        Some(vb) => (vb.w, vb.h),
        None => (vw, vh),
    };
    let mut ctx = LiteCtx {
        base_path,
        limits,
        load_bytes,
        cancel,
        cmds: Vec::new(),
        image_rects: Vec::new(),
        nodes: 0,
        view_w,
        view_h,
    };
    let mut style = LiteStyle::default();
    apply_inherited_style(svg, &root_decls, &mut style, view_w, view_h);
    let root_opacity = opacity_prop(svg, &root_decls);
    let hidden = is_display_none(svg, &root_decls);
    ctx.cmds.push(DrawCmd::PushClipRect(target));
    if !hidden {
        let pushed = root_opacity < 0.999;
        if pushed {
            ctx.cmds.push(DrawCmd::PushOpacity(root_opacity));
        }
        ctx.walk_children(svg, root_ctm, &style, 0)?;
        if pushed {
            ctx.cmds.push(DrawCmd::PopOpacity);
        }
    }
    ctx.cmds.push(DrawCmd::PopClip);
    Ok((ctx.cmds, ctx.image_rects))
}
