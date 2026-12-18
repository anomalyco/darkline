//! Certificate signing is a direct user action, separate from placing a visual stamp.
use super::{annotate, edit};
use crate::{
    Global,
    input::Input,
    out::{Fail, line, print_json, schema},
    secret::PasswordArgs,
    write::{self, WriteReport, Written},
};
use clap::{ArgGroup, Args};
use reader_ops::edit::{
    EditDoc,
    certificate::{self, Options, Placement, Source, TimestampServer},
    sign,
};
use schemars::JsonSchema;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Args)]
#[command(group(ArgGroup::new("source").required(true).args(["p12", "pkcs11", "system"])))]
#[command(group(ArgGroup::new("appearance").args(["typed", "image", "strokes"])))]
pub struct SignArgs {
    /// PDF to sign. The original stays untouched.
    #[arg(required_unless_present = "list", conflicts_with = "list")]
    input: Option<String>,
    /// New signed PDF.
    #[arg(short, long, required_unless_present = "list", conflicts_with = "list")]
    output: Option<String>,
    /// Show subjects, issuers and SHA-256 certificate fingerprints, without signing.
    #[arg(long)]
    list: bool,
    /// PKCS#12 (.p12 or .pfx) file. Read its password with --password-stdin or --password-file.
    #[arg(long, visible_alias = "pkcs12")]
    p12: Option<PathBuf>,
    /// Absolute path to trusted PKCS#11 middleware. Use the password options for the token PIN.
    #[arg(long, value_name = "MODULE")]
    pkcs11: Option<PathBuf>,
    /// Windows Personal certificate store or macOS Keychain.
    #[arg(long)]
    system: bool,
    #[command(flatten)]
    password: PasswordArgs,
    /// Select by full SHA-256 fingerprint (required with multiple identities).
    #[arg(long, conflicts_with = "list")]
    certificate: Option<String>,
    /// Timestamp with this RFC 3161 server (PAdES B-T). Otherwise sign offline (B-B).
    #[arg(long, value_name = "URL", conflicts_with = "list")]
    timestamp: Option<String>,
    /// Trust this PEM root for timestamp verification instead of the bundled roots.
    #[arg(long, requires = "timestamp", value_name = "PEM")]
    timestamp_root: Option<PathBuf>,
    /// Fill a named empty signature field. Otherwise create a new field.
    #[arg(long, conflicts_with_all = ["rect", "list"])]
    field: Option<String>,
    /// Page for a new visible signature, from 1 (default 1).
    #[arg(long, requires = "rect")]
    page: Option<usize>,
    /// Visual signature area in points from top left. Without a field or box the signature is invisible.
    #[arg(long = "box", value_name = "X,Y,W,H", requires = "appearance", conflicts_with = "list")]
    rect: Option<String>,
    /// Handwritten appearance from text, for --box or --field.
    #[arg(long, conflicts_with = "list")]
    typed: Option<String>,
    /// Appearance from a PNG or JPEG.
    #[arg(long, conflicts_with = "list")]
    image: Option<String>,
    /// Appearance from drawn strokes, as in annotate sign.
    #[arg(long, conflicts_with = "list")]
    strokes: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Certificates {
    schema: String,
    certificates: Vec<Certificate>,
}

#[derive(Serialize, JsonSchema)]
struct Certificate {
    subject: String,
    issuer: String,
    fingerprint: String,
    expires: String,
    token: Option<String>,
}

impl SignArgs {
    fn source(&self) -> Result<Source, Fail> {
        if let Some(path) = &self.p12 {
            return Ok(Source::Pkcs12(path.clone()));
        }
        if let Some(path) = &self.pkcs11 {
            return Ok(Source::Pkcs11(path.clone()));
        }
        #[cfg(any(windows, target_os = "macos"))]
        return Ok(Source::System);
        #[cfg(not(any(windows, target_os = "macos")))]
        Err(Fail::usage("choose --p12 or --pkcs11 on this platform"))
    }

