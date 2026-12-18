use super::{EditDoc, Options, Trust, Verification};
use crate::pdf::{Obj, parse::P};
use crate::util::{Bytes, decode_text, invalid, pdf_date};
use hayro_interpret::hayro_syntax::object::{Array, Dict, FromBytes, MaybeRef, Name, Null, String as PdfString};
use reader_core::Result;
use std::{collections::HashSet, path::Path, sync::Arc};

#[derive(serde::Serialize, schemars::JsonSchema)]
pub struct SignatureReport {
    pub field: String,
    /// Length of the signed revision, including the /Contents reservation.
    pub signed_bytes: Option<u64>,
    pub later_revision: bool,
    pub reason: Option<String>,
    pub location: Option<String>,
    pub contact: Option<String>,
    #[serde(flatten)]
    pub verification: Verification,
}

impl SignatureReport {
    /// Applies to the signed revision. Later changes have their own coverage.
    pub fn valid(&self) -> bool {
        self.verification.valid()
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
        || report.later_revision
        || report.signed_bytes != Some(length)
        || (options.timestamp.is_some() && report.verification.timestamp != "valid")
        || report.verification.fingerprint.as_deref() != Some(options.identity.fingerprint.as_str())
    {
        return Err(invalid("the signed copy did not pass verification"));
    }
    Ok(())
}

struct Scan<'a> {
    bytes: &'a [u8],
    trust: &'a Trust,
    only: Option<&'a str>,
    fields: HashSet<usize>,
    signatures: HashSet<usize>,
    reports: Vec<SignatureReport>,
}

fn inspect(doc: &EditDoc, trust: &Trust, only: Option<&str>) -> Result<Vec<SignatureReport>> {
    let [src] = doc.sources.as_slice() else { return Err(invalid("verification requires a saved PDF")) };
    if doc.has_overlay() || !doc.st.objs.is_empty() || doc.st.info.is_some() {
        return Err(invalid("save and reopen the edited PDF before verifying signatures"));
    }
    let root = src.root();
    let catalog = src.hayro_dict(root.num, root.gn).ok_or_else(|| invalid("cannot read the PDF catalog"))?;
    let mut scan = Scan { bytes: src.data(), trust, only, fields: HashSet::new(), signatures: HashSet::new(), reports: vec![] };
    if let Some(fields) = catalog.get::<Dict<'_>>(b"AcroForm").and_then(|a| a.get::<Array<'_>>(b"Fields")) {
        for field in fields.iter::<Dict<'_>>() {
            scan.field(field, "", false, 0)?;
        }
    }
    if only.is_none()
        && let Some(perms) = catalog.get::<Dict<'_>>(b"Perms")
        && perms.contains_key(b"DocMDP")
    {
        scan.signature(&perms, b"DocMDP", "DocMDP".into());
    }
    Ok(scan.reports)
}

impl Scan<'_> {
    fn field(&mut self, field: Dict<'_>, parent: &str, inherited: bool, depth: usize) -> Result<()> {
        if !self.fields.insert(field.data().as_ptr().addr()) {
            return Ok(());
        }
        if depth > 64 || self.fields.len() > 100_000 {
            return Err(invalid("the PDF field tree is too large to verify"));
        }
        let name = match field.get::<PdfString<'_>>(b"T") {
            Some(t) if !parent.is_empty() => format!("{parent}.{}", decode_text(t.as_bytes())),
            Some(t) => decode_text(t.as_bytes()),
            None => parent.to_string(),
        };
        let sig = field.get::<Name<'_>>(b"FT").map_or(inherited, |ft| ft.as_str() == "Sig");
        if sig && field.contains_key(b"V") && self.only.is_none_or(|target| target == name) {
            self.signature(&field, b"V", name.clone());
        }
        if let Some(kids) = field.get::<Array<'_>>(b"Kids") {
            for child in kids.iter::<Dict<'_>>() {
                self.field(child, &name, sig, depth + 1)?;
            }
        }
        Ok(())
    }

    fn signature(&mut self, holder: &Dict<'_>, key: &[u8], field: String) {
        if matches!(holder.get_raw::<Null>(key), Some(MaybeRef::NotRef(_))) {
            return;
        }
        let mut report = SignatureReport {
            field,
            signed_bytes: None,
            later_revision: false,
            reason: None,
            location: None,
            contact: None,
            verification: Verification::invalid("malformed signature dictionary"),
        };
        if let Some(sig) = holder.get::<Dict<'_>>(key) {
            // The certification signature is usually also a field value.
            if !self.signatures.insert(sig.data().as_ptr().addr()) {
                return;
            }
            report.verification = self.check(&sig, &mut report);
        }
        self.reports.push(report);
    }

    fn check(&self, sig: &Dict<'_>, report: &mut SignatureReport) -> Verification {
        let text = |key: &[u8]| match sig.get_raw::<PdfString<'_>>(key) {
            Some(MaybeRef::NotRef(s)) => Some(decode_text(s.as_bytes())),
            _ => None,
        };
        report.reason = text(b"Reason");
        report.location = text(b"Location");
        report.contact = text(b"ContactInfo");
        let c = match coverage(self.bytes, sig.data()) {
            Ok(c) => c,
            Err(msg) => return Verification::invalid(msg),
        };
        report.signed_bytes = Some(c.end as u64);
        report.later_revision = c.end < self.bytes.len();
        let cades = match sig.get_raw::<Name<'_>>(b"SubFilter") {
            Some(MaybeRef::NotRef(n)) if n.as_str() == "ETSI.CAdES.detached" => true,
            Some(MaybeRef::NotRef(n)) if n.as_str() == "adbe.pkcs7.detached" => false,
            _ => return Verification::unsupported("unsupported PDF signature subfilter"),
        };
        let parts = [&self.bytes[..c.left], &self.bytes[c.right..c.end]];
        reader_sign::verify(c.cms.as_bytes(), &parts, text(b"M").map(|m| pdf_date(&m)), cades, self.trust)
    }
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
