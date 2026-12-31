//! Fast image inspection, data-URI decoding, and bounded raster decoding to straight-alpha RGBA8.

use crate::budget::{CancelFn, Limits};
use crate::error::{Error, Result};
use crate::types::DecodedImage;
use base64::Engine as _;
use base64::engine::general_purpose::STANDARD_PAD_INDIFFERENT;
use std::io::Cursor;
use std::num::NonZeroU64;
use std::sync::Arc;

const PNG_SIG: [u8; 8] = [0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];

/// Parse a `data:[<mime>][;base64],<payload>` URI, rejecting payloads over `max_bytes`.
pub fn decode_data_uri(uri: &str, max_bytes: usize) -> Option<(String, Vec<u8>)> {
    let trimmed = uri.trim();
    if !trimmed
        .as_bytes()
        .get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case(b"data:"))
    {
        return None;
    }
    let rest = trimmed.get(5..)?;
    let comma = rest.find(',')?;
    let header = &rest[..comma];
    let payload = &rest[comma + 1..];

    let mut is_base64 = false;
    let mut mime = String::from("text/plain");
    let mut first = true;
    for part in header.split(';') {
        let part = part.trim();
        if first {
            first = false;
            if !part.is_empty() && part.contains('/') {
                mime = part.to_ascii_lowercase();
                continue;
            }
        }
        if part.eq_ignore_ascii_case("base64") {
            is_base64 = true;
        }
    }

    if is_base64 {
        let bytes = payload.as_bytes();
        let mut count = 0usize;
        for &b in bytes {
            if !b.is_ascii_whitespace() {
                count += 1;
            }
        }
        let upper = (count as u64).div_ceil(4) * 3;
        if upper > (max_bytes as u64).saturating_add(2) {
            return None;
        }
        let mut clean = Vec::new();
        clean.try_reserve_exact(count).ok()?;
        for &b in bytes {
            if !b.is_ascii_whitespace() {
                clean.push(b);
            }
        }
        let decoded = STANDARD_PAD_INDIFFERENT.decode(clean.as_slice()).ok()?;
        if decoded.len() > max_bytes {
            return None;
        }
        Some((mime, decoded))
    } else {
        let bytes = payload.as_bytes();
        let mut out = Vec::new();
        out.try_reserve_exact(bytes.len().min(max_bytes)).ok()?;
        let mut i = 0usize;
        while i < bytes.len() {
            if bytes[i] == b'%'
                && let (Some(&h1), Some(&h2)) = (bytes.get(i + 1), bytes.get(i + 2))
                && let (Some(hi), Some(lo)) = (hex_val(h1), hex_val(h2))
            {
                if out.len() >= max_bytes {
                    return None;
                }
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
            if out.len() >= max_bytes {
                return None;
            }
            out.push(bytes[i]);
            i += 1;
        }
        Some((mime, out))
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Whether `bytes` or `path_hint` identify an SVG (or gzip-compressed SVG) resource.
pub fn is_svg_bytes(bytes: &[u8], path_hint: &str) -> bool {
    let lower = path_hint.trim().to_ascii_lowercase();
    if lower.starts_with("data:image/svg+xml") {
        return true;
    }
    let path = lower.split(['?', '#']).next().unwrap_or("");
    let name = path.rsplit('/').next().unwrap_or(path);
    if name.ends_with(".svg") || name.ends_with(".svgz") {
        return true;
    }

    let mut start = 0usize;
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        start = 3;
    }
    while start < bytes.len() && bytes[start].is_ascii_whitespace() {
        start += 1;
    }
    let end = bytes.len().min(start.saturating_add(512));
    let Some(window) = bytes.get(start..end) else {
        return false;
    };
    window.windows(4).any(|w| w.eq_ignore_ascii_case(b"<svg"))
}

/// Read width and height from image headers without decoding pixel data.
pub fn probe_dimensions(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.starts_with(&PNG_SIG) {
        return probe_png(bytes);
    }
    if bytes.starts_with(&[0xFF, 0xD8]) {
        return probe_jpeg(bytes);
    }
    if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        return probe_gif(bytes);
    }
    if bytes.len() >= 12 && bytes.starts_with(b"RIFF") && bytes.get(8..12) == Some(&b"WEBP"[..]) {
        return probe_webp(bytes);
    }
    None
}

