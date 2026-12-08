//! The layers natives: the C calls of `crate::layers`, moved across as handles, a state array,
//! row and string arrays the app owns, and toggle values. The shim only converts; nothing is
//! resolved or cached here. Every unused return is a status the app can read from `lastStatus()`.

use super::{c_string, guard, handle, records, status, string};
use crate::*;
use jni_sys::{JNIEnv, jboolean, jclass, jint, jlong, jlongArray, jobject, jstring};
use std::ptr;

/// Whether the document has a layers panel, 0 for null.
pub(super) extern "system" fn document_has_layers(_: *mut JNIEnv, _: jclass, doc: jlong) -> jboolean {
    guard(0, || u8::from(unsafe { reader_document_has_layers(doc as *const ReaderDocument) }))
}

/// The layer state's generation, 0 when there is none.
pub(super) extern "system" fn document_layer_generation(_: *mut JNIEnv, _: jclass, doc: jlong) -> jlong {
    guard(0, || unsafe { reader_document_layer_generation(doc as *const ReaderDocument) } as jlong)
}

/// A list for layersItems and layersStrings (0: lastStatus); `state` gets
/// [count, hasLayers, isDefault, generation].
pub(super) extern "system" fn layers_open(env: *mut JNIEnv, _: jclass, doc: jlong, state: jlongArray) -> jlong {
    guard(0, || unsafe {
        let mut s = ReaderLayerState::default();
        let list = reader_layers_open(doc as *const ReaderDocument, &mut s);
        if list.is_null() {
            status(ReaderStatus::InvalidArgument);
            return 0;
        }
        if !state.is_null() {
            let values = [s.count as jlong, s.has_layers as jlong, s.is_default as jlong, s.generation as jlong];
            let n = super::len(env, state).min(values.len());
            (**env).SetLongArrayRegion.unwrap()(env, state, 0, n as jint, values.as_ptr());
        }
        handle(ReaderStatus::Ok, list)
    })
}

/// The list's ReaderLayerRow records (32 bytes each), copied into an array the app owns.
pub(super) extern "system" fn layers_items(env: *mut JNIEnv, _: jclass, list: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let n = reader_layers_items(list as *const ReaderLayerList, ptr::null_mut(), 0);
        let mut rows = vec![ReaderLayerRow::default(); n];
        let n = reader_layers_items(list as *const ReaderLayerList, rows.as_mut_ptr(), rows.len()).min(rows.len());
        records(env, &rows[..n])
    })
}

/// The UTF-8 bytes the rows' name offsets are into, copied into an array the app owns.
pub(super) extern "system" fn layers_strings(env: *mut JNIEnv, _: jclass, list: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let n = reader_layers_strings(list as *const ReaderLayerList, ptr::null_mut(), 0);
        let mut bytes = vec![0u8; n];
        let n = reader_layers_strings(list as *const ReaderLayerList, bytes.as_mut_ptr(), bytes.len()).min(bytes.len());
        records(env, &bytes[..n])
    })
}

pub(super) extern "system" fn layers_free(_: *mut JNIEnv, _: jclass, list: jlong) {
    unsafe { reader_layers_free(list as *mut ReaderLayerList) }
}

/// A READER_LAYER_TOGGLE value (a /Locked group doesn't move from the panel).
pub(super) extern "system" fn layer_set_visible(_: *mut JNIEnv, _: jclass, doc: jlong, id: jlong, visible: jboolean) -> jint {
    guard(ReaderLayerToggle::NotFound as jint, || unsafe {
        let mut generation = 0u64;
        let toggle = reader_layer_set_visible(doc as *const ReaderDocument, id as u64, visible != 0, &mut generation);
        super::LAST_STATUS.with(|l| l.set(ReaderStatus::Ok));
        toggle as jint
    })
}

/// Back to the document's default configuration: whether it moved.
pub(super) extern "system" fn layers_reset(_: *mut JNIEnv, _: jclass, doc: jlong) -> jboolean {
    guard(0, || unsafe {
        let mut generation = 0u64;
        let changed = reader_layers_reset(doc as *const ReaderDocument, &mut generation);
        super::LAST_STATUS.with(|l| l.set(ReaderStatus::Ok));
        u8::from(changed)
    })
}

/// Run a SetOCGState action as JSON: whether any layer's visibility changed (a /Locked group
/// moves: the action is the document's own instruction).
pub(super) extern "system" fn layers_apply_ocg_state(env: *mut JNIEnv, _: jclass, doc: jlong, json: jstring) -> jboolean {
    guard(0, || unsafe {
        let Some(action) = string(env, json) else {
            status(ReaderStatus::InvalidArgument);
            return 0;
        };
        let mut generation = 0u64;
        let changed = reader_layers_apply_ocg_state(doc as *const ReaderDocument, c_string(&action).as_ptr(), &mut generation);
        super::LAST_STATUS.with(|l| l.set(ReaderStatus::Ok));
        u8::from(changed)
    })
}
