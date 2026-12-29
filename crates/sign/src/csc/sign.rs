#[cfg(not(target_arch = "wasm32"))]
use super::types::{AuthorizeOutcome, ServiceInfo, TokenResponse, parse_error_response};
use super::types::{CredentialInfo, CscError, CscErrorKind};
#[cfg(not(target_arch = "wasm32"))]
use super::url::{
    OAuth2Endpoints, endpoint, is_forbidden_ip, is_localhost_name, normalize_csc_base,
    resolve_oauth2_endpoints, validate_https_url,
};
use base64::{
    Engine as _,
    engine::general_purpose::{STANDARD, STANDARD_NO_PAD},
};
use der::{Decode, Encode};
use rustls_pki_types::{CertificateDer, pem::PemObject};
#[cfg(not(target_arch = "wasm32"))]
use serde::Deserialize;
#[cfg(not(target_arch = "wasm32"))]
use serde_json::{Value, json};
use std::fmt;
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::Duration;
#[cfg(not(target_arch = "wasm32"))]
use std::time::Instant;
#[cfg(not(target_arch = "wasm32"))]
use url::{Host, Url};
use x509_cert::Certificate;
#[cfg(not(target_arch = "wasm32"))]
use zeroize::Zeroize;
use zeroize::Zeroizing;

const SHA256_OID: &str = "2.16.840.1.101.3.4.2.1";
const SHA384_OID: &str = "2.16.840.1.101.3.4.2.2";
const SHA512_OID: &str = "2.16.840.1.101.3.4.2.3";
const RSA_ENCRYPTION: &str = "1.2.840.113549.1.1.1";
const SHA256_RSA: &str = "1.2.840.113549.1.1.11";
const RSA_PSS: &str = "1.2.840.113549.1.1.10";
const SHA384_RSA: &str = "1.2.840.113549.1.1.12";
const SHA512_RSA: &str = "1.2.840.113549.1.1.13";
const ECDSA_SHA256: &str = "1.2.840.10045.4.3.2";
const ECDSA_SHA384: &str = "1.2.840.10045.4.3.3";
const ECDSA_SHA512: &str = "1.2.840.10045.4.3.4";
const EC_PUBLIC_KEY: &str = "1.2.840.10045.2.1";

// Base64 of the 54-byte DER RSASSA-PSS-params for SHA-256, MGF1-SHA-256 and a 32-byte salt.
const PSS_SHA256_PARAMS_B64: &str =
    "MDSgDzANBglghkgBZQMEAgEFAKEcMBoGCSqGSIb3DQEBCDANBglghkgBZQMEAgEFAKIDAgEg";

const MAX_CA_BUNDLE_BYTES: usize = 256 * 1024;
const MAX_CA_CERTS: usize = 16;
const MAX_CERT_CHAIN_LEN: usize = 16;
const MAX_CERT_BYTES: usize = 64 * 1024;
#[cfg(not(target_arch = "wasm32"))]
const MAX_CERTS_IN_LIST: usize = 256;
#[cfg(not(target_arch = "wasm32"))]
const MAX_SIGNATURE_BYTES: usize = 4 * 1024;
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_SMALL_BODY: usize = 256 * 1024;
#[cfg(not(target_arch = "wasm32"))]
pub const MAX_LIST_BODY: usize = 2 * 1024 * 1024;

#[derive(Clone, Debug)]
pub struct CscConfig {
    pub base_url: String,
    pub ca_certs_der: Vec<Vec<u8>>,
    pub allow_loopback_http: bool,
    pub request_timeout: Duration,
    pub sign_timeout: Duration,
    pub poll_interval: Duration,
    pub approval_timeout: Duration,
    pub lang: Option<String>,
}

impl Default for CscConfig {
    fn default() -> Self {
        Self {
            base_url: String::new(),
            ca_certs_der: Vec::new(),
            allow_loopback_http: false,
            request_timeout: Duration::from_secs(30),
            sign_timeout: Duration::from_secs(120),
            poll_interval: Duration::from_secs(1),
            approval_timeout: Duration::from_secs(180),
            lang: None,
        }
    }
}

impl CscConfig {
    pub fn new(base_url: impl Into<String>) -> Self {
        Self {
            base_url: base_url.into(),
            ..Self::default()
        }
    }

    /// Append one PEM bundle or one DER certificate to the pinned trust store.
    ///
    /// A single call accepts at most 256 KiB. At most 16 certificates may be
    /// trusted in total. When pinned roots are present, only those roots are
    /// accepted by the client; system roots are not mixed in.
    pub fn with_ca_pem_or_der(mut self, bytes: &[u8]) -> Result<Self, CscError> {
        if bytes.is_empty() {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "CA certificate bundle is empty",
            ));
        }
        if bytes.len() > MAX_CA_BUNDLE_BYTES {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "CA certificate bundle exceeds 256 KiB",
            ));
        }
        let parsed = if bytes.windows(10).any(|window| window == &b"-----BEGIN"[..]) {
            let mut certs = Vec::new();
            for item in CertificateDer::pem_slice_iter(bytes) {
                if certs.len() >= MAX_CA_CERTS {
                    return Err(CscError::new(
                        CscErrorKind::Protocol,
                        "CA bundle contains more than 16 certificates",
                    ));
                }
                let der = item.map_err(|_| {
                    CscError::new(CscErrorKind::Protocol, "CA certificate PEM is invalid")
                })?;
                let der_bytes: &[u8] = &der;
                Certificate::from_der(der_bytes).map_err(|_| {
                    CscError::new(CscErrorKind::Protocol, "CA certificate is invalid")
                })?;
                certs.push(der_bytes.to_vec());
            }
            if certs.is_empty() {
                return Err(CscError::new(
                    CscErrorKind::Protocol,
                    "CA certificate bundle contains no certificates",
                ));
            }
            certs
        } else {
            Certificate::from_der(bytes).map_err(|_| {
                CscError::new(CscErrorKind::Protocol, "CA certificate is not valid DER")
            })?;
            vec![bytes.to_vec()]
        };
        if self.ca_certs_der.len() + parsed.len() > MAX_CA_CERTS {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "CA trust store would exceed 16 certificates",
            ));
        }
        self.ca_certs_der.extend(parsed);
        Ok(self)
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NegotiatedAlgo {
    pub algorithm: crate::Algorithm,
    pub hash_oid: &'static str,
    pub digest_len: usize,
    pub sign_algo: &'static str,
    pub send_hash_oid: bool,
    pub sign_algo_params: Option<&'static str>,
}

