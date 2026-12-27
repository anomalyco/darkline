use crate::bit_reader::BitWriter;
use crate::filter::FilterResult;
use crate::object::stream::{ImageColorSpace, ImageData, ImageDecodeParams, WindowedImage};
use alloc::borrow::Cow;
use alloc::vec;
use alloc::vec::Vec;
use hayro_jpeg2000::{ColorSpace, DecodeSettings};

impl ImageColorSpace {
    fn num_components(&self) -> u8 {
        match self {
            Self::Gray => 1,
            Self::Rgb => 3,
            Self::Cmyk => 4,
            Self::Unknown(num) => *num,
        }
    }
}

/// Map a window in the PDF image's declared `[0..orig_w] x [0..orig_h]` coordinates onto the
/// current decoded resolution `[0..dec_w] x [0..dec_h]`, padding by one sample when scaled so
/// downstream filtering never clips a boundary texel.
fn map_window(
    window: Option<[u32; 4]>,
    orig_w: u32,
    orig_h: u32,
    dec_w: u32,
    dec_h: u32,
) -> Option<[u32; 4]> {
    let Some([x0, y0, x1, y1]) = window else {
        return Some([0, 0, dec_w, dec_h]);
    };
    if orig_w == 0 || orig_h == 0 {
        return Some([0, 0, dec_w, dec_h]);
    }
    let x0 = x0.min(orig_w);
    let y0 = y0.min(orig_h);
    let x1 = x1.min(orig_w);
    let y1 = y1.min(orig_h);
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let mut rx0 = (u128::from(x0) * u128::from(dec_w) / u128::from(orig_w)) as u32;
    let mut ry0 = (u128::from(y0) * u128::from(dec_h) / u128::from(orig_h)) as u32;
    let mut rx1 = (u128::from(x1) * u128::from(dec_w)).div_ceil(u128::from(orig_w)) as u32;
    let mut ry1 = (u128::from(y1) * u128::from(dec_h)).div_ceil(u128::from(orig_h)) as u32;
    if dec_w != orig_w {
        rx0 = rx0.saturating_sub(2);
        rx1 = rx1.saturating_add(2);
    }
    if dec_h != orig_h {
        ry0 = ry0.saturating_sub(2);
        ry1 = ry1.saturating_add(2);
    }
    let rx1 = rx1.min(dec_w);
    let ry1 = ry1.min(dec_h);
    (rx0 < rx1 && ry0 < ry1).then_some([rx0, ry0, rx1, ry1])
}

pub(crate) fn decode(data: &[u8], params: &ImageDecodeParams) -> Option<FilterResult<'static>> {
    decode_window(data, params, None).map(|w| w.result)
}