fn probe_png(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.get(12..16) != Some(&b"IHDR"[..]) {
        return None;
    }
    let w = read_be_u32(bytes, 16)?;
    let h = read_be_u32(bytes, 20)?;
    if w == 0 || h == 0 { None } else { Some((w, h)) }
}

fn probe_jpeg(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 1 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        while i < bytes.len() && bytes[i] == 0xFF {
            i += 1;
        }
        let marker = *bytes.get(i)?;
        i += 1;
        if marker == 0x00 || marker == 0xD8 {
            continue;
        }
        if marker == 0xD9 || marker == 0xDA {
            return None;
        }
        if marker == 0x01 || (0xD0..=0xD7).contains(&marker) {
            continue;
        }
        let len = usize::from(read_be_u16(bytes, i)?);
        if len < 2 || i.checked_add(len)? > bytes.len() {
            return None;
        }
        if is_sof_marker(marker) {
            if len < 7 {
                return None;
            }
            let h = u32::from(read_be_u16(bytes, i + 3)?);
            let w = u32::from(read_be_u16(bytes, i + 5)?);
            return if w == 0 || h == 0 { None } else { Some((w, h)) };
        }
        i += len;
    }
    None
}

fn is_sof_marker(m: u8) -> bool {
    matches!(m, 0xC0..=0xC3 | 0xC5..=0xC7 | 0xC9..=0xCB | 0xCD..=0xCF)
}

fn probe_gif(bytes: &[u8]) -> Option<(u32, u32)> {
    let w = u32::from(read_le_u16(bytes, 6)?);
    let h = u32::from(read_le_u16(bytes, 8)?);
    if w == 0 || h == 0 { None } else { Some((w, h)) }
}

fn probe_webp(bytes: &[u8]) -> Option<(u32, u32)> {
    let kind = bytes.get(12..16)?;
    if kind == &b"VP8 "[..] {
        if bytes.get(23..26) != Some(&[0x9D, 0x01, 0x2A][..]) {
            return None;
        }
        let w = u32::from(read_le_u16(bytes, 26)? & 0x3FFF);
        let h = u32::from(read_le_u16(bytes, 28)? & 0x3FFF);
        if w == 0 || h == 0 { None } else { Some((w, h)) }
    } else if kind == &b"VP8L"[..] {
        if *bytes.get(20)? != 0x2F {
            return None;
        }
        let bits = read_le_u32(bytes, 21)?;
        let w = (bits & 0x3FFF) + 1;
        let h = ((bits >> 14) & 0x3FFF) + 1;
        if w == 0 || h == 0 { None } else { Some((w, h)) }
    } else if kind == &b"VP8X"[..] {
        let w = read_le_u24(bytes, 24)? + 1;
        let h = read_le_u24(bytes, 27)? + 1;
        if w == 0 || h == 0 { None } else { Some((w, h)) }
    } else {
        None
    }
}

fn read_be_u16(bytes: &[u8], off: usize) -> Option<u16> {
    let s = bytes.get(off..off.checked_add(2)?)?;
    Some(u16::from_be_bytes([s[0], s[1]]))
}

fn read_le_u16(bytes: &[u8], off: usize) -> Option<u16> {
    let s = bytes.get(off..off.checked_add(2)?)?;
    Some(u16::from_le_bytes([s[0], s[1]]))
}

