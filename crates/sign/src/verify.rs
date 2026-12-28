//! Detached CMS verification is independent of trust. In particular, a root bundled
//! with the signer's certificate is never an instruction to trust that signer.
use super::{Oid, Result, TimestampServer, check_usage, cms_ber::decode_cms, detached::*, timestamp::*};
use cms::{
    cert::CertificateChoices,
    signed_data::{CertificateSet, SignerIdentifier},
};
use der::{DateTime, Decode, Encode, asn1::OctetString};
use rustls_pki_types::{CertificateDer, TrustAnchor, UnixTime, pem::PemObject};
use schemars::JsonSchema;
use serde::Serialize;
use sha2::{Digest, Sha256};
use std::{path::Path, time::Duration};
use x509_cert::{
    Certificate,
    ext::pkix::{AuthorityKeyIdentifier, KeyUsage, SubjectKeyIdentifier, name::GeneralName},
    time::Time,
};

const SIGNING_TIME: Oid = Oid::new_unwrap("1.2.840.113549.1.9.5");
const SIGNATURE_TIMESTAMP: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.2.14");

#[derive(Clone)]
enum Roots {
    System(Vec<TrustAnchor<'static>>),
    Explicit(TrustAnchor<'static>),
}

/// The default checks the signed bytes and certificate, without requiring the
/// author of a freshly signed copy to be in the machine's trust store.
#[derive(Clone, Default)]
pub struct Trust {
    signer: Option<Roots>,
    pub(crate) timestamp: Option<CertificateDer<'static>>,
    pub(crate) eutl: Option<std::sync::Arc<super::eutl::EutlStore>>,
    intermediates: Vec<CertificateDer<'static>>,
    crls: Vec<Vec<u8>>,
    raw_ocsps: Vec<Vec<u8>>,
    ocsps: Vec<super::ocsp::Response>,
    /// Fetch missing revocation material over the network when asked by the caller.
    fetch: bool,
    /// An explicitly chosen signer root, kept as given for a fetch's issuer lookup.
    explicit_root: Option<Vec<u8>>,
}

impl Trust {
    /// An explicit root replaces the system store. Load once per inspection so
    /// every signature in a document is checked against the same roots.
    pub fn new(signer: Option<&Path>, timestamp: Option<&Path>) -> Result<Self> {
        let trust = if let Some(path) = signer {
            Self::from_der(&super::file::read(path)?)?
        } else {
            #[cfg(not(target_arch = "wasm32"))]
            let roots = rustls_native_certs::load_native_certs()
                .certs
                .iter()
                .filter_map(|cert| webpki::anchor_from_trusted_cert(cert).ok().map(|anchor| anchor.to_owned()))
                .collect();
            #[cfg(target_arch = "wasm32")]
            let roots = Vec::new();
            Self { signer: Some(Roots::System(roots)), ..Self::default() }
        };
        trust.with_timestamp_root(timestamp)
    }

    /// A timestamp root is independent of the decision to check signer trust.
    pub fn with_timestamp_root(mut self, timestamp: Option<&Path>) -> Result<Self> {
        if let Some(path) = timestamp {
            let root = certificate(&super::file::read(path)?)?.into_owned();
            webpki::anchor_from_trusted_cert(&root)?;
            self.timestamp = Some(root);
        }
        Ok(self)
    }

    /// A signer root provided in memory, as DER or PEM.
    pub fn from_der(bytes: &[u8]) -> Result<Self> {
        let der = certificate(bytes)?.into_owned();
        let root = webpki::anchor_from_trusted_cert(&der)?.to_owned();
        Ok(Self { signer: Some(Roots::Explicit(root)), explicit_root: Some(der.to_vec()), ..Self::default() })
    }

    /// Fetch missing revocation material over the network, when the caller explicitly asked.
    pub fn with_fetch(mut self, fetch: bool) -> Self {
        self.fetch = fetch;
        self
    }

    /// The certificates this trust decision names, for a fetch's issuer lookup.
    pub(crate) fn anchor_certs(&self) -> Vec<Vec<u8>> {
        let mut certs = Vec::new();
        if let Some(root) = &self.explicit_root {
            certs.push(root.clone());
        }
        if let Some(ts) = &self.timestamp {
            certs.push(ts.to_vec());
        }
        certs
    }

    /// Embedded certificates supplement the untrusted issuer pool only.
    pub fn with_dss(&self, certs: Vec<Vec<u8>>, crls: Vec<Vec<u8>>, ocsps: Vec<Vec<u8>>) -> Self {
        let raw_ocsps = ocsps.clone();
        let intermediates = certs
            .into_iter()
            .filter_map(|bytes| {
                let cert = Certificate::from_der(&bytes).ok()?;
                let tbs = cert.tbs_certificate();
                if tbs.get_extension::<KeyUsage>().ok()?.is_some_and(|(_, usage)| !usage.key_cert_sign()) {
                    return None;
                }
                Some(CertificateDer::from(bytes))
            })
            .collect();
        let ocsps = ocsps.iter().filter_map(|raw| super::ocsp::parse(raw).ok()).collect();
        Self { intermediates, crls, raw_ocsps, ocsps, ..self.clone() }
    }

    /// Attach an opt-in, already-verified EU Trusted List store for eIDAS trust and qualification.
    pub fn with_eutl(mut self, store: Option<std::sync::Arc<super::eutl::EutlStore>>) -> Self {
        self.eutl = store;
        self
    }

    pub fn for_signing(server: Option<&TimestampServer>) -> Self {
        Self { signer: None, timestamp: server.and_then(|s| s.root.clone()), ..Self::default() }
    }
}

fn certificate(bytes: &[u8]) -> Result<CertificateDer<'_>> {
    Ok(if bytes.first() == Some(&0x30) { CertificateDer::from_slice(bytes) } else { CertificateDer::from_pem_slice(bytes)? })
}

#[derive(Clone, Serialize, serde::Deserialize, JsonSchema)]
pub struct CertificateInfo {
    pub subject: String,
    pub common_name: Option<String>,
    pub issuer: String,
    pub serial: String,
    pub not_before: String,
    pub not_after: String,
}

#[derive(Clone, Serialize, serde::Deserialize, JsonSchema)]
pub struct Verification {
    pub integrity: String,
    /// Whether the signed content digest differed. Unknown if this check could not run.
    pub content_changed: Option<bool>,
    pub signer: Option<String>,
    pub fingerprint: Option<String>,
    pub signing_time: Option<String>,
    /// The signer claims a time in the PDF or CMS. A verified timestamp is independent.
    pub signing_time_source: Option<String>,
    pub certificate: Option<CertificateInfo>,
    pub certificate_valid: Option<bool>,
    pub certificate_usage: Option<bool>,
    pub certificate_time_source: Option<String>,
    pub trust: String,
    /// Signer chain revocation at the verified timestamp, or now if absent.
    pub revocation: String,
    /// Complete CRL evidence for both verified chains at the authenticated time.
    pub ltv: bool,
    /// Source of a verified path or the reason trust could not be established.
    pub trust_reason: Option<String>,
    pub chain: Vec<String>,
    pub timestamp: String,
    pub timestamp_time: Option<String>,
    pub timestamp_provider: Option<String>,
    /// eIDAS qualification when checked against an EU Trusted List, or unchecked
    /// `qcStatements` claims when the certificate carries them and EUTL is off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub qualification: Option<super::eutl::Qualification>,
    pub error: Option<String>,
    #[serde(skip)]
    non_document_usage_only: bool,
    /// What fetching missing revocation material reported (only when that was asked for).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub revocation_notes: Vec<String>,
}

impl Verification {
    pub fn signer_name(&self) -> Option<&str> {
        self.certificate.as_ref().and_then(|cert| cert.common_name.as_deref()).or(self.signer.as_deref())
    }