pub fn negotiate_algo(
    algorithm: crate::Algorithm,
    key_algos: &[String],
    service_algos: &[String],
) -> Result<NegotiatedAlgo, CscError> {
    let (hash_oid, digest_len, candidates): (&'static str, usize, &'static [(&'static str, bool)]) =
        match algorithm {
            crate::Algorithm::Rsa => (
                SHA256_OID,
                32,
                &[(SHA256_RSA, false), (RSA_ENCRYPTION, true)],
            ),
            crate::Algorithm::RsaPss => (SHA256_OID, 32, &[(RSA_PSS, false)]),
            crate::Algorithm::P256 => (
                SHA256_OID,
                32,
                &[(ECDSA_SHA256, false), (EC_PUBLIC_KEY, true)],
            ),
            crate::Algorithm::P384 => (
                SHA384_OID,
                48,
                &[(ECDSA_SHA384, false), (EC_PUBLIC_KEY, true)],
            ),
            crate::Algorithm::P521 => (
                SHA512_OID,
                64,
                &[(ECDSA_SHA512, false), (EC_PUBLIC_KEY, true)],
            ),
            crate::Algorithm::Ed25519 => {
                return Err(CscError::new(
                    CscErrorKind::UnsupportedAlgorithm,
                    "Ed25519 is not supported for CSC signing",
                ));
            }
        };
    let key: Vec<&str> = key_algos
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect();
    let service: Vec<&str> = service_algos
        .iter()
        .map(|value| value.trim())
        .filter(|value| !value.is_empty())
        .collect();
    let advertised: &[&str] = if !key.is_empty() {
        &key
    } else if !service.is_empty() {
        &service
    } else {
        &[]
    };
    let selected = if advertised.is_empty() {
        candidates.first().copied()
    } else {
        candidates.iter().copied().find(|(sign_algo, _)| {
            advertised
                .iter()
                .any(|value| value.eq_ignore_ascii_case(sign_algo))
        })
    };
    let (sign_algo, send_hash_oid) = selected.ok_or_else(|| {
        CscError::new(
            CscErrorKind::UnsupportedAlgorithm,
            "signing algorithm is not advertised by the credential or service",
        )
    })?;
    let sign_algo_params = if matches!(algorithm, crate::Algorithm::RsaPss) {
        Some(PSS_SHA256_PARAMS_B64)
    } else {
        None
    };
    Ok(NegotiatedAlgo {
        algorithm,
        hash_oid,
        digest_len,
        sign_algo,
        send_hash_oid,
        sign_algo_params,
    })
}

pub fn order_cert_chain(
    b64_certs: &[String],
    hint_serial: Option<&str>,
) -> Result<(Vec<u8>, Vec<Vec<u8>>), CscError> {
    if b64_certs.is_empty() {
        return Err(CscError::new(
            CscErrorKind::MalformedResponse,
            "credential has no certificate",
        ));
    }
    if b64_certs.len() > MAX_CERT_CHAIN_LEN {
        return Err(CscError::new(
            CscErrorKind::ResponseTooLarge,
            "credential has more than 16 certificates",
        ));
    }
    let mut entries = Vec::with_capacity(b64_certs.len());
    for value in b64_certs {
        entries.push(decode_cert_b64(value)?);
    }
    let mut leaf_index = None;
    if let Some(hint) = hint_serial
        && let Some(index) = entries
            .iter()
            .position(|entry| serial_matches(&entry.1, hint))
    {
        leaf_index = Some(index);
    }
    if leaf_index.is_none() {
        let mut candidates = Vec::new();
        for (index, entry) in entries.iter().enumerate() {
            let issues_other = entries.iter().enumerate().any(|(other, other_entry)| {
                other != index && crate::issued_by(&other_entry.1, &entry.1).unwrap_or(false)
            });
            if !issues_other {
                candidates.push(index);
            }
        }
        let selected = if candidates.len() == 1 {
            candidates.first().copied()
        } else if !candidates.is_empty() {
            let issued = candidates.iter().copied().find(|&index| {
                entries.iter().enumerate().any(|(other, other_entry)| {
                    other != index
                        && crate::issued_by(&entries[index].1, &other_entry.1).unwrap_or(false)
                })
            });
            issued
                .or_else(|| {
                    candidates.iter().copied().find(|&index| {
                        let tbs = entries[index].1.tbs_certificate();
                        tbs.subject() != tbs.issuer()
                    })
                })
                .or_else(|| candidates.first().copied())
        } else {
            Some(0)
        };
        leaf_index = selected;
    }
    let leaf_index = leaf_index.unwrap_or(0);
    let leaf = entries[leaf_index].0.clone();
    let mut used = vec![false; entries.len()];
    used[leaf_index] = true;
    let mut issuers = Vec::new();
    let mut current = leaf_index;
    loop {
        let next = entries.iter().enumerate().find_map(|(index, entry)| {
            (!used[index] && crate::issued_by(&entries[current].1, &entry.1).unwrap_or(false))
                .then_some(index)
        });
        match next {
            Some(index) => {
                used[index] = true;
                issuers.push(entries[index].0.clone());
                current = index;
                if issuers.len() >= entries.len().saturating_sub(1) {
                    break;
                }
            }
            None => break,
        }
    }
    Ok((leaf, issuers))
}

fn decode_cert_b64(value: &str) -> Result<(Vec<u8>, Certificate), CscError> {
    let cleaned: String = value
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() {
        return Err(CscError::new(
            CscErrorKind::MalformedResponse,
            "credential contains an empty certificate",
        ));
    }
    if cleaned.len() > 100_000 {
        return Err(CscError::new(
            CscErrorKind::ResponseTooLarge,
            "credential certificate exceeds size limit",
        ));
    }
    let decoded = STANDARD
        .decode(cleaned.as_bytes())
        .or_else(|_| STANDARD_NO_PAD.decode(cleaned.as_bytes()))
        .map_err(|_| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "credential certificate is not valid base64",
            )
        })?;
    if decoded.len() > MAX_CERT_BYTES {
        return Err(CscError::new(
            CscErrorKind::ResponseTooLarge,
            "credential certificate exceeds 64 KiB",
        ));
    }
    let cert = Certificate::from_der(&decoded).map_err(|_| {
        CscError::new(
            CscErrorKind::MalformedResponse,
            "credential certificate is not valid DER",
        )
    })?;
    Ok((decoded, cert))
}

fn serial_matches(cert: &Certificate, hint: &str) -> bool {
    let compact: String = hint
        .chars()
        .filter(|character| {
            !character.is_ascii_whitespace() && *character != ':' && *character != '-'
        })
        .collect();
    let compact = compact
        .strip_prefix("0x")
        .or_else(|| compact.strip_prefix("0X"))
        .unwrap_or(compact.as_str());
    if compact.is_empty()
        || !compact
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return false;
    }
    let hint_norm = compact.trim_start_matches('0').to_ascii_uppercase();
    let hint_norm = if hint_norm.is_empty() {
        "0".to_string()
    } else {
        hint_norm
    };
    let cert_hex = hex::encode_upper(cert.tbs_certificate().serial_number().as_bytes());
    let cert_hex_trimmed = cert_hex.trim_start_matches('0');
    let cert_norm = if cert_hex_trimmed.is_empty() {
        "0".to_string()
    } else {
        cert_hex_trimmed.to_string()
    };
    hint_norm == cert_norm
}

macro_rules! ecdsa_candidates {
    ($signature:ty, $raw:expr, $fixed_len:expr) => {{
        let raw = $raw;
        let mut candidates = Vec::new();
        if let Ok(signature) = <$signature>::from_der(raw) {
            let der = signature.to_der().as_bytes().to_vec();
            if der.as_slice() == raw {
                candidates.push(der);
            }
        }
        if raw.len() == $fixed_len {
            if let Ok(signature) = <$signature>::from_slice(raw) {
                let der = signature.to_der().as_bytes().to_vec();
                if !candidates.contains(&der) {
                    candidates.push(der);
                }
            }
        }
        if candidates.is_empty() {
            return Err(CscError::new(
                CscErrorKind::SignatureInvalid,
                "ECDSA signature is not valid DER or fixed-width form",
            ));
        }
        Ok(candidates)
    }};
}

pub fn normalize_ecdsa_signature(
    algorithm: crate::Algorithm,
    raw: &[u8],
) -> Result<Vec<Vec<u8>>, CscError> {
    if raw.is_empty() {
        return Err(CscError::new(
            CscErrorKind::SignatureInvalid,
            "signature is empty",
        ));
    }
    match algorithm {
        crate::Algorithm::Rsa | crate::Algorithm::RsaPss => Ok(vec![raw.to_vec()]),
        crate::Algorithm::Ed25519 => Err(CscError::new(
            CscErrorKind::UnsupportedAlgorithm,
            "Ed25519 is not supported for CSC signing",
        )),
        crate::Algorithm::P256 => ecdsa_candidates!(p256::ecdsa::Signature, raw, 64),
        crate::Algorithm::P384 => ecdsa_candidates!(p384::ecdsa::Signature, raw, 96),
        crate::Algorithm::P521 => ecdsa_candidates!(p521::ecdsa::Signature, raw, 132),
    }
}

#[derive(Clone)]
pub struct AuthData {
    pub id: String,
    pub value: Zeroizing<String>,
}

impl AuthData {
    pub fn new(id: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            value: Zeroizing::new(value.into()),
        }
    }
}

impl fmt::Debug for AuthData {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AuthData")
            .field("id", &self.id)
            .field("value", &"<redacted>")
            .finish()
    }
}

