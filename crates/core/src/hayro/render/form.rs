use super::{FxHashMap, Renderer};
use hayro_interpret::{CacheKey, IsolatedForm};
use kurbo::{Affine, Rect};
use std::sync::Arc;
use vello_cpu::peniko::{Extend, ImageQuality, ImageSampler};
use vello_cpu::{Image, ImageSource, Pixmap};

// Expansions past these work thresholds are rasterized once and reused as a
// surface, even when they are not inside another cached surface. Repeated form
// DAGs well below the whole-page drawing budget would otherwise expand into
// thousands of vector layers.
const DENSE_CALLS: u64 = 1024;
const DENSE_UNITS: u64 = 131_072;
// Small form-space surfaces are rendered at a canonical side and area-filtered
// down per placement. Keeping the canonical size fixed lets placements with
// slightly different subpixel sizes share one rendered source.
const CANONICAL_SIDE: u16 = 256;
// Dense form-space surfaces stay within this pixel budget (four bytes per pixel).
const MAX_DENSE_PIXELS: u64 = 6_000_000;
// A dense group's outermost surface is rasterized once; sampling it at a higher
// internal resolution and filtering it down keeps the average of many small
// high-frequency forms composited with non-linear blend modes. The temporary
// canvas is capped so the extra cost stays bounded.
const SUPERSAMPLE_PIXELS: u64 = 16_500_000;
const SUPERSAMPLE_MAX: u16 = 4;

#[derive(Default)]
pub(super) struct Cache {
    sources: FxHashMap<u128, bool>,
    surfaces: FxHashMap<(u128, u128, u16, u16, crate::PageTheme, bool, bool), Arc<Pixmap>>,
    pub(super) remaining: u64,
    dense_used: u64,
    seen: rustc_hash::FxHashSet<(u128, u128, u16, u16)>,
}

fn canonical_size(width: u16, height: u16, bounds: Rect, transform: Affine) -> Option<(u16, u16)> {
    if width.max(height) > CANONICAL_SIDE {
        return None;
    }
    let [a, b, c, d, ..] = transform.as_coeffs();
    let w_exact = a.hypot(b) * bounds.width();
    let h_exact = c.hypot(d) * bounds.height();
    let max_exact = w_exact.max(h_exact);
    if !max_exact.is_finite() || max_exact <= 0. {
        return None;
    }
    // Keep the projected aspect so anisotropic transforms remain sharp.
    let scale = f64::from(CANONICAL_SIDE) / max_exact;
    let rw = (w_exact * scale).round().clamp(1., f64::from(CANONICAL_SIDE)) as u16;
    let rh = (h_exact * scale).round().clamp(1., f64::from(CANONICAL_SIDE)) as u16;
    // Only supersample; never enlarge a canonical surface to the target.
    if rw >= width && rh >= height && (rw != width || rh != height) {
        Some((rw, rh))
    } else {
        None
    }
}

fn dense_supersample(width: u16, height: u16) -> u16 {
    if width == 0 || height == 0 {
        return 1;
    }
    let pixels = u64::from(width) * u64::from(height);
    let mut factor = 1u16;
    while factor < SUPERSAMPLE_MAX {
        let next = factor + 1;
        let scaled = pixels.saturating_mul(u64::from(next) * u64::from(next));
        let rw = u32::from(width) * u32::from(next);
        let rh = u32::from(height) * u32::from(next);
        if scaled > SUPERSAMPLE_PIXELS || !crate::RenderRequest::fits(rw, rh) {
            break;
        }
        factor = next;
    }
    factor
}