    fn new(status: &str, error: Option<String>) -> Self {
        Self {
            integrity: status.into(),
            content_changed: None,
            signer: None,
            fingerprint: None,
            signing_time: None,
            signing_time_source: None,
            certificate: None,
            certificate_valid: None,
            certificate_usage: None,
            certificate_time_source: None,
            trust: "not_checked".into(),
            revocation: "not_checked".into(),
            ltv: false,
            trust_reason: None,
            chain: vec![],
            timestamp: "not_checked".into(),
            timestamp_time: None,
            timestamp_provider: None,
            qualification: None,
            error,
            non_document_usage_only: false,
            revocation_notes: vec![],
        }
    }
    pub fn invalid(error: impl Into<String>) -> Self {
        Self::new("invalid", Some(error.into()))
    }
    pub fn unsupported(error: impl Into<String>) -> Self {
        Self::new("unsupported", Some(error.into()))
    }
    pub fn content_changed(&self) -> bool {
        self.content_changed == Some(true)
    }
    pub fn valid(&self) -> bool {
        self.valid_for_policy(super::UsagePolicy::Strict)
    }
    pub fn valid_for_policy(&self, policy: super::UsagePolicy) -> bool {
        let usage_ok = match policy {
            super::UsagePolicy::Strict => self.certificate_usage == Some(true) && self.error.is_none(),
            super::UsagePolicy::AllowNonDocumentSigning => {
                (self.certificate_usage == Some(true) && self.error.is_none())
                    || (self.certificate_usage == Some(false) && self.non_document_usage_only)
            }
        };
        self.integrity == "valid"
            && self.certificate_valid == Some(true)
            && usage_ok
            && matches!(self.trust.as_str(), "trusted" | "not_checked")
            && matches!(self.timestamp.as_str(), "absent" | "valid")
            && self.revocation != "revoked"
    }
}

/// One inspection borrows one immutable file. Later signatures hash the same
/// prefix, *including* all earlier /Contents, so only the state before the
/// current hole is reusable. Out-of-order fields simply restart that digest.
pub struct DocumentHashes<'a> {
    bytes: &'a [u8],
    consumed: &'a dyn Fn(&[u8]),
    sha256: (usize, Sha256),
    sha384: (usize, sha2::Sha384),
    sha512: (usize, sha2::Sha512),
}

impl<'a> DocumentHashes<'a> {
    pub fn new(bytes: &'a [u8], consumed: &'a dyn Fn(&[u8])) -> Self {
        Self { bytes, consumed, sha256: Default::default(), sha384: Default::default(), sha512: Default::default() }
    }

    fn hash(&mut self, oid: Oid, parts: &[&[u8]]) -> Result<Vec<u8>> {
        let [first, last] = parts else { return Err("expected two signed ranges".into()) };
        if self.bytes.as_ptr() != first.as_ptr() || self.bytes.len() < first.len() {
            return Err("different document in signature ranges".into());
        }
        fn finish<D: Digest + Clone>(state: &mut (usize, D), first: &[u8], last: &[u8], consumed: &dyn Fn(&[u8])) -> Vec<u8> {
            if first.len() < state.0 {
                *state = (0, D::new());
            }
            for chunk in first[state.0..].chunks(1 << 20) {
                state.1.update(chunk);
                consumed(chunk);
            }
            state.0 = first.len();
            let mut digest = state.1.clone();
            for chunk in last.chunks(1 << 20) {
                digest.update(chunk);
                consumed(chunk);
            }
            digest.finalize().to_vec()
        }
        Ok(match oid {
            SHA256_OID => finish(&mut self.sha256, first, last, self.consumed),
            SHA384_OID => finish(&mut self.sha384, first, last, self.consumed),
            SHA512_OID => finish(&mut self.sha512, first, last, self.consumed),
            _ => return Err("unsupported digest algorithm".into()),
        })
    }
}

pub fn verify(
    cms: &[u8],
    hashes: &mut DocumentHashes<'_>,
    parts: &[&[u8]],
    claimed_time: Option<String>,
    cades: bool,
    trust: &Trust,
) -> Verification {
    let mut report = Verification::new("invalid", None);
    if let Some(time) = claimed_time {
        report.signing_time = Some(time);
        report.signing_time_source = Some("pdf".into());
    }
    if let Err(e) = check(&mut report, cms, hashes, parts, cades, trust) {
        let message = e.to_string();
        if message.starts_with("unsupported ") {
            report.integrity = "unsupported".into();
        }
        report.error = Some(message);
    }
    report
}

