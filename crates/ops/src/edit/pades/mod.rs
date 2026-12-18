//! Certificate signatures (PAdES): a document signed with a person's certificate and private key,
//! as a `/Sig` field whose value holds a CMS signature over every byte of the file but itself, so
//! any change after signing shows. Signing appends one incremental update (earlier signatures stay
//! valid), with the signature field invisible or drawn on a page; verifying checks each signature
//! in a file: its digest, its signer's signature, what was added after it, and its certificate's
//! dates and chain as carried in the file.
//!
//! What's made is PAdES baseline B-B (`/SubFilter /ETSI.CAdES.detached`, SHA-256, the signing
//! certificate's hash signed), or B-T with a timestamp from an RFC 3161 authority. Not done here:
//! revocation data (B-LT), trust in a root (a verify reports the chain, not whether to believe
//! it), smart cards and system keychains (keys come from a PKCS#12 file or PEM), and encrypted
//! documents (their strings would need encrypting around the placeholder).

mod cms;
#[cfg(not(target_arch = "wasm32"))]
mod tsa;

use super::{EditDoc, PageGeom, real, rect_obj};
use crate::pdf::{Data, Dict, Obj, Ref, StreamObj};
use crate::util::{Bytes, encode_text, invalid};
use cms::{Cert, Check, Hash, Key};
use reader_core::{Error, ErrorKind, Result};
use serde::Serialize;
use std::fmt::Write;
use std::sync::Arc;

/// A signing identity: a private key and its certificate, with the certificates that issued it.
pub struct Signer {
    key: Key,
    /// The signer's certificate first, then its issuers as far as they were given.
    chain: Vec<Cert>,
}

/// A certificate, as people check it.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct CertInfo {
    /// The common name, or the whole subject when it has none.
    pub name: String,
    pub subject: String,
    pub issuer: String,
    /// Hexadecimal.
    pub serial: String,
    /// ISO 8601, UTC.
    pub not_before: String,
    pub not_after: String,
}

fn cert_info(c: &Cert) -> CertInfo {
    let (subject, cn) = c.subject_name();
    CertInfo { name: cn.unwrap_or_else(|| subject.clone()), subject, issuer: c.issuer_name().0, serial: c.serial_hex(), not_before: iso(c.not_before), not_after: iso(c.not_after) }
}

fn iso(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(secs);
    format!("{y:04}-{mo:02}-{d:02}T{h:02}:{mi:02}:{s:02}Z")
}

fn now() -> i64 {
    reader_core::par::SystemTime::now().duration_since(reader_core::par::UNIX_EPOCH).map(|d| d.as_secs() as i64).unwrap_or(0)
}

fn unsupported(m: impl Into<String>) -> Error {
    Error::new(ErrorKind::Unsupported, m)
}

impl Signer {
    /// From a PKCS#12 file (.p12, .pfx: what certificate authorities and browsers export) and its
    /// password. Its first private key is used, with the certificate that matches it.
    pub fn from_pkcs12(bytes: &[u8], password: &str) -> Result<Signer> {
        use p12_keystore::{KeyStore, KeyStoreEntry, Pkcs12ImportPolicy};
        let ks = KeyStore::from_pkcs12(bytes, password, Pkcs12ImportPolicy::Relaxed).map_err(|e| invalid(format!("the certificate file doesn't open: the password is wrong, or it isn't a PKCS#12 file ({e})")))?;
        let (_, chain) = ks.private_key_chain().ok_or_else(|| invalid("the certificate file holds no private key"))?;
        let key = Key::from_pkcs8(chain.key().as_der()).map_err(invalid)?;
        let mut certs: Vec<Vec<u8>> = chain.certs().iter().map(|c| c.as_der().to_vec()).collect();
        for (_, e) in ks.entries() {
            if let KeyStoreEntry::Certificate(c) = e {
                certs.push(c.as_der().to_vec());
            }
        }
        Signer::assemble(key, certs)
    }

