//! The presentation natives: the C calls of `crate::presentation`, moved across as record copies
//! the app owns (a page's presentation, a sampled frame), a plan handle, and the two statuses a
//! mask delta and a destination resolution return. The shim only converts; the plan's lifetime is
//! the Kotlin `TransitionPlan`'s (`transitionPlanFree`).

use super::{direct, floats, guard, handle, len, records, status, string};
use crate::*;
use jni_sys::{JNIEnv, jboolean, jbyteArray, jclass, jfloat, jfloatArray, jint, jintArray, jlong, jobject, jstring};
use std::ffi::c_char;
use std::ptr;

/// Page `page`'s `/Trans` and `/Dur` (a PAGE_PRESENTATION-byte copy), or null with `lastStatus`.
pub(super) extern "system" fn page_presentation(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut p = ReaderPagePresentation::default();
        let s = reader_page_presentation(doc as *const ReaderDocument, page.max(0) as u32, &mut p);
        if s != ReaderStatus::Ok {
            status(s);
            return ptr::null_mut();
        }
        status(ReaderStatus::Ok);
        records(env, &[p])
    })
}

/// A `/GoToR` destination resolved against the document: the status, then `out_page` (0-based) and
/// `out_top` (NaN: the page's top). `dest_name` null means the explicit `page`/`top`.
pub(super) extern "system" fn resolve_remote_dest(
    env: *mut JNIEnv,
    _: jclass,
    doc: jlong,
    page: jint,
    top: jfloat,
    dest_name: jstring,
    out_page: jintArray,
    out_top: jfloatArray,
) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let name = string(env, dest_name).map(|s| super::c_string(&s));
        let mut found = 0u32;
        let mut at = f32::NAN;
        let s = reader_resolve_remote_dest(
            doc as *const ReaderDocument,
            page,
            top,
            name.as_ref().map_or(ptr::null(), |c| c.as_ptr()) as *const c_char,
            &mut found,
            &mut at,
        );
        if s == ReaderStatus::Ok {
            if !out_page.is_null() && len(env, out_page) >= 1 {
                let v = [found.min(i32::MAX as u32) as jint];
                (**env).SetIntArrayRegion.unwrap()(env, out_page, 0, 1, v.as_ptr());
            }
            if !out_top.is_null() && len(env, out_top) >= 1 {
                let v = [at];
                (**env).SetFloatArrayRegion.unwrap()(env, out_top, 0, 1, v.as_ptr());
            }
        }
        status(s)
    })
}

/// A plan from a page's presentation bytes: its handle, or 0 with `lastStatus`.
#[allow(clippy::too_many_arguments)]
pub(super) extern "system" fn transition_plan_new(
    env: *mut JNIEnv,
    _: jclass,
    spec: jbyteArray,
    reduced_motion: jboolean,
    from_page: jint,
    to_page: jint,
    stage_w: jfloat,
    stage_h: jfloat,
    old_rect: jfloatArray,
    new_rect: jfloatArray,
) -> jlong {
    guard(0, || unsafe {
        let size = size_of::<ReaderPagePresentation>();
        if spec.is_null() || len(env, spec) < size {
            return handle(ReaderStatus::InvalidArgument, ptr::null_mut::<u8>());
        }
        let mut p = ReaderPagePresentation::default();
        (**env).GetByteArrayRegion.unwrap()(env, spec, 0, size as jint, ptr::from_mut(&mut p).cast());
        let (o, n) = (floats(env, old_rect), floats(env, new_rect));
        if o.len() < 4 || n.len() < 4 {
            return handle(ReaderStatus::InvalidArgument, ptr::null_mut::<u8>());
        }
        let rect = |v: &[f32]| ReaderRect { x0: v[0], y0: v[1], x1: v[2], y1: v[3] };
        let mut plan = ptr::null_mut();
        let s = reader_transition_plan_new(&p, reduced_motion as u32, from_page.max(0) as u32, to_page.max(0) as u32, stage_w, stage_h, rect(&o), rect(&n), &mut plan);
        handle(s, plan)
    })
}

pub(super) extern "system" fn transition_plan_duration_ms(_: *mut JNIEnv, _: jclass, plan: jlong) -> jlong {
    guard(0, || unsafe { reader_transition_plan_duration_ms(plan as *const ReaderTransitionPlan) } as jlong)
}

pub(super) extern "system" fn transition_plan_has_mask(_: *mut JNIEnv, _: jclass, plan: jlong) -> jboolean {
    guard(0, || unsafe { reader_transition_plan_has_mask(plan as *const ReaderTransitionPlan) } as u8)
}

/// The frame at progress `t` (a TRANSITION_FRAME-byte copy), or null with `lastStatus`.
pub(super) extern "system" fn transition_plan_sample(env: *mut JNIEnv, _: jclass, plan: jlong, t: jfloat) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut f = ReaderTransitionFrame::default();
        let s = reader_transition_plan_sample(plan as *const ReaderTransitionPlan, t, &mut f);
        if s != ReaderStatus::Ok {
            status(s);
            return ptr::null_mut();
        }
        status(ReaderStatus::Ok);
        records(env, &[f])
    })
}

/// Paint the cells a mask reveals in `(prev_t, next_t]` from `new_pixels` into `dst`: both direct
/// RGBA8 buffers, `width` x `height`.
#[allow(clippy::too_many_arguments)]
pub(super) extern "system" fn transition_plan_apply_mask_delta(
    env: *mut JNIEnv,
    _: jclass,
    plan: jlong,
    dst: jobject,
    new_pixels: jobject,
    width: jint,
    height: jint,
    prev_t: jfloat,
    next_t: jfloat,
) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (Some((out, out_len)), Some((src, src_len))) = (direct(env, dst), direct(env, new_pixels)) else {
            return status(ReaderStatus::InvalidArgument);
        };
        if width <= 0 || height <= 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        let need = (width as usize).checked_mul(height as usize).and_then(|n| n.checked_mul(4)).unwrap_or(usize::MAX);
        if out_len < need || src_len < need {
            return status(ReaderStatus::InvalidArgument);
        }
        status(reader_transition_plan_apply_mask_delta(plan as *const ReaderTransitionPlan, out, src, out_len, width as u32, height as u32, prev_t, next_t))
    })
}

pub(super) extern "system" fn transition_plan_free(_: *mut JNIEnv, _: jclass, plan: jlong) {
    unsafe { reader_transition_plan_free(plan as *mut ReaderTransitionPlan) }
}