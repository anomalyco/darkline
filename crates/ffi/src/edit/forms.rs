//! Forms and signatures through an edit session: the desktop's form filling (reader-ops'
//! `forms`: values with fresh appearances, a certification's `/Perms /DocMDP` kept, its level for
//! the same warning the desktop shows) and its visual signatures (`sign`: drawn, typed or an image
//! with its paper taken out, placed as a stamp), each a step to undo, journaled, reported as a
//! change with what it redrew. A signature placed is an annotation of kind READER_MARKUP_SIGNATURE:
//! hit-tested, moved, resized and deleted with the annotation calls.

use super::*;
use reader_ops::edit::certificate;
use reader_ops::edit::forms::{self as fm, Kind, Value};
use reader_ops::edit::sign;

/// Form field kinds (`ReaderField::kind`). OTHER: a push button, which isn't filled.
pub const READER_FIELD_OTHER: u32 = 0;
pub const READER_FIELD_TEXT: u32 = 1;
pub const READER_FIELD_CHECKBOX: u32 = 2;
pub const READER_FIELD_RADIO: u32 = 3;
/// A combo box (READER_FIELD_COMBO) or a list box.
pub const READER_FIELD_CHOICE: u32 = 4;
/// A signature field: where a signature goes (place one in its rectangle).
pub const READER_FIELD_SIGNATURE: u32 = 5;

/// Field flags (`ReaderField::flags`).
pub const READER_FIELD_READ_ONLY: u32 = 1;
pub const READER_FIELD_MULTILINE: u32 = 2;
pub const READER_FIELD_PASSWORD: u32 = 4;
/// Text in `max_len` evenly spaced cells.
pub const READER_FIELD_COMB: u32 = 8;
pub const READER_FIELD_COMBO: u32 = 16;
/// A combo box that takes text of its own besides its options.
pub const READER_FIELD_EDITABLE: u32 = 32;
pub const READER_FIELD_MULTI_SELECT: u32 = 64;
/// The field's `/Ff` required bit: a value must be there before the form is submitted.
pub const READER_FIELD_REQUIRED: u32 = 1 << 13;
/// A push button (`/Ff` bit 17): it takes no value; a tap runs its action.
pub const READER_FIELD_PUSHBUTTON: u32 = 1 << 7;
/// The widget isn't drawn (`/F` `Hidden`).
pub const READER_FIELD_HIDDEN: u32 = 1 << 14;
/// The widget isn't shown on screen (`/F` `NoView`), though it prints.
pub const READER_FIELD_NO_VIEW: u32 = 1 << 15;
/// The widget doesn't print (`/F` without `Print`).
pub const READER_FIELD_NO_PRINT: u32 = 1 << 16;
/// The widget has an action (`/A`) or additional actions (`/AA`).
pub const READER_FIELD_HAS_ACTION: u32 = 1 << 8;
/// Its `/AA /K` (a keystroke script).
pub const READER_FIELD_JS_KEYSTROKE: u32 = 1 << 9;
/// Its `/AA /V` (a validation script).
pub const READER_FIELD_JS_VALIDATE: u32 = 1 << 10;
/// Its `/AA /C` (a calculation script).
pub const READER_FIELD_JS_CALCULATE: u32 = 1 << 11;
/// Its `/AA /F` (a formatting script).
pub const READER_FIELD_JS_FORMAT: u32 = 1 << 12;

