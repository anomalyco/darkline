//! Visual signatures for stamps and certificate fields: drawn strokes, typed text as glyph outlines,
//! or an imported image with its paper taken out, placed on a page as a `/Stamp` annotation
//! whose appearance is the signature, which every reader shows and prints. Moving or resizing
//! one is a change of its `/Rect` (readers fit the appearance to it), for any stamp.

use super::{EditDoc, PageGeom, real, rect_obj};
use crate::pdf::{Data, Dict, Obj, Ref, StreamObj};
use crate::util::{encode_text, invalid};
use reader_core::Result;
use serde::{Deserialize, Serialize};
use std::fmt::Write;

/// A path segment, in the signature's box (points, y down).
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub enum Seg {
    M([f32; 2]),
    L([f32; 2]),
    C([f32; 2], [f32; 2], [f32; 2]),
    Z,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum Ink {
    /// Drawn: strokes of points, drawn smooth with round ends at `width`.
    Strokes { strokes: Vec<Vec<[f32; 2]>>, width: f32 },
    /// Typed: the glyphs' outlines, filled.
    Outlines { segs: Vec<Seg> },
    /// Imported: RGBA pixels as a PNG (kept beside the signature's description, not in it).
    Image {
        #[serde(skip)]
        png: Vec<u8>,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Signature {
    pub ink: Ink,
    /// The box the ink is in, in points (its aspect is kept when placed).
    pub size: [f32; 2],
    /// Strokes' and outlines' colour, RGB 0..1 (an image keeps its own).
    pub color: [f32; 3],
}

// ---- Making signatures ----

/// Strokes drawn in a `w` x `h` pad, cropped to the ink (with half a stroke's margin).
pub fn drawn(strokes: &[Vec<[f32; 2]>], width: f32, color: [f32; 3]) -> Result<Signature> {
    let pts: Vec<[f32; 2]> = strokes.iter().flatten().copied().collect();
    if pts.is_empty() {
        return Err(invalid("nothing was drawn"));
    }
    let m = width;
    let (x0, y0) = (pts.iter().map(|p| p[0]).fold(f32::MAX, f32::min) - m, pts.iter().map(|p| p[1]).fold(f32::MAX, f32::min) - m);
    let (x1, y1) = (pts.iter().map(|p| p[0]).fold(f32::MIN, f32::max) + m, pts.iter().map(|p| p[1]).fold(f32::MIN, f32::max) + m);
    let strokes = strokes.iter().filter(|s| !s.is_empty()).map(|s| s.iter().map(|p| [p[0] - x0, p[1] - y0]).collect()).collect();
    Ok(Signature { ink: Ink::Strokes { strokes, width }, size: [x1 - x0, y1 - y0], color })
}

/// `text` set in `font` (TrueType or OpenType bytes) at 48 points, as outlines.
pub fn typed(text: &str, font: &[u8], color: [f32; 3]) -> Result<Signature> {
    use skrifa::MetadataProvider;
    use skrifa::instance::{LocationRef, Size};
    use skrifa::outline::{DrawSettings, OutlinePen};
    let text = text.trim();
    if text.is_empty() {
        return Err(invalid("nothing was typed"));
    }
    let f = skrifa::FontRef::new(font).map_err(|e| invalid(format!("the signature font doesn't load: {e}")))?;
    let size = Size::new(48.0);
    let loc = LocationRef::default();
    let metrics = f.metrics(size, loc);
    let (ascent, descent) = (metrics.ascent, -metrics.descent);
    let advances = f.glyph_metrics(size, loc);
    let outlines = f.outline_glyphs();
    let charmap = f.charmap();
    struct Pen {
        segs: Vec<Seg>,
        x: f32,
        top: f32,
        last: [f32; 2],
    }
    impl Pen {
        fn p(&self, x: f32, y: f32) -> [f32; 2] {
            [self.x + x, self.top - y]
        }
    }
    impl OutlinePen for Pen {
        fn move_to(&mut self, x: f32, y: f32) {
            self.last = self.p(x, y);
            self.segs.push(Seg::M(self.last));
        }
        fn line_to(&mut self, x: f32, y: f32) {
            self.last = self.p(x, y);
            self.segs.push(Seg::L(self.last));
        }
        fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
            let (c, e, s) = (self.p(cx, cy), self.p(x, y), self.last);
            let c1 = [s[0] + (c[0] - s[0]) * 2.0 / 3.0, s[1] + (c[1] - s[1]) * 2.0 / 3.0];
            let c2 = [e[0] + (c[0] - e[0]) * 2.0 / 3.0, e[1] + (c[1] - e[1]) * 2.0 / 3.0];
            self.last = e;
            self.segs.push(Seg::C(c1, c2, e));
        }
        fn curve_to(&mut self, cx0: f32, cy0: f32, cx1: f32, cy1: f32, x: f32, y: f32) {
            self.last = self.p(x, y);
            self.segs.push(Seg::C(self.p(cx0, cy0), self.p(cx1, cy1), self.last));
        }
        fn close(&mut self) {
            self.segs.push(Seg::Z);
        }
    }
    // The script's strokes reach past its ascent and descent: half an em of air either side.
    let pad = 12.0;
    let mut pen = Pen { segs: Vec::new(), x: pad, top: ascent + pad, last: [0.0; 2] };
    if text.chars().all(|c| charmap.map(c).is_some()) {
        for ch in text.chars() {
            let Some(gid) = charmap.map(ch) else { continue };
            if let Some(g) = outlines.get(gid) {
                g.draw(DrawSettings::unhinted(size, loc), &mut pen).map_err(|e| invalid(format!("a glyph doesn't draw: {e}")))?;
            }
            pen.x += advances.advance_width(gid).unwrap_or(0.0);
        }
    } else {
        // Letters the font lacks (Japanese in a Latin script's font) in a font of the system's
        // that has them, each run shaped (Arabic joined, right to left).
        use super::scripts::{Face, Faces, Piece, lay};
        let mut faces = Faces::new(text, false);
        faces.list.push(Face::new(std::sync::Arc::new(font.to_vec()), 0, false).ok_or_else(|| invalid("the signature font has no outlines"))?);
        let mut slots = std::collections::HashMap::new();
        for c in text.chars() {
            if let std::collections::hash_map::Entry::Vacant(e) = slots.entry(c) {
                e.insert(if faces.list[0].has(c) { 0 } else { faces.find(c).unwrap_or(0) });
            }
        }
        for piece in lay(text, &faces.list, &|c| slots.get(&c).copied()) {
            let Piece::Set(i, glyphs) = piece else { continue };
            let Some(f) = faces.list[i].font() else { continue };
            let scale = 48.0 / faces.list[i].upem as f32;
            let outlines = f.outline_glyphs();
            for g in glyphs {
                if let Some(o) = outlines.get(skrifa::GlyphId::new(g.gid as u32)) {
                    let (x, top) = (pen.x, pen.top);
                    (pen.x, pen.top) = (x + g.dx as f32 * scale, top - g.dy as f32 * scale);
                    o.draw(DrawSettings::unhinted(size, loc), &mut pen).map_err(|e| invalid(format!("a glyph doesn't draw: {e}")))?;
                    (pen.x, pen.top) = (x, top);
                }
                pen.x += g.adv as f32 * scale;
            }
        }
    }
    Ok(Signature { ink: Ink::Outlines { segs: pen.segs }, size: [pen.x + pad, ascent + descent + 2.0 * pad], color })
}

const MAX_IMAGE_WIDTH: usize = 1200;
const MAX_IMAGE_HEIGHT: usize = 600;

/// Decode a PNG straight into a single 8-bit RGBA buffer within `PNG_MAX_DECODED_BYTES`,
/// expanding palettes and `tRNS` transparency. Returns `(w, h, rgba, has_transparency)` where
/// `has_transparency` is true only when at least one pixel has `alpha < 255` (an all-opaque RGBA
/// scan still gets paper removal).
fn decode_input_png(name: &str, bytes: &[u8]) -> Result<(usize, usize, Vec<u8>, bool)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA);
    let mut r = dec.read_info().map_err(|e| invalid(format!("{name}: {e}")))?;
    let (w, h) = (r.info().width as usize, r.info().height as usize);
    if w == 0 || h == 0 {
        return Err(invalid(format!("{name}: the image has no pixels")));
    }
    let source_has_alpha = matches!(r.info().color_type, png::ColorType::Rgba | png::ColorType::GrayscaleAlpha) || r.info().trns.is_some();
    let max_bytes = super::images::PNG_MAX_DECODED_BYTES;
    let Some(rgba_bytes) = w.checked_mul(h).and_then(|n| n.checked_mul(4)).filter(|&n| n <= max_bytes) else {
        return Err(invalid(format!("{name}: image too large")));
    };
    let Some(frame_len) = r.output_buffer_size().filter(|&n| n <= max_bytes) else {
        return Err(invalid(format!("{name}: image too large")));
    };
    // Allocate a single buffer large enough for the final RGBA output so GrayscaleAlpha expands
    // in place from back to front without holding two full-size images live simultaneously.
    let mut buf = vec![0; rgba_bytes.max(frame_len)];
    let info = r.next_frame(&mut buf[..frame_len]).map_err(|e| invalid(format!("{name}: {e}")))?;
    let (w, h) = (info.width as usize, info.height as usize);
    if w == 0 || h == 0 {
        return Err(invalid(format!("{name}: the image has no pixels")));
    }
    let Some(expected_rgba) = w.checked_mul(h).and_then(|n| n.checked_mul(4)).filter(|&n| n <= max_bytes) else {
        return Err(invalid(format!("{name}: image too large")));
    };
    match info.color_type {
        png::ColorType::Rgba => {
            if info.buffer_size() != expected_rgba {
                return Err(invalid(format!("{name}: truncated PNG image data")));
            }
            buf.truncate(expected_rgba);
        }
        png::ColorType::GrayscaleAlpha => {
            let expected_ga = w * h * 2;
            if info.buffer_size() != expected_ga {
                return Err(invalid(format!("{name}: truncated PNG image data")));
            }
            if buf.len() < expected_rgba {
                buf.resize(expected_rgba, 0);
            }
            for i in (0..w * h).rev() {
                let g = buf[i * 2];
                let a = buf[i * 2 + 1];
                buf[i * 4..i * 4 + 4].copy_from_slice(&[g, g, g, a]);
            }
            buf.truncate(expected_rgba);
        }
        _ => return Err(invalid(format!("{name}: unsupported PNG colour type"))),
    }
    let has_transparency = source_has_alpha && buf.as_chunks::<4>().0.iter().any(|px| px[3] < 255);
    Ok((w, h, buf, has_transparency))
}

