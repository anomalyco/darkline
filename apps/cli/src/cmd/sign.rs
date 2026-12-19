//! Certificate signing is a direct user action, separate from placing a visual stamp.
use super::{annotate, edit};
use crate::{
    Global,
    input::Input,
    out::{Fail, line, note, print_json, schema},
    secret::PasswordArgs,
    write::{self, WriteReport, Written},
};
use clap::{ArgGroup, Args};
use reader_ops::edit::{
    certificate::{self, Options, Placement, Source, TimestampServer},
    sign,
};
use schemars::JsonSchema;
use serde::Serialize;
use std::path::{Path, PathBuf};

#[derive(Args)]
#[command(group(ArgGroup::new("source").required(true).args(["p12", "pem", "pkcs11", "system"])))]
#[command(group(ArgGroup::new("listing").args(["list", "list_tokens"])))]
#[command(group(ArgGroup::new("placement").args(["field", "rect"])))]
#[command(group(ArgGroup::new("artwork").args(["typed", "image", "strokes"])))]
#[command(group(ArgGroup::new("appearance").multiple(true).args(["typed", "image", "strokes", "show_details"]).requires("placement")))]
#[command(mut_arg("password_stdin", |a| a.help("Read the signing key password or token PIN from the first line of standard input")))]
#[command(mut_arg("password_file", |a| a.help("Read the signing key password or token PIN from the first line of a private file (0600)")))]
pub struct SignArgs {
    /// Unencrypted PDF to sign. The original stays untouched.
    #[arg(required_unless_present = "listing", conflicts_with = "listing")]
    input: Option<String>,
    /// New signed PDF.
    #[arg(short, long, required_unless_present = "listing", conflicts_with = "listing")]
    output: Option<String>,
    /// List certificates without signing. PKCS#11 discovery is public unless --login is given.
    #[arg(long)]
    list: bool,
    /// List PKCS#11 token names and PIN requirements without logging in.
    #[arg(long, requires = "pkcs11", conflicts_with_all = ["password_stdin", "password_file"])]
    list_tokens: bool,
    /// PKCS#12 (.p12 or .pfx) file. Read its password with --password-stdin or --password-file.
    #[arg(long, visible_alias = "pkcs12")]
    p12: Option<PathBuf>,
    /// PEM certificate or chain and its private key. Use --key if the key is in a separate file.
    #[arg(long, value_name = "FILE")]
    pem: Option<PathBuf>,
    /// Separate PEM private key for --pem.
    #[arg(long, value_name = "FILE", requires = "pem")]
    key: Option<PathBuf>,
    /// Absolute path to trusted PKCS#11 middleware. Use the password options for the token PIN.
    #[arg(long, value_name = "MODULE")]
    pkcs11: Option<PathBuf>,
    /// Windows Personal certificate store or macOS Keychain.
    #[arg(long)]
    system: bool,
    #[command(flatten)]
    password: PasswordArgs,
    /// Select by full SHA-256 fingerprint from --list.
    #[arg(long, conflicts_with = "listing")]
    certificate: Option<String>,
    /// Exact PKCS#11 token name from --list-tokens.
    #[arg(long, value_name = "NAME", requires = "pkcs11", conflicts_with = "list_tokens")]
    token: Option<String>,
    /// Log in to --token before discovering private certificates for --list or signing.
    #[arg(long, requires = "token", conflicts_with = "list_tokens")]
    login: bool,
    /// Reason for signing, recorded in the PDF.
    #[arg(long, conflicts_with = "listing")]
    reason: Option<String>,
    /// Signing location, recorded in the PDF.
    #[arg(long, conflicts_with = "listing")]
    location: Option<String>,
    /// Signer's contact information, recorded in the PDF.
    #[arg(long, conflicts_with = "listing")]
    contact: Option<String>,
    /// Timestamp with this RFC 3161 server (PAdES B-T). Otherwise sign offline (B-B).
    #[arg(long, value_name = "URL", conflicts_with = "listing")]
    timestamp: Option<String>,
    /// Trust this PEM root for timestamp verification instead of the bundled roots.
    #[arg(long, requires = "timestamp", value_name = "PEM")]
    timestamp_root: Option<PathBuf>,
    /// Fill a named empty signature field. Otherwise create a new field.
    #[arg(long, conflicts_with = "listing")]
    field: Option<String>,
    /// Page for a new visible signature, from 1 (default 1).
    #[arg(long, requires = "rect")]
    page: Option<usize>,
    /// Signature area in points from top left. Supply artwork or --show-details. With neither --field nor --box the signature is invisible.
    #[arg(long = "box", value_name = "X,Y,W,H", requires = "appearance", conflicts_with = "listing")]
    rect: Option<String>,
    /// Show the signer name, date and any reason and location in --field or --box, with or without artwork.
    #[arg(long, conflicts_with = "listing")]
    show_details: bool,
    /// Handwritten appearance from text, for --box or --field.
    #[arg(long, conflicts_with = "listing")]
    typed: Option<String>,
    /// Appearance from a PNG or JPEG.
    #[arg(long, conflicts_with = "listing")]
    image: Option<String>,
    /// Appearance from drawn strokes, as in annotate sign.
    #[arg(long, conflicts_with = "listing")]
    strokes: Option<String>,
}