// Exact area average of premultiplied RGBA8 from a larger surface.
pub(super) fn downsample(src: &Pixmap, width: u16, height: u16) -> Pixmap {
    let sw = usize::from(src.width());
    let sh = usize::from(src.height());
    let dw = usize::from(width);
    let dh = usize::from(height);
    let data = src.data_as_u8_slice();
    let mut out = Pixmap::new(width, height);
    out.set_may_have_transparency(src.may_have_transparency());
    let dst = out.data_as_u8_slice_mut();
    let denom = u64::from(src.width()) * u64::from(src.height());
    for dy in 0..dh {
        let y0 = dy * sh;
        let y1 = (dy + 1) * sh;
        let sy_start = y0 / dh;
        let sy_end = y1.div_ceil(dh).min(sh);
        for dx in 0..dw {
            let x0 = dx * sw;
            let x1 = (dx + 1) * sw;
            let sx_start = x0 / dw;
            let sx_end = x1.div_ceil(dw).min(sw);
            let mut sum = [0u64; 4];
            for sy in sy_start..sy_end {
                let oy = (y1.min((sy + 1) * dh) - y0.max(sy * dh)) as u64;
                for sx in sx_start..sx_end {
                    let ox = (x1.min((sx + 1) * dw) - x0.max(sx * dw)) as u64;
                    let weight = ox * oy;
                    let idx = (sy * sw + sx) * 4;
                    for (channel, value) in sum.iter_mut().enumerate() {
                        *value += u64::from(data[idx + channel]) * weight;
                    }
                }
            }
            let idx = (dy * dw + dx) * 4;
            let a = ((sum[3] + denom / 2) / denom) as u8;
            dst[idx] = (((sum[0] + denom / 2) / denom) as u8).min(a);
            dst[idx + 1] = (((sum[1] + denom / 2) / denom) as u8).min(a);
            dst[idx + 2] = (((sum[2] + denom / 2) / denom) as u8).min(a);
            dst[idx + 3] = a;
        }
    }
    out
}

