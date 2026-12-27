//! Axis-aligned images whose sample grid doesn't line up with the page.
//! Resizing to an integer size and then transforming that bitmap either filters
//! twice (interpolated) or skips a row/column (nearest). Instead centre each
//! Hermite kernel on the device pixel that will actually display its result.

use fearless_simd::Level;
use hayro_interpret::{ImageData, LumaData};
use kurbo::{Affine, Rect};
use vello_cpu::{PixelMetadata, Pixmap};

// Minimum edge overlap painted by `aliasing_threshold = Some(1)` (vello_cpu rounds
// `coverage * 255 + 0.5`, and GPU `aliased_rect` uses `(1 - 0.5) / 255`).
const LEAST: f64 = 0.5 / 255.0;

// Fixed-point scales for the streamed area filter. Horizontal source overlap
// is kept at 16 bits; vertical source overlap uses 15 bits so the running
// column sums (maximum expansion ratio 256, white = 255) stay within `u32`.
const AREA_X_FULL: u32 = 1 << 16;
const AREA_Y_FULL: u32 = 1 << 15;
const AREA_COVERAGE: u32 = 1 << 16;

// Reductions stronger than fourfold in both axes integrate each device pixel's
// exact source footprint with fewer taps than the radius-one Hermite kernel.
// Gentler reductions stay on the grid-fitted Hermite path.
const AREA_SCALE: f64 = 0.25;

// Keep the transform in f64 through the multiplication: 1600 * 0.3f32
// is just over 480. Allow for roundoff in the division by the source size.
pub(super) fn extent(pixels: u32, scale: f64) -> f64 {
    let size = f64::from(pixels) * scale;
    let nearest = size.round();
    if (size - nearest).abs() <= size * f64::EPSILON {
        nearest
    } else {
        size
    }
}

/// Snaps a rectilinear image transform outward to the whole device pixels that
/// `aliasing_threshold = Some(1)` covers (matching MuPDF's `fz_gridfit_matrix`
/// and PDFium's `GetOuterRect`). Mapping the image evenly across that whole
/// pixel box keeps edge lines and letters from thickening by up to a pixel
/// through `Extend::Pad` while preserving full-pixel coverage where touching
/// images meet. Non-rectilinear transforms and images narrower than a
/// pixel are returned unchanged.
pub(super) fn gridfit(transform: Affine, width: u32, height: u32) -> Affine {
    if width == 0 || height == 0 {
        return transform;
    }
    let [a, b, c, d, x, y] = transform.as_coeffs();
    if ![a, b, c, d, x, y].iter().all(|v| v.is_finite()) {
        return transform;
    }
    let snap_axis = |origin: f64, span: f64, pixels: u32| -> Option<(f64, f64)> {
        let size = extent(pixels, span.abs());
        if size < 1.0 {
            return None;
        }
        let end = origin + size.copysign(span);
        let (lo, hi) = (origin.min(end), origin.max(end));
        let (left, right) = ((lo + LEAST).floor(), (hi - LEAST).ceil());
        let snapped = right - left;
        if !(snapped >= 1.0 && snapped.is_finite()) {
            return None;
        }
        let new_scale = (snapped / f64::from(pixels)).copysign(span);
        let new_origin = if span > 0.0 { left } else { right };
        Some((new_scale, new_origin))
    };
    if b == 0.0 && c == 0.0 && a != 0.0 && d != 0.0 {
        let Some((na, nx)) = snap_axis(x, a, width) else {
            return transform;
        };
        let Some((nd, ny)) = snap_axis(y, d, height) else {
            return transform;
        };
        Affine::new([na, 0.0, 0.0, nd, nx, ny])
    } else if a == 0.0 && d == 0.0 && b != 0.0 && c != 0.0 {
        let Some((nb, ny)) = snap_axis(y, b, width) else {
            return transform;
        };
        let Some((nc, nx)) = snap_axis(x, c, height) else {
            return transform;
        };
        Affine::new([0.0, nb, nc, 0.0, nx, ny])
    } else {
        transform
    }
}

/// With an `alpha` of the image's size (a soft mask, a colour key) the colour is premultiplied
/// in place, and only once the image is known to go on the grid. Hermite's weights are never
/// negative and sum to 256, and colour and alpha round the same way, so the reduced colour
/// never exceeds its alpha.
/// When `target` is `Some((tw, th))`, only destination device pixels inside `[0, tw) x [0, th)`
/// are computed while keeping the full image's exact Hermite kernel phase (bit-identical to
/// reducing the whole image). When `sub` is `Some((origin, full_size))`, `image` holds only the
/// decoded sub-rectangle starting at `origin` in `full_size` and `transform` maps `full_size`.
#[allow(clippy::too_many_arguments)]
pub(super) fn on_grid(
    image: &mut ImageData,
    alpha: Option<&LumaData>,
    transform: Affine,
    night: bool,
    level: Level,
    workers: usize,
    target: Option<(u16, u16)>,
    sub: Option<((u32, u32), (u32, u32))>,
) -> Option<(Pixmap, Affine, Rect)> {
    let (w, h, pixels) = match image {
        ImageData::Rgb(i) => (i.width, i.height, i.data.len() / 3),
        ImageData::Luma(i) => (i.width, i.height, i.data.len()),
    };
    if u64::from(w) * u64::from(h) != pixels as u64 {
        return None;
    }
    if let Some(a) = alpha && (a.width != w || a.height != h || a.data.len() != pixels) {
        return None;
    }
    let (origin, (fw, fh)) = sub.unwrap_or(((0, 0), (w, h)));
    let alpha = alpha.map(|a| &a.data[..]);
    grid(fw, fh, origin, (w, h), transform, target, alpha.is_some(), |horizontal, vertical| {
        if let Some(alpha) = alpha {
            match image {
                ImageData::Rgb(i) => super::image::premultiply_with_alpha::<3>(level, &mut i.data, alpha),
                ImageData::Luma(i) => super::image::premultiply_with_alpha::<1>(level, &mut i.data, alpha),
            }
        }
        Some(match image {
            ImageData::Rgb(i) => reduce_par::<3>(&i.data, alpha, w as usize, horizontal, vertical, false, level, workers),
            ImageData::Luma(i) => reduce_par::<1>(&i.data, alpha, w as usize, horizontal, vertical, night, level, workers),
        })
    })
}