fn read_be_u32(bytes: &[u8], off: usize) -> Option<u32> {
    let s = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_be_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_le_u32(bytes: &[u8], off: usize) -> Option<u32> {
    let s = bytes.get(off..off.checked_add(4)?)?;
    Some(u32::from_le_bytes([s[0], s[1], s[2], s[3]]))
}

fn read_le_u24(bytes: &[u8], off: usize) -> Option<u32> {
    let s = bytes.get(off..off.checked_add(3)?)?;
    Some(u32::from(s[0]) | (u32::from(s[1]) << 8) | (u32::from(s[2]) << 16))
}

#[derive(Clone, Copy)]
enum Format {
    Png,
    Jpeg,
    Gif,
    Webp,
}

fn detect_format(bytes: &[u8]) -> Option<Format> {
    if bytes.starts_with(&PNG_SIG) {
        Some(Format::Png)
    } else if bytes.starts_with(&[0xFF, 0xD8]) {
        Some(Format::Jpeg)
    } else if bytes.starts_with(b"GIF87a") || bytes.starts_with(b"GIF89a") {
        Some(Format::Gif)
    } else if bytes.len() >= 12
        && bytes.starts_with(b"RIFF")
        && bytes.get(8..12) == Some(&b"WEBP"[..])
    {
        Some(Format::Webp)
    } else {
        None
    }
}

struct RawRgba {
    width: u32,
    height: u32,
    data: Vec<u8>,
}

/// Decode a PNG, JPEG, GIF, or WebP raster to straight-alpha RGBA8 within `limits`.
pub fn decode_raster(
    bytes: &[u8],
    limits: &Limits,
    max_dim_hint: Option<u32>,
    cancel: Option<CancelFn<'_>>,
) -> Result<DecodedImage> {
    if let Some(f) = cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    if bytes.is_empty() {
        return Err(Error::invalid("empty image"));
    }
    if bytes.len() as u64 > limits.max_entry_bytes {
        return Err(Error::limit("image input exceeds limit"));
    }
    if limits.max_image_dim == 0 || limits.max_image_pixels == 0 {
        return Err(Error::limit("image dimensions exceed limits"));
    }
    let fmt = detect_format(bytes).ok_or_else(|| Error::unsupported("image format"))?;
    let dims = probe_dimensions(bytes).ok_or_else(|| Error::invalid("image header"))?;
    let max_dim = limits.max_image_dim.min(u32::from(u16::MAX)).max(1);
    if !matches!(fmt, Format::Jpeg) {
        check_dims(dims.0, dims.1, max_dim, limits.max_image_pixels)?;
    }

    let raw = match fmt {
        Format::Png => decode_png(bytes, limits, max_dim, cancel)?,
        Format::Jpeg => decode_jpeg(bytes, dims, limits, max_dim, max_dim_hint, cancel)?,
        Format::Gif => decode_gif(bytes, limits, max_dim, cancel)?,
        Format::Webp => decode_webp(bytes, limits, max_dim, cancel)?,
    };
    finalize_image(raw, limits, max_dim_hint)
}

fn check_dims(width: u32, height: u32, max_dim: u32, max_pixels: u64) -> Result<()> {
    if width == 0 || height == 0 {
        return Err(Error::invalid("empty image"));
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| Error::limit("image pixels overflow"))?;
    if width > max_dim || height > max_dim || pixels > max_pixels {
        return Err(Error::limit("image dimensions exceed limits"));
    }
    Ok(())
}

fn zeroed_bytes(len: usize) -> Result<Vec<u8>> {
    let mut v = Vec::new();
    v.try_reserve_exact(len)
        .map_err(|_| Error::limit("image allocation failed"))?;
    v.resize(len, 0);
    Ok(v)
}

fn usize_from_u64(value: u64) -> Result<usize> {
    usize::try_from(value).map_err(|_| Error::limit("image size overflow"))
}

fn decode_png(
    bytes: &[u8],
    limits: &Limits,
    max_dim: u32,
    cancel: Option<CancelFn<'_>>,
) -> Result<RawRgba> {
    let cap = limits
        .max_image_pixels
        .max(1)
        .saturating_mul(4)
        .saturating_add(8 * 1024 * 1024)
        .min(usize::MAX as u64) as usize;
    let mut decoder = png::Decoder::new_with_limits(Cursor::new(bytes), png::Limits { bytes: cap });
    decoder.set_transformations(
        png::Transformations::EXPAND | png::Transformations::STRIP_16 | png::Transformations::ALPHA,
    );
    decoder.set_ignore_text_chunk(true);
    decoder.set_ignore_iccp_chunk(true);
    let mut reader = decoder
        .read_info()
        .map_err(|_| Error::invalid("PNG header or stream"))?;
    let (width, height) = {
        let info = reader.info();
        (info.width, info.height)
    };
    check_dims(width, height, max_dim, limits.max_image_pixels)?;
    let size = reader
        .output_buffer_size()
        .ok_or_else(|| Error::limit("PNG size overflow"))?;
    let mut buf = zeroed_bytes(size)?;
    let out = reader
        .next_frame(&mut buf)
        .map_err(|_| Error::invalid("PNG data"))?;
    if let Some(f) = cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    if out.width != width || out.height != height {
        return Err(Error::unsupported("animated PNG subframe"));
    }
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| Error::limit("PNG pixels overflow"))?;
    let n = usize_from_u64(pixels)?;
    let used = out.buffer_size().min(buf.len());
    let data = match out.color_type {
        png::ColorType::Rgba => {
            let n4 = n.checked_mul(4).ok_or_else(|| Error::limit("PNG buffer"))?;
            if used != n4 {
                return Err(Error::invalid("PNG pixel count"));
            }
            buf.truncate(n4);
            buf
        }
        png::ColorType::GrayscaleAlpha => {
            if used != n.checked_mul(2).ok_or_else(|| Error::limit("PNG buffer"))? {
                return Err(Error::invalid("PNG pixel count"));
            }
            let mut rgba =
                zeroed_bytes(n.checked_mul(4).ok_or_else(|| Error::limit("PNG buffer"))?)?;
            for (src, dst) in buf[..used]
                .as_chunks::<2>()
                .0
                .iter()
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
            {
                dst[0] = src[0];
                dst[1] = src[0];
                dst[2] = src[0];
                dst[3] = src[1];
            }
            rgba
        }
        png::ColorType::Rgb => {
            if used != n.checked_mul(3).ok_or_else(|| Error::limit("PNG buffer"))? {
                return Err(Error::invalid("PNG pixel count"));
            }
            let mut rgba =
                zeroed_bytes(n.checked_mul(4).ok_or_else(|| Error::limit("PNG buffer"))?)?;
            for (src, dst) in buf[..used]
                .as_chunks::<3>()
                .0
                .iter()
                .zip(rgba.as_chunks_mut::<4>().0.iter_mut())
            {
                dst[0] = src[0];
                dst[1] = src[1];
                dst[2] = src[2];
                dst[3] = 255;
            }
            rgba
        }
        png::ColorType::Grayscale => {
            if used != n {
                return Err(Error::invalid("PNG pixel count"));
            }
            let mut rgba =
                zeroed_bytes(n.checked_mul(4).ok_or_else(|| Error::limit("PNG buffer"))?)?;
            for (src, dst) in buf[..used].iter().zip(rgba.as_chunks_mut::<4>().0.iter_mut()) {
                dst[0] = *src;
                dst[1] = *src;
                dst[2] = *src;
                dst[3] = 255;
            }
            rgba
        }
        png::ColorType::Indexed => return Err(Error::unsupported("indexed PNG without expansion")),
    };
    Ok(RawRgba {
        width,
        height,
        data,
    })
}

