//! Decoding JPEG2000 code streams.
//!
//! This is the "core" module of the crate that orchestrates all
//! stages in such a way that a given codestream is decoded into its
//! component channels.

use alloc::boxed::Box;
use alloc::vec::Vec;

use super::bitplane::{BitPlaneDecodeBuffers, BitPlaneDecodeContext};
use super::build::{CodeBlock, Decomposition, Layer, Precinct, Segment, SubBand, SubBandType};
use super::codestream::{ComponentInfo, Header, QuantizationStyle, WaveletTransform};
use super::idwt::IDWTOutput;
use super::progression::{ProgressionData, progression_iterator};
use super::rect::IntRect;
use super::tag_tree::TagNode;
use super::tile::{ComponentTile, ResolutionTile, Tile};
use super::{ComponentData, bitplane, build, idwt, mct, segment, tile};
use crate::error::{DecodingError, Result, TileError, ValidationError, bail};
use crate::j2c::segment::MAX_BITPLANE_COUNT;
use crate::math::SimdBuffer;
use crate::reader::BitReader;
use core::ops::Range;

pub(crate) fn decode<'a>(
    data: &'a [u8],
    header: &'a Header,
    ctx: &mut DecoderContext<'a>,
) -> Result<()> {
    let full = IntRect::from_xywh(
        0,
        0,
        header.size_data.image_width(),
        header.size_data.image_height(),
    );
    decode_region(data, header, full, false, ctx)
}

/// Patched: decode only the tiles intersecting `region` (in output-image coordinates) into
/// `ctx.channel_data` sized to `region`.
pub(crate) fn decode_region<'a>(
    data: &'a [u8],
    header: &'a Header,
    region: IntRect,
    filter_tiles: bool,
    ctx: &mut DecoderContext<'a>,
) -> Result<()> {
    let mut reader = BitReader::new(data);
    let tiles = tile::parse_region(&mut reader, header, filter_tiles.then_some(region))?;

    if tiles.is_empty() {
        bail!(TileError::Invalid);
    }

    let sample_count = (region.width() as usize)
        .checked_mul(region.height() as usize)
        .ok_or(ValidationError::ImageTooLarge)?;
    ctx.reset_samples(sample_count, &tiles[0].component_infos);

    for tile in &tiles {
        let progression_iterator = progression_iterator(tile, header)?;

        decode_tile(
            tile,
            header,
            progression_iterator,
            &mut ctx.tile_decode_context,
            &mut ctx.channel_data,
            &mut ctx.storage,
            region,
        )?;
    }

    // Note that this assumes that either all tiles have MCT or none of them.
    // In theory, only some could have it... But hopefully no such cursed
    // images exist!
    if tiles[0].mct {
        mct::apply_inverse(&mut ctx.channel_data, &tiles[0].component_infos, header)?;
    }

    apply_sign_shift(&mut ctx.channel_data, &header.component_infos);

    Ok(())
}

/// Patched: decode each non-subsampled tile intersecting `region` independently into a reused
/// tile-sized `f32` buffer, applying its own inverse MCT and DC level shift before passing the
/// clipped output rectangle and components to `on_tile`. Keeps peak `f32` storage proportional
/// to a single tile rather than the whole image or region.
pub(crate) fn decode_region_tiles<'a>(
    data: &'a [u8],
    header: &'a Header,
    region: IntRect,
    ctx: &mut DecoderContext<'a>,
    mut on_tile: impl FnMut(IntRect, &mut Vec<ComponentData>) -> Result<()>,
) -> Result<()> {
    let mut reader = BitReader::new(data);
    let full = region.x0 == 0
        && region.y0 == 0
        && region.x1 == header.size_data.image_width()
        && region.y1 == header.size_data.image_height();
    let tiles = tile::parse_region(&mut reader, header, (!full).then_some(region))?;

    if tiles.is_empty() {
        bail!(TileError::Invalid);
    }

    for tile in &tiles {
        let sub = tile::tile_output_rect(tile.rect, header).intersect(region);
        if sub.width() == 0 || sub.height() == 0 {
            continue;
        }
        let sample_count = (sub.width() as usize)
            .checked_mul(sub.height() as usize)
            .ok_or(ValidationError::ImageTooLarge)?;
        ctx.reset_samples(sample_count, &tile.component_infos);

        let progression_iterator = progression_iterator(tile, header)?;
        decode_tile(
            tile,
            header,
            progression_iterator,
            &mut ctx.tile_decode_context,
            &mut ctx.channel_data,
            &mut ctx.storage,
            sub,
        )?;

        if tile.mct {
            mct::apply_inverse(&mut ctx.channel_data, &tile.component_infos, header)?;
        }
        apply_sign_shift(&mut ctx.channel_data, &header.component_infos);
        on_tile(sub, &mut ctx.channel_data)?;
    }

    Ok(())
}

