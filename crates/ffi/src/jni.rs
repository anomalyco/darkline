//! The Android shim: `JNI_OnLoad` registers natives on `reader.ffi.Native` with `RegisterNatives`,
//! so the app declares them as `external fun` there and nothing is looked up by name per call. Each
//! is the C call of the same name ([`crate`]); the shim only moves values across:
//!
//! - handles are `long`s (0 when a call failed; `lastStatus()` and `lastError()` say why), statuses
//!   `int`s (`ReaderStatus`'s values);
//! - pixels go straight into the caller's direct `ByteBuffer` (`Bitmap.copyPixelsFromBuffer` takes
//!   the same premultiplied RGBA), and a result's records come back as direct `ByteBuffer`s over
//!   the result's own memory, valid until it's freed: read them in native byte order, with the
//!   header's record layouts;
//! - passwords cross as `ByteArray`s of UTF-8, copied here only into memory wiped when the call
//!   ends; the app wipes its own array (`fill(0)`) once the call returns;
//! - strings cross as UTF-16 (`GetStringChars`, `NewString`): Java's "modified UTF-8" isn't UTF-8
//!   for characters past the Basic Multilingual Plane.
//!
//! The Kotlin side:
//!
//! ```text
//! package reader.ffi
//! object Native {
//!     init { System.loadLibrary("reader") }
//!     external fun abiVersion(): Int
//!     external fun lastStatus(): Int
//!     external fun lastError(): String
//!     // 0 with lastStatus() PASSWORD_NEEDED (10) or PASSWORD_WRONG (11): ask, and open again
//!     external fun openPath(path: String, password: ByteArray?): Long
//!     external fun openFd(fd: Int, password: ByteArray?): Long   // ParcelFileDescriptor.fd
//!     external fun close(doc: Long)
//!     external fun pageCount(doc: Long): Int
//!     // every page's [width, height] pairs; status, | 0x10000 when they're exact
//!     // (flags: READER_PAGE_SIZES_EXACT 1 reads every page; quick otherwise)
//!     external fun pageSizes(doc: Long, flags: Int, exactPages: IntArray?, sizes: FloatArray): Int
//!     external fun pageHints(doc: Long): Int   // READER_HINT_* flags
//!     external fun cancelNew(): Long
//!     external fun cancel(cancel: Long)
//!     external fun cancelFree(cancel: Long)
//!     // status, | 0x10000 when the render was cut short (READER_RENDERED_TRUNCATED), | 0x20000
//!     // when every pixel is the first one's (READER_RENDERED_SOLID); flags: READER_RENDER_*
//!     // (READER_RENDER_RGBX 2: opaque, for a Bitmap with setHasAlpha(false))
//!     external fun render(doc: Long, page: Int, scale: Float, x: Int, y: Int, width: Int, height: Int,
//!                         pixels: ByteBuffer, stride: Int, cancel: Long, flags: Int): Int
//!     // the same, straight into an ARGB_8888 Bitmap's pixels (locked for the call; its stride),
//!     // at its top-left: no copy (Android only)
//!     external fun renderBitmap(doc: Long, page: Int, scale: Float, x: Int, y: Int, width: Int, height: Int,
//!                               bitmap: Bitmap, cancel: Long, flags: Int): Int
//!     // the same, with READER_PAGE_THEME_* bits; READER_RENDER_DARK_PAGES in flags is ignored
//!     external fun renderBitmapThemed(doc: Long, page: Int, scale: Float, x: Int, y: Int, width: Int, height: Int,
//!                                     bitmap: Bitmap, cancel: Long, flags: Int, theme: Long): Int
//!     external fun pageThemePaper(theme: Long): Int
//!     external fun pageThemeInk(theme: Long): Int
//!     external fun pageThemeIsDark(theme: Long): Boolean
//!     external fun pageThemeContrast(paperRgb: Int, inkRgb: Int): Float
//!     external fun pageThemeImproveInk(paperRgb: Int, inkRgb: Int): Int
//!     external fun thumbnail(doc: Long, page: Int, maxWidth: Int, maxHeight: Int, pixels: ByteBuffer,
//!                            stride: Int, cancel: Long, size: IntArray): Int   // size: [width, height]
//!     external fun textOpen(doc: Long, page: Int): Long
//!     external fun textChars(text: Long): ByteBuffer   // ReaderChar records
//!     external fun textWords(text: Long): ByteBuffer   // ReaderSpan
//!     external fun textUtf8(text: Long): ByteBuffer
//!     external fun textRange(text: Long, start: Int, end: Int): String
//!     external fun textFree(text: Long)
//!     external fun search(doc: Long, query: String, flags: Int, firstPage: Int, pageCount: Int,
//!                         maxHits: Int, cancel: Long): Long
//!     external fun searchHits(search: Long): ByteBuffer   // ReaderHit
//!     external fun searchRects(search: Long): ByteBuffer  // ReaderRect
//!     external fun searchFree(search: Long)
//!     external fun outlineOpen(doc: Long): Long
//!     external fun outlineItems(outline: Long): ByteBuffer    // ReaderOutlineItem
//!     external fun outlineStrings(outline: Long): ByteBuffer
//!     external fun outlineFree(outline: Long)
//!     external fun linksOpen(doc: Long, page: Int): Long
//!     external fun linksItems(links: Long): ByteBuffer        // ReaderLink
//!     external fun linksStrings(links: Long): ByteBuffer
//!     external fun linksFree(links: Long)
//!     // Page transitions and presentation (src/presentation.rs): pagePresentation is a copy
//!     // (PAGE_PRESENTATION bytes), and a plan is a handle sampled into a frame copy.
//!     // resolveRemoteDest fills outPage/outTop (NaN: the page's top) and returns a status
//!     external fun pagePresentation(doc: Long, page: Int): ByteArray?
//!     external fun resolveRemoteDest(doc: Long, page: Int, top: Float, destName: String?, outPage: IntArray, outTop: FloatArray): Int
//!     external fun transitionPlanNew(spec: ByteArray, reducedMotion: Boolean, fromPage: Int, toPage: Int, stageW: Float, stageH: Float, oldRect: FloatArray, newRect: FloatArray): Long
//!     external fun transitionPlanDurationMs(plan: Long): Long
//!     external fun transitionPlanHasMask(plan: Long): Boolean
//!     external fun transitionPlanSample(plan: Long, t: Float): ByteArray?   // TRANSITION_FRAME
//!     external fun transitionPlanApplyMaskDelta(plan: Long, dst: ByteBuffer, newPixels: ByteBuffer, width: Int, height: Int, prevT: Float, nextT: Float): Int
//!     external fun transitionPlanFree(plan: Long)
//!     // Formats: READER_FORMAT_* / READER_CAP_*, and the enabled-format mask (READER_FORMAT_BIT_*)
//!     external fun documentFormat(doc: Long): Int
//!     external fun documentCapabilities(doc: Long): Long
//!     external fun documentIsEditable(doc: Long): Boolean
//!     external fun documentFormatName(doc: Long): String   // e.g. "EPUB", "PDF"
//!     external fun setEnabledFormats(mask: Int)
//!     external fun enabledFormats(): Int
//!     external fun registeredFormats(): Int
//!     external fun formatsJson(): String   // enabled extensions, MIME types, UTIs and formats
//!     external fun documentPaginationIsProvisional(doc: Long): Boolean
//!     external fun documentReflowOptionsJson(doc: Long): String?
//!     external fun documentReflow(doc: Long, optionsJson: String, cancel: Long): Long
//!     external fun documentSettlePagination(doc: Long, cancel: Long): Long
//!     external fun documentAnchorAtJson(doc: Long, page: Int, hasTop: Boolean, top: Float): String?
//!     external fun documentLocateJson(doc: Long, locationJson: String, outTop: FloatArray): Int
//!     external fun documentNotePreviewJson(doc: Long, page: Int, linkIndex: Int): String?
//!     // Layers (src/layers.rs): layersOpen fills state with [count, hasLayers, isDefault, generation]
//!     external fun documentHasLayers(doc: Long): Boolean
//!     external fun documentLayerGeneration(doc: Long): Long
//!     external fun layersOpen(doc: Long, state: LongArray): Long   // layersItems, layersStrings, layersFree
//!     external fun layersItems(list: Long): ByteArray   // ReaderLayerRow records, 32 bytes each
//!     external fun layersStrings(list: Long): ByteArray
//!     external fun layersFree(list: Long)
//!     // a READER_LAYER_TOGGLE (0 unchanged, 1 changed, 2 locked, 3 not found)
//!     external fun layerSetVisible(doc: Long, id: Long, visible: Boolean): Int
//!     external fun layersReset(doc: Long): Boolean
//!     external fun layersApplyOcgState(doc: Long, actionJson: String): Boolean
//!     // a page's media (crates/ffi/src/media.rs): flags is a bit per kind (1 << READER_MEDIA_*)
//!     external fun pageMediaFlags(doc: Long, page: Int): Int
//!     external fun pageMedia(doc: Long, page: Int): Long   // mediaItems, mediaStrings, mediaListFree
//!     external fun mediaItems(list: Long): ByteBuffer   // ReaderMedia records, 72 bytes each
//!     external fun mediaStrings(list: Long): ByteBuffer
//!     external fun mediaListFree(list: Long)
//!     // streamOpen fills out with [byte length, READER_MEDIA_STREAM_* flags]; 0: lastStatus
//!     external fun mediaStreamOpen(doc: Long, page: Int, index: Int, cancel: Long, out: LongArray): Long
//!     external fun mediaStreamMime(stream: Long): ByteBuffer
//!     external fun mediaStreamExt(stream: Long): ByteBuffer
//!     // straight into the caller's array: the bytes read, or -1 (lastStatus)
//!     external fun mediaStreamReadAt(stream: Long, offset: Long, buf: ByteArray, bufOffset: Int, len: Int): Int
//!     external fun mediaStreamFree(stream: Long)
//!     // out gets [bytes written]; the caller closes its own fd
//!     external fun mediaWriteFd(doc: Long, page: Int, index: Int, fd: Int, cancel: Long, out: LongArray): Int
//!     external fun mediaRecordSize(): Int   // sizeof(ReaderMedia), 72
//!     // 3D models (src/model3d.rs): pageModels3D is a copy; every model3D* buffer is a direct
//!     // ByteBuffer over the scene's arena, valid until model3DFree (jni/model3d.rs)
//!     external fun pageModels3D(doc: Long, page: Int): ByteArray?
//!     external fun model3DOpen(doc: Long, page: Int, annot: Int, cancel: Long): Long
//!     external fun model3DFree(scene: Long)
//!     external fun model3DLiveScenes(): Int
//!     external fun model3DVertices(scene: Long): ByteBuffer
//!     external fun model3DIndices(scene: Long): ByteBuffer
//!     external fun model3DEdges(scene: Long): ByteBuffer
//!     external fun model3DCreases(scene: Long): ByteBuffer
//!     external fun model3DLines(scene: Long): ByteBuffer
//!     external fun model3DPoints(scene: Long): ByteBuffer
//!     external fun model3DDraws(scene: Long): ByteBuffer
//!     external fun model3DMaterials(scene: Long): ByteBuffer
//!     external fun model3DNodes(scene: Long): ByteBuffer
//!     external fun model3DViews(scene: Long): ByteBuffer
//!     external fun model3DTextures(scene: Long): ByteBuffer
//!     external fun model3DStrings(scene: Long): ByteBuffer
//!     external fun model3DTextureDecode(scene: Long, index: Int, out: IntArray, rgba: ByteBuffer?): Int
//!     external fun model3DResize(scene: Long, width: Int, height: Int): Int
//!     external fun model3DOrbit(scene: Long, dyaw: Float, dpitch: Float): Int
//!     external fun model3DPan(scene: Long, dx: Float, dy: Float): Int
//!     external fun model3DZoom(scene: Long, factor: Float): Int
//!     external fun model3DReset(scene: Long): Int
//!     external fun model3DSetView(scene: Long, kind: Int, index: Int, name: String?): Int
//!     external fun model3DRenderMode(scene: Long, mode: Int): Int
//!     external fun model3DLighting(scene: Long, scheme: Int): Int
//!     external fun model3DNodeVisible(scene: Long, node: Int, visible: Boolean): Int
//!     external fun model3DCrossSection(scene: Long, axis: Int, position: Float): Int
//!     external fun model3DCamera(scene: Long, out: ByteBuffer): Int
//!     external fun model3DNodeVisibility(scene: Long): ByteArray?
//!     external fun model3DRenderSoftware(scene: Long, width: Int, height: Int, flags: Int,
//!                                       pixels: ByteBuffer, stride: Int, cancel: Long, stats: LongArray): Int
//!     external fun setMemoryBudget(bytes: Long)
//!     external fun trim(level: Int)   // READER_TRIM_MODERATE 1, READER_TRIM_ALL 2
//!     external fun selectionNew(doc: Long): Long
//!     external fun selectionFree(selection: Long)
//!     // granularity: READER_SELECT_CHAR 0, WORD 1, LINE 2; x, y in page space
//!     external fun selectionStart(selection: Long, page: Int, x: Float, y: Float, granularity: Int): Int
//!     external fun selectionExtend(selection: Long, page: Int, x: Float, y: Float): Int
//!     external fun selectionMove(selection: Long, end: Int, page: Int, x: Float, y: Float): Int  // end: START 0, END 1
//!     external fun selectionAll(selection: Long): Int
//!     external fun selectionClear(selection: Long)
//!     // 1 when it covers text; range: [startPage, startIndex, endPage, endIndex, startRtl, endRtl]
//!     external fun selectionRange(selection: Long, range: IntArray): Int
//!     // a search handle (searchHits, searchRects, searchFree): one hit per page
//!     external fun selectionRects(selection: Long, firstPage: Int, pageCount: Int): Long
//!     external fun selectionText(selection: Long): String?   // null on failure (lastStatus)
//!     // reader.flow/1 (pages 1-based in it), firstPage 0-based; null on failure (lastStatus)
//!     external fun flow(doc: Long, firstPage: Int, pageCount: Int, cancel: Long): String?
//!     // reader_flow_copy: [text, html]; each place [firstPage, pageCount, block, piece, offset], -1 the end
//!     external fun flowCopy(doc: Long, from: IntArray, to: IntArray, cancel: Long): Array<String>?
//!     // reader_justify: a figure run's rows of tiles, [first, end, fills (0 or 1)] per row
//!     external fun justify(aspects: FloatArray, width: Float, height: Float, gap: Float): IntArray?
//!     // Editing (edit.rs): a session handle; changes return their status, then editState says
//!     // the rest: [revision, pageCount, pagesMoved, canUndo, canRedo, unsaved, journaled]
//!     external fun editBegin(doc: Long, password: ByteArray?, journalDir: String?, key: String?): Long
//!     external fun editEnd(edit: Long)
//!     external fun editRecoverable(edit: Long): Int
//!     external fun editRecover(edit: Long): Int
//!     external fun editDiscard(edit: Long): Int
//!     external fun editFit(edit: Long): Int   // READER_FIT_*: 0 same, 1 changed, 2 missing
//!     external fun editRekey(edit: Long, key: String): Int   // the journal under a new key (a new URI)
//!     // a session from a journal's base, the document's file gone (READER_FIT_MISSING)
//!     external fun editBeginJournal(journalDir: String, key: String, password: ByteArray?): Long
//!     external fun journals(journalDir: String): String?   // reader_journals' JSON; null on failure (lastStatus)
//!     external fun editState(edit: Long, state: LongArray): Int
//!     external fun editDocument(edit: Long): Long   // a document handle: close it
//!     external fun editDirty(edit: Long): ByteArray?    // ReaderDirty records, a copy
//!     external fun editPageMap(edit: Long): IntArray?   // a page's page before, a copy
//!     external fun setTempDir(dir: String?): Int  // reader_set_temp_dir: the app's cache folder
//!     external fun editUndo(edit: Long): Int
//!     external fun editRedo(edit: Long): Int
//!     // style: [r, g, b, opacity, width]
//!     external fun editMarkSelection(edit: Long, selection: Long, kind: Int, style: FloatArray): Int
//!     // points: x, y, pressure per point; strokeLengths: points per stroke
//!     external fun editAddInk(edit: Long, page: Int, points: FloatArray, strokeLengths: IntArray, style: FloatArray): Int
//!     external fun editAddNote(edit: Long, page: Int, x: Float, y: Float, text: String?, style: FloatArray): Int
//!     external fun editAddShape(edit: Long, page: Int, kind: Int, x0: Float, y0: Float, x1: Float, y1: Float, style: FloatArray): Int
//!     external fun editAddTextBox(edit: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float, text: String, style: FloatArray): Int
//!     external fun editSetTextBox(edit: Long, page: Int, id: Long, x0: Float, y0: Float, x1: Float, y1: Float, text: String, style: FloatArray): Int
//!     external fun editAnnotPlace(edit: Long, page: Int, id: Long): Int   // -1: none
//!     external fun textBoxLayout(text: String, x0: Float, y0: Float, x1: Float, y1: Float, size: Float): Long
//!     external fun textBoxLines(layout: Long): ByteArray?   // ReaderTextBoxLine records
//!     external fun textBoxCarets(layout: Long): ByteArray?   // 32-bit floats
//!     external fun textBoxExtent(layout: Long, extent: FloatArray)   // width, height
//!     external fun textBoxDraw(layout: Long, color: FloatArray, scale: Float, x: Float, y: Float, width: Int, height: Int, pixels: ByteBuffer, stride: Int): Int
//!     external fun textBoxFree(layout: Long)
//!     external fun renderHiding(doc: Long, page: Int, scale: Float, x: Int, y: Int, width: Int, height: Int, pixels: ByteBuffer, stride: Int, cancel: Long, flags: Int, hidden: Int): Int
//!     external fun renderHidingThemed(doc: Long, page: Int, scale: Float, x: Int, y: Int, width: Int, height: Int, pixels: ByteBuffer, stride: Int, cancel: Long, flags: Int, theme: Long, hidden: Int): Int
//!     external fun editAnnots(edit: Long, page: Int): Long   // annotsItems, annotsStrings, annotsFree
//!     external fun documentAnnots(doc: Long, page: Int): ByteArray?   // ReaderPageAnnot records
//!     external fun documentAnnotText(doc: Long, page: Int, index: Int, field: Int): String?
//!     external fun documentNoteMarkers(doc: Long, page: Int, zoom: Float, room: Float, noteSide: Float, side: Float, badge: Float): ByteArray?   // ReaderNoteMarker records
//!     external fun editLastAdded(edit: Long, out: LongArray): Boolean   // page, index, id
//!     external fun editAnnotId(edit: Long, page: Int, index: Int): Long   // -1: none
//!     external fun annotsItems(annots: Long): ByteBuffer     // ReaderAnnot records
//!     external fun annotsStrings(annots: Long): ByteBuffer
//!     external fun annotsFree(annots: Long)
//!     external fun editHit(edit: Long, page: Int, x: Float, y: Float): Long   // an id, 0: none
//!     external fun editMoveAnnot(edit: Long, page: Int, id: Long, x0: Float, y0: Float, x1: Float, y1: Float): Int
//!     external fun editRestyleAnnot(edit: Long, page: Int, id: Long, style: FloatArray, text: String?): Int
//!     external fun editDeleteAnnots(edit: Long, page: Int, ids: LongArray): Int
//!     // report: [incremental, bytes]
//!     external fun editSave(edit: Long, fd: Int, report: LongArray?): Int
//!     external fun editSaveAs(edit: Long, path: String?, fd: Int, key: String?, report: LongArray?): Int
//!     // Replace: over the file that changed since (READER_FIT_CHANGED); report as editSave's
//!     external fun editSaveOver(edit: Long, fd: Int, report: LongArray?): Int
//!     external fun editReduce(edit: Long, level: Int, path: String?, fd: Int, cancel: Long, report: LongArray?): Int
//!     // report: [before, after, target_bytes, smaller, images, met, dpi (rounded), quality]
//!     external fun editReduceToTarget(edit: Long, maxBytes: Long, path: String?, fd: Int, cancel: Long, report: LongArray?): Int
//!     external fun editSignatures(edit: Long): Int
//!     // JSON array of signature reports; eutlDir null: no local EU Trusted List cache
//!     external fun editVerifySignatures(edit: Long, eutlDir: String?): String?
//!     // Forms and signatures (edit/forms.rs)
//!     external fun editFormFields(edit: Long, page: Int): Long   // fieldsItems, fieldsOptions, fieldsStrings, fieldsFree
//!     external fun fieldsItems(fields: Long): ByteBuffer     // ReaderField records
//!     external fun fieldsOptions(fields: Long): ByteBuffer   // ReaderFieldOption records
//!     external fun fieldsStrings(fields: Long): ByteBuffer
//!     external fun fieldsFree(fields: Long)
//!     external fun editIsCertified(edit: Long): Int   // 0, or the certification's level 1..3
//!     external fun editSetFieldText(edit: Long, field: Long, text: String?): Int
//!     external fun editSetFieldBool(edit: Long, widget: Long, on: Boolean): Int
//!     external fun editSetFieldChoice(edit: Long, field: Long, indices: IntArray): Int
//!     external fun editAddSignatureInk(edit: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float, points: FloatArray, strokeLengths: IntArray, style: FloatArray): Int
//!     external fun editAddSignatureText(edit: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float, text: String, font: ByteBuffer, style: FloatArray): Int   // font: direct
//!     // data: direct; width 0: a PNG or JPEG file, else RGBA pixels
//!     external fun editAddSignatureImage(edit: Long, page: Int, x0: Float, y0: Float, x1: Float, y1: Float, data: ByteBuffer, width: Int, height: Int): Int
//!     // document scripts (edit/js.rs): READER_JS_* capability and state bits, reader.js/1 JSON
//!     external fun documentJavascript(doc: Long): Int
//!     external fun jsBegin(edit: Long, enabled: Boolean): Int
//!     external fun jsEnd(edit: Long)
//!     external fun jsState(edit: Long): Int
//!     external fun jsFire(edit: Long, event: String, answers: String?): ByteArray?
//!     external fun editPrintCopy(edit: Long, path: String): Int
//!     // form submits (edit/submit.rs): reader.edit_submit/1 JSON (prepare, send)
//!     external fun submitPrepare(edit: Long, url: String, fields: String?, flags: Int, userInitiated: Boolean): ByteArray?
//!     external fun submitSend(edit: Long, url: String, fields: String?, flags: Int): ByteArray?
//!     // camera scanning: scan*, editInsertScan, detector*, ocr* (Native.kt)
//!     // content: editTextRuns, runs*, editSetText, editReplace, editTextBlocks, textBlocks*,
//!     // paragraph*, editSetParagraph, editCloseUp, editPageImages, editImageAt,
//!     // editMoveImage, editDeleteImage, editAddImage, editRotatePages, editSetPages, editExtractPages,
//!     // editAddStamp, editInsertBlankPage, editInsertFile
//!     // stamps (edit/stamps.rs): stamps*, editPlaceStamp, editTurnStamp, editStampOpacity,
//!     // editStampInfo (Native.kt)
//! }
//! ```
//!
//! Calls take a `JNIEnv` (no `@CriticalNative`): every one is coarse, so its few tens of
//! nanoseconds are nothing next to its work.