pub(crate) fn decode_window(
    data: &[u8],
    params: &ImageDecodeParams,
    window: Option<[u32; 4]>,
) -> Option<WindowedImage<'static>> {
    let settings = DecodeSettings {
        resolve_palette_indices: false,
        strict: false,
        target_resolution: params.target_dimension,
    };

    let mut image = hayro_jpeg2000::Image::new(data, &settings).ok()?;

    let bpc = if params.is_indexed {
        params.bpc.unwrap_or(image.original_bit_depth())
    } else {
        8
    };
    let cs = match image.color_space() {
        ColorSpace::Gray => ImageColorSpace::Gray,
        ColorSpace::RGB => ImageColorSpace::Rgb,
        ColorSpace::CMYK => ImageColorSpace::Cmyk,
        ColorSpace::Unknown { num_channels } => ImageColorSpace::Unknown(*num_channels),
        ColorSpace::Icc {
            num_channels: num_components,
            ..
        } => match num_components {
            1 => ImageColorSpace::Gray,
            3 => ImageColorSpace::Rgb,
            4 => ImageColorSpace::Cmyk,
            _ => return None,
        },
    };
    let has_alpha = image.has_alpha();
    // Patched: bound peak decoding memory by `max_decoded_len()`, stepping down directly by
    // wavelet resolution level (ISO/IEC 15444-1 B-14) via `reduce_resolution` rather than
    // passing `width.div_ceil(2)` as `target_resolution` (whose floor-division `ilog2` stalled
    // on odd dimensions and multi-step halving and silently dropped the image). Non-subsampled
    // multi-tile images decode one tile at a time straight to `u8`, and a `window` decodes only
    // intersecting tiles; single-tile images still account for the full tile's `f32` scratch.
    let channels = usize::from(cs.num_components()) + usize::from(has_alpha);
    let raw_channels = image.num_components().max(channels);
    if channels == 0 {
        return None;
    }
    let limit = crate::max_decoded_len();
    let tile_by_tile = image.num_tiles() > 1 && !image.is_subsampled();
    let (full_w, full_h, region) = loop {
        let (dec_w, dec_h) = (image.width(), image.height());
        if dec_w == 0 || dec_h == 0 {
            return None;
        }
        let region = map_window(window, params.width, params.height, dec_w, dec_h)?;
        let rw = (region[2] - region[0]) as usize;
        let rh = (region[3] - region[1]) as usize;
        let (tw, th) = image.max_tile_dimensions();
        let (tw, th) = (tw as usize, th as usize);
        let needed = if tile_by_tile {
            let out = rw.checked_mul(rh).and_then(|p| p.checked_mul(raw_channels));
            let out = if has_alpha {
                out.and_then(|b| b.checked_mul(2))
            } else {
                out
            };
            let tile_planes = tw
                .min(rw)
                .checked_mul(th.min(rh))
                .and_then(|p| p.checked_mul(raw_channels))
                .and_then(|s| s.checked_mul(4));
            let tile_scratch = tw.checked_mul(th).and_then(|p| p.checked_mul(8));
            out.and_then(|o| o.checked_add(tile_planes?))
                .and_then(|o| o.checked_add(tile_scratch?))
        } else {
            let planes = rw
                .checked_mul(rh)
                .and_then(|p| p.checked_mul(raw_channels))
                .and_then(|s| s.checked_mul(4));
            let tile_scratch = tw.checked_mul(th).and_then(|p| p.checked_mul(8));
            planes.and_then(|p| p.checked_add(tile_scratch?))
        };
        if needed.is_some_and(|n| n <= limit) {
            break (dec_w, dec_h, region);
        }
        if !image.reduce_resolution() {
            return None;
        }
    };
    let width = region[2] - region[0];
    let height = region[3] - region[1];
    let bitmap = decode_region_maybe_parallel(&image, region, channels, tile_by_tile, has_alpha, limit)?;

    let (mut data, mut alpha) = if !has_alpha {
        (bitmap, None)
    } else {
        // Extract the alpha channel.
        let total_channels = cs.num_components() + 1;
        let mut color_channels = Vec::with_capacity(
            (bitmap.len() / total_channels as usize) * cs.num_components() as usize,
        );
        let mut alpha_channel = Vec::with_capacity(bitmap.len() / total_channels as usize);

        for sample in bitmap.chunks_exact(total_channels as usize) {
            let (alpha, color) = sample.split_last()?;
            alpha_channel.push(*alpha);
            color_channels.extend_from_slice(color);
        }

        (color_channels, Some(alpha_channel))
    };

    // The decoded image is always 8-bit, so if necessary we have to rescale
    // ourselves.
    if bpc != 8 {
        data = scale(&data, bpc, cs.num_components(), width, height)?;
        alpha = alpha.and_then(|alpha| scale(&alpha, bpc, cs.num_components(), width, height));
    }

    let is_window = region != [0, 0, full_w, full_h];
    Some(WindowedImage {
        result: FilterResult {
            data: Cow::Owned(data),
            image_data: Some(ImageData {
                alpha,
                color_space: Some(cs),
                bits_per_component: bpc,
                width,
                height,
            }),
        },
        origin: (region[0], region[1]),
        full_size: is_window.then_some((full_w, full_h)),
    })
}

