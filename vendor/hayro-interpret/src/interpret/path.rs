use crate::context::{Context, path_as_rect};
use crate::device::Device;
use crate::util::{BezPathExt, Float32Ext, x_y_advances};
use crate::{BlendMode, DrawMode, DrawProps, FillRule, Paint, StrokeProps};
use kurbo::{BezPath, Cap, Join, PathEl};

const DRAIN_PATH_ELEMENTS: usize = 4096;

pub(crate) fn fill_path<'a>(
    context: &mut Context<'a>,
    device: &mut impl Device<'a>,
    fill_rule: FillRule,
) {
    // Patched: a text-only device discards the path; count the fill (when visible, as
    // `fill_path_impl` would) and let `end_path` apply any pending clip from the path
    // as built. The drain case drops the path's storage without a clip, as below.
    if context.text_only() {
        let drained = context.clip_mut().is_none() && context.path().elements().len() >= DRAIN_PATH_ELEMENTS;
        if drained {
            drop(std::mem::take(context.path_mut()));
        }
        if context.ocg_state.is_visible() {
            let props = context.draw_props(false);
            device.draw_path(&BezPath::new(), props, &DrawMode::Fill(fill_rule));
        }
        if !drained {
            end_path(context, device);
        }
        return;
    }

    if context.clip_mut().is_none() && context.path().elements().len() >= DRAIN_PATH_ELEMENTS {
        let path = std::mem::take(context.path_mut());
        fill_path_owned(context, device, fill_rule, path);
        return;
    }

    fill_path_impl(context, device, fill_rule, None);
    end_path(context, device);
}

fn fill_path_owned<'a>(
    context: &mut Context<'a>,
    device: &mut impl Device<'a>,
    fill_rule: FillRule,
    path: BezPath,
) {
    if !context.ocg_state.is_visible() {
        return;
    }

    let props = context.draw_props(false);
    let bbox = path.fast_bounding_box();
    let (x_advance, y_advance) = x_y_advances(&props.transform);
    match (
        ((bbox.width() * x_advance.length()) as f32).is_nearly_zero(),
        ((bbox.height() * y_advance.length()) as f32).is_nearly_zero(),
    ) {
        (false, false) => {
            let draw_mode = DrawMode::Fill(fill_rule);
            if let Some(rect) = path_as_rect(&path) {
                drop(path);
                device.draw_rect(&rect, props, &draw_mode);
            } else {
                device.draw_path_owned(path, props, &draw_mode);
            }
        }
        _ => {
            drop(path);

            let mut path = BezPath::new();
            path.move_to((bbox.x0, bbox.y0));
            path.line_to((bbox.x1, bbox.y1));

            let scale = x_advance.length().max(y_advance.length()) as f32;
            let stroke_props = StrokeProps {
                line_width: if scale > 0.0 { 1.0 / scale } else { 0.001 },
                line_join: Join::Bevel,
                line_cap: Cap::Butt,
                ..Default::default()
            };

            device.draw_path(&path, props, &DrawMode::Stroke(stroke_props));
        }
    }
}

pub(crate) fn stroke_path<'a>(context: &mut Context<'a>, device: &mut impl Device<'a>) {
    // Patched: as `fill_path` above, plus the lone-point endpoint reset
    // `stroke_path_impl_with_props` makes when visible, since a pending clip `end_path`
    // applies is taken from this path.
    if context.text_only() {
        if context.ocg_state.is_visible() {
            if let [PathEl::MoveTo(p), PathEl::LineTo(_)] = context.path().elements()
                && p == context.last_point()
            {
                let point = *p;
                context.path_mut().elements_mut()[1] = PathEl::LineTo(point);
            }
            let stroke_props = context.stroke_props().clone();
            device.draw_path(&BezPath::new(), context.draw_props(true), &DrawMode::Stroke(stroke_props));
        }
        end_path(context, device);
        return;
    }

    stroke_path_impl(context, device, None);
    end_path(context, device);
}

pub(crate) fn fill_stroke_path<'a>(
    context: &mut Context<'a>,
    device: &mut impl Device<'a>,
    fill_rule: FillRule,
) {
    if !context.ocg_state.is_visible() {
        end_path(context, device);
        return;
    }

    // Patched: a text-only device counts the fill and the stroke separately (as the two
    // draws below do) and never sees the implicit group between them.
    if context.text_only() && !device.knocks_out() {
        let stroke_props = context.stroke_props().clone();
        device.draw_path(&BezPath::new(), context.draw_props(false), &DrawMode::Fill(fill_rule));
        device.draw_path(&BezPath::new(), context.draw_props(true), &DrawMode::Stroke(stroke_props));
        end_path(context, device);
        return;
    }

    let fill_props = context.draw_props(false);
    let stroke_props = context.draw_props(true);

    // Opaque solid Normal paint without a soft mask gives the same pixels
    // whether the fill and stroke composite separately or as one object.
    if is_simple_paint(&fill_props) && is_simple_paint(&stroke_props) {
        fill_path_impl_with_props(context, device, fill_rule, None, &fill_props);
        stroke_path_impl_with_props(context, device, None, &stroke_props);
        end_path(context, device);
        return;
    }

    // ISO 32000-1 11.7.4.4: a combined fill and stroke is one graphics object.
    // The prevailing soft mask and blend mode move to an enclosing group, and
    // the fill and stroke inside use the Normal blend mode with their own
    // alpha constants and no mask.
    let soft_mask = fill_props.soft_mask.clone();
    let blend_mode = fill_props.blend_mode;
    let fill_inner = DrawProps {
        soft_mask: None,
        blend_mode: BlendMode::Normal,
        ..fill_props
    };
    let stroke_inner = DrawProps {
        soft_mask: None,
        blend_mode: BlendMode::Normal,
        ..stroke_props
    };

    if device.knocks_out() {
        device.push_knockout_shape();
        fill_path_impl_with_props(context, device, fill_rule, None, &fill_inner);
        stroke_path_impl_with_props(context, device, None, &stroke_inner);
        device.pop_knockout_shape();
    }

    // The implicit group is isolated and knocking out (the explicit non-isolated
    // form is not modeled by the renderer), then composited with alpha 1 and the
    // prevailing blend mode and soft mask. Since the fill and stroke knock each
    // other out, this matches the non-isolated knockout semantics of the spec.
    device.push_group(1.0, soft_mask, blend_mode, true, true);
    fill_path_impl_with_props(context, device, fill_rule, None, &fill_inner);
    stroke_path_impl_with_props(context, device, None, &stroke_inner);
    device.pop_transparency_group();

    end_path(context, device);
}