    fn appearance(&self) -> Result<Option<sign::Signature>, Fail> {
        let color = [0.05, 0.1, 0.35];
        let sig = if let Some(name) = &self.typed {
            sign::typed(name, annotate::SIGNATURE_FONT, color)
        } else if let Some(strokes) = &self.strokes {
            sign::drawn(&annotate::strokes_of(strokes)?, 2.5, color)
        } else if let Some(path) = &self.image {
            sign::image(path, &std::fs::read(path).map_err(|e| Fail::io(e.to_string()))?)
        } else {
            return Ok(None);
        };
        if self.field.is_none() && self.rect.is_none() {
            return Err(Fail::usage("give --box or --field for a visible signature"));
        }
        sig.map(Some).map_err(Fail::from)
    }
}

pub fn run(a: &SignArgs, g: &Global) -> Result<(), Fail> {
    let source = a.source()?;
    let password = a.password.get()?;
    let mut ids = source.identities(password.unwrap_or_default()).map_err(|e| Fail::new("certificate", 2, e.to_string()))?;
    if a.list {
        let certificates = ids
            .into_iter()
            .map(|id| Certificate {
                subject: id.subject,
                issuer: id.issuer,
                fingerprint: id.fingerprint,
                expires: id.expires,
                token: id.token,
            })
            .collect::<Vec<_>>();
        if g.json {
            return print_json(&Certificates { schema: schema("certificates"), certificates });
        }
        for id in certificates {
            line(format!("{}  {}  {}  {}  {}", id.fingerprint, id.subject, id.issuer, id.expires, id.token.unwrap_or_default()))?;
        }
        return Ok(());
    }
    if let Some(fp) = &a.certificate {
        ids.retain(|id| id.fingerprint.eq_ignore_ascii_case(fp));
    }
    let [identity] = ids.as_slice() else {
        return Err(Fail::usage("select one signing identity with --certificate and the SHA-256 fingerprint from --list"));
    };
    let input = a.input.as_deref().ok_or_else(|| Fail::usage("give a PDF to sign"))?;
    let output = a.output.as_deref().filter(|p| *p != "-").ok_or_else(|| Fail::usage("give a new file path with --output"))?;
    let pdf = Input::open(input, None)?;
    let doc = EditDoc::open(edit::source(&pdf, None, 0)?);
    let pages = doc.page_count();
    let signatures = doc.signatures() + 1;
    let appearance = a.appearance()?;
    let placement = if let Some(name) = &a.field {
        Placement::Field(name.clone())
    } else if let Some(rect) = &a.rect {
        let page = a.page.unwrap_or(1).checked_sub(1).ok_or_else(|| Fail::usage("page numbers start at 1"))?;
        Placement::New { page, rect: annotate::box_of(rect, "--box")? }
    } else {
        Placement::Invisible
    };
    let timestamp = a
        .timestamp
        .as_deref()
        .map(|url| TimestampServer::new(url, a.timestamp_root.as_deref()))
        .transpose()
        .map_err(|e| Fail::usage(format!("timestamp: {e}")))?;
    let options = Options { identity, pin: password, timestamp: timestamp.as_ref(), placement, appearance: appearance.as_ref() };
    let (field, bytes) = certificate::sign_copy(doc, Path::new(output), options).map_err(Fail::from)?;
    let mut report = WriteReport::new("sign", vec![input.into()], false);
    report.outputs.push(Written {
        path: output.into(),
        bytes,
        pages,
        signatures: Some(signatures),
        mode: Some("incremental".into()),
        reason: Some("certificate signature".into()),
        source_pages: None,
    });
    report.details = serde_json::json!({"field": field, "fingerprint": identity.fingerprint, "profile": if timestamp.is_some() { "PAdES-B-T" } else { "PAdES-B-B" }});
    write::report(report, g.json)
}
