//! Page-1 PDF thumbnail rendering into a top-down BGRA32 DIB.

use std::time::Duration;

use reader_core::{CancelToken, Document, PixelRect, RenderRequest};

use crate::dib::{BgraBitmap, fit_within, rgba_to_bgra_premultiplied};
use crate::error::ShellError;
use crate::limits::{DEFAULT_THUMBNAIL_TIMEOUT, MAX_THUMBNAIL_PIXELS, MAX_THUMBNAIL_SIDE};
use crate::stream::run_with_deadline;

/// Tuning and safety bounds for [`render_thumbnail`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ThumbnailOptions {
    pub max_side: u32,
    pub max_pixels: u64,
    pub timeout: Duration,
}

impl Default for ThumbnailOptions {
    fn default() -> Self {
        Self {
            max_side: MAX_THUMBNAIL_SIDE,
            max_pixels: MAX_THUMBNAIL_PIXELS,
            timeout: DEFAULT_THUMBNAIL_TIMEOUT,
        }
    }
}

/// Opens `bytes` and renders page 1 (index 0) to fit within `cx x cx` pixels, preserving aspect
/// ratio (including `/Rotate` and `/CropBox`).
pub fn render_thumbnail(
    bytes: Vec<u8>,
    cx: u32,
    opts: &ThumbnailOptions,
    cancel: &CancelToken,
) -> Result<BgraBitmap, ShellError> {
    if bytes.is_empty() {
        return Err(ShellError::Empty);
    }
    if cx == 0 {
        return Err(ShellError::InvalidArgument("thumbnail size cx must be non-zero".into()));
    }
    if cancel.is_cancelled() {
        return Err(ShellError::Cancelled);
    }
    // Note: Document::from_bytes is lazy (header/xref only) and does not take a CancelToken;
    // it is bounded by reader-core's stream-decode, filter-count and object-depth limits.
    let doc = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| Document::from_bytes(bytes, None)))
        .map_err(|_| ShellError::Panicked)??;
    render_thumbnail_from_doc(&doc, cx, opts, cancel)
}

/// Renders page 1 of an already-opened [`Document`] to fit within `cx x cx` pixels.
pub fn render_thumbnail_from_doc(
    doc: &Document,
    cx: u32,
    opts: &ThumbnailOptions,
    cancel: &CancelToken,
) -> Result<BgraBitmap, ShellError> {
    if cx == 0 {
        return Err(ShellError::InvalidArgument("thumbnail size cx must be non-zero".into()));
    }
    if doc.page_count() == 0 {
        return Err(ShellError::NoPages);
    }
    let max_side = opts.max_side.clamp(1, MAX_THUMBNAIL_SIDE);
    let max_pixels = opts.max_pixels.clamp(1, MAX_THUMBNAIL_PIXELS);
    let side = cx.min(max_side);

    let page_size = doc.page_size(0)?;
    let (w, h, scale) = fit_within(page_size.w, page_size.h, side, side, max_pixels)?;

    let mut req = RenderRequest::page_f64(0, scale).region(PixelRect::new(0, 0, w, h));
    req.threads = 0;
    req.display_list = false;
    req.annotations = true;
    req.no_zoom = true;
    req.background = [255, 255, 255, 255];

    let rendered = run_with_deadline(opts.timeout, cancel, |tok| Ok(doc.render(&req, tok)?))?;
    let mut dib = rgba_to_bgra_premultiplied(rendered.width, rendered.height, &rendered.data)?;
    dib.truncated = rendered.truncated;
    Ok(dib)
}