use crate::*;

mod layers;
mod model3d;
mod presentation;
mod tabs;

use jni_sys::{JNI_ERR, JNI_OK, JNI_VERSION_1_6, JNIEnv, JNINativeMethod, JavaVM, jboolean, jbyteArray, jclass, jfloat, jfloatArray, jint, jintArray, jlong, jlongArray, jobject, jobjectArray, jstring};
use std::cell::Cell;
use std::ffi::c_void;
use std::ptr;
use zeroize::Zeroizing;

const CLASS: &CStr = c"reader/ffi/Native";

thread_local! {
    static LAST_STATUS: Cell<ReaderStatus> = const { Cell::new(ReaderStatus::Ok) };
}

/// Keep a call's status for `lastStatus()`; a handle when it succeeded, else 0.
fn handle<T>(s: ReaderStatus, h: *mut T) -> jlong {
    LAST_STATUS.with(|l| l.set(s));
    if s == ReaderStatus::Ok { h as jlong } else { 0 }
}

fn status(s: ReaderStatus) -> jint {
    LAST_STATUS.with(|l| l.set(s));
    s as jint
}

/// A Java string (null: none), from its UTF-16.
unsafe fn string(env: *mut JNIEnv, s: jstring) -> Option<String> {
    if s.is_null() {
        return None;
    }
    // SAFETY: `env` is this thread's, `s` a live local reference the JVM passed.
    unsafe {
        let n = (**env).GetStringLength.unwrap()(env, s) as usize;
        let chars = (**env).GetStringChars.unwrap()(env, s, ptr::null_mut());
        if chars.is_null() {
            return None;
        }
        let out = String::from_utf16_lossy(std::slice::from_raw_parts(chars, n));
        (**env).ReleaseStringChars.unwrap()(env, s, chars);
        Some(out)
    }
}

/// A NUL-terminated copy for the C calls (a string holding NUL is cut there).
fn c_string(s: &str) -> CString {
    CString::new(s.split('\0').next().unwrap_or("")).unwrap_or_default()
}

/// A password's bytes (null: none), in memory wiped when they're dropped.
unsafe fn password(env: *mut JNIEnv, a: jbyteArray) -> Option<Zeroizing<Vec<u8>>> {
    if a.is_null() {
        return None;
    }
    // SAFETY: `env` is this thread's, `a` a live local reference; the region is copied straight
    // into the wiped buffer.
    unsafe {
        let n = (**env).GetArrayLength.unwrap()(env, a).max(0) as usize;
        let mut v = Zeroizing::new(vec![0u8; n]);
        (**env).GetByteArrayRegion.unwrap()(env, a, 0, n as jint, v.as_mut_ptr().cast());
        Some(v)
    }
}

/// A password for the C calls: its pointer and length (null: none).
fn pw(p: &Option<Zeroizing<Vec<u8>>>) -> (*const u8, usize) {
    p.as_ref().map_or((ptr::null(), 0), |v| (v.as_ptr(), v.len()))
}

unsafe fn new_string(env: *mut JNIEnv, s: &str) -> jstring {
    let units: Vec<u16> = s.encode_utf16().collect();
    // SAFETY: `env` is this thread's; the units are copied.
    unsafe { (**env).NewString.unwrap()(env, units.as_ptr(), units.len() as i32) }
}

/// A non-null Java string for Kotlin callers that declare a non-null String: an empty string
/// when the JVM could not make one.
unsafe fn jstr(env: *mut JNIEnv, s: &str) -> jstring {
    let j = unsafe { new_string(env, s) };
    if j.is_null() {
        unsafe { new_string(env, "") }
    } else {
        j
    }
}

/// A result string's UTF-8 as a Java string and frees the result (null when there is none).
unsafe fn take_string(env: *mut JNIEnv, t: *mut ReaderString) -> jstring {
    if t.is_null() {
        return ptr::null_mut();
    }
    let mut n = 0;
    let p = unsafe { reader_string_utf8(t, &mut n) };
    let out = if p.is_null() { ptr::null_mut() } else { unsafe { new_string(env, &String::from_utf8_lossy(std::slice::from_raw_parts(p, n))) } };
    unsafe { reader_string_free(t) };
    out
}

/// A Java array's length (0 for null): checked before a region is written into it, which past its
/// end throws from inside the native call.
unsafe fn len(env: *mut JNIEnv, a: jobject) -> usize {
    if a.is_null() {
        return 0;
    }
    // SAFETY: `env` is this thread's, `a` a live array reference.
    unsafe { (**env).GetArrayLength.unwrap()(env, a).max(0) as usize }
}

/// A direct buffer's address and capacity (null when it isn't one).
unsafe fn direct(env: *mut JNIEnv, b: jobject) -> Option<(*mut u8, usize)> {
    if b.is_null() {
        return None;
    }
    // SAFETY: `env` is this thread's, `b` a live reference.
    unsafe {
        let p = (**env).GetDirectBufferAddress.unwrap()(env, b).cast::<u8>();
        let n = (**env).GetDirectBufferCapacity.unwrap()(env, b);
        (!p.is_null() && n >= 0).then_some((p, n as usize))
    }
}

/// A direct buffer over a result's memory (`n` items at `p`), which stays valid until it's freed.
unsafe fn view<T>(env: *mut JNIEnv, p: *const T, n: usize) -> jobject {
    // A buffer needs an address even when empty.
    let p = if p.is_null() { ptr::NonNull::<T>::dangling().as_ptr() } else { p.cast_mut() };
    // SAFETY: `env` is this thread's; the memory outlives the buffer while the caller keeps to the
    // result's lifetime.
    unsafe { (**env).NewDirectByteBuffer.unwrap()(env, p.cast::<c_void>(), (n * size_of::<T>()) as jlong) }
}

/// Run a native: a panic in the shim itself (the C calls catch their own) gives `default`.
fn guard<T>(default: T, f: impl FnOnce() -> T) -> T {
    catch_unwind(AssertUnwindSafe(f)).unwrap_or(default)
}

extern "system" fn abi_version(_: *mut JNIEnv, _: jclass) -> jint {
    READER_ABI_VERSION as jint
}

extern "system" fn last_status(_: *mut JNIEnv, _: jclass) -> jint {
    LAST_STATUS.with(|l| l.get()) as jint
}

extern "system" fn last_error(env: *mut JNIEnv, _: jclass) -> jstring {
    guard(ptr::null_mut(), || unsafe { new_string(env, &CStr::from_ptr(reader_last_error()).to_string_lossy()) })
}

extern "system" fn open_path(env: *mut JNIEnv, _: jclass, path: jstring, pass: jbyteArray) -> jlong {
    guard(0, || unsafe {
        let Some(p) = string(env, path) else { return handle(ReaderStatus::InvalidArgument, ptr::null_mut::<u8>()) };
        let pass = password(env, pass);
        let (pp, pn) = pw(&pass);
        let mut d = ptr::null_mut();
        let s = reader_open_path(c_string(&p).as_ptr(), pp, pn, &mut d);
        handle(s, d)
    })
}

extern "system" fn open_fd(env: *mut JNIEnv, _: jclass, fd: jint, pass: jbyteArray) -> jlong {
    guard(0, || unsafe {
        let pass = password(env, pass);
        let (pp, pn) = pw(&pass);
        let mut d = ptr::null_mut();
        let s = reader_open_fd(fd, pp, pn, &mut d);
        handle(s, d)
    })
}

extern "system" fn close(_: *mut JNIEnv, _: jclass, doc: jlong) {
    unsafe { reader_close(doc as *mut ReaderDocument) }
}

extern "system" fn page_count(_: *mut JNIEnv, _: jclass, doc: jlong) -> jint {
    unsafe { reader_page_count(doc as *const ReaderDocument) as jint }
}

/// The document's format (READER_FORMAT_*): READER_FORMAT_PDF for null.
extern "system" fn document_format(_: *mut JNIEnv, _: jclass, doc: jlong) -> jint {
    guard(READER_FORMAT_PDF as jint, || unsafe { reader_document_format(doc as *const ReaderDocument) as jint })
}

/// The document's capability bits (READER_CAP_*): 0 for null.
extern "system" fn document_capabilities(_: *mut JNIEnv, _: jclass, doc: jlong) -> jlong {
    guard(0, || unsafe { reader_document_capabilities(doc as *const ReaderDocument) as jlong })
}

/// Whether the document accepts an edit session: false for null.
extern "system" fn document_is_editable(_: *mut JNIEnv, _: jclass, doc: jlong) -> jboolean {
    guard(0, || u8::from(unsafe { reader_document_is_editable(doc as *const ReaderDocument) }))
}

/// The document's format name (e.g. "EPUB", "PDF"), never null (empty for a null document).
extern "system" fn document_format_name(env: *mut JNIEnv, _: jclass, doc: jlong) -> jstring {
    let out = guard(ptr::null_mut(), || unsafe {
        let d = doc as *const ReaderDocument;
        let n = reader_document_format_name(d, ptr::null_mut(), 0);
        if n == 0 {
            return jstr(env, "");
        }
        let mut b = vec![0u8; n];
        let n = reader_document_format_name(d, b.as_mut_ptr(), b.len()).min(b.len());
        if n == 0 {
            return jstr(env, "");
        }
        jstr(env, &String::from_utf8_lossy(&b[..n]))
    });
    if out.is_null() { unsafe { jstr(env, "") } } else { out }
}

/// Which built-in formats may open (READER_FORMAT_BIT_*); set before opening.
extern "system" fn set_enabled_formats(_: *mut JNIEnv, _: jclass, mask: jint) {
    reader_set_enabled_formats(mask as u32)
}

/// The enabled built-in format bits (READER_FORMAT_BIT_*).
extern "system" fn enabled_formats(_: *mut JNIEnv, _: jclass) -> jint {
    guard(0, || reader_enabled_formats() as jint)
}

/// The registered built-in format bits (READER_FORMAT_BIT_*).
extern "system" fn registered_formats(_: *mut JNIEnv, _: jclass) -> jint {
    guard(0, || reader_registered_formats() as jint)
}

/// reader_formats_json: what file pickers and share sheets accept now, and every format.
extern "system" fn formats_json(env: *mut JNIEnv, _: jclass) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let mut t = ptr::null_mut();
        let s = reader_formats_json(&mut t);
        status(s);
        let out = take_string(env, t);
        if out.is_null() { jstr(env, "") } else { out }
    })
}

extern "system" fn document_pagination_is_provisional(_: *mut JNIEnv, _: jclass, doc: jlong) -> jboolean {
    guard(0, || u8::from(unsafe { reader_document_pagination_is_provisional(doc as *const ReaderDocument) }))
}

/// reader_document_reflow_options_json, or null with lastStatus (UNSUPPORTED when not reflowable).
extern "system" fn document_reflow_options_json(env: *mut JNIEnv, _: jclass, doc: jlong) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let mut t = ptr::null_mut();
        let s = reader_document_reflow_options_json(doc as *const ReaderDocument, &mut t);
        status(s);
        if s != ReaderStatus::Ok {
            reader_string_free(t);
            return ptr::null_mut();
        }
        take_string(env, t)
    })
}

/// reader_document_reflow: a new document handle, or 0 with lastStatus.
extern "system" fn document_reflow(env: *mut JNIEnv, _: jclass, doc: jlong, options_json: jstring, cancel: jlong) -> jlong {
    guard(0, || unsafe {
        let Some(options) = string(env, options_json) else {
            return handle(ReaderStatus::InvalidArgument, ptr::null_mut::<ReaderDocument>());
        };
        let mut out = ptr::null_mut();
        let s = reader_document_reflow(doc as *const ReaderDocument, options.as_ptr(), options.len(), cancel as *const ReaderCancel, &mut out);
        handle(s, out)
    })
}

/// reader_document_settle_pagination: a new handle when pagination changed, else 0 with lastStatus
/// OK when it was already exact.
extern "system" fn document_settle_pagination(_: *mut JNIEnv, _: jclass, doc: jlong, cancel: jlong) -> jlong {
    guard(0, || unsafe {
        let mut out = ptr::null_mut();
        let s = reader_document_settle_pagination(doc as *const ReaderDocument, cancel as *const ReaderCancel, &mut out);
        handle(s, out)
    })
}

/// reader_document_anchor_at_json, or null on failure (lastStatus).
extern "system" fn document_anchor_at_json(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, has_top: jboolean, top: jfloat) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        if page < 0 {
            status(ReaderStatus::InvalidArgument);
            return ptr::null_mut();
        }
        let mut t = ptr::null_mut();
        let s = reader_document_anchor_at_json(doc as *const ReaderDocument, page as u32, has_top != 0, top, &mut t);
        status(s);
        if s != ReaderStatus::Ok {
            reader_string_free(t);
            return ptr::null_mut();
        }
        take_string(env, t)
    })
}

/// reader_document_locate_json: 0-based page, or -1 when not found or on failure (lastStatus);
/// outTop[0] is the top or NaN.
extern "system" fn document_locate_json(env: *mut JNIEnv, _: jclass, doc: jlong, location_json: jstring, out_top: jfloatArray) -> jint {
    guard(-1, || unsafe {
        let Some(location) = string(env, location_json) else {
            status(ReaderStatus::InvalidArgument);
            return -1;
        };
        if out_top.is_null() || len(env, out_top) < 1 {
            status(ReaderStatus::InvalidArgument);
            return -1;
        }
        let (mut page, mut has_top, mut top) = (u32::MAX, false, f32::NAN);
        let s = reader_document_locate_json(doc as *const ReaderDocument, location.as_ptr(), location.len(), &mut page, &mut has_top, &mut top);
        status(s);
        if s != ReaderStatus::Ok {
            return -1;
        }
        let t = [if has_top { top } else { f32::NAN }];
        (**env).SetFloatArrayRegion.unwrap()(env, out_top, 0, 1, t.as_ptr());
        if page == u32::MAX { -1 } else { page.min(i32::MAX as u32) as jint }
    })
}

/// reader_document_note_preview_json, or null with lastStatus OK when there is no preview.
extern "system" fn document_note_preview_json(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, link_index: jint) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        if page < 0 || link_index < 0 {
            status(ReaderStatus::InvalidArgument);
            return ptr::null_mut();
        }
        let mut t = ptr::null_mut();
        let s = reader_document_note_preview_json(doc as *const ReaderDocument, page as u32, link_index as u32, &mut t);
        status(s);
        if s != ReaderStatus::Ok {
            reader_string_free(t);
            return ptr::null_mut();
        }
        take_string(env, t)
    })
}

extern "system" fn page_sizes(env: *mut JNIEnv, _: jclass, doc: jlong, flags: jint, exact_pages: jintArray, sizes: jfloatArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let n = reader_page_count(doc as *const ReaderDocument) as usize;
        // Security: a forged /Count can claim MAX_LAZY_PAGES pages from a tiny file; the
        // per-document buffer call is capped before any n-sized allocation here (and in
        // reader_page_sizes), so the count cannot buy hundreds of MiB of native memory.
        if !bulk_page_sizes_fit(n) {
            return status(ReaderStatus::Limit);
        }
        if sizes.is_null() || ((**env).GetArrayLength.unwrap()(env, sizes).max(0) as usize) < n * 2 {
            return status(ReaderStatus::InvalidArgument);
        }
        let first: Vec<u32> = if exact_pages.is_null() {
            Vec::new()
        } else {
            let k = (**env).GetArrayLength.unwrap()(env, exact_pages).max(0) as usize;
            let mut v = vec![0 as jint; k];
            (**env).GetIntArrayRegion.unwrap()(env, exact_pages, 0, k as jint, v.as_mut_ptr());
            v.into_iter().map(|p| p.max(0) as u32).collect()
        };
        let mut out = vec![ReaderSize::default(); n];
        let mut exact = 0u32;
        let st = reader_page_sizes(doc as *const ReaderDocument, flags as u32, first.as_ptr(), first.len(), out.as_mut_ptr(), n, &mut exact);
        if st == ReaderStatus::Ok {
            let flat: Vec<jfloat> = out.iter().flat_map(|s| [s.width, s.height]).collect();
            (**env).SetFloatArrayRegion.unwrap()(env, sizes, 0, flat.len() as jint, flat.as_ptr());
        }
        status(st) | if exact != 0 { 0x10000 } else { 0 }
    })
}

extern "system" fn page_hints(_: *mut JNIEnv, _: jclass, doc: jlong) -> jint {
    unsafe { reader_page_hints(doc as *const ReaderDocument) as jint }
}

extern "system" fn cancel_new(_: *mut JNIEnv, _: jclass) -> jlong {
    reader_cancel_new() as jlong
}

extern "system" fn cancel(_: *mut JNIEnv, _: jclass, c: jlong) {
    unsafe { reader_cancel_cancel(c as *const ReaderCancel) }
}

extern "system" fn cancel_free(_: *mut JNIEnv, _: jclass, c: jlong) {
    unsafe { reader_cancel_free(c as *mut ReaderCancel) }
}

