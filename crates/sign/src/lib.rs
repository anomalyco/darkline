//! A signing identity binds one certificate to a private-key operation. Only the file
//! backend handles key bytes. A system or token backend gets just a digest of CMS attributes.

#![deny(unsafe_code)]

mod detached;
mod local;
#[path = "eutl/qc.rs"]
pub(crate) mod qc;
pub use local::create_local;

fn now() -> std::time::SystemTime {
    #[cfg(target_arch = "wasm32")]
    {
        let elapsed = web_time::SystemTime::now().duration_since(web_time::UNIX_EPOCH).unwrap_or_default();
        std::time::UNIX_EPOCH + elapsed
    }
    #[cfg(not(target_arch = "wasm32"))]
    std::time::SystemTime::now()
}

/// The Belgian eID middleware's PKCS#11 module, where this platform installs it.
pub fn eid_module() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let candidates = ["/usr/local/lib/libbeidpkcs11.dylib", "/opt/homebrew/lib/libbeidpkcs11.dylib"];
    #[cfg(target_os = "linux")]
    let candidates = [
        "/usr/local/lib/libbeidpkcs11.so",
        "/usr/lib/libbeidpkcs11.so",
        "/usr/lib/x86_64-linux-gnu/libbeidpkcs11.so",
        "/usr/lib/aarch64-linux-gnu/libbeidpkcs11.so",
    ];
    #[cfg(windows)]
    let candidates = [r"C:\Windows\System32\beidpkcs11.dll"];
    #[cfg(not(any(target_os = "macos", target_os = "linux", windows)))]
    let candidates: [&str; 0] = [];
    candidates.iter().map(PathBuf::from).find(|path| path.is_file())
}

mod file;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod system;
#[cfg(windows)]
#[allow(unsafe_code)] // CNG handles stay inside the platform provider.
#[path = "windows.rs"]
mod system;
#[cfg(all(any(target_os = "linux", target_os = "macos", windows), feature = "pkcs11", not(feature = "mas")))]
#[allow(unsafe_code)] // Only the PKCS#11 provider calls a user-selected driver.
mod token;
#[cfg(not(all(any(target_os = "linux", target_os = "macos", windows), feature = "pkcs11", not(feature = "mas"))))]
mod token {
    use super::*;
    fn unavailable() -> Box<dyn std::error::Error + Send + Sync> {
        if cfg!(feature = "mas") {
            "external PKCS#11 modules are not available in this build; use a system keychain or certificate file".into()
        } else {
            "PKCS#11 requires a desktop device".into()
        }
    }
    pub fn tokens(_: &std::path::Path) -> Result<Vec<Token>> {
        Err(unavailable())
    }
    pub fn open(_: &std::path::Path, _: Option<(&str, &str)>, _: UsagePolicy) -> Result<Vec<Candidate>> {
        Err(unavailable())
    }
}

use der::{Decode, Encode, asn1::ObjectIdentifier as Oid};
use rsa::{pkcs8::DecodePublicKey, traits::PublicKeyParts};
use sha2::{Digest, Sha256, Sha384};
use signature::hazmat::PrehashVerifier;
use std::{path::PathBuf, time::SystemTime};
use x509_cert::{
    Certificate,
    ext::pkix::{BasicConstraints, CertificatePolicies, ExtendedKeyUsage, KeyUsage},
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Debug)]
pub struct NoIdentities;

impl std::fmt::Display for NoIdentities {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("no currently valid document signing certificate found")
    }
}
impl std::error::Error for NoIdentities {}

#[derive(Clone, Debug)]
pub struct Token {
    pub name: String,
    pub needs_pin: bool,
}

/// Whether a certificate may sign only documents or also an explicit
/// non-document opt-in purpose.
#[derive(Clone, Copy, Debug, Default, Eq, PartialEq)]
pub enum UsagePolicy {
    #[default]
    Strict,
    AllowNonDocumentSigning,
}

/// A signing purpose declared by a certificate.
#[derive(Clone, Copy, Debug, Eq, PartialEq, Hash)]
pub enum CertPurpose {
    ClientAuth,
    SmartCardLogon,
    EmailProtection,
    ServerAuth,
    CodeSigning,
    TimeStamping,
    OcspSigning,
    WebsiteAuth,
}

impl CertPurpose {
    pub fn code(self) -> &'static str {
        match self {
            Self::ClientAuth => "client_auth",
            Self::SmartCardLogon => "smart_card_logon",
            Self::EmailProtection => "email_protection",
            Self::ServerAuth => "server_auth",
            Self::CodeSigning => "code_signing",
            Self::TimeStamping => "time_stamping",
            Self::OcspSigning => "ocsp_signing",
            Self::WebsiteAuth => "website_auth",
        }
    }

    pub fn label(self) -> &'static str {
        match self {
            Self::ClientAuth => "client authentication",
            Self::SmartCardLogon => "smart-card logon",
            Self::EmailProtection => "email protection",
            Self::ServerAuth => "server authentication",
            Self::CodeSigning => "code signing",
            Self::TimeStamping => "time stamping",
            Self::OcspSigning => "OCSP signing",
            Self::WebsiteAuth => "website authentication",
        }
    }
}

/// Why a certificate cannot sign under a usage policy.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum IneligibleReason {
    Expired,
    NotYetValid,
    KeyUsageExcludesSigning,
    EkuExcludesDocumentSigning,
    EkuExcludedByPolicy,
    IncompatiblePurpose,
    UnsupportedKey,
}

impl IneligibleReason {
    pub fn opt_in_eligible(self) -> bool {
        matches!(self, Self::EkuExcludesDocumentSigning)
    }

    pub fn code(self) -> &'static str {
        match self {
            Self::Expired => "expired",
            Self::NotYetValid => "not_yet_valid",
            Self::KeyUsageExcludesSigning => "key_usage_excludes_signing",
            Self::EkuExcludesDocumentSigning => "eku_excludes_document_signing",
            Self::EkuExcludedByPolicy => "eku_excluded_by_policy",
            Self::IncompatiblePurpose => "incompatible_purpose",
            Self::UnsupportedKey => "unsupported_key",
        }
    }

    pub fn message(self) -> &'static str {
        match self {
            Self::Expired => "certificate has expired",
            Self::NotYetValid => "certificate is not yet valid",
            Self::KeyUsageExcludesSigning => "certificate key usage excludes signing",
            Self::EkuExcludesDocumentSigning => "extended key usage excludes document signing",
            Self::EkuExcludedByPolicy => "signing purpose is disabled by store or certificate policy",
            Self::IncompatiblePurpose => "certificate purpose is incompatible with document signing",
            Self::UnsupportedKey => "unsupported certificate key",
        }
    }
}

/// Public metadata for a certificate that cannot be selected. Never carries
/// private key material or a PIN.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct IneligibleCertificate {
    pub subject: String,
    pub issuer: String,
    pub display_name: String,
    pub issuer_name: String,
    pub fingerprint: String,
    pub expires: String,
    pub not_before: String,
    pub token: Option<String>,
    pub label: Option<String>,
    pub reason: IneligibleReason,
    pub opt_in_eligible: bool,
    pub purposes: Vec<CertPurpose>,
}

#[allow(clippy::large_enum_variant)] // Discovered once per picker/list call; keeps the public enum unboxed.
pub enum Candidate {
    Eligible(Identity),
    Ineligible(IneligibleCertificate),
}

impl Candidate {
    pub fn fingerprint(&self) -> &str {
        match self {
            Self::Eligible(identity) => &identity.fingerprint,
            Self::Ineligible(ineligible) => &ineligible.fingerprint,
        }
    }

    pub fn is_eligible(&self) -> bool {
        matches!(self, Self::Eligible(_))
    }

    pub(crate) fn new(der: &[u8], key: impl Key + 'static, policy: UsagePolicy) -> Result<Self> {
        let cert = Certificate::from_der(der)?;
        let purposes = best_effort_purposes(&cert);
        let tbs = cert.tbs_certificate();
        if let Some(reason) = validity_reason(&cert)? {
            return Ok(Self::Ineligible(IneligibleCertificate::from_cert(der, &cert, reason, purposes)));
        }
        let algorithm = match certificate_algorithm(&cert, &key) {
            Ok(algorithm) => algorithm,
            Err(_) => {
                return Ok(Self::Ineligible(IneligibleCertificate::from_cert(der, &cert, IneligibleReason::UnsupportedKey, purposes)));
            }
        };
        let store = match key.store_usage() {
            Ok(store) => store,
            Err(_) => {
                return Ok(Self::Ineligible(IneligibleCertificate::from_cert(der, &cert, IneligibleReason::EkuExcludedByPolicy, purposes)));
            }
        };
        let subject = tbs.subject().to_string();
        let issuer = tbs.issuer().to_string();
        let fingerprint = hex::encode(Sha256::digest(der));
        let expires = tbs.validity().not_after.to_date_time().to_string();
        match evaluate_usage(&cert, store.as_ref(), policy) {
            Ok(UsageOutcome::Allowed { non_document_signing, purposes, .. }) => Ok(Self::Eligible(Identity {
                subject,
                issuer,
                fingerprint,
                expires,
                token: None,
                needs_pin: false,
                cert,
                chain: vec![],
                algorithm,
                key: Box::new(key),
                policy,
                non_document_signing,
                purposes,
                label: None,
            })),
            Ok(UsageOutcome::Denied { reason, purposes }) => {
                Ok(Self::Ineligible(IneligibleCertificate::from_cert(der, &cert, reason, purposes)))
            }
            Err(_) => Ok(Self::Ineligible(IneligibleCertificate::from_cert(
                der,
                &cert,
                IneligibleReason::IncompatiblePurpose,
                best_effort_purposes(&cert),
            ))),
        }
    }

