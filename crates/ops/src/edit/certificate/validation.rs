//! ISO 32000-2 §12.8.4: add validation material in its own revision. A later
//! document timestamp seals that revision as well as all previous signatures.
use super::{Dict, EditDoc, LongTerm, Obj, Options, Revision, SaveReport, Trust, catalog_of, forms, sub_dict};
use crate::pdf::{Data, StreamObj};
use crate::util::{Bytes, encode_text, invalid};
use reader_core::Result;
use std::sync::Arc;

fn streams(doc: &mut EditDoc, dss: &mut Dict, key: &[u8], data: &[Vec<u8>]) -> Result<Obj> {
    let mut all = match doc.dget(dss, key) {
        None => vec![],
        Some(Obj::Array(items)) => items,
        _ => return Err(invalid("invalid document security store")),
    };
    let mut added = Vec::with_capacity(data.len());
    for bytes in data {
        let entry = doc.add(Obj::Stream(Box::new(StreamObj { dict: Dict::new(), data: Data::Bytes(bytes.as_slice().into()) })));
        added.push(Obj::Ref(entry));
    }
    all.extend_from_slice(&added);
    dss.set(key, Obj::Array(all));
    Ok(Obj::Array(added))
}

fn append(bytes: Vec<u8>, password: Option<&str>, edit: impl FnOnce(&mut EditDoc) -> Result<Vec<u8>>) -> Result<Vec<u8>> {
    let buffer = Arc::new(Bytes::Owned(bytes));
    let mut doc = crate::edit::open(buffer.clone(), password, None)?;
    let update = edit(&mut doc)?;
    drop(doc);
    let Some(Bytes::Owned(mut bytes)) = Arc::into_inner(buffer) else {
        return Err(invalid("could not finish the validation revision"));
    };
    bytes.extend_from_slice(&update);
    Ok(bytes)
}

fn dss_update(doc: &mut EditDoc, certs: &[Vec<u8>], crls: &[Vec<u8>], ocsps: &[Vec<u8>], key: &str) -> Result<Vec<u8>> {
    let (root, mut catalog) = catalog_of(doc)?;
    let (dss_ref, mut dss) = sub_dict(doc, &catalog, b"DSS");
    let (vri_ref, mut index) = sub_dict(doc, &dss, b"VRI");
    let mut entry = Dict::new();
    entry.set("Cert", streams(doc, &mut dss, b"Certs", certs)?);
    if !crls.is_empty() {
        entry.set("CRL", streams(doc, &mut dss, b"CRLs", crls)?);
    }
    if !ocsps.is_empty() {
        entry.set("OCSP", streams(doc, &mut dss, b"OCSPs", ocsps)?);
    }
    index.set(key.as_bytes(), doc.add(Obj::Dict(entry)));
    super::put_sub(doc, &mut dss, b"VRI", vri_ref, index);
    super::put_sub(doc, &mut catalog, b"DSS", dss_ref, dss);
    if dss_ref.is_none() {
        doc.set(root, Obj::Dict(catalog));
    }
    let mut update = vec![];
    doc.write_update(&mut update, doc.sources[0].data().len() as u64, &mut SaveReport::default(), None, doc.sources[0].trailer.encrypted)?;
    Ok(update)
}

fn append_stamp_dss(
    bytes: Vec<u8>,
    password: Option<&str>,
    token: &[u8],
    capacity: usize,
    certs: &[Vec<u8>],
    crls: &[Vec<u8>],
    ocsps: &[Vec<u8>],
) -> Result<Vec<u8>> {
    if crls.is_empty() && ocsps.is_empty() {
        return Ok(bytes);
    }
    let mut stored = token.to_vec();
    stored.resize(capacity, 0);
    let key = reader_sign::vri_key(&stored);
    append(bytes, password, |doc| dss_update(doc, certs, crls, ocsps, &key))
}