#[allow(clippy::too_many_arguments)]
extern "system" fn render(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, scale: jfloat, x: jint, y: jint, w: jint, h: jint, pixels: jobject, stride: jint, c: jlong, flags: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, n)) = direct(env, pixels) else { return status(ReaderStatus::InvalidArgument) };
        if x < 0 || y < 0 || w < 0 || h < 0 || stride < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        let mut done = 0u32;
        let st = reader_render(doc as *const ReaderDocument, page as u32, scale, x as u32, y as u32, w as u32, h as u32, p, stride as usize, n, c as *const ReaderCancel, flags as u32, &mut done);
        status(st) | rendered_bits(done)
    })
}

extern "system" fn page_theme_paper(_: *mut JNIEnv, _: jclass, theme: jlong) -> jint {
    reader_page_theme_paper(theme as u64) as jint
}

extern "system" fn page_theme_ink(_: *mut JNIEnv, _: jclass, theme: jlong) -> jint {
    reader_page_theme_ink(theme as u64) as jint
}

extern "system" fn page_theme_is_dark(_: *mut JNIEnv, _: jclass, theme: jlong) -> jboolean {
    u8::from(reader_page_theme_is_dark(theme as u64) != 0)
}

extern "system" fn page_theme_contrast(_: *mut JNIEnv, _: jclass, paper: jint, ink: jint) -> jfloat {
    reader_page_theme_contrast(paper as u32, ink as u32)
}

extern "system" fn page_theme_improve_ink(_: *mut JNIEnv, _: jclass, paper: jint, ink: jint) -> jint {
    reader_page_theme_improve_ink(paper as u32, ink as u32) as jint
}

/// A render's READER_RENDERED_* flags as the bits above its status.
fn rendered_bits(done: u32) -> jint {
    (if done & READER_RENDERED_TRUNCATED != 0 { 0x10000 } else { 0 }) | if done & READER_RENDERED_SOLID != 0 { 0x20000 } else { 0 }
}

#[cfg(target_os = "android")]
mod bitmap {
    use jni_sys::{JNIEnv, jobject};
    use std::ffi::{c_int, c_void};

    #[repr(C)]
    #[derive(Default)]
    pub struct Info {
        pub width: u32,
        pub height: u32,
        pub stride: u32,
        pub format: i32,
        pub flags: u32,
    }

    /// ANDROID_BITMAP_FORMAT_RGBA_8888: `Bitmap.Config.ARGB_8888`, R, G, B, A in memory.
    pub const RGBA_8888: i32 = 1;

    #[link(name = "jnigraphics")]
    unsafe extern "C" {
        pub fn AndroidBitmap_getInfo(env: *mut JNIEnv, bitmap: jobject, info: *mut Info) -> c_int;
        pub fn AndroidBitmap_lockPixels(env: *mut JNIEnv, bitmap: jobject, pixels: *mut *mut c_void) -> c_int;
        pub fn AndroidBitmap_unlockPixels(env: *mut JNIEnv, bitmap: jobject) -> c_int;
    }
}

#[cfg(target_os = "android")]
#[allow(clippy::too_many_arguments)]
extern "system" fn render_bitmap(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, scale: jfloat, x: jint, y: jint, w: jint, h: jint, bmp: jobject, c: jlong, flags: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        if bmp.is_null() || x < 0 || y < 0 || w < 0 || h < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        let mut info = bitmap::Info::default();
        if bitmap::AndroidBitmap_getInfo(env, bmp, &mut info) != 0 || info.format != bitmap::RGBA_8888 || (w as u32) > info.width || (h as u32) > info.height {
            return status(ReaderStatus::InvalidArgument);
        }
        // Computed before the lock: no return between lockPixels and unlockPixels may skip the
        // unlock.
        let Some(cap) = (info.stride as usize).checked_mul(info.height as usize) else { return status(ReaderStatus::InvalidArgument) };
        let mut p: *mut c_void = ptr::null_mut();
        if bitmap::AndroidBitmap_lockPixels(env, bmp, &mut p) != 0 || p.is_null() {
            return status(ReaderStatus::InvalidArgument);
        }
        let mut done = 0u32;
        let st = reader_render(doc as *const ReaderDocument, page as u32, scale, x as u32, y as u32, w as u32, h as u32, p.cast(), info.stride as usize, cap, c as *const ReaderCancel, flags as u32, &mut done);
        bitmap::AndroidBitmap_unlockPixels(env, bmp);
        status(st) | rendered_bits(done)
    })
}

#[cfg(target_os = "android")]
#[allow(clippy::too_many_arguments)]
extern "system" fn render_bitmap_themed(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, scale: jfloat, x: jint, y: jint, w: jint, h: jint, bmp: jobject, c: jlong, flags: jint, theme: jlong) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        if bmp.is_null() || x < 0 || y < 0 || w < 0 || h < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        let mut info = bitmap::Info::default();
        if bitmap::AndroidBitmap_getInfo(env, bmp, &mut info) != 0 || info.format != bitmap::RGBA_8888 || (w as u32) > info.width || (h as u32) > info.height {
            return status(ReaderStatus::InvalidArgument);
        }
        // Computed before the lock: no return between lockPixels and unlockPixels may skip the
        // unlock.
        let Some(cap) = (info.stride as usize).checked_mul(info.height as usize) else { return status(ReaderStatus::InvalidArgument) };
        let mut p: *mut c_void = ptr::null_mut();
        if bitmap::AndroidBitmap_lockPixels(env, bmp, &mut p) != 0 || p.is_null() {
            return status(ReaderStatus::InvalidArgument);
        }
        let mut done = 0u32;
        let st = reader_render_themed(doc as *const ReaderDocument, page as u32, scale, x as u32, y as u32, w as u32, h as u32, p.cast(), info.stride as usize, cap, c as *const ReaderCancel, flags as u32, theme as u64, &mut done);
        bitmap::AndroidBitmap_unlockPixels(env, bmp);
        status(st) | rendered_bits(done)
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn thumbnail(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, max_w: jint, max_h: jint, pixels: jobject, stride: jint, c: jlong, size: jintArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, n)) = direct(env, pixels) else { return status(ReaderStatus::InvalidArgument) };
        if max_w < 0 || max_h < 0 || stride < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        let (mut w, mut h) = (0u32, 0u32);
        let st = reader_thumbnail(doc as *const ReaderDocument, page as u32, max_w as u32, max_h as u32, p, stride as usize, n, c as *const ReaderCancel, &mut w, &mut h);
        if st == ReaderStatus::Ok && !size.is_null() {
            if len(env, size) < 2 {
                return status(ReaderStatus::InvalidArgument);
            }
            let v: [jint; 2] = [w as jint, h as jint];
            (**env).SetIntArrayRegion.unwrap()(env, size, 0, 2, v.as_ptr());
        }
        status(st)
    })
}

extern "system" fn text_open(_: *mut JNIEnv, _: jclass, doc: jlong, page: jint) -> jlong {
    guard(0, || unsafe {
        let mut t = ptr::null_mut();
        let s = reader_text_open(doc as *const ReaderDocument, page as u32, &mut t);
        handle(s, t)
    })
}

/// A native giving a view of one of a result's arrays.
macro_rules! views {
    ($($name:ident($ty:ty) => $c:ident;)*) => {$(
        extern "system" fn $name(env: *mut JNIEnv, _: jclass, r: jlong) -> jobject {
            guard(ptr::null_mut(), || unsafe {
                let mut n = 0usize;
                let p = $c(r as *const $ty, &mut n);
                view(env, p, n)
            })
        }
    )*};
}

views! {
    fields_items(ReaderFields) => reader_fields_items;
    fields_options(ReaderFields) => reader_fields_options;
    fields_strings(ReaderFields) => reader_fields_strings;
    annots_items(ReaderAnnots) => reader_annots_items;
    annots_strings(ReaderAnnots) => reader_annots_strings;
    text_chars(ReaderText) => reader_text_chars;
    text_words(ReaderText) => reader_text_words;
    text_utf8(ReaderText) => reader_text_utf8;
    search_hits(ReaderSearch) => reader_search_hits;
    search_rects(ReaderSearch) => reader_search_rects;
    outline_items(ReaderOutline) => reader_outline_items;
    outline_strings(ReaderOutline) => reader_outline_strings;
    links_items(ReaderLinks) => reader_links_items;
    links_strings(ReaderLinks) => reader_links_strings;
    media_items(ReaderMediaList) => reader_media_items;
    media_strings(ReaderMediaList) => reader_media_strings;
    media_stream_mime(ReaderMediaStream) => reader_media_stream_mime;
    media_stream_ext(ReaderMediaStream) => reader_media_stream_ext;
}

extern "system" fn text_range(env: *mut JNIEnv, _: jclass, t: jlong, start: jint, end: jint) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let t = t as *const ReaderText;
        let (a, b) = (start.max(0) as usize, end.max(0) as usize);
        let n = reader_text_range(t, a, b, ptr::null_mut(), 0);
        let mut buf = vec![0u8; n];
        reader_text_range(t, a, b, buf.as_mut_ptr(), n);
        new_string(env, &String::from_utf8_lossy(&buf))
    })
}

extern "system" fn text_free(_: *mut JNIEnv, _: jclass, t: jlong) {
    unsafe { reader_text_free(t as *mut ReaderText) }
}

#[allow(clippy::too_many_arguments)]
extern "system" fn search(env: *mut JNIEnv, _: jclass, doc: jlong, query: jstring, flags: jint, first: jint, count: jint, max_hits: jint, c: jlong) -> jlong {
    guard(0, || unsafe {
        let Some(q) = string(env, query) else { return handle(ReaderStatus::InvalidArgument, ptr::null_mut::<u8>()) };
        let mut r = ptr::null_mut();
        let s = reader_search(doc as *const ReaderDocument, c_string(&q).as_ptr(), flags as u32, first.max(0) as u32, count.max(0) as u32, max_hits.max(0) as u32, c as *const ReaderCancel, &mut r);
        handle(s, r)
    })
}

extern "system" fn search_free(_: *mut JNIEnv, _: jclass, r: jlong) {
    unsafe { reader_search_free(r as *mut ReaderSearch) }
}

extern "system" fn outline_open(_: *mut JNIEnv, _: jclass, doc: jlong) -> jlong {
    guard(0, || unsafe {
        let mut o = ptr::null_mut();
        let s = reader_outline_open(doc as *const ReaderDocument, &mut o);
        handle(s, o)
    })
}

extern "system" fn outline_free(_: *mut JNIEnv, _: jclass, o: jlong) {
    unsafe { reader_outline_free(o as *mut ReaderOutline) }
}

extern "system" fn links_open(_: *mut JNIEnv, _: jclass, doc: jlong, page: jint) -> jlong {
    guard(0, || unsafe {
        let mut l = ptr::null_mut();
        let s = reader_links_open(doc as *const ReaderDocument, page as u32, &mut l);
        handle(s, l)
    })
}

extern "system" fn links_free(_: *mut JNIEnv, _: jclass, l: jlong) {
    unsafe { reader_links_free(l as *mut ReaderLinks) }
}

extern "system" fn widget_actions_open(_: *mut JNIEnv, _: jclass, doc: jlong, page: jint, widget: jint) -> jlong {
    guard(0, || unsafe {
        let mut l = ptr::null_mut();
        let s = reader_widget_actions_open(doc as *const ReaderDocument, page.max(0) as u32, widget.max(0) as u32, &mut l);
        handle(s, l)
    })
}

extern "system" fn set_memory_budget(_: *mut JNIEnv, _: jclass, bytes: jlong) {
    reader_set_memory_budget(bytes.max(0) as usize)
}

extern "system" fn trim(_: *mut JNIEnv, _: jclass, level: jint) {
    reader_trim(level.max(0) as u32)
}

extern "system" fn selection_new(_: *mut JNIEnv, _: jclass, doc: jlong) -> jlong {
    guard(0, || unsafe {
        let mut sel = ptr::null_mut();
        let s = reader_selection_new(doc as *const ReaderDocument, &mut sel);
        handle(s, sel)
    })
}

extern "system" fn selection_free(_: *mut JNIEnv, _: jclass, sel: jlong) {
    unsafe { reader_selection_free(sel as *mut ReaderSelection) }
}

extern "system" fn selection_start(_: *mut JNIEnv, _: jclass, sel: jlong, page: jint, x: jfloat, y: jfloat, granularity: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_selection_start(sel as *mut ReaderSelection, page as u32, x, y, granularity as u32)) })
}

extern "system" fn selection_extend(_: *mut JNIEnv, _: jclass, sel: jlong, page: jint, x: jfloat, y: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_selection_extend(sel as *mut ReaderSelection, page as u32, x, y)) })
}

extern "system" fn selection_move(_: *mut JNIEnv, _: jclass, sel: jlong, end: jint, page: jint, x: jfloat, y: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_selection_move(sel as *mut ReaderSelection, end as u32, page as u32, x, y)) })
}

extern "system" fn selection_all(_: *mut JNIEnv, _: jclass, sel: jlong) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_selection_all(sel as *mut ReaderSelection)) })
}

extern "system" fn selection_clear(_: *mut JNIEnv, _: jclass, sel: jlong) {
    unsafe { reader_selection_clear(sel as *mut ReaderSelection) }
}

extern "system" fn selection_range(env: *mut JNIEnv, _: jclass, sel: jlong, range: jintArray) -> jint {
    guard(0, || unsafe {
        let mut r = ReaderSelectionRange::default();
        let some = reader_selection_range(sel as *const ReaderSelection, &mut r);
        if !range.is_null() {
            if len(env, range) < 6 {
                status(ReaderStatus::InvalidArgument);
                return 0;
            }
            let v: [jint; 6] = [r.start_page, r.start_index, r.end_page, r.end_index, r.start_rtl, r.end_rtl].map(|x| x.min(i32::MAX as u32) as jint);
            (**env).SetIntArrayRegion.unwrap()(env, range, 0, 6, v.as_ptr());
        }
        some as jint
    })
}

extern "system" fn selection_rects(_: *mut JNIEnv, _: jclass, sel: jlong, first: jint, count: jint) -> jlong {
    guard(0, || unsafe {
        let mut r = ptr::null_mut();
        let s = reader_selection_rects(sel as *const ReaderSelection, first.max(0) as u32, count.max(0) as u32, &mut r);
        handle(s, r)
    })
}

extern "system" fn selection_text(env: *mut JNIEnv, _: jclass, sel: jlong) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let mut t = ptr::null_mut();
        let s = reader_selection_text(sel as *const ReaderSelection, &mut t);
        if handle(s, t) == 0 {
            return ptr::null_mut();
        }
        let mut n = 0;
        let p = reader_string_utf8(t, &mut n);
        let out = new_string(env, &String::from_utf8_lossy(std::slice::from_raw_parts(p, n)));
        reader_string_free(t);
        out
    })
}

extern "system" fn flow(env: *mut JNIEnv, _: jclass, doc: jlong, first: jint, count: jint, cancel: jlong) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let mut t = ptr::null_mut();
        let s = reader_flow(doc as *const ReaderDocument, first.max(0) as u32, count.max(0) as u32, cancel as *const ReaderCancel, &mut t);
        if handle(s, t) == 0 {
            return ptr::null_mut();
        }
        let mut n = 0;
        let p = reader_string_utf8(t, &mut n);
        let out = new_string(env, &String::from_utf8_lossy(std::slice::from_raw_parts(p, n)));
        reader_string_free(t);
        out
    })
}

/// reader_flow_copy: `from` and `to` each [firstPage, pageCount, block, piece, offset] (ReaderFlowPlace;
/// -1 for u32::MAX, the end); [text, html], or null on failure.
extern "system" fn justify(env: *mut JNIEnv, _: jclass, aspects: jfloatArray, width: jfloat, height: jfloat, gap: jfloat) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let rows: Vec<jint> = reader_export::justify(&floats(env, aspects), width, height, gap).into_iter().flat_map(|(r, fills)| [r.start as jint, r.end as jint, jint::from(fills)]).collect();
        let a = (**env).NewIntArray.unwrap()(env, rows.len() as jint);
        if !a.is_null() {
            (**env).SetIntArrayRegion.unwrap()(env, a, 0, rows.len() as jint, rows.as_ptr());
        }
        a
    })
}

extern "system" fn flow_copy(env: *mut JNIEnv, _: jclass, doc: jlong, from: jintArray, to: jintArray, cancel: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let place = |a: jintArray| {
            let v = ints(env, a);
            let g = |k: usize| v.get(k).map_or(0, |&x| x as u32);
            ReaderFlowPlace { first_page: g(0), page_count: g(1), block: g(2), piece: g(3), offset: g(4) }
        };
        let (mut t, mut h) = (ptr::null_mut(), ptr::null_mut());
        let s = reader_flow_copy(doc as *const ReaderDocument, place(from), place(to), cancel as *const ReaderCancel, &mut t, &mut h);
        if handle(s, t) == 0 {
            reader_string_free(h);
            return ptr::null_mut();
        }
        let class = (**env).FindClass.unwrap()(env, c"java/lang/String".as_ptr());
        let a = (**env).NewObjectArray.unwrap()(env, 2, class, ptr::null_mut());
        for (k, r) in [t, h].into_iter().enumerate() {
            let mut n = 0;
            let p = reader_string_utf8(r, &mut n);
            if !a.is_null() {
                let s = new_string(env, &String::from_utf8_lossy(std::slice::from_raw_parts(p, n)));
                (**env).SetObjectArrayElement.unwrap()(env, a, k as jint, s);
                (**env).DeleteLocalRef.unwrap()(env, s);
            }
            reader_string_free(r);
        }
        a
    })
}

extern "system" fn figures(env: *mut JNIEnv, _: jclass, doc: jlong, cancel: jlong) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let mut t = ptr::null_mut();
        let s = reader_figures(doc as *const ReaderDocument, cancel as *const ReaderCancel, &mut t);
        if handle(s, t) == 0 {
            return ptr::null_mut();
        }
        let mut n = 0;
        let p = reader_string_utf8(t, &mut n);
        let out = new_string(env, &String::from_utf8_lossy(std::slice::from_raw_parts(p, n)));
        reader_string_free(t);
        out
    })
}

/// The figure's image file, or null: lastStatus OK when the figure isn't one image. format[0]: its
/// READER_IMAGE_* (0 with no image).
extern "system" fn figure_image(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat, cancel: jlong, format: jintArray) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        if format.is_null() || len(env, format) < 1 {
            status(ReaderStatus::InvalidArgument);
            return ptr::null_mut();
        }
        let (mut b, mut f) = (ptr::null_mut(), 0u32);
        let s = reader_figure_image(doc as *const ReaderDocument, page.max(0) as u32, ReaderRect { x0, y0, x1, y1 }, cancel as *const ReaderCancel, &mut b, &mut f);
        status(s);
        let kind = [f as jint];
        (**env).SetIntArrayRegion.unwrap()(env, format, 0, 1, kind.as_ptr());
        if s != ReaderStatus::Ok || b.is_null() {
            return ptr::null_mut();
        }
        let mut n = 0;
        let p = reader_bytes_data(b, &mut n);
        let a = (**env).NewByteArray.unwrap()(env, n as jint);
        if !a.is_null() {
            (**env).SetByteArrayRegion.unwrap()(env, a, 0, n as jint, p.cast());
        }
        reader_bytes_free(b);
        a
    })
}

extern "system" fn export(env: *mut JNIEnv, _: jclass, doc: jlong, format: jint, fd: jint, cancel: jlong, report: jlongArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let mut r = ReaderExportReport::default();
        let st = reader_export(doc as *const ReaderDocument, format as u32, fd, cancel as *const ReaderCancel, &mut r);
        let n = |v: u32| v as jlong;
        set_longs(env, report, &[n(r.pages), n(r.tables), n(r.headings), n(r.paragraphs), n(r.lists), n(r.figures), n(r.footnotes), n(r.images), r.chars as jlong]);
        status(st)
    })
}

/// Shared tab audio indicator state (READER_TAB_AUDIO_*) from playing and muted flags.
extern "system" fn tab_audio_state(_: *mut JNIEnv, _: jclass, playing: jboolean, muted: jboolean) -> jint {
    reader_tab_audio_state(playing != 0, muted != 0) as jint
}

/// Whether the document contains any playable audio or video (computed once at open; O(1)).
extern "system" fn document_has_media(_: *mut JNIEnv, _: jclass, doc: jlong) -> jboolean {
    guard(0, || u8::from(unsafe { reader_document_has_media(doc as *const ReaderDocument) }))
}