fn fit_image_bounds(w: usize, h: usize) -> (usize, usize) {
    if w <= MAX_IMAGE_WIDTH && h <= MAX_IMAGE_HEIGHT {
        return (w, h);
    }
    let scale = (MAX_IMAGE_WIDTH as f64 / w as f64).min(MAX_IMAGE_HEIGHT as f64 / h as f64);
    let dw = (w as f64 * scale).round().clamp(1.0, MAX_IMAGE_WIDTH as f64) as usize;
    let dh = (h as f64 * scale).round().clamp(1.0, MAX_IMAGE_HEIGHT as f64) as usize;
    (dw, dh)
}

/// Area-averaging downscale of sub-rectangle `[rx0..rx0 + rw, ry0..ry0 + rh]` in premultiplied
/// alpha space, sampling straight from `rgba` without an intermediate crop buffer so transparent
/// edges never bleed dark fringes into bright saturated colours.
#[allow(clippy::too_many_arguments)]
fn area_downscale_rgba(src_w: usize, rgba: &[u8], rx0: usize, ry0: usize, rw: usize, rh: usize, dst_w: usize, dst_h: usize) -> Vec<u8> {
    if rw == dst_w && rh == dst_h {
        let mut out = Vec::with_capacity(rw * rh * 4);
        for y in ry0..ry0 + rh {
            out.extend_from_slice(&rgba[(y * src_w + rx0) * 4..(y * src_w + rx0 + rw) * 4]);
        }
        return out;
    }
    let sx = rw as f64 / dst_w as f64;
    let sy = rh as f64 / dst_h as f64;
    let mut out = vec![0u8; dst_w * dst_h * 4];
    for dy in 0..dst_h {
        let y0 = dy as f64 * sy;
        let y1 = ((dy + 1) as f64 * sy).min(rh as f64);
        let iy0 = (y0.floor() as usize).min(rh - 1);
        let iy1 = (y1.ceil() as usize).min(rh);
        for dx in 0..dst_w {
            let x0 = dx as f64 * sx;
            let x1 = ((dx + 1) as f64 * sx).min(rw as f64);
            let ix0 = (x0.floor() as usize).min(rw - 1);
            let ix1 = (x1.ceil() as usize).min(rw);
            let (mut sum_w, mut sum_a, mut sum_r, mut sum_g, mut sum_b) = (0.0f64, 0.0f64, 0.0f64, 0.0f64, 0.0f64);
            for y in iy0..iy1 {
                let wy = ((y + 1) as f64).min(y1) - (y as f64).max(y0);
                if wy <= 0.0 {
                    continue;
                }
                let row = (ry0 + y) * src_w + rx0;
                for x in ix0..ix1 {
                    let wx = ((x + 1) as f64).min(x1) - (x as f64).max(x0);
                    if wx <= 0.0 {
                        continue;
                    }
                    let wt = wx * wy;
                    let i = (row + x) * 4;
                    let a = rgba[i + 3] as f64;
                    sum_w += wt;
                    sum_a += wt * a;
                    if a > 0.0 {
                        let wa = wt * a;
                        sum_r += wa * rgba[i] as f64;
                        sum_g += wa * rgba[i + 1] as f64;
                        sum_b += wa * rgba[i + 2] as f64;
                    }
                }
            }
            if sum_w > 0.0 && sum_a > 0.0 {
                let out_a = (sum_a / sum_w).round().clamp(0.0, 255.0) as u8;
                if out_a > 0 {
                    let o = (dy * dst_w + dx) * 4;
                    out[o] = (sum_r / sum_a).round().clamp(0.0, 255.0) as u8;
                    out[o + 1] = (sum_g / sum_a).round().clamp(0.0, 255.0) as u8;
                    out[o + 2] = (sum_b / sum_a).round().clamp(0.0, 255.0) as u8;
                    out[o + 3] = out_a;
                }
            }
        }
    }
    out
}

