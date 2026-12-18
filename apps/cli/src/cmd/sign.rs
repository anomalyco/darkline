//! `sign`: a certificate signature (PAdES) appended to a document, invisible or drawn in a box;
//! `signatures`: every signature in a document checked.

use crate::Global;
use crate::input::Input;
use crate::out::{Fail, line, print_json, schema};
use clap::Args;
use reader_ops::edit::pades::{self, Integrity, SignOptions, SignReport, SignatureCheck, Signer};
use schemars::JsonSchema;
use serde::Serialize;

#[derive(Args, Debug)]
pub struct SignArgs {
    /// The PDF to sign.
    #[arg(value_name = "FILE")]
    pub file: String,
    /// The signing certificate: a PKCS#12 file (.p12, .pfx) holding the private key, or PEM
    /// certificates (with --key).
    #[arg(long, value_name = "PATH")]
    pub cert: String,
    /// The private key in PEM (PKCS#8 or PKCS#1), when --cert is PEM.
    #[arg(long, value_name = "PATH")]
    pub key: Option<String>,
    /// Read the PKCS#12 file's password from standard input (its first line).
    #[arg(long, conflicts_with = "cert_password_file")]
    pub cert_password_stdin: bool,
    /// Read the PKCS#12 file's password from this file (its first line; keep it 0600).
    #[arg(long, value_name = "PATH")]
    pub cert_password_file: Option<String>,
    /// Sign this field: an empty signature field of the form, or a new field's name.
    #[arg(long, value_name = "NAME")]
    pub field: Option<String>,
    /// Draw the signature on this page (1-based), in --box.
    #[arg(long, value_name = "N", requires = "rect")]
    pub page: Option<usize>,
    /// Where it's drawn: x,y,w,h in points from the displayed page's top-left. Without --page
    /// and --box the signature is invisible (it shows in a reader's signature panel).
    #[arg(long = "box", value_name = "X,Y,W,H", requires = "page")]
    pub rect: Option<String>,
    /// A handwritten signature (PNG or JPEG) drawn beside the certificate's details.
    #[arg(long, value_name = "PATH", requires = "page")]
    pub image: Option<String>,
    #[arg(long)]
    pub reason: Option<String>,
    #[arg(long)]
    pub location: Option<String>,
    #[arg(long)]
    pub contact: Option<String>,
    /// An RFC 3161 timestamp authority's URL: the signature's time comes from it (PAdES B-T).
    #[arg(long, value_name = "URL")]
    pub timestamp: Option<String>,
    /// Where the signed file goes (`-`: stdout).
    #[arg(short, long, value_name = "PATH")]
    pub output: Option<String>,
    /// Replace the input with the signed file, atomically.
    #[arg(long, conflicts_with = "output")]
    pub in_place: bool,
}

/// `reader.sign/1`
#[derive(Serialize, JsonSchema)]
pub struct SignDoc {
    schema: String,
    file: String,
    output: String,
    #[serde(flatten)]
    report: SignReport,
}

fn read(path: &str) -> Result<Vec<u8>, Fail> {
    crate::confine::read(path)?;
    std::fs::read(path).map_err(|e| Fail::io(format!("{path}: {e}")))
}

fn signer(a: &SignArgs) -> Result<Signer, Fail> {
    let cert = read(&a.cert)?;
    let bad = |e: reader_core::Error| Fail::from(e).file(&a.cert);
    if let Some(k) = &a.key {
        let key = String::from_utf8(read(k)?).map_err(|_| Fail::usage(format!("{k} isn't PEM text")))?;
        let certs = String::from_utf8(cert).map_err(|_| Fail::usage(format!("{} isn't PEM text: a PKCS#12 file is given without --key", a.cert)))?;
        return Signer::from_pem(&key, &certs).map_err(bad);
    }
    if cert.starts_with(b"-----BEGIN") {
        let text = String::from_utf8_lossy(&cert).into_owned();
        return Signer::from_pem(&text, &text).map_err(bad);
    }
    let password = match (&a.cert_password_file, a.cert_password_stdin) {
        (Some(p), _) => crate::secret::from_file(p)?,
        (None, true) => crate::secret::from_stdin()?,
        (None, false) => return Err(Fail::usage("a PKCS#12 file needs its password: --cert-password-stdin or --cert-password-file PATH")),
    };
    Signer::from_pkcs12(&cert, &password).map_err(bad)
}

