//! The 3D natives: the C calls of `crate::model3d`, moved across as handles, statuses, direct
//! buffers over the scene's immutable arenas, and a page query's copied records. Nothing is
//! decoded here; the shim only converts. Every unused return is a status the app can read from
//! `lastStatus()`.

use super::{direct, guard, handle, len, records, status, string, view};
use crate::*;
use jni_sys::{
    JNIEnv, jboolean, jclass, jfloat, jint, jintArray, jlong, jlongArray, jobject, jstring,
};
use std::ptr;

/// Page `page`'s 3D annotations (ReaderPageModel3D records, 40 bytes each), a copy the app owns.
pub(super) extern "system" fn page_models_3d(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let d = doc as *const ReaderDocument;
        let p = page.max(0) as u32;
        let mut v = vec![ReaderPageModel3D::default(); reader_page_models_3d(d, p, ptr::null_mut(), 0)];
        let n = reader_page_models_3d(d, p, v.as_mut_ptr(), v.len()).min(v.len());
        records(env, &v[..n])
    })
}

pub(super) extern "system" fn model3d_open(_: *mut JNIEnv, _: jclass, doc: jlong, page: jint, annot: jint, cancel: jlong) -> jlong {
    guard(0, || unsafe {
        let mut scene = ptr::null_mut();
        let s = reader_3d_open(
            doc as *const ReaderDocument,
            page.max(0) as u32,
            annot.max(0) as u32,
            cancel as *const ReaderCancel,
            &mut scene,
        );
        handle(s, scene)
    })
}

pub(super) extern "system" fn model3d_free(_: *mut JNIEnv, _: jclass, scene: jlong) {
    unsafe { reader_3d_free(scene as *mut Reader3DScene) }
}

pub(super) extern "system" fn model3d_live_scenes(_: *mut JNIEnv, _: jclass) -> jint {
    reader_3d_live_scenes() as jint
}

macro_rules! buffer_getter {
    ($name:ident, $call:ident, $ty:ty) => {
        pub(super) extern "system" fn $name(env: *mut JNIEnv, _: jclass, scene: jlong) -> jobject {
            guard(ptr::null_mut(), || unsafe {
                let mut n = 0usize;
                let p = $call(scene as *const Reader3DScene, &mut n);
                view(env, p, n)
            })
        }
    };
}

buffer_getter!(model3d_vertices, reader_3d_vertices, Reader3DVertex);
buffer_getter!(model3d_indices, reader_3d_indices, u32);
buffer_getter!(model3d_edges, reader_3d_edges, u32);
buffer_getter!(model3d_creases, reader_3d_creases, u32);
buffer_getter!(model3d_lines, reader_3d_lines, u32);
buffer_getter!(model3d_points, reader_3d_points, u32);
buffer_getter!(model3d_draws, reader_3d_draws, Reader3DDraw);
buffer_getter!(model3d_materials, reader_3d_materials, Reader3DMaterial);
buffer_getter!(model3d_nodes, reader_3d_nodes, Reader3DNode);
buffer_getter!(model3d_views, reader_3d_views, Reader3DView);
buffer_getter!(model3d_textures, reader_3d_textures, Reader3DTexture);

pub(super) extern "system" fn model3d_strings(env: *mut JNIEnv, _: jclass, scene: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut n = 0usize;
        let p = reader_3d_strings(scene as *const Reader3DScene, &mut n);
        view(env, p, n)
    })
}

/// out gets [width, height, needed bytes]; `rgba` null (or capacity 0) asks only for the size.
pub(super) extern "system" fn model3d_texture_decode(env: *mut JNIEnv, _: jclass, scene: jlong, index: jint, out: jintArray, rgba: jobject) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        if out.is_null() || len(env, out) < 3 {
            status(ReaderStatus::InvalidArgument);
            return ReaderStatus::InvalidArgument as jint;
        }
        let (pixels, capacity) = if rgba.is_null() {
            (ptr::null_mut(), 0)
        } else {
            match direct(env, rgba) {
                Some((p, cap)) => (p, cap),
                None => {
                    status(ReaderStatus::InvalidArgument);
                    return ReaderStatus::InvalidArgument as jint;
                }
            }
        };
        let (mut width, mut height, mut needed) = (0u32, 0u32, 0usize);
        let s = reader_3d_texture_decode(
            scene as *const Reader3DScene,
            index.max(0) as u32,
            &mut width,
            &mut height,
            pixels,
            capacity,
            &mut needed,
        );
        let values = [width as jint, height as jint, needed as jint];
        (**env).SetIntArrayRegion.unwrap()(env, out, 0, 3, values.as_ptr());
        status(s)
    })
}

pub(super) extern "system" fn model3d_resize(_: *mut JNIEnv, _: jclass, scene: jlong, width: jint, height: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_3d_resize(scene as *mut Reader3DScene, width.max(0) as u32, height.max(0) as u32)) })
}

