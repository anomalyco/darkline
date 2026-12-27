use super::mask::{decode_mask, decode_mask_data};
use super::{
    DecodeContext, decode_context, decode_context_window, decode_u8_samples, fix_image_length,
    unpack_samples,
};
use crate::color::{ColorComponents, ToLuma, ToRgb};
use crate::interpret::state::ActiveTransferFunction;
use crate::x_object::image::{ImageKind, ImageXObject};
use crate::{ImageData, LumaData, RgbData};
use hayro_syntax::Filter;
use hayro_syntax::object::Stream;
use hayro_syntax::object::dict::keys::*;
use smallvec::SmallVec;

pub(crate) struct DecodedImage {
    pub(crate) image: ImageData,
    pub(crate) alpha: Option<LumaData>,
}

pub(crate) struct DecodedImageWindow {
    pub(crate) image: ImageData,
    pub(crate) alpha: Option<LumaData>,
    pub(crate) origin: (u32, u32),
    pub(crate) full_size: Option<(u32, u32)>,
}

pub(crate) fn decode_image(
    obj: &ImageXObject<'_>,
    target_dimension: Option<(u32, u32)>,
) -> Option<DecodedImage> {
    ImageDecoder::new(obj, target_dimension)?.decode()
}

/// Patched: decode only `window` (`[x0, y0, x1, y1]` in declared image pixels) when the stream
/// supports region decoding (`JPXDecode` without an incompatible external mask, or a single
/// 8/16-bit `FlateDecode` stream optionally paired with a same-size 8/16-bit `FlateDecode`
/// `/SMask` or `/Mask`). Otherwise falls back to a full decode with `full_size: None`.
pub(crate) fn decode_image_window(
    obj: &ImageXObject<'_>,
    target_dimension: Option<(u32, u32)>,
    window: [u32; 4],
    allow_flate_stream: bool,
    check_cancel: &dyn Fn(),
) -> Option<DecodedImageWindow> {
    let dict = obj.stream.dict();
    let filters = obj.stream.filters();
    let in_data = dict.get::<u8>(SMASK_IN_DATA);
    let smask = dict.get::<Stream<'_>>(SMASK);
    let is_smask = smask.is_some();
    let has_matte = smask.as_ref().is_some_and(|s| s.dict().contains_key(MATTE));
    let mask_stream = smask.or_else(|| dict.get::<Stream<'_>>(MASK));
    let color_key_mask = dict.get::<SmallVec<[u16; 4]>>(MASK);
    let uses_external_mask = mask_stream.is_some() && (has_matte || !matches!(in_data, Some(1 | 2)));

    if filters.last() == Some(&Filter::JpxDecode) {
        if !uses_external_mask {
            let target = if color_key_mask.is_some() {
                None
            } else {
                target_dimension
            };
            let (ctx, origin, full_size) = decode_context_window(obj, target, window)?;
            let decoded = ImageDecoder {
                obj,
                ctx,
                target_dimension: target,
                color_key_mask,
                decoded_color_key_mask: None,
            }
            .decode()?;
            return Some(DecodedImageWindow {
                image: decoded.image,
                alpha: decoded.alpha,
                origin,
                full_size,
            });
        } else if let Some(ms) = mask_stream.as_ref()
            && ms.filters().last() == Some(&Filter::JpxDecode)
            && let Some(mask_obj) = ImageXObject::new_mask(ms, &obj.warning_sink, &obj.cache)
            && mask_obj.width() == obj.width()
            && mask_obj.height() == obj.height()
        {
            let target = if color_key_mask.is_some() || has_matte {
                None
            } else {
                target_dimension
            };
            if let Some((ctx, origin, full_size)) = decode_context_window(obj, target, window)
                && let Some((mctx, morigin, mfull_size)) =
                    decode_context_window(&mask_obj, target, window)
                && morigin == origin
                && mfull_size == full_size
                && mctx.width == ctx.width
                && mctx.height == ctx.height
            {
                let (ww, wh) = (ctx.width, ctx.height);
                let scale_factors = ctx.scale_factors;
                let mut decoder = ImageDecoder {
                    obj,
                    ctx,
                    target_dimension: target,
                    color_key_mask: None,
                    decoded_color_key_mask: None,
                };
                let mut image = decoder.decode_image()?;
                let invert = mask_obj.kind == ImageKind::StencilMask;
                if let Some((data, height)) = decode_mask_data(mctx, invert)
                    && height == wh
                {
                    if is_smask
                        && let Some(matte) = mask_obj.stream.dict().get::<ColorComponents>(MATTE)
                        && matte.len() == decoder.ctx.color_space.num_components() as usize
                    {
                        let mut matte_rgb = [0_u8; 3];
                        decoder.ctx.color_space.convert_values(&matte, &mut matte_rgb);
                        unpremultiply(&mut image, &data, &matte_rgb);
                    }
                    return Some(DecodedImageWindow {
                        image,
                        alpha: Some(LumaData {
                            data,
                            width: ww,
                            height,
                            interpolate: mask_obj.interpolate,
                            scale_factors,
                        }),
                        origin,
                        full_size,
                    });
                }
            }
        }
    }

    if filters.as_slice() == [Filter::FlateDecode]
        && !matches!(in_data, Some(1 | 2))
        && let Some(decoded) = decode_flate_window(
            obj,
            window,
            mask_stream.as_ref(),
            color_key_mask,
            allow_flate_stream,
            check_cancel,
        )
    {
        return Some(decoded);
    }

    let decoded = decode_image(obj, target_dimension)?;
    Some(DecodedImageWindow {
        image: decoded.image,
        alpha: decoded.alpha,
        origin: (0, 0),
        full_size: None,
    })
}

/// Read only `window = [x0, y0, x1, y1]` of a byte-aligned (8- or 16-bit) single-Flate image
/// stream using a single scanline buffer, stopping as soon as row `y1` has been read.
fn read_flate_subrect(
    stream: &Stream<'_>,
    full_w: u32,
    full_h: u32,
    bpp: usize,
    window: [u32; 4],
    allow_stream_past_limit: bool,
    check_cancel: &dyn Fn(),
) -> Option<Vec<u8>> {
    let [x0, y0, x1, y1] = window;
    if x0 >= x1 || y0 >= y1 || x1 > full_w || y1 > full_h || bpp == 0 {
        return None;
    }
    let stride = (full_w as usize).checked_mul(bpp)?;
    let limit = hayro_syntax::max_decoded_len();
    if stride > limit {
        return None;
    }
    let win_row = ((x1 - x0) as usize).checked_mul(bpp)?;
    let out_len = win_row.checked_mul((y1 - y0) as usize)?;
    if out_len > limit {
        return None;
    }
    let source = stream.flate_rows(stride)?;
    if !source.fits_image(full_w, full_h) {
        return None;
    }
    let mut reader = source.reader();
    let mut row = vec![0u8; stride];
    let mut out = Vec::with_capacity(out_len);
    let col_start = x0 as usize * bpp;
    let col_end = col_start + win_row;
    for y in 0..y1 {
        if y & 63 == 0 {
            check_cancel();
        }
        let ok = if allow_stream_past_limit {
            reader.read_image_row(&mut row, full_w).is_some()
        } else {
            matches!(reader.read_row(&mut row), Ok(true))
        };
        if !ok {
            return None;
        }
        if y >= y0 {
            out.extend_from_slice(&row[col_start..col_end]);
        }
    }
    Some(out)
}

fn decode_flate_window(
    obj: &ImageXObject<'_>,
    window: [u32; 4],
    mask_stream: Option<&Stream<'_>>,
    color_key_mask: Option<SmallVec<[u16; 4]>>,
    allow_stream_past_limit: bool,
    check_cancel: &dyn Fn(),
) -> Option<DecodedImageWindow> {
    let [x0, y0, x1, y1] = [
        window[0].min(obj.width()),
        window[1].min(obj.height()),
        window[2].min(obj.width()),
        window[3].min(obj.height()),
    ];
    if x0 >= x1 || y0 >= y1 {
        return None;
    }
    let win = [x0, y0, x1, y1];
    let (ww, wh) = (x1 - x0, y1 - y0);
    let dict = obj.stream.dict();
    let bpc = dict.get::<u8>(BPC).or_else(|| dict.get(BITS_PER_COMPONENT));
    let empty = hayro_syntax::object::stream::FilterResult {
        data: std::borrow::Cow::Owned(Vec::new()),
        image_data: None,
    };
    let mut ctx = super::context_for_data(obj, empty, bpc)?;
    if !matches!(ctx.bits_per_component, 8 | 16) {
        return None;
    }
    let num_components = ctx.color_space.num_components() as usize;
    if num_components == 0 {
        return None;
    }
    let bpp = num_components.checked_mul((ctx.bits_per_component / 8) as usize)?;
    let limit = hayro_syntax::max_decoded_len();
    if (ww as usize).checked_mul(wh as usize)?.checked_mul(3)? > limit {
        return None;
    }

    // Validate an external mask before inflating the colour stream so an unsupported mask falls
    // back cleanly without inflating twice.
    let mask_plan = if let Some(ms) = mask_stream {
        if ms.filters().as_slice() != [Filter::FlateDecode] {
            return None;
        }
        let mask_obj = ImageXObject::new_mask(ms, &obj.warning_sink, &obj.cache)?;
        if mask_obj.width() != obj.width() || mask_obj.height() != obj.height() {
            return None;
        }
        let mbpc = ms.dict().get::<u8>(BPC).or_else(|| ms.dict().get(BITS_PER_COMPONENT));
        let empty = hayro_syntax::object::stream::FilterResult {
            data: std::borrow::Cow::Owned(Vec::new()),
            image_data: None,
        };
        let mctx = super::context_for_data(&mask_obj, empty, mbpc)?;
        if !matches!(mctx.bits_per_component, 8 | 16) || mctx.color_space.num_components() != 1 {
            return None;
        }
        let mbpp = (mctx.bits_per_component / 8) as usize;
        let mstride = (mask_obj.width() as usize).checked_mul(mbpp)?;
        let mrows = ms.flate_rows(mstride)?;
        if !mrows.fits_image(mask_obj.width(), mask_obj.height()) {
            return None;
        }
        Some((mask_obj, mctx, mbpp))
    } else {
        None
    };

    let raw = read_flate_subrect(
        &obj.stream,
        obj.width(),
        obj.height(),
        bpp,
        win,
        allow_stream_past_limit,
        check_cancel,
    )?;
    ctx.width = ww;
    ctx.height = wh;
    ctx.scale_factors = (1.0, 1.0);
    ctx.decoded.data = std::borrow::Cow::Owned(raw);

    let mut decoder = ImageDecoder {
        obj,
        ctx,
        target_dimension: None,
        color_key_mask,
        decoded_color_key_mask: None,
    };
    let mut image = decoder.decode_image()?;

    let alpha = if let Some((mask_obj, mut mctx, mbpp)) = mask_plan {
        let mraw = read_flate_subrect(
            &mask_obj.stream,
            mask_obj.width(),
            mask_obj.height(),
            mbpp,
            win,
            allow_stream_past_limit,
            check_cancel,
        )?;
        mctx.width = ww;
        mctx.height = wh;
        mctx.scale_factors = (1.0, 1.0);
        mctx.decoded.data = std::borrow::Cow::Owned(mraw);
        let invert = mask_obj.kind == ImageKind::StencilMask;
        let (data, height) = decode_mask_data(mctx, invert)?;
        if height != wh {
            return None;
        }
        if let Some(matte) = mask_obj.stream.dict().get::<ColorComponents>(MATTE)
            && dict.get::<Stream<'_>>(SMASK).is_some()
            && matte.len() == decoder.ctx.color_space.num_components() as usize
        {
            let mut matte_rgb = [0_u8; 3];
            decoder.ctx.color_space.convert_values(&matte, &mut matte_rgb);
            unpremultiply(&mut image, &data, &matte_rgb);
        }
        Some(LumaData {
            data,
            width: ww,
            height,
            interpolate: mask_obj.interpolate,
            scale_factors: (1.0, 1.0),
        })
    } else if decoder.color_key_mask.is_some() {
        decoder
            .decoded_color_key_mask
            .take()
            .or_else(|| decoder.decode_color_key_mask())
    } else {
        None
    };

    Some(DecodedImageWindow {
        image,
        alpha,
        origin: (x0, y0),
        full_size: Some((obj.width(), obj.height())),
    })
}

/// A scanline source for opaque images. Decode arrays, colour conversion and
/// transfer functions are the same as for a full image, with a one-row context.
pub struct ImageRows<'a, 'b> {
    source: hayro_syntax::FlateRows,
    decoder: ImageDecoder<'a, 'b>,
    stride: usize,
}

impl<'a, 'b> ImageRows<'a, 'b> {
    pub(crate) fn new(obj: &'a ImageXObject<'b>) -> Option<Self> {
        if obj.has_mask() {
            return None;
        }
        let dict = obj.stream.dict();
        let bpc = dict.get::<u8>(BPC).or_else(|| dict.get(BITS_PER_COMPONENT));
        let empty = hayro_syntax::object::stream::FilterResult {
            data: std::borrow::Cow::Owned(Vec::new()),
            image_data: None,
        };
        let mut ctx = super::context_for_data(obj, empty, bpc)?;
        ctx.height = 1;
        let samples = (ctx.width as usize).checked_mul(ctx.color_space.num_components() as usize)?;
        let stride = samples.checked_mul(ctx.bits_per_component as usize)?.div_ceil(8);
        let limit = hayro_syntax::max_decoded_len();
        if samples > limit || (ctx.width as usize).checked_mul(3)? > limit {
            return None;
        }
        // Packed samples are still subject to the full expansion guard.
        if ctx.bits_per_component < 8 && samples.checked_mul(obj.height() as usize)? > limit {
            return None;
        }
        let source = obj.stream.flate_rows(stride)?;
        if !source.fits_image(obj.width(), obj.height()) {
            return None;
        }
        let decoder = ImageDecoder {
            obj,
            ctx,
            target_dimension: None,
            color_key_mask: None,
            decoded_color_key_mask: None,
        };
        Some(Self { source, decoder, stride })
    }

    /// Total packed scanline bytes, excluding predictor tags.
    pub fn packed_len(&self) -> u64 {
        (self.stride as u64).saturating_mul(u64::from(self.decoder.obj.height()))
    }

    /// Visit each converted row in order. The callback borrows the colour data
    /// so its allocation can go straight back into the inflater when the
    /// converted row has the same packed size as the input row.
    pub fn for_each(mut self, mut visit: impl FnMut(&ImageData)) -> Option<()> {
        let mut reader = self.source.reader();
        let decoder = &mut self.decoder;
        let mut row = vec![0; self.stride];
        for _ in 0..decoder.obj.height() {
            reader.read_image_row(&mut row, decoder.obj.width())?;
            decoder.ctx.decoded.data = std::borrow::Cow::Owned(row);
            let image = decoder.decode_image()?;
            visit(&image);
            row = match image {
                ImageData::Rgb(i) if i.data.len() == self.stride => i.data,
                ImageData::Luma(i) if i.data.len() == self.stride => i.data,
                _ => vec![0; self.stride],
            };
        }
        Some(())
    }
}

struct ImageDecoder<'a, 'b> {
    obj: &'a ImageXObject<'b>,
    ctx: DecodeContext<'b>,
    target_dimension: Option<(u32, u32)>,
    color_key_mask: Option<SmallVec<[u16; 4]>>,
    decoded_color_key_mask: Option<LumaData>,
}

impl<'a, 'b> ImageDecoder<'a, 'b> {
    fn new(obj: &'a ImageXObject<'b>, target_dimension: Option<(u32, u32)>) -> Option<Self> {
        let dict = obj.stream.dict();
        let color_key_mask = dict.get::<SmallVec<[u16; 4]>>(MASK);
        // Colour-key masking compares exact sample values and `/Matte` un-premultiplication
        // pairs image and soft-mask pixels 1:1, so keep both at full decoded resolution.
        let has_matte = dict
            .get::<Stream<'_>>(SMASK)
            .is_some_and(|s| s.dict().contains_key(MATTE));
        let target_dimension = if color_key_mask.is_some() || has_matte {
            None
        } else {
            target_dimension
        };
        let ctx = decode_context(obj, target_dimension)?;

        Some(Self {
            obj,
            ctx,
            target_dimension,
            color_key_mask,
            decoded_color_key_mask: None,
        })
    }

    fn decode(mut self) -> Option<DecodedImage> {
        let mut image = self.decode_image()?;
        let alpha = self.decode_alpha(&mut image);

        Some(DecodedImage { image, alpha })
    }

    fn decode_image(&mut self) -> Option<ImageData> {
        let num_components = self.ctx.color_space.num_components() as usize;

        // To prevent a panic when calling the `chunks` method.
        if num_components == 0 {
            return None;
        }

        let component_ranges = self.ctx.color_space.component_ranges();
        let default_decode = self
            .ctx
            .color_space
            .default_decode_arr(self.ctx.bits_per_component as f32);
        let inverted_default_decode = self
            .ctx
            .color_space
            .inverted_default_decode_arr(self.ctx.bits_per_component as f32);
        let inverted_component_ranges = component_ranges
            .iter()
            .map(|(min, max)| (*max, *min))
            .collect::<SmallVec<[(f32, f32); 4]>>();
        let is_indexed = self.ctx.color_space.is_indexed();

        let direct_invert = if self.ctx.bits_per_component == 8
            && (self.ctx.decode_arr == component_ranges
                || is_indexed && self.ctx.decode_arr == default_decode)
        {
            Some(false)
        } else if self.ctx.bits_per_component == 8
            && (self.ctx.decode_arr == inverted_component_ranges
                || is_indexed && self.ctx.decode_arr == inverted_default_decode)
        {
            Some(true)
        } else {
            None
        };

        let mut components = if let Some(invert) = direct_invert {
            // This is actually the most common case, where the PDF is embedded
            // in such a way where we don't need to decode. In this case,
            // we can use the raw decoded component values directly.
            fix_image_length(
                self.ctx.decoded.data.to_mut(),
                self.ctx.width,
                &mut self.ctx.height,
                0,
                num_components,
            )?;

            if self.color_key_mask.is_some() {
                self.decoded_color_key_mask = self.decode_color_key_mask();
            }

            if invert {
                for value in self.ctx.decoded.data.to_mut() {
                    *value = 255 - *value;
                }
            }

            core::mem::take(&mut self.ctx.decoded.data).into_owned()
        } else {
            let mut components = decode_u8_samples(
                &self.ctx.decoded.data,
                self.ctx.width,
                self.ctx.height,
                &self.ctx.color_space,
                self.ctx.bits_per_component,
                &self.ctx.decode_arr,
            )?;

            fix_image_length(
                &mut components,
                self.ctx.width,
                &mut self.ctx.height,
                0,
                num_components,
            )?;

            components
        };

        if self
            .obj
            .transfer_function
            .as_ref()
            .is_none_or(|t| matches!(t, ActiveTransferFunction::Single(_)))
            && self.ctx.color_space.to_luma(&mut components).is_some()
        {
            if let Some(transfer_function) = &self.obj.transfer_function {
                transfer_function.apply_to(&mut components);
            }

            return Some(ImageData::Luma(LumaData {
                data: components,
                width: self.ctx.width,
                height: self.ctx.height,
                interpolate: self.obj.interpolate,
                scale_factors: self.ctx.scale_factors,
            }));
        }

        let mut rgb_data = self.convert_to_rgb(components)?;

        self.apply_transfer_function(&mut rgb_data);

        Some(ImageData::Rgb(rgb_data))
    }

    fn convert_to_rgb(&self, mut decoded: Vec<u8>) -> Option<RgbData> {
        if self
            .ctx
            .color_space
            .convert_in_place(&mut decoded)
            .is_none()
        {
            let out_len = (self.ctx.width as usize)
                .checked_mul(self.ctx.height as usize)?
                .checked_mul(3)?;
            let mut output = vec![0; out_len];
            self.ctx.color_space.convert(&decoded, &mut output)?;
            decoded = output;
        }

        Some(RgbData {
            data: decoded,
            width: self.ctx.width,
            height: self.ctx.height,
            interpolate: self.obj.interpolate,
            scale_factors: self.ctx.scale_factors,
        })
    }

    fn apply_transfer_function(&self, rgb_data: &mut RgbData) {
        if let Some(transfer_function) = &self.obj.transfer_function {
            transfer_function.apply_to(&mut rgb_data.data);
        }
    }

    fn decode_alpha(&mut self, image: &mut ImageData) -> Option<LumaData> {
        if let Some((alpha, matte_rgb)) = self.resolve_matte()
            && alpha.width == self.ctx.width
            && alpha.height == self.ctx.height
        {
            unpremultiply(image, &alpha.data, &matte_rgb);

            return Some(alpha);
        }

        // If the alpha channel is invalid, return no alpha so the main image can
        // still be returned (see PDFJS-19611).
        let dict = self.obj.stream.dict();

        // Patched: 2 as well, the colour preblended with the image's `/Matte` (black without
        // one) over its opacity channel, unblended as an SMask's Matte is (pdf.js reads it so);
        // it was drawn opaque, matte and all.
        let in_data = dict.get::<u8>(SMASK_IN_DATA);
        if let Some(1 | 2) = in_data {
            let mut data = self
                .ctx
                .decoded
                .image_data
                .as_mut()
                .and_then(|image| image.alpha.take())?;
            fix_image_length(&mut data, self.ctx.width, &mut self.ctx.height, 0, 1)?;
            if in_data == Some(2) {
                let mut matte_rgb = [0_u8; 3];
                if let Some(matte) = dict.get::<ColorComponents>(MATTE)
                    && matte.len() == self.ctx.color_space.num_components() as usize
                {
                    self.ctx.color_space.convert_values(&matte, &mut matte_rgb);
                }
                unpremultiply(image, &data, &matte_rgb);
            }

            Some(LumaData {
                data,
                width: self.ctx.width,
                height: self.ctx.height,
                interpolate: self.obj.interpolate,
                scale_factors: self.ctx.scale_factors,
            })
            // Note: `SMASK` field takes precedence over `MASK`, so order matters here.
        } else if let Some(s_mask) = dict
            .get::<Stream<'_>>(SMASK)
            .or_else(|| dict.get::<Stream<'_>>(MASK))
        {
            let obj = ImageXObject::new_mask(&s_mask, &self.obj.warning_sink, &self.obj.cache)?;

            decode_mask(&obj, self.target_dimension, None).map(|decoded| decoded.luma)
        } else if self.color_key_mask.is_some() {
            self.decoded_color_key_mask
                .take()
                .or_else(|| self.decode_color_key_mask())
        } else {
            None
        }
    }

    fn resolve_matte(&self) -> Option<(LumaData, [u8; 3])> {
        let s_mask = self.obj.stream.dict().get::<Stream<'_>>(SMASK)?;
        let matte = s_mask.dict().get::<ColorComponents>(MATTE)?;

        if matte.len() != self.ctx.color_space.num_components() as usize {
            return None;
        }

        // In theory, matte needs to be applied in the image's original color space,
        // but we always do it in RGB for now.
        let mut matte_rgb = [0_u8; 3];
        self.ctx.color_space.convert_values(&matte, &mut matte_rgb);

        let mask_obj = ImageXObject::new_mask(&s_mask, &self.obj.warning_sink, &self.obj.cache)?;
        let alpha = decode_mask(&mask_obj, self.target_dimension, None)?.luma;

        Some((alpha, matte_rgb))
    }

    fn decode_color_key_mask(&self) -> Option<LumaData> {
        let color_key_mask = self.color_key_mask.as_deref()?;
        let num_components = self.ctx.color_space.num_components() as usize;
        let components = unpack_samples(
            &self.ctx.decoded.data,
            self.ctx.width,
            self.ctx.height,
            num_components,
            self.ctx.bits_per_component,
        )?;
        let mut data = Vec::with_capacity(components.len() / num_components.max(1));

        for pixel in components.chunks_exact(num_components) {
            let mut value = 0;

            for (component, min_max) in pixel.iter().zip(color_key_mask.as_chunks::<2>().0) {
                if *component > min_max[1] || *component < min_max[0] {
                    value = 255;
                }
            }

            data.push(value);
        }

        let mut height = self.ctx.height;
        fix_image_length(&mut data, self.ctx.width, &mut height, 0, 1)?;

        Some(LumaData {
            data,
            width: self.ctx.width,
            height,
            interpolate: self.obj.interpolate,
            scale_factors: self.ctx.scale_factors,
        })
    }
}

fn unpremultiply(image: &mut ImageData, alpha: &[u8], matte_rgb: &[u8]) {
    // Patched: skip opaque (a == 255) pixels where `m + (c - m) * 1.0 == c`,
    // and look up `255.0 / a as f32` from a table (bit-identical to dividing).
    const INV_ALPHA: [f32; 256] = {
        let mut t = [0.0f32; 256];
        let mut i = 1;
        while i < 256 {
            t[i] = 255.0 / i as f32;
            i += 1;
        }
        t
    };
    match image {
        ImageData::Rgb(rgb) => {
            if let &[m0, m1, m2, ..] = matte_rgb {
                let (m0, m1, m2) = (m0 as f32, m1 as f32, m2 as f32);
                for (pixel, &a) in rgb.data.as_chunks_mut::<3>().0.iter_mut().zip(alpha.iter()) {
                    if a == 0 || a == 255 {
                        continue;
                    }
                    let inv_alpha = INV_ALPHA[a as usize];
                    pixel[0] = (m0 + (pixel[0] as f32 - m0) * inv_alpha) as u8;
                    pixel[1] = (m1 + (pixel[1] as f32 - m1) * inv_alpha) as u8;
                    pixel[2] = (m2 + (pixel[2] as f32 - m2) * inv_alpha) as u8;
                }
            } else {
                for (pixel, &a) in rgb.data.as_chunks_mut::<3>().0.iter_mut().zip(alpha.iter()) {
                    if a == 0 || a == 255 {
                        continue;
                    }
                    let inv_alpha = INV_ALPHA[a as usize];
                    for (c, &m) in pixel.iter_mut().zip(matte_rgb.iter()) {
                        let m = m as f32;
                        *c = (m + (*c as f32 - m) * inv_alpha) as u8;
                    }
                }
            }
        }
        ImageData::Luma(luma) => {
            let m = matte_rgb[0] as f32;
            for (c, &a) in luma.data.iter_mut().zip(alpha.iter()) {
                if a == 0 || a == 255 {
                    continue;
                }
                let inv_alpha = INV_ALPHA[a as usize];
                *c = (m + (*c as f32 - m) * inv_alpha) as u8;
            }
        }
    }
}