fn choose_jpeg_denom(
    width: u32,
    height: u32,
    limits: &Limits,
    max_dim: u32,
    max_dim_hint: Option<u32>,
) -> Option<usize> {
    let hint = max_dim_hint.filter(|m| *m >= 64);
    let mut best_fit = None;
    for denom in [8usize, 4, 2, 1] {
        let sw = (u64::from(width)).div_ceil(denom as u64);
        let sh = (u64::from(height)).div_ceil(denom as u64);
        if sw == 0 || sh == 0 {
            continue;
        }
        if sw > u64::from(max_dim) || sh > u64::from(max_dim) {
            continue;
        }
        let pixels = sw.checked_mul(sh)?;
        if pixels > limits.max_image_pixels {
            continue;
        }
        best_fit = Some(denom);
        if let Some(md) = hint
            && sw.max(sh) >= u64::from(md)
        {
            return Some(denom);
        }
    }
    best_fit
}

fn decode_jpeg(
    bytes: &[u8],
    dims: (u32, u32),
    limits: &Limits,
    max_dim: u32,
    max_dim_hint: Option<u32>,
    cancel: Option<CancelFn<'_>>,
) -> Result<RawRgba> {
    let denom = choose_jpeg_denom(dims.0, dims.1, limits, max_dim, max_dim_hint)
        .ok_or_else(|| Error::limit("JPEG dimensions exceed limits"))?;
    let options = zune_jpeg::zune_core::options::DecoderOptions::default()
        .jpeg_set_out_colorspace(zune_jpeg::zune_core::colorspace::ColorSpace::RGB)
        .set_max_width(usize::from(u16::MAX))
        .set_max_height(usize::from(u16::MAX));
    let mut decoder = zune_jpeg::JpegDecoder::new_with_options(Cursor::new(bytes), options);
    if denom != 1 {
        let _ = decoder.set_scale_denom(denom);
    }
    decoder
        .decode_headers()
        .map_err(|_| Error::invalid("JPEG header"))?;
    let coeff_budget = limits
        .max_image_pixels
        .saturating_mul(8)
        .min(512 * 1024 * 1024);
    if let Some(coeffs) = decoder.scaled_coefficients_len(denom)
        && coeffs as u64 > coeff_budget
    {
        return Err(Error::limit("JPEG coefficients exceed limit"));
    }
    if let Some(f) = cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    let (out_w, out_h) = decoder
        .output_dimensions()
        .ok_or_else(|| Error::invalid("JPEG dimensions"))?;
    let width = u32::try_from(out_w).map_err(|_| Error::limit("JPEG width overflow"))?;
    let height = u32::try_from(out_h).map_err(|_| Error::limit("JPEG height overflow"))?;
    check_dims(width, height, max_dim, limits.max_image_pixels)?;
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| Error::limit("JPEG pixels overflow"))?;
    let rgb_len = usize_from_u64(
        pixels
            .checked_mul(3)
            .ok_or_else(|| Error::limit("JPEG pixels overflow"))?,
    )?;
    let mut rgb = zeroed_bytes(rgb_len)?;
    decoder
        .decode_into(&mut rgb)
        .map_err(|_| Error::invalid("JPEG data"))?;
    if let Some(f) = cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    let rgba_len = usize_from_u64(
        pixels
            .checked_mul(4)
            .ok_or_else(|| Error::limit("JPEG pixels overflow"))?,
    )?;
    let mut rgba = Vec::new();
    rgba.try_reserve_exact(rgba_len)
        .map_err(|_| Error::limit("JPEG allocation failed"))?;
    for px in rgb.as_chunks::<3>().0 {
        rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
    }
    Ok(RawRgba {
        width,
        height,
        data: rgba,
    })
}