pub(super) extern "system" fn model3d_orbit(_: *mut JNIEnv, _: jclass, scene: jlong, dyaw: jfloat, dpitch: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_3d_orbit(scene as *mut Reader3DScene, dyaw, dpitch)) })
}

pub(super) extern "system" fn model3d_pan(_: *mut JNIEnv, _: jclass, scene: jlong, dx: jfloat, dy: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_3d_pan(scene as *mut Reader3DScene, dx, dy)) })
}

pub(super) extern "system" fn model3d_zoom(_: *mut JNIEnv, _: jclass, scene: jlong, factor: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_3d_zoom(scene as *mut Reader3DScene, factor)) })
}

pub(super) extern "system" fn model3d_set_render_mode(_: *mut JNIEnv, _: jclass, scene: jlong, mode: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_3d_set_render_mode(scene as *mut Reader3DScene, mode.max(0) as u32)) })
}

pub(super) extern "system" fn model3d_set_lighting(_: *mut JNIEnv, _: jclass, scene: jlong, scheme: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_3d_set_lighting(scene as *mut Reader3DScene, scheme.max(0) as u32)) })
}

pub(super) extern "system" fn model3d_node_visible(_: *mut JNIEnv, _: jclass, scene: jlong, node: jint, visible: jboolean) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        status(reader_3d_set_node_visible(scene as *mut Reader3DScene, node.max(0) as u32, u32::from(visible != 0)))
    })
}

pub(super) extern "system" fn model3d_cross_section(_: *mut JNIEnv, _: jclass, scene: jlong, axis: jint, position: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_3d_set_cross_section(scene as *mut Reader3DScene, axis, position)) })
}

pub(super) extern "system" fn model3d_reset(_: *mut JNIEnv, _: jclass, scene: jlong) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_3d_reset(scene as *mut Reader3DScene)) })
}

pub(super) extern "system" fn model3d_set_view(env: *mut JNIEnv, _: jclass, scene: jlong, kind: jint, index: jint, name: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let text = string(env, name);
        let (bytes, length) = text.as_ref().map_or((ptr::null(), 0), |s| (s.as_ptr(), s.len()));
        status(reader_3d_set_view(scene as *mut Reader3DScene, kind.max(0) as u32, index.max(0) as u32, bytes, length))
    })
}

/// The 384-byte READER_3D_CAMERA written into the caller's direct buffer.
pub(super) extern "system" fn model3d_camera(env: *mut JNIEnv, _: jclass, scene: jlong, out: jobject) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, capacity)) = direct(env, out) else {
            status(ReaderStatus::InvalidArgument);
            return ReaderStatus::InvalidArgument as jint;
        };
        if capacity < std::mem::size_of::<Reader3DCamera>() {
            status(ReaderStatus::InvalidArgument);
            return ReaderStatus::InvalidArgument as jint;
        }
        status(reader_3d_camera(scene as *const Reader3DScene, p.cast::<Reader3DCamera>()))
    })
}

/// The effective visibility words, copied into an array the app owns.
pub(super) extern "system" fn model3d_node_visibility(env: *mut JNIEnv, _: jclass, scene: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let words = reader_3d_node_visibility(scene as *const Reader3DScene, ptr::null_mut(), 0);
        let mut v = vec![0u32; words];
        let n = reader_3d_node_visibility(scene as *const Reader3DScene, v.as_mut_ptr(), v.len()).min(v.len());
        records(env, &v[..n])
    })
}

/// stats gets [width, height, covered, dropped, non-finite depth, hash].
pub(super) extern "system" fn model3d_render_software(
    env: *mut JNIEnv,
    _: jclass,
    scene: jlong,
    width: jint,
    height: jint,
    flags: jint,
    pixels: jobject,
    stride: jint,
    cancel: jlong,
    stats: jlongArray,
) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, capacity)) = direct(env, pixels) else {
            status(ReaderStatus::InvalidArgument);
            return ReaderStatus::InvalidArgument as jint;
        };
        if stride < 0 {
            status(ReaderStatus::InvalidArgument);
            return ReaderStatus::InvalidArgument as jint;
        }
        let mut report = Reader3DRenderStats::default();
        let s = reader_3d_render_software(
            scene as *const Reader3DScene,
            width.max(0) as u32,
            height.max(0) as u32,
            flags.max(0) as u32,
            p,
            stride as usize,
            capacity,
            cancel as *const ReaderCancel,
            &mut report,
        );
        if s == ReaderStatus::Ok && !stats.is_null() {
            let values = [
                report.width as jlong,
                report.height as jlong,
                report.covered_pixels as jlong,
                report.dropped_triangles as jlong,
                report.non_finite_depth as jlong,
                report.hash as jlong,
            ];
            let n = len(env, stats).min(values.len());
            (**env).SetLongArrayRegion.unwrap()(env, stats, 0, n as jint, values.as_ptr());
        }
        status(s)
    })
}