    /// From PEM: a private key (PKCS#8 `PRIVATE KEY`, or PKCS#1 `RSA PRIVATE KEY`) and one or
    /// more certificates (the signer's and, optionally, its issuers'), in one text or two.
    pub fn from_pem(key_pem: &str, certs_pem: &str) -> Result<Signer> {
        let mut key = None;
        for (label, der_bytes) in pem_blocks(key_pem) {
            key = match label.as_str() {
                "PRIVATE KEY" => Some(Key::from_pkcs8(&der_bytes).map_err(invalid)?),
                "RSA PRIVATE KEY" => {
                    use rsa::pkcs1::DecodeRsaPrivateKey;
                    Some(Key::rsa(rsa::PrivateKey::from_pkcs1_der(&der_bytes).map_err(|e| invalid(format!("the RSA key doesn't read: {e}")))?))
                }
                "ENCRYPTED PRIVATE KEY" => return Err(invalid("the PEM key is encrypted: give it unencrypted, or use the PKCS#12 file")),
                "EC PRIVATE KEY" => return Err(invalid("an EC key in SEC 1 form: convert it to PKCS#8 (openssl pkcs8 -topk8 -nocrypt)")),
                _ => continue,
            };
            break;
        }
        let key = key.ok_or_else(|| invalid("no private key in the PEM"))?;
        let certs: Vec<Vec<u8>> = pem_blocks(certs_pem).into_iter().filter(|(l, _)| l == "CERTIFICATE").map(|(_, d)| d).collect();
        Signer::assemble(key, certs)
    }

    /// The key's own certificate first (the one whose public key matches), then its issuers.
    fn assemble(key: Key, certs: Vec<Vec<u8>>) -> Result<Signer> {
        let mut pool: Vec<Cert> = certs.iter().filter_map(|c| Cert::parse(c)).collect();
        let spki = key.spki().ok_or_else(|| invalid("the private key's public half doesn't encode"))?;
        let leaf = pool.iter().position(|c| c.spki() == spki).ok_or_else(|| invalid("no certificate in the file matches its private key"))?;
        let mut chain = vec![pool.remove(leaf)];
        while let Some(last) = chain.last()
            && !last.self_issued()
            && let Some(i) = pool.iter().position(|c| last.issued_by(c))
        {
            chain.push(pool.remove(i));
        }
        Ok(Signer { key, chain })
    }

    pub fn certificate(&self) -> CertInfo {
        cert_info(&self.chain[0])
    }

    /// The certificates the signature will carry, the signer's first.
    pub fn chain(&self) -> Vec<CertInfo> {
        self.chain.iter().map(cert_info).collect()
    }
}

/// The blocks of a PEM text: their labels and contents.
fn pem_blocks(text: &str) -> Vec<(String, Vec<u8>)> {
    let mut out = Vec::new();
    let mut cur: Option<(String, String)> = None;
    for line in text.lines() {
        let l = line.trim();
        if let Some(label) = l.strip_prefix("-----BEGIN ").and_then(|x| x.strip_suffix("-----")) {
            cur = Some((label.to_string(), String::new()));
        } else if l.starts_with("-----END ") {
            if let Some((label, b64)) = cur.take()
                && let Some(d) = base64_decode(&b64)
            {
                out.push((label, d));
            }
        } else if let Some((_, b64)) = cur.as_mut()
            && !l.contains(':')
        {
            b64.push_str(l);
        }
    }
    out
}

fn base64_decode(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        } as u32)
    };
    let mut out = Vec::with_capacity(s.len() * 3 / 4);
    let (mut acc, mut bits) = (0u32, 0);
    for c in s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=') {
        acc = (acc << 6) | val(c)?;
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}

// ---- Signing ----

#[derive(Clone, Debug, Default)]
pub struct SignOptions {
    /// Sign this field: an empty signature field already in the form, or the name of a new one
    /// (default: `Signature1`, `Signature2`, … whichever is free).
    pub field: Option<String>,
    /// Where a new field is drawn: its page (0-based) and box (page space, from the displayed
    /// top-left, y down). None: an invisible signature (it shows in a reader's signature panel).
    pub place: Option<(usize, [f64; 4])>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub contact: Option<String>,
    /// A handwritten signature drawn beside the certificate's details in a visible signature.
    pub ink: Option<super::sign::Signature>,
    /// An RFC 3161 timestamp authority's URL: the signature gets its time from it (PAdES B-T).
    pub timestamp_url: Option<String>,
    /// The signing time (seconds since 1970); default now. Tests pin it.
    pub time: Option<i64>,
}

/// What signing did.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct SignReport {
    pub field: String,
    /// 1-based, for a visible signature.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    pub signer: CertInfo,
    /// ISO 8601: the time written in the signature (`/M`), or the timestamp's when there is one.
    pub signed_at: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp_authority: Option<String>,
    /// `ETSI.CAdES.detached`: PAdES.
    pub sub_filter: String,
    /// `B-B`, or `B-T` with a timestamp.
    pub level: String,
    pub bytes: u64,
}