#[derive(Serialize, JsonSchema)]
pub struct Tokens {
    schema: String,
    tokens: Vec<Token>,
}

#[derive(Serialize, JsonSchema)]
struct Token {
    name: String,
    needs_pin: bool,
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
        if (self.login || self.token.is_some()) && self.pkcs11.is_none() {
            return Err(Fail::usage("--login and --token require --pkcs11"));
        }
        if let Some(path) = &self.p12 {
            return Ok(Source::Pkcs12(path.clone()));
        }
        if let Some(certificates) = &self.pem {
            return Ok(Source::Pem { certificates: certificates.clone(), key: self.key.clone() });
        }
        if let Some(path) = &self.pkcs11 {
            if self.login {
                let token = self.token.as_ref().filter(|name| !name.trim().is_empty()).ok_or_else(|| {
                    Fail::usage("--login requires a token name").hint("use --list-tokens, then pass --token with the exact name")
                })?;
                return Ok(Source::Pkcs11Login { module: path.clone(), token: token.clone() });
            }
            return Ok(Source::Pkcs11(path.clone()));
        }
        #[cfg(any(windows, target_os = "macos"))]
        return Ok(Source::System);
        #[cfg(not(any(windows, target_os = "macos")))]
        Err(Fail::usage("choose --p12, --pem or --pkcs11 on this platform"))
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
        sig.map(Some).map_err(Fail::from)
    }
}

pub fn run(a: &SignArgs, g: &Global) -> Result<(), Fail> {
    if a.list_tokens {
        let module = a.pkcs11.as_deref().ok_or_else(|| Fail::usage("--list-tokens requires --pkcs11"))?;
        let tokens = certificate::tokens(module).map_err(|e| Fail::new("certificate", 2, e.to_string()))?;
        if g.json {
            let tokens = tokens.into_iter().map(|t| Token { name: t.name, needs_pin: t.needs_pin }).collect();
            return print_json(&Tokens { schema: schema("pkcs11-tokens"), tokens });
        }
        if tokens.is_empty() {
            note("no PKCS#11 tokens found");
        }
        for token in tokens {
            line(format!("{}  {}", token.name, if token.needs_pin { "PIN required" } else { "no CLI PIN required" }))?;
        }
        return Ok(());
    }
    let source = a.source()?;
    // Public discovery never needs the signing PIN, even when one was supplied.
    let public = a.pkcs11.is_some() && !a.login;
    let password = if public && a.list { None } else { a.password.get()? };
    let credentials = if public { "" } else { password.unwrap_or_default() };
    let mut ids = source.identities(credentials).map_err(|e| {
        let fail = Fail::new("certificate", 2, e.to_string());
        if public && e.is::<certificate::NoIdentities>() {
            fail.hint("for private certificates, use --list-tokens, then retry with --login --token NAME")
        } else {
            fail
        }
    })?;
    if let Some(token) = &a.token {
        ids.retain(|id| id.token.as_ref() == Some(token));
    }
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
    if ids.is_empty() {
        return Err(Fail::usage("no matching signing certificate or token").hint("check the fingerprint and token with --list"));
    }
    let [identity] = ids.as_slice() else {
        return Err(Fail::usage("select one identity with --certificate and its SHA-256 fingerprint from --list")
            .hint("if the same certificate appears on multiple tokens, also give --token with the exact token string from --list"));
    };
    let input = a.input.as_deref().ok_or_else(|| Fail::usage("give a PDF to sign"))?;
    let output = a.output.as_deref().filter(|p| *p != "-").ok_or_else(|| Fail::usage("give a new file path with --output"))?;
    let pdf = Input::open(input, None)?;
    let doc = match edit::open(&pdf, None) {
        Ok(doc) if !doc.source(0).trailer.encrypted => doc,
        Err(e) if e.code != "encrypted" => return Err(e),
        _ => {
            return Err(Fail::new("encrypted", 5, "signing requires an unencrypted PDF")
                .file(input)
                .hint("use `decrypt` to make a separate copy, then sign that copy"));
        }
    };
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
    let options = Options {
        identity,
        pin: password,
        timestamp: timestamp.as_ref(),
        placement,
        appearance: appearance.as_ref(),
        reason: a.reason.as_deref().unwrap_or_default(),
        location: a.location.as_deref().unwrap_or_default(),
        contact: a.contact.as_deref().unwrap_or_default(),
        show_details: a.show_details,
    };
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
