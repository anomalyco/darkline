//! The tablet tabs natives: the C calls of `crate::tabs` with Java strings for the JSON. The
//! shim only converts; the handle's lifetime is the Kotlin `Tabs`'s (`tabsFree`).

use super::{guard, handle, new_string, status, string};
use crate::*;
use jni_sys::{JNIEnv, jclass, jlong, jstring};
use std::ptr;

/// A `ReaderString` made by a call as a Java string, freed here; null when the call failed.
unsafe fn take(env: *mut JNIEnv, s: ReaderStatus, t: *mut ReaderString) -> jstring {
    if handle(s, t) == 0 {
        return ptr::null_mut();
    }
    unsafe {
        let mut n = 0;
        let p = reader_string_utf8(t, &mut n);
        let out = new_string(env, &String::from_utf8_lossy(std::slice::from_raw_parts(p, n)));
        reader_string_free(t);
        out
    }
}

/// A window's tabs from saved JSON (null: none), or 0 with `lastStatus`.
pub(super) extern "system" fn tabs_new(env: *mut JNIEnv, _: jclass, saved: jstring) -> jlong {
    guard(0, || unsafe {
        let saved = string(env, saved).unwrap_or_default();
        let mut t = ptr::null_mut();
        let s = reader_tabs_new(saved.as_ptr(), saved.len(), &mut t);
        handle(s, t)
    })
}

/// One event's reply JSON, or null with `lastStatus`.
pub(super) extern "system" fn tabs_step(env: *mut JNIEnv, _: jclass, tabs: jlong, event: jstring) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let event = string(env, event).unwrap_or_default();
        let mut t = ptr::null_mut();
        let s = reader_tabs_step(tabs as *mut ReaderTabs, event.as_ptr(), event.len(), &mut t);
        take(env, s, t)
    })
}

/// The JSON to persist, or null with `lastStatus`.
pub(super) extern "system" fn tabs_saved(env: *mut JNIEnv, _: jclass, tabs: jlong) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let mut t = ptr::null_mut();
        let s = reader_tabs_saved(tabs as *const ReaderTabs, &mut t);
        take(env, s, t)
    })
}

/// The window's id in a reply's `others`.
pub(super) extern "system" fn tabs_window(_: *mut JNIEnv, _: jclass, tabs: jlong) -> jlong {
    guard(0, || unsafe { reader_tabs_window(tabs as *const ReaderTabs) as jlong })
}

pub(super) extern "system" fn tabs_free(_: *mut JNIEnv, _: jclass, tabs: jlong) {
    guard((), || unsafe {
        reader_tabs_free(tabs as *mut ReaderTabs);
        status(ReaderStatus::Ok);
    })
}