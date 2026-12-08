//! Page transitions and presentation through the C interface: the `/Trans` and `/Dur` of a page,
//! a remote link's destination resolved against the file it names, and the compositor's frame for
//! one page pair. A platform only draws the frame the core computes, so the same file transitions
//! the same way on desktop, web, iOS and Android.
//!
//! Records are fixed-size and pointer-free (Kotlin reads their bytes at fixed offsets; Swift gets
//! them from the header). Everything the caller passes in is read during the call and nothing is
//! kept. The plan is opaque, immutable once made, sampled per frame from any thread, and freed
//! with reader_transition_plan_free.

use crate::{ReaderDocument, ReaderRect, ReaderStatus, bad, call, doc, out, page_of};
use reader_core::transition::{
    LayerPlan, LayerSource, MaskMode, PageTransition, RectF, TransitionDimension, TransitionDirection, TransitionFrame, TransitionMotion, TransitionPlan,
    TransitionStyle,
};
use std::ffi::c_char;

/// A `/Trans` split, blinds or box: horizontal lines or slats (`/Dm /H`, the default).
pub const READER_TRANS_DIM_H: u32 = 0;
/// Vertical (`/Dm /V`).
pub const READER_TRANS_DIM_V: u32 = 1;

/// Inward, from the edges (`/M /I`, the default).
pub const READER_TRANS_MOTION_IN: u32 = 0;
/// Outward, from the centre (`/M /O`).
pub const READER_TRANS_MOTION_OUT: u32 = 1;

/// No reveal mask (every style but Dissolve, Glitter and the 315° Wipe).
pub const READER_TRANS_MASK_NONE: u32 = 0;
pub const READER_TRANS_MASK_DISSOLVE: u32 = 1;
pub const READER_TRANS_MASK_GLITTER: u32 = 2;
pub const READER_TRANS_MASK_DIAGONAL_WIPE: u32 = 3;

/// The layer draws the page being left.
pub const READER_LAYER_OLD: u32 = 0;
/// The layer draws the page being arrived at.
pub const READER_LAYER_NEW: u32 = 1;

/// `Replace` (`/R`): the default, a cut. `/D` is ignored.
pub const READER_TRANS_REPLACE: u32 = 0;
pub const READER_TRANS_SPLIT: u32 = 1;
pub const READER_TRANS_BLINDS: u32 = 2;
pub const READER_TRANS_BOX: u32 = 3;
pub const READER_TRANS_WIPE: u32 = 4;
pub const READER_TRANS_DISSOLVE: u32 = 5;
pub const READER_TRANS_GLITTER: u32 = 6;
pub const READER_TRANS_FLY: u32 = 7;
pub const READER_TRANS_PUSH: u32 = 8;
pub const READER_TRANS_COVER: u32 = 9;
pub const READER_TRANS_UNCOVER: u32 = 10;
pub const READER_TRANS_FADE: u32 = 11;

/// The style's READER_TRANS_* code. `Replace` is 0, the default; the rest follow the table's order.
fn style_code(style: TransitionStyle) -> u32 {
    match style {
        TransitionStyle::Replace => READER_TRANS_REPLACE,
        TransitionStyle::Split => READER_TRANS_SPLIT,
        TransitionStyle::Blinds => READER_TRANS_BLINDS,
        TransitionStyle::Box => READER_TRANS_BOX,
        TransitionStyle::Wipe => READER_TRANS_WIPE,
        TransitionStyle::Dissolve => READER_TRANS_DISSOLVE,
        TransitionStyle::Glitter => READER_TRANS_GLITTER,
        TransitionStyle::Fly => READER_TRANS_FLY,
        TransitionStyle::Push => READER_TRANS_PUSH,
        TransitionStyle::Cover => READER_TRANS_COVER,
        TransitionStyle::Uncover => READER_TRANS_UNCOVER,
        TransitionStyle::Fade => READER_TRANS_FADE,
    }
}

/// A style from its code; an unknown code is `Replace`, never a cut the table doesn't have.
fn style_of(code: u32) -> TransitionStyle {
    match code {
        READER_TRANS_SPLIT => TransitionStyle::Split,
        READER_TRANS_BLINDS => TransitionStyle::Blinds,
        READER_TRANS_BOX => TransitionStyle::Box,
        READER_TRANS_WIPE => TransitionStyle::Wipe,
        READER_TRANS_DISSOLVE => TransitionStyle::Dissolve,
        READER_TRANS_GLITTER => TransitionStyle::Glitter,
        READER_TRANS_FLY => TransitionStyle::Fly,
        READER_TRANS_PUSH => TransitionStyle::Push,
        READER_TRANS_COVER => TransitionStyle::Cover,
        READER_TRANS_UNCOVER => TransitionStyle::Uncover,
        READER_TRANS_FADE => TransitionStyle::Fade,
        _ => TransitionStyle::Replace,
    }
}

