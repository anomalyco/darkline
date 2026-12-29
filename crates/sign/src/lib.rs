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

mod file;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod system;
#[cfg(windows)]
#[allow(unsafe_code)] // CNG handles stay inside the platform provider.
#[path = "windows.rs"]
mod system;
#[cfg(any(target_os = "linux", target_os = "macos", windows))]
#[allow(unsafe_code)] // Only the PKCS#11 provider calls a user-selected driver.
mod token;
#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
mod token {
    use super::*;
    pub fn tokens(_: &std::path::Path) -> Result<Vec<Token>> {
        Err("PKCS#11 requires a desktop device".into())
    }
    pub fn open(_: &std::path::Path, _: Option<(&str, &str)>) -> Result<Vec<Identity>> {
        Err("PKCS#11 requires a desktop device".into())
    }
}

use der::{Decode, Encode, asn1::ObjectIdentifier as Oid};
use rsa::{pkcs8::DecodePublicKey, traits::PublicKeyParts};
use sha2::{Digest, Sha256, Sha384};
use signature::hazmat::PrehashVerifier;
use std::{path::PathBuf, time::SystemTime};
use x509_cert::{
    Certificate,
    ext::pkix::{CertificatePolicies, ExtendedKeyUsage, KeyUsage},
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
    /// The PIN is requested only for the selected token, never sprayed across slots.
    pub fn identities(&self, password: &str) -> Result<Vec<Identity>> {
        let ids = match self {
            Self::Pkcs12(path) => file::open(path, password)?,
            Self::Pem { certificates, key } => file::pem(certificates, key.as_deref(), password)?,
            Self::Pkcs11(path) => token::open(path, None)?,
            Self::Pkcs11Login { module, token } => token::open(module, Some((token, password)))?,
            #[cfg(any(windows, target_os = "macos"))]
            Self::System => system::open()?,
        };
        if ids.is_empty() {
            return Err(NoIdentities.into());
        }
        Ok(ids)
    }
}

pub struct Identity {
    pub subject: String,
    pub issuer: String,
    pub fingerprint: String,
    pub expires: String,
    pub token: Option<String>,
    pub needs_pin: bool,
    cert: Certificate,
    chain: Vec<Certificate>,
    algorithm: Algorithm,
    key: Box<dyn Key>,
}

trait Key: Send {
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

fn check_eligibility(cert: &Certificate, key: &dyn Key) -> Result<()> {
    let tbs = cert.tbs_certificate();
    let now = now().duration_since(SystemTime::UNIX_EPOCH)?;
    if now < tbs.validity().not_before.to_unix_duration() || now > tbs.validity().not_after.to_unix_duration() {
        return Err("the certificate is outside its validity period".into());
    }
    check_usage(cert, key.store_usage()?).map(drop)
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

fn check_usage(cert: &Certificate, store: Option<ExtendedKeyUsage>) -> Result<impl Iterator<Item = &'static Oid>> {
    let tbs = cert.tbs_certificate();
    let key_usage = tbs.get_extension::<KeyUsage>()?.map(|(_, usage)| usage);
    if let Some(usage) = key_usage
        && !usage.digital_signature()
        && !usage.non_repudiation()
    {
        return Err("certificate key usage excludes signing".into());
    }

    // A digitalSignature bit alone also occurs on TLS and device identities. If a
    // purpose is restricted, the same signing purpose must be allowed by each list.
    let extension = tbs.get_extension::<ExtendedKeyUsage>()?.map(|(_, usage)| usage);
    // AD CS can restrict a certificate even without EKU. MS-WCCE §2.2.2.7.7.3
    // encodes Application Policies as CertificatePolicies under a different OID.
    const APPLICATION_POLICIES: Oid = Oid::new_unwrap("1.3.6.1.4.1.311.21.10");
    const ANY_APPLICATION: Oid = Oid::new_unwrap("1.3.6.1.4.1.311.10.12.1");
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

    let mut allowed = DOCUMENT_SIGNING
        .iter()
        .chain(allow_email_protection.then_some(&EMAIL_PROTECTION))
        .chain(allow_client_auth.then_some(&CLIENT_AUTH))
        .filter(move |&oid| {
            (!is_qc_web || (*oid != ANY_EXTENDED_KEY_USAGE && extension.is_some()))
                && extension.as_ref().is_none_or(|u| u.0.contains(oid))
                && store.as_ref().is_none_or(|u| u.0.contains(oid))
                && applications
                    .as_ref()
                    .is_none_or(|a| a.0.iter().any(|p| p.policy_identifier == *oid || p.policy_identifier == ANY_APPLICATION))
        })
        .peekable();
    if allowed.peek().is_none() {
        return Err("extended key usage excludes document signing".into());
    }
    Ok(allowed)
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
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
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
        let mut identity = Self::new(leaf, External(sign))?;
        for issuer in issuers {
            if !identity.add_issuer(issuer) {
                return Err("invalid or out-of-order signing certificate chain".into());
            }
        }
        Ok(identity)
    }

    fn new(der: &[u8], key: impl Key + 'static) -> Result<Self> {
        let cert = Certificate::from_der(der)?;
        check_eligibility(&cert, &key)?;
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
        Ok(Self {
            subject: tbs.subject().to_string(),
            issuer: tbs.issuer().to_string(),
            fingerprint: hex::encode(Sha256::digest(der)),
            expires: tbs.validity().not_after.to_date_time().to_string(),
            token: None,
            needs_pin: false,
            cert,
            chain: vec![],
            algorithm,
            key: Box::new(key),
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
        check_eligibility(&self.cert, key)?;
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
mod validation;
#[cfg(feature = "timestamp")]
pub use timestamp::TimestampServer;
#[cfg(feature = "timestamp")]
pub use timestamp::{document_timestamp, verify_document_timestamp};
#[cfg(feature = "timestamp")]
pub use validation::{check_evidence, validation_certs, vri_key};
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

    const SERVER_AUTH: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.1");
    const CODE_SIGNING: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.3");
    const TIME_STAMPING: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.8");
    const OCSP_SIGNING: Oid = Oid::new_unwrap("1.3.6.1.5.5.7.3.9");
    const APPLICATION_POLICIES: Oid = Oid::new_unwrap("1.3.6.1.4.1.311.21.10");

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

    fn build_leaf(
        ku: Option<der::flagset::FlagSet<KeyUsages>>,
        ekus: Option<&[Oid]>,
        extra: Vec<Extension>,
    ) -> (SigningKey, Certificate, Vec<u8>) {
        let key = SigningKey::from_slice(&[7; 32]).unwrap();
        let name: Name = "CN=Usage Test Signer".parse().unwrap();
        let now = now();
        let validity = Validity::new(
            (now - Duration::from_secs(86_400)).try_into().unwrap(),
            (now + Duration::from_secs(86_400 * 365)).try_into().unwrap(),
        );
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
}