#[derive(Clone, Debug)]
pub struct AuthorizeRequest<'a> {
    pub credential_id: &'a str,
    pub num_signatures: u32,
    pub hashes: &'a [&'a [u8]],
    pub hash_algorithm_oid: &'a str,
    pub auth_data: Vec<AuthData>,
    pub description: Option<&'a str>,
}

impl<'a> AuthorizeRequest<'a> {
    pub fn new(
        credential_id: &'a str,
        hashes: &'a [&'a [u8]],
        hash_algorithm_oid: &'a str,
    ) -> Self {
        Self {
            credential_id,
            num_signatures: u32::try_from(hashes.len()).unwrap_or(u32::MAX),
            hashes,
            hash_algorithm_oid,
            auth_data: Vec::new(),
            description: None,
        }
    }
}

pub type OAuth2Authorizer = Arc<dyn Fn(&[u8], &str) -> Result<Zeroizing<String>, CscError> + Send + Sync>;

#[derive(Clone)]
pub enum CscSignAuth {
    Explicit {
        pin: Option<Zeroizing<String>>,
        otp: Option<Zeroizing<String>>,
        description: Option<String>,
        cancel: Arc<AtomicBool>,
    },
    Sad(Zeroizing<String>),
    OAuth2(OAuth2Authorizer),
}

impl fmt::Debug for CscSignAuth {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Explicit {
                pin,
                otp,
                description,
                cancel,
            } => f
                .debug_struct("Explicit")
                .field("pin", &pin.as_ref().map(|_| "<redacted>"))
                .field("otp", &otp.as_ref().map(|_| "<redacted>"))
                .field("description", description)
                .field("cancel", &cancel.load(Ordering::Relaxed))
                .finish(),
            Self::Sad(_) => f.debug_tuple("Sad").field(&"<redacted>").finish(),
            Self::OAuth2(_) => f.write_str("OAuth2(<callback>)"),
        }
    }
}

#[derive(Clone)]
pub struct CscAuthSlot {
    auth: Arc<Mutex<CscSignAuth>>,
    last_error: Arc<Mutex<Option<CscError>>>,
}

impl CscAuthSlot {
    pub fn new(auth: CscSignAuth) -> Self {
        Self {
            auth: Arc::new(Mutex::new(auth)),
            last_error: Arc::new(Mutex::new(None)),
        }
    }

    pub fn update(&self, auth: CscSignAuth) {
        *self.auth.lock().unwrap_or_else(|p| p.into_inner()) = auth;
        *self.last_error.lock().unwrap_or_else(|p| p.into_inner()) = None;
    }

    pub fn update_auth(&self, auth: CscSignAuth) {
        self.update(auth);
    }

    pub fn current(&self) -> CscSignAuth {
        self.auth.lock().unwrap_or_else(|p| p.into_inner()).clone()
    }

    /// Record a typed signing error before an outer layer converts it to text.
    pub fn record_error(&self, error: CscError) {
        *self.last_error.lock().unwrap_or_else(|p| p.into_inner()) = Some(error);
    }

    /// Take the most recent typed error recorded during signing, if any.
    pub fn take_error(&self) -> Option<CscError> {
        self.last_error.lock().unwrap_or_else(|p| p.into_inner()).take()
    }
}

impl fmt::Debug for CscAuthSlot {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("CscAuthSlot")
    }
}

fn boxed_error(error: CscError) -> Box<dyn std::error::Error + Send + Sync> {
    Box::new(error)
}

#[cfg(not(target_arch = "wasm32"))]
fn build_auth_data(
    credential: &CredentialInfo,
    pin: Option<&str>,
    otp: Option<&str>,
) -> Result<Vec<AuthData>, CscError> {
    let mut auth_data: Vec<AuthData> = Vec::new();
    if credential.needs_pin() {
        let pin = pin.filter(|value| !value.is_empty()).ok_or_else(|| {
            CscError::new(
                CscErrorKind::InvalidPin,
                "a PIN is required for this credential",
            )
        })?;
        let id = credential
            .pin_object()
            .map(|object| object.effective_id("PIN"))
            .unwrap_or("PIN");
        auth_data.push(AuthData::new(id, pin));
    }
    if credential.needs_otp() {
        let otp = otp.filter(|value| !value.is_empty()).ok_or_else(|| {
            CscError::new(
                CscErrorKind::InvalidOtp,
                "a one-time code is required for this credential",
            )
        })?;
        let id = credential
            .otp_object()
            .map(|object| object.effective_id("OTP"))
            .unwrap_or("OTP");
        if auth_data.iter().any(|entry| entry.id.trim() == id) {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "duplicate authorization data ID",
            ));
        }
        auth_data.push(AuthData::new(id, otp));
    }
    Ok(auth_data)
}

fn build_identity(
    credential: &CredentialInfo,
    needs_pin: bool,
    sign_raw: impl Fn(crate::Algorithm, &[u8]) -> Result<Vec<u8>, CscError> + Send + 'static,
) -> Result<crate::Identity, CscError> {
    if let Some(kind) = credential.unusable_reason() {
        return Err(CscError::new(kind, "credential is not usable"));
    }
    let (leaf, issuers) = order_cert_chain(
        &credential.cert.certificates,
        credential.cert.serial_number.as_deref(),
    )?;
    let leaf_cert = Certificate::from_der(&leaf).map_err(|_| {
        CscError::new(
            CscErrorKind::MalformedResponse,
            "credential certificate is not valid DER",
        )
    })?;
    let spki = leaf_cert
        .tbs_certificate()
        .subject_public_key_info()
        .to_der()
        .map_err(|_| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "credential certificate has an invalid public key",
            )
        })?;
    let issuer_refs: Vec<&[u8]> = issuers.iter().map(Vec::as_slice).collect();
    let mut identity = crate::Identity::external(
        &leaf,
        &issuer_refs,
        move |algorithm, input| -> crate::Result<Vec<u8>> {
            let raw = sign_raw(algorithm, input).map_err(boxed_error)?;
            let candidates = normalize_ecdsa_signature(algorithm, &raw).map_err(boxed_error)?;
            for candidate in candidates {
                if crate::Algorithm::verify(algorithm, &spki, input, &candidate).is_ok() {
                    return Ok(candidate);
                }
            }
            Err(boxed_error(CscError::new(
                CscErrorKind::SignatureInvalid,
                "signature does not match the credential certificate",
            )))
        },
    )
    .map_err(|_| {
        CscError::new(
            CscErrorKind::MalformedResponse,
            "credential certificate could not be loaded",
        )
    })?;
    let only_pss = credential
        .key
        .algo
        .iter()
        .any(|value| value.trim() == RSA_PSS)
        && !credential.key.algo.iter().any(|value| {
            let trimmed = value.trim();
            trimmed == RSA_ENCRYPTION
                || trimmed == SHA256_RSA
                || trimmed == SHA384_RSA
                || trimmed == SHA512_RSA
        });
    if only_pss {
        identity.use_rsa_pss().map_err(|_| {
            CscError::new(
                CscErrorKind::UnsupportedAlgorithm,
                "credential key cannot use RSA-PSS",
            )
        })?;
    }
    identity.needs_pin = needs_pin;
    Ok(identity)
}

/// Build an identity for display and eligibility checks without interactive authorization.
pub fn preview_identity(credential: &CredentialInfo) -> Result<crate::Identity, CscError> {
    let needs_pin = credential.needs_pin();
    build_identity(credential, needs_pin, |_, _| -> Result<Vec<u8>, CscError> {
        Err(CscError::new(
            CscErrorKind::Protocol,
            "credential preview cannot sign",
        ))
    })
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Clone)]
pub struct CscClient {
    inner: Arc<Inner>,
}

#[cfg(not(target_arch = "wasm32"))]
struct Inner {
    config: CscConfig,
    base: Url,
    agent: ureq::Agent,
    public_agent: ureq::Agent,
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Debug, Default)]
struct PublicOnlyResolver;