/// A page's media flags (a bit per READER_MEDIA_* kind; 0: none), or 0 on failure.
extern "system" fn page_media_flags(_: *mut JNIEnv, _: jclass, doc: jlong, page: jint) -> jint {
    guard(0, || unsafe {
        let mut flags = 0u32;
        let s = reader_page_media_flags(doc as *const ReaderDocument, page.max(0) as u32, &mut flags);
        status(s);
        if s == ReaderStatus::Ok { flags as jint } else { 0 }
    })
}

extern "system" fn page_media(_: *mut JNIEnv, _: jclass, doc: jlong, page: jint) -> jlong {
    guard(0, || unsafe {
        let mut l = ptr::null_mut();
        let s = reader_page_media(doc as *const ReaderDocument, page.max(0) as u32, &mut l);
        handle(s, l)
    })
}

extern "system" fn media_list_free(_: *mut JNIEnv, _: jclass, list: jlong) {
    unsafe { reader_media_list_free(list as *mut ReaderMediaList) }
}

/// out gets [byte length, READER_MEDIA_STREAM_* flags].
extern "system" fn media_stream_open(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, index: jint, cancel: jlong, out: jlongArray) -> jlong {
    guard(0, || unsafe {
        let (mut stream, mut byte_len, mut flags) = (ptr::null_mut(), 0u64, 0u32);
        let s = reader_media_stream_open(
            doc as *const ReaderDocument,
            page.max(0) as u32,
            index.max(0) as u32,
            cancel as *const ReaderCancel,
            &mut stream,
            &mut byte_len,
            &mut flags,
        );
        if s == ReaderStatus::Ok {
            set_longs(env, out, &[byte_len as jlong, flags as jlong]);
        }
        handle(s, stream)
    })
}

/// Reads straight into the caller's array in bounded chunks: a 200 MB clip never enters the JVM
/// heap. The bytes read, or -1 on failure (lastStatus).
extern "system" fn media_stream_read_at(env: *mut JNIEnv, _: jclass, stream: jlong, offset: jlong, buf: jbyteArray, buf_offset: jint, count: jint) -> jint {
    guard(-1, || unsafe {
        if buf.is_null() || offset < 0 || buf_offset < 0 || count < 0 {
            status(ReaderStatus::InvalidArgument);
            return -1;
        }
        let capacity = len(env, buf);
        let start = buf_offset as usize;
        let want = count as usize;
        if start.checked_add(want).is_none_or(|end| end > capacity) {
            status(ReaderStatus::InvalidArgument);
            return -1;
        }
        if want == 0 {
            status(ReaderStatus::Ok);
            return 0;
        }
        const CHUNK: usize = 16 << 10;
        let mut chunk = [0u8; CHUNK];
        let mut done = 0usize;
        while done < want {
            let take = (want - done).min(CHUNK);
            let mut read = 0usize;
            let s = reader_media_stream_read_at(stream as *const ReaderMediaStream, (offset as u64).saturating_add(done as u64), chunk.as_mut_ptr(), take, &mut read);
            if s != ReaderStatus::Ok {
                status(s);
                return -1;
            }
            if read == 0 {
                break;
            }
            (**env).SetByteArrayRegion.unwrap()(env, buf, (start + done) as jint, read as jint, chunk.as_ptr().cast());
            done += read;
            if read < take {
                break;
            }
        }
        status(ReaderStatus::Ok);
        done as jint
    })
}

extern "system" fn media_stream_free(_: *mut JNIEnv, _: jclass, stream: jlong) {
    unsafe { reader_media_stream_free(stream as *mut ReaderMediaStream) }
}

/// out gets [bytes written].
extern "system" fn media_write_fd(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, index: jint, fd: jint, cancel: jlong, out: jlongArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let mut written = 0u64;
        let s = reader_media_write_fd(doc as *const ReaderDocument, page.max(0) as u32, index.max(0) as u32, fd, cancel as *const ReaderCancel, &mut written);
        if s == ReaderStatus::Ok {
            set_longs(env, out, &[written as jlong]);
        }
        status(s)
    })
}

extern "system" fn media_record_size(_: *mut JNIEnv, _: jclass) -> jint {
    reader_media_record_size() as jint
}

/// An optional Java string as a C string for the calls (null: none).
unsafe fn opt_c(env: *mut JNIEnv, s: jstring) -> Option<CString> {
    unsafe { string(env, s) }.map(|s| c_string(&s))
}

fn opt_ptr(c: &Option<CString>) -> *const c_char {
    c.as_ref().map_or(ptr::null(), |c| c.as_ptr())
}

/// A style from `[r, g, b, opacity, width]` (missing values: black, opaque, 1).
unsafe fn style(env: *mut JNIEnv, a: jfloatArray) -> ReaderMarkupStyle {
    let mut v = [0.0f32, 0.0, 0.0, 1.0, 1.0];
    if !a.is_null() {
        // SAFETY: `env` is this thread's, `a` a live reference.
        unsafe {
            let n = ((**env).GetArrayLength.unwrap()(env, a).max(0) as usize).min(5);
            (**env).GetFloatArrayRegion.unwrap()(env, a, 0, n as jint, v.as_mut_ptr());
        }
    }
    ReaderMarkupStyle { color: [v[0], v[1], v[2]], opacity: v[3], width: v[4] }
}

unsafe fn floats(env: *mut JNIEnv, a: jfloatArray) -> Vec<f32> {
    if a.is_null() {
        return Vec::new();
    }
    // SAFETY: as `style`.
    unsafe {
        let n = (**env).GetArrayLength.unwrap()(env, a).max(0) as usize;
        let mut v = vec![0.0f32; n];
        (**env).GetFloatArrayRegion.unwrap()(env, a, 0, n as jint, v.as_mut_ptr());
        v
    }
}

unsafe fn ints(env: *mut JNIEnv, a: jintArray) -> Vec<jint> {
    if a.is_null() {
        return Vec::new();
    }
    // SAFETY: as `style`.
    unsafe {
        let n = (**env).GetArrayLength.unwrap()(env, a).max(0) as usize;
        let mut v = vec![0 as jint; n];
        (**env).GetIntArrayRegion.unwrap()(env, a, 0, n as jint, v.as_mut_ptr());
        v
    }
}

unsafe fn longs(env: *mut JNIEnv, a: jlongArray) -> Vec<jlong> {
    if a.is_null() {
        return Vec::new();
    }
    // SAFETY: as `style`.
    unsafe {
        let n = (**env).GetArrayLength.unwrap()(env, a).max(0) as usize;
        let mut v = vec![0 as jlong; n];
        (**env).GetLongArrayRegion.unwrap()(env, a, 0, n as jint, v.as_mut_ptr());
        v
    }
}

unsafe fn set_longs(env: *mut JNIEnv, a: jlongArray, v: &[jlong]) {
    if !a.is_null() {
        // SAFETY: as `style`; at most the array's length.
        unsafe {
            let n = ((**env).GetArrayLength.unwrap()(env, a).max(0) as usize).min(v.len());
            (**env).SetLongArrayRegion.unwrap()(env, a, 0, n as jint, v.as_ptr());
        }
    }
}

fn ed(e: jlong) -> *mut ReaderEdit {
    e as *mut ReaderEdit
}

extern "system" fn edit_begin(env: *mut JNIEnv, _: jclass, doc: jlong, pass: jbyteArray, dir: jstring, key: jstring) -> jlong {
    guard(0, || unsafe {
        let pass = password(env, pass);
        let (pp, pn) = pw(&pass);
        let (dir, key) = (opt_c(env, dir), opt_c(env, key));
        let mut e = ptr::null_mut();
        let s = reader_edit_begin(doc as *const ReaderDocument, pp, pn, opt_ptr(&dir), opt_ptr(&key), &mut e);
        handle(s, e)
    })
}

extern "system" fn edit_end(_: *mut JNIEnv, _: jclass, e: jlong) {
    unsafe { reader_edit_end(ed(e)) }
}

extern "system" fn edit_recoverable(_: *mut JNIEnv, _: jclass, e: jlong) -> jint {
    unsafe { reader_edit_recoverable(ed(e)) as jint }
}

extern "system" fn edit_fit(_: *mut JNIEnv, _: jclass, e: jlong) -> jint {
    unsafe { reader_edit_fit(ed(e)) as jint }
}

extern "system" fn edit_rekey(env: *mut JNIEnv, _: jclass, e: jlong, key: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let key = opt_c(env, key);
        status(reader_edit_rekey(ed(e), opt_ptr(&key)))
    })
}

extern "system" fn edit_begin_journal(env: *mut JNIEnv, _: jclass, dir: jstring, key: jstring, pass: jbyteArray) -> jlong {
    guard(0, || unsafe {
        let pass = password(env, pass);
        let (pp, pn) = pw(&pass);
        let (dir, key) = (opt_c(env, dir), opt_c(env, key));
        let mut e = ptr::null_mut();
        let s = reader_edit_begin_journal(opt_ptr(&dir), opt_ptr(&key), pp, pn, &mut e);
        handle(s, e)
    })
}

extern "system" fn journals(env: *mut JNIEnv, _: jclass, dir: jstring) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let dir = opt_c(env, dir);
        let mut t = ptr::null_mut();
        if handle(reader_journals(opt_ptr(&dir), &mut t), t) == 0 {
            return ptr::null_mut();
        }
        let mut n = 0;
        let p = reader_string_utf8(t, &mut n);
        let out = new_string(env, &String::from_utf8_lossy(std::slice::from_raw_parts(p, n)));
        reader_string_free(t);
        out
    })
}

/// A change's status (its state is read with editState).
macro_rules! change {
    ($($name:ident => $c:ident;)*) => {$(
        extern "system" fn $name(_: *mut JNIEnv, _: jclass, e: jlong) -> jint {
            guard(ReaderStatus::Internal as jint, || unsafe { status($c(ed(e), ptr::null_mut())) })
        }
    )*};
}

change! {
    edit_recover => reader_edit_recover;
    edit_discard => reader_edit_discard;
    edit_undo => reader_edit_undo;
    edit_redo => reader_edit_redo;
}

extern "system" fn edit_state(env: *mut JNIEnv, _: jclass, e: jlong, out: jlongArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let mut s = ReaderEditState::default();
        let st = reader_edit_state(ed(e), &mut s);
        set_longs(env, out, &[s.revision as jlong, s.page_count as jlong, s.pages_moved as jlong, s.can_undo as jlong, s.can_redo as jlong, s.unsaved as jlong, s.journaled as jlong]);
        status(st)
    })
}

extern "system" fn edit_document(_: *mut JNIEnv, _: jclass, e: jlong) -> jlong {
    guard(0, || unsafe {
        let mut d = ptr::null_mut();
        let s = reader_edit_document(ed(e), &mut d);
        handle(s, d)
    })
}

/// What the last change redrew, copied into a Java array the caller owns (ReaderDirty records).
extern "system" fn edit_dirty(env: *mut JNIEnv, _: jclass, e: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let n = reader_edit_dirty(ed(e), ptr::null_mut(), 0);
        let mut v = vec![ReaderDirty::default(); n];
        let n = reader_edit_dirty(ed(e), v.as_mut_ptr(), v.len()).min(v.len());
        let bytes = std::slice::from_raw_parts(v.as_ptr().cast::<i8>(), n * size_of::<ReaderDirty>());
        let a = (**env).NewByteArray.unwrap()(env, bytes.len() as jint);
        if !a.is_null() {
            (**env).SetByteArrayRegion.unwrap()(env, a, 0, bytes.len() as jint, bytes.as_ptr());
        }
        a
    })
}

/// Records copied into a Java byte array the caller owns.
unsafe fn records<T: Copy>(env: *mut JNIEnv, v: &[T]) -> jobject {
    // SAFETY: plain #[repr(C)] records, read as their bytes.
    unsafe {
        let bytes = std::slice::from_raw_parts(v.as_ptr().cast::<i8>(), std::mem::size_of_val(v));
        let a = (**env).NewByteArray.unwrap()(env, bytes.len() as jint);
        if !a.is_null() {
            (**env).SetByteArrayRegion.unwrap()(env, a, 0, bytes.len() as jint, bytes.as_ptr());
        }
        a
    }
}

/// Page `page`'s annotations with no edit session (ReaderPageAnnot records).
extern "system" fn document_annots(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let d = doc as *const ReaderDocument;
        let mut v = vec![ReaderPageAnnot::default(); reader_document_annots(d, page as u32, ptr::null_mut(), 0)];
        let n = reader_document_annots(d, page as u32, v.as_mut_ptr(), v.len()).min(v.len());
        records(env, &v[..n])
    })
}

/// A READER_ANNOT_ field of an annotation, or null when it has none.
extern "system" fn document_annot_text(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, index: jint, field: jint) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let d = doc as *const ReaderDocument;
        let n = reader_document_annot_text(d, page as u32, index as u32, field as u32, ptr::null_mut(), 0);
        if n == 0 {
            return ptr::null_mut();
        }
        let mut b = vec![0u8; n];
        let n = reader_document_annot_text(d, page as u32, index as u32, field as u32, b.as_mut_ptr(), b.len()).min(b.len());
        new_string(env, &String::from_utf8_lossy(&b[..n]))
    })
}

/// Page `page`'s note markers (ReaderNoteMarker records), as reader_document_note_markers.
#[allow(clippy::too_many_arguments)]
extern "system" fn document_note_markers(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, zoom: jfloat, room: jfloat, note_side: jfloat, side: jfloat, badge: jfloat) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let d = doc as *const ReaderDocument;
        let m = |out: *mut ReaderNoteMarker, cap: usize| reader_document_note_markers(d, page as u32, zoom, room, note_side, side, badge, out, cap);
        let mut v = vec![ReaderNoteMarker::default(); m(ptr::null_mut(), 0)];
        let n = m(v.as_mut_ptr(), v.len()).min(v.len());
        records(env, &v[..n])
    })
}

/// The session's id for the annotation at place `index` of page `page`'s `/Annots`; -1: none.
extern "system" fn edit_annot_id(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, index: jint) -> jlong {
    guard(-1, || unsafe {
        let mut id = 0u64;
        if reader_edit_annot_id(ed(e), page as u32, index as u32, &mut id) == ReaderStatus::Ok { id as jlong } else { -1 }
    })
}

/// The annotation the last change added, into `out` (page, place in `/Annots`, id); false: none.
extern "system" fn edit_last_added(env: *mut JNIEnv, _: jclass, e: jlong, out: jlongArray) -> jboolean {
    guard(0, || unsafe {
        let (mut p, mut i, mut id) = (0u32, 0u32, 0u64);
        if !reader_edit_last_added(ed(e), &mut p, &mut i, &mut id) {
            return 0;
        }
        set_longs(env, out, &[p as jlong, i as jlong, id as jlong]);
        1
    })
}

extern "system" fn repairs(env: *mut JNIEnv, _: jclass, doc: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let d = doc as *const ReaderDocument;
        let mut v = vec![ReaderRepair::default(); reader_document_repairs(d, ptr::null_mut(), 0)];
        let n = reader_document_repairs(d, v.as_mut_ptr(), v.len()).min(v.len());
        let pairs: Vec<i32> = v[..n].iter().flat_map(|r| [r.kind as i32, r.count.min(i32::MAX as u32) as i32]).collect();
        let a = (**env).NewIntArray.unwrap()(env, pairs.len() as jint);
        if !a.is_null() {
            (**env).SetIntArrayRegion.unwrap()(env, a, 0, pairs.len() as jint, pairs.as_ptr());
        }
        a
    })
}

extern "system" fn edit_page_map(env: *mut JNIEnv, _: jclass, e: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let n = reader_edit_page_map(ed(e), ptr::null_mut(), 0);
        let mut v = vec![0i32; n];
        let n = reader_edit_page_map(ed(e), v.as_mut_ptr(), v.len()).min(v.len());
        let a = (**env).NewIntArray.unwrap()(env, n as jint);
        if !a.is_null() {
            (**env).SetIntArrayRegion.unwrap()(env, a, 0, n as jint, v.as_ptr());
        }
        a
    })
}

extern "system" fn set_temp_dir(env: *mut JNIEnv, _: jclass, dir: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let d = opt_c(env, dir);
        status(reader_set_temp_dir(opt_ptr(&d)))
    })
}

extern "system" fn edit_mark_selection(env: *mut JNIEnv, _: jclass, e: jlong, sel: jlong, kind: jint, st: jfloatArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let s = style(env, st);
        status(reader_edit_mark_selection(ed(e), sel as *const ReaderSelection, kind as u32, &s, ptr::null_mut()))
    })
}

extern "system" fn edit_add_ink(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, points: jfloatArray, lengths: jintArray, st: jfloatArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let s = style(env, st);
        let pts: Vec<ReaderInkPoint> = floats(env, points).as_chunks::<3>().0.iter().map(|c| ReaderInkPoint { x: c[0], y: c[1], pressure: c[2] }).collect();
        let lens: Vec<u32> = ints(env, lengths).into_iter().map(|n| n.max(0) as u32).collect();
        // The lengths may add up to more points than were given: refused, not read past (the C
        // call trusts the count it's given).
        if lens.iter().map(|&n| n as usize).sum::<usize>() > pts.len() {
            return status(ReaderStatus::InvalidArgument);
        }
        status(reader_edit_add_ink(ed(e), page as u32, pts.as_ptr(), lens.as_ptr(), lens.len(), &s, ptr::null_mut()))
    })
}

extern "system" fn edit_add_note(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, x: jfloat, y: jfloat, text: jstring, st: jfloatArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (s, t) = (style(env, st), opt_c(env, text));
        status(reader_edit_add_note(ed(e), page as u32, x, y, opt_ptr(&t), &s, ptr::null_mut()))
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_add_shape(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, kind: jint, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat, st: jfloatArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let s = style(env, st);
        status(reader_edit_add_shape(ed(e), page as u32, kind as u32, x0, y0, x1, y1, &s, ptr::null_mut()))
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_add_text_box(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat, text: jstring, st: jfloatArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (s, t) = (style(env, st), opt_c(env, text));
        status(reader_edit_add_text_box(ed(e), page as u32, ReaderRect { x0, y0, x1, y1 }, opt_ptr(&t), &s, ptr::null_mut()))
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_set_text_box(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, id: jlong, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat, text: jstring, st: jfloatArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (s, t) = (style(env, st), opt_c(env, text));
        status(reader_edit_set_text_box(ed(e), page as u32, id as u64, ReaderRect { x0, y0, x1, y1 }, opt_ptr(&t), &s, ptr::null_mut()))
    })
}

/// The annotation's place in its page's /Annots, -1 when it has none.
extern "system" fn edit_annot_place(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, id: jlong) -> jint {
    guard(-1, || unsafe {
        let mut at = 0u32;
        if reader_edit_annot_place(e as *const ReaderEdit, page as u32, id as u64, &mut at) == ReaderStatus::Ok { at as jint } else { -1 }
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn text_box_layout(env: *mut JNIEnv, _: jclass, text: jstring, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat, size: jfloat) -> jlong {
    guard(0, || unsafe {
        let t = opt_c(env, text);
        let mut l = ptr::null_mut();
        let s = reader_text_box_layout(opt_ptr(&t), ReaderRect { x0, y0, x1, y1 }, size, &mut l);
        handle(s, l)
    })
}

/// The layout's ReaderTextBoxLine records.
extern "system" fn text_box_lines(env: *mut JNIEnv, _: jclass, l: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut n = 0;
        let p = reader_text_box_lines(l as *const ReaderTextBox, &mut n);
        if p.is_null() { ptr::null_mut() } else { records(env, std::slice::from_raw_parts(p, n)) }
    })
}

/// The layout's carets, as 32-bit floats.
extern "system" fn text_box_carets(env: *mut JNIEnv, _: jclass, l: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut n = 0;
        let p = reader_text_box_carets(l as *const ReaderTextBox, &mut n);
        if p.is_null() { ptr::null_mut() } else { records(env, std::slice::from_raw_parts(p, n)) }
    })
}