/// A form field's widget on a page: the field's id (reader_edit_set_field_text and _choice take
/// it) and this widget's (reader_edit_set_field_bool takes it: a radio button is a widget of its
/// group's field), its READER_FIELD_* kind and flags, `max_len` characters (0: no limit), its
/// rectangle (page space), `checked` (a check box or radio button that is on), and strings at
/// offsets into the fields' string bytes: its full name, its label for people (`/TU`; may be
/// empty) and a text field's value. A choice field's options are `option_count` records from
/// `first_option`. A text field's look, to type over it in place (else zero): its text's size in
/// points (`font_size`; 0: fitted to the box), alignment (`align`: 0 left, 1 centred, 2 right),
/// colour (`color`, RGB 0..1) and turn on the page as shown (`turn`: 0, 90, 180 or 270 degrees
/// clockwise; 0 is upright). Its flags also say whether it must be filled (REQUIRED), is a push
/// button (PUSHBUTTON), is hidden, not shown or not printed (HIDDEN, NO_VIEW, NO_PRINT), has an
/// action (HAS_ACTION), or carries a keystroke, validation, calculation or formatting script
/// (JS_KEYSTROKE, JS_VALIDATE, JS_CALCULATE, JS_FORMAT): route its events through reader_js_fire.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderField {
    pub id: u64,
    pub widget: u64,
    pub kind: u32,
    pub flags: u32,
    pub max_len: u32,
    pub checked: u32,
    pub rect: ReaderRect,
    pub name_offset: u32,
    pub name_len: u32,
    pub label_offset: u32,
    pub label_len: u32,
    pub value_offset: u32,
    pub value_len: u32,
    pub first_option: u32,
    pub option_count: u32,
    pub font_size: f32,
    pub align: u32,
    pub color: [f32; 3],
    pub turn: u32,
}

// The apps read this record's bytes at its layout's offsets (Android's Edit.kt: FIELD = 104): the
// flags above say more without taking a byte of it.
const _: () = assert!(std::mem::size_of::<ReaderField>() == 104);

/// A choice field's option: the value it exports and the text it shows (offsets into the fields'
/// string bytes), and whether it's chosen.
#[repr(C)]
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct ReaderFieldOption {
    pub export_offset: u32,
    pub export_len: u32,
    pub text_offset: u32,
    pub text_len: u32,
    pub selected: u32,
}

/// A page's form fields. Opaque.
pub struct ReaderFields {
    items: Vec<ReaderField>,
    options: Vec<ReaderFieldOption>,
    strings: Vec<u8>,
}

fn field_of(s: &Session, id: u64) -> Result<fm::FormField, Fail> {
    s.fields().iter().find(|f| id_of(f.field) == id).cloned().ok_or_else(|| bad(&format!("no form field {id}")))
}