/// A decoder context for decoding JPEG2000 images.
#[derive(Default)]
pub struct DecoderContext<'a> {
    tile_decode_context: TileDecodeContext,
    /// The raw, decoded samples for each channel.
    pub(crate) channel_data: Vec<ComponentData>,
    storage: DecompositionStorage<'a>,
}

impl DecoderContext<'_> {
    fn reset_samples(&mut self, sample_count: usize, component_infos: &[ComponentInfo]) {
        self.tile_decode_context.reset();
        self.storage.reset();

        if self.channel_data.len() == component_infos.len() {
            for (channel, info) in self.channel_data.iter_mut().zip(component_infos) {
                channel.container.reset_zeros(sample_count);
                channel.bit_depth = info.size_info.precision;
            }
        } else {
            self.channel_data.clear();
            for info in component_infos {
                self.channel_data.push(ComponentData {
                    container: SimdBuffer::zeros(sample_count),
                    bit_depth: info.size_info.precision,
                });
            }
        }
    }

    /// Patched: drop transient coefficient and IDWT buffers while keeping `channel_data`, so
    /// callers converting `channel_data` to `u8` do not hold both sets of scratch simultaneously.
    pub(crate) fn release_scratch(&mut self) {
        self.storage = DecompositionStorage::default();
        self.tile_decode_context = TileDecodeContext::default();
    }
}

fn decode_tile<'a, 'b>(
    tile: &'b Tile<'a>,
    header: &Header,
    progression_iterator: Box<dyn Iterator<Item = ProgressionData> + '_>,
    tile_ctx: &mut TileDecodeContext,
    channel_data: &mut [ComponentData],
    storage: &mut DecompositionStorage<'a>,
    region: IntRect,
) -> Result<()> {
    storage.reset();

    // This is the method that orchestrates all steps.

    // First, we build the decompositions, including their sub-bands, precincts
    // and code blocks.
    build::build(tile, storage, header.skipped_resolution_levels)?;
    // Next, we parse the layers/segments for each code block.
    segment::parse(tile, progression_iterator, header, storage)?;

    // Interleave bitplane decoding, IDWT, and storage for each component tile
    // so we can reuse the coefficient and IDWT buffers.
    for (idx, component_info) in header.component_infos.iter().enumerate() {
        if idx > 0 {
            let count = storage.tile_decompositions[idx].coefficient_count;
            storage.coefficients[..count].fill(0.0);
        }
        // We then decode the bitplanes of each code block, yielding the
        // (possibly dequantized) coefficients of each code block.
        decode_component_tile_bit_planes(idx, tile, tile_ctx, storage, header)?;
        // Next, we apply the inverse discrete wavelet transform.
        idwt::apply(
            storage,
            tile_ctx,
            idx,
            header,
            component_info.wavelet_transform(),
        );
        // Finally, we store the raw samples for the tile area in the correct
        // location. Note that in case we have MCT, we are not applying it yet.
        // It will be applied in the very end once all tiles have been processed.
        // The reason we do this is that applying MCT requires access to the
        // data from _all_ components. If we didn't defer this until the end
        // we would have to collect the IDWT outputs of all components before
        // applying it. By not applying MCT here, we can get away with doing
        // IDWT and store on a per-component basis. Thus, we only need to
        // store one IDWT output at a time, allowing for better reuse of
        // allocations.
        store(
            tile,
            header,
            tile_ctx,
            &mut channel_data[idx],
            component_info,
            region,
        );
    }

    Ok(())
}

/// All decompositions for a single tile.
#[derive(Clone)]
pub(crate) struct TileDecompositions {
    pub(crate) first_ll_sub_band: usize,
    pub(crate) decompositions: Range<usize>,
    pub(crate) coefficient_count: usize,
}