/// Append an archive document timestamp as its own incremental revision. Returns the update, the
/// timestamp token and the `/Contents` capacity its field reserved.
fn add_document_timestamp(doc: &mut EditDoc, server: &reader_sign::TimestampServer, field: Option<&str>) -> Result<(Vec<u8>, Vec<u8>, usize, String)> {
    let (root, mut catalog) = catalog_of(doc)?;
    let (af, mut form) = sub_dict(doc, &catalog, b"AcroForm");
    if form.has(b"XFA") {
        return Err(invalid("timestamping an XFA form is unsupported"));
    }
    let mut fields = match doc.dget(&form, b"Fields") {
        None => vec![],
        Some(Obj::Array(v)) => v,
        _ => return Err(invalid("invalid AcroForm field array")),
    };
    let names = forms::fields(doc);
    let name = match field {
        Some(name) => {
            if names.iter().any(|f| f.name == name) {
                return Err(invalid("a field with that name already exists"));
            }
            name.to_string()
        }
        None => {
            let mut n = 1;
            while names.iter().any(|f| f.name == format!("DocTimeStamp{n}")) {
                n += 1;
            }
            format!("DocTimeStamp{n}")
        }
    };
    let value = doc.add(Obj::Null);
    // A signature field without a widget makes standard viewers synthesize
    // a malformed annotation. Use the same invisible widget as an approval.
    let widget = super::widget(doc, 0, [0.0; 4])?;
    let mut field = doc.get_dict(widget).ok_or_else(|| invalid("missing timestamp widget"))?;
    field.set("FT", Obj::name(b"Sig"));
    field.set("T", Obj::Str(encode_text(&name)));
    field.set("V", value);
    doc.set(widget, Obj::Dict(field));
    fields.push(Obj::Ref(widget));
    form.set("Fields", Obj::Array(fields));
    form.set("SigFlags", Obj::Int(3));
    super::put_sub(doc, &mut catalog, b"AcroForm", af, form);
    if af.is_none() {
        doc.set(root, Obj::Dict(catalog));
    }
    let body = b"<</Type/DocTimeStamp/Filter/Adobe.PPKLite/SubFilter/ETSI.RFC3161".to_vec();
    let mut stamp = Revision::reserve(doc, value, body, 128 << 10)?;
    let token = reader_sign::document_timestamp(server, &stamp.parts(doc.sources[0].data())).map_err(|e| invalid(e.to_string()))?;
    stamp.fill(&token)?;
    let capacity = stamp.contents.len() / 2 - 1;
    Ok((stamp.update, token, capacity, name))
}

pub(super) fn extend(bytes: Vec<u8>, options: &Options<'_>, evidence: &LongTerm, revision: &Revision, cms: &[u8], password: Option<&str>) -> Result<(Vec<u8>, Vec<String>)> {
    let server = options.timestamp.ok_or_else(|| invalid("long-term signing requires a timestamp"))?;
    let policy = options.identity.usage_policy();
    let collected =
        reader_sign::validation_certs_with_policy_and_fetch(cms, &evidence.crls, &evidence.ocsps, server, policy, evidence.fetch).map_err(|e| invalid(e.to_string()))?;
    let certs = collected.certs;
    let crls = collected.crls;
    let ocsps = collected.ocsps;
    let mut notes = collected.notes;
    if evidence.fetch
        && let Some(warning) = reader_sign::signer_revocation(&certs, &crls, &ocsps)
    {
        notes.push(warning);
    }
    // A VRI key covers the decoded /Contents, including its zero padding.
    let mut contents = cms.to_vec();
    contents.resize(revision.contents.len() / 2 - 1, 0);
    let key = reader_sign::vri_key(&contents);
    let bytes = append(bytes, password, |doc| dss_update(doc, &certs, &crls, &ocsps, &key))?;
    let mut stamp = None;
    let bytes = if evidence.archive {
        append(bytes, password, |doc| {
            let (update, token, capacity, _) = add_document_timestamp(doc, server, None)?;
            stamp = Some((token, capacity));
            Ok(update)
        })?
    } else {
        bytes
    };
    if evidence.archive {
        // Check the stamp before its own /DSS revision is appended: the stamp covers the document
        // as it stood when made, and a /DSS update after it is the archive material it carries.
        let buffer = Arc::new(Bytes::Owned(bytes.clone()));
        let doc = crate::edit::open(buffer, password, None)?;
        let reports = super::verify(&doc, &Trust::for_signing(Some(server)))?;
        if !reports.iter().any(|r| r.valid() && r.later_revision == Some(false) && r.verification.timestamp == "valid") {
            return Err(invalid("could not verify the final document timestamp"));
        }
    }
    let bytes = if let Some((token, capacity)) = stamp {
        let token_certs = reader_sign::document_timestamp_certs(&token);
        let mut stamp_crls = crls.clone();
        let mut stamp_ocsps = ocsps.clone();
        if evidence.fetch {
            let got = reader_sign::fetch_revocation(&token_certs, &stamp_crls, &stamp_ocsps);
            notes.extend(got.notes);
            stamp_crls.extend(got.crls);
            stamp_ocsps.extend(got.ocsps);
        }
        if !stamp_crls.is_empty() || !stamp_ocsps.is_empty() {
            if let Some(warning) = reader_sign::signer_revocation(&token_certs, &stamp_crls, &stamp_ocsps) {
                notes.push(warning);
            }
            append_stamp_dss(bytes, password, &token, capacity, &token_certs, &stamp_crls, &stamp_ocsps)?
        } else {
            bytes
        }
    } else {
        bytes
    };
    let buffer = Arc::new(Bytes::Owned(bytes));
    let doc = crate::edit::open(buffer.clone(), password, None)?;
    if !doc.catalog().is_some_and(|c| c.has(b"DSS")) {
        return Err(invalid("could not reopen the document security store"));
    }
    drop(doc);
    let Some(Bytes::Owned(bytes)) = Arc::into_inner(buffer) else {
        return Err(invalid("could not finish the signed copy"));
    };
    Ok((bytes, notes))
}