/// Page `page`'s form fields as filled now, a record per widget (free them with
/// reader_fields_free).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_form_fields(edit: *const ReaderEdit, page: u32, fields: *mut *mut ReaderFields) -> ReaderStatus {
    call(|| unsafe {
        let made = session(edit, std::ptr::null_mut(), |s| {
            let page = s.page(page)?;
            let (mut items, mut options, mut strings) = (Vec::new(), Vec::new(), Vec::<u8>::new());
            let mut put = |t: &str| {
                let at = (strings.len() as u32, t.len() as u32);
                strings.extend_from_slice(t.as_bytes());
                at
            };
            let all = s.fields();
            for f in all.iter() {
                let (kind, flags, max_len) = match &f.kind {
                    Kind::Text { multiline, password, comb } => {
                        (READER_FIELD_TEXT, if *multiline { READER_FIELD_MULTILINE } else { 0 } | if *password { READER_FIELD_PASSWORD } else { 0 } | if *comb { READER_FIELD_COMB } else { 0 }, f.max_len.unwrap_or(0) as u32)
                    }
                    Kind::Check => (READER_FIELD_CHECKBOX, 0, 0),
                    Kind::Radio => (READER_FIELD_RADIO, 0, 0),
                    Kind::Combo { editable } => (READER_FIELD_CHOICE, READER_FIELD_COMBO | if *editable { READER_FIELD_EDITABLE } else { 0 }, 0),
                    Kind::List { multi } => (READER_FIELD_CHOICE, if *multi { READER_FIELD_MULTI_SELECT } else { 0 }, 0),
                    Kind::Signature => (READER_FIELD_SIGNATURE, 0, 0),
                    Kind::PushButton => (READER_FIELD_OTHER, READER_FIELD_PUSHBUTTON, 0),
                    Kind::Unknown => (READER_FIELD_OTHER, 0, 0),
                };
                // The scripts its `/AA` carries, inherited like every other field attribute. A
                // merged field and widget dictionary holds them on the field itself.
                let script = |trigger: &str, bit: u32| if f.actions.iter().any(|(k, _)| k == trigger) { bit } else { 0 };
                for w in f.widgets.iter().filter(|w| w.page == Some(page)) {
                    let mut flags = flags;
                    // A widget can be locked on its own (/Ff bit 1 on its dictionary) while the
                    // rest of its field isn't: each record says whether this one takes input.
                    if f.read_only || w.read_only {
                        flags |= READER_FIELD_READ_ONLY;
                    }
                    if f.required {
                        flags |= READER_FIELD_REQUIRED;
                    }
                    if w.annot_flags & fm::F_HIDDEN != 0 {
                        flags |= READER_FIELD_HIDDEN;
                    }
                    if w.annot_flags & fm::F_NO_VIEW != 0 {
                        flags |= READER_FIELD_NO_VIEW;
                    }
                    if w.annot_flags & fm::F_PRINT == 0 {
                        flags |= READER_FIELD_NO_PRINT;
                    }
                    if !f.actions.is_empty() || s.doc.get_dict(w.annot).is_some_and(|d| d.has(b"A") || d.has(b"AA")) {
                        flags |= READER_FIELD_HAS_ACTION;
                    }
                    flags |= script("K", READER_FIELD_JS_KEYSTROKE);
                    flags |= script("V", READER_FIELD_JS_VALIDATE);
                    flags |= script("C", READER_FIELD_JS_CALCULATE);
                    flags |= script("F", READER_FIELD_JS_FORMAT);
                    let (name_offset, name_len) = put(&f.name);
                    let (label_offset, label_len) = put(f.label.as_deref().unwrap_or(""));
                    let text = match &f.value {
                        Value::Text(t) => t.clone(),
                        Value::Choice(c) if c.len() == 1 && flags & READER_FIELD_EDITABLE != 0 => c[0].clone(),
                        _ => String::new(),
                    };
                    let (value_offset, value_len) = put(&text);
                    let checked = matches!((&f.value, &w.on), (Value::On(Some(v)), Some(on)) if v == on) as u32;
                    let first_option = options.len() as u32;
                    for (export, shown) in &f.options {
                        let selected = matches!(&f.value, Value::Choice(c) if c.contains(export)) as u32;
                        let ((export_offset, export_len), (text_offset, text_len)) = (put(export), put(shown));
                        options.push(ReaderFieldOption { export_offset, export_len, text_offset, text_len, selected });
                    }
                    let r = w.rect;
                    let look = (kind == READER_FIELD_TEXT).then(|| fm::text_look(&s.doc, w));
                    items.push(ReaderField {
                        id: id_of(f.field),
                        widget: id_of(w.annot),
                        kind,
                        flags,
                        max_len,
                        checked,
                        rect: ReaderRect { x0: r[0] as f32, y0: r[1] as f32, x1: r[2] as f32, y1: r[3] as f32 },
                        name_offset,
                        name_len,
                        label_offset,
                        label_len,
                        value_offset,
                        value_len,
                        first_option,
                        option_count: f.options.len() as u32,
                        font_size: look.map_or(0.0, |l| l.size as f32),
                        align: look.map_or(0, |l| l.align as u32),
                        color: look.map_or([0.0; 3], |l| l.color.map(|c| c as f32)),
                        turn: look.map_or(0, |l| l.turn as u32),
                    });
                }
            }
            Ok(ReaderFields { items, options, strings })
        })?;
        out(fields, Box::into_raw(Box::new(made)))
    })
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_fields_items(fields: *const ReaderFields, count: *mut usize) -> *const ReaderField {
    get(std::ptr::null(), || unsafe { fields.as_ref() }.map_or(std::ptr::null(), |f| unsafe { slice_out(&f.items, count) }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_fields_options(fields: *const ReaderFields, count: *mut usize) -> *const ReaderFieldOption {
    get(std::ptr::null(), || unsafe { fields.as_ref() }.map_or(std::ptr::null(), |f| unsafe { slice_out(&f.options, count) }))
}

/// The bytes the fields' and options' strings are offsets into.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_fields_strings(fields: *const ReaderFields, len: *mut usize) -> *const u8 {
    get(std::ptr::null(), || unsafe { fields.as_ref() }.map_or(std::ptr::null(), |f| unsafe { slice_out(&f.strings, len) }))
}

#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_fields_free(fields: *mut ReaderFields) {
    if !fields.is_null() {
        // SAFETY: from reader_edit_form_fields, freed once.
        drop(unsafe { Box::from_raw(fields) });
    }
}

/// The document's certification (`/Perms /DocMDP`), as the desktop reads it: 0 when it isn't
/// certified, else its level: 1, no changes (filling breaks the certification: say so, as the
/// desktop does, before the first value), 2 filling and signing allowed, 3 annotating too. Filling
/// keeps the certification in the file (an incremental save, appended after it).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_is_certified(edit: *const ReaderEdit) -> u32 {
    let mut level = 0;
    let _ = call(|| unsafe {
        session(edit, std::ptr::null_mut(), |s| {
            level = fm::certification(&s.doc).map_or(0, u32::from);
            Ok(())
        })
    });
    level
}

