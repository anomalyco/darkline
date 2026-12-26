//! Top-down 32-bpp BGRA DIB packing and aspect-ratio-preserving bounded sizing.

use reader_core::{RenderRequest, Size};

use crate::error::ShellError;

/// Alpha semantics of a [`BgraBitmap`], matching Windows `WTS_ALPHATYPE`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AlphaKind {
    /// Every pixel has alpha 255 (`WTSAT_RGB`).
    Opaque,
    /// At least one pixel has alpha < 255 and RGB channels are premultiplied (`WTSAT_ARGB`).
    Premultiplied,
}

/// A top-down 32-bpp BGRA bitmap ready to copy straight into a GDI `CreateDIBSection`
/// (`biBitCount = 32`, `biCompression = BI_RGB`, `biHeight = -(height as i32)`).
#[derive(Clone, PartialEq, Eq)]
pub struct BgraBitmap {
    pub width: u32,
    pub height: u32,
    /// Row stride in bytes (`width * 4`, always 4-byte DWORD-aligned).
    pub stride: usize,
    /// Top-down pixel data, `[B, G, R, A]` per pixel, length `stride * height`.
    pub data: Vec<u8>,
    pub alpha: AlphaKind,
    /// Whether `reader-core` stopped drawing early at its internal drawing budget.
    pub truncated: bool,
}

impl std::fmt::Debug for BgraBitmap {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "BgraBitmap({}x{}, {:?}, truncated={})", self.width, self.height, self.alpha, self.truncated)
    }
}

impl BgraBitmap {
    /// Negative `BITMAPINFOHEADER::biHeight` selecting a top-down DIB.
    pub fn dib_bi_height(&self) -> i32 {
        -(self.height as i32)
    }

    /// Returns the `[B, G, R, A]` pixel at `(x, y)` (origin top-left).
    pub fn pixel(&self, x: u32, y: u32) -> Option<[u8; 4]> {
        if x >= self.width || y >= self.height {
            return None;
        }
        let off = y as usize * self.stride + x as usize * 4;
        Some([self.data[off], self.data[off + 1], self.data[off + 2], self.data[off + 3]])
    }
}

#[inline]
fn premul(channel: u8, alpha: u8) -> u8 {
    // Exact round-to-nearest; for all 0..=255 inputs the result is guaranteed <= alpha.
    ((u16::from(channel) * u16::from(alpha) + 127) / 255) as u8
}

/// Converts a top-down straight-alpha RGBA8 buffer into a top-down premultiplied BGRA32 DIB.
pub fn rgba_to_bgra_premultiplied(width: u32, height: u32, rgba: &[u8]) -> Result<BgraBitmap, ShellError> {
    if width == 0 || height == 0 {
        return Err(ShellError::InvalidArgument("bitmap dimensions must be non-zero".into()));
    }
    if width > i32::MAX as u32 || height > i32::MAX as u32 {
        return Err(ShellError::InvalidArgument("bitmap dimensions exceed i32::MAX".into()));
    }
    let stride = (width as usize)
        .checked_mul(4)
        .ok_or_else(|| ShellError::InvalidArgument("bitmap stride overflow".into()))?;
    let expected = stride
        .checked_mul(height as usize)
        .ok_or_else(|| ShellError::InvalidArgument("bitmap byte size overflow".into()))?;
    if rgba.len() != expected {
        return Err(ShellError::InvalidArgument(format!(
            "rgba length {} does not match {width}x{height} ({expected} bytes)",
            rgba.len()
        )));
    }
    if expected > u32::MAX as usize {
        return Err(ShellError::InvalidArgument("bitmap exceeds u32::MAX bytes for biSizeImage".into()));
    }

    let mut data = Vec::new();
    data.try_reserve_exact(expected).map_err(|_| ShellError::OutOfMemory)?;
    let mut has_alpha = false;
    for px in rgba.as_chunks::<4>().0 {
        let (r, g, b, a) = (px[0], px[1], px[2], px[3]);
        match a {
            255 => data.extend_from_slice(&[b, g, r, 255]),
            0 => {
                has_alpha = true;
                data.extend_from_slice(&[0, 0, 0, 0]);
            }
            _ => {
                has_alpha = true;
                data.extend_from_slice(&[premul(b, a), premul(g, a), premul(r, a), a]);
            }
        }
    }

    Ok(BgraBitmap {
        width,
        height,
        stride,
        data,
        alpha: if has_alpha { AlphaKind::Premultiplied } else { AlphaKind::Opaque },
        truncated: false,
    })
}