fn mask_code(mask: MaskMode) -> u32 {
    match mask {
        MaskMode::None => READER_TRANS_MASK_NONE,
        MaskMode::Dissolve => READER_TRANS_MASK_DISSOLVE,
        MaskMode::Glitter => READER_TRANS_MASK_GLITTER,
        MaskMode::DiagonalWipe => READER_TRANS_MASK_DIAGONAL_WIPE,
    }
}

fn layer_code(source: LayerSource) -> u32 {
    match source {
        LayerSource::Old => READER_LAYER_OLD,
        LayerSource::New => READER_LAYER_NEW,
    }
}

fn rect_of(r: ReaderRect) -> RectF {
    RectF::new(r.x0, r.y0, r.x1 - r.x0, r.y1 - r.y0)
}

fn reader_rect(r: RectF) -> ReaderRect {
    ReaderRect { x0: r.x, y0: r.y, x1: r.right(), y1: r.bottom() }
}

/// One page's `/Trans` and `/Dur`, as presentation plays them.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderPagePresentation {
    /// 1 when the page has a `/Trans` (0: a cut, and every other field is empty).
    pub has_transition: u32,
    /// READER_TRANS_*.
    pub style: u32,
    /// The effect's seconds: `/D` clamped to what may play, 0 for Replace.
    pub duration: f32,
    /// READER_TRANS_DIM_*.
    pub dimension: u32,
    /// READER_TRANS_MOTION_*.
    pub motion: u32,
    /// `/Di` in degrees (0, 90, 180, 270, 315), or -1 for `/None`.
    pub direction: i32,
    /// `/SS`, Fly's start or end scale.
    pub scale: f32,
    /// 1 when `/B`, Fly's opaque patch, is set.
    pub opaque: u32,
    /// 1 when the page has a usable `/Dur` (a present 0 is a real hold).
    pub has_duration: u32,
    /// `/Dur`, seconds, capped at a day (0 when absent).
    pub page_duration: f32,
}

// The layout is part of the interface: Kotlin reads these bytes at these offsets.
const _: () = assert!(std::mem::size_of::<ReaderPagePresentation>() == 40);
const _: () = assert!(std::mem::align_of::<ReaderPagePresentation>() == 4);

/// One page layer of a transition frame: which texture, where it goes, and how much of it shows.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderTransitionLayer {
    /// 1 when this layer is drawn (0: nothing there).
    pub present: u32,
    /// READER_LAYER_OLD or READER_LAYER_NEW.
    pub source: u32,
    /// Its rectangle in stage space (points, origin top-left, y down).
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
    /// Stage points to translate it by.
    pub offset_x: f32,
    pub offset_y: f32,
    /// Scale about the rectangle's centre.
    pub scale: f32,
    /// 0..=1; the new page fades in over the old one.
    pub opacity: f32,
    /// READER_TRANS_MASK_*.
    pub mask: u32,
    /// Clips in use, 0..=16; the rest of clips is zero.
    pub clip_count: u32,
    /// Stage-space clips, [16].
    pub clips: [ReaderRect; 16],
}

const _: () = assert!(std::mem::size_of::<ReaderTransitionLayer>() == 304);
const _: () = assert!(std::mem::align_of::<ReaderTransitionLayer>() == 4);

/// The frame at one progress: at most two layers, the new page over the old one.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderTransitionFrame {
    pub layers: [ReaderTransitionLayer; 2],
    /// `t`, clamped to 0..=1.
    pub progress: f32,
    /// 1 once the new page is the only one shown.
    pub done: u32,
}

const _: () = assert!(std::mem::size_of::<ReaderTransitionFrame>() == 616);
const _: () = assert!(std::mem::align_of::<ReaderTransitionFrame>() == 4);

/// A transition fixed for one page pair and stage. Opaque: immutable once made, sampled per
/// frame, freed with reader_transition_plan_free.
pub struct ReaderTransitionPlan {
    inner: TransitionPlan,
}