    pub(crate) fn unsupported_key(der: &[u8], cert: &Certificate) -> Result<Self> {
        let reason = validity_reason(cert)?.unwrap_or(IneligibleReason::UnsupportedKey);
        Ok(Self::Ineligible(IneligibleCertificate::from_cert(der, cert, reason, best_effort_purposes(cert))))
    }

    pub(crate) fn sort_rank(&self) -> u8 {
        match self {
            Self::Eligible(identity) if !identity.is_non_document_signing() => 0,
            Self::Eligible(_) => 1,
            Self::Ineligible(ineligible) if ineligible.opt_in_eligible => 2,
            Self::Ineligible(_) => 3,
        }
    }
}

impl IneligibleCertificate {
    fn from_cert(der: &[u8], cert: &Certificate, reason: IneligibleReason, purposes: Vec<CertPurpose>) -> Self {
        let tbs = cert.tbs_certificate();
        let subject = tbs.subject().to_string();
        let issuer = tbs.issuer().to_string();
        Self {
            subject: subject.clone(),
            issuer: issuer.clone(),
            display_name: tbs.subject().common_name().ok().flatten().map(String::from).unwrap_or(subject),
            issuer_name: tbs.issuer().common_name().ok().flatten().map(String::from).unwrap_or(issuer),
            fingerprint: hex::encode(Sha256::digest(der)),
            expires: tbs.validity().not_after.to_date_time().to_string(),
            not_before: tbs.validity().not_before.to_date_time().to_string(),
            token: None,
            label: None,
            reason,
            opt_in_eligible: reason.opt_in_eligible(),
            purposes,
        }
    }
}

pub(crate) fn sort_candidates(candidates: &mut [Candidate]) {
    candidates.sort_by_key(Candidate::sort_rank);
}

pub(crate) fn is_ca_cert(der: &[u8]) -> bool {
    let Ok(cert) = Certificate::from_der(der) else { return false };
    let Ok(extension) = cert.tbs_certificate().get_extension::<BasicConstraints>() else { return false };
    extension.is_some_and(|(_, constraints)| constraints.ca)
}

pub(crate) fn eligible_only(candidates: Vec<Candidate>) -> Result<Vec<Identity>> {
    let mut identities = Vec::new();
    for candidate in candidates {
        if let Candidate::Eligible(identity) = candidate {
            identities.push(identity);
        }
    }
    if identities.is_empty() {
        return Err(NoIdentities.into());
    }
    Ok(identities)
}

/// List tokens that can be opened for private certificate discovery, without logging in.
pub fn tokens(path: &std::path::Path) -> Result<Vec<Token>> {
    token::tokens(path)
}

#[derive(Clone)]
pub enum Source {
    Pkcs12(PathBuf),
    Pem {
        certificates: PathBuf,
        key: Option<PathBuf>,
    },
    /// An explicitly chosen, trusted native library. Never take its path from a PDF.
    Pkcs11(PathBuf),
    /// A token selected by its exact name from `tokens`. Login lasts only for discovery.
    Pkcs11Login {
        module: PathBuf,
        token: String,
    },
    #[cfg(any(windows, target_os = "macos"))]
    System,
}

impl Source {
    /// Returns eligible and ineligible certificates ordered for selection.
    pub fn candidates(&self, password: &str, policy: UsagePolicy) -> Result<Vec<Candidate>> {
        let mut candidates = match self {
            Self::Pkcs12(path) => file::open(path, password, policy)?,
            Self::Pem { certificates, key } => file::pem(certificates, key.as_deref(), password, policy)?,
            Self::Pkcs11(path) => token::open(path, None, policy)?,
            Self::Pkcs11Login { module, token } => token::open(module, Some((token, password)), policy)?,
            #[cfg(any(windows, target_os = "macos"))]
            Self::System => system::open(policy)?,
        };
        sort_candidates(&mut candidates);
        Ok(candidates)
    }

    pub fn identities_with_policy(&self, password: &str, policy: UsagePolicy) -> Result<Vec<Identity>> {
        eligible_only(self.candidates(password, policy)?)
    }

    /// The PIN is requested only for the selected token, never sprayed across slots.
    pub fn identities(&self, password: &str) -> Result<Vec<Identity>> {
        self.identities_with_policy(password, UsagePolicy::Strict)
    }
}

pub struct Identity {
    pub subject: String,
    pub issuer: String,
    pub fingerprint: String,
    pub expires: String,
    pub token: Option<String>,
    pub needs_pin: bool,
    /// The token's label for this certificate (`CKA_LABEL`), when it is from a PKCS#11 token.
    pub label: Option<String>,
    cert: Certificate,
    chain: Vec<Certificate>,
    algorithm: Algorithm,
    key: Box<dyn Key>,
    policy: UsagePolicy,
    non_document_signing: bool,
    purposes: Vec<CertPurpose>,
}

pub(crate) trait Key: Send {
    // A cached system-store entry may have been removed or restricted since selection.
    fn refresh(&self) -> Result<Option<Box<dyn Key>>> {
        Ok(None)
    }

    // A system store can restrict uses further without changing the signed certificate.
    fn store_usage(&self) -> Result<Option<ExtendedKeyUsage>> {
        Ok(None)
    }

    fn supports(&self, algorithm: Algorithm) -> bool {
        matches!(algorithm, Algorithm::Rsa | Algorithm::P256 | Algorithm::P384 | Algorithm::P521)
    }

    // Only pure Ed25519 takes the original attributes. All other providers receive a digest.
    fn sign(&self, algorithm: Algorithm, input: &[u8], pin: Option<&str>) -> Result<Vec<u8>>;
}

fn validity_reason(cert: &Certificate) -> Result<Option<IneligibleReason>> {
    let validity = cert.tbs_certificate().validity();
    let now = now().duration_since(SystemTime::UNIX_EPOCH)?;
    if now < validity.not_before.to_unix_duration() {
        return Ok(Some(IneligibleReason::NotYetValid));
    }
    if now > validity.not_after.to_unix_duration() {
        return Ok(Some(IneligibleReason::Expired));
    }
    Ok(None)
}

fn check_eligibility(cert: &Certificate, key: &dyn Key, policy: UsagePolicy) -> Result<(bool, Vec<CertPurpose>)> {
    if validity_reason(cert)?.is_some() {
        return Err("the certificate is outside its validity period".into());
    }
    match evaluate_usage(cert, key.store_usage()?.as_ref(), policy)? {
        UsageOutcome::Allowed { non_document_signing, purposes, .. } => Ok((non_document_signing, purposes)),
        UsageOutcome::Denied { reason, .. } => Err(usage_error(reason)),
    }
}

const ANY_EXTENDED_KEY_USAGE: Oid = Oid::new_unwrap("2.5.29.37.0");
const DOCUMENT_SIGNING: [Oid; 4] = [
    Oid::new_unwrap("1.3.6.1.5.5.7.3.36"),      // RFC 9336
    Oid::new_unwrap("1.3.6.1.4.1.311.10.3.12"), // Microsoft document signing
    Oid::new_unwrap("1.2.840.113583.1.1.5"),    // PDF signing
    ANY_EXTENDED_KEY_USAGE,                     // anyExtendedKeyUsage
];
const EMAIL_PROTECTION: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.4");
const CLIENT_AUTH: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.2");
const SMART_CARD_LOGON: Oid = Oid::new_unwrap("1.3.6.1.4.1.311.20.2.2");
const SERVER_AUTH: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.1");
const CODE_SIGNING: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.3");
const TIME_STAMPING: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.8");
const OCSP_SIGNING: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.9");
// AD CS can restrict a certificate even without EKU. MS-WCCE §2.2.2.7.7.3
// encodes Application Policies as CertificatePolicies under a different OID.
const APPLICATION_POLICIES: Oid = Oid::new_unwrap("1.3.6.1.4.1.311.21.10");
const ANY_APPLICATION: Oid = Oid::new_unwrap("1.3.6.1.4.1.311.10.12.1");
const OPT_IN_EKUS: [Oid; 3] = [EMAIL_PROTECTION, CLIENT_AUTH, SMART_CARD_LOGON];
const INCOMPATIBLE_EKUS: [Oid; 4] = [SERVER_AUTH, CODE_SIGNING, TIME_STAMPING, OCSP_SIGNING];