/// The `/ByteRange` placeholder: four numbers as wide as any a file under 10 GB needs, replaced
/// in place (padded with spaces) once the file's length is known.
const RANGE_PLACEHOLDER: &[u8] = b"[0 9999999999 9999999999 9999999999]";

/// Sign `pdf` (the file's bytes) with `signer`: the file with one update appended, and a report.
pub fn sign(pdf: &[u8], signer: &Signer, o: &SignOptions) -> Result<(Vec<u8>, SignReport)> {
    let mut doc = super::open(Arc::new(Bytes::Owned(pdf.to_vec())), None, None)?;
    if doc.source(0).trailer.encrypted {
        return Err(unsupported("an encrypted document can't be signed here yet: remove its password first (save it without encryption), then sign"));
    }
    let leaf = &signer.chain[0];
    let time = o.time.unwrap_or_else(now);
    if time < leaf.not_before || time > leaf.not_after {
        return Err(invalid(format!("the certificate isn't valid now: it's valid from {} to {}", iso(leaf.not_before), iso(leaf.not_after))));
    }
    let name = cert_info(leaf).name;

    // The space the signature takes: its CMS with the longest signature, room for a timestamp
    // token and some to spare.
    let cms_err = |e: String| Error::new(ErrorKind::Io, format!("signing failed: {e}"));
    let probe = cms::signed_data(&signer.key, &signer.chain, &vec![0; signer.key.hash().digest(&[]).len()], &mut |_| Ok(Vec::new())).map_err(cms_err)?;
    // (An ECDSA signature's DER is a few bytes longer or shorter from one to the next.)
    let reserve = probe.len() + signer.key.max_signature_len() + 256 + if o.timestamp_url.is_some() { 16 << 10 } else { 0 };

    let mut v = Dict::new();
    v.set("Type", Obj::name(b"Sig"));
    v.set("Filter", Obj::name(b"Adobe.PPKLite"));
    v.set("SubFilter", Obj::name(b"ETSI.CAdES.detached"));
    v.set("ByteRange", Obj::Array(vec![Obj::Int(0), Obj::Int(9_999_999_999), Obj::Int(9_999_999_999), Obj::Int(9_999_999_999)]));
    v.set("Contents", Obj::Str(vec![0; reserve]));
    v.set("M", Obj::Str(pdf_time(time).into_bytes()));
    v.set("Name", Obj::Str(encode_text(&name)));
    for (k, val) in [("Reason", &o.reason), ("Location", &o.location), ("ContactInfo", &o.contact)] {
        if let Some(t) = val.as_deref().map(str::trim).filter(|t| !t.is_empty()) {
            v.set(k, Obj::Str(encode_text(t)));
        }
    }
    let sig_ref = doc.add(Obj::Dict(v));
    let (field, page) = add_field(&mut doc, o, sig_ref, &name, time)?;

    let mut out = doc.to_bytes(&crate::pdf::SaveOptions { mode: crate::pdf::SaveMode::Incremental, ..Default::default() })?;
    // A second save to learn the signature dictionary's number would cost a whole copy; the
    // update is small, so find it there by its placeholder, which nothing else carries.
    let base = pdf.len();
    let at = find(&out[base..], RANGE_PLACEHOLDER).map(|i| base + i).ok_or_else(|| Error::new(ErrorKind::Io, "the signature's byte range wasn't written"))?;
    // (The writer puts a string right after its key; white space is allowed there too.)
    let open = find(&out[at..], b"/Contents")
        .map(|i| at + i + b"/Contents".len())
        .map(|i| i + out[i..].iter().take_while(|c| c.is_ascii_whitespace()).count())
        .filter(|i| out.get(*i) == Some(&b'<'))
        .ok_or_else(|| Error::new(ErrorKind::Io, "the signature's contents weren't written"))?;
    let close = open + 1 + reserve * 2;
    if out.get(close) != Some(&b'>') {
        return Err(Error::new(ErrorKind::Io, "the signature's contents weren't written as expected"));
    }
    let (a, b) = (open, close + 1);
    let range = format!("[0 {a} {b} {}", out.len() - b);
    let mut range = range.into_bytes();
    range.resize(RANGE_PLACEHOLDER.len() - 1, b' ');
    range.push(b']');
    out[at..at + RANGE_PLACEHOLDER.len()].copy_from_slice(&range);

    let hash = signer.key.hash();
    let digest = hash.digest(&[&out[..a], &out[b..]]);
    // A timestamp, when asked for, is over the signature value: the builder hands it over before
    // the SignerInfo is assembled.
    let mut stamped: Option<(Option<String>, i64)> = None;
    let blob = cms::signed_data(&signer.key, &signer.chain, &digest, &mut |signature: &[u8]| -> std::result::Result<Vec<cms::Attribute>, String> {
        match &o.timestamp_url {
            #[cfg(not(target_arch = "wasm32"))]
            Some(url) => {
                let token = tsa::request(url, signature, hash).map_err(|e| e.to_string())?;
                let ts = cms::timestamp(&token, signature).filter(|t| t.valid).ok_or("the timestamp authority's answer doesn't verify")?;
                stamped = Some((ts.authority, ts.time.unwrap_or(time)));
                Ok(vec![cms::timestamp_attribute(&token)?])
            }
            #[cfg(target_arch = "wasm32")]
            Some(_) => Err("timestamps aren't available in the browser".into()),
            None => Ok(Vec::new()),
        }
    })
    .map_err(cms_err)?;
    let level = if stamped.is_some() { "B-T" } else { "B-B" };
    let (authority, signed_at) = stamped.unwrap_or((None, time));
    if blob.len() > reserve {
        return Err(Error::new(ErrorKind::Io, format!("the signature ({} bytes) is larger than the room left for it ({reserve})", blob.len())));
    }
    let hex: Vec<u8> = blob.iter().flat_map(|x| format!("{x:02X}").into_bytes()).collect();
    out[a + 1..a + 1 + hex.len()].copy_from_slice(&hex);

    // Read back: the file opens and this signature checks out.
    let checks = verify(&out)?;
    if !checks.iter().any(|c| c.field == field && c.integrity == Integrity::Valid && c.covers_whole_file) {
        return Err(Error::new(ErrorKind::Io, "the signed file doesn't verify: this is a bug, nothing was written"));
    }
    let report = SignReport {
        field,
        page: page.map(|p| p + 1),
        signer: cert_info(leaf),
        signed_at: iso(signed_at),
        timestamp_authority: authority,
        sub_filter: "ETSI.CAdES.detached".into(),
        level: level.into(),
        bytes: out.len() as u64,
    };
    Ok((out, report))
}