fn layer_of(l: LayerPlan) -> ReaderTransitionLayer {
    let mut clips = [ReaderRect::default(); 16];
    for (dst, src) in clips.iter_mut().zip(l.clips.iter()) {
        *dst = reader_rect(*src);
    }
    ReaderTransitionLayer {
        present: 1,
        source: layer_code(l.source),
        x: l.rect.x,
        y: l.rect.y,
        w: l.rect.w,
        h: l.rect.h,
        offset_x: l.offset[0],
        offset_y: l.offset[1],
        scale: l.scale,
        opacity: l.opacity,
        mask: mask_code(l.mask),
        clip_count: u32::from(l.clip_count),
        clips,
    }
}

fn frame_of(f: TransitionFrame) -> ReaderTransitionFrame {
    ReaderTransitionFrame {
        layers: [f.layers[0].map_or_else(ReaderTransitionLayer::default, layer_of), f.layers[1].map_or_else(ReaderTransitionLayer::default, layer_of)],
        progress: f.progress,
        done: u32::from(f.done),
    }
}

/// A transition from a page's `spec`: its style (READER_TRANS_*), `/D` in seconds and `/Di` in
/// degrees (-1 for `/None`), the rest as `/Trans` carries it.
fn transition_of(spec: &ReaderPagePresentation) -> PageTransition {
    if spec.has_transition == 0 {
        return PageTransition::default();
    }
    PageTransition {
        style: style_of(spec.style),
        duration: spec.duration,
        dimension: if spec.dimension == READER_TRANS_DIM_V { TransitionDimension::Vertical } else { TransitionDimension::Horizontal },
        motion: if spec.motion == READER_TRANS_MOTION_OUT { TransitionMotion::Outward } else { TransitionMotion::Inward },
        direction: if spec.direction < 0 { TransitionDirection::None } else { TransitionDirection::Degrees(spec.direction.min(u16::MAX as i32) as u16) },
        scale: spec.scale,
        opaque: spec.opaque != 0,
    }
}

/// Page `page`'s `/Trans` and `/Dur` into `out_presentation`. A page without either leaves the
/// record empty; a page past the end is READER_STATUS_PAGE_OUT_OF_RANGE.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_page_presentation(document: *const ReaderDocument, page: u32, out_presentation: *mut ReaderPagePresentation) -> ReaderStatus {
    call(|| {
        let d = unsafe { doc(document) }?;
        let p = page_of(d, page)?;
        let info = d.page_presentation(p);
        let mut r = ReaderPagePresentation::default();
        if let Some(t) = info.transition {
            let n = t.normalized();
            r.has_transition = 1;
            r.style = style_code(n.style);
            r.duration = n.effective_duration();
            r.dimension = if n.dimension == TransitionDimension::Vertical { READER_TRANS_DIM_V } else { READER_TRANS_DIM_H };
            r.motion = if n.motion == TransitionMotion::Outward { READER_TRANS_MOTION_OUT } else { READER_TRANS_MOTION_IN };
            r.direction = n.direction.degrees().map_or(-1, i32::from);
            r.scale = n.scale;
            r.opaque = u32::from(n.opaque);
        }
        if let Some(secs) = info.duration_secs() {
            r.has_duration = 1;
            r.page_duration = secs;
        }
        unsafe { out(out_presentation, r) }
    })
}

/// Resolve a `/GoToR` destination against this (target) document: `dest_name` (null: none) is a
/// named destination in it, else page `page` (0-based) and `top` (NaN: the page's top) are used.
/// `out_page` (0-based) and `out_top` (NaN when the destination names none) say where to land;
/// READER_STATUS_INVALID_ARGUMENT when the destination names no page it has.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_resolve_remote_dest(
    document: *const ReaderDocument,
    page: i32,
    top: f32,
    dest_name: *const c_char,
    out_page: *mut u32,
    out_top: *mut f32,
) -> ReaderStatus {
    call(|| {
        let d = unsafe { doc(document) }?;
        let dest = match unsafe { crate::text_arg(dest_name, "the destination")? } {
            Some(name) => reader_core::RemoteDest::Named(name.to_string()),
            None if page < 0 => return Err(bad("no destination")),
            None => reader_core::RemoteDest::Explicit { page: page as usize, top: (!top.is_nan()).then_some(top) },
        };
        let (found, at) = d.resolve_remote_dest(&dest).ok_or_else(|| bad("the destination names no page"))?;
        if let Some(p) = unsafe { out_page.as_mut() } {
            *p = found.min(u32::MAX as usize) as u32;
        }
        if let Some(t) = unsafe { out_top.as_mut() } {
            *t = at.unwrap_or(f32::NAN);
        }
        Ok(())
    })
}

