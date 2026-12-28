use super::{GlobalState, Renderer, convert_blend_mode, derive_settings};
use hayro_interpret::{BlendMode, CacheKey, MaskType, SoftMask};
use kurbo::{Affine, Rect};
use vello_cpu::color::palette::css::BLACK;
use vello_cpu::color::{AlphaColor, Srgb};
use vello_cpu::{Mask, Pixmap, RenderSettings};

impl Renderer<'_> {
    pub(super) fn apply_soft_mask(&mut self, mask: Option<&SoftMask<'_>>) {
        if let Some(m) = mask {
            if self.ctx.recording() {
                self.ctx.unsupported("soft mask");
                return;
            }
            let coverage = self.draw_soft_mask(m);
            self.ctx.set_mask(coverage);
        } else {
            self.ctx.reset_mask();
        }
    }

    fn draw_soft_mask(&mut self, mask: &SoftMask<'_>) -> Mask {
        let size = (self.ctx.width(), self.ctx.height());
        let bounds = self.visible_bounds().intersect(mask.bounds());
        let area = if bounds.is_zero_area() { Rect::ZERO } else { bounds.expand() };
        let key = (mask.cache_key(), area.cache_key());
        if let Some(coverage) = self.masks.get(&key).and_then(vello_cpu::WeakMask::upgrade) {
            return coverage;
        }
        // Outside the group's BBox luminosity comes from BC, and TR may even map
        // zero to a nonzero alpha. Keep that constant rather than clipping the paint.
        let mut outside = [0];
        if mask.mask_type() == MaskType::Luminosity {
            let [r, g, b, _] = mask.background_color().to_rgba().to_rgba8();
            outside[0] = rgb_luminosity(r, g, b);
        }
        if let Some(transfer) = mask.transfer_function() {
            transfer.apply_to(&mut outside);
        }
        let origin = (area.x0 as u16, area.y0 as u16);
        let mask = if area.is_zero_area() {
            Mask::from_parts(Vec::new(), 0, 0)
        } else {
            // Like a decoded image, charge the RGBA scratch in 256-byte units.
            self.global.guard.charge(0);
            self.global.guard.charge_scene((area.area() as u64 * 4).div_ceil(256));
            raster_mask(mask, *self.ctx.render_settings(), area, self.global)
        };
        let coverage = mask.placed(origin, size, outside[0]);
        self.masks.insert(key, coverage.downgrade());
        coverage
    }

    /// A group of the content's own (an image's: its alpha, soft mask and blend mode).
    pub(super) fn push_transparency_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'_>>,
        blend_mode: BlendMode,
    ) {
        self.groups.push(super::Group { layer: true, knockout: false });
        self.push_group_layer(opacity, mask, blend_mode, false);
    }

    /// A form XObject's transparency group.
    pub(super) fn push_group(
        &mut self,
        opacity: f32,
        mask: Option<SoftMask<'_>>,
        blend_mode: BlendMode,
        isolated: bool,
        knockout: bool,
    ) {
        // A non-isolated group composited normally is its elements drawn straight onto the
        // backdrop, which is how they blend with it (a Multiply inside it multiplied with
        // nothing in a layer of its own: cyan on yellow came out cyan, not green). In a shape
        // everything is composited normally.
        let direct =
            !isolated && (self.shape != 0 || (opacity == 1.0 && mask.is_none() && blend_mode == BlendMode::Normal));
        // A knockout group's elements composite with its initial backdrop, which for a
        // non-isolated one is what's under it: left out (docs/plans.md), its elements blend.
        // A non-isolated, non-knockout group with Normal outer blend and opacity < 1 or a soft
        // mask starts from a copy of the backdrop so inner blend modes see it, then interpolates
        // back with opacity * mask (ISO 32000-1 §11.4.3–11.4.4, §11.6.5.2).
        let backdrop = !isolated && !knockout && blend_mode == BlendMode::Normal;
        self.groups.push(super::Group { layer: !direct, knockout: knockout && isolated });
        if !direct {
            self.push_group_layer(opacity, mask, blend_mode, backdrop);
        }
    }

    fn push_group_layer(&mut self, opacity: f32, mask: Option<SoftMask<'_>>, blend_mode: BlendMode, backdrop: bool) {
        // A knockout shape is all coverage.
        let (opacity, mask, blend_mode) =
            if self.shape != 0 { (1.0, None, BlendMode::Normal) } else { (opacity, mask, blend_mode) };
        let mask = if mask.is_some() && self.ctx.recording() {
            self.ctx.unsupported("soft mask group");
            None
        } else {
            mask
        };
        let blend = convert_blend_mode(blend_mode, self.theme);
        if self.theme.is_dark() && (self.highlight_depth != 0 || blend.mix == vello_cpu::peniko::Mix::Screen) {
            self.highlight_depth += 1;
        }
        let coverage = mask.as_ref().map(|m| self.draw_soft_mask(m));
        if backdrop && self.shape == 0 {
            self.ctx.push_backdrop_layer(Some(opacity), coverage);
        } else {
            self.ctx.push_layer(None, Some(blend), Some(opacity), coverage, None);
        }
    }

    pub(super) fn pop_transparency_group(&mut self) {
        self.ctx.reset_mask();
        if self.groups.pop().is_some_and(|g| !g.layer) {
            return;
        }
        self.highlight_depth = self.highlight_depth.saturating_sub(1);
        self.ctx.pop_layer();
    }
}

