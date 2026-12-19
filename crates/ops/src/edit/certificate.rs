//! An approval signature belongs to one revision, never to the undo log. Sign a
//! snapshot of the current edits, leaving both the original and the session alone.

use super::{EditDoc, PageGeom, SaveMode, SaveOptions, SaveReport, annots, catalog_of, forms, pages, put_sub, rect_obj, sign, sub_dict};
use crate::pdf::{Dict, Obj, Ref, durable};
use crate::util::{Bytes, encode_text, invalid};
use reader_core::{Error, ErrorKind, Result};
pub use reader_sign::{CertificateInfo, Identity, NoIdentities, Source, TimestampServer, Token, Trust, Verification, tokens};
use std::{
    collections::{HashMap, HashSet},
    io::{Seek, SeekFrom, Write},
    path::Path,
};

mod appearance;

mod verify;
pub use verify::{SignatureReport, has_signatures, verify};

#[derive(Clone)]
pub enum Placement {
    Invisible,
    New { page: usize, rect: [f64; 4] },
    Field(String),
}

pub struct Options<'a> {
    pub identity: &'a Identity,
    pub pin: Option<&'a str>,
    pub timestamp: Option<&'a TimestampServer>,
    pub placement: Placement,
    pub appearance: Option<&'a sign::Signature>,
    pub reason: &'a str,
    pub location: &'a str,
    pub contact: &'a str,
    /// Draw the signer, signing time, reason and location. Contact stays in the dictionary.
    pub show_details: bool,
}

pub fn unsigned_fields(doc: &EditDoc) -> Vec<String> {
    let fields = forms::fields(doc);
    unsigned_indices(doc, &fields).into_iter().map(|i| fields[i].name.clone()).collect()
}

/// Check field locks once when loading a form or changing its revision. A field can
/// accept an invisible signature without offering an on-page target.
pub fn fields_with_signatures(doc: &EditDoc) -> Vec<forms::FormField> {
    let mut fields = forms::fields(doc);
    for field in &mut fields {
        if field.kind == forms::Kind::Signature && has_value(doc, field) {
            for widget in &mut field.widgets {
                widget.signed = visible_widget(doc, widget);
            }
        }
    }
    for i in unsigned_indices(doc, &fields) {
        for widget in &mut fields[i].widgets {
            widget.signable = visible_widget(doc, widget);
        }
    }
    fields
}

fn unsigned_indices(doc: &EditDoc, fields: &[forms::FormField]) -> Vec<usize> {
    if !fields.iter().any(|f| f.kind == forms::Kind::Signature)
        || doc.st.images_changed
        || doc.st.text_changed
        || !doc.decide(&SaveOptions { mode: SaveMode::Incremental, ..Default::default() }).0
        || check_pending(doc).is_err()
        || doc.catalog().and_then(|c| doc.dget(&c, b"AcroForm")).is_some_and(|af| af.as_dict().is_some_and(|a| a.has(b"XFA")))
    {
        return vec![];
    }
    let Ok(locks) = field_locks(doc, fields, false) else { return vec![] };
    let uses = widget_uses(fields);
    let mut counts = HashMap::new();
    for f in fields {
        *counts.entry(f.name.as_str()).or_insert(0) += 1;
    }
    fields
        .iter()
        .enumerate()
        .filter(|(_, f)| {
            counts[f.name.as_str()] == 1 && available(doc, f, &uses) && !has_requirements(doc, f) && !locks.iter().any(|l| l.locks(&f.name))
        })
        .map(|(i, _)| i)
        .collect()
}

fn widget_uses(fields: &[forms::FormField]) -> HashMap<Ref, usize> {
    let mut uses = HashMap::new();
    for w in fields.iter().flat_map(|f| &f.widgets) {
        *uses.entry(w.annot).or_default() += 1;
    }
    uses
}

fn has_value(doc: &EditDoc, f: &forms::FormField) -> bool {
    forms::inherited(doc, f.field, b"V").is_some_and(|v| !matches!(v, Obj::Null))
}