fn crop_bounds(w: usize, h: usize, x0: usize, y0: usize, x1: usize, y1: usize) -> (usize, usize, usize, usize) {
    let m = 4;
    let (x0, y0, x1, y1) = (x0.saturating_sub(m), y0.saturating_sub(m), (x1 + m).min(w), (y1 + m).min(h));
    (x0, y0, x1 - x0, y1 - y0)
}

fn crop_rgba(w: usize, h: usize, rgba: &[u8], x0: usize, y0: usize, x1: usize, y1: usize) -> (usize, usize, Vec<u8>) {
    let (x0, y0, cw, ch) = crop_bounds(w, h, x0, y0, x1, y1);
    let mut crop = Vec::with_capacity(cw * ch * 4);
    for y in y0..y0 + ch {
        crop.extend_from_slice(&rgba[(y * w + x0) * 4..(y * w + x0 + cw) * 4]);
    }
    (cw, ch, crop)
}

fn encode_signature_png(w: usize, h: usize, rgba: &[u8]) -> Result<Signature> {
    let mut png = Vec::new();
    {
        let mut e = png::Encoder::new(&mut png, w as u32, h as u32);
        e.set_color(png::ColorType::Rgba);
        e.set_depth(png::BitDepth::Eight);
        let mut wr = e.write_header().map_err(|e| invalid(e.to_string()))?;
        wr.write_image_data(rgba).map_err(|e| invalid(e.to_string()))?;
    }
    // Drawn at 150 dpi as a starting size.
    let k = 72.0 / 150.0;
    Ok(Signature { ink: Ink::Image { png }, size: [w as f32 * k, h as f32 * k], color: [0.0; 3] })
}

