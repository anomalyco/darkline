use super::{Renderer, convert_fill_rule};
use hayro_interpret::{ClipPath, FillRule};
use kurbo::{Affine, BezPath, Rect};

impl Renderer<'_> {
    pub(super) fn visible_bounds(&self) -> Rect {
        self.clip_bounds.last().copied().unwrap_or_else(|| {
            Rect::new(0., 0., f64::from(self.ctx.width()), f64::from(self.ctx.height()))
        })
    }

    pub(super) fn push_clip_path_inner(&mut self, clip_path: &BezPath, fill: FillRule) {
        let old_transform = *self.ctx.transform();

        self.ctx.set_fill_rule(convert_fill_rule(fill));
        self.ctx.set_transform(Affine::IDENTITY);
        self.ctx.push_clip_path(clip_path);

        self.ctx.set_transform(old_transform);
    }

    pub(super) fn push_clip_path(&mut self, clip_path: &ClipPath) {
        const MAX_BACKDROP_CLIP_LAYERS: usize = 4;
        let next = self.visible_bounds().intersect(clip_path.path.control_box());
        self.clip_bounds.push(next);
        let can_layer = !next.is_zero_area()
            && self.clip_layer_depth < MAX_BACKDROP_CLIP_LAYERS
            && self.shape == 0
            && !self.inside_pattern
            && !self.in_type3_glyph
            && !self.groups.iter().any(|g| g.knockout);
        if can_layer {
            let old_transform = *self.ctx.transform();
            self.ctx.set_fill_rule(convert_fill_rule(clip_path.fill));
            self.ctx.set_transform(Affine::IDENTITY);
            let layered = self.ctx.push_backdrop_clip_layer(&clip_path.path);
            self.ctx.set_transform(old_transform);
            if layered {
                self.clip_is_layer.push(true);
                self.clip_layer_depth += 1;
                return;
            }
        }
        self.clip_is_layer.push(false);
        self.push_clip_path_inner(&clip_path.path, clip_path.fill);
    }

    pub(super) fn push_clip_rect(&mut self, rect: &Rect) {
        self.ctx.set_fill_rule(convert_fill_rule(FillRule::NonZero));
        self.ctx.set_transform(Affine::IDENTITY);
        let r = rect.abs();
        let snapped = crate::display::pixel_clip(Affine::IDENTITY, r).unwrap_or(r);
        self.clip_bounds.push(self.visible_bounds().intersect(snapped));
        self.clip_is_layer.push(false);
        self.ctx.push_clip_rect(rect);
    }

    pub(super) fn pop_clip(&mut self) {
        self.clip_bounds.pop();
        let is_layer = self.clip_is_layer.pop().unwrap_or(false);
        // Pixels outside the popped clip may hold a different backdrop.
        self.paper = None;
        self.ctx.reset_mask();
        if is_layer {
            self.clip_layer_depth = self.clip_layer_depth.saturating_sub(1);
            self.ctx.pop_layer();
        } else {
            self.ctx.pop_clip();
        }
    }
}