enum UsageOutcome {
    Allowed {
        #[cfg_attr(not(any(feature = "timestamp", test)), allow(dead_code))]
        oids: Vec<&'static Oid>,
        non_document_signing: bool,
        purposes: Vec<CertPurpose>,
    },
    Denied { reason: IneligibleReason, purposes: Vec<CertPurpose> },
}

fn usage_error(reason: IneligibleReason) -> Box<dyn std::error::Error + Send + Sync> {
    if reason == IneligibleReason::KeyUsageExcludesSigning {
        "certificate key usage excludes signing".into()
    } else {
        "extended key usage excludes document signing".into()
    }
}

fn purpose_for_oid(oid: &Oid) -> Option<CertPurpose> {
    if *oid == CLIENT_AUTH {
        Some(CertPurpose::ClientAuth)
    } else if *oid == SMART_CARD_LOGON {
        Some(CertPurpose::SmartCardLogon)
    } else if *oid == EMAIL_PROTECTION {
        Some(CertPurpose::EmailProtection)
    } else if *oid == SERVER_AUTH {
        Some(CertPurpose::ServerAuth)
    } else if *oid == CODE_SIGNING {
        Some(CertPurpose::CodeSigning)
    } else if *oid == TIME_STAMPING {
        Some(CertPurpose::TimeStamping)
    } else if *oid == OCSP_SIGNING {
        Some(CertPurpose::OcspSigning)
    } else {
        None
    }
}

fn extract_purposes(
    extension: Option<&ExtendedKeyUsage>,
    applications: Option<&CertificatePolicies>,
    is_qc_web: bool,
) -> Vec<CertPurpose> {
    let mut purposes = Vec::new();
    let mut push = |purpose: CertPurpose| {
        if !purposes.contains(&purpose) {
            purposes.push(purpose);
        }
    };
    if let Some(usage) = extension {
        for oid in &usage.0 {
            if let Some(purpose) = purpose_for_oid(oid) {
                push(purpose);
            }
        }
    } else if let Some(policies) = applications {
        for policy in &policies.0 {
            if let Some(purpose) = purpose_for_oid(&policy.policy_identifier) {
                push(purpose);
            }
        }
    }
    if is_qc_web {
        push(CertPurpose::WebsiteAuth);
    }
    purposes
}

fn best_effort_purposes(cert: &Certificate) -> Vec<CertPurpose> {
    let tbs = cert.tbs_certificate();
    let extension = tbs.get_extension::<ExtendedKeyUsage>().ok().flatten().map(|(_, usage)| usage);
    let applications = tbs
        .extensions()
        .into_iter()
        .flatten()
        .find(|e| e.extn_id == APPLICATION_POLICIES)
        .and_then(|e| CertificatePolicies::from_der(e.extn_value.as_bytes()).ok());
    let is_qc_web = tbs
        .extensions()
        .into_iter()
        .flatten()
        .find(|e| e.extn_id == qc::ID_PE_QC_STATEMENTS)
        .and_then(|e| qc::parse_qc_statements(e.extn_value.as_bytes()).ok())
        .is_some_and(|q| q.qc_types.contains(&qc::QcType::Web));
    extract_purposes(extension.as_ref(), applications.as_ref(), is_qc_web)
}

fn evaluate_usage(cert: &Certificate, store: Option<&ExtendedKeyUsage>, policy: UsagePolicy) -> Result<UsageOutcome> {
    let tbs = cert.tbs_certificate();
    let key_usage = tbs.get_extension::<KeyUsage>()?.map(|(_, usage)| usage);
    if let Some(usage) = key_usage
        && !usage.digital_signature()
        && !usage.non_repudiation()
    {
        return Ok(UsageOutcome::Denied {
            reason: IneligibleReason::KeyUsageExcludesSigning,
            purposes: best_effort_purposes(cert),
        });
    }

    // A digitalSignature bit alone also occurs on TLS and device identities. If a
    // purpose is restricted, the same signing purpose must be allowed by each list.
    let extension = tbs.get_extension::<ExtendedKeyUsage>()?.map(|(_, usage)| usage);
    let mut policies = tbs.extensions().into_iter().flatten().filter(|e| e.extn_id == APPLICATION_POLICIES);
    let applications = policies.next().map(|e| CertificatePolicies::from_der(e.extn_value.as_bytes())).transpose()?;
    if policies.next().is_some() {
        return Err("duplicate application policies extension".into());
    }

    let mut qc_exts = tbs.extensions().into_iter().flatten().filter(|e| e.extn_id == qc::ID_PE_QC_STATEMENTS);
    let qc_first = qc_exts.next();
    if qc_exts.next().is_some() {
        return Err("duplicate qcStatements extension".into());
    }
    let qc = qc_first.map(|e| qc::parse_qc_statements(e.extn_value.as_bytes())).transpose()?;

    let has_signing_ku = key_usage.is_some_and(|u| u.digital_signature() || u.non_repudiation());
    let has_non_repudiation = key_usage.is_some_and(|u| u.non_repudiation());
    let is_qc_web = qc.as_ref().is_some_and(|q| q.qc_types.contains(&qc::QcType::Web));
    // EU eIDAS qualified signing/seal certificates (such as Spanish ACA/FNMT) often carry
    // only clientAuth and/or emailProtection in EKU alongside QcCompliance + QcType eSign/eSeal.
    // Standard S/MIME-backed PAdES certificates pair emailProtection with nonRepudiation.
    // Never relax EKU (or permit omitted/wildcard EKU) for website authentication (QWAC) certs.
    let is_eidas_signing = has_signing_ku
        && qc.as_ref().is_some_and(|q| {
            q.compliance
                && q.cc_legislation.is_empty()
                && matches!(q.qc_types.first(), Some(qc::QcType::ESign | qc::QcType::ESeal))
                && q.qc_types.iter().all(|kind| Some(kind) == q.qc_types.first())
        });
    let allow_email_protection = is_eidas_signing || (has_non_repudiation && !is_qc_web);
    let allow_client_auth = is_eidas_signing;
    let purposes = extract_purposes(extension.as_ref(), applications.as_ref(), is_qc_web);

    let matches_lists = |oid: &Oid,
                         ext: Option<&ExtendedKeyUsage>,
                         st: Option<&ExtendedKeyUsage>,
                         apps: Option<&CertificatePolicies>| {
        (!is_qc_web || (*oid != ANY_EXTENDED_KEY_USAGE && ext.is_some()))
            && ext.is_none_or(|u| u.0.contains(oid))
            && st.is_none_or(|u| u.0.contains(oid))
            && apps.is_none_or(|a| {
                a.0.iter().any(|p| p.policy_identifier == *oid || p.policy_identifier == ANY_APPLICATION)
            })
    };

    let mut strict_candidates: Vec<&'static Oid> = DOCUMENT_SIGNING.iter().collect();
    if allow_email_protection {
        strict_candidates.push(&EMAIL_PROTECTION);
    }
    if allow_client_auth {
        strict_candidates.push(&CLIENT_AUTH);
    }
    let strict_allowed: Vec<&'static Oid> = strict_candidates
        .iter()
        .copied()
        .filter(|&oid| matches_lists(oid, extension.as_ref(), store, applications.as_ref()))
        .collect();
    if !strict_allowed.is_empty() {
        return Ok(UsageOutcome::Allowed { oids: strict_allowed, non_document_signing: false, purposes });
    }

    if is_qc_web {
        return Ok(UsageOutcome::Denied { reason: IneligibleReason::IncompatiblePurpose, purposes });
    }
    if store.is_some()
        && strict_candidates
            .iter()
            .copied()
            .any(|oid| matches_lists(oid, extension.as_ref(), None, applications.as_ref()))
    {
        return Ok(UsageOutcome::Denied { reason: IneligibleReason::EkuExcludedByPolicy, purposes });
    }
    if extension.is_some()
        && applications.is_some()
        && strict_candidates.iter().copied().any(|oid| matches_lists(oid, extension.as_ref(), store, None))
    {
        return Ok(UsageOutcome::Denied { reason: IneligibleReason::EkuExcludedByPolicy, purposes });
    }
    let incompatible = extension.as_ref().is_some_and(|u| u.0.iter().any(|oid| INCOMPATIBLE_EKUS.contains(oid)))
        || applications.as_ref().is_some_and(|a| a.0.iter().any(|p| INCOMPATIBLE_EKUS.contains(&p.policy_identifier)));
    if incompatible {
        return Ok(UsageOutcome::Denied { reason: IneligibleReason::IncompatiblePurpose, purposes });
    }

    let opt_in_no_store: Vec<&'static Oid> = OPT_IN_EKUS
        .iter()
        .filter(|&oid| matches_lists(oid, extension.as_ref(), None, applications.as_ref()))
        .collect();
    let opt_in_no_apps: Vec<&'static Oid> = if extension.is_some() && applications.is_some() {
        OPT_IN_EKUS
            .iter()
            .filter(|&oid| matches_lists(oid, extension.as_ref(), None, None))
            .collect()
    } else {
        Vec::new()
    };
    let opt_in_allowed: Vec<&'static Oid> = OPT_IN_EKUS
        .iter()
        .filter(|&oid| matches_lists(oid, extension.as_ref(), store, applications.as_ref()))
        .collect();
    if !opt_in_allowed.is_empty() {
        if !has_signing_ku {
            return Ok(UsageOutcome::Denied { reason: IneligibleReason::KeyUsageExcludesSigning, purposes });
        }
        if policy == UsagePolicy::AllowNonDocumentSigning {
            return Ok(UsageOutcome::Allowed { oids: opt_in_allowed, non_document_signing: true, purposes });
        }
        return Ok(UsageOutcome::Denied { reason: IneligibleReason::EkuExcludesDocumentSigning, purposes });
    }
    if store.is_some() && !opt_in_no_store.is_empty() {
        return Ok(UsageOutcome::Denied { reason: IneligibleReason::EkuExcludedByPolicy, purposes });
    }
    if extension.is_some() && applications.is_some() && !opt_in_no_apps.is_empty() {
        return Ok(UsageOutcome::Denied { reason: IneligibleReason::EkuExcludedByPolicy, purposes });
    }
    Ok(UsageOutcome::Denied { reason: IneligibleReason::IncompatiblePurpose, purposes })
}