fn available(doc: &EditDoc, f: &forms::FormField, uses: &HashMap<Ref, usize>) -> bool {
    if f.kind != forms::Kind::Signature || f.read_only || has_value(doc, f) {
        return false;
    }
    // Even an invisible signature replaces every widget's appearance. A malformed
    // /Kids array must never let it erase another field's ink or an unrelated annotation.
    f.widgets.iter().all(|w| {
        if w.read_only || uses.get(&w.annot) != Some(&1) {
            return false;
        }
        if w.annot == f.field {
            return true;
        }
        let Some(Obj::Dict(child)) = doc.get(w.annot) else { return false };
        child.name(b"Subtype") == Some(b"Widget")
            && child.get(b"Parent").and_then(Obj::as_ref) == Some(f.field)
            && child.get(b"V").is_none_or(|v| matches!(v, Obj::Null))
    })
}

fn has_requirements(doc: &EditDoc, f: &forms::FormField) -> bool {
    [b"SV".as_slice(), b"Lock"].iter().any(|key| forms::inherited(doc, f.field, key).is_some_and(|v| !matches!(v, Obj::Null)))
}

// An incremental save writes every pending change. Checking just the selected
// signature field cannot establish that unrelated edits respect earlier locks.
pub(super) fn check_pending(doc: &EditDoc) -> Result<()> {
    if (!doc.st.objs.is_empty() || doc.st.info.is_some())
        && let Some(base) = doc.sources.first()
        && EditDoc::open(base.clone()).signatures() > 0
    {
        return Err(invalid("save and reopen the edited PDF before adding another signature"));
    }
    Ok(())
}

fn visible_widget(doc: &EditDoc, w: &forms::Widget) -> bool {
    let Some(page) = w.page.and_then(|i| doc.page(i).ok()) else { return false };
    let (width, height) = PageGeom::of(doc, page).size();
    let [x, y, right, bottom] = w.rect;
    w.in_annots && w.is_visible() && x.max(0.0) < right.min(width) && y.max(0.0) < bottom.min(height)
}

fn widget(doc: &mut EditDoc, page: usize, rect: [f64; 4]) -> Result<Ref> {
    let pr = doc.page(page)?;
    let geom = PageGeom::of(doc, pr);
    let mut a = Dict::new();
    a.set("Type", Obj::name(b"Annot"));
    a.set("Subtype", Obj::name(b"Widget"));
    a.set("Rect", rect_obj(geom.user_rect(rect)));
    a.set("F", Obj::Int(4 | 128));
    a.set("P", pr);
    let r = doc.add(Obj::Dict(a));
    annots::append(doc, pr, r)?;
    Ok(r)
}

fn set_appearance(doc: &mut EditDoc, widget: Ref, page: usize, rect: [f64; 4], options: &Options<'_>, date: &str) -> Result<()> {
    let rotate = PageGeom::of(doc, doc.page(page)?).rotate;
    let [x, y, right, bottom] = rect;
    if options.show_details {
        let stream = appearance::details(doc, options, date, [right - x, bottom - y], rotate)?;
        return set_normal(doc, widget, stream);
    }
    let sig = options.appearance.ok_or_else(|| invalid("choose a visual signature or show signing details"))?;
    let mut stream = sign::appearance(doc, sig, rotate)?;
    // Fit the artwork without changing an existing field's rectangle or stretching the ink.
    let (w, h) = (sig.size[0] as f64, sig.size[1] as f64);
    let scale = ((right - x) / w).min((bottom - y) / h);
    if !scale.is_finite() || scale <= 0.0 {
        return Err(invalid("choose a visible signature field for the artwork"));
    }
    let dx = ((right - x) / scale - w) / 2.0;
    let dy = ((bottom - y) / scale - h) / 2.0;
    if let Obj::Stream(stream) = &mut stream {
        stream.dict.set("BBox", rect_obj([-dx, -dy, w + dx, h + dy]));
    }
    set_normal(doc, widget, stream)
}