fn find(hay: &[u8], needle: &[u8]) -> Option<usize> {
    hay.windows(needle.len()).position(|w| w == needle)
}

/// `D:YYYYMMDDHHmmSS+00'00'`.
fn pdf_time(secs: i64) -> String {
    let (y, mo, d, h, mi, s) = civil(secs);
    format!("D:{y:04}{mo:02}{d:02}{h:02}{mi:02}{s:02}+00'00'")
}

/// Put the signature `v` in its field: an empty one the form has, or a new one (with its widget on
/// a page, or invisible). Returns the field's name and the page it's drawn on.
fn add_field(doc: &mut EditDoc, o: &SignOptions, v: Ref, name: &str, time: i64) -> Result<(String, Option<usize>)> {
    use super::forms::{self, Kind};
    if doc.page_count() == 0 {
        return Err(invalid("the document has no pages"));
    }
    let fields = forms::fields(doc);
    let existing = o.field.as_ref().and_then(|n| fields.iter().find(|f| &f.name == n));
    if let Some(f) = existing {
        if f.kind != Kind::Signature {
            return Err(invalid(format!("{} isn't a signature field", f.name)));
        }
        if forms::inherited(doc, f.field, b"V").is_some() {
            return Err(invalid(format!("{} is already signed", f.name)));
        }
        if o.place.is_some() {
            return Err(invalid(format!("{} already has its place in the form: sign it without a page and box", f.name)));
        }
        let mut fd = doc.get_dict(f.field).ok_or_else(|| invalid("the field doesn't read"))?;
        fd.set("V", Obj::Ref(v));
        doc.set(f.field, Obj::Dict(fd));
        let mut page = None;
        if let Some(w) = f.widgets.first()
            && let Some(p) = w.page
            && w.rect[2] - w.rect[0] > 1.0
            && w.rect[3] - w.rect[1] > 1.0
        {
            let ap = appearance(doc, p, w.rect, o, name, time)?;
            let mut wd = doc.get_dict(w.annot).ok_or_else(|| invalid("the field's widget doesn't read"))?;
            let mut apd = Dict::new();
            apd.set("N", ap);
            wd.set("AP", Obj::Dict(apd));
            doc.set(w.annot, Obj::Dict(wd));
            page = Some(p);
        }
        let (cat_ref, cat, af_ref, mut af, holder, list) = super::form_author::open_form(doc)?;
        af.set("SigFlags", Obj::Int(3));
        super::form_author::store(doc, cat_ref, cat, af_ref, af, holder, list);
        return Ok((f.name.clone(), page));
    }
    let taken = |n: &str| fields.iter().any(|f| f.name == n);
    let field_name = match &o.field {
        Some(n) if n.contains('.') => return Err(invalid("a new field's name can't contain a dot")),
        Some(n) if !n.trim().is_empty() => n.trim().to_string(),
        _ => (1..).map(|i| format!("Signature{i}")).find(|n| !taken(n)).unwrap_or_default(),
    };
    let (page, rect) = match o.place {
        Some((p, r)) => {
            if p >= doc.page_count() {
                return Err(invalid(format!("page {} isn't in the document ({} pages)", p + 1, doc.page_count())));
            }
            if !(r[2] - r[0] >= 4.0 && r[3] - r[1] >= 4.0) {
                return Err(invalid("the signature's box needs some size"));
            }
            (p, Some(r))
        }
        None => (0, None),
    };
    let pr = doc.page(page)?;
    let mut w = Dict::new();
    w.set("Type", Obj::name(b"Annot"));
    w.set("Subtype", Obj::name(b"Widget"));
    w.set("FT", Obj::name(b"Sig"));
    w.set("T", Obj::Str(encode_text(&field_name)));
    w.set("V", Obj::Ref(v));
    // Print and Locked: shown on paper, not moved by mistake.
    w.set("F", Obj::Int(132));
    w.set("P", pr);
    match rect {
        Some(r) => {
            let g = PageGeom::of(doc, pr);
            w.set("Rect", rect_obj(g.user_rect(r)));
            let ap = appearance(doc, page, r, o, name, time)?;
            let mut apd = Dict::new();
            apd.set("N", ap);
            w.set("AP", Obj::Dict(apd));
        }
        None => w.set("Rect", rect_obj([0.0; 4])),
    }
    let wr = doc.add(Obj::Dict(w));
    super::annots::append(doc, pr, wr)?;
    let (cat_ref, cat, af_ref, mut af, holder, mut list) = super::form_author::open_form(doc)?;
    list.push(Obj::Ref(wr));
    af.set("SigFlags", Obj::Int(3));
    super::form_author::store(doc, cat_ref, cat, af_ref, af, holder, list);
    Ok((field_name, rect.map(|_| page)))
}