/// A soft mask of another size than its image, as the image's coverage: black premultiplied by
/// the mask, for a `DestIn` layer.
pub(super) fn mask_on_grid(
    mask: &LumaData,
    transform: Affine,
    level: Level,
    workers: usize,
    target: Option<(u16, u16)>,
) -> Option<(Pixmap, Affine, Rect)> {
    let (w, h) = (mask.width, mask.height);
    if u64::from(w) * u64::from(h) != mask.data.len() as u64 {
        return None;
    }
    grid(w, h, (0, 0), (w, h), transform, target, true, |horizontal, vertical| {
        let mut out = reduce_par::<1>(&mask.data, None, w as usize, horizontal, vertical, false, level, workers);
        for p in out.as_chunks_mut::<4>().0 {
            *p = [0, 0, 0, p[0]];
        }
        Some(out)
    })
}

/// Whether `on_grid` can reduce a `w x h` image under `transform` while preserving the full
/// image's sampling phase (axis-aligned without 90-degree rotation, reduced in both axes within
/// `1/256..1.0`, and fitting `u16::MAX / 2`).
pub(super) fn can_grid(w: u32, h: u32, transform: Affine) -> bool {
    let [a, b, c, d, x, y] = transform.as_coeffs();
    if ![a, b, c, d, x, y].iter().all(|v| v.is_finite()) || b != 0.0 || c != 0.0 {
        return false;
    }
    let reduction = 1.0 / 256.0..1.0;
    let (span_x, span_y) = (a.abs(), d.abs());
    if !reduction.contains(&span_x) || !reduction.contains(&span_y) {
        return false;
    }
    let (width, height) = (extent(w, span_x), extent(h, span_y));
    let fits = 1.0..=f64::from(u16::MAX / 2);
    if !fits.contains(&width) || !fits.contains(&height)
        || width >= f64::from(w) || height >= f64::from(h)
    {
        return false;
    }
    let origin_x = if a > 0.0 { x } else { x - width };
    let origin_y = if d > 0.0 { y } else { y - height };
    let left = (origin_x + LEAST).floor();
    let top = (origin_y + LEAST).floor();
    let cols_f = (origin_x + width - LEAST).ceil() - left;
    let rows_f = (origin_y + height - LEAST).ceil() - top;
    if !fits.contains(&cols_f) || !fits.contains(&rows_f) {
        return false;
    }
    let scale_x = cols_f / f64::from(w);
    let scale_y = rows_f / f64::from(h);
    reduction.contains(&scale_x) && reduction.contains(&scale_y)
}

#[allow(clippy::too_many_arguments)]
fn grid(
    w: u32,
    h: u32,
    src_origin: (u32, u32),
    src_avail: (u32, u32),
    transform: Affine,
    target: Option<(u16, u16)>,
    transparent: bool,
    render: impl FnOnce(&Axis, &Axis) -> Option<Vec<u8>>,
) -> Option<(Pixmap, Affine, Rect)> {
    let [a, b, c, d, x, y] = transform.as_coeffs();
    if ![a, b, c, d, x, y].iter().all(|v| v.is_finite()) || b != 0.0 || c != 0.0 {
        return None;
    }
    // One unit of a fixed-point weight is 1/256. Leave reductions finer
    // than that, enlargements and non-axis-aligned transforms to the general scaler.
    let reduction = 1.0 / 256.0..1.0;
    let (span_x, span_y) = (a.abs(), d.abs());
    if !reduction.contains(&span_x) || !reduction.contains(&span_y) {
        return None;
    }
    let (width, height) = (extent(w, span_x), extent(h, span_y));
    let fits = 1.0..=f64::from(u16::MAX / 2);
    if !fits.contains(&width) || !fits.contains(&height)
        || width >= f64::from(w) || height >= f64::from(h)
    {
        return None;
    }

    // Cover every whole device pixel the image touches (matching `aliasing_threshold = Some(1)`
    // and GPU `aliased_rect`), mapping the source evenly across those pixels so `Extend::Pad`
    // never repeats edge texels into partial edge pixels.
    let origin_x = if a > 0.0 { x } else { x - width };
    let origin_y = if d > 0.0 { y } else { y - height };
    let left = (origin_x + LEAST).floor();
    let top = (origin_y + LEAST).floor();
    let cols_f = (origin_x + width - LEAST).ceil() - left;
    let rows_f = (origin_y + height - LEAST).ceil() - top;
    if !fits.contains(&cols_f) || !fits.contains(&rows_f) {
        return None;
    }
    let cols = cols_f as u16;
    let rows = rows_f as u16;
    let scale_x = f64::from(cols) / f64::from(w);
    let scale_y = f64::from(rows) / f64::from(h);
    if !reduction.contains(&scale_x) || !reduction.contains(&scale_y) {
        return None;
    }
    let (dx0, out_cols, dy0, out_rows) = if let Some((tw, th)) = target {
        let x0 = (0.0 - left).max(0.0).min(cols_f) as usize;
        let x1 = (f64::from(tw) - left).max(0.0).min(cols_f) as usize;
        let y0 = (0.0 - top).max(0.0).min(rows_f) as usize;
        let y1 = (f64::from(th) - top).max(0.0).min(rows_f) as usize;
        if x0 >= x1 || y0 >= y1 {
            return None;
        }
        (x0, (x1 - x0) as u16, y0, (y1 - y0) as u16)
    } else {
        (0, cols, 0, rows)
    };
    if (out_cols as usize).checked_mul(out_rows as usize)?.checked_mul(4)?
        > hayro_interpret::hayro_syntax::max_decoded_len()
    {
        return None;
    }
    let bounds = Rect::new(0.0, 0.0, f64::from(out_cols), f64::from(out_rows));
    let horizontal = Axis::new_range(w, cols, dx0, out_cols as usize, scale_x, a < 0.0, src_origin.0 as usize, src_avail.0 as usize)?;
    let vertical = Axis::new_range(h, rows, dy0, out_rows as usize, scale_y, d < 0.0, src_origin.1 as usize, src_avail.1 as usize)?;
    let pixels = render(&horizontal, &vertical)?;
    let metadata = PixelMetadata { may_have_transparency: transparent, ..Default::default() };
    Some((Pixmap::from_parts(pixels, out_cols, out_rows, metadata), Affine::translate((left + dx0 as f64, top + dy0 as f64)), bounds))
}

/// Snap a coordinate that is an exact integer up to floating-point roundoff.
fn snap_coordinate(value: f64) -> f64 {
    let nearest = value.round();
    if (value - nearest).abs() <= value.abs().max(1.0) * 64.0 * f64::EPSILON {
        nearest
    } else {
        value
    }
}

fn device_span(origin: f64, scale: f64, pixels: u32) -> Option<(f64, f64)> {
    let end = origin + scale * f64::from(pixels);
    if !origin.is_finite() || !end.is_finite() {
        return None;
    }
    let a = snap_coordinate(origin);
    let b = snap_coordinate(end);
    Some((a.min(b), a.max(b)))
}