fn decode_gif(
    bytes: &[u8],
    limits: &Limits,
    max_dim: u32,
    cancel: Option<CancelFn<'_>>,
) -> Result<RawRgba> {
    let mut opts = gif::DecodeOptions::new();
    opts.set_color_output(gif::ColorOutput::RGBA);
    let mem = limits
        .max_image_pixels
        .max(1)
        .saturating_mul(4)
        .saturating_add(1024 * 1024)
        .clamp(1, usize::MAX as u64);
    if let Some(nz) = NonZeroU64::new(mem) {
        opts.set_memory_limit(gif::MemoryLimit::Bytes(nz));
    }
    let mut decoder = opts
        .read_info(Cursor::new(bytes))
        .map_err(|_| Error::invalid("GIF header"))?;
    let canvas_w = u32::from(decoder.width());
    let canvas_h = u32::from(decoder.height());
    check_dims(canvas_w, canvas_h, max_dim, limits.max_image_pixels)?;
    let (fw, fh, left, top) = {
        let info = decoder
            .next_frame_info()
            .map_err(|_| Error::invalid("GIF frame"))?
            .ok_or_else(|| Error::invalid("empty GIF"))?;
        (
            u32::from(info.width),
            u32::from(info.height),
            u32::from(info.left),
            u32::from(info.top),
        )
    };
    if fw == 0 || fh == 0 {
        return Err(Error::invalid("empty GIF frame"));
    }
    if fw > max_dim || fh > max_dim || u64::from(fw) * u64::from(fh) > limits.max_image_pixels {
        return Err(Error::limit("GIF frame dimensions exceed limits"));
    }
    let needed = decoder.buffer_size();
    let expect = usize_from_u64(
        u64::from(fw)
            .checked_mul(u64::from(fh))
            .and_then(|p| p.checked_mul(4))
            .ok_or_else(|| Error::limit("GIF frame overflow"))?,
    )?;
    if needed != expect {
        return Err(Error::invalid("GIF frame size"));
    }
    let mut frame = zeroed_bytes(needed)?;
    decoder
        .read_into_buffer(&mut frame)
        .map_err(|_| Error::invalid("GIF data"))?;
    if let Some(f) = cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    let canvas_w_us = usize_from_u64(u64::from(canvas_w))?;
    let canvas_h_us = usize_from_u64(u64::from(canvas_h))?;
    let canvas_len = usize_from_u64(
        u64::from(canvas_w)
            .checked_mul(u64::from(canvas_h))
            .and_then(|p| p.checked_mul(4))
            .ok_or_else(|| Error::limit("GIF canvas overflow"))?,
    )?;
    let mut canvas = zeroed_bytes(canvas_len)?;
    let fw_us = usize_from_u64(u64::from(fw))?;
    let fh_us = usize_from_u64(u64::from(fh))?;
    for fy in 0..fh_us {
        let dy = top as usize + fy;
        if dy >= canvas_h_us {
            continue;
        }
        for fx in 0..fw_us {
            let dx = left as usize + fx;
            if dx >= canvas_w_us {
                continue;
            }
            let si = (fy * fw_us + fx) * 4;
            let di = (dy * canvas_w_us + dx) * 4;
            if let (Some(src), Some(dst)) = (frame.get(si..si + 4), canvas.get_mut(di..di + 4)) {
                dst.copy_from_slice(src);
            }
        }
    }
    Ok(RawRgba {
        width: canvas_w,
        height: canvas_h,
        data: canvas,
    })
}