/// The layout's width and height into `extent`.
extern "system" fn text_box_extent(env: *mut JNIEnv, _: jclass, l: jlong, extent: jfloatArray) {
    guard((), || unsafe {
        let (mut w, mut h) = (0.0f32, 0.0f32);
        reader_text_box_extent(l as *const ReaderTextBox, &mut w, &mut h);
        if len(env, extent) >= 2 {
            (**env).SetFloatArrayRegion.unwrap()(env, extent, 0, 2, [w, h].as_ptr());
        }
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn text_box_draw(env: *mut JNIEnv, _: jclass, l: jlong, color: jfloatArray, scale: jfloat, x: jfloat, y: jfloat, w: jint, h: jint, pixels: jobject, stride: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, n)) = direct(env, pixels) else { return status(ReaderStatus::InvalidArgument) };
        let c = floats(env, color);
        if w < 0 || h < 0 || stride < 0 || c.len() < 3 {
            return status(ReaderStatus::InvalidArgument);
        }
        status(reader_text_box_draw(l as *const ReaderTextBox, c.as_ptr(), scale, x, y, w as u32, h as u32, p, stride as usize, n))
    })
}

extern "system" fn text_box_free(_: *mut JNIEnv, _: jclass, l: jlong) {
    unsafe { reader_text_box_free(l as *mut ReaderTextBox) }
}

#[allow(clippy::too_many_arguments)]
extern "system" fn render_hiding(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, scale: jfloat, x: jint, y: jint, w: jint, h: jint, pixels: jobject, stride: jint, c: jlong, flags: jint, hidden: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, n)) = direct(env, pixels) else { return status(ReaderStatus::InvalidArgument) };
        if x < 0 || y < 0 || w < 0 || h < 0 || stride < 0 || hidden < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        let mut done = 0u32;
        let st = reader_render_hiding(doc as *const ReaderDocument, page as u32, scale, x as u32, y as u32, w as u32, h as u32, p, stride as usize, n, c as *const ReaderCancel, flags as u32, hidden as u32, &mut done);
        status(st) | rendered_bits(done)
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn render_hiding_themed(env: *mut JNIEnv, _: jclass, doc: jlong, page: jint, scale: jfloat, x: jint, y: jint, w: jint, h: jint, pixels: jobject, stride: jint, c: jlong, flags: jint, theme: jlong, hidden: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, n)) = direct(env, pixels) else { return status(ReaderStatus::InvalidArgument) };
        if x < 0 || y < 0 || w < 0 || h < 0 || stride < 0 || hidden < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        let mut done = 0u32;
        let st = reader_render_hiding_themed(doc as *const ReaderDocument, page as u32, scale, x as u32, y as u32, w as u32, h as u32, p, stride as usize, n, c as *const ReaderCancel, flags as u32, theme as u64, hidden as u32, &mut done);
        status(st) | rendered_bits(done)
    })
}

extern "system" fn edit_annots(_: *mut JNIEnv, _: jclass, e: jlong, page: jint) -> jlong {
    guard(0, || unsafe {
        let mut a = ptr::null_mut();
        let s = reader_edit_annots(ed(e), page as u32, &mut a);
        handle(s, a)
    })
}

extern "system" fn annots_free(_: *mut JNIEnv, _: jclass, a: jlong) {
    unsafe { reader_annots_free(a as *mut ReaderAnnots) }
}

extern "system" fn edit_hit(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, x: jfloat, y: jfloat) -> jlong {
    guard(0, || unsafe {
        let mut id = 0u64;
        status(reader_edit_hit(ed(e), page as u32, x, y, &mut id));
        id as jlong
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_move_annot(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, id: jlong, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_edit_move_annot(ed(e), page as u32, id as u64, ReaderRect { x0, y0, x1, y1 }, ptr::null_mut())) })
}

extern "system" fn edit_restyle_annot(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, id: jlong, st: jfloatArray, text: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (s, t) = (style(env, st), opt_c(env, text));
        status(reader_edit_restyle_annot(ed(e), page as u32, id as u64, &s, opt_ptr(&t), ptr::null_mut()))
    })
}

extern "system" fn edit_delete_annots(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, ids: jlongArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let v: Vec<u64> = longs(env, ids).into_iter().map(|x| x as u64).collect();
        status(reader_edit_delete_annots(ed(e), page as u32, v.as_ptr(), v.len(), ptr::null_mut()))
    })
}

extern "system" fn edit_save(env: *mut JNIEnv, _: jclass, e: jlong, fd: jint, report: jlongArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let mut r = ReaderSaveReport::default();
        let st = reader_edit_save(ed(e), fd, &mut r, ptr::null_mut());
        set_longs(env, report, &[r.incremental as jlong, r.bytes as jlong, r.kept_text as jlong]);
        status(st)
    })
}

extern "system" fn edit_save_as(env: *mut JNIEnv, _: jclass, e: jlong, path: jstring, fd: jint, key: jstring, report: jlongArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (p, k) = (opt_c(env, path), opt_c(env, key));
        let mut r = ReaderSaveReport::default();
        let st = reader_edit_save_as(ed(e), opt_ptr(&p), fd, opt_ptr(&k), &mut r, ptr::null_mut());
        set_longs(env, report, &[r.incremental as jlong, r.bytes as jlong, r.kept_text as jlong]);
        status(st)
    })
}

extern "system" fn edit_save_over(env: *mut JNIEnv, _: jclass, e: jlong, fd: jint, report: jlongArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let mut r = ReaderSaveReport::default();
        let st = reader_edit_save_over(ed(e), fd, &mut r, ptr::null_mut());
        set_longs(env, report, &[r.incremental as jlong, r.bytes as jlong, r.kept_text as jlong]);
        status(st)
    })
}

extern "system" fn edit_signatures(_: *mut JNIEnv, _: jclass, e: jlong) -> jint {
    guard(0, || unsafe { reader_edit_signatures(ed(e)) as jint })
}

extern "system" fn edit_verify_signatures(env: *mut JNIEnv, _: jclass, e: jlong, eutl_dir: jstring) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let dir = opt_c(env, eutl_dir);
        let mut t = ptr::null_mut();
        if handle(reader_edit_verify_signatures(ed(e), opt_ptr(&dir), &mut t), t) == 0 {
            return ptr::null_mut();
        }
        let mut n = 0;
        let p = reader_string_utf8(t, &mut n);
        let out = new_string(env, &String::from_utf8_lossy(std::slice::from_raw_parts(p, n)));
        reader_string_free(t);
        out
    })
}

extern "system" fn edit_reduce(env: *mut JNIEnv, _: jclass, e: jlong, level: jint, path: jstring, fd: jint, cancel: jlong, report: jlongArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let p = opt_c(env, path);
        let mut r = ReaderReduceReport::default();
        let st = reader_edit_reduce(ed(e), level as u32, opt_ptr(&p), fd, cancel as *const ReaderCancel, &mut r);
        set_longs(env, report, &[r.before as jlong, r.after as jlong, r.smaller as jlong, r.images as jlong]);
        status(st)
    })
}

extern "system" fn edit_reduce_to_target(env: *mut JNIEnv, _: jclass, e: jlong, max_bytes: jlong, path: jstring, fd: jint, cancel: jlong, report: jlongArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let p = opt_c(env, path);
        let mut r = ReaderReduceTargetReport::default();
        // A negative size is no size, as 0 is: refused as an invalid argument.
        let st = reader_edit_reduce_to_target(ed(e), max_bytes.max(0) as u64, opt_ptr(&p), fd, cancel as *const ReaderCancel, &mut r);
        set_longs(env, report, &[r.before as jlong, r.after as jlong, r.target_bytes as jlong, r.smaller as jlong, r.images as jlong, r.met as jlong, r.dpi.round() as jlong, r.quality as jlong]);
        status(st)
    })
}

extern "system" fn edit_form_fields(_: *mut JNIEnv, _: jclass, e: jlong, page: jint) -> jlong {
    guard(0, || unsafe {
        let mut f = ptr::null_mut();
        let s = reader_edit_form_fields(ed(e), page as u32, &mut f);
        handle(s, f)
    })
}

extern "system" fn fields_free(_: *mut JNIEnv, _: jclass, f: jlong) {
    unsafe { reader_fields_free(f as *mut ReaderFields) }
}

extern "system" fn edit_is_certified(_: *mut JNIEnv, _: jclass, e: jlong) -> jint {
    unsafe { reader_edit_is_certified(ed(e)) as jint }
}

extern "system" fn edit_set_field_text(env: *mut JNIEnv, _: jclass, e: jlong, field: jlong, text: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let t = opt_c(env, text);
        status(reader_edit_set_field_text(ed(e), field as u64, opt_ptr(&t), ptr::null_mut()))
    })
}

extern "system" fn edit_set_field_bool(_: *mut JNIEnv, _: jclass, e: jlong, widget: jlong, on: jboolean) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_edit_set_field_bool(ed(e), widget as u64, (on != 0) as u32, ptr::null_mut())) })
}

extern "system" fn edit_set_field_choice(env: *mut JNIEnv, _: jclass, e: jlong, field: jlong, indices: jintArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let v: Vec<u32> = ints(env, indices).into_iter().map(|i| i.max(0) as u32).collect();
        status(reader_edit_set_field_choice(ed(e), field as u64, v.as_ptr(), v.len(), ptr::null_mut()))
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_add_signature_ink(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat, points: jfloatArray, lengths: jintArray, st: jfloatArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let s = style(env, st);
        let pts: Vec<ReaderInkPoint> = floats(env, points).as_chunks::<3>().0.iter().map(|c| ReaderInkPoint { x: c[0], y: c[1], pressure: c[2] }).collect();
        let lens: Vec<u32> = ints(env, lengths).into_iter().map(|n| n.max(0) as u32).collect();
        // The lengths may add up to more points than were given: refused, not read past.
        if lens.iter().map(|&n| n as usize).sum::<usize>() > pts.len() {
            return status(ReaderStatus::InvalidArgument);
        }
        status(reader_edit_add_signature_ink(ed(e), page as u32, ReaderRect { x0, y0, x1, y1 }, pts.as_ptr(), lens.as_ptr(), lens.len(), &s, ptr::null_mut()))
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_add_signature_text(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat, text: jstring, font: jobject, st: jfloatArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (s, t) = (style(env, st), opt_c(env, text));
        let Some((p, n)) = direct(env, font) else { return status(ReaderStatus::InvalidArgument) };
        status(reader_edit_add_signature_text(ed(e), page as u32, ReaderRect { x0, y0, x1, y1 }, opt_ptr(&t), p, n, &s, ptr::null_mut()))
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_add_signature_image(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat, data: jobject, width: jint, height: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, n)) = direct(env, data) else { return status(ReaderStatus::InvalidArgument) };
        status(reader_edit_add_signature_image(ed(e), page as u32, ReaderRect { x0, y0, x1, y1 }, p, n, width.max(0) as u32, height.max(0) as u32, ptr::null_mut()))
    })
}

// ---- Document scripts (edit/js.rs) ----

extern "system" fn document_javascript(_: *mut JNIEnv, _: jclass, doc: jlong) -> jint {
    guard(0, || unsafe { reader_document_javascript(doc as *const ReaderDocument) as jint })
}

extern "system" fn js_begin(_: *mut JNIEnv, _: jclass, e: jlong, enabled: jboolean) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { reader_js_begin(ed(e), enabled != 0) })
}

extern "system" fn js_end(_: *mut JNIEnv, _: jclass, e: jlong) {
    guard((), || unsafe { reader_js_end(ed(e)) })
}

extern "system" fn js_state(_: *mut JNIEnv, _: jclass, e: jlong) -> jint {
    guard(0, || unsafe { reader_js_state(ed(e)) as jint })
}

extern "system" fn js_fire(env: *mut JNIEnv, _: jclass, e: jlong, event: jstring, answers: jstring) -> jbyteArray {
    guard(ptr::null_mut(), || unsafe {
        let ev = opt_c(env, event);
        let ans = opt_c(env, answers);
        let json = reader_js_fire(ed(e), opt_ptr(&ev), opt_ptr(&ans));
        if json.is_null() {
            return ptr::null_mut();
        }
        let bytes = CStr::from_ptr(json).to_bytes();
        let a = (**env).NewByteArray.unwrap()(env, bytes.len() as jint);
        if !a.is_null() {
            (**env).SetByteArrayRegion.unwrap()(env, a, 0, bytes.len() as jint, bytes.as_ptr().cast());
        }
        a
    })
}

extern "system" fn submit_prepare(env: *mut JNIEnv, _: jclass, e: jlong, url: jstring, fields: jstring, flags: jint, user_initiated: jboolean) -> jbyteArray {
    guard(ptr::null_mut(), || unsafe {
        let u = opt_c(env, url);
        let f = opt_c(env, fields);
        let json = reader_edit_submit_prepare(ed(e), opt_ptr(&u), opt_ptr(&f), flags as u32, user_initiated != 0);
        json_bytes(env, json)
    })
}

extern "system" fn submit_send(env: *mut JNIEnv, _: jclass, e: jlong, url: jstring, fields: jstring, flags: jint) -> jbyteArray {
    guard(ptr::null_mut(), || unsafe {
        let u = opt_c(env, url);
        let f = opt_c(env, fields);
        let json = reader_edit_submit_send(ed(e), opt_ptr(&u), opt_ptr(&f), flags as u32);
        json_bytes(env, json)
    })
}

/// A thread-local JSON string as a new Java byte array, or null.
unsafe fn json_bytes(env: *mut JNIEnv, json: *mut std::ffi::c_char) -> jbyteArray {
    unsafe {
        if json.is_null() {
            return ptr::null_mut();
        }
        let bytes = CStr::from_ptr(json).to_bytes();
        let a = (**env).NewByteArray.unwrap()(env, bytes.len() as jint);
        if !a.is_null() {
            (**env).SetByteArrayRegion.unwrap()(env, a, 0, bytes.len() as jint, bytes.as_ptr().cast());
        }
        a
    }
}

extern "system" fn edit_print_copy(env: *mut JNIEnv, _: jclass, e: jlong, path: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let p = opt_c(env, path);
        status(reader_edit_print_copy(ed(e), opt_ptr(&p)))
    })
}

// ---- Camera scanning (src/scan.rs) ----

fn sc(s: jlong) -> *mut ReaderScan {
    s as *mut ReaderScan
}

/// A record's bytes as a new Java byte array (native byte order), or null.
unsafe fn record<T>(env: *mut JNIEnv, v: &T) -> jobject {
    // SAFETY: a plain #[repr(C)] record, read as its bytes.
    unsafe {
        let bytes = std::slice::from_raw_parts((v as *const T).cast::<i8>(), size_of::<T>());
        let a = (**env).NewByteArray.unwrap()(env, bytes.len() as jint);
        if !a.is_null() {
            (**env).SetByteArrayRegion.unwrap()(env, a, 0, bytes.len() as jint, bytes.as_ptr());
        }
        a
    }
}

/// Eight floats (a quad), or none: null, or not eight.
unsafe fn quad(env: *mut JNIEnv, a: jfloatArray) -> Option<[f32; 8]> {
    if a.is_null() {
        return None;
    }
    unsafe { floats(env, a) }.try_into().ok()
}

extern "system" fn scan_open(env: *mut JNIEnv, _: jclass, dir: jstring) -> jlong {
    guard(0, || unsafe {
        let Some(d) = string(env, dir) else { return handle(ReaderStatus::InvalidArgument, ptr::null_mut::<u8>()) };
        let mut s = ptr::null_mut();
        let st = reader_scan_open(c_string(&d).as_ptr(), &mut s);
        handle(st, s)
    })
}

extern "system" fn scan_close(_: *mut JNIEnv, _: jclass, s: jlong) {
    guard((), || unsafe { reader_scan_close(sc(s)) })
}

extern "system" fn scan_discard(_: *mut JNIEnv, _: jclass, s: jlong) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_scan_discard(sc(s))) })
}

extern "system" fn scan_page_count(_: *mut JNIEnv, _: jclass, s: jlong) -> jint {
    guard(0, || unsafe { reader_scan_page_count(sc(s)) as jint })
}

extern "system" fn scan_page(env: *mut JNIEnv, _: jclass, s: jlong, page: jint) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut info = ReaderScanPageInfo::default();
        if status(reader_scan_page(sc(s), page as u32, &mut info)) != 0 {
            return ptr::null_mut();
        }
        record(env, &info)
    })
}

extern "system" fn scan_add(env: *mut JNIEnv, _: jclass, s: jlong, jpeg: jbyteArray, corners: jfloatArray, exif: jint, replace: jint) -> jint {
    guard(-1, || unsafe {
        if jpeg.is_null() {
            status(ReaderStatus::InvalidArgument);
            return -1;
        }
        let n = len(env, jpeg);
        let mut bytes = vec![0i8; n];
        (**env).GetByteArrayRegion.unwrap()(env, jpeg, 0, n as jint, bytes.as_mut_ptr());
        let c = quad(env, corners);
        let mut page = 0u32;
        let st = reader_scan_add(sc(s), bytes.as_ptr().cast(), n, c.as_ref().map_or(ptr::null(), |c| c.as_ptr()), exif.max(0) as u32, replace, &mut page);
        if status(st) == 0 { page as jint } else { -1 }
    })
}

extern "system" fn scan_set(env: *mut JNIEnv, _: jclass, s: jlong, page: jint, corners: jfloatArray, mode: jint, turn: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let c = quad(env, corners);
        status(reader_scan_set(sc(s), page as u32, c.as_ref().map_or(ptr::null(), |c| c.as_ptr()), mode as u32, turn.rem_euclid(4) as u32))
    })
}

extern "system" fn scan_move(_: *mut JNIEnv, _: jclass, s: jlong, from: jint, to: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_scan_move(sc(s), from as u32, to as u32)) })
}

extern "system" fn scan_delete(_: *mut JNIEnv, _: jclass, s: jlong, page: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_scan_delete(sc(s), page as u32)) })
}

extern "system" fn scan_set_target(env: *mut JNIEnv, _: jclass, s: jlong, json: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let j = opt_c(env, json);
        status(reader_scan_set_target(sc(s), opt_ptr(&j)))
    })
}

extern "system" fn scan_target(env: *mut JNIEnv, _: jclass, s: jlong) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let mut t = ptr::null_mut();
        if status(reader_scan_target(sc(s), &mut t)) != 0 || t.is_null() {
            return ptr::null_mut();
        }
        let mut n = 0;
        let p = reader_string_utf8(t, &mut n);
        let out = new_string(env, &String::from_utf8_lossy(std::slice::from_raw_parts(p, n)));
        reader_string_free(t);
        out
    })
}

extern "system" fn scan_photo_path(env: *mut JNIEnv, _: jclass, s: jlong, page: jint) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let mut t = ptr::null_mut();
        if status(reader_scan_photo_path(sc(s), page as u32, &mut t)) != 0 {
            return ptr::null_mut();
        }
        let mut n = 0;
        let p = reader_string_utf8(t, &mut n);
        let out = new_string(env, &String::from_utf8_lossy(std::slice::from_raw_parts(p, n)));
        reader_string_free(t);
        out
    })
}

extern "system" fn scan_process(env: *mut JNIEnv, _: jclass, s: jlong, page: jint, c: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut info = ReaderScanPageInfo::default();
        if status(reader_scan_process(sc(s), page as u32, c as *const ReaderCancel, &mut info)) != 0 {
            return ptr::null_mut();
        }
        record(env, &info)
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn scan_preview(env: *mut JNIEnv, _: jclass, s: jlong, page: jint, max_w: jint, max_h: jint, pixels: jobject, stride: jint, flags: jint, size: jintArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, n)) = direct(env, pixels) else { return status(ReaderStatus::InvalidArgument) };
        if max_w < 0 || max_h < 0 || stride < 0 || size.is_null() || len(env, size) < 2 {
            return status(ReaderStatus::InvalidArgument);
        }
        let (mut w, mut h) = (0u32, 0u32);
        let st = reader_scan_preview(sc(s), page as u32, max_w as u32, max_h as u32, p, stride as usize, n, flags as u32, &mut w, &mut h);
        if st == ReaderStatus::Ok {
            let v: [jint; 2] = [w as jint, h as jint];
            (**env).SetIntArrayRegion.unwrap()(env, size, 0, 2, v.as_ptr());
        }
        status(st)
    })
}

extern "system" fn scan_recognize(env: *mut JNIEnv, _: jclass, s: jlong, page: jint, languages: jstring, c: jlong) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let l = opt_c(env, languages);
        status(reader_scan_recognize(sc(s), page as u32, opt_ptr(&l), c as *const ReaderCancel))
    })
}