impl TileDecompositions {
    pub(crate) fn sub_band_iter(
        &self,
        resolution: u8,
        decompositions: &[Decomposition],
    ) -> SubBandIter {
        let indices = if resolution == 0 {
            [
                self.first_ll_sub_band,
                self.first_ll_sub_band,
                self.first_ll_sub_band,
            ]
        } else {
            decompositions[self.decompositions.clone()][resolution as usize - 1].sub_bands
        };

        SubBandIter {
            next_idx: 0,
            indices,
            resolution,
        }
    }
}

#[derive(Clone)]
pub(crate) struct SubBandIter {
    resolution: u8,
    next_idx: usize,
    indices: [usize; 3],
}

impl Iterator for SubBandIter {
    type Item = usize;

    fn next(&mut self) -> Option<Self::Item> {
        let value = if self.resolution == 0 {
            if self.next_idx > 0 {
                None
            } else {
                Some(self.indices[0])
            }
        } else if self.next_idx >= self.indices.len() {
            None
        } else {
            Some(self.indices[self.next_idx])
        };

        self.next_idx += 1;

        value
    }
}

/// A buffer so that we can reuse allocations for layers/code blocks/etc.
/// across different tiles.
#[derive(Default)]
pub(crate) struct DecompositionStorage<'a> {
    pub(crate) segments: Vec<Segment<'a>>,
    pub(crate) layers: Vec<Layer>,
    pub(crate) code_blocks: Vec<CodeBlock>,
    pub(crate) precincts: Vec<Precinct>,
    pub(crate) tag_tree_nodes: Vec<TagNode>,
    pub(crate) coefficients: Vec<f32>,
    pub(crate) sub_bands: Vec<SubBand>,
    pub(crate) decompositions: Vec<Decomposition>,
    pub(crate) tile_decompositions: Vec<TileDecompositions>,
}

impl DecompositionStorage<'_> {
    fn reset(&mut self) {
        self.segments.clear();
        self.layers.clear();
        self.code_blocks.clear();
        // No need to clear the coefficients, as they will be resized
        // and then overridden.
        // self.coefficients.clear();
        self.precincts.clear();
        self.sub_bands.clear();
        self.decompositions.clear();
        self.tile_decompositions.clear();
        self.tag_tree_nodes.clear();
    }
}

/// A reusable context used during the decoding of a single tile.
///
/// Some of the fields are temporary in nature and reset after moving on to the
/// next tile, some contain global state.
#[derive(Default)]
pub(crate) struct TileDecodeContext {
    /// A reusable buffer for the IDWT output.
    pub(crate) idwt_output: IDWTOutput,
    /// A scratch buffer used during IDWT.
    pub(crate) idwt_scratch_buffer: Vec<f32>,
    /// A reusable context for decoding code blocks.
    pub(crate) bit_plane_decode_context: BitPlaneDecodeContext,
    /// Reusable buffers for decoding bitplanes.
    pub(crate) bit_plane_decode_buffers: BitPlaneDecodeBuffers,
}

impl TileDecodeContext {
    fn reset(&mut self) {
        // This method doesn't do anything, just keeping it there in case
        // it's needed in the future.
        // Bitplane decode context and buffers will be reset in the
        // corresponding methods. IDWT output and scratch buffer will be
        // overridden on demand, so those don't need to be reset either.
    }
}

fn decode_component_tile_bit_planes<'a>(
    component_idx: usize,
    tile: &Tile<'a>,
    tile_ctx: &mut TileDecodeContext,
    storage: &mut DecompositionStorage<'a>,
    header: &Header,
) -> Result<()> {
    let component_info = &tile.component_infos[component_idx];

    // Only decode the resolution levels we actually care about.
    for resolution in 0..component_info.num_resolution_levels() - header.skipped_resolution_levels {
        let tile_composition = &storage.tile_decompositions[component_idx];
        let sub_band_iter = tile_composition.sub_band_iter(resolution, &storage.decompositions);

        for sub_band_idx in sub_band_iter {
            decode_sub_band_bitplanes(
                sub_band_idx,
                resolution,
                component_info,
                tile_ctx,
                storage,
                header,
            )?;
        }
    }

    Ok(())
}