pub(super) struct Stamped {
    pub bytes: Vec<u8>,
    pub notes: Vec<String>,
    pub crls: usize,
    pub ocsps: usize,
    pub field: String,
}

/// Append a standalone document timestamp, carrying its authority's revocation material in a
/// `/DSS` entry keyed to the stamp when given or fetched.
pub(super) fn document_timestamp(
    mut doc: EditDoc,
    server: &reader_sign::TimestampServer,
    field: Option<&str>,
    crls: Vec<Vec<u8>>,
    mut ocsps: Vec<Vec<u8>>,
    fetch: bool,
) -> Result<Stamped> {
    super::check_pending(&doc)?;
    let mut crls = crls.iter().map(|raw| reader_sign::crl_der(raw).map_err(|e| invalid(e.to_string()))).collect::<Result<Vec<_>>>()?;
    let base = doc.sources[0].data().to_vec();
    let password = doc.sources[0].password().map(str::to_owned);
    let (update, token, capacity, field) = add_document_timestamp(&mut doc, server, field)?;
    drop(doc);
    let mut bytes = base;
    bytes.extend_from_slice(&update);
    {
        // Check the timestamp before its own /DSS revision is appended, so the signed bytes end
        // with the stamp it names.
        let buffer = Arc::new(Bytes::Owned(bytes.clone()));
        let doc = crate::edit::open(buffer, password.as_deref(), None)?;
        let reports = super::verify(&doc, &Trust::for_signing(Some(server)))?;
        if !reports.iter().any(|r| r.field == field && r.valid() && r.later_revision == Some(false) && r.verification.timestamp == "valid") {
            return Err(invalid("could not verify the document timestamp"));
        }
    }
    let certs = reader_sign::document_timestamp_certs(&token);
    let mut notes = Vec::new();
    if fetch {
        let got = reader_sign::fetch_revocation(&certs, &crls, &ocsps);
        notes.extend(got.notes);
        crls.extend(got.crls);
        ocsps.extend(got.ocsps);
    }
    if (!crls.is_empty() || !ocsps.is_empty())
        && let Some(warning) = reader_sign::signer_revocation(&certs, &crls, &ocsps)
    {
        notes.push(warning);
    }
    let crls_count = crls.len();
    let ocsps_count = ocsps.len();
    let bytes = append_stamp_dss(bytes, password.as_deref(), &token, capacity, &certs, &crls, &ocsps)?;
    Ok(Stamped { bytes, notes, crls: crls_count, ocsps: ocsps_count, field })
}

/// Read shared validation material once per document. Keep verification
/// offline, including when a certificate advertises a distribution point.
pub(super) fn evidence(doc: &EditDoc, trust: &Trust) -> Option<Trust> {
    let Obj::Dict(dss) = doc.dget(&doc.catalog()?, b"DSS")? else {
        return None;
    };
    let mut remaining = 32 << 20;
    let mut read = |key: &[u8]| {
        let mut entries = vec![];
        if let Some(Obj::Array(values)) = doc.dget(&dss, key) {
            for entry in values.into_iter().take(64) {
                let Obj::Stream(stream) = doc.resolve(&entry) else { continue };
                if let Some(bytes) = doc.stream_decoded_bounded(&stream, remaining) {
                    remaining -= bytes.len();
                    entries.push(bytes);
                }
                if remaining == 0 {
                    break;
                }
            }
        }
        entries
    };
    Some(trust.with_dss(read(b"Certs"), read(b"CRLs"), read(b"OCSPs")))
}