extern "system" fn scan_write_pdf(env: *mut JNIEnv, _: jclass, s: jlong, path: jstring, fd: jint, c: jlong) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let p = opt_c(env, path);
        status(reader_scan_write_pdf(sc(s), opt_ptr(&p), fd, c as *const ReaderCancel))
    })
}

extern "system" fn edit_insert_scan(_: *mut JNIEnv, _: jclass, e: jlong, s: jlong, at: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_edit_insert_scan(ed(e), sc(s), at as u32, ptr::null_mut())) })
}

extern "system" fn detector_new(_: *mut JNIEnv, _: jclass) -> jlong {
    guard(0, || unsafe {
        let mut d = ptr::null_mut();
        let st = reader_detector_new(&mut d);
        handle(st, d)
    })
}

extern "system" fn detector_free(_: *mut JNIEnv, _: jclass, d: jlong) {
    guard((), || unsafe { reader_detector_free(d as *mut ReaderDetector) })
}

extern "system" fn detector_reset(_: *mut JNIEnv, _: jclass, d: jlong) {
    guard((), || unsafe { reader_detector_reset(d as *mut ReaderDetector) })
}

extern "system" fn detector_taken(_: *mut JNIEnv, _: jclass, d: jlong) {
    guard((), || unsafe { reader_detector_taken(d as *mut ReaderDetector) })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn detector_look(env: *mut JNIEnv, _: jclass, d: jlong, luma: jobject, w: jint, h: jint, stride: jint, rotation: jint, q: jfloatArray) -> jint {
    guard(-1, || unsafe {
        let Some((p, n)) = direct(env, luma) else {
            status(ReaderStatus::InvalidArgument);
            return -1;
        };
        if w < 0 || h < 0 || stride < 0 || q.is_null() || len(env, q) < 8 {
            status(ReaderStatus::InvalidArgument);
            return -1;
        }
        let mut seen = ReaderSeen::default();
        if status(reader_detector_look(d as *mut ReaderDetector, p, n, w as u32, h as u32, stride as u32, rotation.rem_euclid(360) as u32, &mut seen)) != 0 {
            return -1;
        }
        (**env).SetFloatArrayRegion.unwrap()(env, q, 0, 8, seen.quad.as_ptr());
        let progress = (seen.progress.clamp(0.0, 1.0) * 255.0).round() as u32;
        (seen.found | seen.steady << 1 | seen.small << 2 | seen.dark << 3 | seen.tip << 8 | progress << 16) as jint
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn detector_look_yuv(
    env: *mut JNIEnv,
    _: jclass,
    d: jlong,
    luma: jobject,
    w: jint,
    h: jint,
    stride: jint,
    cb: jobject,
    cr: jobject,
    uv_stride: jint,
    uv_px: jint,
    rotation: jint,
    q: jfloatArray,
) -> jint {
    guard(-1, || unsafe {
        let Some((yp, yn)) = direct(env, luma) else {
            status(ReaderStatus::InvalidArgument);
            return -1;
        };
        if w < 0 || h < 0 || stride < 0 || uv_stride < 0 || uv_px < 0 || q.is_null() || len(env, q) < 8 {
            status(ReaderStatus::InvalidArgument);
            return -1;
        }
        let (cbp, cbn) = direct(env, cb).unwrap_or((ptr::null_mut(), 0));
        let (crp, crn) = direct(env, cr).unwrap_or((ptr::null_mut(), 0));
        let mut seen = ReaderSeen::default();
        if status(reader_detector_look_yuv(
            d as *mut ReaderDetector,
            yp,
            yn,
            w as u32,
            h as u32,
            stride as u32,
            cbp,
            cbn,
            crp,
            crn,
            uv_stride as u32,
            uv_px as u32,
            rotation.rem_euclid(360) as u32,
            &mut seen,
        )) != 0
        {
            return -1;
        }
        (**env).SetFloatArrayRegion.unwrap()(env, q, 0, 8, seen.quad.as_ptr());
        let progress = (seen.progress.clamp(0.0, 1.0) * 255.0).round() as u32;
        (seen.found | seen.steady << 1 | seen.small << 2 | seen.dark << 3 | seen.tip << 8 | progress << 16) as jint
    })
}

extern "system" fn scan_attach_burst(_: *mut JNIEnv, _: jclass, s: jlong, page: jint, d: jlong) -> jint {
    guard(-1, || unsafe {
        if page < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        status(reader_scan_attach_burst(s as *mut ReaderScan, page as u32, d as *const ReaderDetector))
    })
}

extern "system" fn scan_thumb_over_text(_: *mut JNIEnv, _: jclass, s: jlong, page: jint) -> jint {
    guard(-1, || unsafe {
        if page < 0 {
            status(ReaderStatus::InvalidArgument);
            return -1;
        }
        let mut det = 0u32;
        if status(reader_scan_thumb_over_text(s as *const ReaderScan, page as u32, &mut det)) != 0 {
            return -1;
        }
        det as jint
    })
}

extern "system" fn scan_fill_margin(env: *mut JNIEnv, _: jclass, s: jlong, page: jint, mask: jbyteArray, w: jint, h: jint) -> jfloat {
    guard(-1.0, || unsafe {
        if page < 0 || w <= 0 || h <= 0 || mask.is_null() {
            status(ReaderStatus::InvalidArgument);
            return -1.0;
        }
        let n = len(env, mask);
        let mut raw = vec![0i8; n];
        (**env).GetByteArrayRegion.unwrap()(env, mask, 0, n as jint, raw.as_mut_ptr());
        let mut guarded = 0.0f32;
        if status(reader_scan_fill_margin(s as *mut ReaderScan, page as u32, raw.as_ptr().cast(), n, w as u32, h as u32, &mut guarded)) != 0 {
            return -1.0;
        }
        guarded
    })
}

extern "system" fn scan_clear_margin(_: *mut JNIEnv, _: jclass, s: jlong, page: jint) -> jint {
    guard(-1, || unsafe {
        if page < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        status(reader_scan_clear_margin(s as *mut ReaderScan, page as u32))
    })
}

extern "system" fn ocr_model_count(_: *mut JNIEnv, _: jclass) -> jint {
    guard(0, || reader_ocr_model_count() as jint)
}

extern "system" fn ocr_model(env: *mut JNIEnv, _: jclass, i: jint) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut m = std::mem::zeroed::<ReaderOcrModel>();
        if i < 0 || status(reader_ocr_model(i as usize, &mut m)) != 0 {
            return ptr::null_mut();
        }
        let class = (**env).FindClass.unwrap()(env, c"java/lang/String".as_ptr());
        let a = (**env).NewObjectArray.unwrap()(env, 3, class, ptr::null_mut());
        if a.is_null() {
            return ptr::null_mut();
        }
        for (k, p) in [m.path, m.url, m.sha256].into_iter().enumerate() {
            let s = new_string(env, &CStr::from_ptr(p).to_string_lossy());
            (**env).SetObjectArrayElement.unwrap()(env, a, k as jint, s);
            (**env).DeleteLocalRef.unwrap()(env, s);
        }
        a
    })
}

extern "system" fn ocr_check_model(env: *mut JNIEnv, _: jclass, i: jint, path: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some(p) = string(env, path) else { return status(ReaderStatus::InvalidArgument) };
        if i < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        status(reader_ocr_check_model(i as usize, c_string(&p).as_ptr()))
    })
}

extern "system" fn ocr_set_models(env: *mut JNIEnv, _: jclass, dir: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some(d) = string(env, dir) else { return status(ReaderStatus::InvalidArgument) };
        status(reader_ocr_set_models(c_string(&d).as_ptr()))
    })
}

// ---- A document's own content (src/edit/content.rs) ----

extern "system" fn edit_text_runs(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat) -> jlong {
    guard(0, || unsafe {
        let mut r = ptr::null_mut();
        let st = reader_edit_text_runs(ed(e), page as u32, ReaderRect { x0, y0, x1, y1 }, &mut r);
        handle(st, r)
    })
}

extern "system" fn runs_items(env: *mut JNIEnv, _: jclass, r: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut n = 0;
        let p = reader_runs_items(r as *const ReaderRuns, &mut n);
        view(env, p, n)
    })
}

extern "system" fn runs_strings(env: *mut JNIEnv, _: jclass, r: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut n = 0;
        let p = reader_runs_strings(r as *const ReaderRuns, &mut n);
        view(env, p, n)
    })
}

extern "system" fn runs_free(_: *mut JNIEnv, _: jclass, r: jlong) {
    guard((), || unsafe { reader_runs_free(r as *mut ReaderRuns) })
}

extern "system" fn edit_set_text(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, index: jint, text: jstring) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let Some(t) = string(env, text) else {
            status(ReaderStatus::InvalidArgument);
            return ptr::null_mut();
        };
        let mut s = ReaderTextSetting::default();
        if status(reader_edit_set_text(ed(e), page as u32, index as u32, c_string(&t).as_ptr(), &mut s, ptr::null_mut())) != 0 {
            return ptr::null_mut();
        }
        record(env, &s)
    })
}

/// Replace a query's matches (reader_edit_replace): every match, or with `page` 0 or more the one at
/// `start`..`end` there. A Java array the caller owns: how many were replaced, how many refused,
/// then each refusal's page, start, end and kind; null on a failure (its status kept).
#[allow(clippy::too_many_arguments)]
extern "system" fn edit_replace(env: *mut JNIEnv, _: jclass, e: jlong, query: jstring, flags: jint, page: jint, start: jint, end: jint, with: jstring) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let (Some(q), Some(w)) = (string(env, query), string(env, with)) else {
            status(ReaderStatus::InvalidArgument);
            return ptr::null_mut();
        };
        let (mut n, mut count) = (0u32, 0usize);
        let mut v = vec![ReaderRefusal::default(); 2000];
        if status(reader_edit_replace(ed(e), c_string(&q).as_ptr(), flags as u32, page, start.max(0) as u32, end.max(0) as u32, c_string(&w).as_ptr(), &mut n, v.as_mut_ptr(), v.len(), &mut count, ptr::null_mut())) != 0 {
            return ptr::null_mut();
        }
        let mut ints = vec![n as jint, count as jint];
        for r in v.iter().take(count.min(v.len())) {
            ints.extend([r.page as jint, r.start as jint, r.end as jint, r.kind as jint]);
        }
        let a = (**env).NewIntArray.unwrap()(env, ints.len() as jint);
        if !a.is_null() {
            (**env).SetIntArrayRegion.unwrap()(env, a, 0, ints.len() as jint, ints.as_ptr());
        }
        a
    })
}

// ---- Paragraphs of a page's text (src/edit/paragraph.rs) ----

/// Rectangles from a float array of x0, y0, x1, y1 each.
fn rects(v: &[f32]) -> Vec<ReaderRect> {
    v.as_chunks::<4>().0.iter().map(|c| ReaderRect { x0: c[0], y0: c[1], x1: c[2], y1: c[3] }).collect()
}

extern "system" fn edit_text_blocks(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, manual: jfloatArray) -> jlong {
    guard(0, || unsafe {
        let m: Vec<ReaderBlockManual> = if manual.is_null() { Vec::new() } else { floats(env, manual).as_chunks::<3>().0.iter().map(|c| ReaderBlockManual { kind: c[0] as u32, x: c[1], y: c[2] }).collect() };
        let mut r = ptr::null_mut();
        let st = reader_edit_text_blocks(ed(e), page as u32, m.as_ptr(), m.len(), ptr::null(), &mut r);
        handle(st, r)
    })
}

extern "system" fn text_blocks_items(env: *mut JNIEnv, _: jclass, b: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut n = 0;
        let p = reader_text_blocks_items(b as *const ReaderTextBlocks, &mut n);
        view(env, p, n)
    })
}

extern "system" fn text_blocks_lines(env: *mut JNIEnv, _: jclass, b: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut n = 0;
        let p = reader_text_blocks_lines(b as *const ReaderTextBlocks, &mut n);
        view(env, p, n)
    })
}

extern "system" fn text_blocks_strings(env: *mut JNIEnv, _: jclass, b: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut n = 0;
        let p = reader_text_blocks_strings(b as *const ReaderTextBlocks, &mut n);
        view(env, p, n)
    })
}

extern "system" fn text_blocks_free(_: *mut JNIEnv, _: jclass, b: jlong) {
    guard((), || unsafe { reader_text_blocks_free(b as *mut ReaderTextBlocks) })
}

extern "system" fn paragraph_open(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, lines: jfloatArray, scale: jfloat) -> jlong {
    guard(0, || unsafe {
        let l = rects(&floats(env, lines));
        let mut p = ptr::null_mut();
        let st = reader_paragraph_open(ed(e), page as u32, l.as_ptr(), l.len(), scale, &mut p);
        handle(st, p)
    })
}

extern "system" fn paragraph_text(env: *mut JNIEnv, _: jclass, p: jlong) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let p = p as *const ReaderParagraph;
        let mut b = vec![0u8; reader_paragraph_text(p, ptr::null_mut(), 0)];
        reader_paragraph_text(p, b.as_mut_ptr(), b.len());
        let s = c_string(&String::from_utf8_lossy(&b));
        (**env).NewStringUTF.unwrap()(env, s.as_ptr())
    })
}

extern "system" fn paragraph_preview(env: *mut JNIEnv, _: jclass, p: jlong, text: jstring) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let Some(t) = string(env, text) else {
            status(ReaderStatus::InvalidArgument);
            return ptr::null_mut();
        };
        let mut i = ReaderParagraphInfo::default();
        if status(reader_paragraph_preview(p as *mut ReaderParagraph, c_string(&t).as_ptr(), &mut i)) != 0 {
            return ptr::null_mut();
        }
        record(env, &i)
    })
}

extern "system" fn paragraph_preview_fit(env: *mut JNIEnv, _: jclass, p: jlong, text: jstring, fit: jfloat) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let Some(t) = string(env, text) else {
            status(ReaderStatus::InvalidArgument);
            return ptr::null_mut();
        };
        let mut i = ReaderParagraphInfo::default();
        if status(reader_paragraph_preview_fit(p as *mut ReaderParagraph, c_string(&t).as_ptr(), fit, &mut i)) != 0 {
            return ptr::null_mut();
        }
        record(env, &i)
    })
}

extern "system" fn paragraph_open_run(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, run: jint, scale: jfloat) -> jlong {
    guard(0, || unsafe {
        let mut p = ptr::null_mut();
        let st = reader_paragraph_open_run(ed(e), page as u32, run as u32, scale, &mut p);
        handle(st, p)
    })
}

extern "system" fn paragraph_carets(env: *mut JNIEnv, _: jclass, p: jlong) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let mut n = 0;
        let c = reader_paragraph_carets(p as *const ReaderParagraph, &mut n);
        view(env, c, n)
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn paragraph_draw(env: *mut JNIEnv, _: jclass, p: jlong, scale: jfloat, x: jfloat, y: jfloat, w: jint, h: jint, pixels: jobject, stride: jint, flags: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((px, n)) = direct(env, pixels) else { return status(ReaderStatus::InvalidArgument) };
        if w < 0 || h < 0 || stride < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        status(reader_paragraph_draw(p as *const ReaderParagraph, scale, x, y, w as u32, h as u32, px, stride as usize, n, flags as u32))
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn paragraph_draw_themed(env: *mut JNIEnv, _: jclass, p: jlong, scale: jfloat, x: jfloat, y: jfloat, w: jint, h: jint, pixels: jobject, stride: jint, flags: jint, theme: jlong) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((px, n)) = direct(env, pixels) else { return status(ReaderStatus::InvalidArgument) };
        if w < 0 || h < 0 || stride < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        status(reader_paragraph_draw_themed(p as *const ReaderParagraph, scale, x, y, w as u32, h as u32, px, stride as usize, n, flags as u32, theme as u64))
    })
}

extern "system" fn paragraph_fit(env: *mut JNIEnv, _: jclass, p: jlong, text: jstring) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let Some(t) = string(env, text) else {
            status(ReaderStatus::InvalidArgument);
            return ptr::null_mut();
        };
        let (mut f, mut s) = (0f32, 0f32);
        if status(reader_paragraph_fit(p as *mut ReaderParagraph, c_string(&t).as_ptr(), &mut f, &mut s)) != 0 {
            return ptr::null_mut();
        }
        record(env, &[f, s])
    })
}

extern "system" fn paragraph_free(_: *mut JNIEnv, _: jclass, p: jlong) {
    guard((), || unsafe { reader_paragraph_free(p as *mut ReaderParagraph) })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_set_paragraph(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, lines: jfloatArray, text: jstring, grow: jint, fit: jfloat) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let Some(t) = string(env, text) else {
            status(ReaderStatus::InvalidArgument);
            return ptr::null_mut();
        };
        let l = rects(&floats(env, lines));
        let mut c = ReaderCloseUp::default();
        if status(reader_edit_set_paragraph(ed(e), page as u32, l.as_ptr(), l.len(), c_string(&t).as_ptr(), grow as u32, fit, &mut c, ptr::null_mut())) != 0 {
            return ptr::null_mut();
        }
        record(env, &c)
    })
}

extern "system" fn edit_close_up(_: *mut JNIEnv, _: jclass, e: jlong) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_edit_close_up(ed(e), ptr::null_mut())) })
}

extern "system" fn edit_page_images(env: *mut JNIEnv, _: jclass, e: jlong, page: jint) -> jobject {
    guard(ptr::null_mut(), || unsafe {
        let n = reader_edit_page_images(ed(e), page as u32, ptr::null_mut(), 0);
        let mut v = vec![ReaderPageImage::default(); n];
        let n = reader_edit_page_images(ed(e), page as u32, v.as_mut_ptr(), v.len()).min(v.len());
        let bytes = std::slice::from_raw_parts(v.as_ptr().cast::<i8>(), n * size_of::<ReaderPageImage>());
        let a = (**env).NewByteArray.unwrap()(env, bytes.len() as jint);
        if !a.is_null() {
            (**env).SetByteArrayRegion.unwrap()(env, a, 0, bytes.len() as jint, bytes.as_ptr());
        }
        a
    })
}

extern "system" fn edit_image_at(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, x: jfloat, y: jfloat) -> jint {
    guard(-1, || unsafe {
        let mut i = -1;
        if status(reader_edit_image_at(ed(e), page as u32, x, y, &mut i)) != 0 {
            return -1;
        }
        i
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_move_image(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, index: jint, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_edit_move_image(ed(e), page as u32, index as u32, ReaderRect { x0, y0, x1, y1 }, ptr::null_mut())) })
}

extern "system" fn edit_delete_image(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, index: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_edit_delete_image(ed(e), page as u32, index as u32, ptr::null_mut())) })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_add_image(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, x0: jfloat, y0: jfloat, x1: jfloat, y1: jfloat, data: jobject) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, n)) = direct(env, data) else { return status(ReaderStatus::InvalidArgument) };
        status(reader_edit_add_image(ed(e), page as u32, ReaderRect { x0, y0, x1, y1 }, p, n, ptr::null_mut()))
    })
}

/// Page indices from a Java int array (negative ones made out of range).
unsafe fn page_list(env: *mut JNIEnv, a: jintArray) -> Vec<u32> {
    unsafe { ints(env, a) }.into_iter().map(|p| if p < 0 { u32::MAX } else { p as u32 }).collect()
}

extern "system" fn edit_rotate_pages(env: *mut JNIEnv, _: jclass, e: jlong, pages: jintArray, degrees: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let p = page_list(env, pages);
        status(reader_edit_rotate_pages(ed(e), p.as_ptr(), p.len(), degrees, ptr::null_mut()))
    })
}

extern "system" fn edit_set_pages(env: *mut JNIEnv, _: jclass, e: jlong, order: jintArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let p = page_list(env, order);
        status(reader_edit_set_pages(ed(e), p.as_ptr(), p.len(), ptr::null_mut()))
    })
}

extern "system" fn edit_add_stamp(env: *mut JNIEnv, _: jclass, e: jlong, pages: jintArray, text: jstring, place: jint, st: jfloatArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (p, s, t) = (page_list(env, pages), style(env, st), opt_c(env, text));
        status(reader_edit_add_stamp(ed(e), p.as_ptr(), p.len(), opt_ptr(&t), place as u32, &s, ptr::null_mut()))
    })
}