#[cfg(not(target_arch = "wasm32"))]
impl ureq::unversioned::resolver::Resolver for PublicOnlyResolver {
    fn resolve(
        &self,
        uri: &ureq::http::Uri,
        config: &ureq::config::Config,
        timeout: ureq::unversioned::transport::NextTimeout,
    ) -> Result<ureq::unversioned::resolver::ResolvedSocketAddrs, ureq::Error> {
        let resolved =
            <ureq::unversioned::resolver::DefaultResolver as ureq::unversioned::resolver::Resolver>::resolve(
                &ureq::unversioned::resolver::DefaultResolver::default(),
                uri,
                config,
                timeout,
            )?;
        let mut allowed = ureq::unversioned::resolver::Resolver::empty(self);
        for address in resolved.iter() {
            if !is_forbidden_ip(address.ip()) {
                allowed.push(*address);
            }
        }
        if allowed.is_empty() {
            Err(ureq::Error::HostNotFound)
        } else {
            Ok(allowed)
        }
    }
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Deserialize)]
struct CredentialListResponse {
    #[serde(rename = "credentialIDs")]
    credential_ids: Option<Vec<String>>,
    #[serde(rename = "credentialInfos")]
    credential_infos: Option<Vec<CredentialInfo>>,
}

#[cfg(not(target_arch = "wasm32"))]
fn same_url_host(left: &Url, right: &Url) -> bool {
    match (left.host_str(), right.host_str()) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => false,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn same_issuer(requested: &Url, metadata: &Url) -> bool {
    let host_matches = match (requested.host_str(), metadata.host_str()) {
        (Some(left), Some(right)) => left.eq_ignore_ascii_case(right),
        _ => false,
    };
    requested.scheme().eq_ignore_ascii_case(metadata.scheme())
        && host_matches
        && requested.port_or_known_default() == metadata.port_or_known_default()
        && requested.path().trim_end_matches('/') == metadata.path().trim_end_matches('/')
}

#[cfg(not(target_arch = "wasm32"))]
#[derive(Deserialize)]
struct OAuthMetadata {
    issuer: String,
    authorization_endpoint: String,
    token_endpoint: String,
}

#[cfg(not(target_arch = "wasm32"))]
impl CscClient {
    pub fn new(config: CscConfig) -> Result<Self, CscError> {
        let base = normalize_csc_base(&config.base_url, config.allow_loopback_http)?;
        let mut builder = ureq::Agent::config_builder()
            .max_redirects(0)
            .http_status_as_error(false)
            .timeout_global(Some(config.request_timeout));
        if !config.ca_certs_der.is_empty() {
            let certs = config
                .ca_certs_der
                .iter()
                .map(|der| ureq::tls::Certificate::from_der(der.as_slice()).to_owned())
                .collect::<Vec<_>>();
            let tls = ureq::tls::TlsConfig::builder()
                .root_certs(ureq::tls::RootCerts::new_with_certs(&certs))
                .build();
            builder = builder.tls_config(tls);
        }
        let agent_config = builder.build();
        let public_agent = ureq::Agent::with_parts(
            agent_config.clone(),
            ureq::unversioned::transport::DefaultConnector::default(),
            PublicOnlyResolver,
        );
        let agent = agent_config.new_agent();
        Ok(Self {
            inner: Arc::new(Inner {
                config,
                base,
                agent,
                public_agent,
            }),
        })
    }

    pub fn base_url(&self) -> &Url {
        &self.inner.base
    }

    fn allow_loopback_http(&self) -> bool {
        self.inner.config.allow_loopback_http && self.inner.base.scheme() == "http"
    }

    fn base_requires_public_only(&self) -> bool {
        match self.inner.base.host() {
            Some(Host::Domain(name)) => !is_localhost_name(name),
            Some(Host::Ipv4(address)) => !is_forbidden_ip(std::net::IpAddr::V4(address)),
            Some(Host::Ipv6(address)) => !is_forbidden_ip(std::net::IpAddr::V6(address)),
            None => false,
        }
    }

    fn ensure_discovered_host_allowed(&self, url: &Url) -> Result<(), CscError> {
        if !self.base_requires_public_only() || same_url_host(&self.inner.base, url) {
            return Ok(());
        }
        let forbidden = match url.host() {
            Some(Host::Domain(name)) => is_localhost_name(name),
            Some(Host::Ipv4(address)) => is_forbidden_ip(std::net::IpAddr::V4(address)),
            Some(Host::Ipv6(address)) => is_forbidden_ip(std::net::IpAddr::V6(address)),
            None => true,
        };
        if forbidden {
            return Err(CscError::new(
                CscErrorKind::InvalidUrl,
                "discovered OAuth endpoint host is not allowed",
            ));
        }
        Ok(())
    }

    fn validate_discovered_url(&self, raw: &str) -> Result<Url, CscError> {
        let url = validate_https_url(raw, self.allow_loopback_http())?;
        self.ensure_discovered_host_allowed(&url)?;
        Ok(url)
    }

    fn agent_for_request(&self, url: &Url, discovered: bool) -> &ureq::Agent {
        if self.base_requires_public_only()
            && (discovered || !same_url_host(&self.inner.base, url))
        {
            &self.inner.public_agent
        } else {
            &self.inner.agent
        }
    }

    fn method_url(&self, method: &str) -> Result<Url, CscError> {
        let raw = endpoint(&self.inner.base, method);
        Url::parse(&raw)
            .map_err(|_| CscError::new(CscErrorKind::InvalidUrl, "invalid CSC endpoint URL"))
    }

    fn post_request(
        &self,
        url: &Url,
        bearer: Option<&str>,
        content_type: &str,
        body: &[u8],
        limit: usize,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), CscError> {
        let allow_loopback_http = self.allow_loopback_http();
        let _ = validate_https_url(url.as_str(), allow_loopback_http)?;
        self.ensure_discovered_host_allowed(url)?;
        let authorization = bearer.map(|token| Zeroizing::new(format!("Bearer {token}")));
        let agent = self.agent_for_request(url, false);
        let mut builder = agent
            .post(url.as_str())
            .header("Accept", "application/json")
            .header("Content-Type", content_type);
        if let Some(authorization) = &authorization {
            builder = builder.header("Authorization", authorization.as_str());
        }
        let request = builder.config().timeout_global(Some(timeout)).build();
        let mut response = request.send(body).map_err(map_ureq_error)?;
        read_response(&mut response, limit)
    }

    fn get_request(
        &self,
        url: &Url,
        limit: usize,
        timeout: Duration,
    ) -> Result<(u16, Vec<u8>), CscError> {
        let allow_loopback_http = self.allow_loopback_http();
        let _ = validate_https_url(url.as_str(), allow_loopback_http)?;
        self.ensure_discovered_host_allowed(url)?;
        let agent = self.agent_for_request(url, true);
        let request = agent
            .get(url.as_str())
            .header("Accept", "application/json")
            .config()
            .timeout_global(Some(timeout))
            .build();
        let mut response = request.call().map_err(map_ureq_error)?;
        read_response(&mut response, limit)
    }

    pub fn info(&self) -> Result<ServiceInfo, CscError> {
        let mut body = serde_json::Map::new();
        if let Some(lang) = self
            .inner
            .config
            .lang
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            body.insert("lang".to_string(), Value::String(lang.to_string()));
        }
        let payload = Zeroizing::new(Value::Object(body).to_string());
        let url = self.method_url("info")?;
        let (status, response) = self.post_request(
            &url,
            None,
            "application/json",
            payload.as_bytes(),
            MAX_SMALL_BODY,
            self.inner.config.request_timeout,
        )?;
        if status != 200 {
            return Err(parse_error_response(status, &response));
        }
        let info: ServiceInfo = serde_json::from_slice(&response).map_err(|_| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "service info response is not valid JSON",
            )
        })?;
        if !info.specs.trim().starts_with("2.") {
            return Err(CscError::new(
                CscErrorKind::UnsupportedVersion,
                "service does not advertise CSC API version 2",
            ));
        }
        Ok(info)
    }

    pub fn oauth2_endpoints(&self, info: &ServiceInfo) -> Result<OAuth2Endpoints, CscError> {
        let allow_loopback_http = self.allow_loopback_http();
        if let Some(raw) = info
            .oauth2
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let endpoints =
                resolve_oauth2_endpoints(&self.inner.base, Some(raw), allow_loopback_http)?;
            self.ensure_discovered_host_allowed(&endpoints.authorize)?;
            self.ensure_discovered_host_allowed(&endpoints.token)?;
            return Ok(endpoints);
        }
        if let Some(raw_issuer) = info
            .oauth2_issuer
            .as_deref()
            .map(str::trim)
            .filter(|value| !value.is_empty())
        {
            let issuer = validate_https_url(raw_issuer, allow_loopback_http)?;
            self.ensure_discovered_host_allowed(&issuer)?;
            let mut metadata_url = issuer.clone();
            let issuer_path = issuer.path().trim_end_matches('/');
            let metadata_path = if issuer_path.is_empty() {
                "/.well-known/oauth-authorization-server".to_string()
            } else {
                format!("/.well-known/oauth-authorization-server{issuer_path}")
            };
            metadata_url.set_path(&metadata_path);
            let (status, response) = self.get_request(
                &metadata_url,
                MAX_SMALL_BODY,
                self.inner.config.request_timeout,
            )?;
            if status != 200 {
                return Err(parse_error_response(status, &response));
            }
            let metadata: OAuthMetadata = serde_json::from_slice(&response).map_err(|_| {
                CscError::new(
                    CscErrorKind::MalformedResponse,
                    "OAuth metadata is not valid JSON",
                )
            })?;
            let metadata_issuer = validate_https_url(&metadata.issuer, allow_loopback_http)
                .map_err(|_| {
                    CscError::new(
                        CscErrorKind::Protocol,
                        "OAuth metadata issuer is not a valid issuer URL",
                    )
                })?;
            if !same_issuer(&issuer, &metadata_issuer) {
                return Err(CscError::new(
                    CscErrorKind::Protocol,
                    "OAuth metadata issuer does not match the requested issuer",
                ));
            }
            let authorize = self.validate_discovered_url(&metadata.authorization_endpoint)?;
            let token = self.validate_discovered_url(&metadata.token_endpoint)?;
            return Ok(OAuth2Endpoints { authorize, token });
        }
        let endpoints = resolve_oauth2_endpoints(&self.inner.base, None, allow_loopback_http)?;
        self.ensure_discovered_host_allowed(&endpoints.authorize)?;
        self.ensure_discovered_host_allowed(&endpoints.token)?;
        Ok(endpoints)
    }

    fn token_request(
        &self,
        token_url: &Url,
        form: &[(&str, &str)],
    ) -> Result<TokenResponse, CscError> {
        let mut serializer = form_urlencoded::Serializer::new(String::new());
        for &(key, value) in form {
            serializer.append_pair(key, value);
        }
        let body = Zeroizing::new(serializer.finish());
        let (status, response) = self.post_request(
            token_url,
            None,
            "application/x-www-form-urlencoded",
            body.as_bytes(),
            MAX_SMALL_BODY,
            self.inner.config.request_timeout,
        )?;
        if !(200..=299).contains(&status) {
            return Err(parse_error_response(status, &response));
        }
        let response = Zeroizing::new(response);
        let token: TokenResponse = serde_json::from_slice(response.as_slice()).map_err(|_| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "token response is not valid JSON",
            )
        })?;
        if token.access_token.is_empty() {
            return Err(CscError::new(
                CscErrorKind::MalformedResponse,
                "token response is missing an access token",
            ));
        }
        Ok(token)
    }

    pub fn exchange_code(
        &self,
        token_url: &Url,
        client_id: &str,
        client_secret: Option<&str>,
        code: &str,
        redirect_uri: &str,
        code_verifier: &str,
    ) -> Result<TokenResponse, CscError> {
        let mut form = vec![
            ("grant_type", "authorization_code"),
            ("code", code),
            ("client_id", client_id),
            ("redirect_uri", redirect_uri),
            ("code_verifier", code_verifier),
        ];
        if let Some(secret) = client_secret.filter(|value| !value.is_empty()) {
            form.push(("client_secret", secret));
        }
        self.token_request(token_url, &form)
    }

    pub fn client_credentials(
        &self,
        token_url: &Url,
        client_id: &str,
        client_secret: &str,
        scope: Option<&str>,
    ) -> Result<TokenResponse, CscError> {
        let mut form = vec![
            ("grant_type", "client_credentials"),
            ("client_id", client_id),
            ("client_secret", client_secret),
        ];
        if let Some(scope) = scope.filter(|value| !value.is_empty()) {
            form.push(("scope", scope));
        }
        self.token_request(token_url, &form)
    }

    pub fn refresh_token(
        &self,
        token_url: &Url,
        client_id: &str,
        client_secret: Option<&str>,
        refresh_token: &str,
    ) -> Result<TokenResponse, CscError> {
        let mut form = vec![
            ("grant_type", "refresh_token"),
            ("refresh_token", refresh_token),
            ("client_id", client_id),
        ];
        if let Some(secret) = client_secret.filter(|value| !value.is_empty()) {
            form.push(("client_secret", secret));
        }
        self.token_request(token_url, &form)
    }

    pub fn list_credentials(&self, access_token: &str) -> Result<Vec<CredentialInfo>, CscError> {
        let deadline = Instant::now()
            + self
                .inner
                .config
                .request_timeout
                .saturating_mul(2)
                .max(Duration::from_secs(60))
                .min(Duration::from_secs(120));
        let mut body = serde_json::Map::new();
        body.insert("credentialInfo".to_string(), Value::Bool(true));
        body.insert(
            "certificates".to_string(),
            Value::String("chain".to_string()),
        );
        body.insert("certInfo".to_string(), Value::Bool(true));
        body.insert("authInfo".to_string(), Value::Bool(true));
        if let Some(lang) = self
            .inner
            .config
            .lang
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            body.insert("lang".to_string(), Value::String(lang.to_string()));
        }
        let payload = Zeroizing::new(Value::Object(body).to_string());
        let url = self.method_url("credentials/list")?;
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return Err(CscError::new(
                CscErrorKind::Timeout,
                "credential listing timed out",
            ));
        }
        let timeout = remaining.min(self.inner.config.request_timeout);
        let (status, response) = self.post_request(
            &url,
            Some(access_token),
            "application/json",
            payload.as_bytes(),
            MAX_LIST_BODY,
            timeout,
        )?;
        if status != 200 {
            return Err(parse_error_response(status, &response));
        }
        let list: CredentialListResponse = serde_json::from_slice(&response).map_err(|_| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "credential list response is not valid JSON",
            )
        })?;
        let ids = list.credential_ids.ok_or_else(|| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "credential list response is missing credentialIDs",
            )
        })?;
        let mut results = Vec::new();
        match list.credential_infos {
            Some(mut infos) if !infos.is_empty() => {
                for (index, info) in infos.iter_mut().enumerate() {
                    if info.credential_id.is_empty()
                        && let Some(id) = ids.get(index)
                    {
                        info.credential_id = id.clone();
                    }
                }
                infos.truncate(MAX_CERTS_IN_LIST);
                results = infos;
            }
            _ => {
                for id in ids.iter().take(MAX_CERTS_IN_LIST) {
                    let remaining = deadline.saturating_duration_since(Instant::now());
                    if remaining.is_zero() {
                        return Err(CscError::new(
                            CscErrorKind::Timeout,
                            "credential listing timed out",
                        ));
                    }
                    let timeout = remaining.min(self.inner.config.request_timeout);
                    results.push(self.credential_info_with_timeout(access_token, id, timeout)?);
                }
            }
        }
        Ok(results)
    }

    pub fn credential_info(
        &self,
        access_token: &str,
        credential_id: &str,
    ) -> Result<CredentialInfo, CscError> {
        self.credential_info_with_timeout(
            access_token,
            credential_id,
            self.inner.config.request_timeout,
        )
    }

    fn credential_info_with_timeout(
        &self,
        access_token: &str,
        credential_id: &str,
        timeout: Duration,
    ) -> Result<CredentialInfo, CscError> {
        let mut body = serde_json::Map::new();
        body.insert(
            "credentialID".to_string(),
            Value::String(credential_id.to_string()),
        );
        body.insert(
            "certificates".to_string(),
            Value::String("chain".to_string()),
        );
        body.insert("certInfo".to_string(), Value::Bool(true));
        body.insert("authInfo".to_string(), Value::Bool(true));
        if let Some(lang) = self
            .inner
            .config
            .lang
            .as_deref()
            .filter(|value| !value.is_empty())
        {
            body.insert("lang".to_string(), Value::String(lang.to_string()));
        }
        let payload = Zeroizing::new(Value::Object(body).to_string());
        let url = self.method_url("credentials/info")?;
        let (status, response) = self.post_request(
            &url,
            Some(access_token),
            "application/json",
            payload.as_bytes(),
            MAX_SMALL_BODY,
            timeout,
        )?;
        if status != 200 {
            return Err(parse_error_response(status, &response));
        }
        let mut info: CredentialInfo = serde_json::from_slice(&response).map_err(|_| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "credential info response is not valid JSON",
            )
        })?;
        info.credential_id = credential_id.to_string();
        Ok(info)
    }

    pub fn request_otp(
        &self,
        access_token: &str,
        info: &ServiceInfo,
        credential_id: &str,
        auth_object_id: Option<&str>,
    ) -> Result<Option<String>, CscError> {
        let auth_object_id = auth_object_id
            .map(str::trim)
            .filter(|id| !id.is_empty());
        let use_challenge =
            auth_object_id.is_some() && method_listed(&info.methods, "credentials/getChallenge");
        let method = if use_challenge {
            "credentials/getChallenge"
        } else {
            "credentials/sendOTP"
        };
        let mut body = serde_json::Map::new();
        body.insert(
            "credentialID".to_string(),
            Value::String(credential_id.to_string()),
        );
        if let Some(auth_object_id) = auth_object_id {
            body.insert(
                "authObjectID".to_string(),
                Value::String(auth_object_id.to_string()),
            );
        }
        let payload = Zeroizing::new(Value::Object(body).to_string());
        let url = self.method_url(method)?;
        let (status, response) = self.post_request(
            &url,
            Some(access_token),
            "application/json",
            payload.as_bytes(),
            MAX_SMALL_BODY,
            self.inner.config.request_timeout,
        )?;
        if status == 200 && response.is_empty() {
            return Ok(None);
        }
        if status == 200 {
            let value: Value = serde_json::from_slice(&response).map_err(|_| {
                CscError::new(
                    CscErrorKind::MalformedResponse,
                    "one-time code response is not valid JSON",
                )
            })?;
            let challenge = value
                .get("challenge")
                .and_then(Value::as_str)
                .filter(|value| !value.is_empty())
                .map(str::to_string);
            Ok(challenge)
        } else if status == 202 || status == 204 {
            Ok(None)
        } else {
            Err(parse_error_response(status, &response))
        }
    }

    pub fn authorize(
        &self,
        access_token: &str,
        request: &AuthorizeRequest<'_>,
    ) -> Result<AuthorizeOutcome, CscError> {
        self.authorize_with_timeout(access_token, request, self.inner.config.request_timeout)
    }

    fn authorize_with_timeout(
        &self,
        access_token: &str,
        request: &AuthorizeRequest<'_>,
        timeout: Duration,
    ) -> Result<AuthorizeOutcome, CscError> {
        if request.credential_id.trim().is_empty() {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "credential ID is required",
            ));
        }
        if request.num_signatures == 0
            || usize::try_from(request.num_signatures).unwrap_or(usize::MAX) != request.hashes.len()
        {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "number of signatures must match the number of hashes",
            ));
        }
        if request
            .hashes
            .iter()
            .any(|hash| hash.is_empty() || hash.len() > 128)
        {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "authorization hash is invalid",
            ));
        }
        if request
            .auth_data
            .iter()
            .any(|entry| entry.id.trim().is_empty())
        {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "authorization data ID is required",
            ));
        }
        for (index, entry) in request.auth_data.iter().enumerate() {
            let id = entry.id.trim();
            if request.auth_data[index + 1..]
                .iter()
                .any(|other| other.id.trim() == id)
            {
                return Err(CscError::new(
                    CscErrorKind::Protocol,
                    "duplicate authorization data ID",
                ));
            }
        }
        let hashes: Vec<String> = request
            .hashes
            .iter()
            .map(|hash| STANDARD.encode(*hash))
            .collect();
        let mut body = serde_json::Map::new();
        body.insert(
            "credentialID".to_string(),
            Value::String(request.credential_id.to_string()),
        );
        body.insert("numSignatures".to_string(), json!(request.num_signatures));
        body.insert("hashes".to_string(), json!(hashes));
        body.insert(
            "hashAlgorithmOID".to_string(),
            Value::String(request.hash_algorithm_oid.to_string()),
        );
        if !request.auth_data.is_empty() {
            let auth_data: Vec<Value> = request
                .auth_data
                .iter()
                .map(|entry| json!({"id": entry.id.trim(), "value": entry.value.as_str()}))
                .collect();
            body.insert("authData".to_string(), Value::Array(auth_data));
        }
        if let Some(description) = request.description {
            body.insert(
                "description".to_string(),
                Value::String(description.to_string()),
            );
        }
        let payload = Zeroizing::new(serde_json::to_string(&body).map_err(|_| {
            CscError::new(
                CscErrorKind::Protocol,
                "could not encode authorization request",
            )
        })?);
        if let Some(Value::Array(auth_data)) = body.get_mut("authData") {
            for entry in auth_data {
                if let Some(Value::String(value)) = entry.get_mut("value") {
                    value.zeroize();
                }
            }
        }
        let url = self.method_url("credentials/authorize")?;
        let (status, response) = self.post_request(
            &url,
            Some(access_token),
            "application/json",
            payload.as_bytes(),
            MAX_SMALL_BODY,
            timeout,
        )?;
        let response = Zeroizing::new(response);
        match status {
            200 => parse_authorize_sad(response.as_slice()),
            202 => parse_authorize_pending(response.as_slice()),
            _ => Err(parse_error_response(status, response.as_slice())),
        }
    }

    pub fn authorize_check(
        &self,
        access_token: &str,
        handle: &str,
    ) -> Result<AuthorizeOutcome, CscError> {
        self.authorize_check_with_timeout(
            access_token,
            handle,
            self.inner.config.request_timeout,
        )
    }

    fn authorize_check_with_timeout(
        &self,
        access_token: &str,
        handle: &str,
        timeout: Duration,
    ) -> Result<AuthorizeOutcome, CscError> {
        if handle.is_empty() {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "authorization handle is empty",
            ));
        }
        let payload = Zeroizing::new(json!({"handle": handle}).to_string());
        let url = self.method_url("credentials/authorizeCheck")?;
        let (status, response) = self.post_request(
            &url,
            Some(access_token),
            "application/json",
            payload.as_bytes(),
            MAX_SMALL_BODY,
            timeout,
        )?;
        let response = Zeroizing::new(response);
        match status {
            200 => parse_authorize_sad(response.as_slice()),
            202 => parse_authorize_pending(response.as_slice()),
            _ => Err(parse_error_response(status, response.as_slice())),
        }
    }

    pub fn authorize_and_wait(
        &self,
        access_token: &str,
        request: &AuthorizeRequest<'_>,
        cancel: &AtomicBool,
    ) -> Result<Zeroizing<String>, CscError> {
        let mut outcome = self.authorize(access_token, request)?;
        let start = Instant::now();
        loop {
            match outcome {
                AuthorizeOutcome::Sad { sad, .. } => return Ok(sad),
                AuthorizeOutcome::Pending { handle } => {
                    if cancel.load(Ordering::SeqCst) {
                        return Err(CscError::new(
                            CscErrorKind::Cancelled,
                            "authorization cancelled",
                        ));
                    }
                    let elapsed = start.elapsed();
                    if elapsed >= self.inner.config.approval_timeout {
                        return Err(CscError::new(
                            CscErrorKind::Timeout,
                            "authorization timed out",
                        ));
                    }
                    let remaining = self.inner.config.approval_timeout.saturating_sub(elapsed);
                    let wait = self.inner.config.poll_interval.min(remaining);
                    self.sleep_cancellable(wait, cancel)?;
                    if cancel.load(Ordering::SeqCst) {
                        return Err(CscError::new(
                            CscErrorKind::Cancelled,
                            "authorization cancelled",
                        ));
                    }
                    let elapsed = start.elapsed();
                    if elapsed >= self.inner.config.approval_timeout {
                        return Err(CscError::new(
                            CscErrorKind::Timeout,
                            "authorization timed out",
                        ));
                    }
                    let remaining = self.inner.config.approval_timeout.saturating_sub(elapsed);
                    if remaining.is_zero() {
                        return Err(CscError::new(
                            CscErrorKind::Timeout,
                            "authorization timed out",
                        ));
                    }
                    let timeout = remaining.min(self.inner.config.request_timeout);
                    outcome =
                        self.authorize_check_with_timeout(access_token, handle.as_str(), timeout)?;
                }
            }
        }
    }

    fn sleep_cancellable(&self, duration: Duration, cancel: &AtomicBool) -> Result<(), CscError> {
        let start = Instant::now();
        while start.elapsed() < duration {
            if cancel.load(Ordering::SeqCst) {
                return Err(CscError::new(
                    CscErrorKind::Cancelled,
                    "operation cancelled",
                ));
            }
            let remaining = duration.saturating_sub(start.elapsed());
            let chunk = remaining.min(Duration::from_millis(200));
            if chunk.is_zero() {
                break;
            }
            std::thread::sleep(chunk);
        }
        if cancel.load(Ordering::SeqCst) {
            return Err(CscError::new(
                CscErrorKind::Cancelled,
                "operation cancelled",
            ));
        }
        Ok(())
    }

    pub fn sign_hash(
        &self,
        access_token: &str,
        credential_id: &str,
        sad: Option<&str>,
        digest: &[u8],
        algo: &NegotiatedAlgo,
    ) -> Result<Vec<u8>, CscError> {
        if !matches!(algo.digest_len, 32 | 48 | 64) || digest.len() != algo.digest_len {
            return Err(CscError::new(
                CscErrorKind::Protocol,
                "digest length does not match the signing algorithm",
            ));
        }
        if sad.is_some_and(str::is_empty) {
            return Err(CscError::new(
                CscErrorKind::InvalidSad,
                "authorization token is empty",
            ));
        }
        let mut body = serde_json::Map::new();
        body.insert(
            "credentialID".to_string(),
            Value::String(credential_id.to_string()),
        );
        if let Some(sad) = sad {
            body.insert("SAD".to_string(), Value::String(sad.to_string()));
        }
        body.insert("hashes".to_string(), json!([STANDARD.encode(digest)]));
        if algo.send_hash_oid {
            body.insert(
                "hashAlgorithmOID".to_string(),
                Value::String(algo.hash_oid.to_string()),
            );
        }
        body.insert(
            "signAlgo".to_string(),
            Value::String(algo.sign_algo.to_string()),
        );
        if let Some(params) = algo.sign_algo_params {
            body.insert(
                "signAlgoParams".to_string(),
                Value::String(params.to_string()),
            );
        }
        body.insert("operationMode".to_string(), Value::String("S".to_string()));
        let payload = Zeroizing::new(serde_json::to_string(&body).map_err(|_| {
            CscError::new(CscErrorKind::Protocol, "could not encode signing request")
        })?);
        if let Some(Value::String(sad)) = body.get_mut("SAD") {
            sad.zeroize();
        }
        let url = self.method_url("signatures/signHash")?;
        let (status, response) = self.post_request(
            &url,
            Some(access_token),
            "application/json",
            payload.as_bytes(),
            MAX_SMALL_BODY,
            self.inner.config.sign_timeout,
        )?;
        if status != 200 {
            return Err(parse_error_response(status, &response));
        }
        let value: Value = serde_json::from_slice(&response).map_err(|_| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "signing response is not valid JSON",
            )
        })?;
        let signatures = value
            .get("signatures")
            .and_then(Value::as_array)
            .ok_or_else(|| {
                CscError::new(
                    CscErrorKind::MalformedResponse,
                    "signing response is missing signatures",
                )
            })?;
        if signatures.len() != 1 {
            return Err(CscError::new(
                CscErrorKind::MalformedResponse,
                "signing response must contain exactly one signature",
            ));
        }
        let encoded = signatures[0].as_str().ok_or_else(|| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "signing response signature is not a string",
            )
        })?;
        decode_signature_b64(encoded)
    }

    pub fn identity(
        &self,
        access_token: Zeroizing<String>,
        info: &ServiceInfo,
        credential: &CredentialInfo,
        auth: CscSignAuth,
    ) -> Result<crate::Identity, CscError> {
        self.identity_with_auth_slot(access_token, info, credential, CscAuthSlot::new(auth))
    }

    pub fn identity_with_auth_slot(
        &self,
        access_token: Zeroizing<String>,
        info: &ServiceInfo,
        credential: &CredentialInfo,
        auth: CscAuthSlot,
    ) -> Result<crate::Identity, CscError> {
        let needs_pin = match auth.current() {
            CscSignAuth::Explicit { pin, .. } => pin.is_none() && credential.needs_pin(),
            _ => false,
        };
        let client = self.clone();
        let owned_credential = credential.clone();
        let service = info.clone();
        let token = access_token;
        build_identity(
            credential,
            needs_pin,
            move |algorithm, input| -> Result<Vec<u8>, CscError> {
                let res = (|| -> Result<Vec<u8>, CscError> {
                let negotiated = negotiate_algo(
                    algorithm,
                    &owned_credential.key.algo,
                    &service.sign_algorithms.algos,
                )?;
                if input.len() != negotiated.digest_len {
                    return Err(CscError::new(
                        CscErrorKind::Protocol,
                        "digest length does not match the signing algorithm",
                    ));
                }
                match auth.current() {
                    CscSignAuth::Explicit {
                        pin,
                        otp,
                        description,
                        cancel,
                    } => {
                        let auth_data = build_auth_data(
                            &owned_credential,
                            pin.as_ref().map(|value| value.as_str()),
                            otp.as_ref().map(|value| value.as_str()),
                        )?;
                        let hashes = [input];
                        let request = AuthorizeRequest {
                            credential_id: owned_credential.credential_id.as_str(),
                            num_signatures: 1,
                            hashes: &hashes,
                            hash_algorithm_oid: negotiated.hash_oid,
                            auth_data,
                            description: description.as_deref(),
                        };
                        let sad =
                            client.authorize_and_wait(token.as_str(), &request, cancel.as_ref())?;
                        client.sign_hash(
                            token.as_str(),
                            owned_credential.credential_id.as_str(),
                            Some(sad.as_str()),
                            input,
                            &negotiated,
                        )
                    }
                    CscSignAuth::Sad(sad) => client.sign_hash(
                        token.as_str(),
                        owned_credential.credential_id.as_str(),
                        Some(sad.as_str()),
                        input,
                        &negotiated,
                    ),
                    CscSignAuth::OAuth2(callback) => {
                        let credential_token = callback(input, negotiated.hash_oid)?;
                        if credential_token.is_empty() {
                            return Err(CscError::new(
                                CscErrorKind::Unauthorized,
                                "authorization callback returned an empty token",
                            ));
                        }
                        client.sign_hash(
                            token.as_str(),
                            owned_credential.credential_id.as_str(),
                            Some(credential_token.as_str()),
                            input,
                            &negotiated,
                        )
                    }
                }
                })();
                if let Err(ref err) = res {
                    auth.record_error(err.clone());
                }
                res
            },
        )
    }
}
#[cfg(not(target_arch = "wasm32"))]
fn method_listed(methods: &[String], method: &str) -> bool {
    methods.iter().any(|value| {
        let value = value.trim();
        let value = value
            .strip_prefix("/csc/v2/")
            .or_else(|| value.strip_prefix("csc/v2/"))
            .unwrap_or(value);
        value.trim_start_matches('/').eq_ignore_ascii_case(method)
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_optional_u64(value: Option<&Value>) -> Option<u64> {
    match value? {
        Value::Number(number) => number.as_u64(),
        Value::String(text) => text.trim().parse::<u64>().ok(),
        _ => None,
    }
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_authorize_sad(body: &[u8]) -> Result<AuthorizeOutcome, CscError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| {
        CscError::new(
            CscErrorKind::MalformedResponse,
            "authorization response is not valid JSON",
        )
    })?;
    let sad = value
        .get("SAD")
        .or_else(|| value.get("sad"))
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "authorization response is missing SAD",
            )
        })?;
    let expires_in = parse_optional_u64(value.get("expiresIn").or_else(|| value.get("expires_in")))
        .unwrap_or(3600);
    Ok(AuthorizeOutcome::Sad {
        sad: Zeroizing::new(sad.to_string()),
        expires_in,
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn parse_authorize_pending(body: &[u8]) -> Result<AuthorizeOutcome, CscError> {
    let value: Value = serde_json::from_slice(body).map_err(|_| {
        CscError::new(
            CscErrorKind::MalformedResponse,
            "authorization response is not valid JSON",
        )
    })?;
    let handle = value
        .get("handle")
        .and_then(Value::as_str)
        .filter(|value| !value.is_empty())
        .ok_or_else(|| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "authorization response is missing handle",
            )
        })?;
    Ok(AuthorizeOutcome::Pending {
        handle: Zeroizing::new(handle.to_string()),
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn decode_signature_b64(encoded: &str) -> Result<Vec<u8>, CscError> {
    if encoded.len() > 8192 {
        return Err(CscError::new(
            CscErrorKind::ResponseTooLarge,
            "signature exceeds size limit",
        ));
    }
    let cleaned: String = encoded
        .chars()
        .filter(|character| !character.is_ascii_whitespace())
        .collect();
    if cleaned.is_empty() {
        return Err(CscError::new(
            CscErrorKind::MalformedResponse,
            "signature is empty",
        ));
    }
    let decoded = STANDARD
        .decode(cleaned.as_bytes())
        .or_else(|_| STANDARD_NO_PAD.decode(cleaned.as_bytes()))
        .map_err(|_| {
            CscError::new(
                CscErrorKind::MalformedResponse,
                "signature is not valid base64",
            )
        })?;
    if decoded.len() > MAX_SIGNATURE_BYTES {
        return Err(CscError::new(
            CscErrorKind::ResponseTooLarge,
            "signature exceeds 4 KiB",
        ));
    }
    Ok(decoded)
}

#[cfg(not(target_arch = "wasm32"))]
fn read_response(
    response: &mut ureq::http::Response<ureq::Body>,
    limit: usize,
) -> Result<(u16, Vec<u8>), CscError> {
    let status = response.status().as_u16();
    if (300..=399).contains(&status) {
        return Err(
            CscError::new(CscErrorKind::RedirectRefused, "HTTP redirect refused")
                .with_status(status),
        );
    }
    let read_limit = u64::try_from(limit.saturating_add(1)).unwrap_or(u64::MAX);
    let body = match response
        .body_mut()
        .with_config()
        .limit(read_limit)
        .read_to_vec()
    {
        Ok(body) => body,
        Err(ureq::Error::BodyExceedsLimit(_)) => {
            return Err(CscError::new(
                CscErrorKind::ResponseTooLarge,
                "response body exceeds size limit",
            )
            .with_status(status));
        }
        Err(error) => return Err(map_ureq_error(error)),
    };
    if body.len() > limit {
        return Err(CscError::new(
            CscErrorKind::ResponseTooLarge,
            "response body exceeds size limit",
        )
        .with_status(status));
    }
    Ok((status, body))
}

#[cfg(not(target_arch = "wasm32"))]
fn map_ureq_error(error: ureq::Error) -> CscError {
    match error {
        ureq::Error::Timeout(_) => CscError::new(CscErrorKind::Timeout, "request timed out"),
        ureq::Error::BodyExceedsLimit(_) => CscError::new(
            CscErrorKind::ResponseTooLarge,
            "response body exceeds size limit",
        ),
        ureq::Error::TooManyRedirects | ureq::Error::RedirectFailed => {
            CscError::new(CscErrorKind::RedirectRefused, "HTTP redirect refused")
        }
        ureq::Error::BadUri(_) => CscError::new(CscErrorKind::InvalidUrl, "invalid request URL"),
        ureq::Error::Http(_) | ureq::Error::Protocol(_) => {
            CscError::new(CscErrorKind::Protocol, "HTTP request failed")
        }
        ureq::Error::Io(error) => {
            if matches!(
                error.kind(),
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            ) {
                CscError::new(CscErrorKind::Timeout, "request timed out")
            } else {
                CscError::new(CscErrorKind::Network, "network request failed")
            }
        }
        _ => CscError::new(CscErrorKind::Network, "network request failed"),
    }
}

#[cfg(all(test, not(target_arch = "wasm32")))]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn build_auth_data_sends_single_otp_entry_for_password_otp_credential() {
        let cred: CredentialInfo = serde_json::from_value(json!({
            "credentialID": "cred-otp",
            "auth": {
                "mode": "explicit",
                "expression": "OTP",
                "objects": [{
                    "type": "Password",
                    "id": "OTP",
                    "label": "OTP",
                    "format": "N",
                    "generator": "totp"
                }]
            }
        }))
        .expect("valid credential JSON");

        let data = build_auth_data(&cred, None, Some("654321")).expect("OTP-only authData");
        assert_eq!(data.len(), 1);
        assert_eq!(data[0].id, "OTP");
        assert_eq!(data[0].value.as_str(), "654321");

        // Even if a stray PIN value is supplied, an OTP-only credential must emit one entry.
        let data_with_pin =
            build_auth_data(&cred, Some("123456"), Some("654321")).expect("OTP-only authData");
        assert_eq!(data_with_pin.len(), 1);
        assert_eq!(data_with_pin[0].id, "OTP");
        assert_eq!(data_with_pin[0].value.as_str(), "654321");
    }

    #[test]
    fn build_auth_data_sends_distinct_pin_and_otp_entries() {
        let cred: CredentialInfo = serde_json::from_value(json!({
            "credentialID": "cred-both",
            "auth": {
                "mode": "explicit",
                "expression": "PIN AND OTP",
                "objects": [
                    {"type": "Password", "id": "PIN", "label": "PIN"},
                    {"type": "Password", "id": "OTP", "label": "OTP", "generator": "totp"}
                ]
            }
        }))
        .expect("valid credential JSON");

        let data = build_auth_data(&cred, Some("123456"), Some("654321")).expect("PIN+OTP authData");
        assert_eq!(data.len(), 2);
        assert_eq!(data[0].id, "PIN");
        assert_eq!(data[0].value.as_str(), "123456");
        assert_eq!(data[1].id, "OTP");
        assert_eq!(data[1].value.as_str(), "654321");
    }

    #[test]
    fn authorize_rejects_duplicate_auth_data_ids() {
        let config = CscConfig::new("https://example.invalid");
        let client = CscClient::new(config).expect("client");
        let digest = [0u8; 32];
        let hashes = [digest.as_slice()];
        let mut request = AuthorizeRequest::new("cred-otp", &hashes, "2.16.840.1.101.3.4.2.1");
        request.auth_data = vec![AuthData::new("OTP", "654321"), AuthData::new("OTP", "654321")];
        let err = client
            .authorize("token-123", &request)
            .expect_err("duplicate authData IDs must be rejected");
        assert_eq!(err.kind, CscErrorKind::Protocol);
    }
}