fn decode_webp(
    bytes: &[u8],
    limits: &Limits,
    max_dim: u32,
    cancel: Option<CancelFn<'_>>,
) -> Result<RawRgba> {
    let mut decoder = image_webp::WebPDecoder::new(Cursor::new(bytes))
        .map_err(|_| Error::invalid("WebP header"))?;
    let (width, height) = decoder.dimensions();
    check_dims(width, height, max_dim, limits.max_image_pixels)?;
    let has_alpha = decoder.has_alpha();
    let size = decoder
        .output_buffer_size()
        .ok_or_else(|| Error::limit("WebP size overflow"))?;
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| Error::limit("WebP pixels overflow"))?;
    let channels = if has_alpha { 4u64 } else { 3u64 };
    let expected = usize_from_u64(
        pixels
            .checked_mul(channels)
            .ok_or_else(|| Error::limit("WebP pixels overflow"))?,
    )?;
    if size != expected {
        return Err(Error::invalid("WebP buffer size"));
    }
    let mut buf = zeroed_bytes(size)?;
    decoder
        .read_image(&mut buf)
        .map_err(|_| Error::invalid("WebP data"))?;
    if let Some(f) = cancel
        && f()
    {
        return Err(Error::Cancelled);
    }
    let data = if has_alpha {
        buf
    } else {
        let rgba_len = usize_from_u64(
            pixels
                .checked_mul(4)
                .ok_or_else(|| Error::limit("WebP pixels overflow"))?,
        )?;
        let mut rgba = Vec::new();
        rgba.try_reserve_exact(rgba_len)
            .map_err(|_| Error::limit("WebP allocation failed"))?;
        for px in buf.as_chunks::<3>().0 {
            rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
        }
        rgba
    };
    Ok(RawRgba {
        width,
        height,
        data,
    })
}