extern "system" fn edit_insert_blank_page(_: *mut JNIEnv, _: jclass, e: jlong, after: jint, width: jfloat, height: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_edit_insert_blank_page(ed(e), after, width, height, ptr::null_mut())) })
}

extern "system" fn edit_insert_file(env: *mut JNIEnv, _: jclass, e: jlong, path: jstring, fd: jint, pass: jbyteArray, at: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let p = opt_c(env, path);
        let pass = password(env, pass);
        let (pp, pn) = pw(&pass);
        // A negative place reads as out of range.
        status(reader_edit_insert_file(ed(e), opt_ptr(&p), fd, pp, pn, at as u32, ptr::null_mut()))
    })
}

extern "system" fn edit_extract_pages(env: *mut JNIEnv, _: jclass, e: jlong, pages: jintArray, path: jstring, fd: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let p = page_list(env, pages);
        let path = opt_c(env, path);
        status(reader_edit_extract_pages(ed(e), p.as_ptr(), p.len(), opt_ptr(&path), fd))
    })
}

// ---- Stamps (edit/stamps.rs) ----

fn lb(l: jlong) -> *mut ReaderStamps {
    l as *mut ReaderStamps
}

/// A stamp's fields from a Java array of word, name and date (each may be null), as C strings.
unsafe fn stamp_fill(env: *mut JNIEnv, a: jobjectArray) -> [Option<CString>; 3] {
    let mut out = [None, None, None];
    // SAFETY: a local array, read within its length.
    unsafe {
        for (i, o) in out.iter_mut().enumerate().take(len(env, a)) {
            let s = (**env).GetObjectArrayElement.unwrap()(env, a, i as jint);
            *o = string(env, s).map(|s| c_string(&s));
            (**env).DeleteLocalRef.unwrap()(env, s);
        }
    }
    out
}

fn fill_ref(f: &[Option<CString>; 3]) -> ReaderStampFill {
    ReaderStampFill { word: opt_ptr(&f[0]), name: opt_ptr(&f[1]), date: opt_ptr(&f[2]) }
}

/// A library text call's answer as a Java string (null: none).
unsafe fn lib_text(env: *mut JNIEnv, f: impl Fn(*mut u8, usize) -> usize) -> jstring {
    let n = f(ptr::null_mut(), 0);
    if n == 0 {
        return ptr::null_mut();
    }
    let mut b = vec![0u8; n];
    let n = f(b.as_mut_ptr(), b.len()).min(b.len());
    // SAFETY: the caller's env.
    unsafe { new_string(env, &String::from_utf8_lossy(&b[..n])) }
}

extern "system" fn stamps_open(env: *mut JNIEnv, _: jclass, dir: jstring) -> jlong {
    guard(0, || unsafe {
        let d = opt_c(env, dir);
        let mut l = ptr::null_mut();
        handle(reader_stamps_open(opt_ptr(&d), &mut l), l)
    })
}

extern "system" fn stamps_free(_: *mut JNIEnv, _: jclass, l: jlong) {
    guard((), || unsafe { reader_stamps_free(lb(l)) })
}

extern "system" fn stamps_count(_: *mut JNIEnv, _: jclass, l: jlong) -> jint {
    guard(0, || unsafe { reader_stamps_count(lb(l)).min(i32::MAX as usize) as jint })
}

extern "system" fn stamps_id(env: *mut JNIEnv, _: jclass, l: jlong, i: jint) -> jstring {
    guard(ptr::null_mut(), || unsafe { lib_text(env, |b, n| reader_stamps_id(lb(l), i.max(0) as usize, b, n)) })
}

extern "system" fn stamps_label(env: *mut JNIEnv, _: jclass, l: jlong, i: jint) -> jstring {
    guard(ptr::null_mut(), || unsafe { lib_text(env, |b, n| reader_stamps_label(lb(l), i.max(0) as usize, b, n)) })
}

extern "system" fn stamps_kind(_: *mut JNIEnv, _: jclass, l: jlong, i: jint) -> jint {
    guard(0, || unsafe { if i < 0 { 0 } else { reader_stamps_kind(lb(l), i as usize) as jint } })
}

extern "system" fn stamps_name(env: *mut JNIEnv, _: jclass, l: jlong) -> jstring {
    guard(ptr::null_mut(), || unsafe {
        let s = lib_text(env, |b, n| reader_stamps_name(lb(l), b, n));
        if s.is_null() { new_string(env, "") } else { s }
    })
}

extern "system" fn stamps_set_name(env: *mut JNIEnv, _: jclass, l: jlong, name: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let n = opt_c(env, name);
        status(reader_stamps_set_name(lb(l), opt_ptr(&n)))
    })
}

extern "system" fn stamps_add_words(env: *mut JNIEnv, _: jclass, l: jlong, label: jstring, text: jstring, color: jfloatArray, border: jint) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (lab, t, c) = (opt_c(env, label), opt_c(env, text), floats(env, color));
        if c.len() < 3 {
            return status(ReaderStatus::InvalidArgument);
        }
        status(reader_stamps_add_words(lb(l), opt_ptr(&lab), opt_ptr(&t), c.as_ptr(), border.max(0) as u32))
    })
}

extern "system" fn stamps_add_image(env: *mut JNIEnv, _: jclass, l: jlong, label: jstring, data: jobject, paper_out: jboolean, opacity: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let Some((p, n)) = direct(env, data) else { return status(ReaderStatus::InvalidArgument) };
        let lab = opt_c(env, label);
        status(reader_stamps_add_image(lb(l), opt_ptr(&lab), p, n, paper_out != 0, opacity))
    })
}

extern "system" fn stamps_remove(env: *mut JNIEnv, _: jclass, l: jlong, id: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let i = opt_c(env, id);
        status(reader_stamps_remove(lb(l), opt_ptr(&i)))
    })
}

extern "system" fn stamps_export(env: *mut JNIEnv, _: jclass, l: jlong, path: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let p = opt_c(env, path);
        status(reader_stamps_export(lb(l), opt_ptr(&p)))
    })
}

extern "system" fn stamps_import(env: *mut JNIEnv, _: jclass, l: jlong, path: jstring) -> jint {
    guard(-1, || unsafe {
        let p = opt_c(env, path);
        let mut added = 0u32;
        let s = reader_stamps_import(lb(l), opt_ptr(&p), &mut added);
        status(s);
        if s == ReaderStatus::Ok { added.min(i32::MAX as u32) as jint } else { -1 }
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn stamps_render(env: *mut JNIEnv, _: jclass, l: jlong, key: jstring, fill: jobjectArray, height: jint, max_width: jint, pixels: jobject, stride: jint, size: jintArray) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (k, f) = (opt_c(env, key), stamp_fill(env, fill));
        let (p, n) = if pixels.is_null() { (ptr::null_mut(), 0) } else { direct(env, pixels).unwrap_or((ptr::null_mut(), 0)) };
        if (!pixels.is_null() && p.is_null()) || height < 0 || max_width < 0 || stride < 0 {
            return status(ReaderStatus::InvalidArgument);
        }
        let (mut w, mut h) = (0u32, 0u32);
        let s = reader_stamps_render(lb(l), opt_ptr(&k), &fill_ref(&f), height as u32, max_width as u32, p, stride as usize, n, &mut w, &mut h);
        if s == ReaderStatus::Ok && len(env, size) >= 2 {
            let v = [w as jint, h as jint];
            (**env).SetIntArrayRegion.unwrap()(env, size, 0, 2, v.as_ptr());
        }
        status(s)
    })
}

#[allow(clippy::too_many_arguments)]
extern "system" fn edit_place_stamp(env: *mut JNIEnv, _: jclass, e: jlong, l: jlong, key: jstring, fill: jobjectArray, page: jint, x: jfloat, y: jfloat, width: jfloat, angle: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let (k, f) = (opt_c(env, key), stamp_fill(env, fill));
        status(reader_edit_place_stamp(ed(e), lb(l), opt_ptr(&k), &fill_ref(&f), page as u32, x, y, width, angle, ptr::null_mut()))
    })
}

extern "system" fn edit_turn_stamp(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, id: jlong, angle: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_edit_turn_stamp(ed(e), page as u32, id as u64, angle, ptr::null_mut())) })
}

extern "system" fn edit_stamp_opacity(_: *mut JNIEnv, _: jclass, e: jlong, page: jint, id: jlong, opacity: jfloat) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe { status(reader_edit_stamp_opacity(ed(e), page as u32, id as u64, opacity, ptr::null_mut())) })
}

/// A placed stamp into `info` (angle, width, height, opacity, keepable 1 or 0); false: not one.
extern "system" fn edit_stamp_info(env: *mut JNIEnv, _: jclass, e: jlong, page: jint, id: jlong, info: jfloatArray) -> jboolean {
    guard(0, || unsafe {
        let mut i = ReaderStampInfo::default();
        if !reader_edit_stamp_info(ed(e), page as u32, id as u64, &mut i) {
            return 0;
        }
        let v = [i.angle, i.width, i.height, i.opacity, if i.keepable { 1.0 } else { 0.0 }];
        let n = len(env, info).min(v.len());
        if n > 0 {
            (**env).SetFloatArrayRegion.unwrap()(env, info, 0, n as jint, v.as_ptr());
        }
        1
    })
}

extern "system" fn stamps_add_placed(env: *mut JNIEnv, _: jclass, l: jlong, e: jlong, page: jint, id: jlong, label: jstring) -> jint {
    guard(ReaderStatus::Internal as jint, || unsafe {
        let lab = opt_c(env, label);
        status(reader_stamps_add_placed(lb(l), ed(e), page as u32, id as u64, opt_ptr(&lab)))
    })
}

fn method(name: &'static CStr, sig: &'static CStr, f: *mut c_void) -> JNINativeMethod {
    JNINativeMethod { name: name.as_ptr().cast_mut(), signature: sig.as_ptr().cast_mut(), fnPtr: f }
}