impl Renderer<'_> {
    fn render_isolated_surface(
        &self,
        form: &IsolatedForm<'_, '_>,
        width: u16,
        height: u16,
        local: Affine,
        highlight: bool,
        dense: bool,
    ) -> Arc<Pixmap> {
        let mut ctx = self.child_context(width, height);
        let mut child = Renderer::new(&mut ctx, self.global);
        child.theme = self.theme;
        child.page_area = self.page_area;
        child.page_extent = self.page_extent;
        child.highlight_depth = usize::from(highlight);
        child.form_space = dense;
        let rect = Rect::new(0., 0., f64::from(width), f64::from(height));
        form.interpret(&mut child, local, rect);
        let mut pix = Pixmap::new(width, height);
        ctx.flush();
        ctx.render(&mut pix, &mut vello_cpu::Resources::default());
        Arc::new(pix)
    }

    pub(super) fn isolated(&mut self, form: &IsolatedForm<'_, '_>) -> bool {
        if self.inside_pattern
            || self.in_glyph_run
            || self.shape != 0
            || self.groups.iter().any(|g| g.knockout)
        {
            return false;
        }
        let Some(source) = form.source_key() else {
            return false;
        };
        let bounds = form.bounds;
        let transform = form.transform;
        let visible = transform
            .transform_rect_bbox(bounds)
            .intersect(self.visible_bounds());
        let guard = &self.global.guard;
        guard.charge(1);
        if visible.is_zero_area() {
            return true;
        }
        if !(bounds.width() > 0. && bounds.height() > 0. && transform.inverse().is_finite()) {
            return false;
        }

        // Keep the exact device lattice (including subpixel phase) for ordinary groups.
        // When expanding the graph would exhaust the page budget, evaluate
        // descendants on the group's own lattice and map that surface at each placement.
        let cache = &self.global.forms;
        let dense = if self.form_space {
            true
        } else {
            *cache.borrow_mut().sources.entry(source).or_insert_with(|| {
                form.exceeds_work(
                    guard.max_calls.min(DENSE_CALLS),
                    guard.budget.min(DENSE_UNITS),
                    || guard.check_cancelled(),
                )
            })
        };
        if self.ctx.recording() {
            if dense {
                // The recorder cannot replay a group raster at a different resolution.
                self.ctx.unsupported("isolated group raster");
            }
            return dense;
        }
        let target = visible.expand();
        let (width, height, local, placement) = if self.form_space {
            let [a, b, c, d, ..] = transform.as_coeffs();
            let w = (a.hypot(b) * bounds.width()).ceil();
            let h = (c.hypot(d) * bounds.height()).ceil();
            // Only cache contracting groups. A small window onto an enormous form
            // must never allocate the offscreen portion.
            if !(w > 0. && h > 0. && w <= f64::from(self.ctx.width()) && h <= f64::from(self.ctx.height())) {
                return false;
            }
            let local = Affine::scale_non_uniform(w / bounds.width(), h / bounds.height())
                * Affine::translate(-bounds.origin().to_vec2());
            (w as u16, h as u16, local, transform * local.inverse())
        } else {
            let placement = Affine::translate(target.origin().to_vec2());
            (
                target.width() as u16,
                target.height() as u16,
                placement.inverse() * transform,
                placement,
            )
        };
        let highlight = self.theme == crate::PageTheme::Night && self.highlight_depth != 0;
        let key = (
            source,
            local.cache_key(),
            width,
            height,
            self.theme,
            highlight,
            self.form_space,
        );
        // Most groups occur once. Keep those on the direct vector path, and
        // don't pay for a surface until its exact lattice recurs.
        if !dense && cache.borrow_mut().seen.insert((source, key.1, width, height)) {
            return false;
        }
        let pixels = u64::from(width) * u64::from(height);
        let hit = cache.borrow().surfaces.get(&key).cloned();
        let surface = if let Some(surface) = hit {
            surface
        } else {
            let canonical = if self.form_space {
                canonical_size(width, height, bounds, transform)
            } else {
                None
            };
            let canonical_surface = if let Some((render_width, render_height)) = canonical {
                let render_local = Affine::scale_non_uniform(
                    f64::from(render_width) / bounds.width(),
                    f64::from(render_height) / bounds.height(),
                ) * Affine::translate(-bounds.origin().to_vec2());
                let render_key = (
                    source,
                    render_local.cache_key(),
                    render_width,
                    render_height,
                    self.theme,
                    highlight,
                    self.form_space,
                );
                let render_pixels = u64::from(render_width) * u64::from(render_height);
                let cached = cache.borrow().surfaces.get(&render_key).cloned();
                let fits = cached.is_some()
                    || cache.borrow().dense_used.saturating_add(render_pixels) <= MAX_DENSE_PIXELS;
                if fits {
                    let source_surface = if let Some(surface) = cached {
                        surface
                    } else {
                        guard.charge(render_pixels / 256);
                        let surface = self.render_isolated_surface(
                            form,
                            render_width,
                            render_height,
                            render_local,
                            highlight,
                            dense,
                        );
                        let mut cache = cache.borrow_mut();
                        if cache.dense_used.saturating_add(render_pixels) <= MAX_DENSE_PIXELS {
                            cache.dense_used += render_pixels;
                            cache.surfaces.insert(render_key, surface.clone());
                        }
                        surface
                    };
                    // While both dimensions stay even, downsample by exact factors
                    // of two down to the smallest
                    // mip at least (width, height), leaving the remaining < 2x
                    // minification to the bilinear sampler below. Fractional box
                    // filtering followed by bilinear sampling double-blurs
                    // high-frequency content, biasing non-linear blend modes (e.g.
                    // Difference under-estimates |X - Y| when inputs are smoothed).
                    let (mut mw, mut mh) = (render_width, render_height);
                    while mw.is_multiple_of(2)
                        && mh.is_multiple_of(2)
                        && mw / 2 >= width
                        && mh / 2 >= height
                    {
                        mw /= 2;
                        mh /= 2;
                    }
                    // If an odd dimension stopped exact 2x halving while either
                    // axis is still at least 2x the target, area-average
                    // straight to the target to avoid bilinear aliasing.
                    if u32::from(mw) >= 2 * u32::from(width)
                        || u32::from(mh) >= 2 * u32::from(height)
                    {
                        (mw, mh) = (width, height);
                    }
                    if (mw, mh) == (render_width, render_height) {
                        Some(source_surface)
                    } else {
                        let mip_local = Affine::scale_non_uniform(
                            f64::from(mw) / bounds.width(),
                            f64::from(mh) / bounds.height(),
                        ) * Affine::translate(-bounds.origin().to_vec2());
                        let mip_key = (
                            source,
                            mip_local.cache_key(),
                            mw,
                            mh,
                            self.theme,
                            highlight,
                            self.form_space,
                        );
                        let cached_mip = cache.borrow().surfaces.get(&mip_key).cloned();
                        let mip = if let Some(mip) = cached_mip {
                            mip
                        } else {
                            guard.charge(render_pixels / 256);
                            let mip = Arc::new(downsample(&source_surface, mw, mh));
                            let mip_pixels = u64::from(mw) * u64::from(mh);
                            let mut cache = cache.borrow_mut();
                            if cache.dense_used.saturating_add(mip_pixels) <= MAX_DENSE_PIXELS {
                                cache.dense_used += mip_pixels;
                                cache.surfaces.insert(mip_key, mip.clone());
                            }
                            mip
                        };
                        Some(mip)
                    }
                } else {
                    None
                }
            } else {
                None
            };
            if let Some(surface) = canonical_surface {
                surface
            } else {
                // Across all groups keep at most one extra page of cached source pixels.
                if !dense && pixels > cache.borrow().remaining {
                    return false;
                }
                let supersample = if dense && !self.form_space {
                    dense_supersample(width, height)
                } else {
                    1
                };
                let render_width = width.saturating_mul(supersample);
                let render_height = height.saturating_mul(supersample);
                guard.charge(u64::from(render_width) * u64::from(render_height) / 256);
                let surface = if supersample > 1 {
                    let render_local = Affine::scale(f64::from(supersample)) * local;
                    let rendered = self.render_isolated_surface(
                        form,
                        render_width,
                        render_height,
                        render_local,
                        highlight,
                        dense,
                    );
                    Arc::new(downsample(&rendered, width, height))
                } else {
                    self.render_isolated_surface(
                        form,
                        width,
                        height,
                        local,
                        highlight,
                        dense,
                    )
                };
                let mut cache = cache.borrow_mut();
                if dense && self.form_space {
                    if cache.dense_used.saturating_add(pixels) <= MAX_DENSE_PIXELS {
                        cache.dense_used += pixels;
                        cache.surfaces.insert(key, surface.clone());
                    }
                } else if pixels <= cache.remaining {
                    cache.remaining -= pixels;
                    cache.surfaces.insert(key, surface.clone());
                }
                surface
            }
        };
        // The caller's group owns opacity, mask, blend mode and backdrop. No
        // instance state can leak into the cached transparent source.
        self.ctx.reset_mask();
        self.ctx.set_tint(None);
        self.ctx.set_blend_mode(Default::default());
        self.ctx.set_transform(transform);
        let paint_transform = if self.form_space
            && (surface.width() != width || surface.height() != height)
        {
            Affine::translate(bounds.origin().to_vec2())
                * Affine::scale_non_uniform(
                    bounds.width() / f64::from(surface.width()),
                    bounds.height() / f64::from(surface.height()),
                )
        } else {
            transform.inverse() * placement
        };
        self.ctx.set_paint_transform(paint_transform);
        self.ctx.set_paint(Image {
            image: ImageSource::Pixmap(surface),
            sampler: ImageSampler {
                x_extend: Extend::Pad,
                y_extend: Extend::Pad,
                quality: if self.form_space {
                    ImageQuality::Medium
                } else {
                    ImageQuality::Low
                },
                alpha: 1.,
            },
        });
        self.ctx.fill_rect(&bounds);
        true
    }
}
