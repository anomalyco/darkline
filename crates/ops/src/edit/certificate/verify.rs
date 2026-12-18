use super::{EditDoc, Options, Trust, Verification};
use crate::pdf::{Obj, parse::P};
use crate::util::{Bytes, decode_text, invalid, pdf_date};
use hayro_interpret::hayro_syntax::object::{Array, Dict, FromBytes, MaybeRef, Name, Null, String as PdfString};
use reader_core::Result;
use sha2::{Digest, Sha256};
use std::{collections::HashSet, path::Path, sync::Arc};

#[derive(Clone, serde::Serialize, schemars::JsonSchema)]
pub struct SignatureReport {
    pub field: String,
    /// Length of the signed revision, including the /Contents reservation.
    pub signed_bytes: Option<u64>,
    /// Unknown when the signed byte range cannot be established.
    pub later_revision: Option<bool>,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub contact: Option<String>,
    #[serde(flatten)]
    pub verification: Verification,
    #[serde(skip)]
    signature_hash: Option<[u8; 32]>,
}

impl SignatureReport {
    /// Applies to the signed revision. Later changes have their own coverage.
    pub fn valid(&self) -> bool {
        self.verification.valid()
    }

    /// Return only the verified revision. An unchecked or untrusted signer is still
    /// allowed for inspection. No trust decision is implied by a successful read.
    pub fn signed_version(&self, doc: &EditDoc) -> Result<Vec<u8>> {
        let src = saved_source(doc)?;
        let unavailable = || invalid("the selected signature does not cover an intact PDF revision");
        let hash = self.signature_hash.filter(|_| self.verification.integrity == "valid").ok_or_else(unavailable)?;
        let length = self.signed_bytes.and_then(|n| usize::try_from(n).ok()).ok_or_else(unavailable)?;
        let prefix = src.data().get(..length).ok_or_else(unavailable)?;
        // A mapped file can change after verification. Check a private copy of the
        // exact bytes we return, and require the same signature to be reachable
        // from that revision's own catalog, even if a later update renamed a field.
        let bytes = Arc::new(Bytes::Owned(prefix.to_vec()));
        {
            let revision = crate::edit::open(bytes.clone(), src.password(), None)?;
            let source = saved_source(&revision)?;
            if source.trailer.startxref.is_none() {
                return Err(unavailable());
            }
            let sig = signatures(source)?
                .into_iter()
                .filter_map(|(_, sig)| sig)
                .find(|sig| Sha256::digest(sig.data())[..] == hash)
                .ok_or_else(unavailable)?;
            let checked = check(source.data(), &Trust::default(), &self.field, Some(&sig));
            if checked.verification.integrity != "valid" || checked.signed_bytes != self.signed_bytes {
                return Err(unavailable());
            }
        }
        let Some(Bytes::Owned(bytes)) = Arc::into_inner(bytes) else { return Err(unavailable()) };
        Ok(bytes)
    }
}

pub fn verify(doc: &EditDoc, trust: &Trust) -> Result<Vec<SignatureReport>> {
    inspect(doc, trust, None)
}

pub(super) fn check_copy(path: &Path, field: &str, length: u64, options: &Options<'_>) -> Result<()> {
    let doc = crate::edit::open(Arc::new(Bytes::open(path)?), None, Some(path))?;
    let reports = inspect(&doc, &Trust::for_signing(options.timestamp), Some(field))?;
    let [report] = reports.as_slice() else { return Err(invalid("cannot identify the new signature in the signed copy")) };
    if !report.valid()
        || report.later_revision != Some(false)
        || report.signed_bytes != Some(length)
        || (options.timestamp.is_some() && report.verification.timestamp != "valid")
        || report.verification.fingerprint.as_deref() != Some(options.identity.fingerprint.as_str())
    {
        return Err(invalid("the signed copy did not pass verification"));
    }
    Ok(())
}

/// Presence only, for the viewer. Never open an editor, walk pages or verify
/// the signature digest on the document's opening path.
pub fn has_signatures(doc: &reader_core::Document) -> bool {
    let Some(pdf) = doc.engine_file() else { return false };
    let xref = pdf.xref();
    let Some(catalog) = xref.get::<Dict<'_>>(xref.root_id()) else { return false };
    Scan::collect(catalog, true).is_ok_and(|found| !found.is_empty())
}

fn saved_source(doc: &EditDoc) -> Result<&crate::pdf::Source> {
    let [src] = doc.sources.as_slice() else { return Err(invalid("verification requires a saved PDF")) };
    if doc.has_overlay() || !doc.st.objs.is_empty() || doc.st.info.is_some() {
        return Err(invalid("save and reopen the edited PDF before verifying signatures"));
    }
    Ok(src)
}