#[unsafe(no_mangle)]
pub extern "system" fn JNI_OnLoad(vm: *mut JavaVM, _reserved: *mut c_void) -> jint {
    guard(JNI_ERR, || unsafe {
        let mut env: *mut JNIEnv = ptr::null_mut();
        if (**vm).GetEnv.unwrap()(vm, ptr::addr_of_mut!(env).cast(), JNI_VERSION_1_6) != JNI_OK {
            return JNI_ERR;
        }
        let class = (**env).FindClass.unwrap()(env, CLASS.as_ptr());
        if class.is_null() {
            return JNI_ERR;
        }
        let methods = [
            method(c"abiVersion", c"()I", abi_version as *mut c_void),
            method(c"lastStatus", c"()I", last_status as *mut c_void),
            method(c"lastError", c"()Ljava/lang/String;", last_error as *mut c_void),
            method(c"openPath", c"(Ljava/lang/String;[B)J", open_path as *mut c_void),
            method(c"openFd", c"(I[B)J", open_fd as *mut c_void),
            method(c"close", c"(J)V", close as *mut c_void),
            method(c"pageCount", c"(J)I", page_count as *mut c_void),
            method(c"repairs", c"(J)[I", repairs as *mut c_void),
            method(c"pageSizes", c"(JI[I[F)I", page_sizes as *mut c_void),
            method(c"pageHints", c"(J)I", page_hints as *mut c_void),
            method(c"cancelNew", c"()J", cancel_new as *mut c_void),
            method(c"cancel", c"(J)V", cancel as *mut c_void),
            method(c"cancelFree", c"(J)V", cancel_free as *mut c_void),
            method(c"render", c"(JIFIIIILjava/nio/ByteBuffer;IJI)I", render as *mut c_void),
            method(c"pageThemePaper", c"(J)I", page_theme_paper as *mut c_void),
            method(c"pageThemeInk", c"(J)I", page_theme_ink as *mut c_void),
            method(c"pageThemeIsDark", c"(J)Z", page_theme_is_dark as *mut c_void),
            method(c"pageThemeContrast", c"(II)F", page_theme_contrast as *mut c_void),
            method(c"pageThemeImproveInk", c"(II)I", page_theme_improve_ink as *mut c_void),
            method(c"thumbnail", c"(JIIILjava/nio/ByteBuffer;IJ[I)I", thumbnail as *mut c_void),
            method(c"textOpen", c"(JI)J", text_open as *mut c_void),
            method(c"textChars", c"(J)Ljava/nio/ByteBuffer;", text_chars as *mut c_void),
            method(c"textWords", c"(J)Ljava/nio/ByteBuffer;", text_words as *mut c_void),
            method(c"textUtf8", c"(J)Ljava/nio/ByteBuffer;", text_utf8 as *mut c_void),
            method(c"textRange", c"(JII)Ljava/lang/String;", text_range as *mut c_void),
            method(c"textFree", c"(J)V", text_free as *mut c_void),
            method(c"search", c"(JLjava/lang/String;IIIIJ)J", search as *mut c_void),
            method(c"searchHits", c"(J)Ljava/nio/ByteBuffer;", search_hits as *mut c_void),
            method(c"searchRects", c"(J)Ljava/nio/ByteBuffer;", search_rects as *mut c_void),
            method(c"searchFree", c"(J)V", search_free as *mut c_void),
            method(c"outlineOpen", c"(J)J", outline_open as *mut c_void),
            method(c"outlineItems", c"(J)Ljava/nio/ByteBuffer;", outline_items as *mut c_void),
            method(c"outlineStrings", c"(J)Ljava/nio/ByteBuffer;", outline_strings as *mut c_void),
            method(c"outlineFree", c"(J)V", outline_free as *mut c_void),
            method(c"linksOpen", c"(JI)J", links_open as *mut c_void),
            method(c"linksItems", c"(J)Ljava/nio/ByteBuffer;", links_items as *mut c_void),
            method(c"linksStrings", c"(J)Ljava/nio/ByteBuffer;", links_strings as *mut c_void),
            method(c"linksFree", c"(J)V", links_free as *mut c_void),
            method(c"widgetActionsOpen", c"(JII)J", widget_actions_open as *mut c_void),
            method(c"pagePresentation", c"(JI)[B", presentation::page_presentation as *mut c_void),
            method(c"resolveRemoteDest", c"(JIFLjava/lang/String;[I[F)I", presentation::resolve_remote_dest as *mut c_void),
            method(c"transitionPlanNew", c"([BZIIFF[F[F)J", presentation::transition_plan_new as *mut c_void),
            method(c"transitionPlanDurationMs", c"(J)J", presentation::transition_plan_duration_ms as *mut c_void),
            method(c"transitionPlanHasMask", c"(J)Z", presentation::transition_plan_has_mask as *mut c_void),
            method(c"transitionPlanSample", c"(JF)[B", presentation::transition_plan_sample as *mut c_void),
            method(c"transitionPlanApplyMaskDelta", c"(JLjava/nio/ByteBuffer;Ljava/nio/ByteBuffer;IIFF)I", presentation::transition_plan_apply_mask_delta as *mut c_void),
            method(c"transitionPlanFree", c"(J)V", presentation::transition_plan_free as *mut c_void),
            method(c"documentFormat", c"(J)I", document_format as *mut c_void),
            method(c"documentCapabilities", c"(J)J", document_capabilities as *mut c_void),
            method(c"documentIsEditable", c"(J)Z", document_is_editable as *mut c_void),
            method(c"documentFormatName", c"(J)Ljava/lang/String;", document_format_name as *mut c_void),
            method(c"setEnabledFormats", c"(I)V", set_enabled_formats as *mut c_void),
            method(c"enabledFormats", c"()I", enabled_formats as *mut c_void),
            method(c"registeredFormats", c"()I", registered_formats as *mut c_void),
            method(c"formatsJson", c"()Ljava/lang/String;", formats_json as *mut c_void),
            method(c"documentPaginationIsProvisional", c"(J)Z", document_pagination_is_provisional as *mut c_void),
            method(c"documentReflowOptionsJson", c"(J)Ljava/lang/String;", document_reflow_options_json as *mut c_void),
            method(c"documentReflow", c"(JLjava/lang/String;J)J", document_reflow as *mut c_void),
            method(c"documentSettlePagination", c"(JJ)J", document_settle_pagination as *mut c_void),
            method(c"documentAnchorAtJson", c"(JIZF)Ljava/lang/String;", document_anchor_at_json as *mut c_void),
            method(c"documentLocateJson", c"(JLjava/lang/String;[F)I", document_locate_json as *mut c_void),
            method(c"documentNotePreviewJson", c"(JII)Ljava/lang/String;", document_note_preview_json as *mut c_void),
            method(c"documentHasLayers", c"(J)Z", layers::document_has_layers as *mut c_void),
            method(c"documentLayerGeneration", c"(J)J", layers::document_layer_generation as *mut c_void),
            method(c"layersOpen", c"(J[J)J", layers::layers_open as *mut c_void),
            method(c"layersItems", c"(J)[B", layers::layers_items as *mut c_void),
            method(c"layersStrings", c"(J)[B", layers::layers_strings as *mut c_void),
            method(c"layersFree", c"(J)V", layers::layers_free as *mut c_void),
            method(c"layerSetVisible", c"(JJZ)I", layers::layer_set_visible as *mut c_void),
            method(c"layersReset", c"(J)Z", layers::layers_reset as *mut c_void),
            method(c"layersApplyOcgState", c"(JLjava/lang/String;)Z", layers::layers_apply_ocg_state as *mut c_void),
            method(c"setMemoryBudget", c"(J)V", set_memory_budget as *mut c_void),
            method(c"trim", c"(I)V", trim as *mut c_void),
            method(c"selectionNew", c"(J)J", selection_new as *mut c_void),
            method(c"selectionFree", c"(J)V", selection_free as *mut c_void),
            method(c"selectionStart", c"(JIFFI)I", selection_start as *mut c_void),
            method(c"selectionExtend", c"(JIFF)I", selection_extend as *mut c_void),
            method(c"selectionMove", c"(JIIFF)I", selection_move as *mut c_void),
            method(c"selectionAll", c"(J)I", selection_all as *mut c_void),
            method(c"selectionClear", c"(J)V", selection_clear as *mut c_void),
            method(c"selectionRange", c"(J[I)I", selection_range as *mut c_void),
            method(c"selectionRects", c"(JII)J", selection_rects as *mut c_void),
            method(c"selectionText", c"(J)Ljava/lang/String;", selection_text as *mut c_void),
            method(c"flow", c"(JIIJ)Ljava/lang/String;", flow as *mut c_void),
            method(c"flowCopy", c"(J[I[IJ)[Ljava/lang/String;", flow_copy as *mut c_void),
            method(c"justify", c"([FFFF)[I", justify as *mut c_void),
            method(c"figures", c"(JJ)Ljava/lang/String;", figures as *mut c_void),
            method(c"figureImage", c"(JIFFFFJ[I)[B", figure_image as *mut c_void),
            method(c"export", c"(JIIJ[J)I", export as *mut c_void),
            method(c"tabsNew", c"(Ljava/lang/String;)J", tabs::tabs_new as *mut c_void),
            method(c"tabsStep", c"(JLjava/lang/String;)Ljava/lang/String;", tabs::tabs_step as *mut c_void),
            method(c"tabsSaved", c"(J)Ljava/lang/String;", tabs::tabs_saved as *mut c_void),
            method(c"tabsWindow", c"(J)J", tabs::tabs_window as *mut c_void),
            method(c"tabsFree", c"(J)V", tabs::tabs_free as *mut c_void),
            method(c"tabAudioState", c"(ZZ)I", tab_audio_state as *mut c_void),
            method(c"documentHasMedia", c"(J)Z", document_has_media as *mut c_void),
            method(c"pageMediaFlags", c"(JI)I", page_media_flags as *mut c_void),
            method(c"pageMedia", c"(JI)J", page_media as *mut c_void),
            method(c"mediaItems", c"(J)Ljava/nio/ByteBuffer;", media_items as *mut c_void),
            method(c"mediaStrings", c"(J)Ljava/nio/ByteBuffer;", media_strings as *mut c_void),
            method(c"mediaListFree", c"(J)V", media_list_free as *mut c_void),
            method(c"mediaStreamOpen", c"(JIIJ[J)J", media_stream_open as *mut c_void),
            method(c"mediaStreamMime", c"(J)Ljava/nio/ByteBuffer;", media_stream_mime as *mut c_void),
            method(c"mediaStreamExt", c"(J)Ljava/nio/ByteBuffer;", media_stream_ext as *mut c_void),
            method(c"mediaStreamReadAt", c"(JJ[BII)I", media_stream_read_at as *mut c_void),
            method(c"mediaStreamFree", c"(J)V", media_stream_free as *mut c_void),
            method(c"mediaWriteFd", c"(JIIIJ[J)I", media_write_fd as *mut c_void),
            method(c"mediaRecordSize", c"()I", media_record_size as *mut c_void),
            method(c"pageModels3D", c"(JI)[B", model3d::page_models_3d as *mut c_void),
            method(c"model3DOpen", c"(JIIJ)J", model3d::model3d_open as *mut c_void),
            method(c"model3DFree", c"(J)V", model3d::model3d_free as *mut c_void),
            method(c"model3DLiveScenes", c"()I", model3d::model3d_live_scenes as *mut c_void),
            method(c"model3DVertices", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_vertices as *mut c_void),
            method(c"model3DIndices", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_indices as *mut c_void),
            method(c"model3DEdges", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_edges as *mut c_void),
            method(c"model3DCreases", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_creases as *mut c_void),
            method(c"model3DLines", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_lines as *mut c_void),
            method(c"model3DPoints", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_points as *mut c_void),
            method(c"model3DDraws", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_draws as *mut c_void),
            method(c"model3DMaterials", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_materials as *mut c_void),
            method(c"model3DNodes", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_nodes as *mut c_void),
            method(c"model3DViews", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_views as *mut c_void),
            method(c"model3DTextures", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_textures as *mut c_void),
            method(c"model3DStrings", c"(J)Ljava/nio/ByteBuffer;", model3d::model3d_strings as *mut c_void),
            method(c"model3DTextureDecode", c"(JI[ILjava/nio/ByteBuffer;)I", model3d::model3d_texture_decode as *mut c_void),
            method(c"model3DResize", c"(JII)I", model3d::model3d_resize as *mut c_void),
            method(c"model3DOrbit", c"(JFF)I", model3d::model3d_orbit as *mut c_void),
            method(c"model3DPan", c"(JFF)I", model3d::model3d_pan as *mut c_void),
            method(c"model3DZoom", c"(JF)I", model3d::model3d_zoom as *mut c_void),
            method(c"model3DReset", c"(J)I", model3d::model3d_reset as *mut c_void),
            method(c"model3DSetView", c"(JIILjava/lang/String;)I", model3d::model3d_set_view as *mut c_void),
            method(c"model3DRenderMode", c"(JI)I", model3d::model3d_set_render_mode as *mut c_void),
            method(c"model3DLighting", c"(JI)I", model3d::model3d_set_lighting as *mut c_void),
            method(c"model3DNodeVisible", c"(JIZ)I", model3d::model3d_node_visible as *mut c_void),
            method(c"model3DCrossSection", c"(JIF)I", model3d::model3d_cross_section as *mut c_void),
            method(c"model3DCamera", c"(JLjava/nio/ByteBuffer;)I", model3d::model3d_camera as *mut c_void),
            method(c"model3DNodeVisibility", c"(J)[B", model3d::model3d_node_visibility as *mut c_void),
            method(c"model3DRenderSoftware", c"(JIIILjava/nio/ByteBuffer;IJ[J)I", model3d::model3d_render_software as *mut c_void),
            method(c"editBegin", c"(J[BLjava/lang/String;Ljava/lang/String;)J", edit_begin as *mut c_void),
            method(c"editEnd", c"(J)V", edit_end as *mut c_void),
            method(c"editRecoverable", c"(J)I", edit_recoverable as *mut c_void),
            method(c"editFit", c"(J)I", edit_fit as *mut c_void),
            method(c"editRekey", c"(JLjava/lang/String;)I", edit_rekey as *mut c_void),
            method(c"editBeginJournal", c"(Ljava/lang/String;Ljava/lang/String;[B)J", edit_begin_journal as *mut c_void),
            method(c"journals", c"(Ljava/lang/String;)Ljava/lang/String;", journals as *mut c_void),
            method(c"editRecover", c"(J)I", edit_recover as *mut c_void),
            method(c"editDiscard", c"(J)I", edit_discard as *mut c_void),
            method(c"editState", c"(J[J)I", edit_state as *mut c_void),
            method(c"editDocument", c"(J)J", edit_document as *mut c_void),
            method(c"editDirty", c"(J)[B", edit_dirty as *mut c_void),
            method(c"editPageMap", c"(J)[I", edit_page_map as *mut c_void),
            method(c"setTempDir", c"(Ljava/lang/String;)I", set_temp_dir as *mut c_void),
            method(c"editUndo", c"(J)I", edit_undo as *mut c_void),
            method(c"editRedo", c"(J)I", edit_redo as *mut c_void),
            method(c"editMarkSelection", c"(JJI[F)I", edit_mark_selection as *mut c_void),
            method(c"editAddInk", c"(JI[F[I[F)I", edit_add_ink as *mut c_void),
            method(c"editAddNote", c"(JIFFLjava/lang/String;[F)I", edit_add_note as *mut c_void),
            method(c"editAddShape", c"(JIIFFFF[F)I", edit_add_shape as *mut c_void),
            method(c"editAddTextBox", c"(JIFFFFLjava/lang/String;[F)I", edit_add_text_box as *mut c_void),
            method(c"editSetTextBox", c"(JIJFFFFLjava/lang/String;[F)I", edit_set_text_box as *mut c_void),
            method(c"editAnnotPlace", c"(JIJ)I", edit_annot_place as *mut c_void),
            method(c"textBoxLayout", c"(Ljava/lang/String;FFFFF)J", text_box_layout as *mut c_void),
            method(c"textBoxLines", c"(J)[B", text_box_lines as *mut c_void),
            method(c"textBoxCarets", c"(J)[B", text_box_carets as *mut c_void),
            method(c"textBoxExtent", c"(J[F)V", text_box_extent as *mut c_void),
            method(c"textBoxDraw", c"(J[FFFFIILjava/nio/ByteBuffer;I)I", text_box_draw as *mut c_void),
            method(c"textBoxFree", c"(J)V", text_box_free as *mut c_void),
            method(c"renderHiding", c"(JIFIIIILjava/nio/ByteBuffer;IJII)I", render_hiding as *mut c_void),
            method(c"renderHidingThemed", c"(JIFIIIILjava/nio/ByteBuffer;IJIJI)I", render_hiding_themed as *mut c_void),
            method(c"editAnnots", c"(JI)J", edit_annots as *mut c_void),
            method(c"documentAnnots", c"(JI)[B", document_annots as *mut c_void),
            method(c"documentAnnotText", c"(JIII)Ljava/lang/String;", document_annot_text as *mut c_void),
            method(c"documentNoteMarkers", c"(JIFFFFF)[B", document_note_markers as *mut c_void),
            method(c"editLastAdded", c"(J[J)Z", edit_last_added as *mut c_void),
            method(c"editAnnotId", c"(JII)J", edit_annot_id as *mut c_void),
            method(c"annotsItems", c"(J)Ljava/nio/ByteBuffer;", annots_items as *mut c_void),
            method(c"annotsStrings", c"(J)Ljava/nio/ByteBuffer;", annots_strings as *mut c_void),
            method(c"annotsFree", c"(J)V", annots_free as *mut c_void),
            method(c"editHit", c"(JIFF)J", edit_hit as *mut c_void),
            method(c"editMoveAnnot", c"(JIJFFFF)I", edit_move_annot as *mut c_void),
            method(c"editRestyleAnnot", c"(JIJ[FLjava/lang/String;)I", edit_restyle_annot as *mut c_void),
            method(c"editDeleteAnnots", c"(JI[J)I", edit_delete_annots as *mut c_void),
            method(c"editSave", c"(JI[J)I", edit_save as *mut c_void),
            method(c"editSaveAs", c"(JLjava/lang/String;ILjava/lang/String;[J)I", edit_save_as as *mut c_void),
            method(c"editSaveOver", c"(JI[J)I", edit_save_over as *mut c_void),
            method(c"editReduce", c"(JILjava/lang/String;IJ[J)I", edit_reduce as *mut c_void),
            method(c"editReduceToTarget", c"(JJLjava/lang/String;IJ[J)I", edit_reduce_to_target as *mut c_void),
            method(c"editSignatures", c"(J)I", edit_signatures as *mut c_void),
            method(c"editVerifySignatures", c"(JLjava/lang/String;)Ljava/lang/String;", edit_verify_signatures as *mut c_void),
            method(c"editFormFields", c"(JI)J", edit_form_fields as *mut c_void),
            method(c"fieldsItems", c"(J)Ljava/nio/ByteBuffer;", fields_items as *mut c_void),
            method(c"fieldsOptions", c"(J)Ljava/nio/ByteBuffer;", fields_options as *mut c_void),
            method(c"fieldsStrings", c"(J)Ljava/nio/ByteBuffer;", fields_strings as *mut c_void),
            method(c"fieldsFree", c"(J)V", fields_free as *mut c_void),
            method(c"editIsCertified", c"(J)I", edit_is_certified as *mut c_void),
            method(c"editSetFieldText", c"(JJLjava/lang/String;)I", edit_set_field_text as *mut c_void),
            method(c"editSetFieldBool", c"(JJZ)I", edit_set_field_bool as *mut c_void),
            method(c"editSetFieldChoice", c"(JJ[I)I", edit_set_field_choice as *mut c_void),
            method(c"editAddSignatureInk", c"(JIFFFF[F[I[F)I", edit_add_signature_ink as *mut c_void),
            method(c"editAddSignatureText", c"(JIFFFFLjava/lang/String;Ljava/nio/ByteBuffer;[F)I", edit_add_signature_text as *mut c_void),
            method(c"editAddSignatureImage", c"(JIFFFFLjava/nio/ByteBuffer;II)I", edit_add_signature_image as *mut c_void),
            method(c"documentJavascript", c"(J)I", document_javascript as *mut c_void),
            method(c"jsBegin", c"(JZ)I", js_begin as *mut c_void),
            method(c"jsEnd", c"(J)V", js_end as *mut c_void),
            method(c"jsState", c"(J)I", js_state as *mut c_void),
            method(c"jsFire", c"(JLjava/lang/String;Ljava/lang/String;)[B", js_fire as *mut c_void),
            method(c"editPrintCopy", c"(JLjava/lang/String;)I", edit_print_copy as *mut c_void),
            method(c"submitPrepare", c"(JLjava/lang/String;Ljava/lang/String;IZ)[B", submit_prepare as *mut c_void),
            method(c"submitSend", c"(JLjava/lang/String;Ljava/lang/String;I)[B", submit_send as *mut c_void),
            method(c"scanOpen", c"(Ljava/lang/String;)J", scan_open as *mut c_void),
            method(c"scanClose", c"(J)V", scan_close as *mut c_void),
            method(c"scanDiscard", c"(J)I", scan_discard as *mut c_void),
            method(c"scanPageCount", c"(J)I", scan_page_count as *mut c_void),
            method(c"scanPage", c"(JI)[B", scan_page as *mut c_void),
            method(c"scanAdd", c"(J[B[FII)I", scan_add as *mut c_void),
            method(c"scanAttachBurst", c"(JIJ)I", scan_attach_burst as *mut c_void),
            method(c"scanThumbOverText", c"(JI)I", scan_thumb_over_text as *mut c_void),
            method(c"scanFillMargin", c"(JI[BII)F", scan_fill_margin as *mut c_void),
            method(c"scanClearMargin", c"(JI)I", scan_clear_margin as *mut c_void),
            method(c"scanSet", c"(JI[FII)I", scan_set as *mut c_void),
            method(c"scanMove", c"(JII)I", scan_move as *mut c_void),
            method(c"scanDelete", c"(JI)I", scan_delete as *mut c_void),
            method(c"scanSetTarget", c"(JLjava/lang/String;)I", scan_set_target as *mut c_void),
            method(c"scanTarget", c"(J)Ljava/lang/String;", scan_target as *mut c_void),
            method(c"scanPhotoPath", c"(JI)Ljava/lang/String;", scan_photo_path as *mut c_void),
            method(c"scanProcess", c"(JIJ)[B", scan_process as *mut c_void),
            method(c"scanPreview", c"(JIIILjava/nio/ByteBuffer;II[I)I", scan_preview as *mut c_void),
            method(c"scanRecognize", c"(JILjava/lang/String;J)I", scan_recognize as *mut c_void),
            method(c"scanWritePdf", c"(JLjava/lang/String;IJ)I", scan_write_pdf as *mut c_void),
            method(c"editInsertScan", c"(JJI)I", edit_insert_scan as *mut c_void),
            method(c"detectorNew", c"()J", detector_new as *mut c_void),
            method(c"detectorFree", c"(J)V", detector_free as *mut c_void),
            method(c"detectorReset", c"(J)V", detector_reset as *mut c_void),
            method(c"detectorTaken", c"(J)V", detector_taken as *mut c_void),
            method(c"detectorLook", c"(JLjava/nio/ByteBuffer;IIII[F)I", detector_look as *mut c_void),
            method(c"detectorLookYuv", c"(JLjava/nio/ByteBuffer;IIILjava/nio/ByteBuffer;Ljava/nio/ByteBuffer;III[F)I", detector_look_yuv as *mut c_void),
            method(c"ocrModelCount", c"()I", ocr_model_count as *mut c_void),
            method(c"ocrModel", c"(I)[Ljava/lang/String;", ocr_model as *mut c_void),
            method(c"ocrCheckModel", c"(ILjava/lang/String;)I", ocr_check_model as *mut c_void),
            method(c"ocrSetModels", c"(Ljava/lang/String;)I", ocr_set_models as *mut c_void),
            method(c"editTextRuns", c"(JIFFFF)J", edit_text_runs as *mut c_void),
            method(c"runsItems", c"(J)Ljava/nio/ByteBuffer;", runs_items as *mut c_void),
            method(c"runsStrings", c"(J)Ljava/nio/ByteBuffer;", runs_strings as *mut c_void),
            method(c"runsFree", c"(J)V", runs_free as *mut c_void),
            method(c"editSetText", c"(JIILjava/lang/String;)[B", edit_set_text as *mut c_void),
            method(c"editReplace", c"(JLjava/lang/String;IIIILjava/lang/String;)[I", edit_replace as *mut c_void),
            method(c"editTextBlocks", c"(JI[F)J", edit_text_blocks as *mut c_void),
            method(c"textBlocksItems", c"(J)Ljava/nio/ByteBuffer;", text_blocks_items as *mut c_void),
            method(c"textBlocksLines", c"(J)Ljava/nio/ByteBuffer;", text_blocks_lines as *mut c_void),
            method(c"textBlocksStrings", c"(J)Ljava/nio/ByteBuffer;", text_blocks_strings as *mut c_void),
            method(c"textBlocksFree", c"(J)V", text_blocks_free as *mut c_void),
            method(c"paragraphOpen", c"(JI[FF)J", paragraph_open as *mut c_void),
            method(c"paragraphText", c"(J)Ljava/lang/String;", paragraph_text as *mut c_void),
            method(c"paragraphPreview", c"(JLjava/lang/String;)[B", paragraph_preview as *mut c_void),
            method(c"paragraphPreviewFit", c"(JLjava/lang/String;F)[B", paragraph_preview_fit as *mut c_void),
            method(c"paragraphOpenRun", c"(JIIF)J", paragraph_open_run as *mut c_void),
            method(c"paragraphCarets", c"(J)Ljava/nio/ByteBuffer;", paragraph_carets as *mut c_void),
            method(c"paragraphDraw", c"(JFFFIILjava/nio/ByteBuffer;II)I", paragraph_draw as *mut c_void),
            method(c"paragraphDrawThemed", c"(JFFFIILjava/nio/ByteBuffer;IIJ)I", paragraph_draw_themed as *mut c_void),
            method(c"paragraphFit", c"(JLjava/lang/String;)[B", paragraph_fit as *mut c_void),
            method(c"paragraphFree", c"(J)V", paragraph_free as *mut c_void),
            method(c"editSetParagraph", c"(JI[FLjava/lang/String;IF)[B", edit_set_paragraph as *mut c_void),
            method(c"editCloseUp", c"(J)I", edit_close_up as *mut c_void),
            method(c"editPageImages", c"(JI)[B", edit_page_images as *mut c_void),
            method(c"editImageAt", c"(JIFF)I", edit_image_at as *mut c_void),
            method(c"editMoveImage", c"(JIIFFFF)I", edit_move_image as *mut c_void),
            method(c"editDeleteImage", c"(JII)I", edit_delete_image as *mut c_void),
            method(c"editAddImage", c"(JIFFFFLjava/nio/ByteBuffer;)I", edit_add_image as *mut c_void),
            method(c"editRotatePages", c"(J[II)I", edit_rotate_pages as *mut c_void),
            method(c"editSetPages", c"(J[I)I", edit_set_pages as *mut c_void),
            method(c"editExtractPages", c"(J[ILjava/lang/String;I)I", edit_extract_pages as *mut c_void),
            method(c"editAddStamp", c"(J[ILjava/lang/String;I[F)I", edit_add_stamp as *mut c_void),
            method(c"editInsertBlankPage", c"(JIFF)I", edit_insert_blank_page as *mut c_void),
            method(c"editInsertFile", c"(JLjava/lang/String;I[BI)I", edit_insert_file as *mut c_void),
            method(c"stampsOpen", c"(Ljava/lang/String;)J", stamps_open as *mut c_void),
            method(c"stampsFree", c"(J)V", stamps_free as *mut c_void),
            method(c"stampsCount", c"(J)I", stamps_count as *mut c_void),
            method(c"stampsId", c"(JI)Ljava/lang/String;", stamps_id as *mut c_void),
            method(c"stampsLabel", c"(JI)Ljava/lang/String;", stamps_label as *mut c_void),
            method(c"stampsKind", c"(JI)I", stamps_kind as *mut c_void),
            method(c"stampsName", c"(J)Ljava/lang/String;", stamps_name as *mut c_void),
            method(c"stampsSetName", c"(JLjava/lang/String;)I", stamps_set_name as *mut c_void),
            method(c"stampsAddWords", c"(JLjava/lang/String;Ljava/lang/String;[FI)I", stamps_add_words as *mut c_void),
            method(c"stampsAddImage", c"(JLjava/lang/String;Ljava/nio/ByteBuffer;ZF)I", stamps_add_image as *mut c_void),
            method(c"stampsRemove", c"(JLjava/lang/String;)I", stamps_remove as *mut c_void),
            method(c"stampsExport", c"(JLjava/lang/String;)I", stamps_export as *mut c_void),
            method(c"stampsImport", c"(JLjava/lang/String;)I", stamps_import as *mut c_void),
            method(c"stampsRender", c"(JLjava/lang/String;[Ljava/lang/String;IILjava/nio/ByteBuffer;I[I)I", stamps_render as *mut c_void),
            method(c"stampsAddPlaced", c"(JJIJLjava/lang/String;)I", stamps_add_placed as *mut c_void),
            method(c"editPlaceStamp", c"(JJLjava/lang/String;[Ljava/lang/String;IFFFF)I", edit_place_stamp as *mut c_void),
            method(c"editTurnStamp", c"(JIJF)I", edit_turn_stamp as *mut c_void),
            method(c"editStampOpacity", c"(JIJF)I", edit_stamp_opacity as *mut c_void),
            method(c"editStampInfo", c"(JIJ[F)Z", edit_stamp_info as *mut c_void),
        ];
        #[cfg(target_os = "android")]
        let methods = {
            let mut m = methods.to_vec();
            m.push(method(c"renderBitmap", c"(JIFIIIILandroid/graphics/Bitmap;JI)I", render_bitmap as *mut c_void));
            m.push(method(c"renderBitmapThemed", c"(JIFIIIILandroid/graphics/Bitmap;JIJ)I", render_bitmap_themed as *mut c_void));
            m
        };
        if (**env).RegisterNatives.unwrap()(env, class, methods.as_ptr(), methods.len() as jint) != JNI_OK {
            return JNI_ERR;
        }
        JNI_VERSION_1_6
    })
}