/// A visible signature's look, in a box `rect` (page space) on `page`: the handwritten signature
/// on the left when there is one, and who signed, when, and why.
fn appearance(doc: &mut EditDoc, page: usize, rect: [f64; 4], o: &SignOptions, name: &str, time: i64) -> Result<Ref> {
    use super::fonts::{StandardFont, write_standard_font};
    let pr = doc.page(page)?;
    let g = PageGeom::of(doc, pr);
    let (w, h) = (rect[2] - rect[0], rect[3] - rect[1]);
    let mut res = Dict::new();
    let mut fonts = Dict::new();
    fonts.set("F1", write_standard_font(doc, StandardFont::Helvetica));
    fonts.set("F2", write_standard_font(doc, StandardFont::HelveticaBold));
    res.set("Font", Obj::Dict(fonts));
    let mut s = String::new();
    let pad = (h * 0.06).clamp(1.5, 6.0);
    let mut text_x = pad;
    if let Some(ink) = &o.ink
        && ink.size[0] > 0.0
        && ink.size[1] > 0.0
    {
        let (body, image) = super::sign::content(ink)?;
        let (bw, bh) = (w * 0.45 - pad * 2.0, h - pad * 2.0);
        let k = (bw / ink.size[0] as f64).min(bh / ink.size[1] as f64);
        let (iw, ih) = (ink.size[0] as f64 * k, ink.size[1] as f64 * k);
        let _ = writeln!(s, "q {} 0 0 {} {} {} cm", n(k), n(k), n(pad + (bw - iw) / 2.0), n(pad + (bh - ih) / 2.0));
        s.push_str(&body);
        s.push_str("Q\n");
        if let Some(Obj::Stream(mut im)) = image {
            if let Some(Obj::Stream(mask)) = im.dict.remove(b"SMask") {
                let mr = doc.add(Obj::Stream(mask));
                im.dict.set("SMask", mr);
            }
            let ir = doc.add(Obj::Stream(im));
            let mut xo = Dict::new();
            xo.set("Im0", ir);
            res.set("XObject", Obj::Dict(xo));
        }
        text_x = w * 0.45 + pad;
    }
    let mut lines: Vec<(bool, String)> = vec![(false, "Digitally signed by".into()), (true, name.into())];
    let (y, mo, d, hh, mi, ss) = civil(time);
    lines.push((false, format!("Date: {y:04}-{mo:02}-{d:02} {hh:02}:{mi:02}:{ss:02} UTC")));
    if let Some(r) = o.reason.as_deref().filter(|r| !r.trim().is_empty()) {
        lines.push((false, format!("Reason: {}", r.trim())));
    }
    if let Some(l) = o.location.as_deref().filter(|l| !l.trim().is_empty()) {
        lines.push((false, format!("Location: {}", l.trim())));
    }
    let encode = |t: &str, f: StandardFont| -> Vec<u8> { t.chars().map(|c| f.code(c).unwrap_or(b'?')).collect() };
    let width = |t: &[u8], f: StandardFont| -> f64 { t.iter().map(|b| f.width(*b)).sum::<f64>() / 1000.0 };
    let avail_w = (w - text_x - pad).max(1.0);
    let avail_h = (h - pad * 2.0).max(1.0);
    let mut size = (avail_h / (lines.len() as f64 * 1.2)).min(12.0);
    for (bold, t) in &lines {
        let f = if *bold { StandardFont::HelveticaBold } else { StandardFont::Helvetica };
        let tw = width(&encode(t, f), f);
        if tw > 0.0 {
            size = size.min(avail_w / tw);
        }
    }
    let size = size.max(3.0);
    let lead = size * 1.2;
    let top = h - pad - (avail_h - lead * lines.len() as f64).max(0.0) / 2.0;
    s.push_str("BT 0 g\n");
    for (i, (bold, t)) in lines.iter().enumerate() {
        let f = if *bold { StandardFont::HelveticaBold } else { StandardFont::Helvetica };
        let mut lit = String::new();
        for b in encode(t, f) {
            match b {
                b'(' | b')' | b'\\' => {
                    lit.push('\\');
                    lit.push(b as char);
                }
                0x20..=0x7E => lit.push(b as char),
                _ => {
                    let _ = write!(lit, "\\{b:03o}");
                }
            }
        }
        let _ = writeln!(s, "/{} {} Tf 1 0 0 1 {} {} Tm ({lit}) Tj", if *bold { "F2" } else { "F1" }, n(size), n(text_x), n(top - lead * (i as f64 + 1.0) + size * 0.25));
    }
    s.push_str("ET\n");

    let mut f = Dict::new();
    f.set("Type", Obj::name(b"XObject"));
    f.set("Subtype", Obj::name(b"Form"));
    f.set("BBox", rect_obj([0.0, 0.0, w, h]));
    // Turned against the page's rotation, so it stands upright as the page is shown.
    let m = match g.rotate.rem_euclid(360) {
        90 => Some([0.0, 1.0, -1.0, 0.0, h, 0.0]),
        180 => Some([-1.0, 0.0, 0.0, -1.0, w, h]),
        270 => Some([0.0, -1.0, 1.0, 0.0, 0.0, w]),
        _ => None,
    };
    if let Some(m) = m {
        f.set("Matrix", Obj::Array(m.iter().map(|v| real(*v)).collect()));
    }
    f.set("Resources", Obj::Dict(res));
    Ok(doc.add(Obj::Stream(Box::new(StreamObj { dict: f, data: Data::Bytes(s.into_bytes().into()) }))))
}