#[cfg(any(feature = "timestamp", test))]
fn check_usage_with_policy(
    cert: &Certificate,
    store: Option<ExtendedKeyUsage>,
    policy: UsagePolicy,
) -> Result<std::vec::IntoIter<&'static Oid>> {
    match evaluate_usage(cert, store.as_ref(), policy)? {
        UsageOutcome::Allowed { oids, .. } => Ok(oids.into_iter()),
        UsageOutcome::Denied { reason, .. } => Err(usage_error(reason)),
    }
}

#[cfg(any(feature = "timestamp", test))]
fn check_usage(cert: &Certificate, store: Option<ExtendedKeyUsage>) -> Result<impl Iterator<Item = &'static Oid>> {
    check_usage_with_policy(cert, store, UsagePolicy::Strict)
}

/// Input to a signing provider. Return the signature octets, using DER for ECDSA.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum Algorithm {
    /// PKCS#1 v1.5 over the raw 32-byte SHA-256 digest (before DigestInfo encoding).
    Rsa,
    /// PSS over a SHA-256 digest with MGF1-SHA-256 and 32 bytes of salt.
    RsaPss,
    /// ECDSA over a SHA-256 digest.
    P256,
    /// ECDSA over a SHA-384 digest.
    P384,
    /// ECDSA over a SHA-512 digest.
    P521,
    /// Pure Ed25519 over the encoded CMS signed attributes, not a prehash.
    Ed25519,
}

impl Algorithm {
    fn hash(self, parts: &[&[u8]], consumed: &dyn Fn(&[u8])) -> Vec<u8> {
        fn digest<D: Digest>(parts: &[&[u8]], consumed: &dyn Fn(&[u8])) -> Vec<u8> {
            let mut hash = D::new();
            for part in parts {
                for chunk in part.chunks(1 << 20) {
                    hash.update(chunk);
                    consumed(chunk);
                }
            }
            hash.finalize().to_vec()
        }
        match self {
            Self::Rsa | Self::RsaPss | Self::P256 => digest::<Sha256>(parts, consumed),
            Self::P384 => digest::<Sha384>(parts, consumed),
            Self::P521 | Self::Ed25519 => digest::<sha2::Sha512>(parts, consumed),
        }
    }

    fn verify(self, spki: &[u8], input: &[u8], signature: &[u8]) -> Result<()> {
        match self {
            Self::Rsa => rsa::pkcs1v15::VerifyingKey::<Sha256>::new(rsa::PublicKey::from_public_key_der(spki)?)
                .verify_prehash(input, &rsa::pkcs1v15::Signature::try_from(signature)?)?,
            Self::RsaPss => detached::verify_pss(spki, detached::SHA256_OID, input, signature, 32)?,
            Self::P256 => p256::ecdsa::VerifyingKey::from_public_key_der(spki)?
                .verify_prehash(input, &p256::ecdsa::Signature::from_der(signature)?)?,
            Self::P384 => p384::ecdsa::VerifyingKey::from_public_key_der(spki)?
                .verify_prehash(input, &p384::ecdsa::Signature::from_der(signature)?)?,
            Self::P521 => p521::ecdsa::VerifyingKey::from_public_key_der(spki)?
                .verify_prehash(input, &p521::ecdsa::Signature::from_der(signature)?)?,
            Self::Ed25519 => ed25519_dalek::VerifyingKey::from_public_key_der(spki)?
                .verify_strict(input, &ed25519_dalek::Signature::try_from(signature)?)?,
        }
        Ok(())
    }

    // CNG and PKCS#11 return fixed-width r || s. CMS takes the ASN.1 ECDSA signature.
    #[cfg(any(windows, all(any(target_os = "linux", target_os = "macos"), feature = "pkcs11", not(feature = "mas"))))]
    fn encode_signature(self, bytes: Vec<u8>) -> Result<Vec<u8>> {
        Ok(match self {
            Self::Rsa => bytes,
            Self::RsaPss | Self::Ed25519 => return Err("unsupported provider algorithm".into()),
            Self::P256 => p256::ecdsa::Signature::from_slice(&bytes)?.to_der().as_bytes().to_vec(),
            Self::P384 => p384::ecdsa::Signature::from_slice(&bytes)?.to_der().as_bytes().to_vec(),
            Self::P521 => p521::ecdsa::Signature::from_slice(&bytes)?.to_der().as_bytes().to_vec(),
        })
    }
}

fn issued_by(child: &Certificate, candidate: &Certificate) -> Result<bool> {
    use x509_cert::ext::pkix::{AuthorityKeyIdentifier, BasicConstraints, SubjectKeyIdentifier, name::GeneralName};

    let tbs = child.tbs_certificate();
    let issuer = candidate.tbs_certificate();
    let spki = issuer.subject_public_key_info();
    // A rollover certificate can be self-issued but signed by the previous key.
    if tbs.issuer() != issuer.subject()
        || (tbs.issuer() == tbs.subject() && tbs.subject_public_key_info() == spki)
        || tbs.signature() != child.signature_algorithm()
        || issuer.get_extension::<BasicConstraints>()?.is_some_and(|(_, c)| !c.ca)
        || issuer.get_extension::<KeyUsage>()?.is_some_and(|(_, u)| !u.key_cert_sign())
    {
        return Ok(false);
    }
    let aki = tbs.get_extension::<AuthorityKeyIdentifier>()?.map(|(_, id)| id).unwrap_or_default();
    let ski = issuer.get_extension::<SubjectKeyIdentifier>()?.map(|(_, id)| id.0);
    if matches!((&aki.key_identifier, &ski), (Some(a), Some(s)) if a != s)
        || aki.authority_cert_serial_number.as_ref().is_some_and(|n| n != issuer.serial_number())
        || aki
            .authority_cert_issuer
            .as_ref()
            .is_some_and(|names| !names.iter().any(|name| matches!(name, GeneralName::DirectoryName(dn) if dn == issuer.issuer())))
    {
        return Ok(false);
    }

    // In builds without webpki, require an identifying match beyond the name.
    #[cfg(not(feature = "timestamp"))]
    {
        Ok((aki.key_identifier.is_some() && ski.is_some())
            || (aki.authority_cert_issuer.is_some() && aki.authority_cert_serial_number.is_some()))
    }
    #[cfg(feature = "timestamp")]
    {
        let key = spki.subject_public_key.as_bytes().ok_or("invalid issuer key")?;
        let signature = child.signature().as_bytes().ok_or("invalid certificate signature")?;
        let key_alg = der::Any::encode_from(&spki.algorithm)?;
        let sig_alg = der::Any::encode_from(child.signature_algorithm())?;
        let signed = tbs.to_der()?;
        Ok(webpki::ALL_VERIFICATION_ALGS.iter().any(|alg| {
            alg.signature_alg_id().as_ref() == sig_alg.value()
                && alg.public_key_alg_id().as_ref() == key_alg.value()
                && alg.verify_signature(key, &signed, signature).is_ok()
        }))
    }
}

