//! Verify each signed revision, including signatures followed by later updates.
use crate::{
    Global, confine,
    input::Input,
    out::{Fail, line, print_json, schema},
    secret::PasswordArgs,
};
use clap::Args;
use reader_ops::edit::certificate::{self, SignatureReport, Trust};
use schemars::JsonSchema;
use serde::Serialize;
use std::path::Path;

#[derive(Args)]
pub struct SignaturesArgs {
    /// PDF to verify, or `-` for standard input.
    file: String,
    #[command(flatten)]
    password: PasswordArgs,
    /// Verify the signer certificate chain against this PEM root. Otherwise signer trust is unchecked.
    #[arg(long, value_name = "FILE")]
    trust_root: Option<String>,
    /// Verify timestamps against this PEM root instead of the bundled roots.
    #[arg(long, value_name = "FILE")]
    timestamp_root: Option<String>,
}

/// `reader.signatures/1`
#[derive(Serialize, JsonSchema)]
pub struct SignaturesDoc {
    schema: String,
    file: String,
    signatures: Vec<SignatureReport>,
}

pub fn run(a: &SignaturesArgs, g: &Global) -> Result<(), Fail> {
    for path in a.trust_root.iter().chain(&a.timestamp_root) {
        confine::read(path)?;
    }
    let trust = Trust::new(a.trust_root.as_deref().map(Path::new), a.timestamp_root.as_deref().map(Path::new))
        .map_err(|e| Fail::usage(format!("verification root: {e}")))?;
    let password = a.password.get()?;
    let input = Input::open(&a.file, password)?;
    let doc = super::edit::open(&input, password)?;
    let signatures = certificate::verify(&doc, &trust).map_err(|e| Fail::from(e).file(&a.file))?;
    let valid = signatures.iter().all(SignatureReport::valid);
    if g.json {
        print_json(&SignaturesDoc { schema: schema("signatures"), file: a.file.clone(), signatures })?;
    } else if signatures.is_empty() {
        line("No signatures.")?;
    } else {
        for signature in &signatures {
            show(signature)?;
        }
    }
    if valid { Ok(()) } else { Err(Fail { reported: true, ..Fail::new("verification_failed", 1, "") }) }
}

fn show(s: &SignatureReport) -> Result<(), Fail> {
    let v = &s.verification;
    // A field name or reason supplied by the PDF must not print a second status line.
    let detail = |label: &str, value: &str| line(format!("  {label:<21} {}", value.escape_debug()));
    line(format!("Signature field {}", s.field.escape_debug()))?;
    detail("Integrity", &v.integrity)?;
    if let Some(bytes) = s.signed_bytes {
        detail("Signed bytes", &bytes.to_string())?;
    }
    detail("Later revision", if s.later_revision { "yes" } else { "no" })?;
    if let Some(valid) = v.certificate_valid {
        let label = match v.certificate_time_source.as_deref() {
            Some("timestamp") => "Valid at timestamp",
            Some("signing_time") => "Valid at claimed time",
            _ => "Valid now",
        };
        detail(label, if valid { "yes" } else { "no" })?;
    }
    detail("Signer trust", if v.trust == "not_checked" { "not checked" } else { &v.trust })?;
    if v.trust != "not_checked" {
        detail("Chain checked at", if v.timestamp == "valid" { "timestamp" } else { "current time" })?;
        detail("Revocation", "not checked")?;
    }
    detail("Timestamp", &v.timestamp)?;
    for (label, value) in [
        ("Timestamp time", &v.timestamp_time),
        ("Signer", &v.signer),
        ("SHA-256 fingerprint", &v.fingerprint),
        ("Signing time", &v.signing_time),
        ("Reason", &s.reason),
        ("Location", &s.location),
        ("Contact", &s.contact),
        ("Error", &v.error),
    ] {
        if let Some(value) = value {
            detail(label, value)?;
        }
    }
    for subject in &v.chain {
        detail("Embedded certificate", subject)?;
    }
    Ok(())
}