fn n(v: f64) -> String {
    let s = format!("{v:.2}");
    s.trim_end_matches('0').trim_end_matches('.').to_string()
}

// ---- Verifying ----

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, schemars::JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum Integrity {
    /// The signed bytes are as signed, and the signer's key signed them.
    Valid,
    /// The bytes it covers changed since signing.
    Modified,
    /// The signature isn't the signer's key's over these bytes.
    BadSignature,
    /// An algorithm or form this build doesn't check.
    Unsupported,
    /// The signature or its byte range doesn't read.
    Malformed,
}

#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct Timestamped {
    pub time: Option<String>,
    pub authority: Option<String>,
    /// The token is over this signature and its authority's signature holds.
    pub valid: bool,
}

/// One signature in a file, checked.
#[derive(Clone, Debug, Serialize, schemars::JsonSchema)]
pub struct SignatureCheck {
    pub field: String,
    /// 1-based, when its widget is on a page and has a size.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub page: Option<usize>,
    pub integrity: Integrity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signer: Option<CertInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub sub_filter: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub digest: Option<String>,
    /// The time the signer's computer claimed (`/M`, or the signing time attribute).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub signed_at: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timestamp: Option<Timestamped>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub location: Option<String>,
    /// It covers the whole file: nothing was added after it.
    pub covers_whole_file: bool,
    /// Bytes added after it (later updates: further signatures, or edits).
    pub bytes_after: u64,
    /// The signer's certificate was within its dates when signed (by the timestamp when there is
    /// one, else the claimed time).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub certificate_valid_then: Option<bool>,
    /// The certificates from the signer's up, each checked as signed by the next, as far as the
    /// file carries them.
    pub chain: Vec<String>,
    /// That chain reaches a self-signed root and every link holds. Whether to trust that root
    /// isn't decided here.
    pub chain_complete: bool,
}