fn raster_mask(
    mask: &SoftMask<'_>,
    settings: RenderSettings,
    area: Rect,
    global: &GlobalState,
) -> Mask {
    let (width, height) = (area.width() as u16, area.height() as u16);
    let mut ctx = vello_cpu::RenderContext::new_with(width, height, derive_settings(&settings));
    ctx.set_aliasing_threshold(global.aliasing_threshold);
    // Mask colours encode coverage, not visible ink. Keep this child in original colours.
    let mut renderer = Renderer::new(&mut ctx, global);

    let bg_color = mask.background_color().to_rgba();
    let apply_bg = bg_color.to_rgba8() != BLACK.to_rgba8().to_u8_array();

    if apply_bg {
        renderer
            .ctx
            .set_paint(AlphaColor::<Srgb>::new(bg_color.components()));
        renderer
            .ctx
            .fill_rect(&Rect::new(0.0, 0.0, width as f64, height as f64));
        renderer.ctx.push_layer(None, None, None, None, None);
    }

    let offset = Affine::translate(-area.origin().to_vec2());
    mask.interpret_in(&mut renderer, offset.transform_rect_bbox(area), offset);

    if apply_bg {
        renderer.ctx.pop_layer();
    }

    let mut pix = Pixmap::new(width, height);
    renderer.ctx.flush();
    let mut resources = vello_cpu::Resources::default();
    renderer.ctx.render_to(&mut pix, &mut resources);

    let mut data: Vec<u8> = match mask.mask_type() {
        // Use PDF's DeviceRGB-to-DeviceGray weights rather than
        // Mask::new_luminance's CSS Rec.709 coefficients.
        MaskType::Luminosity => pix.data().iter().map(|p| rgb_luminosity(p.r, p.g, p.b)).collect(),
        MaskType::Alpha => {
            if mask.transfer_function().is_none() {
                return Mask::new_alpha(&pix);
            }
            pix.data().iter().map(|p| p.a).collect()
        }
    };

    if let Some(transfer_function) = mask.transfer_function() {
        transfer_function.apply_to(&mut data);
    }

    Mask::from_parts(data, pix.width(), pix.height())
}

/// Convert a premultiplied (over black) or opaque RGB triple to PDF luminosity
/// per ISO 32000-1 §11.5.3 and §10.3.2 (`0.30 * R + 0.59 * G + 0.11 * B`).
/// Note: §11.5.3 specifies CIE Y for CIE-based group spaces; here all mask
/// groups are already rasterized into RGB, so these weights are applied
/// uniformly as in common PDF viewers.
#[inline]
fn rgb_luminosity(r: u8, g: u8, b: u8) -> u8 {
    (0.3 * f32::from(r) + 0.59 * f32::from(g) + 0.11 * f32::from(b) + 0.5) as u8
}