/// The integer device pixel range [start, end) the image touches, clipped to
/// the visible target. Returns `None` when nothing is visible.
fn clipped_range(origin: f64, scale: f64, pixels: u32, target: u16) -> Option<(i32, i32)> {
    let (lo, hi) = device_span(origin, scale, pixels)?;
    let target = f64::from(target);
    let left = lo.floor().max(0.0).min(target);
    let right = hi.ceil().max(0.0).min(target);
    if right <= left {
        return None;
    }
    Some((left as i32, right as i32))
}

#[derive(Clone, Copy)]
enum WeightKind {
    /// Overlap in source pixel units, scaled so a full source pixel has
    /// weight `full`.
    Source(u32),
    /// Overlap in device pixel units, scaled to 16 fractional bits.
    Device,
}

/// An exact area-overlap axis: each destination pixel has the source pixels it
/// intersects and their overlap weights. Entries can be ordered in source
/// traversal order (for streaming rows) rather than device order.
struct AreaAxis {
    starts: Vec<usize>,
    counts: Vec<u32>,
    weights: Vec<u32>,
    coverage: Vec<u32>,
    taps: usize,
}

fn build_area_axis(
    src: usize,
    scale: f64,
    origin: f64,
    pixel_start: i32,
    dst_len: usize,
    traversal_reversed: bool,
    kind: WeightKind,
) -> Option<AreaAxis> {
    let end = origin + scale * src as f64;
    let lo = snap_coordinate(origin.min(end));
    let hi = snap_coordinate(origin.max(end));
    let mut entries: Vec<(usize, Vec<u32>, u32)> = Vec::with_capacity(dst_len);
    let mut max_count = 0usize;
    for t in 0..dst_len {
        let dev_index = if traversal_reversed { dst_len - 1 - t } else { t };
        let pixel = f64::from(pixel_start) + dev_index as f64;
        let left = pixel.max(lo);
        let right = (pixel + 1.0).min(hi);
        if right <= left {
            entries.push((0, Vec::new(), 0));
            continue;
        }
        let coverage = (((right - left) * f64::from(AREA_COVERAGE)).round() as u32)
            .min(AREA_COVERAGE);
        let (u_left, u_right) = if scale > 0.0 {
            ((left - origin) / scale, (right - origin) / scale)
        } else {
            ((right - origin) / scale, (left - origin) / scale)
        };
        let u_left = u_left.clamp(0.0, src as f64);
        let u_right = u_right.clamp(0.0, src as f64);
        if u_right <= u_left || src == 0 {
            entries.push((0, Vec::new(), coverage));
            continue;
        }
        let start = (u_left.floor() as usize).min(src - 1);
        let finish = (u_right.ceil() as usize).min(src);
        if finish <= start {
            entries.push((0, Vec::new(), coverage));
            continue;
        }
        let mut weights = Vec::with_capacity(finish - start);
        for s in start..finish {
            let s_lo = s as f64;
            let s_hi = (s + 1) as f64;
            let lo_s = s_lo.max(u_left);
            let hi_s = s_hi.min(u_right);
            let len = (hi_s - lo_s).max(0.0);
            let weight = match kind {
                WeightKind::Source(full) => {
                    if lo_s <= s_lo + 1e-9 && hi_s >= s_hi - 1e-9 {
                        full
                    } else {
                        ((len * f64::from(full)).round() as u32).min(full)
                    }
                }
                WeightKind::Device => {
                    let dev_a = origin + scale * s_lo;
                    let dev_b = origin + scale * s_hi;
                    let (d_lo, d_hi) = if scale > 0.0 {
                        (dev_a.max(left), dev_b.min(right))
                    } else {
                        (dev_b.max(left), dev_a.min(right))
                    };
                    if d_hi <= d_lo {
                        0
                    } else {
                        let q_hi = (d_hi * f64::from(AREA_COVERAGE)).round() as i64;
                        let q_lo = (d_lo * f64::from(AREA_COVERAGE)).round() as i64;
                        (q_hi - q_lo).max(0) as u32
                    }
                }
            };
            weights.push(weight);
        }
        max_count = max_count.max(weights.len());
        entries.push((start, weights, coverage));
    }

    let taps = max_count;
    let mut starts = Vec::with_capacity(dst_len);
    let mut counts = Vec::with_capacity(dst_len);
    let mut coverage = Vec::with_capacity(dst_len);
    let mut weights = vec![0u32; dst_len.checked_mul(taps.max(1))?];
    for (t, (start, entry_weights, cov)) in entries.into_iter().enumerate() {
        starts.push(start);
        counts.push(entry_weights.len() as u32);
        coverage.push(cov);
        if !entry_weights.is_empty() && taps > 0 {
            weights[t * taps..t * taps + entry_weights.len()].copy_from_slice(&entry_weights);
        }
    }
    Some(AreaAxis { starts, counts, weights, coverage, taps })
}

#[inline(always)]
fn coverage_alpha(cov_x: u32, cov_y: u32) -> u8 {
    let alpha = (u64::from(cov_x) * u64::from(cov_y) * 255 + (1u64 << 31)) >> 32;
    alpha.min(255) as u8
}

#[inline(always)]
fn normalize_vertical(row: &mut [u32], factor: u64) {
    const MAX_FIXED: u32 = 255 << 8;
    for value in row.iter_mut() {
        *value = (((u64::from(*value) * factor + (1u64 << 31)) >> 32) as u32).min(MAX_FIXED);
    }
}

#[inline(always)]
fn accumulate_area(row: &mut [u32], src: &[u8], weight: u32) {
    if weight == AREA_Y_FULL {
        for (sum, &v) in row.iter_mut().zip(src) {
            *sum += u32::from(v) << 15;
        }
    } else {
        for (sum, &v) in row.iter_mut().zip(src) {
            *sum += u32::from(v) * weight;
        }
    }
}

#[inline(always)]
fn accumulate_pair_area(a: &mut [u32], b: &mut [u32], src: &[u8], w0: u32, w1: u32) {
    for ((a, b), &v) in a.iter_mut().zip(b).zip(src) {
        let v = u32::from(v);
        *a += v * w0;
        *b += v * w1;
    }
}

#[inline(always)]
fn finish_channel(full: u32, edge: u64, scale: f64, max: u32) -> u8 {
    let total = (u64::from(full) << 16) + edge;
    let value = (total as f64 * scale + 0.5) as u32;
    value.min(max) as u8
}