/// Colour-aware ink distance from local paper: maximum subtractive absorption across RGB
/// channels. Saturated bright inks (yellow, cyan, green, red) absorb strongly in at least one
/// channel alongside dark inks, while brighter glare on neutral or tinted paper returns 0.
fn paper_distance(px: [u8; 4], paper: [f32; 3]) -> f32 {
    (paper[0] - px[0] as f32).max(paper[1] - px[1] as f32).max(paper[2] - px[2] as f32).max(0.0)
}

/// An image (PNG or JPEG) of a signature, at most 1200 x 600 pixels, cropped to its ink.
/// A PNG that already carries transparency keeps its original straight-alpha RGBA pixels as-is.
/// An opaque image (JPEG, RGB/greyscale PNG, or all-opaque RGBA scan) has its paper taken out
/// block by block using colour-aware distance from the local paper shade so uneven light, tinted
/// paper, and saturated bright inks (yellow, red, cyan, green) all behave cleanly.
pub fn image(name: &str, bytes: &[u8]) -> Result<Signature> {
    let (w, h, data) = if bytes.starts_with(b"\x89PNG") {
        let (w, h, rgba, has_transparency) = decode_input_png(name, bytes)?;
        if has_transparency {
            let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
            for (y, row) in rgba.chunks_exact(w * 4).enumerate() {
                for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
                    if px[3] != 0 {
                        (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
                    }
                }
            }
            if x1 <= x0 || y1 <= y0 {
                return Err(invalid("no signature found in the image: it's blank, or too light"));
            }
            let (rx0, ry0, cw, ch) = crop_bounds(w, h, x0, y0, x1, y1);
            let (dw, dh) = fit_image_bounds(cw, ch);
            let out = area_downscale_rgba(w, &rgba, rx0, ry0, cw, ch, dw, dh);
            if !out.as_chunks::<4>().0.iter().any(|px| px[3] != 0) {
                return Err(invalid("no signature found in the image: it's blank, or too light"));
            }
            return encode_signature_png(dw, dh, &out);
        }
        let (dw, dh) = fit_image_bounds(w, h);
        let data = if (dw, dh) == (w, h) { rgba } else { area_downscale_rgba(w, &rgba, 0, 0, w, h, dw, dh) };
        (dw, dh, data)
    } else {
        let doc = super::images_to_pdf(&[super::ImageInput { name: name.into(), bytes: bytes.to_vec() }], super::PageSize::Fit { dpi: Some(72.0) })?;
        let pdf = reader_core::Document::from_bytes(doc.to_bytes(&Default::default())?, None)?;
        let sz = pdf.page_sizes()[0];
        let scale = (MAX_IMAGE_WIDTH as f32 / sz.w).min(MAX_IMAGE_HEIGHT as f32 / sz.h).min(1.0);
        let b = pdf.render_complete(&reader_core::RenderRequest::page(0, scale), &reader_core::CancelToken::new())?;
        (b.width as usize, b.height as usize, b.data)
    };
    if w == 0 || h == 0 {
        return Err(invalid(format!("{name}: the image has no pixels")));
    }
    let paper = paper_shade(&data, w, h);
    let dist: Vec<f32> = data
        .as_chunks::<4>()
        .0
        .iter()
        .zip(&paper)
        .map(|(c, p)| paper_distance(*c, *p))
        .collect();
    // Within the paper's own grain (12 levels) is paper.
    const GRAIN: f32 = 12.0;
    let mut ink_samples: Vec<f32> = dist.iter().copied().filter(|&d| d > GRAIN).collect();
    if ink_samples.is_empty() {
        return Err(invalid("no signature found in the image: it's blank, or too light"));
    }
    ink_samples.sort_by(f32::total_cmp);
    // 90th percentile of ink pixels avoids a single dust speck skewing faint pencil strokes,
    // while keeping smooth anti-aliasing on thin strokes covering <1% of the page.
    let ref_dist = ink_samples[ink_samples.len() * 9 / 10];
    let denom = (ref_dist - GRAIN).max(30.0);
    let mut rgba = vec![0u8; w * h * 4];
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for y in 0..h {
        for x in 0..w {
            let i = y * w + x;
            let a = ((dist[i] - GRAIN) / denom).clamp(0.0, 1.0);
            if a <= 0.0 {
                continue;
            }
            let p = paper[i];
            for c in 0..3 {
                // c = a * ink + (1 - a) * paper, solved for the ink.
                let v = data[i * 4 + c] as f32;
                rgba[i * 4 + c] = ((v - (1.0 - a) * p[c]) / a).round().clamp(0.0, 255.0) as u8;
            }
            rgba[i * 4 + 3] = (a * 255.0).round() as u8;
            if a > 0.1 {
                (x0, y0, x1, y1) = (x0.min(x), y0.min(y), x1.max(x + 1), y1.max(y + 1));
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return Err(invalid("no signature found in the image: it's blank, or too light"));
    }
    let (cw, ch, crop) = crop_rgba(w, h, &rgba, x0, y0, x1, y1);
    encode_signature_png(cw, ch, &crop)
}

/// A GPU-rendered signature: `rgba` straight-alpha sRGB pixels, `width` x `height` (rows top
/// first), cropped to the ink with a thin transparent margin and stored as a PNG.
pub fn texture(width: u32, height: u32, rgba: &[u8]) -> Result<Signature> {
    let (w, h) = (width as usize, height as usize);
    if w == 0 || h == 0 {
        return Err(invalid("the rendered signature is empty"));
    }
    let Some(row_len) = w.checked_mul(4) else {
        return Err(invalid("the rendered signature is too large"));
    };
    let Some(len) = row_len.checked_mul(h) else {
        return Err(invalid("the rendered signature is too large"));
    };
    if rgba.len() != len {
        return Err(invalid("the rendered signature has the wrong number of pixels"));
    }
    let (mut x0, mut y0, mut x1, mut y1) = (w, h, 0, 0);
    for (y, row) in rgba.chunks_exact(row_len).enumerate() {
        for (x, px) in row.as_chunks::<4>().0.iter().enumerate() {
            if px[3] != 0 {
                x0 = x0.min(x);
                y0 = y0.min(y);
                x1 = x1.max(x + 1);
                y1 = y1.max(y + 1);
            }
        }
    }
    if x1 <= x0 || y1 <= y0 {
        return Err(invalid("the rendered signature has no ink"));
    }
    let (cw, ch, crop) = crop_rgba(w, h, rgba, x0, y0, x1, y1);
    encode_signature_png(cw, ch, &crop)
}

/// The paper's colour under each pixel: in 32-pixel blocks, the mean of the whitest fifth
/// (ranked by `min(r, g, b)` with luminance tie-break so bright saturated ink like yellow stays
/// below neutral paper), each block the median of it and its neighbours, with solid-ink blocks
/// falling back to the global paper shade, blended between blocks' centres.
fn paper_shade(rgba: &[u8], w: usize, h: usize) -> Vec<[f32; 3]> {
    const B: usize = 32;
    let score: Vec<(f32, f32)> = rgba
        .as_chunks::<4>()
        .0
        .iter()
        .map(|c| {
            let (r, g, b) = (c[0] as f32, c[1] as f32, c[2] as f32);
            (r.min(g).min(b), 0.299 * r + 0.587 * g + 0.114 * b)
        })
        .collect();
    let cmp_score = |a: (f32, f32), b: (f32, f32)| a.0.total_cmp(&b.0).then_with(|| a.1.total_cmp(&b.1));
    let (gw, gh) = (w.div_ceil(B), h.div_ceil(B));
    let mut grid = vec![[0f32; 5]; gw * gh];
    for gy in 0..gh {
        for gx in 0..gw {
            let mut px: Vec<usize> = (gy * B..((gy + 1) * B).min(h))
                .flat_map(|y| (gx * B..((gx + 1) * B).min(w)).map(move |x| y * w + x))
                .collect();
            px.sort_by(|a, b| cmp_score(score[*b], score[*a]));
            let top = &px[..(px.len() / 5).max(1)];
            let mut m = [0f32; 5];
            for &i in top {
                for c in 0..3 {
                    m[c] += rgba[i * 4 + c] as f32;
                }
                m[3] += score[i].0;
                m[4] += score[i].1;
            }
            grid[gy * gw + gx] = m.map(|v| v / top.len() as f32);
        }
    }
    let mut by_white = grid.clone();
    by_white.sort_by(|a, b| cmp_score((a[3], a[4]), (b[3], b[4])));
    // Median block of the sheet (not the brightest patch, so a glare spot never dominates).
    let sheet_paper = by_white[by_white.len() / 2];
    let mut smooth: Vec<[f32; 5]> = (0..gw * gh)
        .map(|g| {
            let (gx, gy) = ((g % gw) as i64, (g / gw) as i64);
            let mut n: Vec<[f32; 5]> = (-1..=1)
                .flat_map(|dy| (-1..=1).map(move |dx| (gx + dx, gy + dy)))
                .filter(|&(x, y)| x >= 0 && y >= 0 && x < gw as i64 && y < gh as i64)
                .map(|(x, y)| grid[y as usize * gw + x as usize])
                .collect();
            n.sort_by(|a, b| cmp_score((a[3], a[4]), (b[3], b[4])));
            n[n.len() / 2]
        })
        .collect();
    // Blocks completely inside a large solid ink stamp (>96x96 px of pure black or saturated
    // colour) have near-zero whiteness (`min(r,g,b) < 24`) while the sheet itself is paper
    // (`min >= 120`). Propagate the nearest valid neighbouring paper block via BFS rather than
    // snapping to a global highlight, so shadowed paper and illumination gradients stay intact.
    let sheet_chroma = sheet_paper[0].max(sheet_paper[1]).max(sheet_paper[2]) - sheet_paper[3];
    if sheet_paper[3] >= 120.0 {
        let mut valid: Vec<bool> = smooth
            .iter()
            .map(|b| b[3] >= 24.0 && (b[0].max(b[1]).max(b[2]) - b[3]) <= sheet_chroma + 40.0)
            .collect();
        let mut queue = std::collections::VecDeque::new();
        for (i, &ok) in valid.iter().enumerate() {
            if ok {
                queue.push_back(i);
            }
        }
        while let Some(g) = queue.pop_front() {
            let (gx, gy) = ((g % gw) as i64, (g / gw) as i64);
            for (dx, dy) in [(-1, 0), (1, 0), (0, -1), (0, 1)] {
                let (nx, ny) = (gx + dx, gy + dy);
                if nx >= 0 && ny >= 0 && nx < gw as i64 && ny < gh as i64 {
                    let ni = ny as usize * gw + nx as usize;
                    if !valid[ni] {
                        valid[ni] = true;
                        smooth[ni] = smooth[g];
                        queue.push_back(ni);
                    }
                }
            }
        }
    }
    let at = |gx: usize, gy: usize| smooth[gy.min(gh - 1) * gw + gx.min(gw - 1)];
    let mut out = Vec::with_capacity(w * h);
    for y in 0..h {
        let fy = ((y as f32 + 0.5) / B as f32 - 0.5).max(0.0);
        let (gy, ty) = (fy as usize, fy.fract());
        for x in 0..w {
            let fx = ((x as f32 + 0.5) / B as f32 - 0.5).max(0.0);
            let (gx, tx) = (fx as usize, fx.fract());
            let (a, b, c, d) = (at(gx, gy), at(gx + 1, gy), at(gx, gy + 1), at(gx + 1, gy + 1));
            out.push([0, 1, 2].map(|k| (a[k] * (1.0 - tx) + b[k] * tx) * (1.0 - ty) + (c[k] * (1.0 - tx) + d[k] * tx) * ty));
        }
    }
    out
}

pub(crate) fn decode_png(png_bytes: &[u8]) -> Result<(u32, u32, Vec<u8>)> {
    let mut dec = png::Decoder::new(std::io::Cursor::new(png_bytes));
    dec.set_transformations(png::Transformations::EXPAND | png::Transformations::STRIP_16);
    let mut r = dec.read_info().map_err(|e| invalid(e.to_string()))?;
    let len = r.output_buffer_size().filter(|&n| n <= super::images::PNG_MAX_DECODED_BYTES).ok_or_else(|| invalid("image too large"))?;
    let mut buf = vec![0; len];
    let info = r.next_frame(&mut buf).map_err(|e| invalid(e.to_string()))?;
    if info.color_type != png::ColorType::Rgba {
        return Err(invalid("a signature image is RGBA"));
    }
    buf.truncate(info.buffer_size());
    Ok((info.width, info.height, buf))
}

// ---- Placing them ----

fn num(v: f32) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

/// The appearance's content, in its box (PDF y up), and the image it draws, if any.
pub(crate) fn content(sig: &Signature) -> Result<(String, Option<Obj>)> {
    let h = sig.size[1];
    let p = |q: [f32; 2]| format!("{} {}", num(q[0]), num(h - q[1]));
    let [r, g, b] = sig.color.map(|c| num(c.clamp(0.0, 1.0)));
    let mut s = String::new();
    match &sig.ink {
        Ink::Strokes { strokes, width } => {
            let _ = writeln!(s, "{r} {g} {b} RG {} w 1 J 1 j", num(*width));
            for st in strokes {
                let _ = write!(s, "{} m ", p(st[0]));
                if st.len() == 1 {
                    let _ = write!(s, "{} l ", p(st[0]));
                }
                // Through every point, smooth (Catmull-Rom as Béziers).
                for i in 0..st.len().saturating_sub(1) {
                    let (a, b0, c, d) = (st[i.saturating_sub(1)], st[i], st[i + 1], st[(i + 2).min(st.len() - 1)]);
                    let c1 = [b0[0] + (c[0] - a[0]) / 6.0, b0[1] + (c[1] - a[1]) / 6.0];
                    let c2 = [c[0] - (d[0] - b0[0]) / 6.0, c[1] - (d[1] - b0[1]) / 6.0];
                    let _ = write!(s, "{} {} {} c ", p(c1), p(c2), p(c));
                }
                s.push_str("S\n");
            }
            Ok((s, None))
        }
        Ink::Outlines { segs } => {
            let _ = writeln!(s, "{r} {g} {b} rg");
            for seg in segs {
                let _ = match seg {
                    Seg::M(q) => write!(s, "{} m ", p(*q)),
                    Seg::L(q) => write!(s, "{} l ", p(*q)),
                    Seg::C(a, b0, c) => write!(s, "{} {} {} c ", p(*a), p(*b0), p(*c)),
                    Seg::Z => write!(s, "h "),
                };
            }
            s.push_str("f\n");
            Ok((s, None))
        }
        Ink::Image { png } => {
            let (body, image) = image_content(sig.size, decode_png(png)?);
            Ok((body, Some(Obj::Stream(Box::new(image)))))
        }
    }
}

pub(super) fn image_content([width, height]: [f32; 2], (w, ih, rgba): (u32, u32, Vec<u8>)) -> (String, StreamObj) {
    let rgb: Vec<u8> = rgba.as_chunks::<4>().0.iter().flat_map(|c| [c[0], c[1], c[2]]).collect();
    let alpha: Vec<u8> = rgba.as_chunks::<4>().0.iter().map(|c| c[3]).collect();
    let image = |cs: &[u8], data: &[u8]| {
        let mut d = Dict::new();
        d.set("Type", Obj::name(b"XObject"));
        d.set("Subtype", Obj::name(b"Image"));
        d.set("Width", Obj::Int(w as i64));
        d.set("Height", Obj::Int(ih as i64));
        d.set("ColorSpace", Obj::name(cs));
        d.set("BitsPerComponent", Obj::Int(8));
        d.set("Filter", Obj::name(b"FlateDecode"));
        StreamObj { dict: d, data: Data::Bytes(crate::pdf::write::deflate(data, 6).into()) }
    };
    let mut im = image(b"DeviceRGB", &rgb);
    im.dict.set("SMask", Obj::Stream(Box::new(image(b"DeviceGray", &alpha))));
    (format!("q {} 0 0 {} 0 0 cm /Im0 Do Q\n", num(width), num(height)), im)
}

/// The appearance stream: the signature in its box, turned against the page's rotation so it
/// stands upright as the page is shown.
pub(super) fn appearance(d: &mut EditDoc, sig: &Signature, rotate: i32) -> Result<Obj> {
    let (body, image) = content(sig)?;
    Ok(appearance_stream(d, sig.size.map(f64::from), rotate, body, image, Dict::new()))
}

pub(super) fn appearance_stream(d: &mut EditDoc, [w, h]: [f64; 2], rotate: i32, body: String, image: Option<Obj>, mut res: Dict) -> Obj {
    let mut f = Dict::new();
    f.set("Type", Obj::name(b"XObject"));
    f.set("Subtype", Obj::name(b"Form"));
    f.set("BBox", rect_obj([0.0, 0.0, w, h]));
    let m = match rotate.rem_euclid(360) {
        90 => Some([0.0, 1.0, -1.0, 0.0, h, 0.0]),
        180 => Some([-1.0, 0.0, 0.0, -1.0, w, h]),
        270 => Some([0.0, -1.0, 1.0, 0.0, 0.0, w]),
        _ => None,
    };
    if let Some(m) = m {
        f.set("Matrix", Obj::Array(m.iter().map(|v| real(*v)).collect()));
    }
    if let Some(im) = image {
        // The image (and its mask) as objects of their own.
        let Obj::Stream(mut s) = im else { unreachable!() };
        if let Some(Obj::Stream(mask)) = s.dict.remove(b"SMask") {
            let mr = d.add(Obj::Stream(mask));
            s.dict.set("SMask", mr);
        }
        let ir = d.add(Obj::Stream(s));
        let mut xo = Dict::new();
        xo.set("Im0", ir);
        res.set("XObject", Obj::Dict(xo));
    }
    f.set("Resources", Obj::Dict(res));
    let data = body.into_bytes();
    let data = if data.len() > 1024 {
        f.set("Filter", Obj::name(b"FlateDecode"));
        crate::pdf::write::deflate(&data, 6)
    } else {
        data
    };
    Obj::Stream(Box::new(StreamObj { dict: f, data: Data::Bytes(data.into()) }))
}

/// Put `sig` on page `page` (0-based) filling `rect` (page space). Returns the annotation.
pub fn add(d: &mut EditDoc, page: usize, rect: [f64; 4], sig: &Signature, id: &str, date: &str) -> Result<Ref> {
    if !(rect[2] > rect[0] && rect[3] > rect[1]) || sig.size[0] <= 0.0 || sig.size[1] <= 0.0 {
        return Err(invalid("a signature needs some size"));
    }
    let pr = d.page(page)?;
    let g = PageGeom::of(d, pr);
    let ap = appearance(d, sig, g.rotate)?;
    let apr = d.add(ap);
    let mut a = Dict::new();
    a.set("Type", Obj::name(b"Annot"));
    a.set("Subtype", Obj::name(b"Stamp"));
    a.set("Rect", rect_obj(g.user_rect(rect)));
    a.set("F", Obj::Int(4));
    a.set("P", pr);
    a.set("NM", Obj::Str(encode_text(id)));
    a.set("M", Obj::Str(date.as_bytes().to_vec()));
    a.set("CreationDate", Obj::Str(date.as_bytes().to_vec()));
    // Subject for screen readers and markup lists; omit /Contents so viewers do not attach a
    // comment bubble to a signature unless the user explicitly adds a note.
    a.set("Subj", Obj::Str(encode_text("Signature")));
    let mut apd = Dict::new();
    apd.set("N", apr);
    a.set("AP", Obj::Dict(apd));
    let r = d.add(Obj::Dict(a));
    super::annots::append(d, pr, r)?;
    Ok(r)
}

/// Move or resize annotation `annot` on page `page` to `rect` (page space): readers fit its
/// appearance to its rectangle.
pub fn set_rect(d: &mut EditDoc, page: usize, annot: Ref, rect: [f64; 4], date: &str) -> Result<()> {
    if !(rect[2] > rect[0] && rect[3] > rect[1]) {
        return Err(invalid("an annotation needs some size"));
    }
    let pr = d.page(page)?;
    if !super::annots::list(d, page)?.iter().any(|a| a.annot == annot) {
        return Err(invalid(format!("that annotation isn't on page {}", page + 1)));
    }
    let g = PageGeom::of(d, pr);
    let mut a = d.get_dict(annot).ok_or_else(|| invalid("annotation object missing"))?;
    a.set("Rect", rect_obj(g.user_rect(rect)));
    a.set("M", Obj::Str(date.as_bytes().to_vec()));
    d.set(annot, Obj::Dict(a));
    Ok(())
}

/// `sig` drawn on its own, `height` pixels tall (RGBA, on white): what it looks like placed.
pub fn render(sig: &Signature, height: u32) -> Result<(u32, u32, Vec<u8>)> {
    render_on(sig, height, [255; 4], reader_core::PageTheme::Original)
}

/// Use transparent paper for an impression over a page, so the line underneath stays visible.
pub fn render_on(sig: &Signature, height: u32, background: [u8; 4], theme: reader_core::PageTheme) -> Result<(u32, u32, Vec<u8>)> {
    let b = preview(sig.size, height, background, theme, |d, w, h| {
        add(d, 0, [0.0, 0.0, w, h], sig, "preview", "D:20260101000000Z")
    })?;
    Ok((b.width, b.height, b.data))
}

pub(super) fn preview(
    [w, h]: [f32; 2], height: u32, background: [u8; 4], theme: reader_core::PageTheme,
    place: impl FnOnce(&mut EditDoc, f64, f64) -> Result<Ref>,
) -> Result<reader_core::Bitmap> {
    let mut req = reader_core::RenderRequest::page(0, height as f32 / h);
    req.background = background;
    req.theme = theme;
    // A black-and-white image filling the whole page looks like a scan to the night
    // renderer. Give the impression room on the page and render just its rectangle.
    let [pw, ph] = if theme.is_dark() {
        req.region = Some(req.resolved_region(reader_core::Size { w, h }));
        req.display_list = false;
        [2.0 * w, 2.0 * h]
    } else {
        [w, h]
    };
    let objs = [
        "<< /Type /Catalog /Pages 2 0 R >>".to_string(),
        format!("<< /Type /Pages /Kids [3 0 R] /Count 1 /MediaBox [0 0 {pw:.2} {ph:.2}] >>"),
        "<< /Type /Page /Parent 2 0 R >>".into(),
    ];
    let mut out = b"%PDF-1.7\n".to_vec();
    let mut offs = Vec::new();
    for (i, o) in objs.iter().enumerate() {
        offs.push(out.len());
        out.extend_from_slice(format!("{} 0 obj\n{o}\nendobj\n", i + 1).as_bytes());
    }
    let x = out.len();
    out.extend_from_slice(format!("xref\n0 {}\n0000000000 65535 f\r\n", objs.len() + 1).as_bytes());
    for o in offs {
        out.extend_from_slice(format!("{o:010} 00000 n\r\n").as_bytes());
    }
    out.extend_from_slice(format!("trailer\n<< /Size {} /Root 1 0 R >>\nstartxref\n{x}\n%%EOF\n", objs.len() + 1).as_bytes());
    let mut d = super::open(std::sync::Arc::new(crate::Bytes::Owned(out)), None, None)?;
    place(&mut d, w as f64, h as f64)?;
    let doc = reader_core::Document::from_bytes(d.to_bytes(&Default::default())?, None)?;
    doc.render_complete(&req, &reader_core::CancelToken::new())
}
