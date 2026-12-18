//! Detached CMS verification is independent of trust. In particular, a root bundled
//! with the signer's certificate is never an instruction to trust that signer.
use super::{Oid, Result, TimestampServer, check_usage, detached::*, timestamp::*};
use cms::{cert::CertificateChoices, content_info::ContentInfo, signed_data::SignerIdentifier};
use der::{DateTime, Decode, Encode, asn1::OctetString};
use rustls_pki_types::{CertificateDer, UnixTime, pem::PemObject};
use schemars::JsonSchema;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};
use x509_cert::{
    ext::pkix::{KeyUsage, SubjectKeyIdentifier},
    time::Time,
};

const SIGNING_TIME: Oid = Oid::new_unwrap("1.2.840.113549.1.9.5");
const SIGNATURE_TIMESTAMP: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.14");

#[derive(Default)]
pub struct Trust {
    signer: Option<CertificateDer<'static>>,
    timestamp: Option<CertificateDer<'static>>,
}

impl Trust {
    pub fn new(signer: Option<&Path>, timestamp: Option<&Path>) -> Result<Self> {
        let read = |path: &Path| -> Result<_> {
            let der = CertificateDer::from_pem_file(path)?;
            webpki::anchor_from_trusted_cert(&der)?;
            Ok(der)
        };
        Ok(Self { signer: signer.map(read).transpose()?, timestamp: timestamp.map(read).transpose()? })
    }

    pub fn for_signing(server: Option<&TimestampServer>) -> Self {
        Self { signer: None, timestamp: server.and_then(|s| s.root.clone()) }
    }
}

#[derive(Serialize, JsonSchema)]
pub struct Verification {
    pub integrity: String,
    pub signer: Option<String>,
    pub fingerprint: Option<String>,
    pub signing_time: Option<String>,
    pub certificate_valid: Option<bool>,
    pub certificate_time_source: Option<String>,
    pub trust: String,
    pub chain: Vec<String>,
    pub timestamp: String,
    pub timestamp_time: Option<String>,
    pub error: Option<String>,
}

impl Verification {
    fn new(status: &str, error: Option<String>) -> Self {
        Self {
            integrity: status.into(),
            signer: None,
            fingerprint: None,
            signing_time: None,
            certificate_valid: None,
            certificate_time_source: None,
            trust: "not_checked".into(),
            chain: vec![],
            timestamp: "absent".into(),
            timestamp_time: None,
            error,
        }
    }
    pub fn invalid(error: impl Into<String>) -> Self {
        Self::new("invalid", Some(error.into()))
    }
    pub fn unsupported(error: impl Into<String>) -> Self {
        Self::new("unsupported", Some(error.into()))
    }
    pub fn valid(&self) -> bool {
        self.integrity == "valid"
            && self.certificate_valid == Some(true)
            && self.trust != "untrusted"
            && matches!(self.timestamp.as_str(), "absent" | "valid")
            && self.error.is_none()
    }
}

pub fn verify(cms: &[u8], parts: &[&[u8]], claimed_time: Option<String>, cades: bool, trust: &Trust) -> Verification {
    let mut report = Verification::new("invalid", None);
    report.signing_time = claimed_time;
    if let Err(e) = check(&mut report, cms, parts, cades, trust) {
        let message = e.to_string();
        if message.starts_with("unsupported ") {
            report.integrity = "unsupported".into();
        }
        report.error = Some(message);
    }
    report
}