/// How many digital signatures the document has (`EditDoc::signatures`, as the save policy counts
/// them): 0 when it isn't signed. A save appends an update to keep them, so a rewrite (Reduce file
/// size) removes them: the apps say so before it, as the desktop does.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_signatures(edit: *const ReaderEdit) -> u32 {
    let mut n = 0;
    let _ = call(|| unsafe {
        session(edit, std::ptr::null_mut(), |s| {
            n = s.doc.signatures() as u32;
            Ok(())
        })
    });
    n
}

/// Verify the saved document's digital signatures offline and write a JSON array of
/// `SignatureReport` objects (including any eIDAS `qualification`) into `json` (free with
/// `reader_string_free`). When `eutl_dir` is non-null and non-empty, loads a verified local
/// EU Trusted List cache (`eutl-v1.bin` or signed `eu-lotl.xml` bundle) from that directory;
/// never performs network requests.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_verify_signatures(
    edit: *const ReaderEdit,
    eutl_dir: *const c_char,
    json: *mut *mut ReaderString,
) -> ReaderStatus {
    call(|| unsafe {
        let dir = text_arg(eutl_dir, "the EUTL folder")?.filter(|d| !d.is_empty());
        let eutl = match dir {
            Some(dir) => {
                let path = std::path::Path::new(dir);
                let cache_file = path.join(certificate::eutl::CACHE_FILE);
                let store = if cache_file.exists() {
                    certificate::eutl::cached_open(&cache_file).map_err(|e| Fail(ReaderStatus::Io, e))?
                } else {
                    std::sync::Arc::new(certificate::eutl::EutlStore::load_dir(path, None).map_err(|e| Fail(ReaderStatus::Io, e))?)
                };
                Some(store)
            }
            None => None,
        };
        let trust = certificate::Trust::new(None, None).map_err(|e| Fail(ReaderStatus::Io, e.to_string()))?.with_eutl(eutl);
        session(edit, std::ptr::null_mut(), |s| {
            let reports = certificate::verify(&s.doc, &trust).map_err(Fail::from)?;
            let utf8 = serde_json::to_vec(&reports).map_err(|e| Fail(ReaderStatus::Internal, e.to_string()))?;
            out(json, Box::into_raw(Box::new(ReaderString { utf8 })))
        })
    })
}

/// The size in points text widget `widget` shows `text` (UTF-8) at, as its appearance sets it: its
/// field's /DA size, else fitted to the box (the core's `forms::text_size`). What to type over the
/// field at, so the text keeps its size as it's committed; 0 when there's no such text widget.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_field_text_size(edit: *const ReaderEdit, widget: u64, text: *const c_char) -> f32 {
    let mut size = 0.0;
    let _ = call(|| unsafe {
        let t = self::text(text)?.unwrap_or_default();
        session(edit, std::ptr::null_mut(), |s| {
            let all = s.fields();
            if let Some((f, w)) = all.iter().find_map(|f| f.widgets.iter().find(|w| id_of(w.annot) == widget).map(|w| (f, w)))
                && matches!(f.kind, Kind::Text { .. })
            {
                size = fm::text_size(&s.doc, f, w, &t) as f32;
            }
            Ok(())
        })
    });
    size
}

unsafe fn set(edit: *mut ReaderEdit, state: *mut ReaderEditState, f: impl FnOnce(&Session) -> Result<(Ref, Value), Fail>) -> Result<(), Fail> {
    unsafe {
        session(edit, state, |s| {
            let v = f(s)?;
            s.apply(vec![Op::SetFields { values: vec![v] }])
        })
    }
}