/// Check every signature in `pdf` (the file's bytes).
pub fn verify(pdf: &[u8]) -> Result<Vec<SignatureCheck>> {
    use super::forms::{self, Kind};
    let doc = super::open(Arc::new(Bytes::Owned(pdf.to_vec())), None, None)?;
    let mut out = Vec::new();
    for f in forms::fields(&doc).into_iter().filter(|f| f.kind == Kind::Signature) {
        let Some(v) = forms::inherited(&doc, f.field, b"V") else { continue };
        let Some(v) = doc.resolve(&v).as_dict().cloned() else { continue };
        let page = f.widgets.iter().find(|w| w.rect[2] - w.rect[0] > 1.0).and_then(|w| w.page).map(|p| p + 1);
        let text = |k: &[u8]| doc.dget(&v, k).and_then(|o| str_of(&o).map(crate::util::decode_text));
        out.push(check_one(pdf, &doc, &v, f.name.clone(), page, text(b"Reason"), text(b"Location"), text(b"M")));
    }
    Ok(out)
}

#[allow(clippy::too_many_arguments)]
fn check_one(pdf: &[u8], doc: &EditDoc, v: &Dict, field: String, page: Option<usize>, reason: Option<String>, location: Option<String>, m: Option<String>) -> SignatureCheck {
    let mut c = SignatureCheck {
        field,
        page,
        integrity: Integrity::Malformed,
        detail: None,
        signer: None,
        sub_filter: v.name(b"SubFilter").map(|s| String::from_utf8_lossy(s).into_owned()),
        digest: None,
        signed_at: m.as_deref().and_then(parse_pdf_time).map(iso),
        timestamp: None,
        reason,
        location,
        covers_whole_file: false,
        bytes_after: 0,
        certificate_valid_then: None,
        chain: Vec::new(),
        chain_complete: false,
    };
    let fail = |mut c: SignatureCheck, i: Integrity, d: &str| {
        c.integrity = i;
        c.detail = Some(d.into());
        c
    };
    let range: Vec<u64> = doc.dget(v, b"ByteRange").and_then(|r| r.as_array().cloned()).unwrap_or_default().iter().filter_map(|x| doc.resolve(x).as_f64()).filter(|x| *x >= 0.0).map(|x| x as u64).collect();
    let Some(contents) = doc.dget(v, b"Contents").and_then(|o| str_of(&o).map(<[u8]>::to_vec)) else { return fail(c, Integrity::Malformed, "no /Contents") };
    let len = pdf.len() as u64;
    let [a0, a1, b0, b1] = range[..] else { return fail(c, Integrity::Malformed, "the byte range isn't four numbers") };
    // Two pieces, from the file's start, around the /Contents string and nothing else.
    if a0 != 0 || a1 >= b0 || b0.checked_add(b1).is_none_or(|e| e > len) || pdf.get(a1 as usize) != Some(&b'<') || pdf.get(b0 as usize - 1) != Some(&b'>') {
        return fail(c, Integrity::Malformed, "the byte range doesn't cover the file around the signature");
    }
    let end = b0 + b1;
    c.covers_whole_file = end == len;
    c.bytes_after = len - end;
    let (p1, p2) = (&pdf[..a1 as usize], &pdf[b0 as usize..end as usize]);
    if let Some(other) = c.sub_filter.clone().filter(|s| !matches!(s.as_str(), "ETSI.CAdES.detached" | "adbe.pkcs7.detached")) {
        return fail(c, Integrity::Unsupported, &format!("{other} signatures aren't checked yet"));
    }
    let Some(p) = cms::parse(&contents) else { return fail(c, Integrity::Malformed, "the signature doesn't read as CMS") };
    c.digest = p.digest_alg.map(|h| h.name().to_string());
    if c.signed_at.is_none() {
        c.signed_at = p.signing_time.map(iso);
    }
    if let Some(s) = &p.signer {
        c.signer = Some(cert_info(s));
    }
    let checked = cms::check(&p, &|h: Hash| h.digest(&[p1, p2]));
    let (integrity, detail) = match checked {
        Check::Valid => (Integrity::Valid, None),
        Check::DigestMismatch => (Integrity::Modified, Some("the document changed after it was signed".to_string())),
        Check::BadSignature => (Integrity::BadSignature, Some("the signature doesn't match its certificate".to_string())),
        Check::Unsupported(w) => (Integrity::Unsupported, Some(format!("not checked: {w}"))),
        Check::Malformed(w) => (Integrity::Malformed, Some(w)),
    };
    c.integrity = integrity;
    c.detail = detail;
    let ts = p.timestamp_token.as_deref().and_then(|t| cms::timestamp(t, &p.signature));
    let when = ts.as_ref().filter(|t| t.valid).and_then(|t| t.time).or_else(|| m.as_deref().and_then(parse_pdf_time)).or(p.signing_time);
    c.timestamp = ts.map(|t| Timestamped { time: t.time.map(iso), authority: t.authority, valid: t.valid });
    if let Some(s) = &p.signer {
        c.certificate_valid_then = when.map(|t| t >= s.not_before && t <= s.not_after);
        let mut cur = s.clone();
        c.chain.push(cert_info(&cur).subject);
        loop {
            if cur.self_issued() {
                c.chain_complete = cur.signed_by(&cur);
                break;
            }
            let Some(up) = p.certs.iter().find(|x| cur.issued_by(x) && cur.signed_by(x)) else { break };
            if c.chain.len() > 10 {
                break;
            }
            c.chain.push(cert_info(up).subject);
            cur = up.clone();
        }
    }
    c
}