fn finalize_image(
    raw: RawRgba,
    limits: &Limits,
    max_dim_hint: Option<u32>,
) -> Result<DecodedImage> {
    let max_allowed = limits.max_image_dim.min(u32::from(u16::MAX)).max(1);
    let cur_w = raw.width;
    let cur_h = raw.height;
    let cur_max = f64::from(cur_w.max(cur_h));
    let mut scale = 1.0f64;
    if cur_max > f64::from(max_allowed) {
        scale = f64::from(max_allowed) / cur_max;
    }
    if let Some(md) = max_dim_hint.filter(|m| *m >= 64) {
        let target = (u64::from(md) * 2).min(u64::from(max_allowed)).max(1) as f64;
        if cur_max > target {
            scale = scale.min(target / cur_max);
        }
    }
    let pixels = u64::from(cur_w).saturating_mul(u64::from(cur_h));
    let max_pixels = limits.max_image_pixels.max(1);
    if pixels > max_pixels {
        let s = (max_pixels as f64 / pixels as f64).sqrt();
        if s < scale {
            scale = s;
        }
    }

    let out = if scale < 1.0 && (cur_w > 1 || cur_h > 1) {
        let mut nw =
            ((f64::from(cur_w) * scale).round() as i64).clamp(1, i64::from(max_allowed)) as u32;
        let mut nh =
            ((f64::from(cur_h) * scale).round() as i64).clamp(1, i64::from(max_allowed)) as u32;
        while u64::from(nw).saturating_mul(u64::from(nh)) > max_pixels && (nw > 1 || nh > 1) {
            if nw >= nh && nw > 1 {
                nw -= 1;
            } else if nh > 1 {
                nh -= 1;
            } else {
                break;
            }
        }
        if nw < cur_w || nh < cur_h {
            downsample_box(&raw, nw, nh)?
        } else {
            raw
        }
    } else {
        raw
    };
    let has_alpha = out.data.as_chunks::<4>().0.iter().any(|px| px[3] != 255);
    Ok(DecodedImage {
        width: out.width,
        height: out.height,
        rgba: Arc::from(out.data),
        has_alpha,
    })
}

fn downsample_box(src: &RawRgba, nw: u32, nh: u32) -> Result<RawRgba> {
    let w = src.width as usize;
    let h = src.height as usize;
    let nw_us = nw as usize;
    let nh_us = nh as usize;
    if nw_us == 0 || nh_us == 0 || nw_us > w || nh_us > h {
        return Err(Error::invalid("downsample size"));
    }
    if src.data.len() != w.saturating_mul(h).saturating_mul(4) {
        return Err(Error::invalid("image buffer size"));
    }
    let out_len = nw_us
        .checked_mul(nh_us)
        .and_then(|p| p.checked_mul(4))
        .ok_or_else(|| Error::limit("downsample overflow"))?;
    let mut out = zeroed_bytes(out_len)?;
    let mut xb = Vec::new();
    xb.try_reserve_exact(nw_us)
        .map_err(|_| Error::limit("downsample allocation failed"))?;
    for ox in 0..nw_us {
        xb.push((ox * w / nw_us, (ox + 1) * w / nw_us));
    }
    let mut yb = Vec::new();
    yb.try_reserve_exact(nh_us)
        .map_err(|_| Error::limit("downsample allocation failed"))?;
    for oy in 0..nh_us {
        yb.push((oy * h / nh_us, (oy + 1) * h / nh_us));
    }
    let src_data = &src.data;
    for (oy, &(sy0, sy1)) in yb.iter().enumerate() {
        for (ox, &(sx0, sx1)) in xb.iter().enumerate() {
            let mut sa = 0u64;
            let mut sr = 0u64;
            let mut sg = 0u64;
            let mut sb = 0u64;
            let mut count = 0u64;
            for sy in sy0..sy1 {
                let row = sy * w * 4;
                for sx in sx0..sx1 {
                    let i = row + sx * 4;
                    if let Some(px) = src_data.get(i..i + 4) {
                        let a = u64::from(px[3]);
                        sr += u64::from(px[0]) * a;
                        sg += u64::from(px[1]) * a;
                        sb += u64::from(px[2]) * a;
                        sa += a;
                        count += 1;
                    }
                }
            }
            let o = (oy * nw_us + ox) * 4;
            if let Some(dst) = out.get_mut(o..o + 4)
                && sa > 0
                && count > 0
            {
                dst[0] = ((sr + sa / 2) / sa).min(255) as u8;
                dst[1] = ((sg + sa / 2) / sa).min(255) as u8;
                dst[2] = ((sb + sa / 2) / sa).min(255) as u8;
                dst[3] = ((sa + count / 2) / count).min(255) as u8;
            }
        }
    }
    Ok(RawRgba {
        width: nw,
        height: nh,
        data: out,
    })
}