/// Fill text field `field` with `text` (UTF-8), or an editable combo box with text of its own.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_set_field_text(edit: *mut ReaderEdit, field: u64, text: *const c_char, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let t = self::text(text)?.unwrap_or_default();
        set(edit, state, |s| {
            let f = field_of(s, field)?;
            let v = match f.kind {
                Kind::Text { .. } => Value::Text(t),
                Kind::Combo { editable: true } => Value::Choice(vec![t]),
                _ => return Err(bad(&format!("{} doesn't take text", f.name))),
            };
            Ok((f.field, v))
        })
    })
}

/// Turn the check box or radio button `widget` (ReaderField::widget) on (`on` 1: a radio group's
/// other buttons go off) or off.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_set_field_bool(edit: *mut ReaderEdit, widget: u64, on: u32, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        set(edit, state, |s| {
            let f = s.fields().iter().find(|f| f.widgets.iter().any(|w| id_of(w.annot) == widget)).cloned().ok_or_else(|| bad(&format!("no form widget {widget}")))?;
            if !matches!(f.kind, Kind::Check | Kind::Radio) {
                return Err(bad(&format!("{} isn't a check box or a radio button", f.name)));
            }
            let w = f.widgets.iter().find(|w| id_of(w.annot) == widget).expect("found above");
            if w.read_only {
                return Err(bad(&format!("{} is read-only", f.name)));
            }
            let v = if on != 0 { Value::On(Some(w.on.clone().ok_or_else(|| bad("that widget has no on state"))?)) } else { Value::On(None) };
            Ok((f.field, v))
        })
    })
}

/// Choose options `indices` (`count` of them; 0 clears it) of choice field `field`: one for a
/// combo box or a list box, several for a multiple-selection list.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_set_field_choice(edit: *mut ReaderEdit, field: u64, indices: *const u32, count: usize, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        if count > 0 && indices.is_null() || count > 1 << 16 {
            return Err(bad("no options"));
        }
        // SAFETY: `count` indices at `indices`, the caller's.
        let idx: Vec<u32> = if count == 0 { Vec::new() } else { std::slice::from_raw_parts(indices, count).to_vec() };
        set(edit, state, |s| {
            let f = field_of(s, field)?;
            let multi = match f.kind {
                Kind::Combo { .. } => false,
                Kind::List { multi } => multi,
                _ => return Err(bad(&format!("{} isn't a choice", f.name))),
            };
            if idx.len() > 1 && !multi {
                return Err(bad(&format!("{} takes one option", f.name)));
            }
            let chosen = idx.iter().map(|&i| f.options.get(i as usize).map(|o| o.0.clone()).ok_or_else(|| bad(&format!("{} has no option {i}", f.name)))).collect::<Result<Vec<_>, _>>()?;
            Ok((f.field, Value::Choice(chosen)))
        })
    })
}

/// `sig` placed on page `page` in `rect`: as large as fits at its own aspect, centred.
fn place(s: &mut Session, page: u32, rect: ReaderRect, sig: sign::Signature) -> Result<(), Fail> {
    let page = s.page(page)?;
    finite(&[rect.x0, rect.y0, rect.x1, rect.y1])?;
    let r = [rect.x0.min(rect.x1) as f64, rect.y0.min(rect.y1) as f64, rect.x0.max(rect.x1) as f64, rect.y0.max(rect.y1) as f64];
    let (w, h) = (r[2] - r[0], r[3] - r[1]);
    if !(w >= 1.0 && h >= 1.0) {
        return Err(bad("a signature needs a rectangle of some size"));
    }
    let k = (w / sig.size[0] as f64).min(h / sig.size[1] as f64);
    let (sw, sh) = (sig.size[0] as f64 * k, sig.size[1] as f64 * k);
    let (x, y) = (r[0] + (w - sw) / 2.0, r[1] + (h - sh) / 2.0);
    let (id, date) = annots::stamp();
    s.apply(vec![Op::AddSignature { page, rect: [x, y, x + sw, y + sh], sig, id, date }])
}