/// Computes an aspect-ratio-preserving `(width, height, scale)` fitting a page of
/// `(page_w, page_h)` points inside `max_w x max_h` pixels and at most `max_pixels` total pixels,
/// while also satisfying [`RenderRequest::fits`].
pub fn fit_within(page_w: f32, page_h: f32, max_w: u32, max_h: u32, max_pixels: u64) -> Result<(u32, u32, f64), ShellError> {
    if !page_w.is_finite() || !page_h.is_finite() || page_w <= 0.0 || page_h <= 0.0 {
        return Err(ShellError::InvalidArgument("page dimensions must be finite and positive".into()));
    }
    if max_w == 0 || max_h == 0 || max_pixels == 0 {
        return Err(ShellError::InvalidArgument("target bounds must be non-zero".into()));
    }

    let cap_side = u16::MAX as u32 - 3;
    let max_w = max_w.min(cap_side);
    let max_h = max_h.min(cap_side);
    let max_pixels = max_pixels.min(1u64 << 28);

    let pw = f64::from(page_w);
    let ph = f64::from(page_h);
    let area = pw * ph;
    let by_w = f64::from(max_w) / pw;
    let by_h = f64::from(max_h) / ph;
    let by_area = if area.is_finite() && area > 0.0 {
        ((max_pixels as f64) / area).sqrt()
    } else {
        (max_pixels as f64).sqrt() / pw.max(ph)
    };
    let mut scale = by_w.min(by_h).min(by_area);
    if !scale.is_finite() || scale <= 0.0 {
        return Err(ShellError::InvalidArgument("computed render scale is invalid".into()));
    }

    let size = Size { w: page_w, h: page_h };
    let ok = |w: u32, h: u32| {
        w >= 1 && h >= 1 && w <= max_w && h <= max_h && u64::from(w) * u64::from(h) <= max_pixels && RenderRequest::fits(w, h)
    };

    // Step down if `ceil` inside `full_pixels_f64` nudged a side 1 px past the bound (or if an
    // extreme aspect ratio clamped the short side to 1 px and pushed `w * 1 > max_pixels`).
    let mut dims = RenderRequest::full_pixels_f64(size, scale);
    if !ok(dims.0, dims.1) {
        let max_long = (max_pixels.min(u64::from(max_w.max(max_h)))) as f64;
        if dims.0 == 1 && u64::from(dims.1) > max_pixels {
            scale = scale.min(max_long / ph);
        } else if dims.1 == 1 && u64::from(dims.0) > max_pixels {
            scale = scale.min(max_long / pw);
        }
        dims = RenderRequest::full_pixels_f64(size, scale);
        for _ in 0..64 {
            if ok(dims.0, dims.1) {
                break;
            }
            scale *= 0.99;
            if !scale.is_finite() || scale <= 0.0 {
                break;
            }
            dims = RenderRequest::full_pixels_f64(size, scale);
        }
    }

    if !ok(dims.0, dims.1) {
        let w = dims.0.clamp(1, max_w);
        let h = dims.1.clamp(1, max_h);
        let (w, h) = if u64::from(w) * u64::from(h) > max_pixels {
            if w >= h {
                let nh = h.min(max_pixels.min(u64::from(u32::MAX)) as u32).max(1);
                let nw = (max_pixels / u64::from(nh)).max(1).min(u64::from(max_w)) as u32;
                (nw, nh)
            } else {
                let nw = w.min(max_pixels.min(u64::from(u32::MAX)) as u32).max(1);
                let nh = (max_pixels / u64::from(nw)).max(1).min(u64::from(max_h)) as u32;
                (nw, nh)
            }
        } else {
            (w, h)
        };
        if !scale.is_finite() || scale <= 0.0 {
            return Err(ShellError::InvalidArgument("page aspect ratio cannot be scaled safely".into()));
        }
        return Ok((w, h, scale));
    }

    Ok((dims.0, dims.1, scale))
}