fn check(
    report: &mut Verification,
    cms: &[u8],
    hashes: &mut DocumentHashes<'_>,
    parts: &[&[u8]],
    cades: bool,
    trust: &Trust,
) -> Result<()> {
    // Allow BER indefinite lengths in the envelope, except for the signed
    // attributes and embedded certificates, which stay strictly DER.
    let data = decode_cms(cms, true)?;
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
    let embedded = data.certificates.as_ref().ok_or("missing embedded certificates")?;
    for choice in embedded.0.iter() {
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
    report.certificate = Some(CertificateInfo {
        subject: tbs.subject().to_string(),
        common_name: tbs.subject().common_name().ok().flatten().map(String::from).filter(|s| !s.trim().is_empty()),
        issuer: tbs.issuer().to_string(),
        serial: hex::encode_upper(tbs.serial_number().as_bytes()),
        not_before: tbs.validity().not_before.to_date_time().to_string(),
        not_after: tbs.validity().not_after.to_date_time().to_string(),
    });
    let allowed = check_usage(cert, None);
    report.certificate_usage = Some(allowed.is_ok());
    if cades || attrs.iter().any(|a| matches!(a.oid, SIGNING_CERT | SIGNING_CERT_V2)) {
        binding(attrs, der.as_ref())?;
    }
    let end = webpki::EndEntityCert::try_from(&der)?;
    verify_signature(&end, signer, &attrs.to_der()?)?;
    let digest = require(attrs, MESSAGE_DIGEST)?.decode_as::<OctetString>()?;
    report.content_changed = Some(digest.as_bytes() != hashes.hash(signer.digest_alg.oid, parts)?);
    if report.content_changed() {
        return Err("signed PDF bytes have changed".into());
    }
    if attrs.iter().any(|a| a.oid == SIGNING_TIME) {
        let when = Time::from_der(&require(attrs, SIGNING_TIME)?.to_der()?)?;
        report.signing_time = Some(when.to_date_time().to_string());
        report.signing_time_source = Some("cms".into());
    }
    report.integrity = "valid".into();

    // Only a separately authenticated timestamp can replace the signer's claimed time.
    let mut at = None;
    let mut extra_crls: Vec<Vec<u8>> = Vec::new();
    let mut extra_ocsps: Vec<super::ocsp::Response> = Vec::new();
    if trust.fetch {
        let mut certs: Vec<Vec<u8>> = Vec::new();
        for choice in embedded.0.iter() {
            if let CertificateChoices::Certificate(cert) = choice
                && let Ok(der) = cert.to_der()
            {
                certs.push(der);
            }
        }
        if let Some(unsigned) = &signer.unsigned_attrs
            && unsigned.iter().any(|a| a.oid == SIGNATURE_TIMESTAMP)
            && let Ok(attr) = require(unsigned, SIGNATURE_TIMESTAMP)
            && let Ok(raw) = attr.to_der()
            && let Ok(stamp) = decode_cms(&raw, false)
            && let Some(ts_certs) = &stamp.certificates
        {
            for choice in ts_certs.0.iter() {
                if let CertificateChoices::Certificate(cert) = choice
                    && let Ok(der) = cert.to_der()
                {
                    certs.push(der);
                }
            }
        }
        certs.extend(trust.anchor_certs());
        let fetched = super::fetch_revocation(&certs, &trust.crls, &trust.raw_ocsps);
        extra_crls = trust.crls.clone();
        extra_crls.extend(fetched.crls);
        extra_ocsps = trust.ocsps.clone();
        extra_ocsps.extend(fetched.ocsps.iter().filter_map(|raw| super::ocsp::parse(raw).ok()));
        report.revocation_notes = fetched.notes;
    }
    let evidence = if trust.fetch {
        super::validation::Evidence { intermediates: &trust.intermediates, crls: &extra_crls, ocsps: &extra_ocsps }
    } else {
        trust.evidence()
    };
    let mut timestamp_covered = false;
    let mut qualified_timestamp = false;
    if let Some(unsigned) = &signer.unsigned_attrs
        && unsigned.iter().any(|a| a.oid == SIGNATURE_TIMESTAMP)
    {
        let stamp = (|| -> Result<_> {
            let raw = require(unsigned, SIGNATURE_TIMESTAMP)?.to_der()?;
            verify_signature_timestamp(
                &decode_cms(&raw, false)?,
                signer.signature.as_bytes(),
                trust.timestamp.as_ref(),
                evidence,
                trust.eutl.as_deref(),
            )
        })();
        match stamp {
            Ok((when, provider, covered, qualified)) => {
                timestamp_covered = covered;
                qualified_timestamp = qualified;
                report.timestamp = "valid".into();
                report.timestamp_time = Some(DateTime::from_unix_duration(Duration::from_secs(when.as_secs()))?.to_string());
                report.timestamp_provider = Some(provider);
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
    } else {
        report.timestamp = "absent".into();
    }
    let claimed = (|| {
        let time = time::OffsetDateTime::parse(report.signing_time.as_deref()?, &time::format_description::well_known::Rfc3339).ok()?;
        Some(UnixTime::since_unix_epoch(Duration::from_secs(time.unix_timestamp().try_into().ok()?)))
    })();
    // Report validity at the claimed time, but never let a signer backdate a
    // trust decision. Only an authenticated timestamp establishes past trust.
    let trusted_time = match at {
        Some(time) => time,
        None => UnixTime::since_unix_epoch(crate::now().duration_since(std::time::UNIX_EPOCH)?),
    };
    let (when, source) = match (at, claimed) {
        (Some(t), _) => (t, "timestamp"),
        (_, Some(t)) => (t, "signing_time"),
        _ => (trusted_time, "current_time"),
    };
    let valid = tbs.validity();
    report.certificate_time_source = Some(source.into());
    report.certificate_valid =
        Some((valid.not_before.to_unix_duration().as_secs()..=valid.not_after.to_unix_duration().as_secs()).contains(&when.as_secs()));
    let valid_at_trusted =
        (valid.not_before.to_unix_duration().as_secs()..=valid.not_after.to_unix_duration().as_secs()).contains(&trusted_time.as_secs());
    let eutl_store = trust.eutl.as_deref();
    if eutl_store.is_none()
        && super::eutl::qc::has_qc_statements_ext(cert)
        && let Ok(profile) = super::eutl::qc::inspect_cert(cert, der.as_ref())
    {
        report.qualification = super::eutl::unchecked_from_cert(&profile);
    }
    let signer_roots = trust.signer_roots();
    if signer_roots.is_none() && eutl_store.is_none() {
        if allowed.is_err()
            && report.error.is_none()
            && super::check_usage_with_policy(cert, None, super::UsagePolicy::AllowNonDocumentSigning).is_ok()
        {
            report.non_document_usage_only = true;
        }
        return allowed.map(drop);
    }
    report.trust = "untrusted".into();
    let profile = eutl_store.and_then(|_| super::eutl::qc::inspect_cert(cert, der.as_ref()).ok());
    let allowed = match allowed {
        Ok(list) => list.collect::<Vec<_>>(),
        Err(err) => {
            report.trust_reason = Some("invalid_usage".into());
            if let (Some(store), Some(profile)) = (eutl_store, profile.as_ref()) {
                report.qualification = Some(super::eutl::evaluate(&super::eutl::QualifyInput {
                    profile,
                    store,
                    matched_record: None,
                    best_sig_time_unix: i64::try_from(trusted_time.as_secs()).unwrap_or(i64::MAX),
                    integrity_valid: true,
                    cert_valid: valid_at_trusted,
                    cert_usage_valid: false,
                    revoked: false,
                    cades,
                    trusted: false,
                    qualified_timestamp,
                }));
            }
            return Err(err);
        }
    };
    evidence.extend_chain(&mut chain);
    let mut failure = None;
    let mut eutl_eku_failed = false;
    let mut matched_eutl_idx: Option<usize> = None;
    let explicit_root = matches!(trust.signer, Some(Roots::Explicit(_)));
    let best_sig_unix = i64::try_from(trusted_time.as_secs()).unwrap_or(i64::MAX);

    if let (Some(store), Some(profile)) = (eutl_store, profile.as_ref()) {
        let mut chain_pairs: Vec<([u8; 32], [u8; 32])> = Vec::new();
        for item in &chain {
            if let Ok(parsed) = Certificate::from_der(item.as_ref()) {
                let tbs = parsed.tbs_certificate();
                if let (Ok(subject), Ok(issuer)) = (
                    super::eutl::qc::name_sha256(tbs.subject()),
                    super::eutl::qc::name_sha256(tbs.issuer()),
                ) {
                    chain_pairs.push((subject, issuer));
                }
            }
        }
        let mut tiers: Vec<Vec<[u8; 32]>> = vec![vec![profile.issuer_sha256]];
        let mut visited = std::collections::HashSet::new();
        visited.insert(profile.issuer_sha256);
        let mut current = profile.issuer_sha256;
        for _ in 0..12 {
            let Some(&(_, issuer)) = chain_pairs.iter().find(|(subject, _)| *subject == current)
            else {
                break;
            };
            if issuer == current || !visited.insert(issuer) {
                break;
            }
            tiers.push(vec![issuer]);
            current = issuer;
        }
        let mut remaining: Vec<[u8; 32]> = Vec::new();
        for (subject, issuer) in &chain_pairs {
            for hash in [subject, issuer] {
                if !tiers.iter().any(|tier| tier.contains(hash)) && !remaining.contains(hash) {
                    remaining.push(*hash);
                }
            }
        }
        if !remaining.is_empty() {
            tiers.push(remaining);
        }
        type EutlBest = (usize, bool, (u8, u8), &'static Oid, Vec<u8>);
        'tiers: for tier in &tiers {
            let mut best: Option<EutlBest> = None;
            for (idx, anchor_bytes) in
                store.anchors_for_subjects(super::eutl::ServiceKind::CaQc, tier)
            {
                let anchor_der = CertificateDer::from(anchor_bytes.as_slice());
                let Ok(anchor) = webpki::anchor_from_trusted_cert(&anchor_der) else { continue };
                let rec = store.record(idx);
                let granted = super::eutl::is_record_granted_at(rec, profile.not_before_unix)
                    && super::eutl::is_record_granted_at(rec, best_sig_unix);
                let score = eutl_record_preference(rec, granted, profile);
                for usage in &allowed {
                    match end.verify_for_usage(
                        webpki::ALL_VERIFICATION_ALGS,
                        std::slice::from_ref(&anchor),
                        &chain,
                        trusted_time,
                        webpki::KeyUsage::required_if_present(usage.as_bytes()),
                        None,
                        None,
                    ) {
                        Ok(_) => {
                            let usage_oid: &'static Oid = usage;
                            if best
                                .as_ref()
                                .is_none_or(|(_, _, best_score, _, _)| score > *best_score)
                            {
                                best = Some((
                                    idx,
                                    granted,
                                    score,
                                    usage_oid,
                                    anchor_bytes.clone(),
                                ));
                            }
                            break;
                        }
                        Err(webpki::Error::RequiredEkuNotFoundContext(_)) => eutl_eku_failed = true,
                        Err(error) => failure = Some(error),
                    }
                }
            }
            let Some((idx, granted, _, usage_oid, anchor_bytes)) = best else {
                continue;
            };
            matched_eutl_idx = Some(idx);
            if granted && !explicit_root {
                report.trust = "trusted".into();
                report.trust_reason = Some("eutl".into());
                let anchor_der = CertificateDer::from(anchor_bytes.as_slice());
                if let Ok(anchor) = webpki::anchor_from_trusted_cert(&anchor_der)
                    && (trust.fetch || !evidence.crls.is_empty() || !evidence.ocsps.is_empty())
                {
                    match evidence.check_revocation(
                        &end,
                        std::slice::from_ref(&anchor),
                        &chain,
                        trusted_time,
                        usage_oid,
                    ) {
                        Ok(_) => {
                            report.revocation = "good".into();
                            report.ltv = cades && timestamp_covered;
                        }
                        Err(webpki::Error::CertRevoked) => report.revocation = "revoked".into(),
                        Err(_) => report.revocation = "unknown".into(),
                    }
                }
            }
            break 'tiers;
        }
    }

    if report.trust != "trusted"
        && let Some((anchors, source)) = signer_roots
    {
        for usage in &allowed {
            match end.verify_for_usage(
                webpki::ALL_VERIFICATION_ALGS,
                anchors,
                &chain,
                trusted_time,
                webpki::KeyUsage::required_if_present(usage.as_bytes()),
                None,
                None,
            ) {
                Ok(_) => {
                    report.trust = "trusted".into();
                    report.trust_reason = Some(source.into());
                    if trust.fetch || !evidence.crls.is_empty() || !evidence.ocsps.is_empty() {
                        match evidence.check_revocation(&end, anchors, &chain, trusted_time, usage) {
                            Ok(_) => {
                                report.revocation = "good".into();
                                report.ltv = cades && timestamp_covered;
                            }
                            Err(webpki::Error::CertRevoked) => report.revocation = "revoked".into(),
                            Err(_) => report.revocation = "unknown".into(),
                        }
                    }
                    break;
                }
                // Prefer the path error for a permitted purpose over failures
                // caused by trying alternative document-signing OIDs.
                Err(webpki::Error::RequiredEkuNotFoundContext(_)) => {}
                Err(error) => failure = Some(error),
            }
        }
    }

    let mut chain_usage_invalid = false;
    if report.trust != "trusted" {
        let anchors_empty = signer_roots.is_none_or(|(a, _)| a.is_empty());
        let reason = match failure {
            None if !eutl_eku_failed && signer_roots.is_none() && matched_eutl_idx.is_none() => issuer_reason(cert, embedded),
            None => {
                chain_usage_invalid = matched_eutl_idx.is_none();
                "invalid_usage"
            }
            Some(webpki::Error::CertExpired { .. }) => "expired",
            Some(webpki::Error::CertNotValidYet { .. }) => "not_yet_valid",
            Some(webpki::Error::UnknownIssuer | webpki::Error::CaUsedAsEndEntity) if self_signed(cert).unwrap_or(false) => "self_signed",
            Some(webpki::Error::UnknownIssuer) if anchors_empty && eutl_store.is_none() => "no_system_roots",
            Some(webpki::Error::UnknownIssuer) => issuer_reason(cert, embedded),
            Some(_) => "invalid_chain",
        };
        report.trust_reason = Some(reason.into());
    }

    if let (Some(store), Some(profile)) = (eutl_store, profile.as_ref()) {
        let matched_record = if !explicit_root || report.trust == "trusted" {
            matched_eutl_idx.map(|idx| store.record(idx))
        } else {
            None
        };
        report.qualification = Some(super::eutl::evaluate(&super::eutl::QualifyInput {
            profile,
            store,
            matched_record,
            best_sig_time_unix: best_sig_unix,
            integrity_valid: report.integrity == "valid",
            cert_valid: valid_at_trusted,
            cert_usage_valid: !chain_usage_invalid,
            revoked: report.revocation == "revoked",
            cades,
            trusted: report.trust == "trusted",
            qualified_timestamp,
        }));
    }
    Ok(())
}

fn eutl_record_preference(
    rec: &super::eutl::TrustRecord,
    granted: bool,
    profile: &super::eutl::CertProfile,
) -> (u8, u8) {
    let mut type_match = 0u8;
    let kinds = &profile.qc.qc_types;
    if let Some(kind) = kinds.first().copied()
        && kinds.iter().all(|other| *other == kind)
    {
        let (asi, qualifier) = match kind {
            super::eutl::QcType::ESign => {
                (super::eutl::parse::ASI_ESIG, super::eutl::parse::Q_FOR_ESIG)
            }
            super::eutl::QcType::ESeal => {
                (super::eutl::parse::ASI_ESEAL, super::eutl::parse::Q_FOR_ESEAL)
            }
            super::eutl::QcType::Web => {
                (super::eutl::parse::ASI_WEB, super::eutl::parse::Q_FOR_WSA)
            }
            super::eutl::QcType::Unknown => (0, 0),
        };
        if let Some(slice) = rec
            .slices
            .iter()
            .find(|slice| slice.start_unix <= profile.not_before_unix)
        {
            let asi_hit = asi != 0 && slice.asi_flags & asi != 0;
            let qualifier_hit = qualifier != 0
                && slice
                    .rules
                    .iter()
                    .any(|rule| rule.qualifiers & qualifier != 0 && rule.criteria.matches(profile));
            if asi_hit || qualifier_hit {
                type_match = 1;
            }
        }
    }
    (type_match, u8::from(granted))
}

impl Trust {
    pub(super) fn fetch_enabled(&self) -> bool {
        self.fetch
    }

    pub(super) fn intermediates(&self) -> &[CertificateDer<'static>] {
        &self.intermediates
    }

    /// Fetch missing revocation material for `certs` and merge it into this trust's evidence.
    pub(super) fn fetch_evidence(&self, certs: &[Vec<u8>]) -> (Vec<Vec<u8>>, Vec<super::ocsp::Response>, Vec<String>) {
        let fetched = super::fetch_revocation(certs, &self.crls, &self.raw_ocsps);
        let mut crls = self.crls.clone();
        crls.extend(fetched.crls);
        let mut ocsps = self.ocsps.clone();
        ocsps.extend(fetched.ocsps.iter().filter_map(|raw| super::ocsp::parse(raw).ok()));
        (crls, ocsps, fetched.notes)
    }

    pub(super) fn evidence(&self) -> super::validation::Evidence<'_> {
        super::validation::Evidence { intermediates: &self.intermediates, crls: &self.crls, ocsps: &self.ocsps }
    }

    pub(super) fn signer_roots(&self) -> Option<(&[TrustAnchor<'static>], &'static str)> {
        Some(match self.signer.as_ref()? {
            Roots::System(anchors) => (anchors.as_slice(), "system_root"),
            Roots::Explicit(anchor) => (std::slice::from_ref(anchor), "explicit_root"),
        })
    }
}

// A matching subject and issuer alone also occurs during CA key rollover.
pub(super) fn self_signed(cert: &Certificate) -> Result<bool> {
    let tbs = cert.tbs_certificate();
    if tbs.subject() != tbs.issuer() || tbs.signature() != cert.signature_algorithm() {
        return Ok(false);
    }
    let der = CertificateDer::from(cert.to_der()?);
    let end = webpki::EndEntityCert::try_from(&der)?;
    let algorithm = der::Any::encode_from(cert.signature_algorithm())?;
    let signed = tbs.to_der()?;
    let signature = cert.signature().as_bytes().ok_or("invalid certificate signature")?;
    Ok(webpki::ALL_VERIFICATION_ALGS
        .iter()
        .any(|alg| alg.signature_alg_id().as_ref() == algorithm.value() && end.verify_signature(*alg, &signed, signature).is_ok()))
}

// Diagnose only an unambiguous chain. Without the issuer's own issuer in
// AuthorityKeyIdentifier, an omitted root looks just like a missing intermediate.
fn issuer_reason<'a>(mut child: &'a Certificate, embedded: &'a CertificateSet) -> &'static str {
    for _ in 0..12 {
        let tbs = child.tbs_certificate();
        let mut issuers = embedded.0.iter().filter_map(|choice| match choice {
            CertificateChoices::Certificate(cert) if cert.tbs_certificate().subject() == tbs.issuer() => Some(cert),
            _ => None,
        });
        let Some(issuer) = issuers.next() else {
            if let Ok(Some((_, id))) = tbs.get_extension::<AuthorityKeyIdentifier>()
                && let Some([GeneralName::DirectoryName(parent)]) = id.authority_cert_issuer.as_deref()
            {
                return if parent == tbs.issuer() { "untrusted_root" } else { "missing_intermediate" };
            }
            break;
        };
        if issuers.next().is_some() || !super::issued_by(child, issuer).unwrap_or(false) {
            break;
        }
        if self_signed(issuer).unwrap_or(false) {
            return "untrusted_root";
        }
        child = issuer;
    }
    "unknown_issuer"
}

#[cfg(test)]
mod tests {
    use super::*;
    use cms::{
        cert::IssuerAndSerialNumber,
        content_info::{CmsVersion, ContentInfo},
        signed_data::{EncapsulatedContentInfo, SignedData, SignerInfo},
    };
    use der::{
        Any, Sequence,
        asn1::{GeneralizedTime, Int},
    };
    use p256::ecdsa::{DerSignature, SigningKey};
    use signature::Signer;
    use std::time::{Duration, UNIX_EPOCH};
    use x509_cert::{
        TbsCertificate,
        attr::{Attribute, Attributes},
        builder::{Builder, CertificateBuilder, Result as BuildResult, profile::BuilderProfile},
        ext::{
            Extension,
            pkix::{BasicConstraints, ExtendedKeyUsage, KeyUsages},
        },
        name::Name,
        serial_number::SerialNumber,
        spki::{AlgorithmIdentifierOwned, SubjectPublicKeyInfo, SubjectPublicKeyInfoRef},
        time::Validity,
    };

    const TEST_TIME_STAMPING: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.8");
    const TEST_TST_INFO: Oid = Oid::new_unwrap("1.2.840.113549.1.9.16.1.4");
    const OUTER_BER: &[&[usize]] = &[&[], &[1], &[1, 0], &[1, 0, 2], &[1, 0, 3], &[1, 0, 4], &[1, 0, 4, 0]];

    fn test_identity() -> crate::Identity {
        let pem = crate::create_local("BER Tests").unwrap();
        crate::Identity::from_pem(&pem, None, "").unwrap().into_iter().next().unwrap()
    }

    struct Plain(Name, Name);

    impl BuilderProfile for Plain {
        fn get_issuer(&self, _: &Name) -> Name {
            self.0.clone()
        }

        fn get_subject(&self) -> Name {
            self.1.clone()
        }

        fn build_extensions(
            &self,
            _: SubjectPublicKeyInfoRef<'_>,
            _: SubjectPublicKeyInfoRef<'_>,
            _: &TbsCertificate,
        ) -> BuildResult<Vec<Extension>> {
            Ok(Vec::new())
        }
    }

    fn test_cert(
        issuer: Name,
        subject: Name,
        serial: u8,
        key: &SigningKey,
        signer: &SigningKey,
        ca: bool,
        timestamping: bool,
    ) -> (Certificate, Vec<u8>) {
        let now = crate::now();
        let validity = Validity::new(
            (now - Duration::from_secs(86_400)).try_into().unwrap(),
            (now + Duration::from_secs(86_400 * 365)).try_into().unwrap(),
        );
        let public = SubjectPublicKeyInfo::from_key(key.verifying_key()).unwrap();
        let profile = Plain(issuer, subject);
        let mut builder = CertificateBuilder::new(profile, SerialNumber::new(&[serial]).unwrap(), validity, public).unwrap();
        builder.add_extension(&BasicConstraints { ca, path_len_constraint: None }).unwrap();
        if ca {
            builder.add_extension(&KeyUsage(KeyUsages::KeyCertSign | KeyUsages::CRLSign)).unwrap();
        } else {
            builder.add_extension(&KeyUsage(KeyUsages::DigitalSignature.into())).unwrap();
        }
        if timestamping {
            builder.add_extension((true, &ExtendedKeyUsage(vec![TEST_TIME_STAMPING]))).unwrap();
        }
        let cert = builder.build::<_, DerSignature>(signer).unwrap();
        let der = cert.to_der().unwrap();
        (cert, der)
    }

    #[derive(Sequence)]
    struct TestImprint {
        algorithm: AlgorithmIdentifierOwned,
        hash: OctetString,
    }

    #[derive(Sequence)]
    struct TestTstInfo {
        version: u8,
        policy: Oid,
        imprint: TestImprint,
        serial: Int,
        time: Any,
    }

    #[derive(Sequence)]
    struct TestEssCertIdV2 {
        cert_hash: OctetString,
    }

    #[derive(Sequence)]
    struct TestSigningCertificateV2 {
        certs: Vec<TestEssCertIdV2>,
    }

    struct Tsa {
        cert: Certificate,
        der: Vec<u8>,
        key: SigningKey,
        root_der: Vec<u8>,
    }

    impl Tsa {
        fn new() -> Self {
            let root_key = SigningKey::from_slice(&[11; 32]).unwrap();
            let root_name: Name = "CN=Timestamp Root".parse().unwrap();
            let (_root, root_der) = test_cert(root_name.clone(), root_name.clone(), 1, &root_key, &root_key, true, false);
            let key = SigningKey::from_slice(&[12; 32]).unwrap();
            let subject: Name = "CN=Timestamp Signer".parse().unwrap();
            let (cert, der) = test_cert(root_name, subject, 2, &key, &root_key, false, true);
            Self { cert, der, key, root_der }
        }

        fn trust(&self) -> Trust {
            Trust { timestamp: Some(CertificateDer::from(self.root_der.clone())), ..Trust::default() }
        }

        fn token_for(&self, imprint: &[u8]) -> Result<ContentInfo> {
            let now = crate::now().duration_since(UNIX_EPOCH)?;
            let time = Any::encode_from(&GeneralizedTime::from_unix_duration(Duration::from_secs(now.as_secs()))?)?;
            let info = TestTstInfo {
                version: 1,
                policy: Oid::new_unwrap("1.2.3.4"),
                imprint: TestImprint {
                    algorithm: AlgorithmIdentifierOwned { oid: SHA256_OID, parameters: None },
                    hash: OctetString::new(imprint.to_vec())?,
                },
                serial: Int::try_from(1i32)?,
                time,
            };
            let info_der = info.to_der()?;
            let digest = OctetString::new(Sha256::digest(&info_der).to_vec())?;
            let binding = TestSigningCertificateV2 {
                certs: vec![TestEssCertIdV2 { cert_hash: OctetString::new(Sha256::digest(&self.der).to_vec())? }],
            };
            let attrs = Attributes::try_from(vec![
                test_attribute(CONTENT_TYPE, Any::encode_from(&TEST_TST_INFO)?)?,
                test_attribute(MESSAGE_DIGEST, Any::encode_from(&digest)?)?,
                test_attribute(SIGNING_CERT_V2, Any::encode_from(&binding)?)?,
            ])?;
            let sig: DerSignature = self.key.sign(&attrs.to_der()?);
            let tbs = self.cert.tbs_certificate();
            let digest_alg = AlgorithmIdentifierOwned { oid: SHA256_OID, parameters: None };
            let signer = SignerInfo {
                version: CmsVersion::V1,
                sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                    issuer: tbs.issuer().clone(),
                    serial_number: tbs.serial_number().clone(),
                }),
                digest_alg: digest_alg.clone(),
                signed_attrs: Some(attrs),
                signature_algorithm: AlgorithmIdentifierOwned { oid: ECDSA_SHA256, parameters: None },
                signature: OctetString::new(sig.as_bytes().to_vec())?,
                unsigned_attrs: None,
            };
            let signed = SignedData {
                version: CmsVersion::V1,
                digest_algorithms: vec![digest_alg].try_into()?,
                encap_content_info: EncapsulatedContentInfo {
                    econtent_type: TEST_TST_INFO,
                    econtent: Some(Any::encode_from(&OctetString::new(info_der)?)?),
                },
                certificates: Some(vec![CertificateChoices::Certificate(self.cert.clone())].try_into()?),
                crls: None,
                signer_infos: vec![signer].try_into()?,
            };
            Ok(ContentInfo { content_type: SIGNED_DATA, content: Any::encode_from(&signed)? })
        }
    }

    impl crate::Timestamp for Tsa {
        fn token(&self, imprint: &[u8]) -> Result<ContentInfo> {
            self.token_for(imprint)
        }
    }

    fn test_attribute(oid: Oid, value: Any) -> der::Result<Attribute> {
        Ok(Attribute { oid, values: vec![value].try_into()? })
    }

    #[derive(Clone)]
    enum Asn1 {
        Primitive(u8, Vec<u8>),
        Constructed { tag: u8, indefinite: bool, children: Vec<Asn1> },
    }

    impl Asn1 {
        fn parse(bytes: &[u8]) -> Asn1 {
            let (node, rest) = Self::parse_partial(bytes);
            assert!(rest.is_empty(), "trailing data after ASN.1 value");
            node
        }

        fn parse_partial(bytes: &[u8]) -> (Asn1, &[u8]) {
            let tag = bytes[0];
            assert!(tag & 0x1f != 0x1f, "high tag numbers are not expected in tests");
            let (len, used) = parse_len(&bytes[1..]);
            let value = &bytes[1 + used..1 + used + len];
            let rest = &bytes[1 + used + len..];
            if tag & 0x20 != 0 {
                let mut children = vec![];
                let mut cur = value;
                while !cur.is_empty() {
                    let (child, rem) = Self::parse_partial(cur);
                    children.push(child);
                    cur = rem;
                }
                (Asn1::Constructed { tag, indefinite: false, children }, rest)
            } else {
                (Asn1::Primitive(tag, value.to_vec()), rest)
            }
        }

        fn encode(&self) -> Vec<u8> {
            let mut out = vec![];
            self.encode_into(&mut out);
            out
        }

        fn encode_into(&self, out: &mut Vec<u8>) {
            match self {
                Asn1::Primitive(tag, value) => {
                    out.push(*tag);
                    encode_len(value.len(), out);
                    out.extend_from_slice(value);
                }
                Asn1::Constructed { tag, indefinite, children } => {
                    let mut body = vec![];
                    for child in children {
                        child.encode_into(&mut body);
                    }
                    out.push(*tag);
                    if *indefinite {
                        out.push(0x80);
                        out.extend_from_slice(&body);
                        out.extend_from_slice(&[0, 0]);
                    } else {
                        encode_len(body.len(), out);
                        out.extend_from_slice(&body);
                    }
                }
            }
        }

        fn node_mut(&mut self, path: &[usize]) -> &mut Asn1 {
            let mut node = self;
            for &index in path {
                let Asn1::Constructed { children, .. } = node else { panic!("expected constructed node") };
                node = &mut children[index];
            }
            node
        }

        fn make_indefinite(&mut self, path: &[usize]) {
            match self.node_mut(path) {
                Asn1::Constructed { indefinite, .. } => *indefinite = true,
                _ => panic!("expected constructed node at {path:?}"),
            }
        }

        fn flip_last_byte(&mut self) {
            match self {
                Asn1::Primitive(_, value) => {
                    let last = value.last_mut().expect("nonempty primitive value");
                    *last ^= 1;
                }
                Asn1::Constructed { children, .. } => {
                    children.last_mut().expect("nonempty constructed value").flip_last_byte();
                }
            }
        }

        fn swap_children(&mut self, path: &[usize], a: usize, b: usize) {
            match self.node_mut(path) {
                Asn1::Constructed { children, .. } => children.swap(a, b),
                _ => panic!("expected constructed node at {path:?}"),
            }
        }

        fn octet_to_constructed_indefinite(&mut self, path: &[usize]) {
            let value = match self.node_mut(path) {
                Asn1::Primitive(0x04, value) => value.clone(),
                _ => panic!("expected OCTET STRING at {path:?}"),
            };
            let mid = value.len() / 2;
            let mut children = Vec::new();
            if mid > 0 {
                children.push(Asn1::Primitive(0x04, value[..mid].to_vec()));
            }
            children.push(Asn1::Primitive(0x04, value[mid..].to_vec()));
            *self.node_mut(path) = Asn1::Constructed { tag: 0x24, indefinite: true, children };
        }

        fn attribute_value_mut(&mut self, attrs_path: &[usize], oid: &Oid) -> &mut Asn1 {
            let Asn1::Constructed { children, .. } = self.node_mut(attrs_path) else {
                panic!("expected constructed signed attributes");
            };
            let attr = children
                .iter_mut()
                .find(|attr| {
                    let Asn1::Constructed { children, .. } = attr else { return false };
                    matches!(children.first(), Some(Asn1::Primitive(0x06, value)) if value.as_slice() == oid.as_bytes())
                })
                .expect("attribute not found");
            let Asn1::Constructed { children, .. } = attr else { unreachable!() };
            let Asn1::Constructed { children: values, .. } = &mut children[1] else {
                panic!("expected attribute values SET");
            };
            &mut values[0]
        }

        fn remove_child(&mut self, path: &[usize], index: usize) {
            match self.node_mut(path) {
                Asn1::Constructed { children, .. } => {
                    children.remove(index);
                }
                _ => panic!("expected constructed node at {path:?}"),
            }
        }

        fn make_primitive(&mut self, path: &[usize], tag: u8) {
            match self.node_mut(path) {
                Asn1::Constructed { tag: current, indefinite, .. } => {
                    *current = tag;
                    *indefinite = false;
                }
                _ => panic!("expected constructed node at {path:?}"),
            }
        }
    }

    fn parse_len(bytes: &[u8]) -> (usize, usize) {
        let first = bytes[0];
        if first < 0x80 {
            (usize::from(first), 1)
        } else {
            let count = usize::from(first & 0x7f);
            let mut len = 0usize;
            for &byte in &bytes[1..1 + count] {
                len = (len << 8) | usize::from(byte);
            }
            (len, 1 + count)
        }
    }

    fn encode_len(len: usize, out: &mut Vec<u8>) {
        if len < 0x80 {
            out.push(len as u8);
        } else {
            let bytes = len.to_be_bytes();
            let start = bytes.iter().position(|&byte| byte != 0).unwrap();
            out.push(0x80 | (bytes.len() - start) as u8);
            out.extend_from_slice(&bytes[start..]);
        }
    }

    fn verify_parts(cms: &[u8], message: &[u8], parts: &[&[u8]], cades: bool, trust: &Trust) -> Verification {
        let consumed = |_: &[u8]| {};
        let mut hashes = DocumentHashes::new(message, &consumed);
        verify(cms, &mut hashes, parts, None, cades, trust)
    }

    fn ber_cades(identity: &crate::Identity, parts: &[&[u8]]) -> Vec<u8> {
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.encode()
    }

    #[test]
    fn ber_cades_indefinite_envelope_is_valid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let ber = ber_cades(&identity, &parts);
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "valid", "error: {:?}", report.error);
        assert_eq!(report.signer.as_deref(), Some(identity.subject.as_str()));
        assert_eq!(report.fingerprint.as_deref(), Some(identity.fingerprint.as_str()));
        assert!(report.error.is_none(), "unexpected error: {:?}", report.error);
        assert!(report.valid(), "report was not valid: {:?}", report.error);
    }

    #[test]
    fn ber_cades_definite_outer_indefinite_inner_is_valid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        tree.make_indefinite(&[1, 0]);
        tree.make_indefinite(&[1, 0, 3]);
        let ber = tree.encode();
        assert_eq!(ber[0], 0x30);
        assert_ne!(ber[1], 0x80, "outer ContentInfo must stay definite length");
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "valid", "error: {:?}", report.error);
        assert!(report.valid(), "report was not valid: {:?}", report.error);
    }

    #[test]
    fn ber_pkcs7_indefinite_envelope_is_valid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let ber = ber_cades(&identity, &parts);
        let report = verify_parts(&ber, message, &parts, false, &Trust::default());
        assert_eq!(report.integrity, "valid", "error: {:?}", report.error);
        assert!(report.valid(), "report was not valid: {:?}", report.error);
    }

    #[test]
    fn ber_cades_indefinite_signature_timestamp_is_valid() {
        let tsa = Tsa::new();
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};
        let timestamp = Some(&tsa as &dyn crate::Timestamp);
        let cms = identity.detached(&parts, None, timestamp, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.make_indefinite(&[1, 0, 4, 0, 6]);
        let stamp = [1usize, 0, 4, 0, 6, 0, 1, 0];
        for relative in [
            &[][..],
            &[1],
            &[1, 0],
            &[1, 0, 2],
            &[1, 0, 3],
            &[1, 0, 4],
            &[1, 0, 4, 0],
            &[1, 0, 2, 1],
        ] {
            let mut path = stamp.to_vec();
            path.extend_from_slice(relative);
            tree.make_indefinite(&path);
        }
        let mut econtent = stamp.to_vec();
        econtent.extend_from_slice(&[1, 0, 2, 1, 0]);
        tree.octet_to_constructed_indefinite(&econtent);
        let ber = tree.encode();
        let report = verify_parts(&ber, message, &parts, true, &tsa.trust());
        assert_eq!(report.integrity, "valid", "error: {:?}", report.error);
        assert_eq!(report.timestamp, "valid", "error: {:?}", report.error);
        assert!(report.error.is_none(), "unexpected error: {:?}", report.error);
        assert!(report.valid(), "report was not valid: {:?}", report.error);
    }

    #[test]
    fn ber_rfc3161_document_timestamp_is_valid() {
        let tsa = Tsa::new();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let imprint = hash_parts(SHA256_OID, &parts).unwrap();
        let token = tsa.token_for(&imprint).unwrap().to_der().unwrap();
        let mut tree = Asn1::parse(&token);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.make_indefinite(&[1, 0, 2, 1]);
        tree.octet_to_constructed_indefinite(&[1, 0, 2, 1, 0]);
        let ber = tree.encode();
        let report = verify_document_timestamp(&ber, &parts, &tsa.trust());
        assert_eq!(report.integrity, "valid", "error: {:?}", report.error);
        assert_eq!(report.timestamp, "valid", "error: {:?}", report.error);
        assert_eq!(report.trust, "trusted", "error: {:?}", report.error);
        assert_eq!(report.signer.as_deref(), Some("Timestamp Signer"));
        assert!(report.error.is_none(), "unexpected error: {:?}", report.error);
    }

    #[test]
    fn ber_cades_tampered_content_is_invalid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let ber = ber_cades(&identity, &parts);
        let mut changed = message.to_vec();
        changed[0] ^= 1;
        let changed_parts = [&changed[..6], &changed[7..]];
        let report = verify_parts(&ber, &changed, &changed_parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid");
        assert_eq!(report.content_changed, Some(true));
        assert_eq!(report.error.as_deref(), Some("signed PDF bytes have changed"));
    }

    #[test]
    fn ber_cades_tampered_signed_attributes_is_invalid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.attribute_value_mut(&[1, 0, 4, 0, 3], &MESSAGE_DIGEST).flip_last_byte();
        let ber = tree.encode();
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid");
        assert_eq!(report.error.as_deref(), Some("invalid CMS signature"));
    }

    #[test]
    fn ber_cades_tampered_signing_certificate_attribute_is_invalid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.attribute_value_mut(&[1, 0, 4, 0, 3], &SIGNING_CERT_V2).flip_last_byte();
        let ber = tree.encode();
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid");
        assert_eq!(report.error.as_deref(), Some("signing certificate ID mismatch"));
    }

    #[test]
    fn ber_cades_tampered_signature_is_invalid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.node_mut(&[1, 0, 4, 0, 5]).flip_last_byte();
        let ber = tree.encode();
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid");
        assert_eq!(report.error.as_deref(), Some("invalid CMS signature"));
    }

    #[test]
    fn ber_cades_absent_signed_attributes_is_unsupported() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        tree.remove_child(&[1, 0, 4, 0], 3);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        let ber = tree.encode();
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "unsupported");
        assert_eq!(report.error.as_deref(), Some("unsupported signature without signed attributes"));
    }

    #[test]
    fn ber_primitive_context_0_is_invalid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};

        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.make_primitive(&[1, 0, 3], 0x80);
        let ber = tree.encode();
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid", "primitive certificates [0]: {:?}", report.error);

        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.make_primitive(&[1, 0, 4, 0, 3], 0x80);
        let ber = tree.encode();
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid", "primitive signedAttrs [0]: {:?}", report.error);
    }

    #[test]
    fn ber_cades_reordered_signed_attributes_is_invalid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.swap_children(&[1, 0, 4, 0, 3], 0, 1);
        let ber = tree.encode();
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid");
        assert_eq!(report.error.as_deref(), Some("noncanonical CMS signer information"));
    }

    #[test]
    fn ber_indefinite_signed_attributes_is_invalid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.make_indefinite(&[1, 0, 4, 0, 3]);
        let ber = tree.encode();
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid");
        assert!(report.error.as_deref().is_some_and(|error| error.contains("indefinite length")));
    }

    #[test]
    fn ber_indefinite_certificate_is_invalid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.make_indefinite(&[1, 0, 3, 0]);
        let ber = tree.encode();
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid");
        assert!(report.error.as_deref().is_some_and(|error| error.contains("indefinite length")));
    }

    #[test]
    fn ber_unclosed_indefinite_length_is_invalid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&parts, None, None, &consumed).unwrap();
        let mut tree = Asn1::parse(&cms);
        tree.make_indefinite(&[]);
        let mut ber = tree.encode();
        ber.truncate(ber.len() - 2);
        let report = verify_parts(&ber, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid");
    }

    #[test]
    fn ber_nonzero_trailing_data_is_invalid() {
        let identity = test_identity();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let ber = ber_cades(&identity, &parts);
        let mut padded = ber.clone();
        padded.extend_from_slice(&[0; 16]);
        let report = verify_parts(&padded, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "valid", "error: {:?}", report.error);
        let mut garbage = ber;
        garbage.extend_from_slice(&[0, 0, 1]);
        let report = verify_parts(&garbage, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid");
        assert_eq!(report.error.as_deref(), Some("unexpected data after CMS signature"));
    }

    #[test]
    fn ber_deeply_nested_indefinite_lengths_are_invalid() {
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let mut nested = Vec::new();
        for _ in 0..70 {
            nested.extend_from_slice(&[0x30, 0x80]);
        }
        nested.extend_from_slice(&[0x05, 0x00]);
        for _ in 0..70 {
            nested.extend_from_slice(&[0x00, 0x00]);
        }
        let report = verify_parts(&nested, message, &parts, true, &Trust::default());
        assert_eq!(report.integrity, "invalid");
        assert!(report.error.as_deref().is_some_and(|error| error.contains("too many nested productions")));
    }

    fn verify_document_timestamp_with_econtent(
        tsa: &Tsa,
        parts: &[&[u8]],
        replace: impl FnOnce(Vec<u8>) -> Asn1,
    ) -> Verification {
        let imprint = hash_parts(SHA256_OID, parts).unwrap();
        let token = tsa.token_for(&imprint).unwrap().to_der().unwrap();
        let mut tree = Asn1::parse(&token);
        for &path in OUTER_BER {
            tree.make_indefinite(path);
        }
        tree.make_indefinite(&[1, 0, 2, 1]);
        let info = match tree.node_mut(&[1, 0, 2, 1, 0]) {
            Asn1::Primitive(0x04, value) => value.clone(),
            _ => panic!("expected TSTInfo OCTET STRING"),
        };
        *tree.node_mut(&[1, 0, 2, 1, 0]) = replace(info);
        let ber = tree.encode();
        verify_document_timestamp(&ber, parts, &tsa.trust())
    }

    #[test]
    fn rfc3161_malformed_constructed_econtent_octet_strings_are_invalid() {
        let tsa = Tsa::new();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];
        let nested_definite = |info: Vec<u8>| Asn1::Constructed {
            tag: 0x24,
            indefinite: true,
            children: vec![Asn1::Constructed {
                tag: 0x24,
                indefinite: false,
                children: vec![Asn1::Primitive(0x04, info)],
            }],
        };
        let nested_indefinite = |info: Vec<u8>| Asn1::Constructed {
            tag: 0x24,
            indefinite: true,
            children: vec![Asn1::Constructed {
                tag: 0x24,
                indefinite: true,
                children: vec![Asn1::Primitive(0x04, info)],
            }],
        };
        let primitive_indefinite = |info: Vec<u8>| Asn1::Constructed {
            tag: 0x04,
            indefinite: true,
            children: vec![Asn1::Primitive(0x04, info)],
        };
        for (name, report) in [
            ("nested definite", verify_document_timestamp_with_econtent(&tsa, &parts, nested_definite)),
            ("nested indefinite", verify_document_timestamp_with_econtent(&tsa, &parts, nested_indefinite)),
            ("primitive indefinite", verify_document_timestamp_with_econtent(&tsa, &parts, primitive_indefinite)),
        ] {
            assert_eq!(report.integrity, "invalid", "{name}: {:?}", report.error);
            assert_eq!(report.timestamp, "invalid", "{name}: {:?}", report.error);
        }
    }

    fn der_tlv_test(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        encode_len(body.len(), &mut out);
        out.extend_from_slice(body);
        out
    }

    fn der_seq_test(items: &[Vec<u8>]) -> Vec<u8> {
        let mut body = Vec::new();
        for item in items {
            body.extend_from_slice(item);
        }
        der_tlv_test(0x30, &body)
    }

    fn test_qc_ext(compliance: bool, sscd: bool, kind_oid: &str) -> Extension {
        let mut stmts = Vec::new();
        if compliance {
            stmts.push(der_seq_test(&[Oid::new_unwrap("0.4.0.1862.1.1").to_der().unwrap()]));
        }
        if sscd {
            stmts.push(der_seq_test(&[Oid::new_unwrap("0.4.0.1862.1.4").to_der().unwrap()]));
        }
        stmts.push(der_seq_test(&[
            Oid::new_unwrap("0.4.0.1862.1.6").to_der().unwrap(),
            der_seq_test(&[Oid::new_unwrap(kind_oid).to_der().unwrap()]),
        ]));
        Extension {
            extn_id: crate::qc::ID_PE_QC_STATEMENTS,
            critical: false,
            extn_value: OctetString::new(der_seq_test(&stmts)).unwrap(),
        }
    }

    struct WithExtra(Name, Name, Vec<Extension>);

    impl BuilderProfile for WithExtra {
        fn get_issuer(&self, _: &Name) -> Name {
            self.0.clone()
        }

        fn get_subject(&self) -> Name {
            self.1.clone()
        }

        fn build_extensions(
            &self,
            _: SubjectPublicKeyInfoRef<'_>,
            _: SubjectPublicKeyInfoRef<'_>,
            _: &TbsCertificate,
        ) -> BuildResult<Vec<Extension>> {
            Ok(self.2.clone())
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn build_chain_cert(
        issuer: Name,
        subject: Name,
        serial: u8,
        key: &SigningKey,
        signer: &SigningKey,
        ca: bool,
        ku: der::flagset::FlagSet<KeyUsages>,
        ekus: Option<&[Oid]>,
        extra: Vec<Extension>,
    ) -> (Certificate, Vec<u8>) {
        let now = crate::now();
        let validity = Validity::new(
            (now - Duration::from_secs(86_400)).try_into().unwrap(),
            (now + Duration::from_secs(86_400 * 365)).try_into().unwrap(),
        );
        let public = SubjectPublicKeyInfo::from_key(key.verifying_key()).unwrap();
        let mut builder = CertificateBuilder::new(
            WithExtra(issuer, subject, extra),
            SerialNumber::new(&[serial]).unwrap(),
            validity,
            public,
        )
        .unwrap();
        builder.add_extension(&BasicConstraints { ca, path_len_constraint: None }).unwrap();
        builder.add_extension(&KeyUsage(ku)).unwrap();
        if let Some(oids) = ekus {
            builder.add_extension(&ExtendedKeyUsage(oids.to_vec())).unwrap();
        }
        let cert = builder.build::<_, DerSignature>(signer).unwrap();
        let der = cert.to_der().unwrap();
        (cert, der)
    }

    fn raw_cms_for_cert(leaf: &Certificate, inter: &Certificate, key: &SigningKey, parts: &[&[u8]]) -> Vec<u8> {
        let digest = OctetString::new(hash_parts(SHA256_OID, parts).unwrap()).unwrap();
        let attrs = Attributes::try_from(vec![
            test_attribute(CONTENT_TYPE, Any::encode_from(&DATA).unwrap()).unwrap(),
            test_attribute(MESSAGE_DIGEST, Any::encode_from(&digest).unwrap()).unwrap(),
        ])
        .unwrap();
        let sig: DerSignature = key.sign(&attrs.to_der().unwrap());
        let tbs = leaf.tbs_certificate();
        let digest_alg = AlgorithmIdentifierOwned { oid: SHA256_OID, parameters: None };
        let signer = SignerInfo {
            version: CmsVersion::V1,
            sid: SignerIdentifier::IssuerAndSerialNumber(IssuerAndSerialNumber {
                issuer: tbs.issuer().clone(),
                serial_number: tbs.serial_number().clone(),
            }),
            digest_alg: digest_alg.clone(),
            signed_attrs: Some(attrs),
            signature_algorithm: AlgorithmIdentifierOwned { oid: ECDSA_SHA256, parameters: None },
            signature: OctetString::new(sig.as_bytes().to_vec()).unwrap(),
            unsigned_attrs: None,
        };
        let signed = SignedData {
            version: CmsVersion::V1,
            digest_algorithms: vec![digest_alg].try_into().unwrap(),
            encap_content_info: EncapsulatedContentInfo { econtent_type: DATA, econtent: None },
            certificates: Some(
                vec![
                    CertificateChoices::Certificate(leaf.clone()),
                    CertificateChoices::Certificate(inter.clone()),
                ]
                .try_into()
                .unwrap(),
            ),
            crls: None,
            signer_infos: vec![signer].try_into().unwrap(),
        };
        ContentInfo { content_type: SIGNED_DATA, content: Any::encode_from(&signed).unwrap() }
            .to_der()
            .unwrap()
    }

    #[test]
    fn aca_eidas_chain_verifies_across_intermediate_eku_profiles() {
        const SERVER_AUTH: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.1");
        let root_key = SigningKey::from_slice(&[21; 32]).unwrap();
        let root_name: Name = "C=ES,CN=ACA Root Test".parse().unwrap();
        let (_, root_der) = build_chain_cert(
            root_name.clone(),
            root_name.clone(),
            1,
            &root_key,
            &root_key,
            true,
            KeyUsages::KeyCertSign | KeyUsages::CRLSign,
            None,
            vec![],
        );
        let trust = Trust::from_der(&root_der).unwrap();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];

        let cases: &[(&str, Option<&[Oid]>, bool)] = &[
            ("no EKU intermediate", None, true),
            ("clientAuth+emailProtection intermediate", Some(&[crate::CLIENT_AUTH, crate::EMAIL_PROTECTION]), true),
            ("clientAuth-only intermediate", Some(&[crate::CLIENT_AUTH]), true),
            ("serverAuth-only intermediate", Some(&[SERVER_AUTH]), false),
        ];

        for (idx, (label, inter_eku, expect_trusted)) in cases.iter().enumerate() {
            let inter_key = SigningKey::from_slice(&[30 + idx as u8; 32]).unwrap();
            let inter_name: Name = format!("C=ES,CN=ACA Inter {idx}").parse().unwrap();
            let (_, inter_der) = build_chain_cert(
                root_name.clone(),
                inter_name.clone(),
                10 + idx as u8,
                &inter_key,
                &root_key,
                true,
                KeyUsages::KeyCertSign | KeyUsages::CRLSign,
                *inter_eku,
                vec![],
            );
            let leaf_key = SigningKey::from_slice(&[50 + idx as u8; 32]).unwrap();
            let leaf_name: Name = format!("CN=ACA Signer {idx}").parse().unwrap();
            let (_, leaf_der) = build_chain_cert(
                inter_name,
                leaf_name,
                20 + idx as u8,
                &leaf_key,
                &inter_key,
                false,
                KeyUsages::DigitalSignature | KeyUsages::NonRepudiation | KeyUsages::KeyEncipherment,
                Some(&[crate::CLIENT_AUTH, crate::EMAIL_PROTECTION]),
                vec![test_qc_ext(true, true, "0.4.0.1862.1.6.1")],
            );
            let identity = crate::Identity::external(&leaf_der, &[&inter_der], move |alg, digest| {
                assert_eq!(alg, crate::Algorithm::P256);
                let sig: DerSignature = signature::hazmat::PrehashSigner::sign_prehash(&leaf_key, digest)?;
                Ok(sig.to_bytes().to_vec())
            })
            .unwrap();
            let consumed = |_: &[u8]| {};
            let cms = identity.detached(&parts, None, None, &consumed).unwrap();
            let report = verify_parts(&cms, message, &parts, true, &trust);
            assert_eq!(report.integrity, "valid", "{label}: {:?}", report.error);
            assert_eq!(report.certificate_usage, Some(true), "{label}");
            if *expect_trusted {
                assert_eq!(report.trust, "trusted", "{label}: {:?}", report.trust_reason);
                assert_eq!(report.trust_reason.as_deref(), Some("explicit_root"), "{label}");
                assert!(report.valid(), "{label}: {:?}", report.error);
            } else {
                assert_eq!(report.trust, "untrusted", "{label}");
                assert_eq!(report.trust_reason.as_deref(), Some("invalid_usage"), "{label}");
                assert!(!report.valid(), "{label}");
            }
        }
    }

    #[test]
    fn email_protection_non_repudiation_chain_rejects_client_auth_only_intermediate() {
        let root_key = SigningKey::from_slice(&[61; 32]).unwrap();
        let root_name: Name = "CN=SMIME Root".parse().unwrap();
        let (_, root_der) = build_chain_cert(
            root_name.clone(),
            root_name.clone(),
            1,
            &root_key,
            &root_key,
            true,
            KeyUsages::KeyCertSign | KeyUsages::CRLSign,
            None,
            vec![],
        );
        let trust = Trust::from_der(&root_der).unwrap();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];

        for (idx, (inter_eku, expect_trusted)) in [
            (&[crate::EMAIL_PROTECTION][..], true),
            (&[crate::CLIENT_AUTH][..], false),
        ]
        .into_iter()
        .enumerate()
        {
            let inter_key = SigningKey::from_slice(&[62 + idx as u8; 32]).unwrap();
            let inter_name: Name = format!("CN=SMIME Inter {idx}").parse().unwrap();
            let (_, inter_der) = build_chain_cert(
                root_name.clone(),
                inter_name.clone(),
                2 + idx as u8,
                &inter_key,
                &root_key,
                true,
                KeyUsages::KeyCertSign | KeyUsages::CRLSign,
                Some(inter_eku),
                vec![],
            );
            let leaf_key = SigningKey::from_slice(&[66 + idx as u8; 32]).unwrap();
            let (_, leaf_der) = build_chain_cert(
                inter_name,
                "CN=SMIME Signer".parse().unwrap(),
                10 + idx as u8,
                &leaf_key,
                &inter_key,
                false,
                KeyUsages::DigitalSignature | KeyUsages::NonRepudiation,
                Some(&[crate::CLIENT_AUTH, crate::EMAIL_PROTECTION]),
                vec![],
            );
            let identity = crate::Identity::external(&leaf_der, &[&inter_der], move |_, digest| {
                let sig: DerSignature = signature::hazmat::PrehashSigner::sign_prehash(&leaf_key, digest)?;
                Ok(sig.to_bytes().to_vec())
            })
            .unwrap();
            let consumed = |_: &[u8]| {};
            let cms = identity.detached(&parts, None, None, &consumed).unwrap();
            let report = verify_parts(&cms, message, &parts, true, &trust);
            assert_eq!(report.trust == "trusted", expect_trusted, "idx={idx}: {:?}", report.trust_reason);
            if !expect_trusted {
                assert_eq!(report.trust_reason.as_deref(), Some("invalid_usage"));
            }
        }
    }

    #[test]
    fn verify_rejects_cms_signed_by_qwac_or_tls_server_cert() {
        const SERVER_AUTH: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.1");
        let root_key = SigningKey::from_slice(&[71; 32]).unwrap();
        let root_name: Name = "CN=TLS Root".parse().unwrap();
        let (_, root_der) = build_chain_cert(
            root_name.clone(),
            root_name.clone(),
            1,
            &root_key,
            &root_key,
            true,
            KeyUsages::KeyCertSign | KeyUsages::CRLSign,
            None,
            vec![],
        );
        let inter_key = SigningKey::from_slice(&[72; 32]).unwrap();
        let inter_name: Name = "CN=TLS Inter".parse().unwrap();
        let (inter_cert, _) = build_chain_cert(
            root_name,
            inter_name.clone(),
            2,
            &inter_key,
            &root_key,
            true,
            KeyUsages::KeyCertSign | KeyUsages::CRLSign,
            None,
            vec![],
        );
        let trust = Trust::from_der(&root_der).unwrap();
        let message = b"prefix-middle-suffix";
        let parts = [&message[..6], &message[7..]];

        let bad_cases = [
            (
                "QWAC with clientAuth+emailProtection",
                &[crate::CLIENT_AUTH, crate::EMAIL_PROTECTION][..],
                vec![test_qc_ext(true, true, "0.4.0.1862.1.6.3")],
            ),
            ("TLS serverAuth only", &[SERVER_AUTH][..], vec![]),
            ("plain clientAuth only", &[crate::CLIENT_AUTH][..], vec![]),
        ];

        for (idx, (label, eku, extra)) in bad_cases.into_iter().enumerate() {
            let leaf_key = SigningKey::from_slice(&[75 + idx as u8; 32]).unwrap();
            let (leaf_cert, _) = build_chain_cert(
                inter_name.clone(),
                format!("CN=Bad Leaf {idx}").parse().unwrap(),
                20 + idx as u8,
                &leaf_key,
                &inter_key,
                false,
                KeyUsages::DigitalSignature | KeyUsages::NonRepudiation,
                Some(eku),
                extra,
            );
            let cms = raw_cms_for_cert(&leaf_cert, &inter_cert, &leaf_key, &parts);
            let report = verify_parts(&cms, message, &parts, false, &trust);
            assert_eq!(report.certificate_usage, Some(false), "{label}");
            assert_eq!(report.trust, "untrusted", "{label}");
            assert_eq!(report.trust_reason.as_deref(), Some("invalid_usage"), "{label}");
            assert!(!report.valid(), "{label}");
        }
    }
}