#[inline(always)]
fn horizontal_area<const N: usize>(
    row: &[u32],
    x: &AreaAxis,
    scale_fixed: f64,
    cov_y: u32,
    dst: &mut [u8],
) {
    let mut offset = 0usize;
    for (((&start, &count), &cov_x), p) in x
        .starts
        .iter()
        .zip(&x.counts)
        .zip(&x.coverage)
        .zip(dst.as_chunks_mut::<4>().0)
    {
        let count = count as usize;
        let alpha = coverage_alpha(cov_x, cov_y);
        if count == 0 {
            *p = [0; 4];
            offset += x.taps;
            continue;
        }
        let weights = &x.weights[offset..offset + count];
        offset += x.taps;
        let mut full = [0u32; N];
        let mut edge = [0u64; N];
        for (k, &weight) in weights.iter().enumerate() {
            let pix = &row[(start + k) * N..][..N];
            if weight == AREA_X_FULL {
                for (sum, &px) in full.iter_mut().zip(pix) {
                    *sum += u32::from(px);
                }
            } else if weight != 0 {
                for (sum, &px) in edge.iter_mut().zip(pix) {
                    *sum += u64::from(px) * u64::from(weight);
                }
            }
        }
        let max = u32::from(alpha);
        if N == 3 {
            *p = [
                finish_channel(full[0], edge[0], scale_fixed, max),
                finish_channel(full[1], edge[1], scale_fixed, max),
                finish_channel(full[2], edge[2], scale_fixed, max),
                alpha,
            ];
        } else {
            let value = finish_channel(full[0], edge[0], scale_fixed, max);
            *p = [value, value, value, alpha];
        }
    }
}

/// Streamed area averaging for an axis-aligned reduction. Rows arrive in source
/// order and are accumulated into the (at most two) overlapping output rows.
#[allow(clippy::too_many_arguments)]
fn streamed_axis_aligned(
    rows: hayro_interpret::ImageRows<'_, '_>,
    w: u32,
    h: u32,
    a: f64,
    d: f64,
    x: f64,
    y: f64,
    target_width: u16,
    target_height: u16,
    guard: &super::Guard,
) -> Option<(Pixmap, Affine, Rect)> {
    let (left, right) = clipped_range(x, a, w, target_width)?;
    let (top, bottom) = clipped_range(y, d, h, target_height)?;
    let cols = usize::try_from(right - left).ok()?;
    let rows_n = usize::try_from(bottom - top).ok()?;
    if cols == 0 || rows_n == 0 || cols > usize::from(u16::MAX) || rows_n > usize::from(u16::MAX) {
        return None;
    }
    let x_axis = build_area_axis(
        w as usize,
        a,
        x,
        left,
        cols,
        false,
        WeightKind::Source(AREA_X_FULL),
    )?;
    let rev_y = d < 0.0;
    let y_axis = build_area_axis(
        h as usize,
        d,
        y,
        top,
        rows_n,
        rev_y,
        WeightKind::Source(AREA_Y_FULL),
    )?;
    if x_axis.taps == 0 || y_axis.taps == 0 {
        return None;
    }

    // Bound the streaming working set: at most `y.taps` active column-sum
    // rows, the output pixmap, and the two axis weight tables.
    // Packed input rows can hold up to eight bytes per pixel (16-bit CMYK),
    // while converted rows hold at most three.
    let stride_bound = (w as usize).checked_mul(8)?;
    let axes_bytes = x_axis
        .taps
        .checked_mul(cols)?
        .checked_add(y_axis.taps.checked_mul(rows_n)?)?
        .checked_mul(4)?;
    let working = (y_axis.taps + 2)
        .checked_mul(stride_bound.checked_add(x_axis.taps.checked_mul(3)?)?)?
        .checked_mul(4)?
        .checked_add(cols.checked_mul(rows_n)?.checked_mul(4)?)?
        .checked_add(axes_bytes)?;
    if working as u64 > hayro_interpret::hayro_syntax::max_decoded_len() as u64 {
        return None;
    }

    // Keep the horizontal area scale in f64 (divided by 2^24 for the 16-bit x-weight
    // and 8-bit y-sum fractional precision) so strong reductions have no 16-bit bias.
    let a_fixed = a.abs() / f64::from(1u32 << 24);
    let y_factor =
        (d.abs() * 256.0 / f64::from(AREA_Y_FULL) * 4_294_967_296.0).round() as u64;

    let mut out = vec![0u8; cols.checked_mul(rows_n)?.checked_mul(4)?];
    let mut sums: Vec<Vec<u32>> = Vec::new();
    let mut first = 0usize;
    let mut line = 0usize;

    let visit = |image: &ImageData| {
        guard.check_cancelled();
        let (src, channels) = match image {
            ImageData::Rgb(i) => (&i.data, 3usize),
            ImageData::Luma(i) => (&i.data, 1usize),
        };
        let stride = src.len();
        let mut pending: Option<(usize, u32)> = None;
        for i in first..y_axis.starts.len() {
            let Some(tap) = line.checked_sub(y_axis.starts[i]) else {
                break;
            };
            let j = i - first;
            if j == sums.len() {
                sums.push(vec![0; stride]);
            }
            let count = y_axis.counts[i] as usize;
            if tap >= count {
                continue;
            }
            let weight = y_axis.weights[i * y_axis.taps + tap];
            if weight == 0 {
                continue;
            }
            if let Some((prev, w0)) = pending.take() {
                let (left, right) = sums.split_at_mut(j);
                accumulate_pair_area(&mut left[prev], &mut right[0], src, w0, weight);
            } else {
                pending = Some((j, weight));
            }
        }
        if let Some((j, weight)) = pending {
            accumulate_area(&mut sums[j], src, weight);
        }
        line += 1;
        while first < y_axis.starts.len()
            && (line == h as usize || line >= y_axis.starts[first] + y_axis.taps)
        {
            normalize_vertical(&mut sums[0], y_factor);
            let dest_row = if rev_y { rows_n - 1 - first } else { first };
            let dst = &mut out[dest_row * cols * 4..][..cols * 4];
            let cov_y = y_axis.coverage[first];
            if channels == 3 {
                horizontal_area::<3>(&sums[0], &x_axis, a_fixed, cov_y, dst);
            } else {
                horizontal_area::<1>(&sums[0], &x_axis, a_fixed, cov_y, dst);
            }
            sums[0].fill(0);
            sums.rotate_left(1);
            first += 1;
        }
    };

    #[cfg(feature = "threads")]
    if rows.packed_len() > hayro_interpret::hayro_syntax::max_decoded_len() as u64 {
        let cancel = guard.clone();
        hayro_interpret::hayro_syntax::FlateRows::parallel_reduction(
            move || cancel.check_cancelled(),
            || rows.for_each(visit),
        )?;
        return finish_streamed(out, cols, rows_n, &x_axis, &y_axis, left, top);
    }
    rows.for_each(visit)?;
    finish_streamed(out, cols, rows_n, &x_axis, &y_axis, left, top)
}

