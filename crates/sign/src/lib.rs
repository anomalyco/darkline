//! A signing identity binds one certificate to a private-key operation. Only the PKCS#12
//! backend handles key bytes. A system or token backend gets just a digest of CMS attributes.

mod detached;
mod file;
#[cfg(target_os = "macos")]
#[path = "macos.rs"]
mod system;
#[cfg(windows)]
#[path = "windows.rs"]
mod system;
mod token;

use der::{Decode, Encode, asn1::ObjectIdentifier as Oid};
use rsa::{pkcs8::DecodePublicKey, traits::PublicKeyParts};
use sha2::{Digest, Sha256, Sha384};
use signature::hazmat::PrehashVerifier;
use std::{path::PathBuf, time::SystemTime};
use x509_cert::{
    Certificate,
    ext::pkix::{ExtendedKeyUsage, KeyUsage},
};

pub type Result<T> = std::result::Result<T, Box<dyn std::error::Error + Send + Sync>>;

#[derive(Clone)]
pub enum Source {
    Pkcs12(PathBuf),
    /// An explicitly chosen, trusted native library. Never take its path from a PDF.
    Pkcs11(PathBuf),
    #[cfg(any(windows, target_os = "macos"))]
    System,
}

impl Source {
    /// The PIN is requested only for the selected token, never sprayed across slots.
    pub fn identities(&self, password: &str) -> Result<Vec<Identity>> {
        let ids = match self {
            Self::Pkcs12(path) => file::open(path, password)?,
            Self::Pkcs11(path) => token::open(path)?,
            #[cfg(any(windows, target_os = "macos"))]
            Self::System => system::open()?,
        };
        if ids.is_empty() {
            return Err("no currently valid document signing certificate found (RSA 2048+ or ECDSA P-256/P-384)".into());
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
    // A system store can restrict uses further without changing the signed certificate.
    fn store_usage(&self) -> Result<Option<ExtendedKeyUsage>> {
        Ok(None)
    }

    fn sign(&self, algorithm: Algorithm, digest: &[u8], pin: Option<&str>) -> Result<Vec<u8>>;
}

fn check_eligibility(cert: &Certificate, key: &dyn Key) -> Result<()> {
    let tbs = cert.tbs_certificate();
    let now = SystemTime::now().duration_since(SystemTime::UNIX_EPOCH)?;
    if now < tbs.validity().not_before.to_unix_duration() || now > tbs.validity().not_after.to_unix_duration() {
        return Err("the certificate is outside its validity period".into());
    }
    if let Some((_, usage)) = tbs.get_extension::<KeyUsage>()?
        && !usage.digital_signature()
        && !usage.non_repudiation()
    {
        return Err("certificate key usage excludes signing".into());
    }

    // A digitalSignature bit alone also occurs on TLS and device identities. If a
    // purpose is restricted, the same signing purpose must be allowed by both lists.
    const DOCUMENT_SIGNING: [Oid; 4] = [
        Oid::new_unwrap("1.3.6.1.5.5.7.3.36"),      // RFC 9336
        Oid::new_unwrap("1.3.6.1.4.1.311.10.3.12"), // Microsoft document signing
        Oid::new_unwrap("1.2.840.113583.1.1.5"),    // PDF signing
        Oid::new_unwrap("2.5.29.37.0"),             // anyExtendedKeyUsage
    ];
    let extension = tbs.get_extension::<ExtendedKeyUsage>()?.map(|(_, usage)| usage);
    let store = key.store_usage()?;
    if !DOCUMENT_SIGNING
        .iter()
        .any(|oid| extension.as_ref().is_none_or(|u| u.0.contains(oid)) && store.as_ref().is_none_or(|u| u.0.contains(oid)))
    {
        return Err("extended key usage excludes document signing".into());
    }
    Ok(())
}

#[derive(Clone, Copy)]
enum Algorithm {
    Rsa,
    P256,
    P384,
}

impl Algorithm {
    fn hash(self, parts: &[&[u8]]) -> Vec<u8> {
        fn digest<D: Digest>(parts: &[&[u8]]) -> Vec<u8> {
            let mut hash = D::new();
            for part in parts {
                hash.update(part);
            }
            hash.finalize().to_vec()
        }
        match self {
            Self::Rsa | Self::P256 => digest::<Sha256>(parts),
            Self::P384 => digest::<Sha384>(parts),
        }
    }

    // CNG and PKCS#11 return fixed-width r || s. CMS takes the ASN.1 ECDSA signature.
    fn encode_signature(self, bytes: Vec<u8>) -> Result<Vec<u8>> {
        Ok(match self {
            Self::Rsa => bytes,
            Self::P256 => p256::ecdsa::Signature::from_slice(&bytes)?.to_der().as_bytes().to_vec(),
            Self::P384 => p384::ecdsa::Signature::from_slice(&bytes)?.to_der().as_bytes().to_vec(),
        })
    }
}

impl Identity {
    fn new(der: &[u8], key: impl Key + 'static) -> Result<Self> {
        let cert = Certificate::from_der(der)?;
        check_eligibility(&cert, &key)?;
        let tbs = cert.tbs_certificate();
        let spki = tbs.subject_public_key_info().to_der()?;
        let algorithm = if let Ok(key) = rsa::PublicKey::from_public_key_der(&spki) {
            if key.n().bit_width() < 2048 {
                return Err("RSA signing needs at least 2048 bits".into());
            }
            Algorithm::Rsa
        } else if p256::ecdsa::VerifyingKey::from_public_key_der(&spki).is_ok() {
            Algorithm::P256
        } else if p384::ecdsa::VerifyingKey::from_public_key_der(&spki).is_ok() {
            Algorithm::P384
        } else {
            return Err("unsupported certificate key".into());
        };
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

    // The rest of the chain is a convenience for the verifier. Never treat a certificate
    // found next to the signer as a trust anchor, or include unrelated identities.
    fn add_issuer(&mut self, bytes: &[u8]) -> bool {
        let child = self.chain.last().unwrap_or(&self.cert).tbs_certificate();
        if child.issuer() == child.subject() || self.chain.len() >= 12 {
            return false;
        }
        let Ok(cert) = Certificate::from_der(bytes) else { return false };
        if child.issuer() != cert.tbs_certificate().subject() || self.chain.contains(&cert) || cert == self.cert {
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
        check_eligibility(&self.cert, self.key.as_ref())?;
        let spki = self.cert.tbs_certificate().subject_public_key_info().to_der()?;
        let digest = self.algorithm.hash(&[attrs]);
        let sig = self.key.sign(self.algorithm, &digest, pin)?;
        match self.algorithm {
            Algorithm::Rsa => rsa::pkcs1v15::VerifyingKey::<Sha256>::new(rsa::PublicKey::from_public_key_der(&spki)?)
                .verify_prehash(&digest, &rsa::pkcs1v15::Signature::try_from(sig.as_slice())?),
            Algorithm::P256 => {
                p256::ecdsa::VerifyingKey::from_public_key_der(&spki)?.verify_prehash(&digest, &p256::ecdsa::Signature::from_der(&sig)?)
            }
            Algorithm::P384 => {
                p384::ecdsa::VerifyingKey::from_public_key_der(&spki)?.verify_prehash(&digest, &p384::ecdsa::Signature::from_der(&sig)?)
            }
        }
        .map_err(|_| "signature does not match the selected certificate")?;
        Ok(sig)
    }
}

#[cfg(feature = "timestamp")]
mod timestamp;
#[cfg(feature = "timestamp")]
pub use timestamp::TimestampServer;

/// Fetch and authenticate a signature timestamp. The authority receives only an imprint.
pub trait Timestamp {
    fn token(&self, imprint: &[u8]) -> Result<cms::content_info::ContentInfo>;
}