fn set_normal(doc: &mut EditDoc, widget: Ref, stream: Obj) -> Result<()> {
    let mut ap = Dict::new();
    ap.set("N", doc.add(stream));
    let mut a = doc.get_dict(widget).ok_or_else(|| invalid("missing signature widget"))?;
    a.set("AP", Obj::Dict(ap));
    a.remove(b"AS");
    doc.set(widget, Obj::Dict(a));
    Ok(())
}

// Locks on a parent field also cover its descendants. Decode each list only
// once even when the picker has many potential targets.
struct FieldLock {
    include: bool,
    names: HashSet<String>,
}

impl FieldLock {
    fn read(doc: &EditDoc, params: &Dict) -> Result<Self> {
        let action = doc.dget(params, b"Action");
        let include = match action.as_ref().and_then(Obj::as_name) {
            Some(b"Include") => true,
            Some(b"Exclude") => false,
            Some(b"All") => return Err(invalid("a previous signature locks all fields")),
            _ => return Err(invalid("invalid signature field lock")),
        };
        let Some(Obj::Array(fields)) = doc.dget(params, b"Fields") else {
            return Err(invalid("invalid signature field lock"));
        };
        let mut names = HashSet::new();
        for name in fields {
            names.insert(forms::text_of(doc, &name).ok_or_else(|| invalid("invalid locked field name"))?);
        }
        Ok(Self { include, names })
    }

    fn locks(&self, target: &str) -> bool {
        let listed = self.names.contains(target) || target.match_indices('.').any(|(i, _)| self.names.contains(&target[..i]));
        listed == self.include
    }
}

fn check_permission(level: Option<u8>, create: bool) -> Result<()> {
    match level {
        Some(1) => Err(invalid("a previous signature forbids changes")),
        Some(0 | 4..) => Err(invalid("invalid signature permissions")),
        Some(_) if create => Err(invalid("choose an existing field on a restricted document")),
        _ => Ok(()),
    }
}

fn field_locks(doc: &EditDoc, fields: &[forms::FormField], create: bool) -> Result<Vec<FieldLock>> {
    check_permission(forms::certification(doc), create)?;
    let mut locks = vec![];
    for field in fields.iter().filter(|f| f.kind == forms::Kind::Signature) {
        let Some(Obj::Dict(value)) = forms::inherited(doc, field.field, b"V") else { continue };
        // A PDF 2.0 approval signature can tighten the document permissions
        // through its field's /Lock /P even without a catalog certification.
        if let Some(Obj::Dict(lock)) = forms::inherited(doc, field.field, b"Lock") {
            check_permission(doc.dget(&lock, b"P").and_then(|p| p.as_f64()).map(|p| p as u8), create)?;
            locks.push(FieldLock::read(doc, &lock)?);
        }
        let Some(Obj::Array(refs)) = doc.dget(&value, b"Reference") else { continue };
        for r in refs {
            let Obj::Dict(reference) = doc.resolve(&r) else { continue };
            let method = doc.dget(&reference, b"TransformMethod");
            let Some(method @ (b"FieldMDP" | b"DocMDP")) = method.as_ref().and_then(Obj::as_name) else { continue };
            let Some(Obj::Dict(params)) = doc.dget(&reference, b"TransformParams") else {
                return Err(invalid("invalid signature field lock"));
            };
            let level = doc.dget(&params, b"P").and_then(|p| p.as_f64()).map(|p| p as u8);
            if method == b"FieldMDP" {
                check_permission(level, create)?;
                locks.push(FieldLock::read(doc, &params)?);
            } else {
                check_permission(level.or(Some(2)), create)?;
            }
        }
    }
    Ok(locks)
}