fn finish_streamed(
    pixels: Vec<u8>,
    cols: usize,
    rows_n: usize,
    x_axis: &AreaAxis,
    y_axis: &AreaAxis,
    left: i32,
    top: i32,
) -> Option<(Pixmap, Affine, Rect)> {
    let transparent = x_axis.coverage.iter().any(|&c| c < AREA_COVERAGE)
        || y_axis.coverage.iter().any(|&c| c < AREA_COVERAGE);
    let metadata = PixelMetadata { may_have_transparency: transparent, ..Default::default() };
    let cols = u16::try_from(cols).ok()?;
    let rows = u16::try_from(rows_n).ok()?;
    let bounds = Rect::new(0.0, 0.0, f64::from(cols), f64::from(rows));
    Some((
        Pixmap::from_parts(pixels, cols, rows, metadata),
        Affine::translate((f64::from(left), f64::from(top))),
        bounds,
    ))
}

/// Streamed area averaging for a 90-degree rotation: source rows map onto the
/// device x axis and source columns onto the device y axis.
#[allow(clippy::too_many_arguments)]
fn streamed_rotated(
    rows: hayro_interpret::ImageRows<'_, '_>,
    w: u32,
    h: u32,
    b: f64,
    c: f64,
    x: f64,
    y: f64,
    target_width: u16,
    target_height: u16,
    guard: &super::Guard,
) -> Option<(Pixmap, Affine, Rect)> {
    let (left, right) = clipped_range(x, c, h, target_width)?;
    let (top, bottom) = clipped_range(y, b, w, target_height)?;
    let cols = usize::try_from(right - left).ok()?;
    let rows_n = usize::try_from(bottom - top).ok()?;
    if cols == 0 || rows_n == 0 || cols > usize::from(u16::MAX) || rows_n > usize::from(u16::MAX) {
        return None;
    }
    let rev_x = c < 0.0;
    let x_axis = build_area_axis(
        h as usize,
        c,
        x,
        left,
        cols,
        rev_x,
        WeightKind::Device,
    )?;
    let y_axis = build_area_axis(
        w as usize,
        b,
        y,
        top,
        rows_n,
        false,
        WeightKind::Source(AREA_X_FULL),
    )?;
    if x_axis.taps == 0 || y_axis.taps == 0 {
        return None;
    }

    let axes_bytes = x_axis
        .taps
        .checked_mul(cols)?
        .checked_add(y_axis.taps.checked_mul(rows_n)?)?
        .checked_mul(4)?;
    let working = cols
        .checked_mul(rows_n)?
        .checked_mul(3)?
        .checked_mul(4)?
        .checked_add(rows_n.checked_mul(3)?.checked_mul(4)?)?
        .checked_add(cols.checked_mul(rows_n)?.checked_mul(4)?)?
        .checked_add(axes_bytes)?;
    if working as u64 > hayro_interpret::hayro_syntax::max_decoded_len() as u64 {
        return None;
    }

    let b_fixed = b.abs() / f64::from(1u32 << 8);
    let mut accum: Option<Vec<u32>> = None;
    let mut channels = 0usize;
    let mut row_integral: Vec<u32> = Vec::new();
    let mut first = 0usize;
    let mut line = 0usize;

    let visit = |image: &ImageData| {
        guard.check_cancelled();
        let (src, ch) = match image {
            ImageData::Rgb(i) => (&i.data, 3usize),
            ImageData::Luma(i) => (&i.data, 1usize),
        };
        if accum.is_none() {
            channels = ch;
            accum = Some(vec![0u32; cols * rows_n * ch]);
            row_integral.resize(rows_n * ch, 0);
        } else if channels != ch {
            return;
        }
        horizontal_rotated(&mut row_integral, src, &y_axis, b_fixed, ch);
        let Some(accum) = accum.as_mut() else {
            return;
        };
        for i in first..cols {
            let Some(tap) = line.checked_sub(x_axis.starts[i]) else {
                break;
            };
            if tap >= x_axis.counts[i] as usize {
                continue;
            }
            let weight = x_axis.weights[i * x_axis.taps + tap];
            if weight == 0 {
                continue;
            }
            let dev_col = if rev_x { cols - 1 - i } else { i };
            let dest = &mut accum[dev_col * rows_n * ch..][..rows_n * ch];
            for (a, &b) in dest.iter_mut().zip(&row_integral) {
                *a += b * weight;
            }
        }
        line += 1;
        while first < cols && (line == h as usize || line >= x_axis.starts[first] + x_axis.taps) {
            first += 1;
        }
    };

    #[cfg(feature = "threads")]
    let parallel = rows.packed_len() > hayro_interpret::hayro_syntax::max_decoded_len() as u64;
    #[cfg(not(feature = "threads"))]
    let parallel = false;
    if parallel {
        #[cfg(feature = "threads")]
        {
            let cancel = guard.clone();
            hayro_interpret::hayro_syntax::FlateRows::parallel_reduction(
                move || cancel.check_cancelled(),
                || rows.for_each(visit),
            )?;
        }
    } else {
        rows.for_each(visit)?;
    }

    let accum = accum?;
    let mut pixels = vec![0u8; cols * rows_n * 4];
    for dev_col in 0..cols {
        let t = if rev_x { cols - 1 - dev_col } else { dev_col };
        let cov_x = x_axis.coverage[t];
        let column = &accum[dev_col * rows_n * channels..][..rows_n * channels];
        for dev_row in 0..rows_n {
            let cov_y = y_axis.coverage[dev_row];
            let alpha = coverage_alpha(cov_x, cov_y);
            let pixel = &mut pixels[(dev_row * cols + dev_col) * 4..][..4];
            if channels == 3 {
                let r = ((u64::from(column[dev_row * 3]) + (1u64 << 23)) >> 24) as u32;
                let g = ((u64::from(column[dev_row * 3 + 1]) + (1u64 << 23)) >> 24) as u32;
                let b = ((u64::from(column[dev_row * 3 + 2]) + (1u64 << 23)) >> 24) as u32;
                let max = u32::from(alpha);
                pixel[0] = r.min(max) as u8;
                pixel[1] = g.min(max) as u8;
                pixel[2] = b.min(max) as u8;
                pixel[3] = alpha;
            } else {
                let g = ((u64::from(column[dev_row]) + (1u64 << 23)) >> 24) as u32;
                let g = g.min(u32::from(alpha)) as u8;
                pixel.copy_from_slice(&[g, g, g, alpha]);
            }
        }
    }
    finish_streamed(pixels, cols, rows_n, &x_axis, &y_axis, left, top)
}