/// Place a drawn signature on page `page` in `rect` (as large as fits, its aspect kept):
/// `strokes` strokes, stroke i the next `stroke_lengths[i]` of `points`, in the pad's own
/// coordinates (only their shape counts; pressures aside), drawn at the style's width in its
/// colour (the desktop's Draw).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_add_signature_ink(edit: *mut ReaderEdit, page: u32, rect: ReaderRect, points: *const ReaderInkPoint, stroke_lengths: *const u32, strokes: usize, style: *const ReaderMarkupStyle, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let st = styled(style)?;
        if strokes == 0 || strokes > 1 << 16 || stroke_lengths.is_null() || points.is_null() {
            return Err(bad("no strokes"));
        }
        // SAFETY: `strokes` lengths at `stroke_lengths`, then the points they add up to.
        let lens = std::slice::from_raw_parts(stroke_lengths, strokes);
        let total = lens.iter().try_fold(0usize, |a, &n| a.checked_add(n as usize)).filter(|&t| t > 0 && t <= 1 << 22).ok_or_else(|| bad("the strokes' lengths are out of range"))?;
        let pts = std::slice::from_raw_parts(points, total);
        finite(&pts.iter().flat_map(|p| [p.x, p.y]).collect::<Vec<_>>())?;
        let mut at = 0;
        let lines: Vec<Vec<[f32; 2]>> = lens
            .iter()
            .map(|&n| {
                let s = pts[at..at + n as usize].iter().map(|p| [p.x, p.y]).collect();
                at += n as usize;
                s
            })
            .collect();
        let sig = sign::drawn(&lines, st.width, st.color)?;
        session(edit, state, |s| place(s, page, rect, sig))
    })
}

/// Place a typed signature on page `page` in `rect`: `text` (UTF-8) set in the font of
/// `font_len` bytes at `font` (TrueType or OpenType, a script face the app ships; letters it
/// lacks in a font of the device's that has them), as outlines in the style's colour (the
/// desktop's Type).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_add_signature_text(edit: *mut ReaderEdit, page: u32, rect: ReaderRect, text: *const c_char, font: *const u8, font_len: usize, style: *const ReaderMarkupStyle, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        let st = styled(style)?;
        let t = self::text(text)?.ok_or_else(|| bad("no text"))?;
        if font.is_null() || font_len == 0 {
            return Err(bad("no font"));
        }
        // SAFETY: `font_len` bytes at `font`, the caller's, read during the call.
        let sig = sign::typed(&t, std::slice::from_raw_parts(font, font_len), st.color)?;
        session(edit, state, |s| place(s, page, rect, sig))
    })
}

/// Place a signature from an image on page `page` in `rect`, its paper taken out (the desktop's
/// Image): with `width` 0, `len` bytes of a PNG or JPEG file; else `width` × `height` RGBA pixels,
/// 8 bits a channel, straight alpha, rows packed (`len` = width × height × 4).
#[unsafe(no_mangle)]
pub unsafe extern "C" fn reader_edit_add_signature_image(edit: *mut ReaderEdit, page: u32, rect: ReaderRect, data: *const u8, len: usize, width: u32, height: u32, state: *mut ReaderEditState) -> ReaderStatus {
    call(|| unsafe {
        if data.is_null() || len == 0 || len > 1 << 28 {
            return Err(bad("no image"));
        }
        // SAFETY: `len` bytes at `data`, the caller's, read during the call.
        let bytes = std::slice::from_raw_parts(data, len);
        let file = if width == 0 {
            bytes.to_vec()
        } else {
            if height == 0 || width > 1 << 14 || height > 1 << 14 || (width as usize) * (height as usize) * 4 != len {
                return Err(bad("the pixels don't fill width x height x 4 bytes"));
            }
            let mut png = Vec::new();
            let mut e = png::Encoder::new(&mut png, width, height);
            e.set_color(png::ColorType::Rgba);
            e.set_depth(png::BitDepth::Eight);
            let mut w = e.write_header().map_err(|e| bad(&format!("the image: {e}")))?;
            w.write_image_data(bytes).map_err(|e| bad(&format!("the image: {e}")))?;
            drop(w);
            png
        };
        let sig = sign::image("signature", &file)?;
        session(edit, state, |s| place(s, page, rect, sig))
    })
}