fn attach(doc: &mut EditDoc, options: &Options<'_>, value: Ref, date: &str) -> Result<String> {
    let (root, mut catalog) = catalog_of(doc)?;
    let (af, mut form) = sub_dict(doc, &catalog, b"AcroForm");
    if form.has(b"XFA") {
        return Err(invalid("signing an XFA form is unsupported"));
    }
    let fields = forms::fields(doc);
    let locks = field_locks(doc, &fields, !matches!(options.placement, Placement::Field(_)))?;
    let visible = options.show_details || options.appearance.is_some();
    let (field, name) = match &options.placement {
        Placement::Field(name) => {
            let mut matches = fields.iter().filter(|f| &f.name == name);
            let f = matches.next().ok_or_else(|| invalid("signature field not found"))?;
            if matches.next().is_some() || !available(doc, f, &widget_uses(&fields)) {
                return Err(invalid("choose a unique, empty, writable signature field"));
            }
            if has_requirements(doc, f) {
                return Err(invalid("this signature field specifies unsupported signing or locking requirements"));
            }
            if visible && !f.widgets.iter().any(|w| visible_widget(doc, w)) {
                return Err(invalid("choose a visible signature field"));
            }
            for w in &f.widgets {
                // A visible field can also have an unplaced or zero-area widget.
                if visible
                    && let Some(page) = w.page
                    && w.rect[2] > w.rect[0]
                    && w.rect[3] > w.rect[1]
                {
                    set_appearance(doc, w.annot, page, w.rect, options, date)?;
                } else {
                    // Never leave the empty field's invitation to sign as the signed appearance.
                    set_normal(doc, w.annot, forms::form_xobject(1.0, 1.0, String::new(), None, &[]))?;
                }
            }
            (f.field, name.clone())
        }
        placement => {
            let r = if let Placement::New { page, rect } = *placement {
                let (width, height) = PageGeom::of(doc, doc.page(page)?).size();
                let [x, y, right, bottom] = rect;
                // The viewer rounds the page dimensions to f32. Snap that last fraction of a point back inside.
                const EDGE: f64 = 0.0001;
                let clipped = [x.max(0.0), y.max(0.0), right.min(width), bottom.min(height)];
                if !rect.iter().all(|v| v.is_finite())
                    || x < -EDGE
                    || y < -EDGE
                    || right > width + EDGE
                    || bottom > height + EDGE
                    || clipped[2] <= clipped[0]
                    || clipped[3] <= clipped[1]
                {
                    return Err(invalid("place the signature inside the page"));
                }
                let r = widget(doc, page, clipped)?;
                set_appearance(doc, r, page, clipped, options, date)?;
                r
            } else {
                widget(doc, 0, [0.0; 4])?
            };
            let mut top = match doc.dget(&form, b"Fields") {
                None => vec![],
                Some(Obj::Array(v)) => v,
                _ => return Err(invalid("invalid AcroForm field array")),
            };
            top.push(Obj::Ref(r));
            form.set("Fields", Obj::Array(top));
            let names: HashSet<_> = fields.iter().map(|f| f.name.split('.').next().unwrap_or_default()).collect();
            let mut n = 1;
            while names.contains(format!("Signature{n}").as_str()) {
                n += 1;
            }
            let name = format!("Signature{n}");
            let mut a = doc.get_dict(r).ok_or_else(|| invalid("missing signature widget"))?;
            a.set("FT", Obj::name(b"Sig"));
            a.set("T", Obj::Str(encode_text(&name)));
            doc.set(r, Obj::Dict(a));
            (r, name)
        }
    };
    if locks.iter().any(|l| l.locks(&name)) {
        return Err(invalid("a previous signature locks this field"));
    }
    let mut f = doc.get_dict(field).ok_or_else(|| invalid("missing signature field"))?;
    f.set("V", value);
    doc.set(field, Obj::Dict(f));
    form.set("SigFlags", Obj::Int(3));
    put_sub(doc, &mut catalog, b"AcroForm", af, form);
    if af.is_none() {
        doc.set(root, Obj::Dict(catalog));
    }
    Ok(name)
}