/// A transition plan from a page's `spec` (its style), as `reduced_motion` (0 through `spec`)
/// plays it, for the pair `from_page` to `to_page` (the mask's seed), on a `stage_w` x `stage_h`
/// stage with the pages at `old_rect` and `new_rect` (stage space, points from the top-left).
/// Free it with reader_transition_plan_free.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments, reason = "the C signature carries the whole spec: its style, the reduced-motion choice, both pages, the stage and both placements")]
pub unsafe extern "C" fn reader_transition_plan_new(
    spec: *const ReaderPagePresentation,
    reduced_motion: u32,
    from_page: u32,
    to_page: u32,
    stage_w: f32,
    stage_h: f32,
    old_rect: ReaderRect,
    new_rect: ReaderRect,
    plan_out: *mut *mut ReaderTransitionPlan,
) -> ReaderStatus {
    call(|| {
        let spec = unsafe { spec.as_ref() }.ok_or_else(|| bad("no presentation"))?;
        if !stage_w.is_finite() || !stage_h.is_finite() || stage_w < 0.0 || stage_h < 0.0 {
            return Err(bad("the stage isn't a size"));
        }
        let plan = TransitionPlan::new(transition_of(spec), reduced_motion != 0, from_page as usize, to_page as usize, [stage_w, stage_h], rect_of(old_rect), rect_of(new_rect));
        unsafe { out(plan_out, Box::into_raw(Box::new(ReaderTransitionPlan { inner: plan }))) }
    })
}

/// How long the transition runs, milliseconds (0 for a cut).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_transition_plan_duration_ms(plan: *const ReaderTransitionPlan) -> u64 {
    crate::get(0, || unsafe { plan.as_ref() }.map_or(0, |p| p.inner.duration_ms()))
}

/// Whether the plan has a reveal mask (Dissolve, Glitter, the 315° Wipe): paint it with
/// reader_transition_plan_apply_mask_delta, or upload the mask to a shader.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_transition_plan_has_mask(plan: *const ReaderTransitionPlan) -> u32 {
    crate::get(0, || u32::from(unsafe { plan.as_ref() }.is_some_and(|p| p.inner.mask().is_some())))
}

/// The frame at progress `t` (0..=1; NaN is 0) into `out`.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_transition_plan_sample(plan: *const ReaderTransitionPlan, t: f32, frame_out: *mut ReaderTransitionFrame) -> ReaderStatus {
    call(|| {
        let p = unsafe { plan.as_ref() }.ok_or_else(|| bad("no plan"))?;
        unsafe { out(frame_out, frame_of(p.inner.sample(t))) }
    })
}

/// Copy the cells a mask reveals in `(prev_t, next_t]` from `new_rgba` into `dst_rgba` (both
/// `width` x `height` RGBA8, `byte_len` bytes). A CPU fallback paints a dissolve at 120 fps with
/// no per-frame allocation: the cost is the cells that changed, not the page. A plan without a
/// mask changes nothing and says READER_STATUS_INVALID_ARGUMENT.
#[unsafe(no_mangle)]
#[allow(clippy::too_many_arguments, reason = "the C signature carries both buffers and their geometry")]
pub unsafe extern "C" fn reader_transition_plan_apply_mask_delta(
    plan: *const ReaderTransitionPlan,
    dst_rgba: *mut u8,
    new_rgba: *const u8,
    byte_len: usize,
    width: u32,
    height: u32,
    prev_t: f32,
    next_t: f32,
) -> ReaderStatus {
    call(|| {
        let p = unsafe { plan.as_ref() }.ok_or_else(|| bad("no plan"))?;
        let Some(mask) = p.inner.mask() else { return Err(bad("the transition has no mask")) };
        if dst_rgba.is_null() || new_rgba.is_null() || width == 0 || height == 0 {
            return Err(bad("no pixels to mask"));
        }
        let need = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)).ok_or_else(|| bad("the page is too big"))?;
        if byte_len < need {
            return Err(bad(&format!("a {width} x {height} mask needs {need} bytes, {byte_len} given")));
        }
        // SAFETY: `byte_len` readable bytes at `new_rgba` and writable at `dst_rgba`, the caller's.
        let (dst, src) = unsafe { (std::slice::from_raw_parts_mut(dst_rgba, need), std::slice::from_raw_parts(new_rgba, need)) };
        mask.apply_delta_rgba(dst, src, width, height, prev_t, next_t);
        Ok(())
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_transition_plan_free(plan: *mut ReaderTransitionPlan) {
    if !plan.is_null() {
        // SAFETY: a plan from reader_transition_plan_new, freed once, no sample still running.
        drop(unsafe { Box::from_raw(plan) });
    }
}