type Entry<'a> = (String, Option<Dict<'a>>);

fn signatures(src: &crate::pdf::Source) -> Result<Vec<Entry<'_>>> {
    let root = src.root();
    let catalog = src.hayro_dict(root.num, root.gn).ok_or_else(|| invalid("cannot read the PDF catalog"))?;
    Scan::collect(catalog, false)
}

fn inspect(doc: &EditDoc, trust: &Trust, only: Option<&str>) -> Result<Vec<SignatureReport>> {
    let src = saved_source(doc)?;
    Ok(signatures(src)?
        .into_iter()
        .filter(|(field, _)| only.is_none_or(|name| name == field))
        .map(|(field, sig)| check(src.data(), trust, &field, sig.as_ref()))
        .collect())
}

#[derive(Default)]
struct Scan<'a> {
    first: bool,
    fields: HashSet<usize>,
    signatures: HashSet<usize>,
    found: Vec<Entry<'a>>,
}

impl<'a> Scan<'a> {
    fn collect(catalog: Dict<'a>, first: bool) -> Result<Vec<Entry<'a>>> {
        let mut scan = Self { first, ..Default::default() };
        if let Some(fields) = catalog.get::<Dict<'_>>(b"AcroForm").and_then(|a| a.get::<Array<'_>>(b"Fields")) {
            for field in fields.iter::<Dict<'_>>() {
                scan.field(field, "", false, 0)?;
                if first && !scan.found.is_empty() {
                    return Ok(scan.found);
                }
            }
        }
        if let Some(perms) = catalog.get::<Dict<'_>>(b"Perms")
            && perms.contains_key(b"DocMDP")
        {
            scan.signature(&perms, b"DocMDP", "DocMDP".into());
        }
        Ok(scan.found)
    }

    fn field(&mut self, field: Dict<'a>, parent: &str, inherited: bool, depth: usize) -> Result<()> {
        if !self.fields.insert(field.data().as_ptr().addr()) {
            return Ok(());
        }
        if depth > 64 || self.fields.len() > 100_000 {
            return Err(invalid("the PDF field tree is too large to verify"));
        }
        let name = if self.first {
            String::new()
        } else {
            match field.get::<PdfString<'_>>(b"T") {
                Some(t) if !parent.is_empty() => format!("{parent}.{}", decode_text(t.as_bytes())),
                Some(t) => decode_text(t.as_bytes()),
                None => parent.to_string(),
            }
        };
        let sig = field.get::<Name<'_>>(b"FT").map_or(inherited, |ft| ft.as_str() == "Sig");
        if sig && field.contains_key(b"V") {
            self.signature(&field, b"V", name.clone());
        }
        if let Some(kids) = field.get::<Array<'_>>(b"Kids") {
            for child in kids.iter::<Dict<'_>>() {
                if self.first && !self.found.is_empty() {
                    break;
                }
                self.field(child, &name, sig, depth + 1)?;
            }
        }
        Ok(())
    }

    fn signature(&mut self, holder: &Dict<'a>, key: &[u8], field: String) {
        if matches!(holder.get_raw::<Null>(key), Some(MaybeRef::NotRef(_))) {
            return;
        }
        let sig = holder.get::<Dict<'_>>(key);
        // The certification signature is usually also a field value.
        if let Some(sig) = &sig
            && !self.signatures.insert(sig.data().as_ptr().addr())
        {
            return;
        }
        self.found.push((field, sig));
    }
}

fn check(bytes: &[u8], trust: &Trust, field: &str, sig: Option<&Dict<'_>>) -> SignatureReport {
    let mut report = SignatureReport {
        field: field.to_owned(),
        signed_bytes: None,
        later_revision: None,
        reason: None,
        location: None,
        contact: None,
        verification: Verification::invalid("malformed signature dictionary"),
        signature_hash: None,
    };
    if let Some(sig) = sig {
        report.verification = check_signature(bytes, trust, sig, &mut report);
    }
    report
}

