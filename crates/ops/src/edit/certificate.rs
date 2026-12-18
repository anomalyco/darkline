//! An approval signature belongs to one revision, never to the undo log. Sign a
//! snapshot of the current edits, leaving both the original and the session alone.

use super::{EditDoc, PageGeom, SaveMode, SaveOptions, SaveReport, annots, catalog_of, forms, pages, put_sub, rect_obj, sign, sub_dict};
use crate::pdf::{Dict, Obj, Ref, durable};
use crate::util::{Bytes, encode_text, invalid};
use reader_core::{Error, ErrorKind, Result};
pub use reader_sign::{Identity, Source, TimestampServer};
use std::{
    io::{Seek, SeekFrom, Write},
    path::Path,
};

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
}

pub fn unsigned_fields(doc: &EditDoc) -> Vec<String> {
    forms::fields(doc).into_iter().filter(|f| available(doc, f)).map(|f| f.name).collect()
}

fn available(doc: &EditDoc, f: &forms::FormField) -> bool {
    f.kind == forms::Kind::Signature
        && !f.read_only
        && !f.widgets.iter().any(|w| w.read_only)
        && forms::inherited(doc, f.field, b"V").is_none_or(|v| matches!(v, Obj::Null))
}

fn widget(doc: &mut EditDoc, page: usize, rect: [f64; 4], signature: Option<&sign::Signature>) -> Result<Ref> {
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
    if let Some(sig) = signature {
        set_appearance(doc, r, page, rect, sig)?;
    }
    Ok(r)
}

fn set_appearance(doc: &mut EditDoc, widget: Ref, page: usize, rect: [f64; 4], sig: &sign::Signature) -> Result<()> {
    let rotate = PageGeom::of(doc, doc.page(page)?).rotate;
    let mut stream = sign::appearance(doc, sig, rotate)?;
    // Fit the artwork without changing an existing field's rectangle or stretching the ink.
    let [x, y, right, bottom] = rect;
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

// A previous signature can lock a field or a whole subtree without the field's
// own read-only flag being set. Respect those restrictions even on a new field.
fn check_locks(doc: &EditDoc, fields: &[forms::FormField], target: &str) -> Result<()> {
    for field in fields.iter().filter(|f| f.kind == forms::Kind::Signature) {
        let Some(Obj::Dict(value)) = forms::inherited(doc, field.field, b"V") else { continue };
        let Some(Obj::Array(refs)) = doc.dget(&value, b"Reference") else { continue };
        for r in refs {
            let Obj::Dict(reference) = doc.resolve(&r) else { continue };
            if reference.name(b"TransformMethod") != Some(b"FieldMDP") {
                continue;
            }
            let Some(Obj::Dict(params)) = doc.dget(&reference, b"TransformParams") else {
                return Err(invalid("invalid signature field lock"));
            };
            let locked = match (params.name(b"Action"), doc.dget(&params, b"Fields")) {
                (Some(action @ (b"Include" | b"Exclude")), Some(Obj::Array(names))) => {
                    let mut listed = false;
                    for name in names {
                        let name = forms::text_of(doc, &name).ok_or_else(|| invalid("invalid locked field name"))?;
                        listed |= target == name || target.strip_prefix(&name).is_some_and(|s| s.starts_with('.'));
                    }
                    listed == (action == b"Include")
                }
                _ => true,
            };
            if locked {
                return Err(invalid("a previous signature locks this field"));
            }
        }
    }
    Ok(())
}

fn attach(doc: &mut EditDoc, options: &Options<'_>, value: Ref) -> Result<String> {
    let (root, mut catalog) = catalog_of(doc)?;
    let (af, mut form) = sub_dict(doc, &catalog, b"AcroForm");
    if form.has(b"XFA") {
        return Err(invalid("signing an XFA form is unsupported"));
    }
    match forms::certification(doc) {
        Some(1) => return Err(invalid("the document certification forbids changes")),
        Some(_) if !matches!(options.placement, Placement::Field(_)) => {
            return Err(invalid("choose an existing field on a certified document"));
        }
        _ => {}
    }
    let fields = forms::fields(doc);
    let (field, name) = match &options.placement {
        Placement::Field(name) => {
            let mut matches = fields.iter().filter(|f| &f.name == name);
            let f = matches.next().ok_or_else(|| invalid("signature field not found"))?;
            if matches.next().is_some() || !available(doc, f) {
                return Err(invalid("choose a unique, empty, writable signature field"));
            }
            if [b"SV".as_slice(), b"Lock"].iter().any(|key| forms::inherited(doc, f.field, key).is_some()) {
                return Err(invalid("this signature field specifies unsupported signing or locking requirements"));
            }
            for w in &f.widgets {
                if let Some(sig) = options.appearance {
                    set_appearance(doc, w.annot, w.page.ok_or_else(|| invalid("signature widget has no page"))?, w.rect, sig)?;
                } else {
                    // Never leave the empty field's invitation to sign as the signed appearance.
                    set_normal(doc, w.annot, forms::form_xobject(1.0, 1.0, String::new(), None, &[]))?;
                }
            }
            (f.field, name.clone())
        }
        placement => {
            let r = if let Placement::New { page, rect } = *placement {
                let sig = options.appearance.ok_or_else(|| invalid("choose a visual signature"))?;
                let (width, height) = PageGeom::of(doc, doc.page(page)?).size();
                let [x, y, right, bottom] = rect;
                if !rect.iter().all(|v| v.is_finite())
                    || x < 0.0
                    || y < 0.0
                    || right > width
                    || bottom > height
                    || right <= x
                    || bottom <= y
                {
                    return Err(invalid("place the signature inside the page"));
                }
                widget(doc, page, rect, Some(sig))?
            } else {
                widget(doc, 0, [0.0; 4], None)?
            };
            let mut top = match doc.dget(&form, b"Fields") {
                None => vec![],
                Some(Obj::Array(v)) => v,
                _ => return Err(invalid("invalid AcroForm field array")),
            };
            top.push(Obj::Ref(r));
            form.set("Fields", Obj::Array(top));
            let names: std::collections::HashSet<_> = fields.iter().map(|f| f.name.split('.').next().unwrap_or_default()).collect();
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
    check_locks(doc, &fields, &name)?;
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
    let value = doc.add(Obj::Null);
    let name = attach(&mut doc, &options, value)?;
    let base = doc.sources[0].data();
    // Reserve enough for a chain and, optionally, a whole timestamp response. Never retry
    // a hardware operation to grow it: a second PIN prompt could authorize a second signature.
    let capacity = if options.timestamp.is_some() { 160 << 10 } else { 32 << 10 };
    let mut body =
        format!("<</Type/Sig/Filter/Adobe.PPKLite/SubFilter/ETSI.CAdES.detached/M({})/ByteRange[", pages::now_pdf_date()).into_bytes();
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