fn is_simple_paint(props: &DrawProps<'_>) -> bool {
    props.blend_mode == BlendMode::Normal
        && props.soft_mask.is_none()
        && matches!(
            &props.paint,
            Paint::Color(color) if color.is_opaque()
        )
}

pub(crate) fn end_path<'a>(context: &mut Context<'a>, device: &mut impl Device<'a>) {
    if let Some(clip) = context.clip_mut().take()
        && !context.path().elements().is_empty()
    {
        let clip_path = context.ctm() * context.path().clone();
        context.push_clip_path(clip_path, clip, device);
    }

    context.path_mut().truncate(0);
    let elements = std::mem::take(context.path_mut()).into_elements();
    if elements.capacity() < DRAIN_PATH_ELEMENTS {
        *context.path_mut() = BezPath::from_vec(elements);
    }
}

pub(crate) fn close_path(context: &mut Context<'_>) {
    // This is necessary to prevent artifacts (see for example issue 157),
    // but it does cause some weird lines (maybe conflation artifacts) in
    // pdftc_900k_0907.
    if context.path().elements().last() != Some(&PathEl::ClosePath) && !context.path().elements().is_empty() {
        context.path_mut().close_path();

        *(context.last_point_mut()) = *context.sub_path_start();
    }
}

pub(crate) fn fill_path_impl<'a>(
    context: &mut Context<'a>,
    device: &mut impl Device<'a>,
    fill_rule: FillRule,
    path: Option<&BezPath>,
) {
    if !context.ocg_state.is_visible() {
        return;
    }

    let props = context.draw_props(false);
    fill_path_impl_with_props(context, device, fill_rule, path, &props);
}

fn fill_path_impl_with_props<'a>(
    context: &mut Context<'a>,
    device: &mut impl Device<'a>,
    fill_rule: FillRule,
    path: Option<&BezPath>,
    props: &DrawProps<'a>,
) {
    if !context.ocg_state.is_visible() {
        return;
    }

    let mut draw = |path: &BezPath| {
        // pdf.js issue 4260: Replace zero-sized paths with a small stroke instead.
        let bbox = path.fast_bounding_box();
        let (x_advance, y_advance) = x_y_advances(&props.transform);
        match (
            ((bbox.width() * x_advance.length()) as f32).is_nearly_zero(),
            ((bbox.height() * y_advance.length()) as f32).is_nearly_zero(),
        ) {
            (false, false) => {
                let draw_mode = DrawMode::Fill(fill_rule);
                if let Some(rect) = path_as_rect(path) {
                    device.draw_rect(&rect, props.clone(), &draw_mode);
                } else {
                    device.draw_path(path, props.clone(), &draw_mode);
                }
            }
            _ => {
                let mut path = BezPath::new();
                path.move_to((bbox.x0, bbox.y0));
                path.line_to((bbox.x1, bbox.y1));

                let scale = x_advance.length().max(y_advance.length()) as f32;
                let stroke_props = StrokeProps {
                    line_width: if scale > 0.0 { 1.0 / scale } else { 0.001 },
                    line_join: Join::Bevel,
                    line_cap: Cap::Butt,
                    ..Default::default()
                };

                device.draw_path(&path, props.clone(), &DrawMode::Stroke(stroke_props));
            }
        };
    };

    match path {
        None => draw(context.path()),
        Some(path) => draw(path),
    };
}

pub(crate) fn stroke_path_impl<'a>(
    context: &mut Context<'a>,
    device: &mut impl Device<'a>,
    path: Option<&BezPath>,
) {
    if !context.ocg_state.is_visible() {
        return;
    }

    let props = context.draw_props(true);
    stroke_path_impl_with_props(context, device, path, &props);
}

fn stroke_path_impl_with_props<'a>(
    context: &mut Context<'a>,
    device: &mut impl Device<'a>,
    path: Option<&BezPath>,
    props: &DrawProps<'a>,
) {
    if !context.ocg_state.is_visible() {
        return;
    }

    let stroke_props = context.stroke_props().clone();

    // LineTo nudges coincident endpoints to give a stroker a tangent. For a
    // lone point (dashed or not) keep its exact endpoint: only a round cap
    // paints it, and even the nudge itself can be visible under a large transform.
    if path.is_none()
        && let [PathEl::MoveTo(p), PathEl::LineTo(_)] = context.path().elements()
        && p == context.last_point()
    {
        let point = *p;
        context.path_mut().elements_mut()[1] = PathEl::LineTo(point);
    }
    let path = path.unwrap_or(context.path());
    let draw_mode = DrawMode::Stroke(stroke_props);

    if let Some(rect) = path_as_rect(path) {
        device.draw_rect(&rect, props.clone(), &draw_mode);
    } else {
        device.draw_path(path, props.clone(), &draw_mode);
    }
}