fn decode_sub_band_bitplanes(
    sub_band_idx: usize,
    resolution: u8,
    component_info: &ComponentInfo,
    tile_ctx: &mut TileDecodeContext,
    storage: &mut DecompositionStorage<'_>,
    header: &Header,
) -> Result<()> {
    let sub_band = &storage.sub_bands[sub_band_idx];

    let quantised =
        component_info.quantization_info.quantization_style != QuantizationStyle::NoQuantization;
    let irreversible = component_info.wavelet_transform() == WaveletTransform::Irreversible97;
    let dequantization_step = {
        if !quantised {
            1.0
        } else {
            let (exponent, mantissa) =
                component_info.exponent_mantissa(sub_band.sub_band_type, resolution)?;

            let r_b = {
                let log_gain = match sub_band.sub_band_type {
                    SubBandType::LowLow => 0,
                    SubBandType::LowHigh => 1,
                    SubBandType::HighLow => 1,
                    SubBandType::HighHigh => 2,
                };

                component_info.size_info.precision as u16 + log_gain
            };

            crate::math::pow2i(r_b as i32 - exponent as i32) * (1.0 + (mantissa as f32) / 2048.0)
        }
    };

    let num_bitplanes = {
        let (exponent, _) = component_info.exponent_mantissa(sub_band.sub_band_type, resolution)?;
        // Equations (E-2) and (H-3).
        let num_bitplanes = (component_info.quantization_info.guard_bits as u16)
            .checked_add(exponent)
            .and_then(|x| x.checked_sub(1))
            .and_then(|x| x.checked_add(component_info.roi_shift as u16))
            .ok_or(DecodingError::InvalidBitplaneCount)?;

        if num_bitplanes > MAX_BITPLANE_COUNT as u16 {
            bail!(DecodingError::TooManyBitplanes);
        }

        num_bitplanes as u8
    };

    for precinct in sub_band
        .precincts
        .clone()
        .map(|idx| &storage.precincts[idx])
    {
        for code_block in precinct
            .code_blocks
            .clone()
            .map(|idx| &storage.code_blocks[idx])
        {
            bitplane::decode(
                code_block,
                sub_band.sub_band_type,
                num_bitplanes,
                &component_info.coding_style.parameters.code_block_style,
                tile_ctx,
                storage,
                header.strict,
            )?;

            // Turn the signs and magnitudes into singular coefficients and
            // copy them into the sub-band.

            let x_offset = code_block.rect.x0 - sub_band.rect.x0;
            let y_offset = code_block.rect.y0 - sub_band.rect.y0;

            let base_store = &mut storage.coefficients[sub_band.coefficients.clone()];
            let mut base_idx = (y_offset * sub_band.rect.width()) as usize + x_offset as usize;

            for (coefficients, coefficient_states) in
                tile_ctx.bit_plane_decode_context.coefficient_rows()
            {
                let out_row = &mut base_store[base_idx..];

                for ((output, coefficient), coefficient_state) in
                    out_row.iter_mut().zip(coefficients).zip(coefficient_states)
                {
                    *output = coefficient.reconstructed(
                        coefficient_state,
                        irreversible,
                        component_info.roi_shift,
                    );
                    *output *= dequantization_step;
                }

                base_idx += sub_band.rect.width() as usize;
            }
        }
    }

    Ok(())
}

fn apply_sign_shift(channel_data: &mut [ComponentData], component_infos: &[ComponentInfo]) {
    use crate::math::{Level, dispatch, f32x8};

    for (channel, component_info) in channel_data.iter_mut().zip(component_infos.iter()) {
        let offset = (1_u32 << (component_info.size_info.precision - 1)) as f32;
        dispatch!(Level::new(), simd => {
            let offset_v = f32x8::splat(simd, offset);
            for chunk in channel.container.as_chunks_mut::<8>().0 {
                let v = f32x8::from_slice(simd, chunk);
                (v + offset_v).store(chunk);
            }
        });
    }
}