#[inline(always)]
fn horizontal_rotated(out: &mut [u32], src: &[u8], y: &AreaAxis, scale_fixed: f64, channels: usize) {
    if channels == 3 {
        horizontal_rotated_impl::<3>(out, src, y, scale_fixed);
    } else {
        horizontal_rotated_impl::<1>(out, src, y, scale_fixed);
    }
}

#[inline(always)]
fn horizontal_rotated_impl<const N: usize>(out: &mut [u32], src: &[u8], y: &AreaAxis, scale_fixed: f64) {
    const MAX_FIXED: u32 = 255 << 8;
    for t in 0..y.starts.len() {
        let start = y.starts[t];
        let count = y.counts[t] as usize;
        let weights = &y.weights[t * y.taps..t * y.taps + count];
        let mut full = [0u32; N];
        let mut edge = [0u64; N];
        for (k, &weight) in weights.iter().enumerate() {
            let pix = &src[(start + k) * N..][..N];
            if weight == AREA_X_FULL {
                for (sum, &px) in full.iter_mut().zip(pix) {
                    *sum += u32::from(px);
                }
            } else if weight != 0 {
                for (sum, &px) in edge.iter_mut().zip(pix) {
                    *sum += u64::from(px) * u64::from(weight);
                }
            }
        }
        for ((&f, &e), slot) in full.iter().zip(&edge).zip(&mut out[t * N..t * N + N]) {
            let total = (u64::from(f) << 16) + e;
            let value = (total as f64 * scale_fixed + 0.5) as u32;
            *slot = value.min(MAX_FIXED);
        }
    }
}

/// Forward-only equivalent of `reduce`: accumulate each input row into the
/// overlapping vertical kernels, rounding only after all their taps. The same
/// horizontal pass then sees exactly the same fixed-point values as in memory.
fn streamed_hermite(
    rows: hayro_interpret::ImageRows<'_, '_>,
    h: u32,
    x: &Axis,
    y: &Axis,
    level: Level,
    guard: &super::Guard,
) -> Option<Vec<u8>> {
    let cols = x.starts.len();
    let mut out = vec![0; cols * y.starts.len() * 4];
    // Kernels are indexed in destination order; a vertical flip numbers them in
    // decreasing source-row order, so walk them in the reverse sequence.
    let mut order: Vec<usize> = (0..y.starts.len()).collect();
    if order.windows(2).any(|w| y.starts[w[0]] > y.starts[w[1]]) {
        order.reverse();
    }
    let mut sums: Vec<Vec<u16>> = Vec::new();
    let mut first = 0usize;
    let mut line = 0usize;
    let visit = |image: &ImageData| {
        guard.check_cancelled();
        let (src, channels) = match image {
            ImageData::Rgb(i) => (&i.data, 3usize),
            ImageData::Luma(i) => (&i.data, 1usize),
        };
        // A radius-one kernel normally contributes to two scanlines.
        // Widen the source once for both, keeping padded or clipped taps
        // on the same path as a single nonzero kernel.
        let mut pending: Option<(usize, u16)> = None;
        for pos in first..order.len() {
            let dest = order[pos];
            let Some(tap) = line.checked_sub(y.starts[dest]) else {
                break;
            };
            let j = pos - first;
            if j == sums.len() {
                sums.push(vec![128; src.len() + x.taps * channels]);
            }
            let weight = y.weights[dest * y.taps + tap];
            if weight == 0 {
                continue;
            }
            if let Some((prev, w0)) = pending.take() {
                let (left, right) = sums.split_at_mut(j);
                fearless_simd::dispatch!(level, _simd => accumulate_pair(&mut left[prev], &mut right[0], src, w0, weight));
            } else {
                pending = Some((j, weight));
            }
        }
        if let Some((j, weight)) = pending {
            fearless_simd::dispatch!(level, _simd => accumulate(&mut sums[j], src, weight));
        }
        line += 1;
        while first < order.len()
            && !sums.is_empty()
            && (line == h as usize || line >= y.starts[order[first]] + y.taps)
        {
            let dest = order[first];
            let dst = &mut out[dest * cols * 4..][..cols * 4];
            fearless_simd::dispatch!(level, _simd => if channels == 3 {
                horizontal::<3>(&sums[0], x, x.taps, false, dst);
            } else {
                horizontal::<1>(&sums[0], x, x.taps, false, dst);
            });
            sums[0].fill(128);
            sums.rotate_left(1);
            first += 1;
        }
    };
    #[cfg(feature = "threads")]
    if rows.packed_len() > hayro_interpret::hayro_syntax::max_decoded_len() as u64 {
        let cancel = guard.clone();
        hayro_interpret::hayro_syntax::FlateRows::parallel_reduction(
            move || cancel.check_cancelled(),
            || rows.for_each(visit),
        )?;
        return Some(out);
    }
    rows.for_each(visit)?;
    Some(out)
}

#[inline(always)]
fn accumulate(row: &mut [u16], src: &[u8], weight: u16) {
    for (sum, &v) in row.iter_mut().zip(src) {
        *sum += u16::from(v) * weight;
    }
}

#[inline(always)]
fn accumulate_pair(a: &mut [u16], b: &mut [u16], src: &[u8], w0: u16, w1: u16) {
    for ((a, b), &v) in a.iter_mut().zip(b).zip(src) {
        let v = u16::from(v);
        *a += v * w0;
        *b += v * w1;
    }
}