/// Publish only a new file. Even a provider cancellation, rejected timestamp or
/// oversized chain leaves no unsigned output and never replaces an existing document.
pub fn sign_copy(mut doc: EditDoc, path: &Path, options: Options<'_>) -> Result<(String, u64)> {
    if path.try_exists().map_err(io)? {
        return Err(invalid("choose a new file name for the signed copy"));
    }
    let (append, reason) = doc.decide(&SaveOptions { mode: SaveMode::Incremental, ..Default::default() });
    if !append {
        return Err(invalid(format!("cannot sign incrementally: {reason}")));
    }
    if doc.st.images_changed || doc.st.text_changed {
        return Err(invalid("save and reopen the edited PDF first so replaced content is removed"));
    }
    check_pending(&doc)?;
    let value = doc.add(Obj::Null);
    let date = pages::now_pdf_date();
    let name = attach(&mut doc, &options, value, &date)?;
    let base = doc.sources[0].data();
    // Reserve enough for a chain and, optionally, a whole timestamp response. Never retry
    // a hardware operation to grow it: a second PIN prompt could authorize a second signature.
    let capacity = if options.timestamp.is_some() { 160 << 10 } else { 32 << 10 };
    let mut body = format!("<</Type/Sig/Filter/Adobe.PPKLite/SubFilter/ETSI.CAdES.detached/M({date})").into_bytes();
    for (key, text) in [("/Reason", options.reason), ("/Location", options.location), ("/ContactInfo", options.contact)] {
        let text = text.trim();
        if !text.is_empty() {
            body.extend_from_slice(key.as_bytes());
            crate::pdf::obj::write_string(&mut body, &encode_text(text));
        }
    }
    body.extend_from_slice(b"/ByteRange[");
    let ranges = body.len();
    const WIDTH: usize = 64; // 0 and three decimal u64 values, with spaces
    body.resize(ranges + WIDTH, b' ');
    body.extend_from_slice(b"]/Contents");
    let hole = body.len();
    body.push(b'<');
    body.resize(body.len() + capacity * 2, b'0');
    body.extend_from_slice(b">>>");
    let mut update = vec![];
    let mut offset = 0;
    let end = doc.write_update(&mut update, base.len() as u64, &mut SaveReport::default(), Some((value, &body, &mut offset)))?;
    let start = (offset as usize).checked_sub(base.len()).ok_or_else(|| invalid("signature field is unreachable"))?;
    let left = start + hole;
    let right = left + capacity * 2 + 2;
    let range = format!("0 {} {} {}", base.len() + left, base.len() + right, update.len() - right);
    update[start + ranges..start + ranges + range.len()].copy_from_slice(range.as_bytes());
    // A mapped input can change while a provider is awaiting authorization. Hash the
    // exact bytes in the private copy and only patch its reserved hex string afterwards.
    let (tmp, mut file) = durable::create_beside(path, "sign").map_err(io)?;
    let result = (|| {
        file.write_all(base).and_then(|_| file.write_all(&update)).map_err(io)?;
        drop(update);
        doc.check_written(&tmp, Some(base.len() as u64), None)?;
        let copy = Bytes::open(&tmp)?;
        let bytes = copy.as_ref();
        if bytes.len() as u64 != end {
            return Err(invalid("incomplete signature revision"));
        }
        let left = base.len() + left;
        let parts = [&bytes[..left], &bytes[base.len() + right..]];
        let cms = options
            .identity
            .detached(&parts, options.pin, options.timestamp.map(|t| t as &dyn reader_sign::Timestamp))
            .map_err(|e| invalid(e.to_string()))?;
        drop(copy);
        if cms.len() > capacity {
            return Err(invalid("the certificate chain is too large for the signature"));
        }
        let mut hex = Vec::with_capacity(cms.len() * 2);
        for byte in cms {
            write!(hex, "{byte:02X}").map_err(io)?;
        }
        file.seek(SeekFrom::Start(left as u64 + 1)).map_err(io)?;
        file.write_all(&hex).and_then(|_| file.sync_all()).map_err(io)?;
        drop(file);
        verify::check_copy(&tmp, &name, end, &options)?;
        durable::publish_new(&tmp, path).map_err(io)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(tmp);
    }
    result.map(|()| (name, end))
}

fn io(e: std::io::Error) -> Error {
    Error::new(ErrorKind::Io, e.to_string())
}