fn store<'a>(
    tile: &'a Tile<'a>,
    header: &Header,
    tile_ctx: &mut TileDecodeContext,
    channel_data: &mut ComponentData,
    component_info: &ComponentInfo,
    region: IntRect,
) {
    let idwt_output = &mut tile_ctx.idwt_output;

    let component_tile = ComponentTile::new(tile, component_info);
    let resolution_tile = ResolutionTile::new(
        component_tile,
        component_info.num_resolution_levels() - 1 - header.skipped_resolution_levels,
    );

    // Resolution levels can be empty (B-14), in which case there is nothing
    // to store.
    if idwt_output.rect.width() == 0 || idwt_output.rect.height() == 0 {
        return;
    }

    let (scale_x, scale_y) = (
        component_info.size_info.horizontal_resolution,
        component_info.size_info.vertical_resolution,
    );

    let image_x_offset = u64::from(header.size_data.image_x_offset());
    let image_y_offset = u64::from(header.size_data.image_y_offset());
    let win_x0 = image_x_offset + u64::from(region.x0);
    let win_y0 = image_y_offset + u64::from(region.y0);
    let win_x1 = image_x_offset + u64::from(region.x1);
    let win_y1 = image_y_offset + u64::from(region.y1);
    let win_w = region.width() as usize;

    if scale_x == 1 && scale_y == 1 {
        // If no sub-sampling, copy the portion of each row inside `region` at once.
        let in_x0 = u64::from(idwt_output.rect.x0);
        let in_y0 = u64::from(idwt_output.rect.y0);
        let in_x1 = u64::from(idwt_output.rect.x1);
        let in_y1 = u64::from(idwt_output.rect.y1);
        let copy_x0 = in_x0.max(win_x0);
        let copy_y0 = in_y0.max(win_y0);
        let copy_x1 = in_x1.min(win_x1);
        let copy_y1 = in_y1.min(win_y1);
        if copy_x0 >= copy_x1 || copy_y0 >= copy_y1 {
            return;
        }

        let skip_x = (copy_x0 - in_x0) as usize;
        let skip_y = (copy_y0 - in_y0) as usize;
        let out_x = (copy_x0 - win_x0) as usize;
        let out_y = (copy_y0 - win_y0) as usize;
        let len_x = (copy_x1 - copy_x0) as usize;
        let len_y = (copy_y1 - copy_y0) as usize;

        let input_row_iter = idwt_output
            .coefficients
            .chunks_exact(idwt_output.rect.width() as usize)
            .skip(skip_y)
            .take(len_y);

        let output_row_iter = channel_data.container.chunks_exact_mut(win_w).skip(out_y);

        for (input_row, output_row) in input_row_iter.zip(output_row_iter) {
            output_row[out_x..out_x + len_x].copy_from_slice(&input_row[skip_x..skip_x + len_x]);
        }
    } else {
        let x_shrink_factor = u64::from(header.size_data.x_shrink_factor);
        let y_shrink_factor = u64::from(header.size_data.y_shrink_factor);
        let sx = u64::from(scale_x);
        let sy = u64::from(scale_y);

        // Otherwise, copy sample by sample, clamped to `region`.
        let first_x = (tile.rect.x0 == header.size_data.image_area_x_offset)
            .then_some(resolution_tile.rect.x0);
        let first_y = (tile.rect.y0 == header.size_data.image_area_y_offset)
            .then_some(resolution_tile.rect.y0);

        for y in resolution_tile.rect.y0..resolution_tile.rect.y1 {
            let reference_grid_y = if first_y == Some(y) {
                image_y_offset
            } else {
                (sy * u64::from(y)) / y_shrink_factor
            };
            let y_end = (sy * (u64::from(y) + 1)) / y_shrink_factor;
            let py0 = reference_grid_y.max(win_y0);
            let py1 = y_end.min(win_y1);
            if py0 >= py1 {
                continue;
            }
            let relative_y = (y - idwt_output.rect.y0) as usize;

            for x in resolution_tile.rect.x0..resolution_tile.rect.x1 {
                let reference_grid_x = if first_x == Some(x) {
                    image_x_offset
                } else {
                    (sx * u64::from(x)) / x_shrink_factor
                };
                let x_end = (sx * (u64::from(x) + 1)) / x_shrink_factor;
                let px0 = reference_grid_x.max(win_x0);
                let px1 = x_end.min(win_x1);
                if px0 >= px1 {
                    continue;
                }
                let relative_x = (x - idwt_output.rect.x0) as usize;

                let sample = idwt_output.coefficients
                    [relative_y * idwt_output.rect.width() as usize + relative_x];

                for y_position in py0..py1 {
                    let row = (y_position - win_y0) as usize * win_w;
                    for x_position in px0..px1 {
                        channel_data.container[row + (x_position - win_x0) as usize] = sample;
                    }
                }
            }
        }
    }
}