pub(super) fn streamed(
    image: &hayro_interpret::RasterImage<'_>,
    transform: Affine,
    target_width: u16,
    target_height: u16,
    force_interpolate: bool,
    level: Level,
    guard: &super::Guard,
) -> Option<(Pixmap, Affine, Rect, vello_cpu::peniko::ImageQuality)> {
    use vello_cpu::peniko::ImageQuality;
    let (w, h) = (image.width(), image.height());
    if w == 0 || h == 0 {
        return None;
    }
    let [a, b, c, d, x, y] = transform.as_coeffs();
    if ![a, b, c, d, x, y].iter().all(|v| v.is_finite()) {
        return None;
    }
    let reduction = 1.0 / 256.0..1.0;
    let rows = image.flate_rows()?;
    if b == 0.0 && c == 0.0 && a != 0.0 && d != 0.0 {
        if !reduction.contains(&a.abs()) || !reduction.contains(&d.abs()) {
            return None;
        }
        // Moderate reductions use the same grid-fitted Hermite reduction as an
        // image small enough to decode in memory; only strong downscales take
        // the exact area filter, whose footprint spans many source pixels.
        let fitted = gridfit(transform, w, h);
        let [fa, _, _, fd, _, _] = fitted.as_coeffs();
        let res = if fa.abs() < AREA_SCALE && fd.abs() < AREA_SCALE {
            streamed_axis_aligned(
                rows,
                w,
                h,
                a,
                d,
                x,
                y,
                target_width,
                target_height,
                guard,
            )?
        } else {
            grid(w, h, (0, 0), (w, h), fitted, Some((target_width, target_height)), false, |x_axis, y_axis| {
                streamed_hermite(rows, h, x_axis, y_axis, level, guard)
            })?
        };
        Some((res.0, res.1, res.2, ImageQuality::Low))
    } else if a == 0.0 && d == 0.0 && b != 0.0 && c != 0.0 {
        if !reduction.contains(&b.abs()) || !reduction.contains(&c.abs()) {
            return None;
        }
        let res = streamed_rotated(
            rows,
            w,
            h,
            b,
            c,
            x,
            y,
            target_width,
            target_height,
            guard,
        )?;
        Some((res.0, res.1, res.2, ImageQuality::Low))
    } else {
        // Non-axis-aligned (rotated or skewed) reduction: stream-reduce in source space to the
        // drawn extent with the same Hermite kernel instead of inflating the whole image into
        // memory before resampling.
        let (x_adv, y_adv) = hayro_interpret::util::x_y_advances(&transform);
        let (sx, sy) = (x_adv.length(), y_adv.length());
        if !reduction.contains(&sx) || !reduction.contains(&sy) {
            return None;
        }
        let fits = 1.0..=f64::from(u16::MAX / 2);
        let (nw_f, nh_f) = (extent(w, sx).ceil(), extent(h, sy).ceil());
        if !fits.contains(&nw_f) || !fits.contains(&nh_f) || nw_f >= f64::from(w) || nh_f >= f64::from(h) {
            return None;
        }
        let (nw, nh) = (nw_f as u16, nh_f as u16);
        let (scale_x, scale_y) = (f64::from(nw) / f64::from(w), f64::from(nh) / f64::from(h));
        if !reduction.contains(&scale_x) || !reduction.contains(&scale_y) {
            return None;
        }
        let limit = hayro_interpret::hayro_syntax::max_decoded_len();
        let out_bytes = (nw as usize).checked_mul(nh as usize)?.checked_mul(4)?;
        let row_work = (w as usize).checked_mul(3)?.checked_mul(2)?.checked_mul(4)?;
        if out_bytes.checked_add(row_work)? > limit {
            return None;
        }
        let x_axis = Axis::new_range(w, nw, 0, nw as usize, scale_x, false, 0, w as usize)?;
        let y_axis = Axis::new_range(h, nh, 0, nh as usize, scale_y, false, 0, h as usize)?;
        let pixels = streamed_hermite(rows, h, &x_axis, &y_axis, level, guard)?;
        let pixmap = Pixmap::from_parts(pixels, nw, nh, PixelMetadata { may_have_transparency: false, ..Default::default() });
        let at = transform * Affine::scale_non_uniform(f64::from(w) / f64::from(nw), f64::from(h) / f64::from(nh));
        let bounds = Rect::new(0.0, 0.0, f64::from(nw), f64::from(nh));
        let quality = if image.interpolate() || force_interpolate { ImageQuality::Medium } else { ImageQuality::Low };
        Some((pixmap, at, bounds, quality))
    }
}

struct Axis {
    starts: Vec<usize>,
    weights: Vec<u16>,
    taps: usize,
}

impl Axis {
    #[allow(clippy::too_many_arguments)]
    fn new_range(
        src: u32,
        full_dst: u16,
        dst_start: usize,
        dst_len: usize,
        scale: f64,
        flip: bool,
        src_offset: usize,
        src_avail: usize,
    ) -> Option<Self> {
        // Radius one in device space. Pad the kernels with zeros to a
        // common even stride to unroll the inner loop once per scanline.
        let taps = ((2.0 / scale).ceil() as usize).next_multiple_of(2);
        let src_len = src as usize;
        let full_len = full_dst as usize;
        let src_end = src_offset.checked_add(src_avail)?;
        let mut starts = Vec::with_capacity(dst_len);
        let mut weights = vec![0; taps.checked_mul(dst_len)?];
        let mut cumulative = vec![0.0; taps];
        for (k, kernel) in weights.chunks_exact_mut(taps).enumerate() {
            let i = dst_start + k;
            // A negative scale mirrors the destination order; the source
            // indices still increase with the source coordinate.
            let pos = if flip { full_len - 1 - i } else { i };
            let centre = pos as f64 + 0.5;
            let start = (((centre - 1.0) / scale + 0.5).floor().max(0.0) as usize).min(src_len);
            let count = taps.min(src_len - start);
            if count > 0 && (start < src_offset || start + count > src_end) {
                return None;
            }
            let mut sum = 0.0;
            for (j, v) in cumulative[..count].iter_mut().enumerate() {
                let t = (((start + j) as f64 + 0.5) * scale - centre).abs().min(1.0);
                sum += (1.0 - t) * (1.0 - t) * (1.0 + 2.0 * t);
                *v = sum;
            }
            // Round cumulative coverage, not individual taps. Weights sum
            // to 256 even at clipped edges: white stays white and u16 suffices.
            if count > 0 && sum > 0.0 {
                let mut prev = 0;
                for j in 0..count {
                    let next = (cumulative[j] * 256.0 / sum).round() as u16;
                    kernel[j] = next - prev;
                    prev = next;
                }
            }
            starts.push(if count > 0 { start - src_offset } else { 0 });
        }
        Some(Self { starts, weights, taps })
    }
}

/// Split large reductions by destination row bands across `workers`; each row
/// is independent, so the output is bit-identical to a single-threaded run.
#[allow(clippy::too_many_arguments)]
fn reduce_par<const N: usize>(
    src: &[u8],
    alpha: Option<&[u8]>,
    width: usize,
    x: &Axis,
    y: &Axis,
    night: bool,
    level: Level,
    workers: usize,
) -> Vec<u8> {
    const MIN_WORK_BYTES: usize = 524_288;
    let cols = x.starts.len();
    let rows = y.starts.len();
    let row_bytes = cols * 4;
    let mut out = vec![0u8; rows * row_bytes];
    let work = (cols * rows).max(src.len() / 2);
    let threads = if workers > 1 && rows >= 16 && work >= MIN_WORK_BYTES {
        workers.min(8).min(rows / 8).min(work / (MIN_WORK_BYTES / 2)).max(1)
    } else {
        1
    };
    if threads <= 1 {
        fearless_simd::dispatch!(level, _simd => reduce_rows::<N>(src, alpha, width, x, &y.starts, &y.weights, y.taps, night, &mut out));
        return out;
    }
    let band = rows.div_ceil(threads);
    let mut starts_it = y.starts.chunks(band);
    let mut weights_it = y.weights.chunks(band * y.taps);
    let mut out_it = out.chunks_mut(band * row_bytes);
    let first = (starts_it.next(), weights_it.next(), out_it.next());
    crate::par::scope(|s| {
        for ((ys, yw), dst) in starts_it.zip(weights_it).zip(out_it) {
            s.spawn(move || {
                fearless_simd::dispatch!(level, _simd => reduce_rows::<N>(src, alpha, width, x, ys, yw, y.taps, night, dst));
            });
        }
        if let (Some(ys), Some(yw), Some(dst)) = first {
            fearless_simd::dispatch!(level, _simd => reduce_rows::<N>(src, alpha, width, x, ys, yw, y.taps, night, dst));
        }
    });
    out
}