pub fn run(a: &SignArgs, g: &Global) -> Result<(), Fail> {
    let out = match (&a.output, a.in_place) {
        (Some(o), _) => {
            crate::write::check_not_input(o, std::slice::from_ref(&a.file))?;
            o.clone()
        }
        (None, true) => {
            crate::confine::write(&a.file)?;
            a.file.clone()
        }
        (None, false) => return Err(Fail::usage("say where to write: -o OUT.pdf (or -o - for stdout, or --in-place)")),
    };
    let signer = signer(a)?;
    let input = Input::open(&a.file, None)?;
    let place = match (a.page, &a.rect) {
        (Some(p), Some(r)) if p >= 1 => Some((p - 1, super::form::box_of(r)?)),
        (Some(_), Some(_)) => return Err(Fail::usage("--page is 1-based")),
        _ => None,
    };
    let ink = match &a.image {
        Some(p) => Some(reader_ops::edit::sign::image(p, &read(p)?).map_err(|e| Fail::from(e).file(p))?),
        None => None,
    };
    let o = SignOptions { field: a.field.clone(), place, reason: a.reason.clone(), location: a.location.clone(), contact: a.contact.clone(), ink, timestamp_url: a.timestamp.clone(), time: None };
    let (bytes, report) = pades::sign(input.bytes.as_ref().as_ref(), &signer, &o).map_err(|e| Fail::from(e).file(&a.file))?;
    crate::write::write_file(&out, &bytes)?;
    let doc = SignDoc { schema: schema("sign"), file: input.name.clone(), output: out.clone(), report };
    if out == "-" {
        crate::out::note(serde_json::to_string(&doc).unwrap_or_default());
    } else if g.json {
        print_json(&doc)?;
    } else {
        let r = &doc.report;
        line(format!("signed:    {} → {} ({} bytes)", doc.file, doc.output, r.bytes))?;
        line(format!("signer:    {} (issued by {})", r.signer.name, r.signer.issuer))?;
        line(format!("field:     {}{}", r.field, r.page.map(|p| format!(", drawn on page {p}")).unwrap_or_else(|| ", invisible".into())))?;
        line(format!("time:      {}{}", r.signed_at, r.timestamp_authority.as_ref().map(|t| format!(" (timestamped by {t})")).unwrap_or_default()))?;
        line(format!("format:    PAdES {} ({})", r.level, r.sub_filter))?;
    }
    Ok(())
}

#[derive(Args, Debug)]
pub struct SignaturesArgs {
    /// The PDF whose signatures to check.
    #[arg(value_name = "FILE")]
    pub file: String,
}

/// `reader.signatures/1`
#[derive(Serialize, JsonSchema)]
pub struct SignaturesDoc {
    schema: String,
    file: String,
    signatures: Vec<SignatureCheck>,
}

pub fn signatures(a: &SignaturesArgs, g: &Global) -> Result<(), Fail> {
    let input = Input::open(&a.file, None)?;
    let checks = pades::verify(input.bytes.as_ref().as_ref()).map_err(|e| Fail::from(e).file(&a.file))?;
    let bad = checks.iter().any(|c| c.integrity != Integrity::Valid);
    let doc = SignaturesDoc { schema: schema("signatures"), file: input.name.clone(), signatures: checks };
    if g.json {
        print_json(&doc)?;
    } else if doc.signatures.is_empty() {
        line(format!("{}: no signatures", doc.file))?;
    } else {
        for c in &doc.signatures {
            let verdict = match c.integrity {
                Integrity::Valid if c.covers_whole_file => "VALID, and the document hasn't changed since".to_string(),
                Integrity::Valid => format!("VALID for the revision it signed ({} bytes added after it)", c.bytes_after),
                Integrity::Modified => "INVALID: the document changed after it was signed".into(),
                Integrity::BadSignature => "INVALID: the signature doesn't match its certificate".into(),
                Integrity::Unsupported => format!("NOT CHECKED: {}", c.detail.as_deref().unwrap_or("unsupported")),
                Integrity::Malformed => format!("BROKEN: {}", c.detail.as_deref().unwrap_or("doesn't read")),
            };
            line(format!("{}{}: {verdict}", c.field, c.page.map(|p| format!(" (page {p})")).unwrap_or_default()))?;
            if let Some(s) = &c.signer {
                line(format!("  signer:      {}", s.name))?;
                line(format!("  issued by:   {}", s.issuer))?;
                line(format!("  valid:       {} to {}{}", s.not_before, s.not_after, match c.certificate_valid_then {
                    Some(false) => " (NOT valid when signed)",
                    _ => "",
                }))?;
            }
            if let Some(t) = &c.signed_at {
                line(format!("  signed at:   {t} (the signer's clock)"))?;
            }
            if let Some(t) = &c.timestamp {
                line(format!("  timestamp:   {} by {}{}", t.time.as_deref().unwrap_or("?"), t.authority.as_deref().unwrap_or("?"), if t.valid { "" } else { " (DOESN'T VERIFY)" }))?;
            }
            for (k, v) in [("reason", &c.reason), ("location", &c.location)] {
                if let Some(v) = v {
                    line(format!("  {k:<12} {v}"))?;
                }
            }
            line(format!("  chain:       {}{}", c.chain.join(" ← "), if c.chain_complete { " (complete; trust in its root not checked)" } else { " (incomplete: the issuers aren't all in the file)" }))?;
        }
    }
    if bad { Err(Fail { reported: true, ..Fail::new("invalid_signature", 1, "") }) } else { Ok(()) }
}