fn str_of(o: &Obj) -> Option<&[u8]> {
    match o {
        Obj::Str(s) => Some(s),
        _ => None,
    }
}

/// A PDF date (`D:YYYYMMDDHHmmSS` and an offset) as seconds since 1970.
fn parse_pdf_time(s: &str) -> Option<i64> {
    let t = s.trim().strip_prefix("D:").unwrap_or(s.trim());
    let num = |a: usize, l: usize| -> Option<i64> { t.get(a..a + l)?.parse().ok() };
    let y = num(0, 4)?;
    let (mo, d) = (num(4, 2).unwrap_or(1), num(6, 2).unwrap_or(1));
    let (h, mi, sec) = (num(8, 2).unwrap_or(0), num(10, 2).unwrap_or(0), num(12, 2).unwrap_or(0));
    let mut secs = days_from_civil(y, mo, d) * 86400 + h * 3600 + mi * 60 + sec;
    if let Some(sign) = t.get(14..15)
        && (sign == "+" || sign == "-")
    {
        let oh = num(15, 2).unwrap_or(0);
        let om = t.get(18..20).and_then(|x| x.parse::<i64>().ok()).unwrap_or(0);
        let off = oh * 3600 + om * 60;
        secs += if sign == "+" { -off } else { off };
    }
    Some(secs)
}

/// Days since 1970-01-01 (Howard Hinnant's algorithm).
fn days_from_civil(y: i64, m: i64, d: i64) -> i64 {
    let y = if m <= 2 { y - 1 } else { y };
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = (m + 9) % 12;
    let doy = (153 * mp + 2) / 5 + d - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// (year, month, day, hour, minute, second) of seconds since 1970, UTC.
fn civil(secs: i64) -> (i64, i64, i64, i64, i64, i64) {
    let (days, rem) = (secs.div_euclid(86400), secs.rem_euclid(86400));
    let z = days + 719468;
    let era = z.div_euclid(146097);
    let doe = z - era * 146097;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    (if m <= 2 { y + 1 } else { y }, m, d, rem / 3600, rem % 3600 / 60, rem % 60)
}