// Inline into the SIMD dispatch so the contiguous row sums vectorise at the
// machine's native width. Only a single filtered scanline lives at a time.
#[inline(always)]
#[allow(clippy::too_many_arguments)]
fn reduce_rows<const N: usize>(
    src: &[u8],
    alpha: Option<&[u8]>,
    width: usize,
    x: &Axis,
    y_starts: &[usize],
    y_weights: &[u16],
    y_taps: usize,
    night: bool,
    out: &mut [u8],
) {
    let stride = width * N;
    let mut row = vec![128u16; stride + x.taps * N];
    let mut coverage = vec![128u16; alpha.map_or(0, |_| width + x.taps)];
    // A masked gray image gets the paper's tint in proportion to its alpha, below.
    let tint = night && alpha.is_none();
    for ((&start, weights), dst) in y_starts.iter().zip(y_weights.chunks_exact(y_taps)).zip(out.chunks_exact_mut(x.starts.len() * 4)) {
        vertical(src, stride, start, weights, &mut row);
        // Specialise the common widths; wider kernels use the same loop.
        match x.taps {
            2 => horizontal::<N>(&row, x, 2, tint, dst),
            3 => horizontal::<N>(&row, x, 3, tint, dst),
            4 => horizontal::<N>(&row, x, 4, tint, dst),
            5 => horizontal::<N>(&row, x, 5, tint, dst),
            6 => horizontal::<N>(&row, x, 6, tint, dst),
            8 => horizontal::<N>(&row, x, 8, tint, dst),
            10 => horizontal::<N>(&row, x, 10, tint, dst),
            taps => horizontal::<N>(&row, x, taps, tint, dst),
        }
        if let Some(alpha) = alpha {
            vertical(alpha, width, start, weights, &mut coverage);
            opacity(&coverage, x, night, dst);
        }
    }
}

#[inline(always)]
fn vertical(src: &[u8], stride: usize, start: usize, weights: &[u16], row: &mut [u16]) {
    let mut lines = src[start * stride..].chunks_exact(stride);
    let active = &weights[..weights.len().min(lines.len())];
    // Note: trailing padding in `row[stride..]` stays initialized to 128 from
    // `reduce_rows` (and its corresponding horizontal weights are zero).
    match active {
        &[w0, w1] => {
            let a = lines.next().unwrap();
            let b = lines.next().unwrap();
            for (i, sum) in row[..stride].iter_mut().enumerate() {
                *sum = 128 + a[i] as u16 * w0 + b[i] as u16 * w1;
            }
            return;
        }
        &[w0, w1, w2] => {
            let a = lines.next().unwrap();
            let b = lines.next().unwrap();
            let c = lines.next().unwrap();
            for (i, sum) in row[..stride].iter_mut().enumerate() {
                *sum = 128 + a[i] as u16 * w0 + b[i] as u16 * w1 + c[i] as u16 * w2;
            }
            return;
        }
        _ => {}
    }
    let (groups, tail) = active.as_chunks::<4>();
    row[..stride].fill(128);
    // Accumulate four source rows together to avoid reloading the sums per tap.
    for &[w0, w1, w2, w3] in groups {
        let a = lines.next().unwrap();
        let b = lines.next().unwrap();
        let c = lines.next().unwrap();
        let d = lines.next().unwrap();
        for (i, sum) in row[..stride].iter_mut().enumerate() {
            *sum += a[i] as u16 * w0 + b[i] as u16 * w1 + c[i] as u16 * w2 + d[i] as u16 * w3;
        }
    }
    for (line, &weight) in lines.zip(tail) {
        for (sum, &v) in row[..stride].iter_mut().zip(line) {
            *sum += u16::from(v) * weight;
        }
    }
}

/// The alpha of a row `horizontal` filled with premultiplied colour, with a gray image's paper
/// tint at night as `draw_image` adds it to a resized one.
#[inline(always)]
fn opacity(row: &[u16], x: &Axis, night: bool, dst: &mut [u8]) {
    for ((&first, weights), p) in x.starts.iter().zip(x.weights.chunks_exact(x.taps)).zip(dst.as_chunks_mut::<4>().0) {
        let mut sum = 128u16;
        for (&value, &weight) in row[first..][..x.taps].iter().zip(weights) {
            sum += (value >> 8) * weight;
        }
        let a = (sum >> 8) as u8;
        p[3] = a;
        if night {
            p[2] = p[2].saturating_add(((2 * u16::from(a) + 127) / 255) as u8).min(a);
        }
    }
}

#[inline(always)]
fn horizontal<const N: usize>(row: &[u16], x: &Axis, taps: usize, night: bool, dst: &mut [u8]) {
    for ((&first, weights), p) in x.starts.iter().zip(x.weights.chunks_exact(taps)).zip(dst.as_chunks_mut::<4>().0) {
        let pixels = &row[first * N..][..taps * N];
        *p = if N == 3 {
            // Independent reductions let LLVM widen successive taps
            // (including deinterleaving RGB loads on NEON). As in the
            // vertical pass, even a white kernel fits in 16 bits.
            let [mut r, mut g, mut b] = [128u16; 3];
            for (&[red, green, blue], &weight) in pixels.as_chunks::<3>().0.iter().zip(weights) {
                r += (red >> 8) * weight;
                g += (green >> 8) * weight;
                b += (blue >> 8) * weight;
            }
            [(r >> 8) as u8, (g >> 8) as u8, (b >> 8) as u8, 255]
        } else {
            let mut sum = 128u16;
            for (&value, &weight) in pixels.iter().zip(weights) {
                sum += (value >> 8) * weight;
            }
            let g = (sum >> 8) as u8;
            [g, g, g.saturating_add(if night { 2 } else { 0 }), 255]
        };
    }
}