fn certificate_algorithm(cert: &Certificate, key: &dyn Key) -> Result<Algorithm> {
    let tbs = cert.tbs_certificate();
    let spki = tbs.subject_public_key_info().to_der()?;
    let algorithm = if tbs.subject_public_key_info().algorithm.oid == detached::RSA_PSS {
        detached::pss_key(&spki, detached::SHA256_OID, 32)?;
        Algorithm::RsaPss
    } else if let Ok(public) = rsa::PublicKey::from_public_key_der(&spki) {
        if public.n().bit_width() < 2048 {
            return Err("RSA signing needs at least 2048 bits".into());
        }
        Algorithm::Rsa
    } else if p256::ecdsa::VerifyingKey::from_public_key_der(&spki).is_ok() {
        Algorithm::P256
    } else if p384::ecdsa::VerifyingKey::from_public_key_der(&spki).is_ok() {
        Algorithm::P384
    } else if p521::ecdsa::VerifyingKey::from_public_key_der(&spki).is_ok() {
        Algorithm::P521
    } else if ed25519_dalek::VerifyingKey::from_public_key_der(&spki).is_ok() {
        Algorithm::Ed25519
    } else {
        return Err("unsupported certificate key".into());
    };
    if !key.supports(algorithm) {
        return Err("unsupported provider algorithm".into());
    }
    Ok(algorithm)
}

struct External<F>(F);

impl<F: Fn(Algorithm, &[u8]) -> Result<Vec<u8>> + Send> Key for External<F> {
    fn supports(&self, _: Algorithm) -> bool {
        true
    }

    fn sign(&self, algorithm: Algorithm, input: &[u8], _: Option<&str>) -> Result<Vec<u8>> {
        (self.0)(algorithm, input)
    }
}

impl Identity {
    /// Use a key held by the caller, for example in a remote signing service.
    /// Supply the DER leaf and its DER issuers in order, starting with the immediate issuer.
    /// The callback runs synchronously and manages its own authorization. It receives
    /// only the input described by [Algorithm]. Its result is checked against the leaf
    /// before timestamping or writing the signature.
    pub fn external(
        leaf: &[u8],
        issuers: &[&[u8]],
        sign: impl Fn(Algorithm, &[u8]) -> Result<Vec<u8>> + Send + 'static,
    ) -> Result<Self> {
        Self::external_with_policy(leaf, issuers, UsagePolicy::Strict, sign)
    }

    /// Like [Self::external], allowing certificates that name only non-document
    /// signing purposes when the caller explicitly selects that policy.
    pub fn external_with_policy(
        leaf: &[u8],
        issuers: &[&[u8]],
        policy: UsagePolicy,
        sign: impl Fn(Algorithm, &[u8]) -> Result<Vec<u8>> + Send + 'static,
    ) -> Result<Self> {
        let mut identity = Self::new_with_policy(leaf, External(sign), policy)?;
        for issuer in issuers {
            if !identity.add_issuer(issuer) {
                return Err("invalid or out-of-order signing certificate chain".into());
            }
        }
        Ok(identity)
    }

    pub fn usage_policy(&self) -> UsagePolicy {
        self.policy
    }

    pub fn is_non_document_signing(&self) -> bool {
        self.non_document_signing
    }

    pub fn purposes(&self) -> &[CertPurpose] {
        &self.purposes
    }

    pub fn not_before(&self) -> String {
        self.cert.tbs_certificate().validity().not_before.to_date_time().to_string()
    }

    fn new_with_policy(der: &[u8], key: impl Key + 'static, policy: UsagePolicy) -> Result<Self> {
        let cert = Certificate::from_der(der)?;
        let (non_document_signing, purposes) = check_eligibility(&cert, &key, policy)?;
        let algorithm = certificate_algorithm(&cert, &key)?;
        let tbs = cert.tbs_certificate();
        Ok(Self {
            subject: tbs.subject().to_string(),
            issuer: tbs.issuer().to_string(),
            fingerprint: hex::encode(Sha256::digest(der)),
            expires: tbs.validity().not_after.to_date_time().to_string(),
            token: None,
            needs_pin: false,
            label: None,
            cert,
            chain: vec![],
            algorithm,
            key: Box::new(key),
            policy,
            non_document_signing,
            purposes,
        })
    }

    /// Select RSASSA-PSS with SHA-256, MGF1-SHA-256 and a 32-byte salt for a compatible RSA identity.
    pub fn use_rsa_pss(&mut self) -> Result<()> {
        if !matches!(self.algorithm, Algorithm::Rsa | Algorithm::RsaPss) || !self.key.supports(Algorithm::RsaPss) {
            return Err("RSA-PSS requires a compatible RSA identity".into());
        }
        self.algorithm = Algorithm::RsaPss;
        Ok(())
    }

    // The rest of the chain is a convenience for the verifier. Never treat a certificate
    // found next to the signer as a trust anchor, or include unrelated identities.
    fn add_issuer(&mut self, bytes: &[u8]) -> bool {
        if self.chain.len() >= 12 {
            return false;
        }
        let Ok(cert) = Certificate::from_der(bytes) else { return false };
        let child = self.chain.last().unwrap_or(&self.cert);
        if cert == self.cert || self.chain.contains(&cert) || !issued_by(child, &cert).unwrap_or(false) {
            return false;
        }
        self.chain.push(cert);
        true
    }

    pub fn display_name(&self) -> String {
        self.cert.tbs_certificate().subject().common_name().ok().flatten().map(String::from).unwrap_or_else(|| self.subject.clone())
    }

    pub fn issuer_name(&self) -> String {
        self.cert.tbs_certificate().issuer().common_name().ok().flatten().map(String::from).unwrap_or_else(|| self.issuer.clone())
    }

    /// Verify the provider's answer before publishing anything. A stale store handle, a
    /// mismatched key bag or a reused token object ID must never produce an invalid PDF.
    fn sign_attributes(&self, attrs: &[u8], pin: Option<&str>) -> Result<Vec<u8>> {
        // The picker may have been open past expiry or a change to the store policy.
        let fresh = self.key.refresh()?;
        let key = fresh.as_deref().unwrap_or(self.key.as_ref());
        check_eligibility(&self.cert, key, self.policy)?;
        let spki = self.cert.tbs_certificate().subject_public_key_info().to_der()?;
        // RFC 8419: SHA-512 covers the content, but Ed25519 signs the SET itself (not Ed25519ph).
        let digest;
        let input = if matches!(self.algorithm, Algorithm::Ed25519) {
            attrs
        } else {
            digest = self.algorithm.hash(&[attrs], &|_| {});
            &digest
        };
        let sig = key.sign(self.algorithm, input, pin)?;
        self.algorithm.verify(&spki, input, &sig).map_err(|_| "signature does not match the selected certificate")?;
        Ok(sig)
    }
}

#[cfg(feature = "timestamp")]
mod timestamp;
#[cfg(feature = "timestamp")]
mod ocsp;
#[cfg(feature = "timestamp")]
mod fetch;
#[cfg(feature = "timestamp")]
mod validation;
#[cfg(feature = "timestamp")]
pub use timestamp::TimestampServer;
#[cfg(feature = "timestamp")]
pub use timestamp::{document_timestamp, document_timestamp_certs, verify_document_timestamp};
#[cfg(feature = "timestamp")]
pub use fetch::{Fetched, fetch_revocation, signer_revocation};
#[cfg(feature = "timestamp")]
pub use validation::{
    ValidationEvidence, check_evidence, crl_der, validation_certs, validation_certs_with_policy, validation_certs_with_policy_and_fetch, vri_key,
};
#[cfg(feature = "timestamp")]
mod cms_ber;
#[cfg(feature = "timestamp")]
pub mod csc;
#[cfg(feature = "timestamp")]
pub mod eutl;
#[cfg(feature = "timestamp")]
mod verify;
#[cfg(feature = "timestamp")]
pub use verify::{CertificateInfo, DocumentHashes, Trust, Verification, verify};

/// Fetch and authenticate a signature timestamp. The authority receives only an imprint.
pub trait Timestamp {
    fn token(&self, imprint: &[u8]) -> Result<cms::content_info::ContentInfo>;
}

#[cfg(test)]
mod tests {
    use super::*;
    use der::asn1::OctetString;
    use p256::ecdsa::{DerSignature, SigningKey};
    use signature::hazmat::PrehashSigner;
    use std::time::Duration;
    use x509_cert::{
        TbsCertificate,
        builder::{Builder, CertificateBuilder, Result as BuildResult, profile::BuilderProfile},
        ext::{
            Extension,
            pkix::{BasicConstraints, KeyUsages, certpolicy::PolicyInformation},
        },
        name::Name,
        serial_number::SerialNumber,
        spki::{SubjectPublicKeyInfo, SubjectPublicKeyInfoRef},
        time::Validity,
    };