fn check(report: &mut Verification, cms: &[u8], parts: &[&[u8]], cades: bool, trust: &Trust) -> Result<()> {
    let (token, padding) = ContentInfo::from_der_partial(cms)?;
    if padding.iter().any(|&b| b != 0) {
        return Err("unexpected data after CMS signature".into());
    }
    let data = signed_data(&token)?;
    if data.encap_content_info.econtent_type != DATA || data.encap_content_info.econtent.is_some() {
        return Err("expected a detached document signature".into());
    }
    if data.signer_infos.0.len() != 1 {
        return Err("unsupported number of CMS signers".into());
    }
    let signer = data.signer_infos.0.get(0).ok_or("missing signer")?;
    let attrs = signer.signed_attrs.as_ref().ok_or("unsupported signature without signed attributes")?;
    if require(attrs, CONTENT_TYPE)?.decode_as::<Oid>()? != DATA {
        return Err("incorrect CMS content type".into());
    }
    let mut leaf = None;
    let mut chain = vec![];
    for choice in data.certificates.as_ref().ok_or("missing embedded certificates")?.0.iter() {
        let CertificateChoices::Certificate(cert) = choice else { continue };
        let tbs = cert.tbs_certificate();
        let matches = match &signer.sid {
            SignerIdentifier::IssuerAndSerialNumber(id) => tbs.issuer() == &id.issuer && tbs.serial_number() == &id.serial_number,
            SignerIdentifier::SubjectKeyIdentifier(id) => tbs.get_extension::<SubjectKeyIdentifier>()?.is_some_and(|(_, ski)| &ski == id),
        };
        let der = CertificateDer::from(cert.to_der()?);
        report.chain.push(tbs.subject().to_string());
        if matches {
            if leaf.replace((cert, der)).is_some() {
                return Err("ambiguous CMS signing certificate".into());
            }
        } else if tbs.get_extension::<KeyUsage>()?.is_none_or(|(_, u)| u.key_cert_sign()) {
            chain.push(der);
        }
    }
    let (cert, der) = leaf.ok_or("CMS signing certificate not found")?;
    let tbs = cert.tbs_certificate();
    report.signer = Some(tbs.subject().to_string());
    report.fingerprint = Some(hex::encode(Sha256::digest(der.as_ref())));
    if cades || attrs.iter().any(|a| matches!(a.oid, SIGNING_CERT | SIGNING_CERT_V2)) {
        binding(attrs, der.as_ref())?;
    }
    let end = webpki::EndEntityCert::try_from(&der)?;
    verify_signature(&end, signer, &attrs.to_der()?)?;
    if require(attrs, MESSAGE_DIGEST)?.decode_as::<OctetString>()?.as_bytes() != hash_parts(signer.digest_alg.oid, parts)? {
        return Err("signed PDF bytes have changed".into());
    }
    if attrs.iter().any(|a| a.oid == SIGNING_TIME) {
        let when = Time::from_der(&require(attrs, SIGNING_TIME)?.to_der()?)?;
        report.signing_time = Some(when.to_date_time().to_string());
    }
    report.integrity = "valid".into();

    // Only a separately authenticated timestamp can replace the signer's claimed time.
    let mut at = None;
    if let Some(unsigned) = &signer.unsigned_attrs
        && unsigned.iter().any(|a| a.oid == SIGNATURE_TIMESTAMP)
    {
        let stamp = (|| -> Result<UnixTime> {
            let token = require(unsigned, SIGNATURE_TIMESTAMP)?.decode_as::<ContentInfo>()?;
            verify_signature_timestamp(&token, signer.signature.as_bytes(), trust.timestamp.as_ref())
        })();
        match stamp {
            Ok(when) => {
                report.timestamp = "valid".into();
                report.timestamp_time = Some(DateTime::from_unix_duration(Duration::from_secs(when.as_secs()))?.to_string());
                at = Some(when);
            }
            Err(e) => {
                let msg = e.to_string();
                report.timestamp = if msg.starts_with("untrusted ") {
                    "untrusted"
                } else if msg.starts_with("unsupported ") {
                    "unsupported"
                } else {
                    "invalid"
                }
                .into();
                report.error = Some(msg);
            }
        }
    }
    let claimed = (|| {
        let time = time::OffsetDateTime::parse(report.signing_time.as_deref()?, &time::format_description::well_known::Rfc3339).ok()?;
        Some(UnixTime::since_unix_epoch(Duration::from_secs(time.unix_timestamp().try_into().ok()?)))
    })();
    // Report validity at the claimed time, but never let a signer backdate a
    // trust decision. Only an authenticated timestamp establishes past trust.
    let trusted_time = at.unwrap_or_else(UnixTime::now);
    let (when, source) = match (at, claimed) {
        (Some(t), _) => (t, "timestamp"),
        (_, Some(t)) => (t, "signing_time"),
        _ => (trusted_time, "current_time"),
    };
    let valid = tbs.validity();
    report.certificate_time_source = Some(source.into());
    report.certificate_valid =
        Some((valid.not_before.to_unix_duration().as_secs()..=valid.not_after.to_unix_duration().as_secs()).contains(&when.as_secs()));
    let mut allowed = check_usage(cert, None)?;
    if let Some(root) = &trust.signer {
        let anchor = webpki::anchor_from_trusted_cert(root)?;
        let trusted = allowed.any(|usage| {
            end.verify_for_usage(
                webpki::ALL_VERIFICATION_ALGS,
                std::slice::from_ref(&anchor),
                &chain,
                trusted_time,
                webpki::KeyUsage::required_if_present(usage.as_bytes()),
                None,
                None,
            )
            .is_ok()
        });
        report.trust = if trusted { "trusted" } else { "untrusted" }.into();
    }
    Ok(())
}