fn check_signature(bytes: &[u8], trust: &Trust, sig: &Dict<'_>, report: &mut SignatureReport) -> Verification {
    let text = |key: &[u8]| match sig.get_raw::<PdfString<'_>>(key) {
        Some(MaybeRef::NotRef(s)) => Some(decode_text(s.as_bytes())),
        _ => None,
    };
    report.reason = text(b"Reason");
    report.location = text(b"Location");
    report.contact = text(b"ContactInfo");
    let c = match coverage(bytes, sig.data()) {
        Ok(c) => c,
        Err(msg) => return Verification::invalid(msg),
    };
    report.signed_bytes = Some(c.end as u64);
    report.later_revision = Some(c.end < bytes.len());
    let cades = match sig.get_raw::<Name<'_>>(b"SubFilter") {
        Some(MaybeRef::NotRef(n)) if n.as_str() == "ETSI.CAdES.detached" => true,
        Some(MaybeRef::NotRef(n)) if n.as_str() == "adbe.pkcs7.detached" => false,
        _ => return Verification::unsupported("unsupported PDF signature subfilter"),
    };
    let parts = [&bytes[..c.left], &bytes[c.right..c.end]];
    report.signature_hash = Some(Sha256::digest(sig.data()).into());
    reader_sign::verify(c.cms.as_bytes(), &parts, text(b"M").map(|m| pdf_date(&m)), cades, trust)
}

struct Coverage<'a> {
    left: usize,
    right: usize,
    end: usize,
    cms: PdfString<'a>,
}

// Locate the actual top-level /Contents token in the resolved dictionary. Looking
// for a copy of the CMS or for the text "/Contents" can match a different object,
// a comment or a string, leaving an arbitrary part of the document unsigned.
fn coverage<'a>(bytes: &[u8], raw: &'a [u8]) -> std::result::Result<Coverage<'a>, &'static str> {
    const DICT: &str = "malformed PDF signature dictionary";
    const RANGE: &str = "invalid signature byte range";
    const CONTENTS: &str = "invalid signature contents";
    let offset = raw.as_ptr().addr().checked_sub(bytes.as_ptr().addr()).ok_or(DICT)?;
    if offset > bytes.len() || raw.len() > bytes.len() - offset || !raw.starts_with(b"<<") || raw.len() > 16 << 20 {
        return Err(DICT);
    }
    let mut p = P::new(raw, 2);
    let mut keys = HashSet::new();
    let mut range = None;
    let mut contents = None;
    loop {
        p.skip_ws();
        if p.peek_word(b">>") && p.i + 2 == raw.len() {
            break;
        }
        let Some(Obj::Name(key)) = p.obj(0, 0) else { return Err(DICT) };
        p.skip_ws();
        match key.as_slice() {
            b"ByteRange" => {
                if !p.peek_word(b"[") {
                    return Err(RANGE);
                }
                p.i += 1;
                let mut values = [0usize; 4];
                for value in &mut values {
                    *value = usize::try_from(p.uint().ok_or(RANGE)?).map_err(|_| RANGE)?;
                }
                p.skip_ws();
                if !p.peek_word(b"]") {
                    return Err(RANGE);
                }
                p.i += 1;
                range = Some(values);
            }
            b"Contents" => {
                let start = p.i;
                if !p.peek_word(b"<") {
                    return Err(CONTENTS);
                }
                p.i += raw[start..].iter().position(|b| *b == b'>').ok_or(CONTENTS)? + 1;
                let cms = PdfString::from_bytes(&raw[start..p.i]).ok_or(CONTENTS)?;
                contents = Some((offset + start, offset + p.i, cms));
            }
            _ => {
                p.obj(0, 0).ok_or(DICT)?;
            }
        }
        if !keys.insert(key) {
            return Err(DICT);
        }
    }
    let (left, right, cms) = contents.ok_or(CONTENTS)?;
    let Some([0, from, to, len]) = range else { return Err(RANGE) };
    if from != left || to != right {
        return Err("the signature byte range must exclude exactly its contents");
    }
    let end = right.checked_add(len).filter(|&n| n >= offset + raw.len() && n <= bytes.len()).ok_or(RANGE)?;
    let revision = &bytes[..end];
    let tail = &revision[revision.len().saturating_sub(4096)..];
    let Some(trailer) = tail.trim_ascii_end().strip_suffix(b"%%EOF") else { return Err(RANGE) };
    let xref = trailer.windows(9).rposition(|s| s == b"startxref").ok_or(RANGE)?;
    let number = &trailer[xref + 9..];
    if !number.first().is_some_and(u8::is_ascii_whitespace) || !number.last().is_some_and(u8::is_ascii_whitespace) {
        return Err(RANGE);
    }
    let value = number.trim_ascii();
    let pos = std::str::from_utf8(value).ok().and_then(|s| s.parse::<usize>().ok()).ok_or(RANGE)?;
    if pos >= end - tail.len() + xref {
        return Err(RANGE);
    }
    Ok(Coverage { left, right, end, cms })
}