    struct Plain(Name, Name, Vec<Extension>);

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
            Ok(self.2.clone())
        }
    }

    fn der_tlv(tag: u8, body: &[u8]) -> Vec<u8> {
        let mut out = vec![tag];
        if body.len() < 0x80 {
            out.push(body.len() as u8);
        } else {
            let bytes = body.len().to_be_bytes();
            let start = bytes.iter().position(|&b| b != 0).unwrap();
            out.push(0x80 | (bytes.len() - start) as u8);
            out.extend_from_slice(&bytes[start..]);
        }
        out.extend_from_slice(body);
        out
    }

    fn der_seq(items: &[Vec<u8>]) -> Vec<u8> {
        let mut body = Vec::new();
        for item in items {
            body.extend_from_slice(item);
        }
        der_tlv(0x30, &body)
    }

    fn der_oid(oid: &str) -> Vec<u8> {
        Oid::new_unwrap(oid).to_der().unwrap()
    }

    fn qc_ext(compliance: bool, types: &[&str]) -> Extension {
        let mut stmts = Vec::new();
        if compliance {
            stmts.push(der_seq(&[der_oid("0.4.0.1862.1.1")]));
        }
        if !types.is_empty() {
            let type_oids: Vec<Vec<u8>> = types.iter().map(|oid| der_oid(oid)).collect();
            stmts.push(der_seq(&[der_oid("0.4.0.1862.1.6"), der_seq(&type_oids)]));
        }
        Extension {
            extn_id: qc::ID_PE_QC_STATEMENTS,
            critical: false,
            extn_value: OctetString::new(der_seq(&stmts)).unwrap(),
        }
    }

    fn app_policies_ext(oids: &[Oid]) -> Extension {
        let policies = CertificatePolicies(
            oids.iter()
                .map(|oid| PolicyInformation { policy_identifier: *oid, policy_qualifiers: None })
                .collect(),
        );
        Extension {
            extn_id: APPLICATION_POLICIES,
            critical: false,
            extn_value: OctetString::new(policies.to_der().unwrap()).unwrap(),
        }
    }

    fn build_leaf_with_validity(
        ku: Option<der::flagset::FlagSet<KeyUsages>>,
        ekus: Option<&[Oid]>,
        extra: Vec<Extension>,
        not_before: std::time::SystemTime,
        not_after: std::time::SystemTime,
    ) -> (SigningKey, Certificate, Vec<u8>) {
        let key = SigningKey::from_slice(&[7; 32]).unwrap();
        let name: Name = "CN=Usage Test Signer".parse().unwrap();
        let validity = Validity::new(not_before.try_into().unwrap(), not_after.try_into().unwrap());
        let public = SubjectPublicKeyInfo::from_key(key.verifying_key()).unwrap();
        let mut builder = CertificateBuilder::new(
            Plain(name.clone(), name, extra),
            SerialNumber::new(&[1]).unwrap(),
            validity,
            public,
        )
        .unwrap();
        builder.add_extension(&BasicConstraints { ca: false, path_len_constraint: None }).unwrap();
        if let Some(usage) = ku {
            builder.add_extension(&KeyUsage(usage)).unwrap();
        }
        if let Some(oids) = ekus {
            builder.add_extension(&ExtendedKeyUsage(oids.to_vec())).unwrap();
        }
        let cert = builder.build::<_, DerSignature>(&key).unwrap();
        let der = cert.to_der().unwrap();
        (key, cert, der)
    }

    fn build_leaf(
        ku: Option<der::flagset::FlagSet<KeyUsages>>,
        ekus: Option<&[Oid]>,
        extra: Vec<Extension>,
    ) -> (SigningKey, Certificate, Vec<u8>) {
        let now = now();
        build_leaf_with_validity(
            ku,
            ekus,
            extra,
            now - Duration::from_secs(86_400),
            now + Duration::from_secs(86_400 * 365),
        )
    }

    fn candidate_from(der: &[u8], policy: UsagePolicy) -> Candidate {
        let key = SigningKey::from_slice(&[7; 32]).unwrap();
        Candidate::new(
            der,
            External(move |alg: Algorithm, digest: &[u8]| {
                assert_eq!(alg, Algorithm::P256);
                let sig: DerSignature = key.sign_prehash(digest)?;
                Ok(sig.to_bytes().to_vec())
            }),
            policy,
        )
        .unwrap()
    }

    fn denied_reason(cert: &Certificate, store: Option<&ExtendedKeyUsage>, policy: UsagePolicy) -> IneligibleReason {
        match evaluate_usage(cert, store, policy).unwrap() {
            UsageOutcome::Denied { reason, .. } => reason,
            UsageOutcome::Allowed { .. } => panic!("expected denial"),
        }
    }

    fn allowed_parts(
        cert: &Certificate,
        store: Option<&ExtendedKeyUsage>,
        policy: UsagePolicy,
    ) -> (Vec<&'static Oid>, bool, Vec<CertPurpose>) {
        match evaluate_usage(cert, store, policy).unwrap() {
            UsageOutcome::Allowed { oids, non_document_signing, purposes } => (oids, non_document_signing, purposes),
            UsageOutcome::Denied { reason, .. } => panic!("expected allowance, denied with {reason:?}"),
        }
    }

    #[test]
    fn aca_eidas_esign_client_auth_and_email_protection_is_accepted() {
        let (key, cert, der) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation | KeyUsages::KeyEncipherment),
            Some(&[CLIENT_AUTH, EMAIL_PROTECTION]),
            vec![qc_ext(true, &["0.4.0.1862.1.6.1"])],
        );
        let allowed: Vec<_> = check_usage(&cert, None).unwrap().copied().collect();
        assert_eq!(allowed, vec![EMAIL_PROTECTION, CLIENT_AUTH]);

        let identity = Identity::external(&der, &[], move |alg, digest| {
            assert_eq!(alg, Algorithm::P256);
            let sig: DerSignature = key.sign_prehash(digest)?;
            Ok(sig.to_bytes().to_vec())
        })
        .unwrap();
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&[b"hello", b"world"], None, None, &consumed).unwrap();
        assert!(!cms.is_empty());
    }

    #[test]
    fn eidas_eseal_and_client_auth_only_are_accepted() {
        let (_, eseal, _) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
            Some(&[CLIENT_AUTH, EMAIL_PROTECTION]),
            vec![qc_ext(true, &["0.4.0.1862.1.6.2"])],
        );
        let allowed: Vec<_> = check_usage(&eseal, None).unwrap().copied().collect();
        assert_eq!(allowed, vec![EMAIL_PROTECTION, CLIENT_AUTH]);

        let (_, client_only_qes, _) = build_leaf(
            Some(KeyUsages::DigitalSignature.into()),
            Some(&[CLIENT_AUTH]),
            vec![qc_ext(true, &["0.4.0.1862.1.6.1"])],
        );
        let allowed: Vec<_> = check_usage(&client_only_qes, None).unwrap().copied().collect();
        assert_eq!(allowed, vec![CLIENT_AUTH]);
    }

    #[test]
    fn email_protection_with_non_repudiation_is_accepted() {
        let (_, smime_pades, _) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
            Some(&[EMAIL_PROTECTION]),
            vec![],
        );
        let allowed: Vec<_> = check_usage(&smime_pades, None).unwrap().copied().collect();
        assert_eq!(allowed, vec![EMAIL_PROTECTION]);

        let (_, both_ekus, _) = build_leaf(
            Some(KeyUsages::NonRepudiation.into()),
            Some(&[CLIENT_AUTH, EMAIL_PROTECTION]),
            vec![],
        );
        let allowed: Vec<_> = check_usage(&both_ekus, None).unwrap().copied().collect();
        assert_eq!(allowed, vec![EMAIL_PROTECTION]);
    }

    #[test]
    fn non_signing_ekus_and_qwac_remain_rejected() {
        let cases = [
            (
                "serverAuth only",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[SERVER_AUTH][..]),
                vec![],
            ),
            (
                "serverAuth only even with eIDAS eSign",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[SERVER_AUTH][..]),
                vec![qc_ext(true, &["0.4.0.1862.1.6.1"])],
            ),
            (
                "clientAuth only without qcStatements",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[CLIENT_AUTH][..]),
                vec![],
            ),
            (
                "codeSigning only",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[CODE_SIGNING][..]),
                vec![],
            ),
            (
                "timeStamping only",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[TIME_STAMPING][..]),
                vec![],
            ),
            (
                "OCSPSigning only",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[OCSP_SIGNING][..]),
                vec![],
            ),
            (
                "QWAC with serverAuth",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[SERVER_AUTH][..]),
                vec![qc_ext(true, &["0.4.0.1862.1.6.3"])],
            ),
            (
                "QWAC with clientAuth and emailProtection",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[CLIENT_AUTH, EMAIL_PROTECTION][..]),
                vec![qc_ext(true, &["0.4.0.1862.1.6.3"])],
            ),
            (
                "mixed eSign and Web qcType",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[CLIENT_AUTH, EMAIL_PROTECTION][..]),
                vec![qc_ext(true, &["0.4.0.1862.1.6.1", "0.4.0.1862.1.6.3"])],
            ),
            (
                "emailProtection without nonRepudiation or qcStatements",
                Some(KeyUsages::DigitalSignature.into()),
                Some(&[EMAIL_PROTECTION][..]),
                vec![],
            ),
            (
                "keyEncipherment only even with eIDAS eSign",
                Some(KeyUsages::KeyEncipherment.into()),
                Some(&[CLIENT_AUTH, EMAIL_PROTECTION][..]),
                vec![qc_ext(true, &["0.4.0.1862.1.6.1"])],
            ),
            (
                "QcType eSign without QcCompliance on clientAuth only",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[CLIENT_AUTH][..]),
                vec![qc_ext(false, &["0.4.0.1862.1.6.1"])],
            ),
            (
                "unknown QcType on clientAuth only",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[CLIENT_AUTH][..]),
                vec![qc_ext(true, &["0.4.0.1862.1.6.99"])],
            ),
            (
                "QWAC with omitted EKU",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                None,
                vec![qc_ext(true, &["0.4.0.1862.1.6.3"])],
            ),
            (
                "QWAC with anyExtendedKeyUsage",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[ANY_EXTENDED_KEY_USAGE][..]),
                vec![qc_ext(true, &["0.4.0.1862.1.6.3"])],
            ),
            (
                "non-EU QcCClegislation on clientAuth only",
                Some(KeyUsages::DigitalSignature.into()),
                Some(&[CLIENT_AUTH][..]),
                vec![Extension {
                    extn_id: qc::ID_PE_QC_STATEMENTS,
                    critical: false,
                    extn_value: OctetString::new(der_seq(&[
                        der_seq(&[der_oid("0.4.0.1862.1.1")]),
                        der_seq(&[der_oid("0.4.0.1862.1.6"), der_seq(&[der_oid("0.4.0.1862.1.6.1")])]),
                        der_seq(&[der_oid("0.4.0.1862.1.7"), der_seq(&[der_tlv(0x13, b"US")])]),
                    ]))
                    .unwrap(),
                }],
            ),
            (
                "malformed qcStatements with emailProtection and nonRepudiation",
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[EMAIL_PROTECTION][..]),
                vec![Extension {
                    extn_id: qc::ID_PE_QC_STATEMENTS,
                    critical: false,
                    extn_value: OctetString::new(vec![0x30, 0x03, 0x05, 0x00, 0xff]).unwrap(),
                }],
            ),
        ];
        for (name, ku, ekus, extra) in cases {
            let (_, cert, _) = build_leaf(ku, ekus, extra);
            assert!(check_usage(&cert, None).is_err(), "{name} should have been rejected");
        }
    }

    #[test]
    fn store_usage_and_application_policies_still_restrict_eidas_certs() {
        let (_, aca, _) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
            Some(&[CLIENT_AUTH, EMAIL_PROTECTION]),
            vec![qc_ext(true, &["0.4.0.1862.1.6.1"])],
        );
        assert!(check_usage(&aca, Some(ExtendedKeyUsage(vec![SERVER_AUTH]))).is_err());
        let narrowed: Vec<_> = check_usage(&aca, Some(ExtendedKeyUsage(vec![EMAIL_PROTECTION])))
            .unwrap()
            .copied()
            .collect();
        assert_eq!(narrowed, vec![EMAIL_PROTECTION]);

        let (_, client_only_qes, _) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
            Some(&[CLIENT_AUTH]),
            vec![qc_ext(true, &["0.4.0.1862.1.6.1"])],
        );
        assert!(check_usage(&client_only_qes, Some(ExtendedKeyUsage(vec![EMAIL_PROTECTION]))).is_err());

        let (_, blocked_policy, _) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
            Some(&[CLIENT_AUTH, EMAIL_PROTECTION]),
            vec![qc_ext(true, &["0.4.0.1862.1.6.1"]), app_policies_ext(&[SERVER_AUTH])],
        );
        assert!(check_usage(&blocked_policy, None).is_err());

        let (_, narrowed_policy, _) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
            Some(&[CLIENT_AUTH, EMAIL_PROTECTION]),
            vec![qc_ext(true, &["0.4.0.1862.1.6.1"]), app_policies_ext(&[EMAIL_PROTECTION])],
        );
        let allowed: Vec<_> = check_usage(&narrowed_policy, None).unwrap().copied().collect();
        assert_eq!(allowed, vec![EMAIL_PROTECTION]);

        let (_, dup_qc, _) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
            Some(&[CLIENT_AUTH, EMAIL_PROTECTION]),
            vec![
                qc_ext(true, &["0.4.0.1862.1.6.1"]),
                qc_ext(true, &["0.4.0.1862.1.6.1"]),
            ],
        );
        assert!(check_usage(&dup_qc, None).is_err());
    }

    #[test]
    fn non_document_signing_certificates_require_opt_in_and_sign() {
        let (key, _, der) = build_leaf(
            Some(KeyUsages::DigitalSignature.into()),
            Some(&[CLIENT_AUTH, SMART_CARD_LOGON]),
            vec![],
        );
        match candidate_from(&der, UsagePolicy::Strict) {
            Candidate::Ineligible(ineligible) => {
                assert_eq!(ineligible.reason, IneligibleReason::EkuExcludesDocumentSigning);
                assert!(ineligible.opt_in_eligible);
                assert_eq!(ineligible.purposes, vec![CertPurpose::ClientAuth, CertPurpose::SmartCardLogon]);
                assert!(ineligible.token.is_none());
            }
            Candidate::Eligible(_) => panic!("strict policy must reject clientAuth and smart-card logon"),
        }
        match candidate_from(&der, UsagePolicy::AllowNonDocumentSigning) {
            Candidate::Eligible(identity) => {
                assert_eq!(identity.usage_policy(), UsagePolicy::AllowNonDocumentSigning);
                assert!(identity.is_non_document_signing());
                assert_eq!(identity.purposes(), &[CertPurpose::ClientAuth, CertPurpose::SmartCardLogon]);
            }
            Candidate::Ineligible(_) => panic!("opt-in policy must allow clientAuth and smart-card logon"),
        }

        let identity = Identity::external_with_policy(&der, &[], UsagePolicy::AllowNonDocumentSigning, move |alg, digest| {
            assert_eq!(alg, Algorithm::P256);
            let sig: DerSignature = key.sign_prehash(digest)?;
            Ok(sig.to_bytes().to_vec())
        })
        .unwrap();
        let consumed = |_: &[u8]| {};
        let cms = identity.detached(&[b"hello", b"world"], None, None, &consumed).unwrap();
        assert!(!cms.is_empty());
    }

    #[test]
    fn opt_in_eku_variants_are_blocked_by_strict_and_allowed_by_policy() {
        let cases: &[&[Oid]] = &[
            &[SMART_CARD_LOGON],
            &[CLIENT_AUTH],
            &[EMAIL_PROTECTION],
            &[SMART_CARD_LOGON, CLIENT_AUTH, EMAIL_PROTECTION],
        ];
        for &ekus in cases {
            let (_, cert, der) = build_leaf(Some(KeyUsages::DigitalSignature.into()), Some(ekus), vec![]);
            assert_eq!(denied_reason(&cert, None, UsagePolicy::Strict), IneligibleReason::EkuExcludesDocumentSigning);
            let (_, non_document, _) = allowed_parts(&cert, None, UsagePolicy::AllowNonDocumentSigning);
            assert!(non_document);
            match candidate_from(&der, UsagePolicy::Strict) {
                Candidate::Ineligible(ineligible) => {
                    assert_eq!(ineligible.reason, IneligibleReason::EkuExcludesDocumentSigning);
                    assert!(ineligible.opt_in_eligible);
                }
                Candidate::Eligible(_) => panic!("strict must reject opt-in EKU"),
            }
            match candidate_from(&der, UsagePolicy::AllowNonDocumentSigning) {
                Candidate::Eligible(identity) => assert!(identity.is_non_document_signing()),
                Candidate::Ineligible(_) => panic!("opt-in must allow opt-in EKU"),
            }
        }
    }

    #[test]
    fn hard_denials_do_not_become_opt_in_eligible() {
        let denied = |ku: Option<der::flagset::FlagSet<KeyUsages>>, ekus: Option<&[Oid]>, extra: Vec<Extension>| -> IneligibleReason {
            let (_, cert, _) = build_leaf(ku, ekus, extra);
            denied_reason(&cert, None, UsagePolicy::AllowNonDocumentSigning)
        };
        let ku = || -> Option<der::flagset::FlagSet<KeyUsages>> { Some(KeyUsages::DigitalSignature.into()) };
        assert_eq!(denied(ku(), Some(&[SERVER_AUTH]), vec![]), IneligibleReason::IncompatiblePurpose);
        assert_eq!(denied(ku(), Some(&[CLIENT_AUTH, SERVER_AUTH]), vec![]), IneligibleReason::IncompatiblePurpose);
        assert_eq!(denied(ku(), Some(&[CODE_SIGNING]), vec![]), IneligibleReason::IncompatiblePurpose);
        assert_eq!(denied(ku(), Some(&[CLIENT_AUTH, CODE_SIGNING]), vec![]), IneligibleReason::IncompatiblePurpose);
        assert_eq!(denied(ku(), Some(&[TIME_STAMPING]), vec![]), IneligibleReason::IncompatiblePurpose);
        assert_eq!(denied(ku(), Some(&[OCSP_SIGNING]), vec![]), IneligibleReason::IncompatiblePurpose);
        assert_eq!(
            denied(ku(), Some(&[CLIENT_AUTH]), vec![qc_ext(true, &["0.4.0.1862.1.6.3"])]),
            IneligibleReason::IncompatiblePurpose
        );
        assert_eq!(
            denied(
                Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
                Some(&[CLIENT_AUTH, EMAIL_PROTECTION]),
                vec![qc_ext(true, &["0.4.0.1862.1.6.1", "0.4.0.1862.1.6.3"])],
            ),
            IneligibleReason::IncompatiblePurpose
        );
        assert_eq!(
            denied(ku(), Some(&[Oid::new_unwrap("2.16.840.1.101.3.6.7")]), vec![]),
            IneligibleReason::IncompatiblePurpose
        );
        assert_eq!(denied(ku(), Some(&[] as &[Oid]), vec![]), IneligibleReason::IncompatiblePurpose);
        assert_eq!(
            denied(Some(KeyUsages::KeyEncipherment.into()), Some(&[CLIENT_AUTH, SMART_CARD_LOGON]), vec![]),
            IneligibleReason::KeyUsageExcludesSigning
        );
        assert_eq!(denied(None, Some(&[CLIENT_AUTH]), vec![]), IneligibleReason::KeyUsageExcludesSigning);

        let now = now();
        let (_, _, expired_der) = build_leaf_with_validity(
            ku(),
            Some(&[CLIENT_AUTH, SMART_CARD_LOGON]),
            vec![],
            now - Duration::from_secs(86_400 * 2),
            now - Duration::from_secs(86_400),
        );
        match candidate_from(&expired_der, UsagePolicy::AllowNonDocumentSigning) {
            Candidate::Ineligible(ineligible) => {
                assert_eq!(ineligible.reason, IneligibleReason::Expired);
                assert!(!ineligible.opt_in_eligible);
            }
            Candidate::Eligible(_) => panic!("expired certificate must be ineligible"),
        }
        let (_, _, future_der) = build_leaf_with_validity(
            ku(),
            Some(&[CLIENT_AUTH, SMART_CARD_LOGON]),
            vec![],
            now + Duration::from_secs(86_400),
            now + Duration::from_secs(86_400 * 2),
        );
        match candidate_from(&future_der, UsagePolicy::AllowNonDocumentSigning) {
            Candidate::Ineligible(ineligible) => {
                assert_eq!(ineligible.reason, IneligibleReason::NotYetValid);
                assert!(!ineligible.opt_in_eligible);
            }
            Candidate::Eligible(_) => panic!("not-yet-valid certificate must be ineligible"),
        }

        struct UnsupportedKey;
        impl Key for UnsupportedKey {
            fn supports(&self, _: Algorithm) -> bool {
                false
            }
            fn sign(&self, _: Algorithm, _: &[u8], _: Option<&str>) -> Result<Vec<u8>> {
                Err("unsupported".into())
            }
        }
        let (_, _, card_der) = build_leaf(
            Some(KeyUsages::DigitalSignature.into()),
            Some(&[CLIENT_AUTH, SMART_CARD_LOGON]),
            vec![],
        );
        match Candidate::new(&card_der, UnsupportedKey, UsagePolicy::AllowNonDocumentSigning).unwrap() {
            Candidate::Ineligible(ineligible) => {
                assert_eq!(ineligible.reason, IneligibleReason::UnsupportedKey);
                assert!(!ineligible.opt_in_eligible);
            }
            Candidate::Eligible(_) => panic!("unsupported provider must be ineligible"),
        }
    }

    #[test]
    fn store_and_application_policies_and_opt_in_precedence() {
        let (_, card, _) = build_leaf(Some(KeyUsages::DigitalSignature.into()), Some(&[CLIENT_AUTH, SMART_CARD_LOGON]), vec![]);
        assert_eq!(
            denied_reason(&card, Some(&ExtendedKeyUsage(vec![])), UsagePolicy::AllowNonDocumentSigning),
            IneligibleReason::EkuExcludedByPolicy
        );
        assert_eq!(
            denied_reason(&card, Some(&ExtendedKeyUsage(vec![SERVER_AUTH])), UsagePolicy::AllowNonDocumentSigning),
            IneligibleReason::EkuExcludedByPolicy
        );
        let (oids, non_document, _) = allowed_parts(&card, Some(&ExtendedKeyUsage(vec![CLIENT_AUTH])), UsagePolicy::AllowNonDocumentSigning);
        assert_eq!(oids, vec![&CLIENT_AUTH]);
        assert!(non_document);

        let (_, document_and_client, _) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
            Some(&[DOCUMENT_SIGNING[0], CLIENT_AUTH]),
            vec![],
        );
        assert_eq!(
            denied_reason(&document_and_client, Some(&ExtendedKeyUsage(vec![CLIENT_AUTH])), UsagePolicy::AllowNonDocumentSigning),
            IneligibleReason::EkuExcludedByPolicy
        );
        let (_, document_only, _) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
            Some(&[DOCUMENT_SIGNING[0]]),
            vec![],
        );
        assert_eq!(
            denied_reason(&document_only, Some(&ExtendedKeyUsage(vec![SERVER_AUTH])), UsagePolicy::AllowNonDocumentSigning),
            IneligibleReason::EkuExcludedByPolicy
        );

        let (_, app_blocked, _) = build_leaf(
            Some(KeyUsages::DigitalSignature.into()),
            Some(&[CLIENT_AUTH]),
            vec![app_policies_ext(&[SERVER_AUTH])],
        );
        assert_eq!(
            denied_reason(&app_blocked, None, UsagePolicy::AllowNonDocumentSigning),
            IneligibleReason::IncompatiblePurpose
        );

        let (_, app_opt_in, _) = build_leaf(
            Some(KeyUsages::DigitalSignature.into()),
            None,
            vec![app_policies_ext(&[CLIENT_AUTH, SMART_CARD_LOGON])],
        );
        let (oids, non_document, purposes) = allowed_parts(&app_opt_in, None, UsagePolicy::AllowNonDocumentSigning);
        assert_eq!(oids, vec![&CLIENT_AUTH, &SMART_CARD_LOGON]);
        assert!(non_document);
        assert_eq!(purposes, vec![CertPurpose::ClientAuth, CertPurpose::SmartCardLogon]);
        assert_eq!(denied_reason(&app_opt_in, None, UsagePolicy::Strict), IneligibleReason::EkuExcludesDocumentSigning);
    }

    #[test]
    fn candidates_sort_standard_then_opted_in_then_ineligible_tiers() {
        let (_, _, standard) = build_leaf(
            Some(KeyUsages::DigitalSignature | KeyUsages::NonRepudiation),
            Some(&[DOCUMENT_SIGNING[0]]),
            vec![],
        );
        let (_, _, opt_in_cert) = build_leaf(
            Some(KeyUsages::DigitalSignature.into()),
            Some(&[CLIENT_AUTH, SMART_CARD_LOGON]),
            vec![],
        );
        let (_, _, blocked) = build_leaf(Some(KeyUsages::DigitalSignature.into()), Some(&[SERVER_AUTH]), vec![]);
        let opted = candidate_from(&opt_in_cert, UsagePolicy::AllowNonDocumentSigning);
        let strict_ineligible = candidate_from(&opt_in_cert, UsagePolicy::Strict);
        let standard = candidate_from(&standard, UsagePolicy::Strict);
        let blocked = candidate_from(&blocked, UsagePolicy::AllowNonDocumentSigning);
        let expected = [
            standard.fingerprint().to_owned(),
            opted.fingerprint().to_owned(),
            strict_ineligible.fingerprint().to_owned(),
            blocked.fingerprint().to_owned(),
        ];
        let mut candidates = vec![blocked, strict_ineligible, opted, standard];
        sort_candidates(&mut candidates);
        assert_eq!(candidates.iter().map(Candidate::sort_rank).collect::<Vec<_>>(), vec![0, 1, 2, 3]);
        for (candidate, fingerprint) in candidates.iter().zip(expected) {
            assert_eq!(candidate.fingerprint(), fingerprint);
        }
        assert!(candidates[0].is_eligible());
        assert!(candidates[1].is_eligible());
        assert!(!candidates[2].is_eligible());
        assert!(!candidates[3].is_eligible());
    }
}