fn decode_region_maybe_parallel(
    image: &hayro_jpeg2000::Image<'_>,
    region: [u32; 4],
    channels: usize,
    tile_by_tile: bool,
    has_alpha: bool,
    limit: usize,
) -> Option<Vec<u8>> {
    #[cfg(all(feature = "std", not(target_arch = "wasm32")))]
    if tile_by_tile && image.num_components() == channels {
        let [x0, y0, x1, y1] = region;
        let (rw, rh) = ((x1 - x0) as usize, (y1 - y0) as usize);
        let asked = crate::decode_workers().min(8);
        if asked > 1 && rw.saturating_mul(rh) >= 262_144 {
            let bounds = image.tile_row_bounds(y0, y1);
            let num_rows = bounds.len().saturating_sub(1);
            if num_rows > 1 {
                let (tw, th) = image.max_tile_dimensions();
                let (tw, th) = (tw as usize, th as usize);
                let out_len = rw.checked_mul(rh)?.checked_mul(channels)?;
                let reserved = if has_alpha { out_len.saturating_mul(2) } else { out_len };
                let per_worker = tw
                    .min(rw)
                    .saturating_mul(th.min(rh))
                    .saturating_mul(channels)
                    .saturating_mul(4)
                    .saturating_add(tw.saturating_mul(th).saturating_mul(8))
                    .max(1);
                let max_by_mem = limit.saturating_sub(reserved) / per_worker;
                let workers = asked.min(num_rows).min(max_by_mem);
                if workers > 1 {
                    let mut out = vec![0u8; out_len];
                    let row_stride = rw * channels;
                    let mut bands = Vec::with_capacity(workers);
                    let mut rem = out.as_mut_slice();
                    let mut idx = 0usize;
                    for w in 0..workers {
                        let take = (num_rows - idx).div_ceil(workers - w);
                        let sy0 = bounds[idx];
                        let sy1 = bounds[idx + take];
                        idx += take;
                        let bytes = (sy1 - sy0) as usize * row_stride;
                        let (slice, rest) = rem.split_at_mut(bytes);
                        rem = rest;
                        bands.push((sy0, sy1, slice));
                    }
                    let ok = std::thread::scope(|s| {
                        let mut handles = Vec::with_capacity(bands.len().saturating_sub(1));
                        let mut it = bands.into_iter();
                        let first = it.next();
                        for (sy0, sy1, slice) in it {
                            handles.push(s.spawn(move || {
                                image.decode_region_u8_into([x0, sy0, x1, sy1], channels, slice)
                            }));
                        }
                        let mut all_ok = first.is_some_and(|(sy0, sy1, slice)| {
                            image.decode_region_u8_into([x0, sy0, x1, sy1], channels, slice).is_ok()
                        });
                        for h in handles {
                            all_ok &= matches!(h.join(), Ok(Ok(())));
                        }
                        all_ok
                    });
                    if ok {
                        return Some(out);
                    }
                }
            }
        }
    }
    let _ = (channels, tile_by_tile, has_alpha, limit);
    image.decode_region_u8(region).ok()
}

fn scale(
    data: &[u8],
    bit_per_component: u8,
    num_components: u8,
    width: u32,
    height: u32,
) -> Option<Vec<u8>> {
    // Patched: past 16 bits (PDF's most) `1 << bit_per_component` overflowed at 32.
    if bit_per_component == 0 || bit_per_component > 16 {
        return None;
    }

    let div_factor = ((1 << 8) - 1) as f32;
    let mul_factor = ((1_u32 << bit_per_component) - 1) as f32;

    let bits_per_row = (width as usize)
        .checked_mul(num_components as usize)?
        .checked_mul(bit_per_component as usize)?;
    let input_len = bits_per_row.div_ceil(8).checked_mul(height as usize)?;
    let mut input = vec![0; input_len];
    let mut writer = BitWriter::new(&mut input, bit_per_component)?;
    let components_per_row = (num_components as usize).checked_mul(width as usize)?;

    for bytes in data.chunks_exact(components_per_row) {
        for byte in bytes {
            let scaled = ((*byte as f32 / div_factor) * mul_factor + 0.5) as u32;
            writer.write(scaled)?;
        }

        writer.align();
    }

    let final_pos = writer.cur_pos();
    input.truncate(final_pos);

    Some(input)
}
